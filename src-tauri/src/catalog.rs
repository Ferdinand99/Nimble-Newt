//! The extension catalogue: the part that talks to the network, and the state around it. The rules (what the signed
//! index may say, how it is verified, the anti-rollback record) are in `nimble_core::catalog`; this file is the
//! HTTP client and the two steps the interface takes: open the catalogue, and fetch one package for review.
//!
//! What the app requests, ever: `index.json`, `index.json.minisig` and, when the user installs an entry, that entry's
//! package, all under one fixed address (`nimble_core::catalog::CATALOG_BASE_URL`), and only when the user opens the
//! catalogue or presses Install. The request is a plain `GET`: no cookies, no `Referer`, no query, no body, no account,
//! no identifier, a generic `User-Agent`. The webview never makes these requests, so the page's CSP needs no `connect-src`
//! entry for the catalogue and cannot be used to reach it. Rules of the client:
//! - HTTPS (or whatever scheme the catalogue address has: tests use plain http on this computer), and only that address;
//! - no redirects at all: a redirect is an error, so nothing can lead the client to another host;
//! - every body is capped, whether or not `Content-Length` is sent, and every request has a time limit;
//! - nothing is used before it is verified: the index by its signature, a package by the size and SHA-256 in the index.

use nimble_core::catalog::{
    self, CatalogEntry, CatalogError, SkippedEntry, Trust, Unsupported, VerifiedIndex, INDEX_FILE,
    MAX_INDEX_BYTES, MAX_SIGNATURE_BYTES, SIGNATURE_FILE,
};
use nimble_core::extensions::{ExtensionStore, Inspected};
use reqwest::header::USER_AGENT;
use serde::Serialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// What the interface gets when something fails: a `kind` it can write its own sentence for, and the details.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Failure {
    pub kind: String,
    pub message: String,
}

impl Failure {
    fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.to_owned(),
            message: message.into(),
        }
    }
}

impl From<CatalogError> for Failure {
    fn from(e: CatalogError) -> Self {
        Self::new(e.kind(), e.to_string())
    }
}

/// How the client behaves. The app uses [`Policy::app`]; the tests set the other fields directly.
#[derive(Clone)]
pub struct Policy {
    pub trust: Trust,
    pub index_timeout: Duration,
    pub package_timeout: Duration,
    /// Tests only: names that resolve to a fixed address instead of going through the system resolver.
    pub resolve: Vec<(String, SocketAddr)>,
}

impl Policy {
    pub fn app() -> Self {
        Self {
            trust: Trust::app(),
            index_timeout: Duration::from_secs(15),
            package_timeout: Duration::from_secs(60),
            resolve: Vec::new(),
        }
    }
}

#[cfg(feature = "test-hooks")]
impl Policy {
    /// CI only (a build with the `test-hooks` feature): `NIMBLE_CATALOG_SELFTEST=<file>` names a JSON file with the
    /// `baseUrl` and `publicKey` of a catalogue on this computer, so the real app can be run against a mock server with a
    /// throw-away key. A release build does not contain this.
    pub fn from_selftest_env() -> Option<Self> {
        let path = std::env::var_os("NIMBLE_CATALOG_SELFTEST")?;
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        Some(Self {
            trust: Trust {
                public_key: v.get("publicKey")?.as_str()?.to_owned(),
                base_url: v.get("baseUrl")?.as_str()?.to_owned(),
            },
            index_timeout: Duration::from_secs(10),
            package_timeout: Duration::from_secs(20),
            resolve: Vec::new(),
        })
    }
}

/// What a failed request looked like, in the terms of [`Failure::kind`].
fn network_failure(e: &reqwest::Error) -> Failure {
    if e.is_timeout() {
        Failure::new("timeout", "the catalogue server did not answer in time")
    } else if e.is_redirect() {
        Failure::new(
            "redirect",
            "the catalogue server tried to send the app elsewhere",
        )
    } else if e.is_connect() {
        Failure::new("offline", "the catalogue server could not be reached")
    } else {
        // The error text of reqwest can carry the address; it is the catalogue's own, which is not secret.
        Failure::new("network", format!("the request failed: {e}"))
    }
}

pub struct Client {
    http: reqwest::Client,
    policy: Policy,
}

impl Client {
    pub fn new(policy: Policy) -> Result<Self, String> {
        // reqwest is built without a crypto provider (as for the updater): use ring, like the updater.
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let mut b = reqwest::Client::builder()
            // No cookie store (the feature is not compiled in), no Referer, no proxy, no redirects.
            .user_agent("Mozilla/5.0 (compatible)")
            .no_proxy()
            .referer(false)
            .redirect(reqwest::redirect::Policy::none());
        for (name, addr) in &policy.resolve {
            b = b.resolve(name, *addr);
        }
        let http = b.build().map_err(|e| e.to_string())?;
        Ok(Self { http, policy })
    }

