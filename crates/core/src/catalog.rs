//! The extension catalogue: what a signed index is allowed to say and how it is checked (docs/extensions.md,
//! "The catalogue"). This module has no network code; the app crate fetches the bytes and hands them over.
//!
//! The catalogue is a list of reviewed extension packages in a repository the author of the app curates. Two files
//! are fetched when the user opens it: `index.json` and `index.json.minisig`. The index says, for every package,
//! its id, version, permissions, where the package is and its SHA-256. The signature is a minisign signature (the
//! scheme of the Tauri updater) made with a key of its own, not the one that signs updates. The public key is
//! compiled into the app ([`CATALOG_PUBLIC_KEY`]).
//!
//! What is checked, in this order, before anything of the index is believed:
//! 1. both files are within their size limits;
//! 2. the signature is a valid minisign signature of exactly these bytes, made by the compiled-in key (a legacy,
//!    non-prehashed signature is refused), and the trusted comment is signed too;
//! 3. the trusted comment names the index version (`nn-catalog<TAB>index:N<TAB>generated:DATE`) and `index.json` says
//!    the same, so a signature cannot be paired with another index that has a higher number inside;
//! 4. the index version is not lower than the highest the app has seen (anti-rollback, see [`write_last_seen`]);
//! 5. every entry is valid and every package URL is a file under the catalogue's own address.
//!
//! A package is downloaded later, checked against the size and SHA-256 of its entry ([`check_package`]) and then goes
//! through the same review and install hash check as a package from a file.

use crate::extensions::{check_id, check_text, is_invisible, Manifest, MAX_PACKAGE_BYTES};
use crate::{Error, Result};
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use url::Url;

/// The public key of the catalogue index: the second line of the `.pub` file that `minisign -G` writes (a base64 string
/// that starts with `RW`), key id 81AA62B95B920723. A build with an unusable key (such as the old placeholder) says that the
/// catalogue is not set up and fetches nothing. It is not the key that signs updates.
pub const CATALOG_PUBLIC_KEY: &str = "RWQjB5JbuWKqgZQpBcOT8xJaYmCgocDIDACK6H0Ibk8pdVbqhLXM89vT";

/// Where the catalogue lives: the `catalog` branch of the catalogue repository, served by `raw.githubusercontent.com`
/// (generated and signed there by the repository's workflow, see docs/extensions.md). Everything the app fetches is a file
/// under this address and nothing else is ever requested. No redirects are followed, so this has to be the final address.
pub const CATALOG_BASE_URL: &str =
    "https://raw.githubusercontent.com/Ferdinand99/Nimble-Newt-Extensions/catalog/";
pub const INDEX_FILE: &str = "index.json";
pub const SIGNATURE_FILE: &str = "index.json.minisig";

pub const MAX_INDEX_BYTES: u64 = 512 * 1024;
pub const MAX_SIGNATURE_BYTES: u64 = 2 * 1024;
pub const MAX_ENTRIES: usize = 300;
const MAX_URL_LEN: usize = 512;
const SCHEMA: u32 = 1;
/// An index version is the build time in seconds. One more than a day ahead of this computer's clock is refused: a signed index
/// with a huge number (a mistake of the maintainer, or a stolen key) would otherwise raise the anti-rollback record so that no
/// genuine index is accepted again. The clock is used for nothing else: whether an index is *older* is decided only by the
/// record, never by the clock. A computer whose clock is more than a day behind is refused until the clock is right.
pub const MAX_VERSION_AHEAD_SECS: u64 = 86_400;
/// The first field of the trusted comment.
pub const COMMENT_TAG: &str = "nn-catalog";

/// What went wrong, in a form the interface can tell apart (`kind`) and a sentence for the details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// The app was built without the catalogue's public key.
    NotConfigured,
    /// A file is larger than its limit.
    TooLarge(String),
    /// There is a signature, but it is not a valid one for this index and this key.
    BadSignature,
    /// The signature file cannot be read as a minisign signature.
    Unsigned,
    /// The index is older than one this computer has seen before.
    Rollback { offered: u64, seen: u64 },
    /// The signed index is not a valid index.
    Malformed(String),
    /// A downloaded package is not the one the index describes.
    Package(String),
}

impl CatalogError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotConfigured => "notConfigured",
            Self::TooLarge(_) => "tooLarge",
            Self::BadSignature => "badSignature",
            Self::Unsigned => "unsigned",
            Self::Rollback { .. } => "rollback",
            Self::Malformed(_) => "malformed",
            Self::Package(_) => "package",
        }
    }
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => write!(f, "the catalogue is not set up in this build"),
            Self::TooLarge(what) => write!(f, "{what} is larger than the limit"),
            Self::BadSignature => write!(
                f,
                "the signature of the catalogue is not valid, so nothing from it was used"
            ),
            Self::Unsigned => write!(f, "the catalogue has no readable signature, so nothing from it was used"),
            Self::Rollback { offered, seen } => write!(
                f,
                "the catalogue is older than one seen before (version {offered}, seen {seen}), so it was not used"
            ),
            Self::Malformed(why) => write!(f, "the catalogue is not valid: {why}"),
            Self::Package(why) => write!(f, "the package does not match the catalogue: {why}"),
        }
    }
}

impl std::error::Error for CatalogError {}

fn malformed<T>(why: impl Into<String>) -> std::result::Result<T, CatalogError> {
    Err(CatalogError::Malformed(why.into()))
}

/// One package of the catalogue, as the signed index lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    /// The licence of the extension, an SPDX licence expression such as `MIT` or `Apache-2.0 OR MIT`. The catalogue's CI checks it
    /// against the SPDX list; the editor checks its form and shows it.
    pub license: String,
    pub version: String,
    #[serde(default)]
    pub min_app_version: Option<String>,
    /// Permission names. An unknown name does not make the index invalid (a newer catalogue may list extensions that
    /// need a newer app); the entry is then shown as unavailable ([`CatalogEntry::unsupported`]).
    pub permissions: Vec<String>,
    /// The `.nnext` file, an address under [`CATALOG_BASE_URL`].
    pub url: String,
    /// Lowercase hex SHA-256 of that file.
    pub sha256: String,
    /// Size of that file in bytes.
    pub size: u64,
}

