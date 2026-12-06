//! Editing in the large-file viewer.
//!
//! A file above the editor's limit is never loaded whole, and editing it does not change that. The edits are an
//! overlay over the indexed file: a piece table whose pieces are either a run of the file's own lines (a line range and
//! the byte range they take up) or lines that were typed (kept in memory as text). Reading, searching and replacing go
//! through the pieces, so they see the edited text; nothing touches the file until it is saved.
//!
//! **Saving** streams a new file into a temporary file next to the target: the file's own lines are copied byte for byte
//! (their line endings and any bytes that are not valid in the encoding stay exactly as they were), the typed lines are
//! encoded. While it copies, the save reads the *whole* original once and checks its CRC-32 against the one indexing
//! computed, so a file that was changed in place while it was open is never mixed into the result. The temporary file is
//! flushed to the disk (`fsync`), then renamed over the target, and the folder is flushed too where the system allows it.
//! The original is never written to; on any error it is left as it was, the temporary file is removed and the edits are
//! kept, so the user can try again or save somewhere else. The new file's index is built while it is written, so a 10 GB
//! file need not be indexed again after a save.
//!
//! Before a save overwrites the file, the file at the path is compared with what was opened (size, modification time,
//! identity and a CRC of sampled blocks); when anything differs the save is refused with [`Error::Conflict`] unless the
//! user said to overwrite.
//!
//! **Memory** stays bounded however large the file is: the typed text in the document and in the undo history together is
//! at most [`MAX_OVERLAY_BYTES`] (each line also counts [`LINE_COST`] bytes), the pieces in both at most [`MAX_PIECES`],
//! the undo steps at most [`MAX_UNDO`]. When an edit would pass a limit the oldest undo steps are dropped first; when that
//! is not enough the edit is refused with [`Error::Limit`] and nothing changes.
//!
//! The overlay is not kept across a restart of the app: it refers to lines of one exact version of the file.

mod sys;
#[cfg(test)]
mod tests;

use crate::encoding::{self, TextEncoding};
use crate::eol::Eol;
use crate::largefile::{
    cancelled, cut_units, line_matches, lock, read_full_at, utf16_len, BackLines, ColumnCursor,
    Direction, FwdLines, Hit, IndexOptions, IndexStatus, Indexed, LargeFile, LargeQuery, LineText,
    LinesChunk, OpenInfo, Scan, SearchPos, Term, Unit, MAX_LINE_BYTES,
};
use crate::{fileio, Error, Result};
use regex::Regex;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::SystemTime;

/// Typed text kept in memory, in the document and the undo history together.
pub const MAX_OVERLAY_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes counted for every typed line besides its text (the string, its length and its line ending).
pub const LINE_COST: u64 = 48;
/// Pieces in the document and the undo history together (about 40 bytes each, plus 8 for the line index).
pub const MAX_PIECES: usize = 400_000;
/// Undo steps kept.
pub const MAX_UNDO: usize = 10_000;
/// Longest line (encoded) that can be edited.
pub const MAX_EDIT_LINE_BYTES: usize = 1024 * 1024;
/// Most lines one edit may put in.
pub const MAX_LINES_PER_EDIT: usize = 10_000;
/// Room left over on the drive after a save.
const SPACE_MARGIN: u64 = 8 * 1024 * 1024;
/// Size of one read or write while saving.
const SAVE_BLOCK: usize = 1024 * 1024;

fn rlock<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

fn wlock<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

/// A line that was typed (or changed), without its terminator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewLine {
    pub(crate) text: String,
    pub(crate) term: Term,
    /// Length of `text` in the file's encoding.
    enc_len: u32,
}

impl NewLine {
    fn cost(&self) -> u64 {
        self.text.len() as u64 + LINE_COST
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Lines `lines` of the file, which take up the bytes `bytes` (terminators included).
    Orig {
        lines: Range<u64>,
        bytes: Range<u64>,
    },
    New(Vec<NewLine>),
}

impl Piece {
    fn lines(&self) -> u64 {
        match self {
            Piece::Orig { lines, .. } => lines.end - lines.start,
            Piece::New(v) => v.len() as u64,
        }
    }

    fn cost(&self) -> u64 {
        match self {
            Piece::Orig { .. } => 0,
            Piece::New(v) => v.iter().map(NewLine::cost).sum(),
        }
    }
}

fn cost_of(pieces: &[Piece]) -> u64 {
    pieces.iter().map(Piece::cost).sum()
}

/// One undoable step: at virtual line `at`, `inserted` lines replaced the lines of `removed`.
#[derive(Debug)]
struct Change {
    at: u64,
    removed: Vec<Piece>,
    inserted: u64,
    /// Typed text held by `removed`.
    cost: u64,
}

/// The piece table over one fully indexed version of the file.
#[derive(Debug)]
pub(crate) struct Overlay {
    ix: Indexed,
    pub(crate) pieces: Vec<Piece>,
    /// Virtual line at which each piece starts.
    starts: Vec<u64>,
    total: u64,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
    /// Typed text in `pieces`.
    live: u64,
    /// Typed text and pieces in `undo` and `redo`.
    hist: u64,
    hist_pieces: usize,
    /// Bumped by every change, so a replace that scanned without the lock can tell that nothing changed meanwhile.
    version: u64,
}

impl Overlay {
    fn fresh(ix: Indexed) -> Overlay {
        let pieces = if ix.lines > 0 {
            vec![Piece::Orig {
                lines: 0..ix.lines,
                bytes: ix.base..ix.size,
            }]
        } else {
            Vec::new()
        };
        let mut o = Overlay {
            ix,
            pieces,
            starts: Vec::new(),
            total: 0,
            undo: VecDeque::new(),
            redo: Vec::new(),
            live: 0,
            hist: 0,
            hist_pieces: 0,
            version: 0,
        };
        o.reindex();
        o
    }

    /// The text differs from the file.
    fn dirty(&self) -> bool {
        match self.pieces.as_slice() {
            [] => self.ix.lines > 0,
            [Piece::Orig { lines, bytes }] => {
                *lines != (0..self.ix.lines) || *bytes != (self.ix.base..self.ix.size)
            }
            _ => true,
        }
    }

    fn reindex(&mut self) {
        self.starts.clear();
        let mut v = 0;
        for p in &self.pieces {
            self.starts.push(v);
            v += p.lines();
        }
        self.total = v;
    }

    /// The piece that holds virtual line `v` (< total) and the index of the line in it.
    fn find(&self, v: u64) -> (usize, u64) {
        let i = self.starts.partition_point(|&s| s <= v) - 1;
        (i, v - self.starts[i])
    }

    /// Makes a piece start at virtual line `v` (splitting one when needed) and returns its index.
    fn split_at(&mut self, v: u64, off: &dyn Fn(u64) -> Result<u64>) -> Result<usize> {
        if v >= self.total {
            return Ok(self.pieces.len());
        }
        let (i, k) = self.find(v);
        if k == 0 {
            return Ok(i);
        }
        let tail = match &mut self.pieces[i] {
            Piece::Orig { lines, bytes } => {
                let at = off(lines.start + k)?;
                let t = Piece::Orig {
                    lines: lines.start + k..lines.end,
                    bytes: at..bytes.end,
                };
                lines.end = lines.start + k;
                bytes.end = at;
                t
            }
            Piece::New(v) => Piece::New(v.split_off(k as usize)),
        };
        self.pieces.insert(i + 1, tail);
        self.starts.insert(i + 1, v);
        Ok(i + 1)
    }