    /// One GET of a file under the catalogue's address; the body is refused once it passes `max` bytes.
    async fn get(&self, url: &str, max: u64, timeout: Duration) -> Result<Vec<u8>, Failure> {
        catalog::check_under(&self.policy.trust.base_url, url)
            .map_err(|why| Failure::new("malformed", why))?;
        let mut resp = self
            .http
            .get(url)
            // Only what a plain download needs; reqwest adds Host and Accept. Nothing about this computer or this app.
            .header(USER_AGENT, "Mozilla/5.0 (compatible)")
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| network_failure(&e))?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(Failure::new(
                "redirect",
                "the catalogue server tried to send the app elsewhere",
            ));
        }
        if !status.is_success() {
            return Err(Failure::new(
                "server",
                format!("the catalogue server answered HTTP {status}"),
            ));
        }
        let too_large = || {
            Failure::new(
                "tooLarge",
                "an answer of the catalogue server is larger than the limit",
            )
        };
        if resp.content_length().is_some_and(|n| n > max) {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| network_failure(&e))? {
            if (body.len() + chunk.len()) as u64 > max {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Fetches the index and its signature and verifies them. `last_seen` is the anti-rollback record.
    pub async fn index(&self, last_seen: u64) -> Result<VerifiedIndex, Failure> {
        let trust = &self.policy.trust;
        if !trust.is_configured() {
            return Err(CatalogError::NotConfigured.into());
        }
        let t = self.policy.index_timeout;
        let index = self
            .get(
                &format!("{}{INDEX_FILE}", trust.base_url),
                MAX_INDEX_BYTES,
                t,
            )
            .await?;
        let sig = self
            .get(
                &format!("{}{SIGNATURE_FILE}", trust.base_url),
                MAX_SIGNATURE_BYTES,
                t,
            )
            .await?;
        let sig = String::from_utf8(sig).map_err(|_| Failure::from(CatalogError::Unsigned))?;
        Ok(catalog::verify_index(trust, &index, &sig, last_seen)?)
    }

    /// Fetches the package of an entry and checks it against the size and SHA-256 of the signed entry.
    pub async fn package(&self, entry: &CatalogEntry) -> Result<Vec<u8>, Failure> {
        // The entry was checked with the index; this is the address that is requested, checked once more.
        catalog::check_url(&self.policy.trust.base_url, &entry.url)
            .map_err(|why| Failure::new("malformed", why))?;
        let bytes = self
            .get(&entry.url, entry.size, self.policy.package_timeout)
            .await
            .map_err(|f| {
                if f.kind == "tooLarge" {
                    Failure::from(CatalogError::Package(
                        "it is larger than the catalogue says".into(),
                    ))
                } else {
                    f
                }
            })?;
        catalog::check_package(entry, &bytes)?;
        Ok(bytes)
    }
}

/// An entry as the interface lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedEntry {
    #[serde(flatten)]
    pub entry: CatalogEntry,
    /// Why this version of the app cannot install it, when it cannot.
    pub unsupported: Option<Unsupported>,
    /// A word of the name or the author mixes the Latin, Cyrillic or Greek alphabet: the list marks it.
    pub mixed_script: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub index_version: u64,
    pub generated: String,
    pub extensions: Vec<ListedEntry>,
    /// Entries of the signed index that were left out because they break a rule (see `nimble_core::catalog::verify_index`).
    pub skipped: Vec<SkippedEntry>,
}

/// A package that was downloaded, verified against the index and reviewed by the same code as a package from a file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    pub path: String,
    pub inspected: Inspected,
}

/// The catalogue as the app keeps it: the policy, the index that was verified last (the interface can only ask for entries
/// of that index, by id and version, never for an address), the anti-rollback record and the folder for downloads.
pub struct CatalogState {
    policy: Policy,
    client: OnceLock<Result<Client, String>>,
    verified: Mutex<Option<VerifiedIndex>>,
    /// One catalogue request at a time.
    busy: tauri::async_runtime::Mutex<()>,
    seen_file: PathBuf,
    downloads: PathBuf,
}

impl CatalogState {
    pub fn new(policy: Policy, data_dir: &Path) -> Self {
        let downloads = data_dir.join("catalog-downloads");
        // A package from an earlier session (the app was closed while its review was open) is not kept.
        clear_dir(&downloads);
        Self {
            policy,
            client: OnceLock::new(),
            verified: Mutex::new(None),
            busy: tauri::async_runtime::Mutex::new(()),
            seen_file: data_dir.join("catalog-state.json"),
            downloads,
        }
    }

    /// Whether the policy is the one of the CI self-test (a catalogue on this computer).
    #[cfg(feature = "test-hooks")]
    pub fn is_selftest(&self) -> bool {
        self.policy.trust.base_url.starts_with("http://")
    }

    fn client(&self) -> Result<&Client, Failure> {
        self.client
            .get_or_init(|| Client::new(self.policy.clone()))
            .as_ref()
            .map_err(|e| Failure::new("network", e.clone()))
    }

