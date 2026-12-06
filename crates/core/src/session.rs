//! Session storage: open tabs and their unsaved content live in the app data directory,
//! never next to the user's files.

use crate::encoding::TextEncoding;
use crate::eol::Eol;
use crate::fileio::{restrict_dir_to_user, write_private_atomic};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabMeta {
    pub id: String,
    pub path: Option<String>,
    pub title: String,
    pub encoding: Option<TextEncoding>,
    pub eol: Option<Eol>,
    pub language: Option<String>,
    pub dirty: bool,
    pub selection_anchor: usize,
    pub selection_head: usize,
    pub scroll_top: f64,
    pub scroll_left: f64,
    pub saved_mtime_ms: Option<i64>,
    /// 1-based numbers of bookmarked lines. Added after the first release: older sessions lack it.
    #[serde(default)]
    pub bookmarks: Vec<u32>,
    /// How a Markdown tab is shown: "edit", "split" or "read". Added in 0.4: older sessions lack it,
    /// and the frontend treats anything it does not know as "edit".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md_view: Option<String>,
    /// The encoding the file on disk has, as the tab last read or wrote it. It differs from `encoding` for a tab that was
    /// converted and not saved; "Compare with Saved Version" needs it after a restart. Older sessions lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_encoding: Option<TextEncoding>,
    /// The spell checking language the user picked for the tab: a dictionary id, or "off". Without it the tab follows
    /// the setting. Added in 0.5: older sessions lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spell_lang: Option<String>,
}

/// The two sides of the split view. Added in 0.5: older sessions lack it, and the front end checks every field against the
/// tabs before it uses them, so a session that was edited by hand opens as a single editor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitMeta {
    /// "right" (side by side) or "below" (stacked).
    pub orientation: String,
    /// The tab on the left or top side; the same id on both sides means two views of one tab.
    pub first: String,
    pub second: String,
    /// The side that has the focus: 0 for `first`, 1 for `second`.
    pub focus: u8,
    /// The share of the space the first side has, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub tabs: Vec<TabMeta>,
    pub active: Option<String>,
    /// A split of the wrong shape is left out; it never makes the tabs and their unsaved text unreadable.
    #[serde(
        default,
        deserialize_with = "lenient_split",
        skip_serializing_if = "Option::is_none"
    )]
    pub split: Option<SplitMeta>,
}