    /// The pieces `[i0, i1)` that cover lines `[at, at + count)` exactly.
    fn prepare(
        &mut self,
        at: u64,
        count: u64,
        off: &dyn Fn(u64) -> Result<u64>,
    ) -> Result<(usize, usize)> {
        let i0 = self.split_at(at, off)?;
        let i1 = self.split_at(at + count, off)?;
        Ok((i0, i1))
    }

    /// Replaces pieces `[i0, i1)` with `insert` and returns what was there.
    fn splice_at(&mut self, i0: usize, i1: usize, insert: Vec<Piece>) -> Vec<Piece> {
        let added = cost_of(&insert);
        let removed: Vec<Piece> = self.pieces.splice(i0..i1, insert).collect();
        self.live = self.live + added - cost_of(&removed);
        self.normalize();
        self.reindex();
        self.version += 1;
        removed
    }

    /// Drops empty pieces and joins neighbours that belong together.
    fn normalize(&mut self) {
        let mut out: Vec<Piece> = Vec::with_capacity(self.pieces.len());
        for p in self.pieces.drain(..) {
            if p.lines() == 0 {
                continue;
            }
            match (out.last_mut(), p) {
                (
                    Some(Piece::Orig { lines, bytes }),
                    Piece::Orig {
                        lines: l2,
                        bytes: b2,
                    },
                ) if lines.end == l2.start && bytes.end == b2.start => {
                    lines.end = l2.end;
                    bytes.end = b2.end;
                }
                (Some(Piece::New(a)), Piece::New(b)) => a.extend(b),
                (_, p) => out.push(p),
            }
        }
        self.pieces = out;
    }

    fn used(&self) -> u64 {
        self.live + self.hist
    }

    fn push_undo(&mut self, c: Change) {
        self.hist += c.cost;
        self.hist_pieces += c.removed.len();
        self.undo.push_back(c);
    }

    fn drop_change(&mut self, c: &Change) {
        self.hist -= c.cost;
        self.hist_pieces -= c.removed.len();
    }

    /// Makes room for an edit that adds `bytes` of typed text and up to `pieces` pieces: the redo steps go, then as many
    /// of the oldest undo steps as needed. Refuses (and changes nothing) when even that is not enough.
    fn admit(&mut self, bytes: u64, pieces: usize) -> Result<()> {
        let redo_cost: u64 = self.redo.iter().map(|c| c.cost).sum();
        let redo_pieces: usize = self.redo.iter().map(|c| c.removed.len()).sum();
        let mut used = self.used() - redo_cost + bytes;
        let mut count = self.pieces.len() + self.hist_pieces - redo_pieces + pieces + 3;
        let mut steps = self.undo.len() + 1;
        let mut drop = 0;
        for c in &self.undo {
            if used <= MAX_OVERLAY_BYTES && count <= MAX_PIECES && steps <= MAX_UNDO {
                break;
            }
            used -= c.cost;
            count -= c.removed.len();
            steps -= 1;
            drop += 1;
        }
        if used > MAX_OVERLAY_BYTES || count > MAX_PIECES {
            return Err(Error::Limit(format!(
                "the edit is too big to keep in memory (at most {} MB of changed text and {} changed places until the file is saved); save the file to go on",
                MAX_OVERLAY_BYTES >> 20,
                MAX_PIECES
            )));
        }
        for c in std::mem::take(&mut self.redo) {
            self.drop_change(&c);
        }
        for _ in 0..drop {
            if let Some(c) = self.undo.pop_front() {
                self.drop_change(&c);
            }
        }
        Ok(())
    }
}

/// Bytes of a line terminator in the file's encoding.
fn term_bytes(unit: Unit, term: Term) -> Vec<u8> {
    let w = unit.width();
    let mut out = Vec::with_capacity(2 * w);
    if matches!(term, Term::CrLf | Term::Cr) {
        out.extend_from_slice(&unit.ascii(b'\r')[..w]);
    }
    if matches!(term, Term::CrLf | Term::Lf) {
        out.extend_from_slice(&unit.ascii(b'\n')[..w]);
    }
    out
}

/// `text` in `enc`, without a BOM; `None` when the encoding cannot hold every character of it.
pub(crate) fn encode_line(text: &str, enc: TextEncoding) -> Option<Vec<u8>> {
    match enc {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => Some(text.as_bytes().to_vec()),
        TextEncoding::Utf16Le => Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        TextEncoding::Utf16Be => Some(text.encode_utf16().flat_map(u16::to_be_bytes).collect()),
        TextEncoding::Latin1 => text
            .chars()
            .map(|c| u8::try_from(u32::from(c)).ok())
            .collect(),
        TextEncoding::Legacy(_) => {
            let e = encoding::encode(text, enc);
            (!e.lossy).then_some(e.bytes)
        }
    }
}

/// A line of the edited text, as the walks below hand it out.
struct VLine<'a> {
    line: u64,
    text: &'a str,
    truncated: bool,
    term: Term,
    /// Where the line starts in the file (0 for a typed line).
    offset: u64,
    /// For a line of the file: its bytes (at most the cap of the walk) and where the next line starts.
    raw: Option<(&'a [u8], u64)>,
}

/// What the viewer may do: edit, or not and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditState {
    pub editable: bool,
    /// Why the file cannot be edited now: "indexing" (the index is not complete yet), "saving", "oddLength" (UTF-16 with
    /// an odd number of bytes), or `None`.
    pub reason: Option<&'static str>,
    pub dirty: bool,
    /// Lines of the edited text, once known.
    pub lines: Option<u64>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// Undo steps.
    pub changes: u64,
    /// Memory the edits and their history take, and the limit.
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub saving: bool,
}

/// A line handed to the viewer for editing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditLine {
    pub text: String,
    pub editable: bool,
    /// Why the line cannot be edited: "long" (longer than the editing limit), "cr" (a carriage return inside the line,
    /// which a one-line field would lose), "invalid" (bytes that are not valid in the encoding), or `None`.
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Undone {
    pub state: EditState,
    /// The first line the step changed, to scroll to.
    pub line: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Replaced {
    pub state: EditState,
    /// Where to search on from: just after the replacement.
    pub line: u64,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplacedAll {
    pub state: EditState,
    /// Lines changed and matches replaced.
    pub lines: u64,
    pub replacements: u64,
    /// Lines with a match that were left alone because they cannot be edited (see [`EditLine::reason`]).
    pub skipped: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub info: OpenInfo,
    pub status: IndexStatus,
    pub edit: EditState,
    pub mtime_ms: i64,
}

/// What a check of the file on disk found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskState {
    /// The file at the path is not the one that was opened (or last saved) any more.
    pub changed: bool,
    pub missing: bool,
}

/// What identifies the content of a file without reading all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    mtime: Option<SystemTime>,
    id: Option<(u64, u64)>,
    sample: u32,
}