    /// Opens the catalogue: fetches and verifies the index, remembers its version, returns what it lists.
    pub async fn open(&self, app_version: &str) -> Result<Listing, Failure> {
        let _one_at_a_time = self.busy.lock().await;
        if !self.policy.trust.is_configured() {
            return Err(CatalogError::NotConfigured.into());
        }
        // The record of the highest index seen belongs to the key that signed it.
        let key_id = catalog::key_id(&self.policy.trust.public_key)
            .ok_or_else(|| Failure::from(CatalogError::NotConfigured))?;
        let (seen_file, kid) = (self.seen_file.clone(), key_id.clone());
        let last_seen = blocking(move || catalog::read_last_seen(&seen_file, &kid)).await?;
        let index = self.client()?.index(last_seen).await?;
        // Fail closed: if the record cannot be written, the protection against an older index would be gone.
        let (path, version) = (self.seen_file.clone(), index.index_version);
        blocking(move || catalog::write_last_seen(&path, &key_id, version))
            .await?
            .map_err(|e| {
                Failure::new(
                    "state",
                    format!("the catalogue could not note the version it saw: {e}"),
                )
            })?;
        let listing = Listing {
            index_version: index.index_version,
            generated: index.generated.clone(),
            extensions: index
                .extensions
                .iter()
                .map(|e| ListedEntry {
                    unsupported: e.unsupported(app_version),
                    mixed_script: catalog::mixes_scripts(&e.name)
                        || catalog::mixes_scripts(&e.author),
                    entry: e.clone(),
                })
                .collect(),
            skipped: index.skipped.clone(),
        };
        *self.verified.lock().unwrap() = Some(index);
        Ok(listing)
    }

    /// Downloads one entry of the index that is open, checks it against the index, unpacks and reviews it like a package from
    /// a file and checks that its manifest says what the index says. The file stays until [`discard`](Self::discard).
    pub async fn prepare(
        &self,
        store: &ExtensionStore,
        id: &str,
        version: &str,
        app_version: &str,
    ) -> Result<Prepared, Failure> {
        let _one_at_a_time = self.busy.lock().await;
        let entry = self
            .verified
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|i| i.find(id, version).cloned())
            .ok_or_else(|| {
                Failure::new(
                    "notOpen",
                    "that extension is not in the catalogue that is open",
                )
            })?;
        if let Some(why) = entry.unsupported(app_version) {
            return Err(Failure::new("unsupported", why.to_string()));
        }
        let bytes = self.client()?.package(&entry).await?;
        let (dir, store, app_version, e) = (
            self.downloads.clone(),
            store.clone(),
            app_version.to_owned(),
            entry.clone(),
        );
        blocking(move || -> Result<Prepared, Failure> {
            clear_dir(&dir);
            std::fs::create_dir_all(&dir).map_err(|e| Failure::new("state", e.to_string()))?;
            let path = dir.join(format!("{}.nnext", &e.sha256[..16]));
            std::fs::write(&path, &bytes).map_err(|e| Failure::new("state", e.to_string()))?;
            let result = store
                .inspect(&path, &app_version)
                .map_err(|err| Failure::new("package", err.to_string()))
                .and_then(|inspected| {
                    catalog::check_manifest(&e, &inspected.manifest)?;
                    Ok(Prepared {
                        path: path.to_string_lossy().into_owned(),
                        inspected,
                    })
                });
            if result.is_err() {
                let _ = std::fs::remove_file(&path);
            }
            result
        })
        .await?
    }

    /// Deletes a downloaded package (after the install, or when the user said no). Only files in the downloads folder.
    pub fn discard(&self, path: &str) {
        let p = Path::new(path);
        if p.parent() == Some(self.downloads.as_path())
            && p.extension().is_some_and(|e| e == "nnext")
        {
            let _ = std::fs::remove_file(p);
        }
    }

    /// The folder downloads go to (the tests look into it).
    #[cfg(test)]
    pub fn downloads_dir(&self) -> &Path {
        &self.downloads
    }
}

