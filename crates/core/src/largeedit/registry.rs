//! The large-file commands of the app (`lf_*`): the open documents by id, a cancellation flag per running operation, the
//! background indexer, and how failures are handed to the viewer. The Tauri shell (src-tauri) runs each of these on a
//! blocking thread; the end-to-end check runs the same functions through `examples/lf_bridge.rs`, so both go through
//! this code and nothing is written twice.

use super::{DiskState, EditLine, EditState, LargeDoc, Replaced, ReplacedAll, Saved, Undone};
use crate::encoding::TextEncoding;
use crate::largefile::{
    self, CancelRegistry, Direction, Hit, IndexOptions, IndexStatus, LargeQuery, LinesChunk,
    OpenInfo, SearchPos,
};
use crate::Error;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct Handle {
    doc: Arc<LargeDoc>,
    /// One cancellation flag per running search / count / replace / save, by the id the viewer picked.
    ops: CancelRegistry,
    /// Stops the background indexer.
    closed: Arc<AtomicBool>,
}

impl Handle {
    /// Indexes in the background until the whole file is done or the viewer closed. Does nothing while an indexer is
    /// already running for this file.
    fn index(&self) {
        let _ = self.doc.file().spawn_indexer(self.closed.clone());
    }

    /// Runs `f` with the cancellation flag of `op`.
    fn with_op<T>(&self, op: u64, f: impl FnOnce(&LargeDoc, &AtomicBool) -> T) -> T {
        let cancel = self.ops.begin(op);
        let r = f(&self.doc, &cancel);
        self.ops.end(op);
        r
    }
}

/// A file that was opened, as the viewer gets it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Opened {
    pub id: u64,
    pub info: OpenInfo,
    pub status: IndexStatus,
    pub edit: EditState,
}

/// A failed edit or save, with a kind the viewer can react to: "conflict" (the file changed on disk), "space" (not
/// enough room on the drive), "limit" (the edits would not fit in memory), "lossy" (the encoding cannot hold the text),
/// "stale" (the file was read again since the lines were shown), "detached" (the file was changed in place: the edits can
/// only be exported), "reopen" (saved, but the file could not be read again), "cancelled", or "other".
#[derive(Debug, Serialize)]
pub struct Failure {
    pub kind: &'static str,
    pub message: String,
}

pub fn failure(e: Error) -> Failure {
    Failure {
        kind: match &e {
            Error::Conflict(_) => "conflict",
            Error::NoSpace(..) => "space",
            Error::Limit(_) => "limit",
            Error::Lossy(_) => "lossy",
            Error::Stale(_) => "stale",
            Error::Detached(_) => "detached",
            Error::Reopen(_) => "reopen",
            e if largefile::is_cancelled(e) => "cancelled",
            _ => "other",
        },
        message: e.to_string(),
    }
}

/// The message of a failed read, search or count: "cancelled" when it was cancelled.
fn plain(e: Error) -> String {
    if largefile::is_cancelled(&e) {
        largefile::CANCELLED.to_string()
    } else {
        e.to_string()
    }
}

type Plain<T> = std::result::Result<T, String>;
type Edit<T> = std::result::Result<T, Failure>;

const GONE: &str = "the file is no longer open";

/// The large files open in the viewer.
#[derive(Default)]
pub struct Registry {
    files: Mutex<(u64, HashMap<u64, Arc<Handle>>)>,
}