/// Why an entry of a valid index cannot be installed by this version of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum Unsupported {
    /// It needs a newer app (the version it names).
    NewerApp(String),
    /// It asks for a permission this app does not know (the name).
    Permission(String),
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NewerApp(v) => write!(f, "needs Nimble Newt {v} or newer"),
            Self::Permission(p) => write!(
                f,
                "asks for the permission \"{p}\", which this version does not know"
            ),
        }
    }
}

impl CatalogEntry {
    /// Why this app cannot install the entry, or `None`: it needs a newer app, or a permission this app does not know.
    pub fn unsupported(&self, app_version: &str) -> Option<Unsupported> {
        if let (Some(min), Ok(app)) = (&self.min_app_version, semver::Version::parse(app_version)) {
            let mut app = app;
            app.pre = semver::Prerelease::EMPTY;
            app.build = semver::BuildMetadata::EMPTY;
            if semver::Version::parse(min).is_ok_and(|m| m > app) {
                return Some(Unsupported::NewerApp(min.clone()));
            }
        }
        const KNOWN: [&str; 6] = [
            "editor.read",
            "editor.write",
            "ui",
            "ui.panel",
            "clipboard.write",
            "storage",
        ];
        if let Some(p) = self
            .permissions
            .iter()
            .find(|p| !KNOWN.contains(&p.as_str()))
        {
            return Some(Unsupported::Permission(p.clone()));
        }
        None
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IndexFile {
    schema: u32,
    index_version: u64,
    generated: String,
    /// Each entry is read on its own, so that one that is not valid is skipped and does not take the others with it.
    extensions: Vec<serde_json::Value>,
}

/// An entry of the signed index that was left out because it breaks a rule (the signature covers it, so it is the curator's
/// mistake, not an attack); the interface says that some entries were skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedEntry {
    pub id: String,
    pub version: String,
    pub reason: String,
}

/// An index that passed every check of the module description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedIndex {
    pub index_version: u64,
    pub generated: String,
    pub extensions: Vec<CatalogEntry>,
    pub skipped: Vec<SkippedEntry>,
}

impl VerifiedIndex {
    pub fn find(&self, id: &str, version: &str) -> Option<&CatalogEntry> {
        self.extensions
            .iter()
            .find(|e| e.id == id && e.version == version)
    }
}

/// What a catalogue is trusted by: its key and its address. The app uses [`Trust::app`]; tests build their own.
#[derive(Debug, Clone)]
pub struct Trust {
    pub public_key: String,
    pub base_url: String,
}

impl Trust {
    pub fn app() -> Self {
        Self {
            public_key: CATALOG_PUBLIC_KEY.to_owned(),
            base_url: CATALOG_BASE_URL.to_owned(),
        }
    }

    /// Whether a key is in place at all (a build without one fetches nothing).
    pub fn is_configured(&self) -> bool {
        parse_key(&self.public_key).is_ok()
    }
}

fn parse_key(key: &str) -> std::result::Result<PublicKey, CatalogError> {
    let key = key.trim();
    if key.starts_with("REPLACE_WITH") {
        return Err(CatalogError::NotConfigured);
    }
    PublicKey::from_base64(key).map_err(|_| CatalogError::NotConfigured)
}

/// The version and date of a trusted comment, `nn-catalog<TAB>index:N<TAB>generated:DATE`; nothing else is accepted.
fn parse_comment(comment: &str) -> Option<(u64, String)> {
    let mut parts = comment.split('\t');
    if parts.next()? != COMMENT_TAG {
        return None;
    }
    let mut index = None;
    let mut generated = None;
    for part in parts {
        if let Some(v) = part.strip_prefix("index:") {
            if index.is_some()
                || v.is_empty()
                || v.len() > 18
                || !v.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            index = v.parse::<u64>().ok();
        } else {
            let v = part.strip_prefix("generated:")?;
            if generated.is_some() {
                return None;
            }
            generated = Some(v.to_owned());
        }
    }
    Some((index?, generated?))
}

/// Checks the index and its signature, in the order of the module description. `last_seen` is the highest index
/// version this computer has verified before (0 for none).
pub fn verify_index(
    trust: &Trust,
    index: &[u8],
    signature: &str,
    last_seen: u64,
) -> std::result::Result<VerifiedIndex, CatalogError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    verify_index_at(trust, index, signature, last_seen, now)
}

/// [`verify_index`] with the time (seconds since 1970) given, for the tests.
pub fn verify_index_at(
    trust: &Trust,
    index: &[u8],
    signature: &str,
    last_seen: u64,
    now: u64,
) -> std::result::Result<VerifiedIndex, CatalogError> {
    let key = parse_key(&trust.public_key)?;
    if index.len() as u64 > MAX_INDEX_BYTES {
        return Err(CatalogError::TooLarge("the index".into()));
    }
    if signature.len() as u64 > MAX_SIGNATURE_BYTES {
        return Err(CatalogError::TooLarge("the signature".into()));
    }
    let sig = Signature::decode(signature).map_err(|_| CatalogError::Unsigned)?;
    // `false`: only the prehashed form that `minisign -S` makes by default. The legacy form signs the bytes themselves.
    key.verify(index, &sig, false)
        .map_err(|_| CatalogError::BadSignature)?;
    let Some((signed_version, signed_date)) = parse_comment(sig.trusted_comment()) else {
        return malformed("the signed comment does not name an index version");
    };
    let text =
        std::str::from_utf8(index).map_err(|_| CatalogError::Malformed("not UTF-8".into()))?;
    let file: IndexFile =
        serde_json::from_str(text).map_err(|e| CatalogError::Malformed(e.to_string()))?;
    if file.schema != SCHEMA {
        return malformed(format!(
            "schema {} is not understood by this version",
            file.schema
        ));
    }
    if file.index_version != signed_version || file.generated != signed_date {
        return malformed("the index does not carry the version that was signed");
    }
    if file.index_version > now.saturating_add(MAX_VERSION_AHEAD_SECS) {
        return malformed("the index version is more than a day ahead of this computer's clock");
    }
    if file.index_version < last_seen {
        return Err(CatalogError::Rollback {
            offered: file.index_version,
            seen: last_seen,
        });
    }
    if file.generated.chars().count() > 40 || file.generated.chars().any(char::is_control) {
        return malformed("generated is not a date");
    }
    if file.extensions.len() > MAX_ENTRIES {
        return malformed(format!("more than {MAX_ENTRIES} entries"));
    }
    // The signature covers every entry, so an entry that breaks a rule is a mistake of the curator. It is left out and counted,
    // and the rest of the catalogue stays usable.
    let mut seen = HashSet::new();
    let mut extensions = Vec::new();
    let mut skipped = Vec::new();
    for raw in file.extensions {
        let name = |k: &str| {
            raw.get(k)
                .and_then(|v| v.as_str())
                .map_or_else(String::new, |s| printable(s, 80))
        };
        let (id, version) = (name("id"), name("version"));
        let entry = serde_json::from_value::<CatalogEntry>(raw)
            .map_err(|e| CatalogError::Malformed(e.to_string()))
            .and_then(|e| check_entry(&e, &trust.base_url).map(|()| e))
            .and_then(|e| {
                if seen.insert((e.id.clone(), e.version.clone())) {
                    Ok(e)
                } else {
                    malformed("it is listed twice")
                }
            });
        match entry {
            Ok(e) => extensions.push(e),
            Err(why) => skipped.push(SkippedEntry {
                id,
                version,
                reason: printable(
                    &match &why {
                        CatalogError::Malformed(m) => m.clone(),
                        other => other.to_string(),
                    },
                    200,
                ),
            }),
        }
    }
    Ok(VerifiedIndex {
        index_version: file.index_version,
        generated: file.generated,
        extensions,
        skipped,
    })
}