fn clear_dir(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_file() && p.extension().is_some_and(|x| x == "nnext") {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Failure> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| Failure::new("state", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nimble_core::catalog::testkit::{comment, TestKey};
    use nimble_core::extensions::pack_zip;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const APP: &str = "0.4.0";
    const DATE: &str = "2026-12-07T10:00:00Z";
    const ID: &str = "com.example.hello";
    const PREFIX: &str = "/Newt-Ext/";

    #[derive(Clone)]
    enum Reply {
        Ok(Vec<u8>),
        /// A 200 without `Content-Length`: the body runs until the connection closes.
        NoLength(Vec<u8>),
        Status(u16),
        Redirect(String),
        /// A 200 that never ends and has no `Content-Length`.
        Endless,
        /// Waits this long, then answers 200 with an empty body.
        Slow(u64),
    }

    #[derive(Clone, Debug)]
    struct Hit {
        line: String,
        headers: Vec<String>,
    }

    /// A small HTTP/1.1 server on 127.0.0.1 with a configurable answer per path.
    struct Mock {
        port: u16,
        routes: Arc<Mutex<HashMap<String, Reply>>>,
        hits: Arc<Mutex<Vec<Hit>>>,
    }

    impl Mock {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let routes: Arc<Mutex<HashMap<String, Reply>>> = Arc::default();
            let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
            let (r, h) = (routes.clone(), hits.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let (r, h) = (r.clone(), h.clone());
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let line = line.trim_end().to_owned();
                        let mut headers = Vec::new();
                        loop {
                            let mut x = String::new();
                            if reader.read_line(&mut x).unwrap_or(0) == 0 || x == "\r\n" {
                                break;
                            }
                            headers.push(x.trim_end().to_owned());
                        }
                        let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                        h.lock().unwrap().push(Hit { line, headers });
                        let reply = r.lock().unwrap().get(&path).cloned();
                        let head = |status: &str, extra: &str| {
                            format!("HTTP/1.1 {status}\r\n{extra}Connection: close\r\n\r\n")
                        };
                        match reply {
                            Some(Reply::Ok(body)) => {
                                let _ = stream.write_all(
                                    head("200 OK", &format!("Content-Length: {}\r\n", body.len()))
                                        .as_bytes(),
                                );
                                let _ = stream.write_all(&body);
                            }
                            Some(Reply::NoLength(body)) => {
                                let _ = stream.write_all(head("200 OK", "").as_bytes());
                                let _ = stream.write_all(&body);
                            }
                            Some(Reply::Status(code)) => {
                                let _ = stream.write_all(
                                    head(&format!("{code} Whatever"), "Content-Length: 0\r\n")
                                        .as_bytes(),
                                );
                            }
                            Some(Reply::Redirect(to)) => {
                                let _ = stream.write_all(
                                    head(
                                        "302 Found",
                                        &format!("Location: {to}\r\nContent-Length: 0\r\n"),
                                    )
                                    .as_bytes(),
                                );
                            }
                            Some(Reply::Endless) => {
                                let _ = stream.write_all(head("200 OK", "").as_bytes());
                                let chunk = vec![b' '; 16 * 1024];
                                while stream.write_all(&chunk).is_ok() {}
                            }
                            Some(Reply::Slow(ms)) => {
                                std::thread::sleep(Duration::from_millis(ms));
                                let _ = stream
                                    .write_all(head("200 OK", "Content-Length: 0\r\n").as_bytes());
                            }
                            None => {
                                let _ = stream.write_all(
                                    head("404 Not Found", "Content-Length: 0\r\n").as_bytes(),
                                );
                            }
                        }
                    });
                }
            });
            Mock { port, routes, hits }
        }

        fn set(&self, path: &str, reply: Reply) {
            self.routes.lock().unwrap().insert(path.to_owned(), reply);
        }

        fn lines(&self) -> Vec<String> {
            self.hits
                .lock()
                .unwrap()
                .iter()
                .map(|h| h.line.clone())
                .collect()
        }
    }

    /// A package (a `.nnext` zip) for [`ID`] that asks for `perms`.
    fn package(version: &str, perms: &[&str]) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("hello");
        std::fs::create_dir(&src).unwrap();
        let manifest = json!({
            "id": ID, "name": "Hello", "version": version, "description": "Says hello.", "main": "main.js",
            "permissions": perms,
            "contributes": { "commands": [{ "id": "hi", "title": "Say hi" }] },
        });
        std::fs::write(src.join("manifest.json"), manifest.to_string()).unwrap();
        std::fs::write(
            src.join("main.js"),
            "nimble.commands.register('hi', async () => {});",
        )
        .unwrap();
        let out = dir.path().join("p.nnext");
        pack_zip(&src, &out).unwrap();
        std::fs::read(out).unwrap()
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn pkg_path(version: &str) -> String {
        format!("{PREFIX}extensions/{ID}/{version}/{ID}-{version}.nnext")
    }

    struct Fixture {
        mock: Mock,
        key: TestKey,
        base: String,
        data: tempfile::TempDir,
        store: ExtensionStore,
        state: CatalogState,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_key(TestKey::from_seed(7), TestKey::from_seed(7))
        }

        /// `signer` makes the signatures the mock serves; `trusted` is the key the app is built with.
        fn with_key(signer: TestKey, trusted: TestKey) -> Self {
            let mock = Mock::start();
            let base = format!("http://cat.test:{}{PREFIX}", mock.port);
            let data = tempfile::tempdir().unwrap();
            let store = ExtensionStore::new(data.path().join("extensions"));
            let state = Self::state_for(&base, &trusted, &mock, data.path());
            let f = Fixture {
                mock,
                key: signer,
                base,
                data,
                store,
                state,
            };
            f.publish(
                1000,
                &package("1.0.0", &["editor.read", "ui"]),
                &["editor.read", "ui"],
            );
            f
        }

        fn state_for(base: &str, trusted: &TestKey, mock: &Mock, dir: &Path) -> CatalogState {
            CatalogState::new(
                Policy {
                    trust: Trust {
                        public_key: trusted.public_key(),
                        base_url: base.to_owned(),
                    },
                    index_timeout: Duration::from_millis(1500),
                    package_timeout: Duration::from_millis(1500),
                    resolve: vec![(
                        "cat.test".into(),
                        SocketAddr::from(([127, 0, 0, 1], mock.port)),
                    )],
                },
                dir,
            )
        }

        fn entry(&self, version: &str, bytes: &[u8], perms: &[&str]) -> serde_json::Value {
            json!({
                "id": ID, "name": "Hello", "description": "Says hello.", "author": "Ada", "license": "MIT", "version": version,
                "permissions": perms, "url": format!("{}extensions/{ID}/{version}/{ID}-{version}.nnext", self.base),
                "sha256": sha(bytes), "size": bytes.len(),
            })
        }

        fn index_bytes(&self, index_version: u64, entries: Vec<serde_json::Value>) -> Vec<u8> {
            serde_json::to_vec(&json!({
                "schema": 1, "indexVersion": index_version, "generated": DATE, "extensions": entries,
            }))
            .unwrap()
        }

        /// Serves a signed index with one entry and its package.
        fn publish(&self, index_version: u64, pkg: &[u8], listed_perms: &[&str]) {
            let idx = self.index_bytes(index_version, vec![self.entry("1.0.0", pkg, listed_perms)]);
            let sig = self.key.sign(&idx, &comment(index_version, DATE));
            self.mock
                .set(&format!("{PREFIX}index.json"), Reply::Ok(idx));
            self.mock.set(
                &format!("{PREFIX}index.json.minisig"),
                Reply::Ok(sig.into_bytes()),
            );
            self.mock.set(&pkg_path("1.0.0"), Reply::Ok(pkg.to_vec()));
        }

        fn open(&self) -> Result<Listing, Failure> {
            tauri::async_runtime::block_on(self.state.open(APP))
        }

        fn prepare(&self) -> Result<Prepared, Failure> {
            tauri::async_runtime::block_on(self.state.prepare(&self.store, ID, "1.0.0", APP))
        }

        fn seen(&self) -> u64 {
            let id = catalog::key_id(&TestKey::from_seed(7).public_key()).unwrap();
            catalog::read_last_seen(&self.data.path().join("catalog-state.json"), &id)
        }

        fn downloads(&self) -> usize {
            std::fs::read_dir(self.state.downloads_dir())
                .map(|d| d.count())
                .unwrap_or(0)
        }
    }

    fn kind<T: std::fmt::Debug>(r: Result<T, Failure>) -> String {
        r.expect_err("expected a failure").kind
    }

    #[test]
    fn open_download_review_and_install_work_end_to_end() {
        let f = Fixture::new();
        let listing = f.open().unwrap();
        assert_eq!(listing.index_version, 1000);
        assert_eq!(listing.extensions.len(), 1);
        assert_eq!(listing.extensions[0].entry.id, ID);
        assert!(listing.extensions[0].unsupported.is_none());
        assert_eq!(f.seen(), 1000);

        let p = f.prepare().unwrap();
        assert_eq!(p.inspected.manifest.id, ID);
        assert!(Path::new(&p.path).is_file());
        // The same install call as for a package picked from disk, with the hash the review produced.
        f.store
            .install_from_zip(Path::new(&p.path), APP, false, Some(&p.inspected))
            .unwrap();
        assert!(f.store.get(ID).unwrap().is_some());
        f.state.discard(&p.path);
        assert_eq!(f.downloads(), 0);
    }

    #[test]
    fn the_requests_are_three_plain_gets_with_nothing_about_the_user() {
        let f = Fixture::new();
        f.open().unwrap();
        f.prepare().unwrap();
        assert_eq!(
            f.mock.lines(),
            vec![
                format!("GET {PREFIX}index.json HTTP/1.1"),
                format!("GET {PREFIX}index.json.minisig HTTP/1.1"),
                format!("GET {} HTTP/1.1", pkg_path("1.0.0")),
            ]
        );
        for hit in f.mock.hits.lock().unwrap().iter() {
            let names: Vec<String> = hit
                .headers
                .iter()
                .map(|h| h.split(':').next().unwrap().to_ascii_lowercase())
                .collect();
            for n in &names {
                assert!(
                    ["host", "user-agent", "accept"].contains(&n.as_str()),
                    "header {n} in {hit:?}"
                );
            }
            let all = hit.headers.join("\n").to_ascii_lowercase();
            assert!(all.contains("host: cat.test"), "{all}");
            // A generic agent: no app name, no version, no platform.
            assert!(
                all.contains("user-agent: mozilla/5.0 (compatible)"),
                "{all}"
            );
            assert!(!hit.line.contains('?'), "a query in {}", hit.line);
        }
    }

    #[test]
    fn a_changed_index_is_refused_and_leaves_no_trace() {
        let f = Fixture::new();
        let idx = String::from_utf8(f.index_bytes(
            1000,
            vec![f.entry(
                "1.0.0",
                &package("1.0.0", &["editor.read", "ui"]),
                &["editor.read", "ui"],
            )],
        ))
        .unwrap()
        .replace("Ada", "Eve");
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Ok(idx.into_bytes()));
        assert_eq!(kind(f.open()), "badSignature");
        assert_eq!(f.seen(), 0);
        // Nothing is open, so nothing can be prepared, and no package was requested.
        assert_eq!(kind(f.prepare()), "notOpen");
        assert!(!f.mock.lines().iter().any(|l| l.contains(".nnext")));
    }

    #[test]
    fn an_index_signed_with_another_key_is_refused() {
        let f = Fixture::with_key(TestKey::from_seed(8), TestKey::from_seed(7));
        assert_eq!(kind(f.open()), "badSignature");
        assert_eq!(f.seen(), 0);
    }

    #[test]
    fn a_missing_or_unreadable_signature_is_refused() {
        let f = Fixture::new();
        f.mock.set(
            &format!("{PREFIX}index.json.minisig"),
            Reply::Ok(b"not a signature".to_vec()),
        );
        assert_eq!(kind(f.open()), "unsigned");
        f.mock
            .set(&format!("{PREFIX}index.json.minisig"), Reply::Status(404));
        assert_eq!(kind(f.open()), "server");
        f.mock.set(
            &format!("{PREFIX}index.json.minisig"),
            Reply::Ok(vec![0xff, 0xfe, 0x00]),
        );
        assert_eq!(kind(f.open()), "unsigned");
    }

    #[test]
    fn an_older_index_is_refused_also_after_a_restart() {
        let f = Fixture::new();
        f.publish(
            2000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        f.open().unwrap();
        assert_eq!(f.seen(), 2000);
        // A genuine, correctly signed, older index (a replayed copy).
        f.publish(
            1000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        assert_eq!(kind(f.open()), "rollback");
        assert_eq!(f.seen(), 2000);
        // A new run of the app reads the record from disk.
        let again = Fixture::state_for(&f.base, &TestKey::from_seed(7), &f.mock, f.data.path());
        assert_eq!(
            kind(tauri::async_runtime::block_on(again.open(APP))),
            "rollback"
        );
        // The same version and a newer one are fine.
        f.publish(
            2000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        assert!(f.open().is_ok());
        f.publish(
            2001,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        assert!(f.open().is_ok());
        assert_eq!(f.seen(), 2001);
    }

    #[test]
    fn an_oversize_index_is_refused_with_or_without_a_length() {
        let f = Fixture::new();
        let big = vec![b' '; MAX_INDEX_BYTES as usize + 1];
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Ok(big.clone()));
        assert_eq!(kind(f.open()), "tooLarge");
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::NoLength(big));
        assert_eq!(kind(f.open()), "tooLarge");
        f.mock.set(&format!("{PREFIX}index.json"), Reply::Endless);
        assert_eq!(kind(f.open()), "tooLarge");
        // Same for the signature.
        f.publish(
            1000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        f.mock
            .set(&format!("{PREFIX}index.json.minisig"), Reply::Endless);
        assert_eq!(kind(f.open()), "tooLarge");
    }

    #[test]
    fn a_redirect_is_never_followed_least_of_all_to_another_host() {
        let f = Fixture::new();
        let other = Mock::start();
        other.set(&format!("{PREFIX}index.json"), Reply::Ok(b"{}".to_vec()));
        for to in [
            format!("http://other.test:{}{PREFIX}index.json", other.port),
            format!("http://127.0.0.1:{}{PREFIX}index.json", other.port),
            format!("{PREFIX}elsewhere.json"),
            "https://example.com/".to_owned(),
        ] {
            f.mock
                .set(&format!("{PREFIX}index.json"), Reply::Redirect(to.clone()));
            assert_eq!(kind(f.open()), "redirect", "{to}");
        }
        assert!(
            other.lines().is_empty(),
            "the other host got a request: {:?}",
            other.lines()
        );
        // A redirect of the package is refused too.
        f.publish(
            1000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        f.open().unwrap();
        f.mock.set(
            &pkg_path("1.0.0"),
            Reply::Redirect(format!("http://other.test:{}/x.nnext", other.port)),
        );
        assert_eq!(kind(f.prepare()), "redirect");
        assert!(other.lines().is_empty());
        assert_eq!(f.downloads(), 0);
    }

    #[test]
    fn a_package_that_is_not_the_one_in_the_index_is_refused() {
        let f = Fixture::new();
        f.open().unwrap();
        // Same size, one byte different.
        let mut tampered = package("1.0.0", &["editor.read", "ui"]);
        let last = tampered.len() - 30;
        tampered[last] ^= 1;
        f.mock.set(&pkg_path("1.0.0"), Reply::Ok(tampered));
        let e = f.prepare().unwrap_err();
        assert_eq!(e.kind, "package");
        assert!(e.message.contains("SHA-256"), "{}", e.message);
        // Shorter, longer, endless.
        f.mock.set(&pkg_path("1.0.0"), Reply::Ok(b"short".to_vec()));
        assert_eq!(kind(f.prepare()), "package");
        let mut longer = package("1.0.0", &["editor.read", "ui"]);
        longer.push(0);
        f.mock.set(&pkg_path("1.0.0"), Reply::NoLength(longer));
        assert_eq!(kind(f.prepare()), "package");
        f.mock.set(&pkg_path("1.0.0"), Reply::Endless);
        assert_eq!(kind(f.prepare()), "package");
        assert_eq!(f.downloads(), 0);
        assert!(f.store.get(ID).unwrap().is_none());
    }

    #[test]
    fn a_package_whose_manifest_differs_from_its_entry_is_refused() {
        // The index (signed) promises two permissions; the package, with the right hash, asks for three.
        let f = Fixture::new();
        let greedy = package("1.0.0", &["editor.read", "ui", "editor.write"]);
        f.publish(1000, &greedy, &["editor.read", "ui"]);
        f.open().unwrap();
        let e = f.prepare().unwrap_err();
        assert_eq!(e.kind, "package");
        assert!(e.message.contains("permissions"), "{}", e.message);
        assert_eq!(f.downloads(), 0);
        // And one that is another version than the entry says.
        let other = package("1.0.1", &["editor.read", "ui"]);
        f.publish(1001, &other, &["editor.read", "ui"]);
        f.open().unwrap();
        assert_eq!(kind(f.prepare()), "package");
        // A package that is not a package at all passes the hash (the index says so) and fails the review.
        let junk = b"this is not a zip file".to_vec();
        f.publish(1002, &junk, &["editor.read", "ui"]);
        f.open().unwrap();
        assert_eq!(kind(f.prepare()), "package");
        assert_eq!(f.downloads(), 0);
    }

    #[test]
    fn only_entries_of_the_open_index_can_be_asked_for() {
        let f = Fixture::new();
        // Not open yet.
        assert_eq!(kind(f.prepare()), "notOpen");
        f.open().unwrap();
        let r = tauri::async_runtime::block_on(f.state.prepare(&f.store, ID, "9.9.9", APP));
        assert_eq!(kind(r), "notOpen");
        let r = tauri::async_runtime::block_on(f.state.prepare(
            &f.store,
            "com.example.other",
            "1.0.0",
            APP,
        ));
        assert_eq!(kind(r), "notOpen");
        assert_eq!(f.mock.lines().len(), 2, "nothing was requested for them");
    }

    #[test]
    fn an_entry_that_needs_a_newer_app_is_listed_but_not_installable() {
        let f = Fixture::new();
        let pkg = package("1.0.0", &["editor.read", "ui"]);
        let mut e = f.entry("1.0.0", &pkg, &["editor.read", "ui"]);
        e["minAppVersion"] = json!("9.0.0");
        let idx = f.index_bytes(1000, vec![e]);
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Ok(idx.clone()));
        f.mock.set(
            &format!("{PREFIX}index.json.minisig"),
            Reply::Ok(f.key.sign(&idx, &comment(1000, DATE)).into_bytes()),
        );
        let l = f.open().unwrap();
        assert_eq!(
            l.extensions[0].unsupported,
            Some(Unsupported::NewerApp("9.0.0".into()))
        );
        assert_eq!(kind(f.prepare()), "unsupported");
        assert!(!f.mock.lines().iter().any(|l| l.contains(".nnext")));
    }

    #[test]
    fn failures_of_the_network_have_their_own_kinds() {
        let f = Fixture::new();
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Status(500));
        assert_eq!(kind(f.open()), "server");
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Slow(3000));
        assert_eq!(kind(f.open()), "timeout");
        // Nothing listens: the server is "offline".
        let free = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dead = Mock {
            port: free,
            routes: Arc::default(),
            hits: Arc::default(),
        };
        let state = Fixture::state_for(
            &format!("http://cat.test:{free}{PREFIX}"),
            &TestKey::from_seed(7),
            &dead,
            f.data.path(),
        );
        assert_eq!(
            kind(tauri::async_runtime::block_on(state.open(APP))),
            "offline"
        );
        assert_eq!(f.seen(), 0);
    }

    #[test]
    fn a_build_without_a_key_does_not_touch_the_network() {
        let mock = Mock::start();
        let dir = tempfile::tempdir().unwrap();
        let mut policy = Policy::app();
        policy.resolve = vec![(
            "raw.githubusercontent.com".into(),
            SocketAddr::from(([127, 0, 0, 1], mock.port)),
        )];
        assert!(
            !policy.trust.is_configured(),
            "the placeholder key must be replaced before release builds use the catalogue"
        );
        let state = CatalogState::new(policy, dir.path());
        assert_eq!(
            kind(tauri::async_runtime::block_on(state.open(APP))),
            "notConfigured"
        );
        assert!(mock.lines().is_empty());
    }

    #[test]
    fn requests_outside_the_catalogue_address_are_not_made() {
        let f = Fixture::new();
        let client = Client::new(Policy {
            trust: Trust {
                public_key: TestKey::from_seed(7).public_key(),
                base_url: f.base.clone(),
            },
            index_timeout: Duration::from_secs(1),
            package_timeout: Duration::from_secs(1),
            resolve: vec![(
                "cat.test".into(),
                SocketAddr::from(([127, 0, 0, 1], f.mock.port)),
            )],
        })
        .unwrap();
        let mut e: CatalogEntry = serde_json::from_value(f.entry("1.0.0", b"x", &["ui"])).unwrap();
        for url in [
            format!("http://127.0.0.1:{}{PREFIX}a.nnext", f.mock.port),
            format!("http://cat.test:{}/Other/a.nnext", f.mock.port),
            format!("http://cat.test:{}{PREFIX}a.nnext?id=1", f.mock.port),
            format!("http://cat.test:{}{PREFIX}../Other/a.nnext", f.mock.port),
        ] {
            e.url = url.clone();
            let r = tauri::async_runtime::block_on(client.package(&e));
            assert_eq!(kind(r), "malformed", "{url}");
        }
        assert!(f.mock.lines().is_empty());
    }

    #[test]
    fn a_package_left_by_an_earlier_session_is_removed_when_the_app_starts() {
        let f = Fixture::new();
        f.open().unwrap();
        let p = f.prepare().unwrap();
        assert!(Path::new(&p.path).exists());
        // The app is closed while the review is open: nothing called `discard`. A new run starts.
        let again = Fixture::state_for(&f.base, &TestKey::from_seed(7), &f.mock, f.data.path());
        assert!(!Path::new(&p.path).exists());
        assert_eq!(
            std::fs::read_dir(again.downloads_dir()).map_or(0, |d| d.count()),
            0
        );
    }

    #[test]
    fn an_entry_that_breaks_a_rule_is_listed_as_skipped_and_the_rest_works() {
        let f = Fixture::new();
        let pkg = package("1.0.0", &["editor.read", "ui"]);
        let good = f.entry("1.0.0", &pkg, &["editor.read", "ui"]);
        let mut bad = f.entry("1.0.0", &pkg, &["editor.read", "ui"]);
        bad["id"] = json!("com.example.bad");
        bad["name"] = json!("Wor\u{202E}d");
        let mut look_alike = f.entry("1.0.0", &pkg, &["editor.read", "ui"]);
        look_alike["id"] = json!("com.example.lookalike");
        look_alike["name"] = json!("W\u{43E}rd");
        let idx = f.index_bytes(1000, vec![good, bad, look_alike]);
        f.mock
            .set(&format!("{PREFIX}index.json"), Reply::Ok(idx.clone()));
        f.mock.set(
            &format!("{PREFIX}index.json.minisig"),
            Reply::Ok(f.key.sign(&idx, &comment(1000, DATE)).into_bytes()),
        );
        let l = f.open().unwrap();
        assert_eq!(l.extensions.len(), 2);
        assert_eq!(l.skipped.len(), 1);
        assert_eq!(l.skipped[0].id, "com.example.bad");
        let flagged: Vec<_> = l
            .extensions
            .iter()
            .map(|e| (e.entry.id.as_str(), e.mixed_script))
            .collect();
        assert_eq!(flagged, vec![(ID, false), ("com.example.lookalike", true)]);
        assert!(f.prepare().is_ok(), "the good entry still installs");
    }

    #[test]
    fn the_record_belongs_to_the_key() {
        // An index under key A is seen; the app is then built with key B (a new key in a new version): B's catalogue works.
        let f = Fixture::new();
        f.publish(
            5000,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        f.open().unwrap();
        let b = Fixture::with_key(TestKey::from_seed(9), TestKey::from_seed(9));
        b.publish(
            10,
            &package("1.0.0", &["editor.read", "ui"]),
            &["editor.read", "ui"],
        );
        // Same data folder, other key and other mock server.
        let state = Fixture::state_for(&b.base, &TestKey::from_seed(9), &b.mock, f.data.path());
        let l = tauri::async_runtime::block_on(state.open(APP)).unwrap();
        assert_eq!(l.index_version, 10);
        // Key A's record is untouched.
        assert_eq!(f.seen(), 5000);
    }

    #[test]
    fn discard_only_removes_what_was_downloaded() {
        let f = Fixture::new();
        f.open().unwrap();
        let p = f.prepare().unwrap();
        let outside = f.data.path().join("keep.nnext");
        std::fs::write(&outside, b"x").unwrap();
        f.state.discard(&outside.to_string_lossy());
        f.state.discard(&format!(
            "{}/../keep.nnext",
            f.state.downloads_dir().display()
        ));
        assert!(outside.exists());
        assert!(Path::new(&p.path).exists());
        f.state.discard(&p.path);
        assert!(!Path::new(&p.path).exists());
        // A second prepare replaces the folder's contents rather than piling up.
        let _ = f.prepare().unwrap();
        let _ = f.prepare().unwrap();
        assert_eq!(f.downloads(), 1);
    }

    #[test]
    fn the_page_policy_has_no_network_entry_for_the_catalogue() {
        // The webview never fetches from the catalogue, so its policy must not name the host (docs/extensions.md).
        let conf = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json"))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&conf).unwrap();
        let csp = v["app"]["security"]["csp"].as_str().unwrap();
        let host = nimble_core::catalog::CATALOG_BASE_URL
            .trim_start_matches("https://")
            .split('/')
            .next()
            .unwrap();
        assert!(!csp.contains(host), "{csp}");
        let connect = csp
            .split(';')
            .find(|d| d.trim().starts_with("connect-src"))
            .unwrap();
        assert!(!connect.contains("http://") || connect.contains("http://ipc.localhost"));
        assert!(!connect.contains("https:"), "{connect}");
    }
}
