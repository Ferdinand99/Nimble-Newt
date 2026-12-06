//! Tauri shell around `nimble-core`: commands, native menu, file associations,
//! single-instance forwarding and the updater.

mod mdfetch;
mod menu;
mod sandbox;

use nimble_core::encoding::TextEncoding;
use nimble_core::eol::Eol;
use nimble_core::fileio::{self, OpenedFile, WriteResult};
use nimble_core::git::{GitCache, GitStatus, Marks as GitMarks};
use nimble_core::mdassets::DocGate;
use nimble_core::search::{self, ReplaceReport, SearchOptions, SearchReport};
use nimble_core::session::{RestoredSession, SessionMeta, SessionStore};
use nimble_core::spell::{self, LanguageInfo, Report as SpellReport, SpellChecker};
use nimble_core::update::{self, UpdateErrorKind};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::UpdaterExt;

static START: OnceLock<Instant> = OnceLock::new();

/// Paths handed to us before the frontend is listening. `ready` and the queue share one lock,
/// so a path can never slip in between "is the frontend ready?" and "take the queue".
#[derive(Default)]
struct Pending(Mutex<PendingInner>);

#[derive(Default)]
struct PendingInner {
    ready: bool,
    paths: Vec<String>,
}

impl Pending {
    /// Returns the paths to emit now when the frontend is ready, otherwise queues them.
    fn deliver(&self, paths: Vec<String>) -> Option<Vec<String>> {
        let mut inner = self.0.lock().unwrap();
        if inner.ready {
            Some(paths)
        } else {
            inner.paths.extend(paths);
            None
        }
    }

    /// Marks the frontend ready and returns everything queued so far.
    fn take(&self) -> Vec<String> {
        let mut inner = self.0.lock().unwrap();
        inner.ready = true;
        std::mem::take(&mut inner.paths)
    }
}

#[derive(Default)]
struct PendingUpdate(Mutex<Option<tauri_plugin_updater::Update>>);

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ---- files ---------------------------------------------------------------

/// With `editorconfig`, the `.editorconfig` files that apply to the file are read as well (read only) and what they say
/// is returned in the result. The line ending and encoding in the result are always the ones the file has: the front end
/// decides what to do when the config asks for others, and never converts an existing file without the user.
#[tauri::command]
async fn open_file(
    gate: State<'_, DocGate>,
    path: String,
    default_eol: Eol,
    editorconfig: Option<bool>,
) -> CmdResult<OpenedFile> {
    let ec = editorconfig
        .unwrap_or(false)
        .then(|| nimble_core::editorconfig::resolve(Path::new(&path)));
    let mut f = fileio::read(Path::new(&path), default_eol).map_err(err)?;
    f.editorconfig = ec;
    register_doc(&gate, &path, &f.path);
    Ok(f)
}

/// What the `.editorconfig` files say about `path` right now. Asked for before a save, because the files may have
/// changed since the tab was opened.
#[tauri::command]
async fn editorconfig_for(path: String) -> nimble_core::editorconfig::Resolved {
    nimble_core::editorconfig::resolve(Path::new(&path))
}

// ---- git: branch name and change markers (read only, see nimble_core::git) ---------------------------

/// Looks the file up in its repository: the branch for the status bar, and whether markers can be shown. The `HEAD`
/// version of the file is kept for `git_marks`. Reads the repository files only, and never starts a program.
#[tauri::command]
async fn git_refresh(
    cache: State<'_, Arc<GitCache>>,
    path: String,
    encoding: String,
) -> CmdResult<GitStatus> {
    let cache = cache.inner().clone();
    blocking(move || cache.refresh(Path::new(&path), &encoding)).await
}

/// The markers for the text in the editor against the `HEAD` version that `git_refresh` found.
#[tauri::command]
async fn git_marks(
    cache: State<'_, Arc<GitCache>>,
    path: String,
    text: String,
) -> CmdResult<GitMarks> {
    let cache = cache.inner().clone();
    blocking(move || cache.marks(Path::new(&path), &text)).await
}

/// A tab was closed (or git markers were switched off): forget the file's `HEAD` version.
#[tauri::command]
async fn git_forget(cache: State<'_, Arc<GitCache>>, path: String) -> CmdResult<()> {
    let cache = cache.inner().clone();
    blocking(move || cache.forget(Path::new(&path))).await
}

// ---- spell checking (read only, the word lists are inside the program, see nimble_core::spell) -----------------

/// The dictionaries that ship with the program.
#[tauri::command]
fn spell_languages() -> Vec<LanguageInfo> {
    spell::languages()
}

/// The misspelled words of a text, in UTF-16 positions. The first call for a language decodes its word list.
#[tauri::command]
async fn spell_check(
    checker: State<'_, Arc<SpellChecker>>,
    lang: String,
    text: String,
) -> CmdResult<SpellReport> {
    let checker = checker.inner().clone();
    blocking(move || checker.check(&lang, &text).map_err(err)).await?
}

/// Corrections for one word.
#[tauri::command]
async fn spell_suggest(
    checker: State<'_, Arc<SpellChecker>>,
    lang: String,
    word: String,
) -> CmdResult<Vec<String>> {
    let checker = checker.inner().clone();
    blocking(move || checker.suggest(&lang, &word).map_err(err)).await?
}

/// Adds a word to the user's dictionary of a language (a text file in the data folder). `false`: it was there.
#[tauri::command]
async fn spell_add(
    checker: State<'_, Arc<SpellChecker>>,
    lang: String,
    word: String,
) -> CmdResult<bool> {
    let checker = checker.inner().clone();
    blocking(move || checker.add_word(&lang, &word).map_err(err)).await?
}

/// Accepts a word until the program is closed.
#[tauri::command]
async fn spell_ignore(
    checker: State<'_, Arc<SpellChecker>>,
    lang: String,
    word: String,
) -> CmdResult<()> {
    let checker = checker.inner().clone();
    blocking(move || checker.ignore_word(&lang, &word).map_err(err)).await?
}

/// The file with the user's words of a language (created empty when there is none), for opening it in a tab.
#[tauri::command]
async fn spell_user_dictionary(
    checker: State<'_, Arc<SpellChecker>>,
    lang: String,
) -> CmdResult<String> {
    let checker = checker.inner().clone();
    blocking(move || {
        checker
            .user_dictionary_path(&lang)
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(err)
    })
    .await?
}