/// Text from the index for a message: no control or invisible characters, cut to `max` characters.
fn printable(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || is_invisible(c) {
                ' '
            } else {
                c
            }
        })
        .take(max)
        .collect()
}

/// Whether a name, author or description mixes the Latin, Cyrillic and Greek alphabets inside one word, which is how a name is made
/// to look like another one (a Cyrillic "о" in "Word"). The catalogue's list marks such an entry; the review screen shows the
/// manifest as it is.
pub fn mixes_scripts(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic()).any(|word| {
        let mut kinds = [false; 3];
        for c in word.chars() {
            match c as u32 {
                0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => kinds[0] = true,
                0x400..=0x52F => kinds[1] = true,
                0x370..=0x3FF | 0x1F00..=0x1FFF => kinds[2] = true,
                _ => {}
            }
        }
        kinds.iter().filter(|k| **k).count() > 1
    })
}

/// The key id of a minisign public key (the 8 bytes after the two-letter algorithm in the base64 line), as hex, or `None` when
/// the string is not a public key. The anti-rollback record is kept per key id.
pub fn key_id(public_key: &str) -> Option<String> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(public_key.trim())
        .ok()?;
    if raw.len() != 42 || &raw[..2] != b"Ed" {
        return None;
    }
    Some(raw[2..10].iter().map(|b| format!("{b:02x}")).collect())
}

fn check_entry(e: &CatalogEntry, base: &str) -> std::result::Result<(), CatalogError> {
    let field =
        |r: Result<()>| r.map_err(|err| CatalogError::Malformed(format!("{}: {err}", e.id)));
    field(check_id(&e.id))?;
    field(check_text("name", &e.name, 1, 60, false))?;
    field(check_text("description", &e.description, 0, 280, true))?;
    field(check_text("author", &e.author, 0, 80, false))?;
    if !is_license_text(&e.license) {
        return malformed(format!(
            "{}: license is not an SPDX licence expression",
            e.id
        ));
    }
    if semver::Version::parse(&e.version).is_err() {
        return malformed(format!("{}: version is not a semantic version", e.id));
    }
    if let Some(min) = &e.min_app_version {
        if semver::Version::parse(min).is_err() {
            return malformed(format!("{}: minAppVersion is not a semantic version", e.id));
        }
    }
    if e.permissions.len() > 12 {
        return malformed(format!("{}: too many permissions", e.id));
    }
    let mut perms = HashSet::new();
    for p in &e.permissions {
        if p.is_empty() || p.len() > 40 || !perms.insert(p.as_str()) {
            return malformed(format!("{}: permissions are not valid", e.id));
        }
    }
    check_url(base, &e.url).map_err(|why| CatalogError::Malformed(format!("{}: {why}", e.id)))?;
    if e.sha256.len() != 64
        || !e
            .sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return malformed(format!("{}: sha256 is not 64 lowercase hex digits", e.id));
    }
    if e.size == 0 || e.size > MAX_PACKAGE_BYTES {
        return malformed(format!("{}: size is not between 1 byte and 5 MB", e.id));
    }
    Ok(())
}

/// The form of an SPDX licence expression: letters, digits, dots, dashes, plus signs, brackets and single spaces, 1 to 128 characters,
/// no space at either end. Whether every id is on the SPDX list is checked by the catalogue's CI; this is only so that what is shown
/// is a plain licence text.
pub fn is_license_text(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s == s.trim()
        && !s.contains("  ")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '(' | ')' | '-' | ' '))
}

/// A request address must be a file under the catalogue's own address: same scheme, host and port, a path inside the
/// catalogue's folder, no user name, query or fragment, and written the way the URL parser would write it (so that `..` and
/// encoded dots cannot lead out of the folder). Everything the app requests passes this, the index files and packages alike.
pub fn check_under(base: &str, url: &str) -> std::result::Result<(), String> {
    if url.len() > MAX_URL_LEN {
        return Err("an address is too long".into());
    }
    let b = Url::parse(base).map_err(|_| "the catalogue address is not valid".to_string())?;
    let u = Url::parse(url).map_err(|_| "an address is not valid".to_string())?;
    if u.as_str() != url {
        return Err("an address is not in its plain form".into());
    }
    if u.scheme() != b.scheme()
        || u.host_str() != b.host_str()
        || u.port_or_known_default() != b.port_or_known_default()
    {
        return Err("an address is not the catalogue's address".into());
    }
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err("an address has a user name, query or fragment".into());
    }
    if !u.path().starts_with(b.path()) || u.path().len() == b.path().len() {
        return Err("an address is outside the catalogue's folder".into());
    }
    Ok(())
}

/// A package address: [`check_under`], and a `.nnext` file.
pub fn check_url(base: &str, url: &str) -> std::result::Result<(), String> {
    check_under(base, url)?;
    if !url.ends_with(".nnext") {
        return Err("a package address does not end in .nnext".into());
    }
    Ok(())
}