/// Blocks read for the sampled CRC: the head, the tail and evenly spread ones between.
const SAMPLE_BLOCKS: u64 = 16;
const SAMPLE_BYTES: usize = 4096;

fn fingerprint_of(file: &File) -> io::Result<Fingerprint> {
    let meta = file.metadata()?;
    let size = meta.len();
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; SAMPLE_BYTES];
    let mut offsets: Vec<u64> = (0..SAMPLE_BLOCKS)
        .map(|i| size / SAMPLE_BLOCKS * i)
        .collect();
    offsets.push(size.saturating_sub(SAMPLE_BYTES as u64));
    for off in offsets {
        let got = read_full_at(file, &mut buf, off)?;
        crc.update(&buf[..got]);
    }
    Ok(Fingerprint {
        size,
        mtime: meta.modified().ok(),
        id: sys::file_id(file, &meta),
        sample: crc.finalize(),
    })
}

/// The fingerprint of the file at `path`, `None` when there is none.
fn fingerprint(path: &Path) -> Result<Option<Fingerprint>> {
    match fileio::regular_file_metadata(path) {
        Ok(_) => {}
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(Some(fingerprint_of(&f)?))
}

/// Clears a flag when dropped.
struct Flag<'a>(&'a AtomicBool);

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Removes the temporary file of a save that did not get to the rename.
struct TempFile(Option<PathBuf>);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The output of a save: writes, counts the lines of what it wrote and reports progress.
struct Out<'a> {
    w: BufWriter<File>,
    scan: Scan,
    unit: Unit,
    /// The last code unit written was `\r`.
    last_cr: bool,
    progress: &'a AtomicU64,
    #[cfg(test)]
    fail_after: u64,
}

impl Out<'_> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        if b.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        if self.scan.len() + b.len() as u64 > self.fail_after {
            return Err(io::Error::other("injected write failure"));
        }
        self.w.write_all(b)?;
        self.scan.feed(b);
        self.last_cr = self.unit.ends_with_cr(b);
        self.progress.store(self.scan.len(), Ordering::Relaxed);
        Ok(())
    }

    /// Writes everything out and flushes it to the disk.
    fn finish(self) -> io::Result<(File, Scan)> {
        let f = self.w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        Ok((f, self.scan))
    }
}

/// Reads the original from start to end exactly once, whatever is copied, and checks its CRC.
struct Src<'a> {
    file: &'a File,
    pos: u64,
    crc: crc32fast::Hasher,
    buf: Vec<u8>,
}

impl Src<'_> {
    fn step(&mut self, to: u64, mut out: Option<&mut Out>) -> Result<()> {
        while self.pos < to {
            let n = (to - self.pos).min(SAVE_BLOCK as u64) as usize;
            let got = read_full_at(self.file, &mut self.buf[..n], self.pos)?;
            if got < n {
                return Err(Error::Msg(
                    "the file got shorter while it was being saved; nothing was written".into(),
                ));
            }
            self.crc.update(&self.buf[..n]);
            if let Some(o) = out.as_deref_mut() {
                o.put(&self.buf[..n])?;
            }
            self.pos += n as u64;
        }
        Ok(())
    }
}

/// A large file open in the viewer, with the edits made to it.
pub struct LargeDoc {
    file: Arc<LargeFile>,
    ov: RwLock<Option<Overlay>>,
    saving: AtomicBool,
    /// Bytes written and to write by the save that runs now.
    written: AtomicU64,
    to_write: AtomicU64,
    /// The file as it was opened or last saved.
    fp: Mutex<Option<Fingerprint>>,
    #[cfg(test)]
    pub(crate) fail_after: AtomicU64,
}

impl LargeDoc {
    pub fn open(
        path: &Path,
        opts: IndexOptions,
        encoding: Option<TextEncoding>,
    ) -> Result<(LargeDoc, OpenInfo)> {
        let (file, info) = LargeFile::open_with(path, opts, encoding)?;
        let fp = fingerprint_of(&file.handle()).ok();
        Ok((
            LargeDoc {
                file: Arc::new(file),
                ov: RwLock::new(None),
                saving: AtomicBool::new(false),
                written: AtomicU64::new(0),
                to_write: AtomicU64::new(0),
                fp: Mutex::new(fp),
                #[cfg(test)]
                fail_after: AtomicU64::new(u64::MAX),
            },
            info,
        ))
    }

    /// The indexed file underneath (for the background indexer).
    pub fn file(&self) -> &Arc<LargeFile> {
        &self.file
    }

    fn dominant(&self) -> Term {
        match self.file.eol() {
            Eol::Crlf => Term::CrLf,
            _ => Term::Lf,
        }
    }