/// Remembers a file the editor opened or saved, so the Markdown view may load its images and links.
fn register_doc(gate: &DocGate, requested: &str, actual: &str) {
    gate.register(Path::new(requested));
    gate.register(Path::new(actual));
}

#[tauri::command]
async fn open_file_as(
    gate: State<'_, DocGate>,
    path: String,
    encoding: TextEncoding,
    default_eol: Eol,
) -> CmdResult<OpenedFile> {
    let f = fileio::read_as(Path::new(&path), encoding, default_eol).map_err(err)?;
    register_doc(&gate, &path, &f.path);
    Ok(f)
}

#[derive(Serialize)]
struct SaveFailure {
    /// `conflict`: the file changed on disk after it was opened; `lossy`: the text has characters the
    /// encoding cannot hold (and `allow_lossy` was not set); anything else is `other`.
    kind: &'static str,
    message: String,
}

/// `expected_mtime_ms` is the modification time the editor last saw; a different time on disk
/// is refused as a conflict. Pass `None` for new files, "Save As" and a confirmed overwrite.
/// Unless `allow_lossy`, text the encoding cannot represent is refused (`lossy`) and nothing is written.
#[tauri::command]
async fn save_file(
    gate: State<'_, DocGate>,
    path: String,
    text: String,
    encoding: TextEncoding,
    eol: Eol,
    expected_mtime_ms: Option<i64>,
    allow_lossy: bool,
) -> Result<WriteResult, SaveFailure> {
    fileio::write_checked(
        Path::new(&path),
        &text,
        encoding,
        eol,
        expected_mtime_ms,
        allow_lossy,
    )
    .inspect(|_| gate.register(Path::new(&path)))
    .map_err(|e| SaveFailure {
        kind: match e {
            nimble_core::Error::Conflict(_) => "conflict",
            nimble_core::Error::Lossy(_) => "lossy",
            _ => "other",
        },
        message: e.to_string(),
    })
}

/// Whether a path exists, is gone, or cannot be looked at (and why): "deleted" is only for a file that is gone.
#[tauri::command]
async fn file_status(path: String) -> fileio::FileStatus {
    fileio::status(Path::new(&path))
}

/// Modification time per path in ms, `None` when the file is gone. Used for external-change detection.
#[tauri::command]
async fn file_mtimes(paths: Vec<String>) -> Vec<Option<i64>> {
    paths
        .iter()
        .map(|p| fileio::mtime_ms(Path::new(p)))
        .collect()
}

// ---- session and documents ----------------------------------------------

#[tauri::command]
async fn session_load(store: State<'_, SessionStore>) -> CmdResult<RestoredSession> {
    Ok(store.load())
}

#[tauri::command]
async fn session_save(store: State<'_, SessionStore>, meta: SessionMeta) -> CmdResult<()> {
    store.write_meta(&meta).map_err(err)
}

#[tauri::command]
async fn buffer_write(store: State<'_, SessionStore>, id: String, text: String) -> CmdResult<()> {
    store.write_buffer(&id, &text).map_err(err)
}

#[tauri::command]
async fn buffer_delete(store: State<'_, SessionStore>, id: String) -> CmdResult<()> {
    store.delete_buffer(&id).map_err(err)
}

#[tauri::command]
async fn doc_read(store: State<'_, SessionStore>, name: String) -> CmdResult<Option<String>> {
    store.read_doc(&name).map_err(err)
}

#[tauri::command]
async fn doc_write(store: State<'_, SessionStore>, name: String, json: String) -> CmdResult<()> {
    store.write_doc(&name, &json).map_err(err)
}

#[derive(Serialize)]
struct EncodingInfo {
    label: &'static str,
    group: &'static str,
}

/// Every encoding the editor can read and write, for the pickers.
#[tauri::command]
fn list_encodings() -> Vec<EncodingInfo> {
    nimble_core::encoding::all()
        .into_iter()
        .map(|e| EncodingInfo {
            label: e.label(),
            group: e.group(),
        })
        .collect()
}

// ---- folder workspace ------------------------------------------------------------

#[tauri::command]
async fn list_dir(
    path: String,
    show_hidden: bool,
    respect_gitignore: bool,
) -> CmdResult<Vec<nimble_core::folder::Entry>> {
    tauri::async_runtime::spawn_blocking(move || {
        nimble_core::folder::list_dir(
            Path::new(&path),
            nimble_core::folder::ListOptions {
                show_hidden,
                respect_gitignore,
            },
        )
    })
    .await
    .map_err(err)?
    .map_err(err)
}

#[tauri::command]
async fn find_files(
    root: String,
    query: String,
    limit: usize,
    show_hidden: bool,
    respect_gitignore: bool,
) -> CmdResult<Vec<String>> {
    tauri::async_runtime::spawn_blocking(move || {
        nimble_core::folder::find_files(
            Path::new(&root),
            &query,
            limit.clamp(1, 1000),
            300_000,
            nimble_core::folder::ListOptions {
                show_hidden,
                respect_gitignore,
            },
        )
    })
    .await
    .map_err(err)?
    .map_err(err)
}

// ---- large files ---------------------------------------------------------------

use nimble_core::largeedit::{
    DiskState, EditLine, EditState, LargeDoc, Replaced, ReplacedAll, Saved, Undone,
};
use nimble_core::largefile::{
    self, CancelRegistry, Direction, Hit, IndexOptions, IndexStatus, LargeQuery, LinesChunk,
    OpenInfo, SearchPos,
};
use std::sync::atomic::{AtomicBool, Ordering};

struct LargeHandle {
    doc: Arc<LargeDoc>,
    /// One cancellation flag per running search / count / replace / save, by the id the viewer picked.
    ops: CancelRegistry,
    /// Stops the background indexer.
    closed: Arc<AtomicBool>,
}

#[derive(Default)]
struct LargeFiles(Mutex<(u64, std::collections::HashMap<u64, Arc<LargeHandle>>)>);