/// The downloaded file must be the one the entry describes: exactly its size and its SHA-256.
pub fn check_package(entry: &CatalogEntry, bytes: &[u8]) -> std::result::Result<(), CatalogError> {
    if bytes.len() as u64 != entry.size {
        return Err(CatalogError::Package(format!(
            "it is {} bytes, the catalogue says {}",
            bytes.len(),
            entry.size
        )));
    }
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    if hex != entry.sha256 {
        return Err(CatalogError::Package(
            "its SHA-256 is not the one in the signed index".into(),
        ));
    }
    Ok(())
}

/// The manifest inside a package must say what the signed entry says about id, version and permissions. (What the user is
/// asked to approve is the manifest, so a package whose manifest asks for more than the index promised is refused.)
pub fn check_manifest(
    entry: &CatalogEntry,
    manifest: &Manifest,
) -> std::result::Result<(), CatalogError> {
    if manifest.id != entry.id || manifest.version != entry.version {
        return Err(CatalogError::Package(format!(
            "the package is {} {}, the catalogue lists {} {}",
            manifest.id, manifest.version, entry.id, entry.version
        )));
    }
    let mut inside: Vec<String> = manifest
        .permissions
        .iter()
        .filter_map(|p| serde_json::to_value(p).ok()?.as_str().map(str::to_owned))
        .collect();
    let mut listed = entry.permissions.clone();
    inside.sort();
    listed.sort();
    if inside != listed {
        return Err(CatalogError::Package(
            "the permissions in the package are not the ones in the catalogue".into(),
        ));
    }
    Ok(())
}

// ---- anti-rollback ------------------------------------------------------------------------------

/// The record is kept per key id: if the key is ever replaced (a new key in a new version of the app), the highest version seen
/// under the old key must not block the catalogue of the new one.
#[derive(Default, Serialize, Deserialize)]
struct SeenFile {
    #[serde(default)]
    keys: BTreeMap<String, u64>,
}

fn read_seen(path: &Path) -> SeenFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<SeenFile>(&s).ok())
        .unwrap_or_default()
}

/// The highest index version verified on this computer under the key `key_id`, or 0 when there is none (or the file is
/// unreadable: the highest version cannot be lowered by what a failed read returns, because [`write_last_seen`] never lowers it).
pub fn read_last_seen(path: &Path, key_id: &str) -> u64 {
    read_seen(path).keys.get(key_id).copied().unwrap_or(0)
}

/// Remembers `version` as the highest seen under `key_id`, unless a higher one is on record. Written to a file of its own and
/// moved into place, so a crash leaves the old or the new file.
pub fn write_last_seen(path: &Path, key_id: &str, version: u64) -> Result<()> {
    let mut file = read_seen(path);
    if version <= file.keys.get(key_id).copied().unwrap_or(0) {
        return Ok(());
    }
    file.keys.insert(key_id.to_owned(), version);
    let text = serde_json::to_string(&file)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::from(e)
    })
}

// ---- test support ---------------------------------------------------------------------------------