impl Registry {
    fn get(&self, id: u64) -> Plain<Arc<Handle>> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .get(&id)
            .cloned()
            .ok_or_else(|| GONE.to_string())
    }

    fn get_edit(&self, id: u64) -> Edit<Arc<Handle>> {
        self.get(id).map_err(|message| Failure {
            kind: "other",
            message,
        })
    }

    /// Opens `path` (with `encoding` instead of the detected one when given) and starts indexing it.
    pub fn open(&self, path: &str, encoding: Option<TextEncoding>) -> Plain<Opened> {
        let (doc, info) =
            LargeDoc::open(Path::new(path), IndexOptions::default(), encoding).map_err(plain)?;
        let status = doc.status();
        let edit = doc.edit_state();
        let h = Arc::new(Handle {
            doc: Arc::new(doc),
            ops: CancelRegistry::default(),
            closed: Arc::default(),
        });
        let id = {
            let mut g = self.files.lock().unwrap_or_else(|e| e.into_inner());
            g.0 += 1;
            let id = g.0;
            g.1.insert(id, h.clone());
            id
        };
        h.index();
        Ok(Opened {
            id,
            info,
            status,
            edit,
        })
    }

    pub fn status(&self, id: u64) -> Plain<IndexStatus> {
        Ok(self.get(id)?.doc.status())
    }

    pub fn read(&self, id: u64, first: u64, count: usize, max_chars: usize) -> Plain<LinesChunk> {
        self.get(id)?
            .doc
            .read_lines(first, count.min(500), max_chars.clamp(80, 20_000))
            .map_err(plain)
    }

    pub fn search(
        &self,
        id: u64,
        query: &LargeQuery,
        from: SearchPos,
        direction: Direction,
        op: u64,
    ) -> Plain<Option<Hit>> {
        self.get(id)?
            .with_op(op, |d, c| d.search(query, from, direction, c))
            .map_err(plain)
    }

    pub fn count(&self, id: u64, query: &LargeQuery, op: u64) -> Plain<u64> {
        self.get(id)?
            .with_op(op, |d, c| d.count_matches(query, c, &mut |_| {}))
            .map_err(plain)
    }

    /// Stops operation `op` of this file; without `op`, all that run now.
    pub fn cancel(&self, id: u64, op: Option<u64>) {
        if let Ok(h) = self.get(id) {
            match op {
                Some(op) => h.ops.cancel(op),
                None => h.ops.cancel_all(),
            }
        }
    }

    /// Picks up appended data (follow mode) and restarts the indexer for the new part. Refused while the file has edits.
    pub fn refresh(&self, id: u64) -> Plain<IndexStatus> {
        let h = self.get(id)?;
        let st = h.doc.refresh().map_err(plain)?;
        if !st.done {
            h.index();
        }
        Ok(st)
    }

    pub fn close(&self, id: u64) {
        let h = self
            .files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .remove(&id);
        if let Some(h) = h {
            h.closed.store(true, Ordering::Relaxed);
            h.ops.cancel_all();
        }
    }

    pub fn edit_state(&self, id: u64) -> Plain<EditState> {
        Ok(self.get(id)?.doc.edit_state())
    }

    pub fn line(&self, id: u64, line: u64) -> Edit<EditLine> {
        self.get_edit(id)?.doc.line_for_edit(line).map_err(failure)
    }

    pub fn edit(
        &self,
        id: u64,
        generation: Option<u64>,
        first: u64,
        count: u64,
        lines: Vec<String>,
    ) -> Edit<EditState> {
        self.get_edit(id)?
            .doc
            .edit_at(generation, first, count, lines)
            .map_err(failure)
    }

    pub fn undo(&self, id: u64, generation: Option<u64>, redo: bool) -> Edit<Option<Undone>> {
        self.get_edit(id)?
            .doc
            .undo_at(generation, redo)
            .map_err(failure)
    }

    pub fn replace(
        &self,
        id: u64,
        generation: Option<u64>,
        query: &LargeQuery,
        line: u64,
        column: usize,
        replacement: &str,
    ) -> Edit<Replaced> {
        self.get_edit(id)?
            .doc
            .replace_one_at(generation, query, line, column, replacement)
            .map_err(failure)
    }

    pub fn replace_all(
        &self,
        id: u64,
        generation: Option<u64>,
        query: &LargeQuery,
        replacement: &str,
        op: u64,
    ) -> Edit<ReplacedAll> {
        self.get_edit(id)?
            .with_op(op, |d, c| {
                d.replace_all_at(generation, query, replacement, c)
            })
            .map_err(failure)
    }

    /// Saves the edits: to the file itself, or with `path` to another file (Save As). Without `force`, a file that changed
    /// on disk is not overwritten (kind "conflict").
    pub fn save(
        &self,
        id: u64,
        generation: Option<u64>,
        path: Option<&str>,
        force: bool,
        op: u64,
    ) -> Edit<Saved> {
        let h = self.get_edit(id)?;
        let r = h.with_op(op, |d, c| {
            d.save_at(generation, path.map(Path::new), force, c)
        });
        // The index of the new file was built while it was written; only a file that was replaced again at once, or
        // could not be read again, needs indexing.
        if r.as_ref().map_or(true, |s| !s.status.done) {
            h.index();
        }
        r.map_err(failure)
    }

    pub fn save_progress(&self, id: u64) -> Plain<(u64, u64)> {
        Ok(self.get(id)?.doc.save_progress())
    }

    pub fn check(&self, id: u64) -> Plain<DiskState> {
        self.get(id)?.doc.check_disk().map_err(plain)
    }

    /// Writes the edits as text to `path` (see [`LargeDoc::export_text`]); the number of changes in it.
    pub fn export_text(&self, id: u64, path: &str) -> Edit<u64> {
        self.get_edit(id)?
            .doc
            .export_text(Path::new(path))
            .map_err(failure)
    }

    /// Writes the edits as a patch to `path` (see [`LargeDoc::export_patch_with`]); the number of changes in it. An
    /// existing note next to it is replaced only with `replace_note` (kind "conflict" otherwise).
    pub fn export_patch(&self, id: u64, path: &str, replace_note: bool) -> Edit<u64> {
        self.get_edit(id)?
            .doc
            .export_patch_with(Path::new(path), replace_note)
            .map_err(failure)
    }
}