    fn off_fn(&self) -> impl Fn(u64) -> Result<u64> + '_ {
        move |line| {
            self.file
                .line_offset(line)?
                .ok_or_else(|| Error::Msg(format!("line {} is not indexed", line + 1)))
        }
    }

    /// The lock for a change to the edits. Refused at once while a save runs (which holds the read lock until it is
    /// done), so an edit never waits for a save, and readers never wait behind an edit that does.
    fn edit_lock(&self) -> Result<RwLockWriteGuard<'_, Option<Overlay>>> {
        if self.saving.load(Ordering::Acquire) {
            return Err(Error::Msg("the file is being saved".into()));
        }
        Ok(wlock(&self.ov))
    }

    /// Why the file cannot be edited now, if it cannot.
    fn blocked(&self, ix: Option<&Indexed>) -> Option<&'static str> {
        if self.saving.load(Ordering::Acquire) {
            return Some("saving");
        }
        let ix = ix?;
        if self.file.unit().width() == 2 && !(ix.size - ix.base).is_multiple_of(2) {
            return Some("oddLength");
        }
        None
    }

    /// The overlay to edit: a fresh one over the current index while there are no edits (the index may have grown).
    fn overlay<'a>(
        &self,
        g: &'a mut RwLockWriteGuard<'_, Option<Overlay>>,
    ) -> Result<&'a mut Overlay> {
        let ix = self.file.indexed();
        if let Some(why) = self.blocked(ix.as_ref()) {
            return Err(Error::Msg(match why {
                "saving" => "the file is being saved".into(),
                _ => "this UTF-16 file has an odd number of bytes and cannot be edited".into(),
            }));
        }
        let Some(ix) = ix else {
            return Err(Error::Msg(
                "the file can be edited once it is completely indexed".into(),
            ));
        };
        // Without edits the index may have grown (follow mode) since the overlay was made: it starts over then.
        let stale = match g.as_ref() {
            None => true,
            Some(o) if o.ix == ix => false,
            Some(o) if !o.dirty() => true,
            Some(_) => {
                return Err(Error::Msg(
                    "internal: the edits refer to another version of the file".into(),
                ))
            }
        };
        if stale {
            **g = Some(Overlay::fresh(ix));
        }
        Ok(g.as_mut().expect("set above"))
    }

    fn state_of(&self, ov: Option<&Overlay>) -> EditState {
        let ix = self.file.indexed();
        let reason = match self.blocked(ix.as_ref()) {
            Some(r) => Some(r),
            None if ix.is_none() => Some("indexing"),
            None => None,
        };
        let dirty = ov.is_some_and(Overlay::dirty);
        EditState {
            editable: reason.is_none(),
            reason,
            dirty,
            lines: match ov {
                Some(o) if dirty => Some(o.total),
                _ => ix.map(|i| i.lines),
            },
            can_undo: ov.is_some_and(|o| !o.undo.is_empty()),
            can_redo: ov.is_some_and(|o| !o.redo.is_empty()),
            changes: ov.map_or(0, |o| o.undo.len() as u64),
            used_bytes: ov.map_or(0, Overlay::used),
            limit_bytes: MAX_OVERLAY_BYTES,
            saving: self.saving.load(Ordering::Acquire),
        }
    }

    pub fn edit_state(&self) -> EditState {
        self.state_of(rlock(&self.ov).as_ref())
    }

    /// Bytes written so far and in all by the save that runs now.
    pub fn save_progress(&self) -> (u64, u64) {
        (
            self.written.load(Ordering::Relaxed),
            self.to_write.load(Ordering::Relaxed),
        )
    }

    /// The overlay when it holds edits (reading then goes through it).
    fn edited<'a>(&self, g: &'a RwLockReadGuard<'_, Option<Overlay>>) -> Option<&'a Overlay> {
        g.as_ref().filter(|o| o.dirty())
    }

    pub fn status(&self) -> IndexStatus {
        let mut st = self.file.status();
        if let Some(o) = self.edited(&rlock(&self.ov)) {
            st.indexed_lines = o.total;
            st.total_lines = Some(o.total);
        }
        st
    }

    /// Picks up growth of the file (follow mode); refused while there are edits, which refer to the file as it was.
    pub fn refresh(&self) -> Result<IndexStatus> {
        let g = rlock(&self.ov);
        if g.as_ref().is_some_and(|o| o.dirty()) || self.saving.load(Ordering::Acquire) {
            return Err(Error::Msg(
                "the file has unsaved edits and is not read again".into(),
            ));
        }
        let st = self.file.refresh()?;
        if st.reset {
            *lock(&self.fp) = fingerprint_of(&self.file.handle()).ok();
        }
        Ok(st)
    }

    // ---- walking the edited text ---------------------------------------------------------------------

    /// Calls `f` for lines `[from, to)` in order until it returns `true`. Lines of the file keep at most `cap` bytes.
    fn walk_fwd(
        &self,
        ov: &Overlay,
        from: u64,
        to: u64,
        cap: usize,
        f: &mut dyn FnMut(&VLine) -> Result<bool>,
    ) -> Result<()> {
        let to = to.min(ov.total);
        let mut v = from;
        while v < to {
            let (i, k) = ov.find(v);
            let n = (ov.pieces[i].lines() - k).min(to - v);
            match &ov.pieces[i] {
                Piece::Orig { lines, bytes } => {
                    let off = if k == 0 {
                        bytes.start
                    } else {
                        self.off_fn()(lines.start + k)?
                    };
                    let mut fl = FwdLines::new(
                        self.file.handle(),
                        off,
                        bytes.end,
                        self.file.io_block(true),
                        self.file.unit(),
                    );
                    for _ in 0..n {
                        let Some(r) = fl.next_line(cap)? else {
                            return Err(Error::Msg("the file changed while it was read".into()));
                        };
                        let raw = fl.bytes(&r);
                        let text = self.file.decode_line(raw, r.truncated);
                        let stop = f(&VLine {
                            line: v,
                            text: &text,
                            truncated: r.truncated,
                            term: r.term,
                            offset: r.offset,
                            raw: Some((raw, fl.line_off)),
                        })?;
                        if stop {
                            return Ok(());
                        }
                        v += 1;
                    }
                }
                Piece::New(lines) => {
                    for nl in &lines[k as usize..(k + n) as usize] {
                        let stop = f(&VLine {
                            line: v,
                            text: &nl.text,
                            truncated: false,
                            term: nl.term,
                            offset: 0,
                            raw: None,
                        })?;
                        if stop {
                            return Ok(());
                        }
                        v += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// Calls `f` for lines `from - 1` down to `down_to` until it returns `true`.
    fn walk_back(
        &self,
        ov: &Overlay,
        from: u64,
        down_to: u64,
        cap: usize,
        f: &mut dyn FnMut(&VLine) -> Result<bool>,
    ) -> Result<()> {
        let mut v = from.min(ov.total);
        while v > down_to {
            let (i, k) = ov.find(v - 1);
            let lowest = ov.starts[i].max(down_to);
            match &ov.pieces[i] {
                Piece::Orig { lines, bytes } => {
                    let boundary = if k + 1 == lines.end - lines.start {
                        bytes.end
                    } else {
                        self.off_fn()(lines.start + k + 1)?
                    };
                    let mut bl = BackLines::new(
                        self.file.handle(),
                        bytes.start,
                        boundary,
                        self.file.io_block(true),
                        self.file.unit(),
                    )?;
                    while v > lowest {
                        let Some(r) = bl.prev_line(cap)? else {
                            return Err(Error::Msg("the file changed while it was read".into()));
                        };
                        let raw = bl.bytes(&r);
                        let text = self.file.decode_line(raw, r.truncated);
                        let stop = f(&VLine {
                            line: v - 1,
                            text: &text,
                            truncated: r.truncated,
                            term: r.term,
                            offset: r.offset,
                            raw: None,
                        })?;
                        if stop {
                            return Ok(());
                        }
                        v -= 1;
                    }
                }
                Piece::New(lines) => {
                    let st = ov.starts[i];
                    while v > lowest {
                        let nl = &lines[(v - 1 - st) as usize];
                        let stop = f(&VLine {
                            line: v - 1,
                            text: &nl.text,
                            truncated: false,
                            term: nl.term,
                            offset: 0,
                            raw: None,
                        })?;
                        if stop {
                            return Ok(());
                        }
                        v -= 1;
                    }
                }
            }
        }
        Ok(())
    }

    // ---- reading and searching ---------------------------------------------------------------------------

    /// Decoded lines `[first, first + count)` of the edited text (see [`LargeFile::read_lines`]).
    pub fn read_lines(&self, first: u64, count: usize, max_chars: usize) -> Result<LinesChunk> {
        let g = rlock(&self.ov);
        let Some(ov) = self.edited(&g) else {
            return self.file.read_lines(first, count, max_chars);
        };
        let cap = MAX_LINE_BYTES.min(max_chars.saturating_mul(4).saturating_add(8));
        let mut lines = Vec::with_capacity(count.min(4096));
        let to = first.saturating_add(count as u64);
        self.walk_fwd(ov, first, to, cap, &mut |l| {
            let (cut_at, cut) = cut_units(l.text, max_chars);
            lines.push(LineText {
                text: l.text[..cut_at].to_owned(),
                truncated: l.truncated || cut,
                offset: l.offset,
                edited: l.raw.is_none(),
            });
            Ok(false)
        })?;
        Ok(LinesChunk {
            first,
            available: first < ov.total,
            eof: lines.len() < count,
            lines,
            total_lines: Some(ov.total),
        })
    }

    fn hit(&self, l: &VLine, range: Range<usize>, wrapped: bool) -> Hit {
        self.file.make_hit(l.text, l.line, l.offset, range, wrapped)
    }

    /// Like [`LargeFile::search`], over the edited text.
    pub fn search(
        &self,
        q: &LargeQuery,
        from: SearchPos,
        dir: Direction,
        cancel: &AtomicBool,
    ) -> Result<Option<Hit>> {
        let g = rlock(&self.ov);
        let Some(ov) = self.edited(&g) else {
            return self.file.search(q, from, dir, cancel);
        };
        let re = q.build()?;
        match dir {
            Direction::Forward => self.search_forward(ov, &re, from, cancel),
            Direction::Backward => self.search_backward(ov, &re, from, cancel),
        }
    }

    fn search_forward(
        &self,
        ov: &Overlay,
        re: &Regex,
        from: SearchPos,
        cancel: &AtomicBool,
    ) -> Result<Option<Hit>> {
        let mut hit = None;
        let mut last = ov.total;
        if from.line < ov.total {
            self.walk_fwd(ov, from.line, ov.total, MAX_LINE_BYTES, &mut |l| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let min_col = (l.line == from.line).then_some(from.column);
                let mut cols = ColumnCursor::new();
                for m in line_matches(re, l.text) {
                    if min_col.is_some_and(|c| cols.at(l.text, m.start()) < c) {
                        continue;
                    }
                    hit = Some(self.hit(l, m.range(), false));
                    return Ok(true);
                }
                Ok(false)
            })?;
            if hit.is_some() {
                return Ok(hit);
            }
            last = from.line + 1;
        }
        self.walk_fwd(ov, 0, last, MAX_LINE_BYTES, &mut |l| {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if let Some(m) = line_matches(re, l.text).next() {
                hit = Some(self.hit(l, m.range(), true));
                return Ok(true);
            }
            Ok(false)
        })?;
        Ok(hit)
    }

    fn search_backward(
        &self,
        ov: &Overlay,
        re: &Regex,
        from: SearchPos,
        cancel: &AtomicBool,
    ) -> Result<Option<Hit>> {
        let mut hit = None;
        let mut stop = 0;
        let mut wrapped = false;
        let last_in = |l: &VLine, hit: &mut Option<Hit>, wrapped: bool| {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if let Some(m) = line_matches(re, l.text).last() {
                *hit = Some(self.hit(l, m.range(), wrapped));
                return Ok(true);
            }
            Ok(false)
        };
        if from.line < ov.total {
            self.walk_fwd(ov, from.line, from.line + 1, MAX_LINE_BYTES, &mut |l| {
                let mut cols = ColumnCursor::new();
                let m = line_matches(re, l.text)
                    .take_while(|m| cols.at(l.text, m.start()) < from.column)
                    .last();
                if let Some(m) = m {
                    hit = Some(self.hit(l, m.range(), false));
                }
                Ok(true)
            })?;
            if hit.is_some() {
                return Ok(hit);
            }
            self.walk_back(ov, from.line, 0, MAX_LINE_BYTES, &mut |l| {
                last_in(l, &mut hit, false)
            })?;
            if hit.is_some() {
                return Ok(hit);
            }
            wrapped = true;
            stop = from.line;
        }
        self.walk_back(ov, ov.total, stop, MAX_LINE_BYTES, &mut |l| {
            last_in(l, &mut hit, wrapped)
        })?;
        Ok(hit)
    }

    /// Like [`LargeFile::count_matches`], over the edited text.
    pub fn count_matches(
        &self,
        q: &LargeQuery,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64> {
        let g = rlock(&self.ov);
        let Some(ov) = self.edited(&g) else {
            return self.file.count_matches(q, cancel, progress);
        };
        let re = q.build()?;
        let mut total = 0u64;
        self.walk_fwd(ov, 0, ov.total, MAX_LINE_BYTES, &mut |l| {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            total += line_matches(&re, l.text).count() as u64;
            if l.line.is_multiple_of(1024) {
                progress(l.line);
            }
            Ok(false)
        })?;
        Ok(total)
    }

    // ---- editing ---------------------------------------------------------------------------------------

    /// Why line `l` cannot be edited as text, if it cannot.
    fn line_problem(&self, l: &VLine) -> Option<&'static str> {
        let (raw, _) = l.raw?;
        if l.truncated || raw.len() > MAX_EDIT_LINE_BYTES {
            return Some("long");
        }
        if l.text.contains('\r') {
            return Some("cr");
        }
        if encode_line(l.text, self.file.encoding()).as_deref() != Some(raw) {
            return Some("invalid");
        }
        None
    }

    /// Line `line` of the edited text, for editing.
    pub fn line_for_edit(&self, line: u64) -> Result<EditLine> {
        let mut g = self.edit_lock()?;
        let ov = self.overlay(&mut g)?;
        if line >= ov.total {
            return Err(Error::Msg(format!("there is no line {}", line + 1)));
        }
        let mut out = None;
        self.walk_fwd(ov, line, line + 1, MAX_EDIT_LINE_BYTES + 8, &mut |l| {
            let reason = self.line_problem(l);
            out = Some(EditLine {
                text: if l.truncated {
                    String::new()
                } else {
                    l.text.to_owned()
                },
                editable: reason.is_none(),
                reason,
            });
            Ok(true)
        })?;
        out.ok_or_else(|| Error::Msg("the line could not be read".into()))
    }

    fn term_of(&self, ov: &Overlay, line: u64) -> Result<Term> {
        let mut t = None;
        self.walk_fwd(ov, line, line + 1, 0, &mut |l| {
            t = Some(l.term);
            Ok(true)
        })?;
        t.ok_or_else(|| Error::Msg("the line could not be read".into()))
    }

    /// Checks typed text and encodes it as a line of the file.
    fn new_line(&self, text: String, term: Term) -> Result<NewLine> {
        if text.contains(['\n', '\r']) {
            return Err(Error::Msg("a line cannot contain a line break".into()));
        }
        let enc = self.file.encoding();
        let Some(bytes) = encode_line(&text, enc) else {
            return Err(Error::Lossy(enc.label().into()));
        };
        if bytes.len() > MAX_EDIT_LINE_BYTES {
            return Err(Error::Limit(format!(
                "a line can be at most {} MB long here",
                MAX_EDIT_LINE_BYTES >> 20
            )));
        }
        Ok(NewLine {
            text,
            term,
            enc_len: bytes.len() as u32,
        })
    }

    /// Replaces lines `[first, first + count)` of the edited text with `lines`: one undo step. Lines of the file that are
    /// replaced (not only deleted) must be editable (see [`LargeDoc::line_for_edit`]). Line endings: the new lines take
    /// the ending of the first replaced line, the last new line that of the last replaced line, so the ending of every
    /// untouched line stays as it was.
    pub fn edit(&self, first: u64, count: u64, lines: Vec<String>) -> Result<EditState> {
        let mut g = self.edit_lock()?;
        let ov = self.overlay(&mut g)?;
        self.edit_in(ov, first, count, lines)?;
        Ok(self.state_of(Some(ov)))
    }

    fn edit_in(&self, ov: &mut Overlay, first: u64, count: u64, lines: Vec<String>) -> Result<()> {
        if first > ov.total || count > ov.total - first {
            return Err(Error::Msg("the lines to change are not in the file".into()));
        }
        if lines.len() > MAX_LINES_PER_EDIT {
            return Err(Error::Limit(format!(
                "at most {MAX_LINES_PER_EDIT} lines can be put in at once"
            )));
        }
        if !lines.is_empty() {
            if count > MAX_LINES_PER_EDIT as u64 {
                return Err(Error::Limit(format!(
                    "at most {MAX_LINES_PER_EDIT} lines can be changed at once"
                )));
            }
            let mut same = count == lines.len() as u64;
            let mut problem = None;
            self.walk_fwd(
                ov,
                first,
                first + count,
                MAX_EDIT_LINE_BYTES + 8,
                &mut |l| {
                    problem = self.line_problem(l);
                    same &= lines
                        .get((l.line - first) as usize)
                        .is_some_and(|t| t == l.text);
                    Ok(problem.is_some())
                },
            )?;
            if let Some(p) = problem {
                return Err(Error::Msg(format!("the line cannot be edited ({p})")));
            }
            if same {
                return Ok(());
            }
        } else if count == 0 {
            return Ok(());
        }
        let dominant = self.dominant();
        let t_first = if count > 0 {
            Some(self.term_of(ov, first)?)
        } else {
            None
        };
        let t_last = if count > 0 {
            Some(self.term_of(ov, first + count - 1)?)
        } else if first == ov.total && ov.total > 0 {
            Some(self.term_of(ov, ov.total - 1)?)
        } else {
            None
        };
        let fill = match t_first {
            Some(t @ (Term::Lf | Term::CrLf)) => t,
            _ => dominant,
        };
        let m = lines.len();
        let mut new = Vec::with_capacity(m);
        for (i, text) in lines.into_iter().enumerate() {
            let term = if i + 1 == m {
                t_last.unwrap_or(fill)
            } else {
                fill
            };
            new.push(self.new_line(text, term)?);
        }
        let insert = if new.is_empty() {
            Vec::new()
        } else {
            vec![Piece::New(new)]
        };
        ov.admit(cost_of(&insert), 1)?;
        let off = self.off_fn();
        let (i0, i1) = ov.prepare(first, count, &off)?;
        let inserted = m as u64;
        let removed = ov.splice_at(i0, i1, insert);
        let cost = cost_of(&removed);
        ov.push_undo(Change {
            at: first,
            removed,
            inserted,
            cost,
        });
        Ok(())
    }

    fn step(&self, undo: bool) -> Result<Option<Undone>> {
        let mut g = self.edit_lock()?;
        if self.saving.load(Ordering::Acquire) {
            return Err(Error::Msg("the file is being saved".into()));
        }
        let Some(ov) = g.as_mut() else {
            return Ok(None);
        };
        let Some(c) = (if undo {
            ov.undo.pop_back()
        } else {
            ov.redo.pop()
        }) else {
            return Ok(None);
        };
        ov.drop_change(&c);
        let off = self.off_fn();
        let (i0, i1) = match ov.prepare(c.at, c.inserted, &off) {
            Ok(r) => r,
            Err(e) => {
                // Nothing changed: the step goes back where it was.
                ov.hist += c.cost;
                ov.hist_pieces += c.removed.len();
                if undo {
                    ov.undo.push_back(c);
                } else {
                    ov.redo.push(c);
                }
                return Err(e);
            }
        };
        let inserted = c.removed.iter().map(Piece::lines).sum();
        let back = ov.splice_at(i0, i1, c.removed);
        let cost = cost_of(&back);
        let back = Change {
            at: c.at,
            removed: back,
            inserted,
            cost,
        };
        ov.hist += back.cost;
        ov.hist_pieces += back.removed.len();
        if undo {
            ov.redo.push(back);
        } else {
            ov.undo.push_back(back);
        }
        let ov = &*ov;
        Ok(Some(Undone {
            state: self.state_of(Some(ov)),
            line: c.at,
        }))
    }

    /// Takes back the last edit; `None` when there is nothing to take back.
    pub fn undo(&self) -> Result<Option<Undone>> {
        self.step(true)
    }

    pub fn redo(&self) -> Result<Option<Undone>> {
        self.step(false)
    }

    /// Replaces the match of `q` that starts at UTF-16 `column` of `line` with `rep` (`$1` and the like refer to groups
    /// when `q.regex`).
    pub fn replace_one(
        &self,
        q: &LargeQuery,
        line: u64,
        column: usize,
        rep: &str,
    ) -> Result<Replaced> {
        let re = q.build()?;
        let mut g = self.edit_lock()?;
        let ov = self.overlay(&mut g)?;
        let mut found: Option<(String, usize)> = None;
        let mut problem = None;
        self.walk_fwd(ov, line, line + 1, MAX_EDIT_LINE_BYTES + 8, &mut |l| {
            problem = self.line_problem(l);
            let mut cols = ColumnCursor::new();
            for caps in re.captures_iter(l.text) {
                let m = caps.get(0).expect("group 0");
                if m.is_empty() || cols.at(l.text, m.start()) != column {
                    continue;
                }
                let mut with = String::new();
                if q.regex {
                    caps.expand(rep, &mut with);
                } else {
                    with.push_str(rep);
                }
                let after = column + utf16_len(&with);
                let text = format!("{}{with}{}", &l.text[..m.start()], &l.text[m.end()..]);
                found = Some((text, after));
                break;
            }
            Ok(true)
        })?;
        if let Some(p) = problem {
            return Err(Error::Msg(format!("the line cannot be edited ({p})")));
        }
        let Some((text, after)) = found else {
            return Err(Error::Msg("the match is not there any more".into()));
        };
        self.edit_in(ov, line, 1, vec![text])?;
        Ok(Replaced {
            state: self.state_of(Some(ov)),
            line,
            column: after,
        })
    }

    /// Replaces every match of `q` with `rep` in one undo step. Lines that cannot be edited are skipped (and counted).
    /// Refused when the changed lines would not fit in the limits; nothing changes then.
    pub fn replace_all(
        &self,
        q: &LargeQuery,
        rep: &str,
        cancel: &AtomicBool,
    ) -> Result<ReplacedAll> {
        let re = q.build()?;
        if rep.contains(['\n', '\r']) {
            return Err(Error::Msg(
                "the replacement cannot contain a line break".into(),
            ));
        }
        let enc = self.file.encoding();
        if encode_line(rep, enc).is_none() {
            return Err(Error::Lossy(enc.label().into()));
        }
        // Scan under the read lock (the viewer keeps reading meanwhile), then apply under the write lock.
        {
            let mut g = self.edit_lock()?;
            self.overlay(&mut g)?;
        }
        let g = rlock(&self.ov);
        let ov = g.as_ref().expect("made above");
        let version = ov.version;
        let mut changes: Vec<(u64, NewLine, Option<Range<u64>>)> = Vec::new();
        let (mut replacements, mut skipped, mut cost) = (0u64, 0u64, 0u64);
        let limit = MAX_OVERLAY_BYTES.saturating_sub(ov.live);
        self.walk_fwd(ov, 0, ov.total, MAX_LINE_BYTES, &mut |l| {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let mut out = String::new();
            let mut last = 0;
            let mut n = 0u64;
            for caps in re.captures_iter(l.text) {
                let m = caps.get(0).expect("group 0");
                if m.is_empty() {
                    continue;
                }
                out.push_str(&l.text[last..m.start()]);
                if q.regex {
                    caps.expand(rep, &mut out);
                } else {
                    out.push_str(rep);
                }
                last = m.end();
                n += 1;
            }
            if n == 0 {
                return Ok(false);
            }
            if self.line_problem(l).is_some() {
                skipped += 1;
                return Ok(false);
            }
            out.push_str(&l.text[last..]);
            if out == l.text {
                return Ok(false);
            }
            let nl = match self.new_line(out, l.term) {
                Ok(nl) => nl,
                Err(_) => {
                    skipped += 1;
                    return Ok(false);
                }
            };
            cost += nl.cost();
            if cost > limit || changes.len() >= MAX_PIECES / 2 {
                return Err(Error::Limit(format!(
                    "too many lines would change to keep them in memory (more than {}); nothing was replaced. Save the file and replace in smaller parts",
                    changes.len()
                )));
            }
            replacements += n;
            changes.push((l.line, nl, l.raw.map(|(_, next)| l.offset..next)));
            Ok(false)
        })?;
        drop(g);
        let mut g = self.edit_lock()?;
        let ov = self.overlay(&mut g)?;
        if ov.version != version {
            return Err(Error::Msg(
                "the text changed while replacing; nothing was replaced".into(),
            ));
        }
        let lines = changes.len() as u64;
        if let (Some(first), Some(last)) = (changes.first(), changes.last()) {
            let (first, last) = (first.0, last.0);
            let insert = self.build_range(ov, first, last, changes)?;
            ov.admit(cost_of(&insert), insert.len())?;
            let off = self.off_fn();
            let (i0, i1) = ov.prepare(first, last + 1 - first, &off)?;
            let removed = ov.splice_at(i0, i1, insert);
            let cost = cost_of(&removed);
            ov.push_undo(Change {
                at: first,
                removed,
                inserted: last + 1 - first,
                cost,
            });
        }
        Ok(ReplacedAll {
            state: self.state_of(Some(ov)),
            lines,
            replacements,
            skipped,
        })
    }

    /// The pieces for lines `[first, last]` with the changed lines (sorted, all in that range) put in.
    fn build_range(
        &self,
        ov: &Overlay,
        first: u64,
        last: u64,
        changes: Vec<(u64, NewLine, Option<Range<u64>>)>,
    ) -> Result<Vec<Piece>> {
        let mut out = Vec::new();
        let mut ch = changes.into_iter().peekable();
        let (i_first, _) = ov.find(first);
        let (i_last, _) = ov.find(last);
        for i in i_first..=i_last {
            let st = ov.starts[i];
            let n = ov.pieces[i].lines();
            let lo = st.max(first);
            let hi = (st + n).min(last + 1);
            match &ov.pieces[i] {
                Piece::New(lines) => {
                    let mut seg = lines[(lo - st) as usize..(hi - st) as usize].to_vec();
                    while let Some((v, _, _)) = ch.peek() {
                        if *v >= hi {
                            break;
                        }
                        let (v, nl, _) = ch.next().expect("peeked");
                        seg[(v - lo) as usize] = nl;
                    }
                    out.push(Piece::New(seg));
                }
                Piece::Orig { lines, bytes } => {
                    let mut cur = lines.start + (lo - st);
                    let mut cur_off = if lo == st { Some(bytes.start) } else { None };
                    while let Some((v, _, _)) = ch.peek() {
                        if *v >= hi {
                            break;
                        }
                        let (v, nl, r) = ch.next().expect("peeked");
                        let r = r.ok_or_else(|| {
                            Error::Msg("internal: a line of the file has no bytes".into())
                        })?;
                        let ol = lines.start + (v - st);
                        if ol > cur {
                            let from = cur_off.ok_or_else(|| {
                                Error::Msg(
                                    "internal: replace range does not start at a change".into(),
                                )
                            })?;
                            out.push(Piece::Orig {
                                lines: cur..ol,
                                bytes: from..r.start,
                            });
                        }
                        out.push(Piece::New(vec![nl]));
                        cur = ol + 1;
                        cur_off = Some(r.end);
                    }
                    let end = lines.start + (hi - st);
                    if end > cur {
                        if hi != st + n {
                            return Err(Error::Msg(
                                "internal: replace range does not end at a change".into(),
                            ));
                        }
                        let from = cur_off.ok_or_else(|| {
                            Error::Msg("internal: replace range does not start at a change".into())
                        })?;
                        out.push(Piece::Orig {
                            lines: cur..end,
                            bytes: from..bytes.end,
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    // ---- saving --------------------------------------------------------------------------------------

    /// Compares the file at the path with what was opened or last saved.
    pub fn check_disk(&self) -> Result<DiskState> {
        let now = fingerprint(&self.file.path())?;
        let then = lock(&self.fp).clone();
        Ok(DiskState {
            changed: now.is_some() && now != then,
            missing: now.is_none(),
        })
    }

    fn check_unchanged(&self, path: &Path) -> Result<()> {
        let now = fingerprint(path)?;
        if now.is_none() || now != *lock(&self.fp) {
            return Err(Error::Conflict(path.display().to_string()));
        }
        Ok(())
    }

    /// Saves the edited text: to the file itself (`to` is `None`), or to `to` ("Save As"; the document then belongs to
    /// that path). Without `force`, overwriting the file itself is refused with [`Error::Conflict`] when it changed on
    /// disk since it was opened or last saved. See the module documentation for how the file is written. Set `cancel` to
    /// stop; nothing is written then.
    pub fn save(&self, to: Option<&Path>, force: bool, cancel: &AtomicBool) -> Result<Saved> {
        if self.saving.swap(true, Ordering::AcqRel) {
            return Err(Error::Msg("the file is already being saved".into()));
        }
        let flag = Flag(&self.saving);
        self.written.store(0, Ordering::Relaxed);
        self.to_write.store(0, Ordering::Relaxed);
        let Some(ix) = self.file.indexed() else {
            return Err(Error::Msg(
                "the file can be saved once it is completely indexed".into(),
            ));
        };
        let g = rlock(&self.ov);
        let fresh;
        let ov = match g.as_ref() {
            Some(o) if o.dirty() => {
                if o.ix != ix {
                    return Err(Error::Msg(
                        "internal: the edits refer to another version of the file".into(),
                    ));
                }
                o
            }
            _ => {
                fresh = Overlay::fresh(ix);
                &fresh
            }
        };
        if self.file.unit().width() == 2 && !(ix.size - ix.base).is_multiple_of(2) {
            return Err(Error::Msg(
                "this UTF-16 file has an odd number of bytes and cannot be saved here".into(),
            ));
        }
        let src_path = self.file.path();
        let target = to.map_or_else(|| src_path.clone(), Path::to_path_buf);
        let same = to.is_none() || same_file(&target, &src_path);
        if same && !force {
            self.check_unchanged(&src_path)?;
        }
        let real = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
        let dir = real
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let last_term = if ix.lines > 0 && !ix.last_nl {
            self.file.line_term(ix.lines - 1)?.unwrap_or(Term::None)
        } else {
            Term::Lf
        };
        let size = self.output_size(ov, &ix, last_term);
        self.to_write.store(size, Ordering::Relaxed);
        if let Some(free) = sys::free_space(&dir) {
            if free < size.saturating_add(SPACE_MARGIN) {
                return Err(Error::NoSpace(size.saturating_add(SPACE_MARGIN), free));
            }
        }
        let (tmp_file, tmp_path) = fileio::create_temp_in(&dir, &name, false).map_err(|e| {
            Error::Msg(format!(
                "no temporary file could be made in {} ({e}); nothing was written. Use Save As to pick another folder",
                dir.display()
            ))
        })?;
        let mut tmp = TempFile(Some(tmp_path.clone()));
        let mut out = Out {
            w: BufWriter::with_capacity(SAVE_BLOCK, tmp_file),
            scan: Scan::new(
                self.file.unit(),
                self.file.options().checkpoint_lines,
                ix.base,
            ),
            unit: self.file.unit(),
            last_cr: false,
            progress: &self.written,
            #[cfg(test)]
            fail_after: self.fail_after.load(Ordering::Relaxed),
        };
        self.stream(ov, &ix, &mut out, cancel)?;
        let (file, scan) = out.finish()?;
        if scan.len() != size {
            return Err(Error::Msg(format!(
                "internal: wrote {} bytes instead of {size}; nothing was saved",
                scan.len()
            )));
        }
        if let Ok(meta) = std::fs::metadata(&real) {
            let _ = file.set_permissions(meta.permissions());
        }
        drop(file);
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        // Once more just before the file is replaced: the save may have taken a while.
        if same && !force {
            self.check_unchanged(&src_path)?;
        }
        sys::replace(&tmp_path, &real).map_err(|e| {
            if sys::is_busy(&e) {
                Error::Msg(format!(
                    "the file could not be replaced while it is open ({e}); nothing was written. Use Save As to save it under another name"
                ))
            } else {
                Error::Io(e)
            }
        })?;
        tmp.0 = None;
        if let Err(e) = sys::sync_dir(&dir) {
            eprintln!(
                "nimble-newt: could not flush the folder {}: {e}",
                dir.display()
            );
        }
        drop(g);
        // The file is written. From here on the document is the new file.
        let mut g = wlock(&self.ov);
        let new_file = File::open(&real)?;
        let fp = fingerprint_of(&new_file).ok();
        self.file.adopt(target.clone(), new_file, scan)?;
        *g = None;
        *lock(&self.fp) = fp;
        drop(g);
        // The state handed back says the save is over.
        drop(flag);
        let info = OpenInfo {
            path: target.to_string_lossy().into_owned(),
            size,
            encoding: self.file.encoding(),
            eol: self.file.eol(),
            bom_len: self.file.bom_len(),
        };
        Ok(Saved {
            info,
            status: self.file.status(),
            edit: self.state_of(None),
            mtime_ms: fileio::mtime_ms(&real).unwrap_or(0),
        })
    }

    fn output_size(&self, ov: &Overlay, ix: &Indexed, last_term: Term) -> u64 {
        let unit = self.file.unit();
        let dominant = term_bytes(unit, self.dominant()).len() as u64;
        let w = unit.width() as u64;
        let n = ov.pieces.len();
        let mut size = ix.base;
        for (i, p) in ov.pieces.iter().enumerate() {
            let last_piece = i + 1 == n;
            match p {
                Piece::Orig { bytes, .. } => {
                    size += bytes.end - bytes.start;
                    if !last_piece && bytes.end == ix.size && !ix.last_nl {
                        size += if last_term == Term::Cr { w } else { dominant };
                    }
                }
                Piece::New(lines) => {
                    for (j, l) in lines.iter().enumerate() {
                        let last = last_piece && j + 1 == lines.len();
                        size += u64::from(l.enc_len)
                            + term_bytes(unit, self.out_term(l.term, last)).len() as u64;
                    }
                }
            }
        }
        size
    }

    /// How a typed line ends in the saved file: only the last line may end without a line break.
    fn out_term(&self, t: Term, last: bool) -> Term {
        match (t, last) {
            (Term::None, false) => self.dominant(),
            (Term::Cr, false) => Term::CrLf,
            (t, _) => t,
        }
    }

    fn stream(&self, ov: &Overlay, ix: &Indexed, out: &mut Out, cancel: &AtomicBool) -> Result<()> {
        let handle = self.file.handle();
        let mut src = Src {
            file: &handle,
            pos: 0,
            crc: crc32fast::Hasher::new(),
            buf: vec![0u8; SAVE_BLOCK],
        };
        let unit = self.file.unit();
        let enc = self.file.encoding();
        src.step(ix.base, Some(out))?;
        let n = ov.pieces.len();
        for (i, p) in ov.pieces.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let last_piece = i + 1 == n;
            match p {
                Piece::Orig { bytes, .. } => {
                    if bytes.start < src.pos {
                        return Err(Error::Msg(
                            "internal: the lines of the file are out of order; nothing was written"
                                .into(),
                        ));
                    }
                    src.step(bytes.start, None)?;
                    src.step(bytes.end, Some(out))?;
                    // The last line of the file had no line break and is not the last line any more. After a lone
                    // `\r` only the `\n` is added.
                    if !last_piece && bytes.end == ix.size && !ix.last_nl {
                        let t = if out.last_cr {
                            Term::Lf
                        } else {
                            self.dominant()
                        };
                        out.put(&term_bytes(unit, t))?;
                    }
                }
                Piece::New(lines) => {
                    for (j, l) in lines.iter().enumerate() {
                        let last = last_piece && j + 1 == lines.len();
                        let bytes = encode_line(&l.text, enc).ok_or_else(|| {
                            Error::Msg("internal: a typed line cannot be encoded".into())
                        })?;
                        out.put(&bytes)?;
                        out.put(&term_bytes(unit, self.out_term(l.term, last)))?;
                    }
                }
            }
        }
        src.step(ix.size, None)?;
        if src.crc.finalize() != ix.crc {
            return Err(Error::Msg(
                "the file was changed by another program while it was open, so the edits no longer fit it; nothing was written"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// The two paths name the same file (or, when either cannot be looked at, the same path).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