/// Makes minisign signatures with a key that exists only inside a test run. Used by the tests of this crate and (through
/// the `testkit` feature) of the app crate. Nothing here is compiled into the app.
#[cfg(any(test, feature = "testkit"))]
pub mod testkit {
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn b64(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            out.push(if c.len() > 1 {
                T[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if c.len() > 2 {
                T[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }

    const IV: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    const SIGMA: [[usize; 16]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    ];

    fn compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
        let mut m = [0u64; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= t as u64;
        v[13] ^= (t >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
            v[d] = (v[d] ^ v[a]).rotate_right(32);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(24);
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
            v[d] = (v[d] ^ v[a]).rotate_right(16);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(63);
        }
        for r in 0..12 {
            let s = &SIGMA[r % 10];
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    }

    /// BLAKE2b with a 64-byte digest and no key (RFC 7693), which is what minisign hashes a file with before it signs.
    pub fn blake2b_512(data: &[u8]) -> [u8; 64] {
        let mut h = IV;
        h[0] ^= 0x0101_0000 ^ 64;
        let mut offset = 0usize;
        while data.len() - offset > 128 {
            let block: [u8; 128] = data[offset..offset + 128].try_into().unwrap();
            offset += 128;
            compress(&mut h, &block, offset as u128, false);
        }
        let mut block = [0u8; 128];
        let rest = &data[offset..];
        block[..rest.len()].copy_from_slice(rest);
        compress(&mut h, &block, data.len() as u128, true);
        let mut out = [0u8; 64];
        for (i, w) in h.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// A key pair made from a seed the test chooses (different seeds, different keys).
    pub struct TestKey {
        pair: Ed25519KeyPair,
        id: [u8; 8],
    }

    impl TestKey {
        pub fn from_seed(seed: u8) -> Self {
            let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
            Self {
                pair,
                id: [seed, 1, 2, 3, 4, 5, 6, 7],
            }
        }

        /// What goes into `Trust::public_key`: the base64 line of a minisign `.pub` file.
        pub fn public_key(&self) -> String {
            let mut raw = b"Ed".to_vec();
            raw.extend_from_slice(&self.id);
            raw.extend_from_slice(self.pair.public_key().as_ref());
            b64(&raw)
        }

        /// The text of a `.minisig` file for `data`, as `minisign -S -t <comment>` writes it (prehashed).
        pub fn sign(&self, data: &[u8], trusted_comment: &str) -> String {
            self.write(b"ED", self.pair.sign(&blake2b_512(data)), trusted_comment)
        }

        /// The legacy form of minisign (`-l`): the signature is over the bytes themselves and the algorithm is `Ed`. Valid, and
        /// refused by the app.
        pub fn sign_legacy(&self, data: &[u8], trusted_comment: &str) -> String {
            self.write(b"Ed", self.pair.sign(data), trusted_comment)
        }

        fn write(
            &self,
            algorithm: &[u8],
            sig: ring::signature::Signature,
            trusted_comment: &str,
        ) -> String {
            let mut raw = algorithm.to_vec();
            raw.extend_from_slice(&self.id);
            raw.extend_from_slice(sig.as_ref());
            let mut global = sig.as_ref().to_vec();
            global.extend_from_slice(trusted_comment.as_bytes());
            let global = self.pair.sign(&global);
            format!(
                "untrusted comment: signature from a test key\n{}\ntrusted comment: {}\n{}\n",
                b64(&raw),
                trusted_comment,
                b64(global.as_ref())
            )
        }
    }

    /// The comment `nn-catalog` signs: version and date, tab separated.
    pub fn comment(index_version: u64, generated: &str) -> String {
        format!(
            "{}\tindex:{index_version}\tgenerated:{generated}",
            super::COMMENT_TAG
        )
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::{blake2b_512, comment, TestKey};
    use super::*;
    use serde_json::json;

    const BASE: &str = "https://cat.example/Newt-Ext/";
    const DATE: &str = "2026-12-07T10:00:00Z";

    fn entry() -> serde_json::Value {
        let pkg = b"package bytes";
        let digest: String = Sha256::digest(pkg)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        json!({
            "id": "com.example.hello", "name": "Hello", "description": "Says hello.", "author": "Ada",
            "license": "MIT", "version": "1.0.0", "minAppVersion": "0.4.0", "permissions": ["editor.read", "ui"],
            "url": format!("{BASE}extensions/com.example.hello/1.0.0/com.example.hello-1.0.0.nnext"),
            "sha256": digest, "size": pkg.len(),
        })
    }

    fn index_json(version: u64, entries: Vec<serde_json::Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "schema": 1, "indexVersion": version, "generated": DATE, "extensions": entries,
        }))
        .unwrap()
    }

    fn trust(key: &TestKey) -> Trust {
        Trust {
            public_key: key.public_key(),
            base_url: BASE.into(),
        }
    }

    fn signed(key: &TestKey, version: u64, entries: Vec<serde_json::Value>) -> (Vec<u8>, String) {
        let idx = index_json(version, entries);
        let sig = key.sign(&idx, &comment(version, DATE));
        (idx, sig)
    }

    fn fails(r: std::result::Result<VerifiedIndex, CatalogError>) -> String {
        r.expect_err("expected a refusal").kind().to_string()
    }

    #[test]
    fn blake2b_matches_the_rfc_vector() {
        // RFC 7693, Appendix A: BLAKE2b-512("abc").
        let want = "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
                    7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923";
        let got: String = blake2b_512(b"abc")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(got, want);
        // More than one block, and exactly one block: the length and last-block handling.
        let long: String = blake2b_512(&[b'a'; 300])
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(long.len(), 128);
        assert_ne!(blake2b_512(&[b'a'; 128]), blake2b_512(&[b'a'; 129]));
    }

    #[test]
    fn a_valid_signed_index_is_accepted() {
        let key = TestKey::from_seed(7);
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        let v = verify_index(&trust(&key), &idx, &sig, 0).unwrap();
        assert_eq!(v.index_version, 1000);
        assert_eq!(v.generated, DATE);
        assert_eq!(v.extensions.len(), 1);
        assert!(v.find("com.example.hello", "1.0.0").is_some());
        assert!(v.find("com.example.hello", "2.0.0").is_none());
        // The same version again (a second visit) is fine; a higher one too.
        assert!(verify_index(&trust(&key), &idx, &sig, 1000).is_ok());
        assert!(verify_index(&trust(&key), &idx, &sig, 999).is_ok());
    }

    #[test]
    fn a_changed_index_is_refused() {
        let key = TestKey::from_seed(7);
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        let text = String::from_utf8(idx).unwrap().replace("Hello", "Hellp");
        assert_eq!(
            fails(verify_index(&trust(&key), text.as_bytes(), &sig, 0)),
            "badSignature"
        );
        let mut extra = index_json(1000, vec![entry()]);
        extra.push(b' ');
        assert_eq!(
            fails(verify_index(&trust(&key), &extra, &sig, 0)),
            "badSignature"
        );
    }

    #[test]
    fn another_key_is_refused() {
        let key = TestKey::from_seed(7);
        let other = TestKey::from_seed(8);
        let (idx, sig) = signed(&other, 1000, vec![entry()]);
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &sig, 0)),
            "badSignature"
        );
    }

    #[test]
    fn a_changed_trusted_comment_is_refused() {
        let key = TestKey::from_seed(7);
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        // Pair the signature of version 1000 with a comment that says 9999 (and an index that says 9999).
        let forged = sig.replace("index:1000", "index:9999");
        let idx2 = String::from_utf8(idx)
            .unwrap()
            .replace("1000", "9999")
            .into_bytes();
        assert_eq!(
            fails(verify_index(&trust(&key), &idx2, &forged, 0)),
            "badSignature"
        );
    }

    #[test]
    fn the_signed_version_must_be_the_one_in_the_index() {
        let key = TestKey::from_seed(7);
        // A genuine signature of the version-1000 index, over an index that says 2000 inside: the signature would not
        // match its bytes. Sign the 2000 index with the comment of 1000: both are signed, they just disagree.
        let idx = index_json(2000, vec![entry()]);
        let sig = key.sign(&idx, &comment(1000, DATE));
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &sig, 0)),
            "malformed"
        );
        // And a comment in the wrong shape.
        for bad in [
            "index:1",
            "nn-catalog\tindex:x\tgenerated:d",
            "nn-catalog\tgenerated:d",
            "other\tindex:1\tgenerated:d",
        ] {
            let sig = key.sign(&idx, bad);
            assert_eq!(
                fails(verify_index(&trust(&key), &idx, &sig, 0)),
                "malformed",
                "{bad}"
            );
        }
    }

    #[test]
    fn an_older_index_than_one_seen_is_refused() {
        let key = TestKey::from_seed(7);
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        let e = verify_index(&trust(&key), &idx, &sig, 1001).unwrap_err();
        assert_eq!(
            e,
            CatalogError::Rollback {
                offered: 1000,
                seen: 1001
            }
        );
    }

    #[test]
    fn no_signature_or_a_legacy_one_is_refused() {
        let key = TestKey::from_seed(7);
        let (idx, _) = signed(&key, 1000, vec![entry()]);
        for junk in ["", "hello", "untrusted comment: x\nnot base64!\n"] {
            assert_eq!(
                fails(verify_index(&trust(&key), &idx, junk, 0)),
                "unsigned",
                "{junk:?}"
            );
        }
    }

    /// A real legacy signature (minisign `-l`: Ed25519 over the bytes themselves, algorithm `Ed`, a valid signature of the
    /// trusted comment too). The library accepts it when it is told to allow legacy signatures, so a refusal here is the flag
    /// of `verify_index` and nothing else: a change to `allow_legacy = true` makes this test fail.
    #[test]
    fn a_valid_legacy_signature_is_refused() {
        let key = TestKey::from_seed(7);
        let idx = index_json(1000, vec![entry()]);
        let sig = key.sign_legacy(&idx, &comment(1000, DATE));
        let public = PublicKey::from_base64(&key.public_key()).unwrap();
        let parsed = Signature::decode(&sig).unwrap();
        assert!(
            public.verify(&idx, &parsed, true).is_ok(),
            "the probe is a valid legacy signature"
        );
        assert!(public.verify(&idx, &parsed, false).is_err());
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &sig, 0)),
            "badSignature"
        );
        // The same bytes signed the usual way are accepted.
        let ok = key.sign(&idx, &comment(1000, DATE));
        assert!(verify_index(&trust(&key), &idx, &ok, 0).is_ok());
    }

    #[test]
    fn oversize_files_are_refused() {
        let key = TestKey::from_seed(7);
        let big = vec![b' '; MAX_INDEX_BYTES as usize + 1];
        let sig = key.sign(&big, &comment(1, DATE));
        assert_eq!(fails(verify_index(&trust(&key), &big, &sig, 0)), "tooLarge");
        let (idx, _) = signed(&key, 1000, vec![entry()]);
        let long_sig = format!("{}{}", "x".repeat(MAX_SIGNATURE_BYTES as usize + 1), "\n");
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &long_sig, 0)),
            "tooLarge"
        );
    }

    #[test]
    fn a_build_without_a_key_fetches_and_trusts_nothing() {
        let key = TestKey::from_seed(7);
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        for k in ["REPLACE_WITH_CATALOG_PUBLIC_KEY", "", "not a key"] {
            let t = Trust {
                public_key: k.into(),
                base_url: BASE.into(),
            };
            assert!(!t.is_configured());
            assert_eq!(fails(verify_index(&t, &idx, &sig, 0)), "notConfigured");
        }
        assert!(trust(&key).is_configured());
        assert_eq!(Trust::app().base_url, CATALOG_BASE_URL);
    }

    #[test]
    fn the_app_has_the_real_ed25519_catalogue_key() {
        let app = Trust::app();
        assert!(
            app.is_configured(),
            "the catalogue key must be a usable minisign Ed25519 public key"
        );
        // minisign prints this id as 81AA62B95B920723 (the bytes in the other order).
        assert_eq!(key_id(&app.public_key).as_deref(), Some("2307925bb962aa81"));
    }

    #[test]
    fn entries_are_validated() {
        let key = TestKey::from_seed(7);
        let with = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut e = entry();
            f(&mut e);
            e
        };
        let mut cases: Vec<(&str, serde_json::Value)> = vec![
            ("id", with(&|e| e["id"] = json!("Bad Id"))),
            ("name", with(&|e| e["name"] = json!(""))),
            ("version", with(&|e| e["version"] = json!("1.0"))),
            ("min", with(&|e| e["minAppVersion"] = json!("x"))),
            ("sha short", with(&|e| e["sha256"] = json!("abc"))),
            ("sha upper", with(&|e| e["sha256"] = json!("A".repeat(64)))),
            ("size zero", with(&|e| e["size"] = json!(0))),
            (
                "size big",
                with(&|e| e["size"] = json!(MAX_PACKAGE_BYTES + 1)),
            ),
            (
                "perm dup",
                with(&|e| e["permissions"] = json!(["ui", "ui"])),
            ),
            ("extra field", with(&|e| e["script"] = json!("x"))),
            ("bell in name", with(&|e| e["name"] = json!("a\u{7}b"))),
            ("blank name", with(&|e| e["name"] = json!("   "))),
            (
                "tab in description",
                with(&|e| e["description"] = json!("a\tb")),
            ),
            (
                "zero-width space",
                with(&|e| e["name"] = json!("Word\u{200B}Count")),
            ),
            (
                "right-to-left override",
                with(&|e| e["author"] = json!("Ada \u{202E}exe.txt")),
            ),
            (
                "line separator",
                with(&|e| e["description"] = json!("a\u{2028}b")),
            ),
            (
                "byte-order mark",
                with(&|e| e["name"] = json!("\u{FEFF}Hello")),
            ),
            ("wrong type", with(&|e| e["size"] = json!("big"))),
            (
                "no licence",
                with(&|e| {
                    e.as_object_mut().unwrap().remove("license");
                }),
            ),
            ("an empty licence", with(&|e| e["license"] = json!(""))),
            (
                "a licence with a semicolon",
                with(&|e| e["license"] = json!("MIT; rm -rf")),
            ),
            (
                "a licence with a line break",
                with(&|e| {
                    e["license"] = json!(
                        "MIT
ISC"
                    )
                }),
            ),
            (
                "a licence that is too long",
                with(&|e| e["license"] = json!("M".repeat(129))),
            ),
        ];
        for url in [
            "http://cat.example/Newt-Ext/extensions/a.nnext",
            "https://evil.example/Newt-Ext/extensions/a.nnext",
            "https://cat.example/Other/a.nnext",
            "https://cat.example/Newt-Ext/../Other/a.nnext",
            "https://cat.example/Newt-Ext/%2e%2e/Other/a.nnext",
            "https://cat.example/Newt-Ext/a.nnext?x=1",
            "https://cat.example/Newt-Ext/a.nnext#x",
            "https://user@cat.example/Newt-Ext/a.nnext",
            "https://cat.example:8443/Newt-Ext/a.nnext",
            "https://cat.example/Newt-Ext/a.zip",
            "https://cat.example/Newt-Ext/",
            "https://cat.example/Newt-Ext/A.nnext ",
            "https://CAT.example/Newt-Ext/a.nnext",
            "file:///etc/passwd",
        ] {
            let mut e = entry();
            e["url"] = json!(url);
            cases.push((url, e));
        }
        for (name, e) in cases {
            let (idx, sig) = signed(&key, 1000, vec![e]);
            let r = verify_index(&trust(&key), &idx, &sig, 0);
            // A host in capitals is written in lower case by the parser, so it is "not in its plain form".
            // The entry is left out and counted; nothing else is lost.
            let v = r.unwrap_or_else(|e| panic!("{name}: the whole index was refused: {e}"));
            assert!(v.extensions.is_empty(), "{name} was listed");
            assert_eq!(v.skipped.len(), 1, "{name}");
        }
        // The same entry twice: the second is skipped.
        let (idx, sig) = signed(&key, 1000, vec![entry(), entry()]);
        let v = verify_index(&trust(&key), &idx, &sig, 0).unwrap();
        assert_eq!((v.extensions.len(), v.skipped.len()), (1, 1));
        assert!(v.skipped[0].reason.contains("twice"));
        // Too many entries.
        let many: Vec<_> = (0..=MAX_ENTRIES)
            .map(|i| {
                let mut e = entry();
                e["version"] = json!(format!("1.0.{i}"));
                e
            })
            .collect();
        let (idx, sig) = signed(&key, 1000, many);
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &sig, 0)),
            "malformed"
        );
        // A schema this version does not know.
        let idx = serde_json::to_vec(
            &json!({"schema": 2, "indexVersion": 5, "generated": DATE, "extensions": []}),
        )
        .unwrap();
        let sig = key.sign(&idx, &comment(5, DATE));
        assert_eq!(
            fails(verify_index(&trust(&key), &idx, &sig, 0)),
            "malformed"
        );
    }

    #[test]
    fn an_unknown_permission_or_a_newer_app_only_marks_the_entry() {
        let key = TestKey::from_seed(7);
        let mut e = entry();
        e["version"] = json!("1.0.1");
        e["permissions"] = json!(["editor.read", "network"]);
        let mut n = entry();
        n["version"] = json!("1.1.0");
        n["minAppVersion"] = json!("9.0.0");
        let (idx, sig) = signed(&key, 1000, vec![e, n, entry()]);
        let v = verify_index(&trust(&key), &idx, &sig, 0).unwrap();
        assert_eq!(
            v.extensions[0].unsupported("0.5.0"),
            Some(Unsupported::Permission("network".into()))
        );
        assert_eq!(
            v.extensions[1].unsupported("0.5.0"),
            Some(Unsupported::NewerApp("9.0.0".into()))
        );
        assert_eq!(
            serde_json::to_value(v.extensions[1].unsupported("0.5.0")).unwrap(),
            json!({ "kind": "newerApp", "detail": "9.0.0" })
        );
        assert!(v.extensions[1].unsupported("9.0.0").is_none());
        assert!(v.extensions[1].unsupported("9.0.0-beta.1").is_none());
        assert!(v.extensions[2].unsupported("0.5.0").is_none());
    }

    #[test]
    fn a_package_must_match_size_and_hash() {
        let e: CatalogEntry = serde_json::from_value(entry()).unwrap();
        assert!(check_package(&e, b"package bytes").is_ok());
        assert_eq!(
            check_package(&e, b"package bytez").unwrap_err().kind(),
            "package"
        );
        assert_eq!(
            check_package(&e, b"package byte").unwrap_err().kind(),
            "package"
        );
        assert_eq!(check_package(&e, b"").unwrap_err().kind(), "package");
    }

    fn manifest(perms: serde_json::Value) -> Manifest {
        serde_json::from_value(json!({
            "id": "com.example.hello", "name": "Hello", "version": "1.0.0", "main": "main.js", "permissions": perms,
        }))
        .unwrap()
    }

    #[test]
    fn the_manifest_must_match_the_entry() {
        let e: CatalogEntry = serde_json::from_value(entry()).unwrap();
        assert!(check_manifest(&e, &manifest(json!(["ui", "editor.read"]))).is_ok());
        for bad in [
            json!(["ui"]),
            json!(["ui", "editor.read", "storage"]),
            json!(["ui", "editor.write"]),
        ] {
            assert_eq!(
                check_manifest(&e, &manifest(bad)).unwrap_err().kind(),
                "package"
            );
        }
        let mut m = manifest(json!(["ui", "editor.read"]));
        m.version = "1.0.1".into();
        assert!(check_manifest(&e, &m).is_err());
        let mut m = manifest(json!(["ui", "editor.read"]));
        m.id = "com.example.other".into();
        assert!(check_manifest(&e, &m).is_err());
    }

    #[test]
    fn the_highest_version_seen_is_kept_and_never_lowered() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("catalog-state.json");
        assert_eq!(read_last_seen(&p, "aa"), 0);
        write_last_seen(&p, "aa", 500).unwrap();
        assert_eq!(read_last_seen(&p, "aa"), 500);
        write_last_seen(&p, "aa", 400).unwrap();
        assert_eq!(read_last_seen(&p, "aa"), 500);
        write_last_seen(&p, "aa", 600).unwrap();
        assert_eq!(read_last_seen(&p, "aa"), 600);
        assert!(!dir.path().join("catalog-state.tmp").exists());
        // The record belongs to the key: another key starts from nothing and does not disturb the first.
        assert_eq!(read_last_seen(&p, "bb"), 0);
        write_last_seen(&p, "bb", 7).unwrap();
        assert_eq!(
            (read_last_seen(&p, "aa"), read_last_seen(&p, "bb")),
            (600, 7)
        );
        // A damaged file reads as "nothing seen yet".
        std::fs::write(&p, "{").unwrap();
        assert_eq!(read_last_seen(&p, "aa"), 0);
    }

    #[test]
    fn the_key_id_is_read_from_the_public_key() {
        let a = TestKey::from_seed(7).public_key();
        let b = TestKey::from_seed(8).public_key();
        assert_eq!(key_id(&a).as_deref(), Some("0701020304050607"));
        assert_ne!(key_id(&a), key_id(&b));
        for bad in ["", "REPLACE_WITH_CATALOG_PUBLIC_KEY", "RWQ", "not base64!"] {
            assert_eq!(key_id(bad), None, "{bad}");
        }
    }

    /// A signed index with a huge version (a mistake, or a stolen key) must not be able to raise the record out of reach.
    #[test]
    fn an_index_version_far_ahead_of_the_clock_is_refused() {
        let key = TestKey::from_seed(7);
        let now = 1_765_100_000;
        let ok = |v: u64| {
            let (idx, sig) = signed(&key, v, vec![entry()]);
            verify_index_at(&trust(&key), &idx, &sig, 0, now)
        };
        assert!(ok(now).is_ok());
        assert!(ok(now + MAX_VERSION_AHEAD_SECS).is_ok());
        assert_eq!(fails(ok(now + MAX_VERSION_AHEAD_SECS + 1)), "malformed");
        assert_eq!(fails(ok(999_999_999_999_999_999)), "malformed");
        // Older is decided by the record alone: a clock far in the future does not make an index old.
        let (idx, sig) = signed(&key, 1000, vec![entry()]);
        assert!(verify_index_at(&trust(&key), &idx, &sig, 0, now * 100).is_ok());
    }

    #[test]
    fn one_bad_entry_does_not_take_the_others_with_it() {
        let key = TestKey::from_seed(7);
        let mut bad = entry();
        bad["id"] = json!("com.example.bad");
        bad["name"] = json!("Wor\u{200B}d");
        let mut good = entry();
        good["id"] = json!("com.example.good");
        let (idx, sig) = signed(&key, 1000, vec![bad, good]);
        let v = verify_index(&trust(&key), &idx, &sig, 0).unwrap();
        assert_eq!(v.extensions.len(), 1);
        assert_eq!(v.extensions[0].id, "com.example.good");
        assert_eq!(v.skipped.len(), 1);
        assert_eq!(v.skipped[0].id, "com.example.bad");
        assert!(
            v.skipped[0].reason.contains("invisible"),
            "{}",
            v.skipped[0].reason
        );
        // What goes into a message carries no control or invisible character.
        assert_eq!(printable("a\u{202E}b\nc", 10), "a b c");
    }

    #[test]
    fn invisible_and_direction_changing_characters_are_refused_in_texts() {
        for c in [
            '\u{AD}',
            '\u{200B}',
            '\u{202A}',
            '\u{202E}',
            '\u{2066}',
            '\u{2067}',
            '\u{2069}',
            '\u{2060}',
            '\u{2028}',
            '\u{2029}',
            '\u{FEFF}',
            '\u{E0041}',
            '\u{3164}',
        ] {
            let s = format!("a{c}b");
            assert!(
                check_text("name", &s, 1, 60, false).is_err(),
                "U+{:04X}",
                c as u32
            );
        }
        for ok in [
            "Hello",
            "می\u{200C}خواهم",
            "Dev \u{1F469}\u{200D}\u{1F4BB}",
            "שלום\u{200F}",
            "مرحبا\u{61C}",
            "a\u{200E}b",
            "Zażółć gęślą",
            "日本語のテキスト",
            "Привет",
            "emoji \u{1F600}",
            "a\u{FE0F}",
            "e\u{301}",
        ] {
            assert!(check_text("name", ok, 1, 60, false).is_ok(), "{ok}");
        }
        assert!(check_text("description", "line one\nline two", 0, 280, true).is_ok());
        assert!(check_text("description", "line one\r\nline two", 0, 280, true).is_err());
    }

    #[test]
    fn a_word_that_mixes_alphabets_is_flagged() {
        assert!(mixes_scripts("W\u{43E}rd Count")); // Cyrillic o inside a Latin word
        assert!(mixes_scripts("\u{3B1}lpha")); // Greek alpha
        for ok in [
            "Word Count",
            "\u{41F}\u{440}\u{438}\u{432}\u{435}\u{442}",
            "\u{3B1}\u{3B2}\u{3B3}",
            "Word \u{41F}\u{440}\u{438}\u{432}\u{435}\u{442}",
            "caf\u{E9}",
            "\u{65E5}\u{672C}\u{8A9E}",
            "",
        ] {
            assert!(!mixes_scripts(ok), "{ok}");
        }
    }

    /// The signatures of the real `minisign` program (the one the catalogue's workflow uses) are accepted, and the
    /// ones made by the test key above are the same format. Needs the program; CI sets `NN_REQUIRE_MINISIGN`.
    #[test]
    fn a_signature_made_by_the_minisign_program_is_accepted() {
        use std::process::Command;
        let have = Command::new("minisign").arg("-v").output().is_ok();
        if !have {
            assert!(
                std::env::var_os("NN_REQUIRE_MINISIGN").is_none(),
                "minisign is required here but not installed"
            );
            eprintln!("skipped: minisign is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n);
        let run = |args: &[&std::ffi::OsStr]| {
            let out = Command::new("minisign").args(args).output().unwrap();
            assert!(
                out.status.success(),
                "minisign failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let s = |x: &std::path::Path| x.as_os_str().to_owned();
        // A key made for this test only, without a password.
        run(&[
            "-G".as_ref(),
            "-W".as_ref(),
            "-f".as_ref(),
            "-p".as_ref(),
            &s(&p("k.pub")),
            "-s".as_ref(),
            &s(&p("k.key")),
        ]);
        let public = std::fs::read_to_string(p("k.pub"))
            .unwrap()
            .lines()
            .nth(1)
            .unwrap()
            .to_owned();
        let idx = index_json(4242, vec![entry()]);
        std::fs::write(p("index.json"), &idx).unwrap();
        run(&[
            "-S".as_ref(),
            "-s".as_ref(),
            &s(&p("k.key")),
            "-m".as_ref(),
            &s(&p("index.json")),
            "-x".as_ref(),
            &s(&p("index.json.minisig")),
            "-t".as_ref(),
            comment(4242, DATE).as_ref(),
        ]);
        let sig = std::fs::read_to_string(p("index.json.minisig")).unwrap();
        let trust = Trust {
            public_key: public,
            base_url: BASE.into(),
        };
        let v = verify_index(&trust, &idx, &sig, 0).unwrap();
        assert_eq!(v.index_version, 4242);
        // The program's signature does not verify another index, nor under the test key.
        assert_eq!(
            fails(verify_index(
                &trust,
                &index_json(4243, vec![entry()]),
                &sig,
                0
            )),
            "badSignature"
        );
        let other = TestKey::from_seed(7);
        assert_eq!(
            fails(verify_index(&self::trust(&other), &idx, &sig, 0)),
            "badSignature"
        );
    }

    #[test]
    fn the_catalogue_address_is_a_plain_https_folder() {
        let u = Url::parse(CATALOG_BASE_URL).unwrap();
        assert_eq!(u.scheme(), "https");
        assert_eq!(u.host_str(), Some("raw.githubusercontent.com"));
        assert!(u.path().ends_with('/'));
        assert!(u.query().is_none() && u.fragment().is_none());
        assert_eq!(u.as_str(), CATALOG_BASE_URL);
    }
}
