//! Serves the documents of sandboxed extensions from their own URI scheme (`nnext`).
//!
//! An iframe with `srcdoc` inherits the CSP of the app page, so its inline scripts would be blocked in a
//! release build. A document loaded from this scheme carries its own CSP header instead, and the app CSP only
//! names the scheme in `frame-src`; the app itself never needs `'unsafe-inline'` for scripts.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;
use tauri::http::{header, Response, StatusCode};

pub const SCHEME: &str = "nnext";

/// The CSP of every sandbox document: no network, no frames, no media; only inline script and blob workers.
///
/// The extension's script runs in a dedicated Web Worker started from a `blob:` URL, and a worker has no WebRTC
/// and no DOM (see docs/extensions.md). The worker inherits this policy, so `fetch`, `WebSocket`, `importScripts`
/// and the like are blocked inside it too. Keep this equal to `SANDBOX_CSP` in src/ext/protocol.ts (a test checks).
pub const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; worker-src blob:";

/// The CSP of an extension panel document (see `src/ext/panelDoc.ts` and docs/extensions.md).
///
/// A panel shows HTML and CSS from the extension, and no script of the extension ever runs in it. The only script is the
/// panel bootstrap of the app, pinned by its hash (`script-src`), so inline event handlers, `javascript:` URLs, `eval`
/// and any `<script>` in the extension's markup are refused. Everything that loads or sends something is `'none'`
/// (explicitly, not only through `default-src`, so a reader does not have to know the fallback chain), and frames,
/// workers, forms and `<base>` are shut for good: a window that can make a child frame can get `RTCPeerConnection` back
/// from it, and CSP does not govern WebRTC (NN-02). Only inline styles are allowed, so the markup can be styled.
/// Keep this equal to `PANEL_CSP` in src/ext/panelDoc.ts (a test checks, and checks the hash against the bootstrap).
pub const PANEL_CSP: &str = "default-src 'none'; script-src 'sha256-boO7QWi7mJ9EO5O5qZ0xnrwy5NUt44JNS3mkmMIvmSc='; style-src 'unsafe-inline'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none'; manifest-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; form-action 'none'; base-uri 'none'";

/// Which kind of sandbox document is staged: it decides the policy it is served with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    /// The iframe of an extension's worker: inline script and blob workers.
    Worker,
    /// The document of an extension panel: markup only, one pinned script.
    Panel,
}

impl DocKind {
    pub fn parse(kind: Option<&str>) -> Option<DocKind> {
        match kind {
            None | Some("worker") => Some(DocKind::Worker),
            Some("panel") => Some(DocKind::Panel),
            Some(_) => None,
        }
    }

    pub fn csp(self) -> &'static str {
        match self {
            DocKind::Worker => CSP,
            DocKind::Panel => PANEL_CSP,
        }
    }
}

#[derive(Default)]
pub struct SandboxDocs {
    docs: Mutex<HashMap<String, (String, DocKind)>>,
}

impl SandboxDocs {
    /// Stores a document and returns the unguessable id it is served under.
    pub fn stage(&self, html: String, kind: DocKind) -> String {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(self.docs.lock().unwrap().len());
        let id = format!("{:016x}", h.finish());
        self.docs.lock().unwrap().insert(id.clone(), (html, kind));
        id
    }

    pub fn release(&self, id: &str) {
        self.docs.lock().unwrap().remove(id);
    }

    /// The response for a request path such as `/<id>`; anything but a staged document is a 404.
    pub fn respond(&self, path: &str) -> Response<Vec<u8>> {
        let id = path.trim_start_matches('/');
        match self.docs.lock().unwrap().get(id) {
            Some((html, kind)) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header("Content-Security-Policy", kind.csp())
                .header("X-Content-Type-Options", "nosniff")
                .header(header::CACHE_CONTROL, "no-store")
                .body(html.clone().into_bytes())
                .unwrap(),
            None => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header("Content-Security-Policy", CSP)
                .body(Vec::new())
                .unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_staged_documents_with_the_sandbox_csp() {
        let docs = SandboxDocs::default();
        let id = docs.stage("<p>hi</p>".into(), DocKind::Worker);
        let ok = docs.respond(&format!("/{id}"));
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.headers()["content-security-policy"], CSP);
        assert_eq!(ok.body(), b"<p>hi</p>");
        assert_eq!(docs.respond("/nope").status(), StatusCode::NOT_FOUND);
        assert_eq!(docs.respond("/").status(), StatusCode::NOT_FOUND);
        docs.release(&id);
        assert_eq!(
            docs.respond(&format!("/{id}")).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn ids_are_distinct() {
        let docs = SandboxDocs::default();
        let a = docs.stage("a".into(), DocKind::Worker);
        let b = docs.stage("b".into(), DocKind::Panel);
        assert_ne!(a, b);
    }

    fn directives() -> HashMap<&'static str, Vec<&'static str>> {
        CSP.split(';')
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect::<Vec<_>>())
            })
            .collect()
    }

    #[test]
    fn the_csp_allows_no_network_and_no_frames() {
        for bad in [
            "connect-src",
            "frame-src",
            "img-src",
            "https:",
            "http:",
            "*",
            "'self'",
            "data:",
        ] {
            assert!(!CSP.contains(bad), "{bad}");
        }
        assert!(CSP.starts_with("default-src 'none'"));
    }

    #[test]
    fn the_csp_opens_nothing_but_inline_script_and_blob_workers() {
        let d = directives();
        assert_eq!(d.len(), 3, "{CSP}");
        assert_eq!(d["default-src"], ["'none'"]);
        assert_eq!(d["script-src"], ["'unsafe-inline'"]);
        assert_eq!(d["worker-src"], ["blob:"]);
    }

    fn panel_directives() -> HashMap<&'static str, Vec<&'static str>> {
        PANEL_CSP
            .split(';')
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect::<Vec<_>>())
            })
            .collect()
    }

    #[test]
    fn panels_are_served_with_the_panel_policy() {
        let docs = SandboxDocs::default();
        let id = docs.stage("<p>panel</p>".into(), DocKind::Panel);
        let ok = docs.respond(&format!("/{id}"));
        assert_eq!(ok.headers()["content-security-policy"], PANEL_CSP);
        assert_ne!(PANEL_CSP, CSP);
        assert_eq!(DocKind::parse(None), Some(DocKind::Worker));
        assert_eq!(DocKind::parse(Some("panel")), Some(DocKind::Panel));
        assert_eq!(DocKind::parse(Some("other")), None);
    }

    #[test]
    fn the_panel_csp_opens_nothing_but_inline_style_and_one_pinned_script() {
        let d = panel_directives();
        assert_eq!(d["default-src"], ["'none'"]);
        assert_eq!(d["style-src"], ["'unsafe-inline'"]);
        assert_eq!(d["script-src"].len(), 1);
        assert!(d["script-src"][0].starts_with("'sha256-") && d["script-src"][0].ends_with('\''));
        for name in [
            "connect-src",
            "img-src",
            "font-src",
            "media-src",
            "object-src",
            "manifest-src",
            "frame-src",
            "child-src",
            "worker-src",
            "form-action",
            "base-uri",
        ] {
            assert_eq!(d[name], ["'none'"], "{name}");
        }
        assert_eq!(d.len(), 14, "{PANEL_CSP}");
        for bad in [
            "'unsafe-eval'",
            "'self'",
            "*",
            "http:",
            "https:",
            "data:",
            "blob:",
            "ws:",
            "wss:",
            "nnext:",
        ] {
            assert!(!PANEL_CSP.contains(bad), "{bad}");
        }
    }
}