fn lenient_split<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<SplitMeta>, D::Error> {
    let v = <Option<serde_json::Value> as Deserialize>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// A restored tab: metadata plus the unsaved text when the tab was dirty or untitled.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RestoredTab {
    #[serde(flatten)]
    pub meta: TabMeta,
    /// `Some` for tabs whose content only exists in the session store.
    pub buffer: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestoredSession {
    pub tabs: Vec<RestoredTab>,
    pub active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitMeta>,
}

pub struct SessionStore {
    dir: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_doc(name: &str) -> bool {
    valid_id(name)
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open(dir, restrict_dir_to_user)
    }

    /// Creating the folders is required; narrowing who can read them is not: a data folder on a file system that
    /// refuses `chmod` (vfat, some network or FUSE mounts) or one owned by someone else must not stop the editor
    /// from starting and restoring the user's unsaved text, so a failure is only reported.
    fn open(dir: impl Into<PathBuf>, restrict: impl Fn(&Path, bool) -> Result<()>) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(dir.join("buffers"))?;
        // The buffers hold the text of unsaved tabs, in plain text: only the current user may get at them.
        for (folder, files) in [(dir.clone(), false), (dir.join("buffers"), true)] {
            if let Err(e) = restrict(&folder, files) {
                eprintln!(
                    "nimble-newt: could not restrict access to {}: {e}; continuing with the folder's existing permissions",
                    folder.display()
                );
            }
        }
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn buffer_path(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            return Err(Error::Msg(format!("invalid buffer id: {id}")));
        }
        Ok(self.dir.join("buffers").join(format!("{id}.txt")))
    }

    /// Stores the content of one unsaved tab.
    pub fn write_buffer(&self, id: &str, text: &str) -> Result<()> {
        write_private_atomic(&self.buffer_path(id)?, text.as_bytes())
    }

    pub fn read_buffer(&self, id: &str) -> Result<Option<String>> {
        match std::fs::read(self.buffer_path(id)?) {
            Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete_buffer(&self, id: &str) -> Result<()> {
        match std::fs::remove_file(self.buffer_path(id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes tab metadata and removes buffers that no tab refers to any more.
    pub fn write_meta(&self, meta: &SessionMeta) -> Result<()> {
        let json = serde_json::to_vec_pretty(meta)?;
        write_private_atomic(&self.dir.join("session.json"), &json)?;
        let keep: std::collections::HashSet<&str> =
            meta.tabs.iter().map(|t| t.id.as_str()).collect();
        for entry in std::fs::read_dir(self.dir.join("buffers"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(".txt") {
                if !keep.contains(id) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }

    /// Loads the session. A corrupt or missing file yields an empty session, never an error:
    /// the editor must always start.
    pub fn load(&self) -> RestoredSession {
        let meta: SessionMeta = std::fs::read(self.dir.join("session.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut tabs = Vec::new();
        for t in meta.tabs {
            if !valid_id(&t.id) {
                continue;
            }
            let buffer = self.read_buffer(&t.id).ok().flatten();
            // An untitled tab whose buffer is gone has nothing left to restore.
            if t.path.is_none() && buffer.is_none() {
                continue;
            }
            tabs.push(RestoredTab { meta: t, buffer });
        }
        let active = meta.active.filter(|a| tabs.iter().any(|t| &t.meta.id == a));
        // Both sides must name tabs that were restored; anything else is dropped here rather than trusted.
        let split = meta.split.filter(|s| {
            [&s.first, &s.second]
                .iter()
                .all(|id| tabs.iter().any(|t| &t.meta.id == *id))
        });
        RestoredSession {
            tabs,
            active,
            split,
        }
    }

    /// Small JSON documents owned by the frontend (settings, recent files).
    pub fn read_doc(&self, name: &str) -> Result<Option<String>> {
        if !valid_doc(name) {
            return Err(Error::Msg(format!("invalid document name: {name}")));
        }
        match std::fs::read_to_string(self.dir.join(format!("{name}.json"))) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write_doc(&self, name: &str, json: &str) -> Result<()> {
        if !valid_doc(name) {
            return Err(Error::Msg(format!("invalid document name: {name}")));
        }
        serde_json::from_str::<serde_json::Value>(json)?;
        write_private_atomic(&self.dir.join(format!("{name}.json")), json.as_bytes())
    }
}

/// Convenience for loading a buffer map in tests and tools.
pub fn buffers_of(s: &RestoredSession) -> HashMap<&str, &str> {
    s.tabs
        .iter()
        .filter_map(|t| t.buffer.as_deref().map(|b| (t.meta.id.as_str(), b)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str, path: Option<&str>, dirty: bool) -> TabMeta {
        TabMeta {
            id: id.into(),
            path: path.map(Into::into),
            title: id.into(),
            dirty,
            ..Default::default()
        }
    }

    #[test]
    fn untitled_and_dirty_content_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = SessionStore::new(dir.path()).unwrap();
            s.write_buffer("t1", "Untitled draft\nline 2").unwrap();
            s.write_buffer("t2", "edited but unsaved").unwrap();
            s.write_meta(&SessionMeta {
                tabs: vec![
                    tab("t1", None, true),
                    tab("t2", Some("/tmp/x.txt"), true),
                    tab("t3", Some("/tmp/y.txt"), false),
                ],
                active: Some("t2".into()),
                ..Default::default()
            })
            .unwrap();
        }
        let s = SessionStore::new(dir.path()).unwrap();
        let r = s.load();
        assert_eq!(r.tabs.len(), 3);
        assert_eq!(r.active.as_deref(), Some("t2"));
        let b = buffers_of(&r);
        assert_eq!(b["t1"], "Untitled draft\nline 2");
        assert_eq!(b["t2"], "edited but unsaved");
        assert!(!b.contains_key("t3"));
    }

    #[test]
    fn unreferenced_buffers_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        s.write_buffer("gone", "x").unwrap();
        s.write_buffer("kept", "y").unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("kept", None, true)],
            active: None,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.read_buffer("gone").unwrap(), None);
        assert_eq!(s.read_buffer("kept").unwrap().as_deref(), Some("y"));
    }

    #[test]
    fn corrupt_session_file_gives_empty_session() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        std::fs::write(dir.path().join("session.json"), "{ not json").unwrap();
        assert!(s.load().tabs.is_empty());
    }

    #[test]
    fn untitled_tab_without_buffer_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("a", None, true)],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        let r = s.load();
        assert!(r.tabs.is_empty());
        assert_eq!(r.active, None);
    }

    #[test]
    fn path_traversal_ids_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        assert!(s.write_buffer("../evil", "x").is_err());
        assert!(s.read_doc("../settings").is_err());
    }

    #[test]
    fn docs_round_trip_and_validate_json() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        assert_eq!(s.read_doc("settings").unwrap(), None);
        s.write_doc("settings", "{\"fontSize\":14}").unwrap();
        assert_eq!(
            s.read_doc("settings").unwrap().as_deref(),
            Some("{\"fontSize\":14}")
        );
        assert!(s.write_doc("settings", "nope").is_err());
    }

    #[test]
    fn sessions_from_the_first_release_still_load() {
        // Exactly what version 0.1.0 wrote: no `bookmarks` field.
        let old = r#"{"tabs":[{"id":"a","path":"/p","title":"p","encoding":"UTF-8","eol":"LF","language":null,"dirty":false,
            "selectionAnchor":3,"selectionHead":4,"scrollTop":1.5,"scrollLeft":0.0,"savedMtimeMs":99}],"active":"a"}"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("session.json"), old).unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let r = s.load();
        assert_eq!(r.tabs.len(), 1);
        assert_eq!(r.tabs[0].meta.selection_head, 4);
        assert!(r.tabs[0].meta.bookmarks.is_empty());
        assert_eq!(r.tabs[0].meta.md_view, None);
    }

    #[test]
    fn the_disk_encoding_of_a_converted_tab_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mut t = tab("a", Some("/p/a.txt"), true);
        t.encoding = Some(TextEncoding::Windows1252);
        t.disk_encoding = Some(TextEncoding::Utf8);
        s.write_meta(&SessionMeta {
            tabs: vec![t.clone()],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        let raw = std::fs::read_to_string(dir.path().join("session.json")).unwrap();
        assert!(raw.contains("\"diskEncoding\": \"UTF-8\""), "{raw}");
        let loaded = &s.load().tabs[0].meta;
        assert_eq!(loaded.encoding, Some(TextEncoding::Windows1252));
        assert_eq!(loaded.disk_encoding, Some(TextEncoding::Utf8));
        // A session written before the field existed has none.
        let old = r#"{"tabs":[{"id":"a","path":"/p","title":"p","encoding":"UTF-8","eol":"LF","language":null,"dirty":false,
            "selectionAnchor":0,"selectionHead":0,"scrollTop":0.0,"scrollLeft":0.0,"savedMtimeMs":1}],"active":"a"}"#;
        std::fs::write(dir.path().join("session.json"), old).unwrap();
        assert_eq!(s.load().tabs[0].meta.disk_encoding, None);
    }

    #[test]
    fn the_spell_language_of_a_tab_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mut t = tab("a", Some("/p/notes.md"), false);
        t.spell_lang = Some("nb".into());
        s.write_meta(&SessionMeta {
            tabs: vec![t],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        let raw = std::fs::read_to_string(dir.path().join("session.json")).unwrap();
        assert!(raw.contains("\"spellLang\": \"nb\""), "{raw}");
        assert_eq!(s.load().tabs[0].meta.spell_lang.as_deref(), Some("nb"));
        // A tab without a choice writes nothing, and a session from before the field has none.
        let t = tab("a", Some("/p/notes.md"), false);
        s.write_meta(&SessionMeta {
            tabs: vec![t],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        let raw = std::fs::read_to_string(dir.path().join("session.json")).unwrap();
        assert!(!raw.contains("spellLang"), "{raw}");
        assert_eq!(s.load().tabs[0].meta.spell_lang, None);
    }

    #[test]
    fn markdown_view_round_trips_as_md_view() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mut t = tab("a", Some("/p/readme.md"), false);
        t.md_view = Some("read".into());
        s.write_meta(&SessionMeta {
            tabs: vec![t.clone()],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        let raw = std::fs::read_to_string(dir.path().join("session.json")).unwrap();
        assert!(raw.contains("\"mdView\": \"read\""), "{raw}");
        assert_eq!(s.load().tabs[0].meta, t);
    }

    #[test]
    fn bookmarks_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mut t = tab("a", Some("/p"), false);
        t.bookmarks = vec![2, 40];
        s.write_meta(&SessionMeta {
            tabs: vec![t],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.load().tabs[0].meta.bookmarks, vec![2, 40]);
    }

    #[cfg(unix)]
    #[test]
    fn the_session_folder_and_its_files_are_for_the_current_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let s = SessionStore::new(&root).unwrap();
        s.write_buffer("t1", "private draft").unwrap();
        s.write_doc("bookmarks", "{}").unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("t1", None, true)],
            active: Some("t1".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("buffers")), 0o700);
        assert_eq!(mode(&root.join("buffers").join("t1.txt")), 0o600);
        assert_eq!(mode(&root.join("session.json")), 0o600);
        assert_eq!(mode(&root.join("bookmarks.json")), 0o600);
    }

    #[test]
    fn a_folder_that_cannot_be_restricted_does_not_stop_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let refuse =
            |_: &Path, _: bool| -> Result<()> { Err(Error::Msg("Operation not permitted".into())) };
        let s = SessionStore::open(dir.path().join("data"), refuse).unwrap();
        // The store works as before: buffers and metadata are written and read back.
        s.write_buffer("t1", "unsaved text").unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("t1", None, true)],
            active: Some("t1".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            s.read_buffer("t1").unwrap().as_deref(),
            Some("unsaved text")
        );
        // The real narrowing on a folder that does not exist is an error for the caller to report, not a panic.
        assert!(
            restrict_dir_to_user(&dir.path().join("missing"), true).is_err() || cfg!(not(unix))
        );
    }

    #[cfg(unix)]
    #[test]
    fn buffers_from_an_older_version_are_narrowed_at_start() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let buffers = dir.path().join("buffers");
        std::fs::create_dir_all(&buffers).unwrap();
        let old = buffers.join("t1.txt");
        std::fs::write(&old, "from 0.4.0").unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&buffers, std::fs::Permissions::from_mode(0o755)).unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&buffers), 0o700);
        assert_eq!(mode(&old), 0o600);
        assert_eq!(s.read_buffer("t1").unwrap().as_deref(), Some("from 0.4.0"));
    }

    #[test]
    fn cursor_and_scroll_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        let mut t = tab("a", Some("/p"), false);
        t.selection_anchor = 5;
        t.selection_head = 9;
        t.scroll_top = 120.5;
        s.write_meta(&SessionMeta {
            tabs: vec![t.clone()],
            active: Some("a".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.load().tabs[0].meta, t);
    }

    fn split(first: &str, second: &str) -> SplitMeta {
        SplitMeta {
            orientation: "right".into(),
            first: first.into(),
            second: second.into(),
            focus: 1,
            ratio: Some(40.0),
        }
    }

    #[test]
    fn the_two_sides_of_a_split_round_trip_with_unsaved_text_on_both() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        s.write_buffer("a", "left, not saved").unwrap();
        s.write_buffer("b", "right, not saved").unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![
                tab("a", Some("/p/a.txt"), true),
                tab("b", Some("/p/b.txt"), true),
            ],
            active: Some("b".into()),
            split: Some(split("a", "b")),
        })
        .unwrap();
        let r = SessionStore::new(dir.path()).unwrap().load();
        assert_eq!(r.split, Some(split("a", "b")));
        let b = buffers_of(&r);
        assert_eq!((b["a"], b["b"]), ("left, not saved", "right, not saved"));
    }

    #[test]
    fn a_split_that_names_a_tab_that_is_gone_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("a", Some("/p/a.txt"), false)],
            active: Some("a".into()),
            split: Some(split("a", "gone")),
        })
        .unwrap();
        let r = s.load();
        assert_eq!(r.tabs.len(), 1);
        assert_eq!(r.split, None);
    }

    #[test]
    fn two_views_of_one_tab_are_a_valid_split() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        s.write_meta(&SessionMeta {
            tabs: vec![tab("a", Some("/p/a.txt"), false)],
            active: Some("a".into()),
            split: Some(split("a", "a")),
        })
        .unwrap();
        assert_eq!(s.load().split, Some(split("a", "a")));
    }

    #[test]
    fn sessions_without_a_split_and_a_broken_split_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionStore::new(dir.path()).unwrap();
        // What 0.4 wrote: no `split`.
        let old = r#"{"tabs":[{"id":"a","path":"/p","title":"p","encoding":"UTF-8","eol":"LF","language":null,"dirty":false,
            "selectionAnchor":0,"selectionHead":0,"scrollTop":0.0,"scrollLeft":0.0,"savedMtimeMs":1}],"active":"a"}"#;
        std::fs::write(dir.path().join("session.json"), old).unwrap();
        let r = s.load();
        assert_eq!((r.tabs.len(), r.split), (1, None));
        // A split of the wrong shape is left out; the tabs are still restored.
        let broken = old.replace(
            "\"active\":\"a\"",
            "\"active\":\"a\",\"split\":{\"orientation\":5}",
        );
        std::fs::write(dir.path().join("session.json"), broken).unwrap();
        let r = s.load();
        assert_eq!((r.tabs.len(), r.split), (1, None));
    }
}