impl LargeFiles {
    fn get(&self, id: u64) -> CmdResult<Arc<LargeHandle>> {
        self.0
            .lock()
            .unwrap()
            .1
            .get(&id)
            .cloned()
            .ok_or_else(|| "the file is no longer open".to_string())
    }
}

/// Indexes in the background until the whole file is done or the viewer closed. Does nothing while
/// an indexer is already running for this file.
fn spawn_indexer(h: &LargeHandle) {
    let _ = h.doc.file().spawn_indexer(h.closed.clone());
}

/// The message of a failed search, count or replace: "cancelled" when it was cancelled.
fn op_err(e: nimble_core::Error) -> String {
    if largefile::is_cancelled(&e) {
        largefile::CANCELLED.to_string()
    } else {
        e.to_string()
    }
}

/// Runs `f` on a blocking thread with the cancellation flag of `op`.
async fn with_op<T: Send + 'static>(
    h: Arc<LargeHandle>,
    op: u64,
    f: impl FnOnce(&LargeDoc, &AtomicBool) -> nimble_core::Result<T> + Send + 'static,
) -> CmdResult<T> {
    let cancel = h.ops.begin(op);
    tauri::async_runtime::spawn_blocking(move || {
        let r = f(&h.doc, &cancel);
        h.ops.end(op);
        r
    })
    .await
    .map_err(err)?
    .map_err(op_err)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileMeta {
    size: u64,
    /// Above the limit for normal editing: such files open in the large-file viewer.
    large: bool,
}

#[tauri::command]
async fn file_meta(path: String) -> CmdResult<FileMeta> {
    let size = fileio::regular_file_metadata(Path::new(&path))
        .map_err(err)?
        .len();
    Ok(FileMeta {
        size,
        large: size > fileio::MAX_EDITABLE_BYTES,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LargeOpened {
    id: u64,
    info: OpenInfo,
    status: IndexStatus,
    edit: EditState,
}

#[tauri::command]
async fn lf_open(
    files: State<'_, LargeFiles>,
    path: String,
    encoding: Option<TextEncoding>,
) -> CmdResult<LargeOpened> {
    let (doc, info) = tauri::async_runtime::spawn_blocking(move || {
        LargeDoc::open(Path::new(&path), IndexOptions::default(), encoding)
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    let status = doc.status();
    let edit = doc.edit_state();
    let handle = Arc::new(LargeHandle {
        doc: Arc::new(doc),
        ops: CancelRegistry::default(),
        closed: Arc::default(),
    });
    let id = {
        let mut g = files.0.lock().unwrap();
        g.0 += 1;
        let id = g.0;
        g.1.insert(id, handle.clone());
        id
    };
    spawn_indexer(&handle);
    Ok(LargeOpened {
        id,
        info,
        status,
        edit,
    })
}

#[tauri::command]
async fn lf_status(files: State<'_, LargeFiles>, id: u64) -> CmdResult<IndexStatus> {
    Ok(files.get(id)?.doc.status())
}

#[tauri::command]
async fn lf_read(
    files: State<'_, LargeFiles>,
    id: u64,
    first: u64,
    count: usize,
    max_chars: usize,
) -> CmdResult<LinesChunk> {
    let h = files.get(id)?;
    tauri::async_runtime::spawn_blocking(move || {
        h.doc
            .read_lines(first, count.min(500), max_chars.clamp(80, 20_000))
    })
    .await
    .map_err(err)?
    .map_err(err)
}

#[tauri::command]
async fn lf_search(
    files: State<'_, LargeFiles>,
    id: u64,
    query: LargeQuery,
    from: SearchPos,
    direction: Direction,
    op: u64,
) -> CmdResult<Option<Hit>> {
    with_op(files.get(id)?, op, move |d, c| {
        d.search(&query, from, direction, c)
    })
    .await
}

#[tauri::command]
async fn lf_count(
    files: State<'_, LargeFiles>,
    id: u64,
    query: LargeQuery,
    op: u64,
) -> CmdResult<u64> {
    with_op(files.get(id)?, op, move |d, c| {
        d.count_matches(&query, c, &mut |_| {})
    })
    .await
}

/// Stops the search, count, replace or save `op` of this file; without `op`, all that run now.
#[tauri::command]
fn lf_cancel(files: State<'_, LargeFiles>, id: u64, op: Option<u64>) {
    if let Ok(h) = files.get(id) {
        match op {
            Some(op) => h.ops.cancel(op),
            None => h.ops.cancel_all(),
        }
    }
}

/// Picks up appended data (follow mode) and restarts the indexer for the new part. Refused while the file has edits.
#[tauri::command]
async fn lf_refresh(files: State<'_, LargeFiles>, id: u64) -> CmdResult<IndexStatus> {
    let h = files.get(id)?;
    let h2 = h.clone();
    let st = tauri::async_runtime::spawn_blocking(move || h2.doc.refresh())
        .await
        .map_err(err)?
        .map_err(err)?;
    if !st.done {
        spawn_indexer(&h);
    }
    Ok(st)
}

#[tauri::command]
fn lf_close(files: State<'_, LargeFiles>, id: u64) {
    if let Some(h) = files.0.lock().unwrap().1.remove(&id) {
        h.closed.store(true, Ordering::Relaxed);
        h.ops.cancel_all();
    }
}

// Editing (see nimble_core::largeedit). Edits stay in memory until they are saved.

/// A failed edit or save, with a kind the viewer can react to: "conflict" (the file changed on disk), "space" (not
/// enough room on the drive), "limit" (the edits would not fit in memory), "lossy" (the encoding cannot hold the text),
/// "cancelled", or "other".
#[derive(Serialize)]
struct LargeFailure {
    kind: &'static str,
    message: String,
}

fn large_failure(e: nimble_core::Error) -> LargeFailure {
    use nimble_core::Error as E;
    LargeFailure {
        kind: match &e {
            E::Conflict(_) => "conflict",
            E::NoSpace(..) => "space",
            E::Limit(_) => "limit",
            E::Lossy(_) => "lossy",
            e if largefile::is_cancelled(e) => "cancelled",
            _ => "other",
        },
        message: e.to_string(),
    }
}

async fn edit_op<T: Send + 'static>(
    h: Arc<LargeHandle>,
    f: impl FnOnce(&LargeDoc) -> nimble_core::Result<T> + Send + 'static,
) -> Result<T, LargeFailure> {
    tauri::async_runtime::spawn_blocking(move || f(&h.doc))
        .await
        .map_err(|e| LargeFailure {
            kind: "other",
            message: e.to_string(),
        })?
        .map_err(large_failure)
}

fn gone(e: String) -> LargeFailure {
    LargeFailure {
        kind: "other",
        message: e,
    }
}

#[tauri::command]
async fn lf_edit_state(files: State<'_, LargeFiles>, id: u64) -> CmdResult<EditState> {
    Ok(files.get(id)?.doc.edit_state())
}

/// The text of a line for editing, and whether it can be edited.
#[tauri::command]
async fn lf_line(
    files: State<'_, LargeFiles>,
    id: u64,
    line: u64,
) -> Result<EditLine, LargeFailure> {
    edit_op(files.get(id).map_err(gone)?, move |d| d.line_for_edit(line)).await
}

/// Replaces lines `[first, first + count)` with `lines` (one undo step).
#[tauri::command]
async fn lf_edit(
    files: State<'_, LargeFiles>,
    id: u64,
    first: u64,
    count: u64,
    lines: Vec<String>,
) -> Result<EditState, LargeFailure> {
    edit_op(files.get(id).map_err(gone)?, move |d| {
        d.edit(first, count, lines)
    })
    .await
}

#[tauri::command]
async fn lf_undo(
    files: State<'_, LargeFiles>,
    id: u64,
    redo: bool,
) -> Result<Option<Undone>, LargeFailure> {
    edit_op(files.get(id).map_err(gone)?, move |d| {
        if redo {
            d.redo()
        } else {
            d.undo()
        }
    })
    .await
}

#[tauri::command]
async fn lf_replace(
    files: State<'_, LargeFiles>,
    id: u64,
    query: LargeQuery,
    line: u64,
    column: usize,
    replacement: String,
) -> Result<Replaced, LargeFailure> {
    edit_op(files.get(id).map_err(gone)?, move |d| {
        d.replace_one(&query, line, column, &replacement)
    })
    .await
}

#[tauri::command]
async fn lf_replace_all(
    files: State<'_, LargeFiles>,
    id: u64,
    query: LargeQuery,
    replacement: String,
    op: u64,
) -> Result<ReplacedAll, LargeFailure> {
    let h = files.get(id).map_err(gone)?;
    let cancel = h.ops.begin(op);
    let r = edit_op(h.clone(), move |d| {
        d.replace_all(&query, &replacement, &cancel)
    })
    .await;
    h.ops.end(op);
    r
}

/// Saves the edits: to the file itself, or with `path` to another file (Save As; the tab then shows that file). Without
/// `force`, a file that changed on disk is not overwritten (kind "conflict").
#[tauri::command]
async fn lf_save(
    gate: State<'_, DocGate>,
    files: State<'_, LargeFiles>,
    id: u64,
    path: Option<String>,
    force: bool,
    op: u64,
) -> Result<Saved, LargeFailure> {
    let h = files.get(id).map_err(gone)?;
    let cancel = h.ops.begin(op);
    let to = path.clone();
    let r = edit_op(h.clone(), move |d| {
        d.save(to.as_deref().map(Path::new), force, &cancel)
    })
    .await;
    h.ops.end(op);
    if let Ok(s) = &r {
        // The index of the new file was built while it was written; only a file that was replaced again at once
        // needs indexing.
        if !s.status.done {
            spawn_indexer(&h);
        }
        if let Some(p) = &path {
            register_doc(&gate, p, &s.info.path);
        }
    }
    r
}

/// Bytes written so far and in all by the save that runs now.
#[tauri::command]
fn lf_save_progress(files: State<'_, LargeFiles>, id: u64) -> CmdResult<(u64, u64)> {
    Ok(files.get(id)?.doc.save_progress())
}

/// Whether the file on disk is still the one that was opened or last saved.
#[tauri::command]
async fn lf_check(files: State<'_, LargeFiles>, id: u64) -> CmdResult<DiskState> {
    let h = files.get(id)?;
    tauri::async_runtime::spawn_blocking(move || h.doc.check_disk())
        .await
        .map_err(err)?
        .map_err(err)
}

// ---- hashes -------------------------------------------------------------------

#[derive(Serialize)]
struct Digest {
    algorithm: nimble_core::hash::Algorithm,
    hex: String,
}

fn digests(r: Vec<(nimble_core::hash::Algorithm, String)>) -> Vec<Digest> {
    r.into_iter()
        .map(|(algorithm, hex)| Digest { algorithm, hex })
        .collect()
}

/// Digests of UTF-8 text (the editor's text, always with `\n` line breaks).
#[tauri::command]
async fn hash_text(
    text: String,
    algorithms: Vec<nimble_core::hash::Algorithm>,
) -> CmdResult<Vec<Digest>> {
    tauri::async_runtime::spawn_blocking(move || {
        nimble_core::hash::hash_reader(&algorithms, text.as_bytes())
    })
    .await
    .map_err(err)?
    .map(digests)
    .map_err(err)
}

/// Digests of a file's raw bytes.
#[tauri::command]
async fn hash_file(
    path: String,
    algorithms: Vec<nimble_core::hash::Algorithm>,
) -> CmdResult<Vec<Digest>> {
    tauri::async_runtime::spawn_blocking(move || {
        nimble_core::hash::hash_file(Path::new(&path), &algorithms)
    })
    .await
    .map_err(err)?
    .map(digests)
    .map_err(err)
}

// ---- compare -------------------------------------------------------------

/// Decoded texts of finished file comparisons, so the UI can fetch the lines of a hunk without
/// reading the files again.
type ComparedTexts = std::collections::HashMap<u64, (String, String)>;

#[derive(Default)]
struct CompareCache(Mutex<(u64, ComparedTexts)>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileComparison {
    id: u64,
    comparison: nimble_core::diff::Comparison,
    eol_a: Eol,
    eol_b: Eol,
}

/// Compares two texts (used for tabs that are too big for the in-page diff).
#[tauri::command]
async fn compare_text(
    a: String,
    b: String,
    options: nimble_core::diff::DiffOptions,
) -> CmdResult<nimble_core::diff::Comparison> {
    tauri::async_runtime::spawn_blocking(move || nimble_core::diff::compare(&a, &b, &options))
        .await
        .map_err(err)
}

/// Compares two files on disk and keeps their text for `compare_lines`.
#[tauri::command]
async fn compare_files(
    cache: State<'_, CompareCache>,
    a: String,
    b: String,
    options: nimble_core::diff::DiffOptions,
) -> CmdResult<FileComparison> {
    let (fa, fb) = tauri::async_runtime::spawn_blocking(move || -> nimble_core::Result<_> {
        Ok((
            fileio::read(Path::new(&a), Eol::Lf)?,
            fileio::read(Path::new(&b), Eol::Lf)?,
        ))
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    let (eol_a, eol_b) = (fa.eol, fb.eol);
    let (ta, tb) = (fa.text, fb.text);
    let opts = options.clone();
    let (ta2, tb2) = (ta.clone(), tb.clone());
    let comparison =
        tauri::async_runtime::spawn_blocking(move || nimble_core::diff::compare(&ta2, &tb2, &opts))
            .await
            .map_err(err)?;
    let mut guard = cache.0.lock().unwrap();
    guard.0 += 1;
    let id = guard.0;
    // Keep only the latest few comparisons.
    if guard.1.len() >= 4 {
        let oldest = *guard.1.keys().min().unwrap();
        guard.1.remove(&oldest);
    }
    guard.1.insert(id, (ta, tb));
    Ok(FileComparison {
        id,
        comparison,
        eol_a,
        eol_b,
    })
}

/// Lines `[start, start + len)` of side `a` or `b` of a finished file comparison.
#[tauri::command]
async fn compare_lines(
    cache: State<'_, CompareCache>,
    id: u64,
    side: String,
    start: usize,
    len: usize,
) -> CmdResult<Vec<String>> {
    let guard = cache.0.lock().unwrap();
    let (a, b) = guard.1.get(&id).ok_or("comparison expired")?;
    Ok(nimble_core::diff::slice_lines(
        if side == "a" { a } else { b },
        start,
        len.min(2000),
    ))
}

#[tauri::command]
fn compare_close(cache: State<'_, CompareCache>, id: u64) {
    cache.0.lock().unwrap().1.remove(&id);
}

// ---- user-defined languages ------------------------------------------------

/// Validates a JSON or TOML definition and returns it normalised as JSON.
#[tauri::command]
async fn parse_language_definition(text: String, format: String) -> CmdResult<String> {
    let format: nimble_core::userlang::Format = format.parse().map_err(err)?;
    let def = nimble_core::userlang::parse_definition(&text, format).map_err(err)?;
    nimble_core::userlang::to_json(&def).map_err(err)
}

/// Converts a definition (JSON) to "json" or "toml" for export.
#[tauri::command]
async fn serialize_language_definition(json: String, format: String) -> CmdResult<String> {
    let format: nimble_core::userlang::Format = format.parse().map_err(err)?;
    let def = nimble_core::userlang::parse_definition(&json, nimble_core::userlang::Format::Json)
        .map_err(err)?;
    nimble_core::userlang::serialize(&def, format).map_err(err)
}

/// The commented starter template (TOML).
#[tauri::command]
fn language_template() -> String {
    nimble_core::userlang::starter_template()
}

// ---- search --------------------------------------------------------------

#[tauri::command]
async fn search_folder(
    options: SearchOptions,
    replacement: Option<String>,
) -> CmdResult<SearchReport> {
    tauri::async_runtime::spawn_blocking(move || search::search(&options, replacement.as_deref()))
        .await
        .map_err(err)?
        .map_err(err)
}

#[tauri::command]
async fn replace_in_folder(
    options: SearchOptions,
    replacement: String,
    targets: Vec<search::ReplaceTarget>,
) -> CmdResult<ReplaceReport> {
    tauri::async_runtime::spawn_blocking(move || {
        search::replace_in_files(&options, &replacement, &targets)
    })
    .await
    .map_err(err)?
    .map_err(err)
}

// ---- app lifecycle -------------------------------------------------------

/// Paths passed on the command line or by the OS before the frontend was ready.
#[tauri::command]
fn take_pending_paths(pending: State<'_, Pending>) -> Vec<String> {
    pending.take()
}

#[tauri::command]
fn set_locale(app: AppHandle, locale: String) -> CmdResult<()> {
    app.state::<UiLocale>()
        .0
        .lock()
        .unwrap()
        .clone_from(&locale);
    let m = menu::build(
        &app,
        &locale,
        &app.state::<MenuExtras>().0.lock().unwrap(),
        &app.state::<DisabledMenuItems>().0.lock().unwrap(),
    )
    .map_err(err)?;
    app.set_menu(m).map_err(err)?;
    Ok(())
}

/// Menu entries that are greyed out because they do not apply to the active tab (for example "Compare with Saved
/// Version" in a tab without a file). Kept here so that a rebuilt menu shows them the same way.
#[derive(Default)]
struct DisabledMenuItems(Mutex<HashSet<String>>);

#[tauri::command]
fn set_menu_item_enabled(
    app: AppHandle,
    disabled: State<'_, DisabledMenuItems>,
    id: String,
    enabled: bool,
) -> CmdResult<()> {
    if !menu::record_enabled(&mut disabled.0.lock().unwrap(), &id, enabled) {
        return Err(format!("{id} is not a menu entry that can be greyed out"));
    }
    menu::set_item_enabled(&app, &id, enabled);
    Ok(())
}

// ---- extensions ----------------------------------------------------------------------------

type ExtList = (
    Vec<nimble_core::extensions::InstalledExtension>,
    Vec<String>,
);

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtListing {
    extensions: Vec<nimble_core::extensions::InstalledExtension>,
    problems: Vec<String>,
}

fn ext_install_path(
    store: &nimble_core::extensions::ExtensionStore,
    path: &str,
    allow_same: bool,
    expected: &nimble_core::extensions::Inspected,
) -> nimble_core::Result<nimble_core::extensions::Manifest> {
    let p = std::path::Path::new(path);
    if p.is_dir() {
        store.install_from_dir(p, env!("CARGO_PKG_VERSION"), allow_same, Some(expected))
    } else {
        store.install_from_zip(p, env!("CARGO_PKG_VERSION"), allow_same, Some(expected))
    }
}

/// Reading, unpacking and validating packages touches the disk, so these commands run off the UI thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)
}

// ---- Markdown view: images and links ------------------------------------------------------------
//
// The page can only ask: the backend decides. Every command takes the path of the document, and the
// path must be one the backend opened or saved itself (`DocGate`). Remote images additionally need
// the user's yes in a dialog that the backend shows, so a script in the page cannot give it.

/// The interface language, for the texts of dialogs the backend shows.
#[derive(Default)]
struct UiLocale(Mutex<String>);

/// A local image of an open Markdown document, as a `data:` URL. Only image files inside the
/// document's folder are read (see `nimble_core::mdassets::resolve_local_image`).
#[tauri::command]
async fn md_local_image(
    gate: State<'_, DocGate>,
    doc_path: String,
    src: String,
) -> CmdResult<String> {
    gate.check_known(Path::new(&doc_path)).map_err(err)?;
    blocking(move || nimble_core::mdassets::read_local_image(Path::new(&doc_path), &src))
        .await?
        .map_err(err)
}

/// "Show images": asks the user in a native dialog whether the remote images of an open document
/// may be loaded, and remembers a yes for that document until the app quits.
#[tauri::command]
async fn md_allow_remote(
    app: AppHandle,
    gate: State<'_, DocGate>,
    locale: State<'_, UiLocale>,
    doc_path: String,
    count: u32,
) -> CmdResult<bool> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let path = PathBuf::from(&doc_path);
    gate.check_known(&path).map_err(err)?;
    if gate.remote_allowed(&path) {
        return Ok(true);
    }
    let lang = locale.0.lock().unwrap().clone();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut dialog = app
        .dialog()
        .message(
            menu::text(&lang, "markdown.consentMessage")
                .replace("{n}", &count.to_string())
                .replace("{name}", &name),
        )
        .title(menu::text(&lang, "markdown.consentTitle"))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            menu::text(&lang, "markdown.showImages"),
            menu::text(&lang, "common.cancel"),
        ));
    if let Some(w) = app.get_webview_window("main") {
        dialog = dialog.parent(&w);
    }
    let yes = blocking(move || dialog.blocking_show()).await?;
    if yes {
        gate.allow_remote(&path).map_err(err)?;
    }
    Ok(yes)
}

/// A remote image of an open document, as a `data:` URL, once the user allowed remote images for it
/// (`md_allow_remote`). See `mdfetch` for what the download allows.
#[tauri::command]
async fn md_remote_image(
    gate: State<'_, DocGate>,
    doc_path: String,
    url: String,
) -> CmdResult<String> {
    let path = PathBuf::from(&doc_path);
    gate.check_known(&path).map_err(err)?;
    gate.check_remote(&path).map_err(err)?;
    mdfetch::Fetcher::shared()?.fetch(&url).await
}

/// A tab with this document was closed: forget the document and the user's yes for its images.
#[tauri::command]
fn md_forget(gate: State<'_, DocGate>, doc_path: String) {
    gate.forget(Path::new(&doc_path));
}

/// Opens a link of an open document in the system's default program (browser or mail). Only
/// `http`, `https` and `mailto` (without attachments) are accepted.
#[tauri::command]
async fn open_external(gate: State<'_, DocGate>, doc_path: String, url: String) -> CmdResult<()> {
    gate.check_known(Path::new(&doc_path)).map_err(err)?;
    let url = nimble_core::mdassets::check_external_url(&url).map_err(err)?;
    blocking(move || open::that_detached(url))
        .await?
        .map_err(err)
}

#[tauri::command]
async fn ext_list(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
) -> CmdResult<ExtListing> {
    let store = store.inner().clone();
    blocking(move || {
        let (extensions, problems): ExtList = store.list();
        ExtListing {
            extensions,
            problems,
        }
    })
    .await
}

#[tauri::command]
async fn ext_inspect(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    path: String,
) -> CmdResult<nimble_core::extensions::Inspected> {
    let store = store.inner().clone();
    blocking(move || {
        store
            .inspect(std::path::Path::new(&path), env!("CARGO_PKG_VERSION"))
            .map_err(err)
    })
    .await?
}

/// `expected` is what `ext_inspect` returned and the user approved (the manifest and a hash of every file); the
/// install is refused if the package no longer has exactly that manifest and those files.
#[tauri::command]
async fn ext_install(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    path: String,
    allow_same: bool,
    expected: nimble_core::extensions::Inspected,
) -> CmdResult<nimble_core::extensions::Manifest> {
    let store = store.inner().clone();
    blocking(move || ext_install_path(&store, &path, allow_same, &expected).map_err(err)).await?
}

#[tauri::command]
fn ext_remove(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
) -> CmdResult<()> {
    store.remove(&id).map_err(err)
}

#[tauri::command]
fn ext_set_enabled(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
    enabled: bool,
) -> CmdResult<()> {
    store.set_enabled(&id, enabled).map_err(err)
}

/// The script and the permissions of an installed extension, read once and checked against its install record.
#[tauri::command]
async fn ext_load(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
) -> CmdResult<nimble_core::extensions::LoadedExtension> {
    let store = store.inner().clone();
    blocking(move || store.load(&id).map_err(err)).await?
}

#[tauri::command]
fn ext_storage_get(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
    key: String,
) -> CmdResult<Option<serde_json::Value>> {
    store.storage_get(&id, &key).map_err(err)
}

#[tauri::command]
fn ext_storage_set(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
    key: String,
    value: serde_json::Value,
) -> CmdResult<()> {
    store.storage_set(&id, &key, &value).map_err(err)
}

#[tauri::command]
fn ext_storage_remove(
    store: State<'_, nimble_core::extensions::ExtensionStore>,
    id: String,
    key: String,
) -> CmdResult<()> {
    store.storage_remove(&id, &key).map_err(err)
}

#[tauri::command]
fn sandbox_stage(docs: State<'_, sandbox::SandboxDocs>, html: String) -> String {
    docs.stage(html)
}

#[tauri::command]
fn sandbox_release(docs: State<'_, sandbox::SandboxDocs>, id: String) {
    docs.release(&id);
}

#[derive(Default)]
struct MenuExtras(Mutex<Vec<menu::Extra>>);

/// Rebuilds the native menu with the commands that extensions contribute (shown under Tools, Extensions).
#[tauri::command]
fn set_extension_menu(
    app: AppHandle,
    extras: State<'_, MenuExtras>,
    locale: String,
    items: Vec<menu::Extra>,
) -> CmdResult<()> {
    *extras.0.lock().unwrap() = items;
    let m = menu::build(
        &app,
        &locale,
        &extras.0.lock().unwrap(),
        &app.state::<DisabledMenuItems>().0.lock().unwrap(),
    )
    .map_err(err)?;
    app.set_menu(m).map_err(err)?;
    Ok(())
}

/// Called by the frontend once the first tab is painted. Records cold-start time
/// (process `run()` to usable window) plus the part spent in the page (`frontend_ms`).
/// In a build with the `test-hooks` feature, `NIMBLE_STARTUP_REPORT=<file>` writes the numbers there and quits;
/// a normal build has no such code. The answer tells the page whether to run the extension self-test.
#[tauri::command]
fn app_ready(app: AppHandle, frontend_ms: f64, stages: serde_json::Value) -> bool {
    let ms = START
        .get()
        .map(|s| s.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    eprintln!(
        "nimble-newt: ready in {ms:.0} ms (page load to ready: {frontend_ms:.0} ms) {stages}"
    );
    #[cfg(feature = "test-hooks")]
    {
        // With `NIMBLE_EXT_SELFTEST=<file>` the page runs the built-in Word Count extension and reports back
        // through `selftest_done`, so CI can prove extensions work in a release build; the start-up report waits
        // for that.
        let selftest = std::env::var_os("NIMBLE_EXT_SELFTEST").is_some();
        if let (false, Ok(path)) = (selftest, std::env::var("NIMBLE_STARTUP_REPORT")) {
            let _ = std::fs::write(
                path,
                format!(
                    "{{\"startup_ms\":{ms:.1},\"frontend_ms\":{frontend_ms:.1},\"stages\":{stages}}}"
                ),
            );
            app.exit(0);
        }
        selftest
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        let _ = (&app, ms, frontend_ms, &stages);
        false
    }
}

/// Result of the extension self-test (see `app_ready`). In a build with the `test-hooks` feature it writes `ok` or
/// the failure message to the file named by `NIMBLE_EXT_SELFTEST` and exits; a normal build ignores the call.
#[tauri::command]
fn selftest_done(app: AppHandle, ok: bool, message: String) {
    #[cfg(feature = "test-hooks")]
    {
        if let Some(path) = std::env::var_os("NIMBLE_EXT_SELFTEST") {
            let _ = std::fs::write(
                path,
                format!("{}: {message}\n", if ok { "ok" } else { "failed" }),
            );
        }
        app.exit(if ok { 0 } else { 1 });
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        let _ = (app, ok, message);
    }
}

#[tauri::command]
fn restart_app(app: AppHandle) {
    app.restart();
}

// ---- updater -------------------------------------------------------------

#[derive(Serialize)]
struct UpdateInfo {
    version: String,
    notes: String,
    date: Option<String>,
}

#[derive(Serialize)]
struct UpdateFailure {
    kind: UpdateErrorKind,
    message: String,
}

fn failure(message: impl std::fmt::Display) -> UpdateFailure {
    let message = message.to_string();
    UpdateFailure {
        kind: update::classify_error(&message),
        message,
    }
}

fn updater_key_configured(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .is_some_and(|k| !update::is_placeholder_key(k))
}

/// Asks GitHub for `latest.json`. `Ok(None)` means up to date. The plugin verifies the
/// signature of the download itself; nothing unsigned or wrongly signed is ever installed.
#[tauri::command]
async fn check_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
) -> Result<Option<UpdateInfo>, UpdateFailure> {
    if !updater_key_configured(&app) {
        return Err(UpdateFailure {
            kind: UpdateErrorKind::NotConfigured,
            message: "This build has no update signing key (see docs/updates.md).".into(),
        });
    }
    let found = app
        .updater()
        .map_err(failure)?
        .check()
        .await
        .map_err(failure)?;
    let Some(u) =
        found.filter(|u| update::is_newer(&u.current_version, &u.version).unwrap_or(false))
    else {
        *pending.0.lock().unwrap() = None;
        return Ok(None);
    };
    let info = UpdateInfo {
        version: u.version.clone(),
        notes: u.body.clone().unwrap_or_default(),
        date: u.date.map(|d| d.to_string()),
    };
    *pending.0.lock().unwrap() = Some(u);
    Ok(Some(info))
}

#[tauri::command]
async fn install_update(
    pending: State<'_, PendingUpdate>,
    on_event: Channel<serde_json::Value>,
) -> Result<(), UpdateFailure> {
    let update = pending
        .0
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| failure("no update has been checked"))?;
    // `check_update` only keeps a newer version; look again before anything is downloaded (defence in depth).
    update::require_newer(&update.current_version, &update.version).map_err(failure)?;
    let progress = on_event.clone();
    update
        .download_and_install(
            move |chunk, total| {
                let _ = progress.send(
                    serde_json::json!({ "event": "progress", "chunk": chunk, "total": total }),
                );
            },
            move || {
                let _ = on_event.send(serde_json::json!({ "event": "finished" }));
            },
        )
        .await
        .map_err(failure)
}

// ---- opening files from outside -------------------------------------------

fn existing_files<I: IntoIterator<Item = String>>(args: I, cwd: Option<&Path>) -> Vec<String> {
    args.into_iter()
        .filter(|a| !a.starts_with('-'))
        .map(|a| {
            let p = PathBuf::from(&a);
            if p.is_relative() {
                cwd.map(|c| c.join(&p)).unwrap_or(p)
            } else {
                p
            }
        })
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

fn deliver_paths(app: &AppHandle, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    if let Some(now) = app.state::<Pending>().deliver(paths) {
        let _ = app.emit("open-paths", now);
    }
}

fn focus_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

pub fn run() {
    let _ = START.set(Instant::now());

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            deliver_paths(
                app,
                existing_files(args.into_iter().skip(1), Some(Path::new(&cwd))),
            );
            focus_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Pending::default())
        .manage(PendingUpdate::default())
        .manage(CompareCache::default())
        .manage(Arc::new(GitCache::default()))
        .manage(LargeFiles::default())
        .manage(MenuExtras::default())
        .manage(DisabledMenuItems::default())
        .manage(DocGate::default())
        .manage(UiLocale::default())
        .manage(sandbox::SandboxDocs::default())
        .register_uri_scheme_protocol(sandbox::SCHEME, |ctx, request| {
            ctx.app_handle()
                .state::<sandbox::SandboxDocs>()
                .respond(request.uri().path())
        })
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            app.manage(nimble_core::extensions::ExtensionStore::new(
                dir.join("extensions"),
            ));
            app.manage(Arc::new(SpellChecker::new(dir.join("spelling"))));
            app.manage(SessionStore::new(dir).map_err(|e| e.to_string())?);
            let args = existing_files(
                std::env::args().skip(1),
                std::env::current_dir().ok().as_deref(),
            );
            app.state::<Pending>().deliver(args);
            app.set_menu(menu::build(app.handle(), "en", &[], &HashSet::new())?)?;
            // The window starts hidden and the frontend shows it when ready. If the frontend never
            // gets that far, show it anyway so the user is not left with an invisible process.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(6));
                if let Some(w) = handle.get_webview_window("main") {
                    if !w.is_visible().unwrap_or(true) {
                        let _ = w.show();
                    }
                }
            });
            app.on_menu_event(|app, event| {
                let id = event.id().as_ref();
                if id == "file.quit" {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.close();
                    }
                } else {
                    let _ = app.emit("menu", id);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_file,
            editorconfig_for,
            git_refresh,
            git_marks,
            git_forget,
            spell_languages,
            spell_check,
            spell_suggest,
            spell_add,
            spell_ignore,
            spell_user_dictionary,
            open_file_as,
            save_file,
            file_mtimes,
            file_status,
            session_load,
            session_save,
            buffer_write,
            buffer_delete,
            doc_read,
            doc_write,
            search_folder,
            parse_language_definition,
            serialize_language_definition,
            language_template,
            list_encodings,
            compare_text,
            compare_files,
            compare_lines,
            compare_close,
            file_meta,
            list_dir,
            find_files,
            lf_open,
            lf_status,
            lf_read,
            lf_search,
            lf_count,
            lf_cancel,
            lf_refresh,
            lf_close,
            lf_edit_state,
            lf_line,
            lf_edit,
            lf_undo,
            lf_replace,
            lf_replace_all,
            lf_save,
            lf_save_progress,
            lf_check,
            hash_text,
            hash_file,
            replace_in_folder,
            take_pending_paths,
            set_locale,
            set_menu_item_enabled,
            set_extension_menu,
            sandbox_stage,
            sandbox_release,
            ext_list,
            ext_inspect,
            ext_install,
            ext_remove,
            ext_set_enabled,
            ext_load,
            ext_storage_get,
            ext_storage_set,
            ext_storage_remove,
            app_ready,
            selftest_done,
            restart_app,
            check_update,
            install_update,
            md_local_image,
            md_allow_remote,
            md_forget,
            md_remote_image,
            open_external,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Nimble Newt");

    app.run(|_app, _event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = _event {
            let paths = urls
                .iter()
                .filter_map(|u| u.to_file_path().ok())
                .filter(|p| p.is_file())
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            deliver_paths(_app, paths);
            focus_main(_app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tauri.conf.json that ships, read the way the updater plugin reads it.
    fn updater_config() -> tauri_plugin_updater::Config {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json");
        serde_json::from_value(conf["plugins"]["updater"].clone()).expect("plugins.updater")
    }

    #[test]
    fn the_updater_requires_the_version_in_the_signature() {
        // NN-06: the version in latest.json is not signed, the trusted comment of the signature is. With this
        // flag the plugin refuses an update whose signature names another version, or none.
        let c = updater_config();
        assert!(
            c.require_signed_version,
            "plugins.updater.requireSignedVersion must stay true"
        );
        assert!(!c.allow_downgrades);
        assert!(!c.dangerous_insecure_transport_protocol);
        assert!(!c.dangerous_accept_invalid_certs);
        assert!(!c.dangerous_accept_invalid_hostnames);
        assert!(c.endpoints.iter().all(|u| u.scheme() == "https"));
        assert!(!c.endpoints.is_empty());
        assert!(!nimble_core::update::is_placeholder_key(&c.pubkey));
    }

    #[test]
    fn paths_before_ready_are_queued_and_taken_once() {
        let p = Pending::default();
        assert_eq!(p.deliver(vec!["a".into(), "b".into()]), None);
        assert_eq!(p.deliver(vec!["c".into()]), None);
        assert_eq!(p.take(), vec!["a", "b", "c"]);
        assert!(p.take().is_empty());
    }

    #[test]
    fn paths_after_ready_are_emitted_immediately() {
        let p = Pending::default();
        p.take();
        assert_eq!(p.deliver(vec!["x".into()]), Some(vec!["x".to_string()]));
        assert!(p.take().is_empty());
    }

    #[test]
    fn concurrent_delivery_never_loses_a_path() {
        use std::sync::Arc;
        for _ in 0..200 {
            let p = Arc::new(Pending::default());
            let sender = {
                let p = p.clone();
                std::thread::spawn(move || p.deliver(vec!["late".into()]))
            };
            let taken = p.take();
            let emitted = sender.join().unwrap();
            // Either the frontend got it from the queue or it is emitted as an event; never neither.
            assert!(taken.contains(&"late".to_string()) ^ emitted.is_some());
        }
    }

    #[test]
    fn only_existing_files_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let out = existing_files(
            vec!["a.txt".into(), "missing.txt".into(), "--flag".into()],
            Some(dir.path()),
        );
        assert_eq!(out.len(), 1);
        assert!(out[0].ends_with("a.txt"));
    }
}
