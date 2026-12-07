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

pub mod registry;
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

/// A line that was typed (or changed), without its terminator. The text is shared (`Arc`), so a line that is both in the
/// document and in an undo step is kept once; its allocation is exactly as long as the text (no spare capacity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewLine {
    pub(crate) text: Arc<str>,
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

/// One line swapped in place by a Replace All: what was at `line` and what was put there (both one-line pieces).
#[derive(Debug)]
struct Swap {
    line: u64,
    old: Piece,
    new: Piece,
}

#[derive(Debug)]
enum Change {
    /// At virtual line `at`, `inserted` lines replaced the lines of `removed`.
    Splice {
        at: u64,
        removed: Vec<Piece>,
        inserted: u64,
    },
    /// Single lines replaced in place (sorted by line). Only these lines are kept for undo, whatever lies between them.
    Lines(Vec<Swap>),
}

/// An undo or redo step, with the memory it holds: the typed text that is not in the document, and its pieces.
#[derive(Debug)]
struct Step {
    change: Change,
    cost: u64,
    pieces: usize,
}

impl Step {
    /// A step on the undo stack (`undo`) or the redo stack. For swapped lines the side that is in the document shares its
    /// text with it and is not counted.
    fn new(change: Change, undo: bool) -> Step {
        let (cost, pieces) = match &change {
            Change::Splice { removed, .. } => (cost_of(removed), removed.len()),
            Change::Lines(s) => (
                s.iter()
                    .map(|w| if undo { w.old.cost() } else { w.new.cost() })
                    .sum(),
                2 * s.len(),
            ),
        };
        Step {
            change,
            cost,
            pieces,
        }
    }

    /// The first line the step touches, to scroll to.
    fn line(&self) -> u64 {
        match &self.change {
            Change::Splice { at, .. } => *at,
            Change::Lines(s) => s.first().map_or(0, |w| w.line),
        }
    }
}

/// The piece table over one fully indexed version of the file.
#[derive(Debug)]
pub(crate) struct Overlay {
    ix: Indexed,
    /// The index generation of the document this overlay was made for (see `LargeDoc::gen`).
    gen: u64,
    pub(crate) pieces: Vec<Piece>,
    /// Virtual line at which each piece starts.
    starts: Vec<u64>,
    total: u64,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    /// Typed text in `pieces`.
    live: u64,
    /// Typed text and pieces in `undo` and `redo`.
    hist: u64,
    hist_pieces: usize,
    /// A number that is new after every change (see `next_revision`), so a replace that scanned without the lock can tell that
    /// nothing changed meanwhile, and the viewer can tell that the edits are not the ones it saw.
    version: u64,
}

/// The revision of the edits: one counter for the whole program, so a number is never handed out twice, not even by two
/// overlays of one file (the overlay is made again after a save or when the file is read again).
static REVISION: AtomicU64 = AtomicU64::new(0);

fn next_revision() -> u64 {
    REVISION.fetch_add(1, Ordering::Relaxed) + 1
}

impl Overlay {
    fn fresh(ix: Indexed, gen: u64) -> Overlay {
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
            gen,
            pieces,
            starts: Vec::new(),
            total: 0,
            undo: VecDeque::new(),
            redo: Vec::new(),
            live: 0,
            hist: 0,
            hist_pieces: 0,
            version: next_revision(),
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
        self.version = next_revision();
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

    fn push(&mut self, s: Step, undo: bool) {
        self.hist += s.cost;
        self.hist_pieces += s.pieces;
        if undo {
            self.undo.push_back(s);
        } else {
            self.redo.push(s);
        }
    }

    fn forget(&mut self, s: &Step) {
        self.hist -= s.cost;
        self.hist_pieces -= s.pieces;
    }

    /// Makes room for an edit that adds `bytes` of typed text and up to `pieces` pieces: the redo steps go, then as many
    /// of the oldest undo steps as needed. Refuses (and changes nothing) when even that is not enough.
    fn admit(&mut self, bytes: u64, pieces: usize) -> Result<()> {
        let redo_cost: u64 = self.redo.iter().map(|c| c.cost).sum();
        let redo_pieces: usize = self.redo.iter().map(|c| c.pieces).sum();
        let mut used = self.used() - redo_cost + bytes;
        let mut count = self.pieces.len() + self.hist_pieces - redo_pieces + pieces + 3;
        let mut steps = self.undo.len() + 1;
        let mut drop = 0;
        for c in &self.undo {
            if used <= MAX_OVERLAY_BYTES && count <= MAX_PIECES && steps <= MAX_UNDO {
                break;
            }
            used -= c.cost;
            count -= c.pieces;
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
            self.forget(&c);
        }
        for _ in 0..drop {
            if let Some(c) = self.undo.pop_front() {
                self.forget(&c);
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
    /// For a line of the file: its number in the file.
    orig: Option<u64>,
    /// For a typed line: the line itself.
    new: Option<&'a NewLine>,
}

/// What the viewer may do: edit, or not and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditState {
    pub editable: bool,
    /// Why the file cannot be edited now: "indexing" (the index is not complete yet), "saving", "oddLength" (UTF-16 with
    /// an odd number of bytes), "detached" (the file was changed in place by another program, so the edits can only be
    /// exported, see [`LargeDoc::export_patch`]), or `None`.
    pub reason: Option<&'static str>,
    /// The index generation the state belongs to: hand it back with an edit, so an edit made on lines that were read
    /// before the file was read again (follow mode) is refused instead of landing on other lines.
    pub generation: u64,
    /// The generation that came with the last read that started the file over (a rotated or truncated log, or a file
    /// rewritten in place): lines shown before it are other lines than the ones there now, whatever their text.
    pub reset_generation: u64,
    pub dirty: bool,
    /// Lines of the edited text, once known.
    pub lines: Option<u64>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// Undo steps.
    pub changes: u64,
    /// A number that is different after every edit, undo and redo (and for every new set of edits), and 0 without edits. The
    /// same number means the same edits: unlike `changes` it cannot come back after an undo and another edit of the same size.
    pub revision: u64,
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
                return Err(detached_error());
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
    /// The file as it was opened, last saved or last read again (follow mode).
    fp: Mutex<Option<Fingerprint>>,
    /// Changes whenever the index starts to describe another version of the file: a refresh that read something new
    /// (follow mode), and a save. Edits, undo steps and a Replace All that scanned without the lock carry the generation
    /// they were made for, and are refused when it is not the current one.
    gen: AtomicU64,
    /// A save found that the file was changed in place: the lines the overlay refers to are gone. The edits can only be
    /// exported now (see [`LargeDoc::export_patch`]).
    detached: AtomicBool,
    /// See [`EditState::reset_generation`].
    reset_gen: AtomicU64,
    #[cfg(test)]
    pub(crate) fail_after: AtomicU64,
    /// Runs after Replace All has scanned and before it takes the write lock (tests use it to change the file then).
    #[cfg(test)]
    pub(crate) scan_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Makes reading the file again after a save fail (tests).
    #[cfg(test)]
    pub(crate) fail_reopen: AtomicBool,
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
                gen: AtomicU64::new(1),
                detached: AtomicBool::new(false),
                reset_gen: AtomicU64::new(0),
                #[cfg(test)]
                fail_after: AtomicU64::new(u64::MAX),
                #[cfg(test)]
                scan_hook: Mutex::new(None),
                #[cfg(test)]
                fail_reopen: AtomicBool::new(false),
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

    /// The current index generation (see `gen`).
    pub fn generation(&self) -> u64 {
        self.gen.load(Ordering::Acquire)
    }

    /// Refuses when `expect` (the generation the caller's view is from) or the overlay's own is not the current one.
    fn check_gen(&self, ov: Option<&Overlay>, expect: Option<u64>) -> Result<()> {
        let now = self.generation();
        if expect.is_some_and(|e| e != now) || ov.is_some_and(|o| o.gen != now) {
            return Err(Error::Stale(
                "the file was read again since these lines were shown (follow mode), so the edit was not made; nothing changed"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Why the file cannot be edited now, if it cannot.
    fn blocked(&self, ix: Option<&Indexed>) -> Option<&'static str> {
        if self.saving.load(Ordering::Acquire) {
            return Some("saving");
        }
        if self.detached.load(Ordering::Acquire) {
            return Some("detached");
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
        match self.blocked(ix.as_ref()) {
            Some("saving") => return Err(Error::Msg("the file is being saved".into())),
            Some("detached") => return Err(detached_error()),
            Some(_) => {
                return Err(Error::Msg(
                    "this UTF-16 file has an odd number of bytes and cannot be edited".into(),
                ))
            }
            None => {}
        }
        let Some(ix) = ix else {
            return Err(Error::Msg(
                "the file can be edited once it is completely indexed".into(),
            ));
        };
        let gen = self.generation();
        // Without edits the file may have been read again (follow mode) since the overlay was made: it starts over then,
        // and its undo history goes (it refers to the version before).
        let stale = match g.as_ref() {
            None => true,
            Some(o) if o.gen == gen && o.ix == ix => false,
            Some(o) if !o.dirty() => true,
            Some(_) => {
                return Err(self.check_gen(g.as_ref(), None).err().unwrap_or_else(|| {
                    Error::Stale(
                        "the edits refer to another version of the file; nothing changed".into(),
                    )
                }))
            }
        };
        if stale {
            **g = Some(Overlay::fresh(ix, gen));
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
            revision: ov.map_or(0, |o| o.version),
            used_bytes: ov.map_or(0, Overlay::used),
            limit_bytes: MAX_OVERLAY_BYTES,
            saving: self.saving.load(Ordering::Acquire),
            generation: self.generation(),
            reset_generation: self.reset_gen.load(Ordering::Acquire),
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
        let mut g = wlock(&self.ov);
        if g.as_ref().is_some_and(|o| o.dirty())
            || self.saving.load(Ordering::Acquire)
            || self.detached.load(Ordering::Acquire)
        {
            return Err(Error::Msg(
                "the file has unsaved edits and is not read again".into(),
            ));
        }
        let before = self.file.status().size;
        let st = self.file.refresh()?;
        if st.reset || st.size != before {
            // The index now describes another version of the file: what was shown and done before refers to the old one,
            // and the version to compare with before a save is this one. The undo history of the old one goes too.
            let now = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
            if st.reset {
                self.reset_gen.store(now, Ordering::Release);
            }
            *g = None;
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
                            orig: Some(lines.start + (v - ov.starts[i])),
                            new: None,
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
                            orig: None,
                            new: Some(nl),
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
                            orig: Some(lines.start + (v - 1 - ov.starts[i])),
                            new: None,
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
                            orig: None,
                            new: Some(nl),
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
                edited: l.new.is_some(),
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
    fn new_line(&self, text: &str, term: Term) -> Result<NewLine> {
        if text.contains(['\n', '\r']) {
            return Err(Error::Msg("a line cannot contain a line break".into()));
        }
        let enc = self.file.encoding();
        let Some(bytes) = encode_line(text, enc) else {
            return Err(Error::Lossy(enc.label().into()));
        };
        if bytes.len() > MAX_EDIT_LINE_BYTES {
            return Err(Error::Limit(format!(
                "a line can be at most {} MB long here",
                MAX_EDIT_LINE_BYTES >> 20
            )));
        }
        Ok(NewLine {
            text: Arc::from(text),
            term,
            enc_len: bytes.len() as u32,
        })
    }

    /// Replaces lines `[first, first + count)` of the edited text with `lines`: one undo step. Lines of the file that are
    /// replaced (not only deleted) must be editable (see [`LargeDoc::line_for_edit`]). Line endings: the new lines take
    /// the ending of the first replaced line, the last new line that of the last replaced line, so the ending of every
    /// untouched line stays as it was.
    pub fn edit(&self, first: u64, count: u64, lines: Vec<String>) -> Result<EditState> {
        self.edit_at(None, first, count, lines)
    }

    /// Like [`LargeDoc::edit`], refused with [`Error::Stale`] when `generation` (from the caller's [`EditState`]) is not
    /// the current one: the lines the caller saw belong to a version of the file that was read again since.
    pub fn edit_at(
        &self,
        generation: Option<u64>,
        first: u64,
        count: u64,
        lines: Vec<String>,
    ) -> Result<EditState> {
        let mut g = self.edit_lock()?;
        self.check_gen(None, generation)?;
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
        for (i, text) in lines.iter().enumerate() {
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
        let step = Step::new(
            Change::Splice {
                at: first,
                removed,
                inserted,
            },
            true,
        );
        ov.push(step, true);
        Ok(())
    }

    fn step(&self, undo: bool, generation: Option<u64>) -> Result<Option<Undone>> {
        let mut g = self.edit_lock()?;
        if self.detached.load(Ordering::Acquire) {
            return Err(detached_error());
        }
        self.check_gen(None, generation)?;
        let Some(ov) = g.as_mut() else {
            return Ok(None);
        };
        // A step made for a version of the file that was read again since (follow mode) refers to lines that are not
        // there any more.
        if ov.gen != self.generation() || generation.is_some_and(|e| e != self.generation()) {
            return Err(Error::Stale(
                "the file was read again since that edit (follow mode), so it cannot be undone or redone; nothing changed"
                    .into(),
            ));
        }
        let Some(s) = (if undo {
            ov.undo.pop_back()
        } else {
            ov.redo.pop()
        }) else {
            return Ok(None);
        };
        ov.forget(&s);
        let line = s.line();
        let back = match s.change {
            Change::Splice {
                at,
                removed,
                inserted,
            } => {
                let off = self.off_fn();
                match ov.prepare(at, inserted, &off) {
                    Ok((i0, i1)) => {
                        let lines = removed.iter().map(Piece::lines).sum();
                        let back = ov.splice_at(i0, i1, removed);
                        Ok(Change::Splice {
                            at,
                            removed: back,
                            inserted: lines,
                        })
                    }
                    Err(e) => Err((
                        e,
                        Change::Splice {
                            at,
                            removed,
                            inserted,
                        },
                    )),
                }
            }
            // Undo puts the old lines back, redo the new ones.
            Change::Lines(swaps) => match self.apply_swaps(ov, &swaps, !undo) {
                Ok(()) => Ok(Change::Lines(swaps)),
                Err(e) => Err((e, Change::Lines(swaps))),
            },
        };
        match back {
            Ok(c) => ov.push(Step::new(c, !undo), !undo),
            Err((e, c)) => {
                // Nothing changed: the step goes back where it was.
                ov.push(Step::new(c, undo), undo);
                return Err(e);
            }
        }
        let ov = &*ov;
        Ok(Some(Undone {
            state: self.state_of(Some(ov)),
            line,
        }))
    }

    /// Takes back the last edit; `None` when there is nothing to take back.
    pub fn undo(&self) -> Result<Option<Undone>> {
        self.step(true, None)
    }

    pub fn redo(&self) -> Result<Option<Undone>> {
        self.step(false, None)
    }

    /// Undo (`redo` false) or Redo, refused with [`Error::Stale`] when `generation` is not the current one.
    pub fn undo_at(&self, generation: Option<u64>, redo: bool) -> Result<Option<Undone>> {
        self.step(!redo, generation)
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
        self.replace_one_at(None, q, line, column, rep)
    }

    /// Like [`LargeDoc::replace_one`], refused with [`Error::Stale`] when `generation` is not the current one.
    pub fn replace_one_at(
        &self,
        generation: Option<u64>,
        q: &LargeQuery,
        line: u64,
        column: usize,
        rep: &str,
    ) -> Result<Replaced> {
        let re = q.build()?;
        let mut g = self.edit_lock()?;
        self.check_gen(None, generation)?;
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
        self.replace_all_at(None, q, rep, cancel)
    }

    /// Like [`LargeDoc::replace_all`]. The scan runs under the read lock (the viewer keeps reading meanwhile); what it
    /// found is applied only when neither the edits (`version`) nor the file the index describes (the generation: follow
    /// mode may read the file again meanwhile) changed since, and when `generation` is the current one. Otherwise it is
    /// refused with [`Error::Stale`] and nothing changes.
    pub fn replace_all_at(
        &self,
        generation: Option<u64>,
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
        {
            let mut g = self.edit_lock()?;
            self.check_gen(None, generation)?;
            self.overlay(&mut g)?;
        }
        let g = rlock(&self.ov);
        let ov = g.as_ref().expect("made above");
        let (version, gen) = (ov.version, ov.gen);
        let mut swaps: Vec<Swap> = Vec::new();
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
            let nl = match self.new_line(&out, l.term) {
                Ok(nl) => nl,
                Err(_) => {
                    skipped += 1;
                    return Ok(false);
                }
            };
            cost += nl.cost();
            if cost > limit || swaps.len() >= MAX_PIECES / 2 {
                return Err(Error::Limit(format!(
                    "too many lines would change to keep them in memory (more than {}); nothing was replaced. Save the file and replace in smaller parts",
                    swaps.len()
                )));
            }
            let old = match (l.new, l.orig, l.raw) {
                (Some(t), _, _) => Piece::New(vec![t.clone()]),
                (None, Some(ol), Some((_, next))) => Piece::Orig {
                    lines: ol..ol + 1,
                    bytes: l.offset..next,
                },
                _ => return Err(Error::Msg("internal: a line has no origin".into())),
            };
            replacements += n;
            swaps.push(Swap {
                line: l.line,
                old,
                new: Piece::New(vec![nl]),
            });
            Ok(false)
        })?;
        drop(g);
        #[cfg(test)]
        if let Some(h) = lock(&self.scan_hook).as_ref() {
            h();
        }
        let mut g = self.edit_lock()?;
        if self.generation() != gen || generation.is_some_and(|e| e != gen) {
            return Err(Error::Stale(
                "the file was read again while replacing (follow mode); nothing was replaced"
                    .into(),
            ));
        }
        let ov = self.overlay(&mut g)?;
        if ov.version != version || ov.gen != gen {
            return Err(Error::Stale(
                "the text changed while replacing; nothing was replaced".into(),
            ));
        }
        let lines = swaps.len() as u64;
        if !swaps.is_empty() {
            let added: u64 = swaps.iter().map(|w| w.new.cost()).sum();
            ov.admit(added, 2 * swaps.len())?;
            self.apply_swaps(ov, &swaps, true)?;
            ov.push(Step::new(Change::Lines(swaps), true), true);
        }
        Ok(ReplacedAll {
            state: self.state_of(Some(ov)),
            lines,
            replacements,
            skipped,
        })
    }

    /// Puts the `new` side of every swap in place of its `old` side (`forward`), or the other way round. Only the lines of
    /// the swaps change; the pieces between them stay (typed lines there are shared, not copied). Refused, changing
    /// nothing, when a line is not what the swap says it is.
    fn apply_swaps(&self, ov: &mut Overlay, swaps: &[Swap], forward: bool) -> Result<()> {
        let (Some(first), Some(last)) = (swaps.first(), swaps.last()) else {
            return Ok(());
        };
        let (first, last) = (first.line, last.line);
        let stale = || Error::Stale("the lines are not what they were; nothing changed".into());
        let mut out = Vec::new();
        let mut it = swaps.iter().peekable();
        let (i_first, _) = ov.find(first);
        let (i_last, _) = ov.find(last);
        for i in i_first..=i_last {
            let st = ov.starts[i];
            let n = ov.pieces[i].lines();
            let lo = st.max(first);
            let hi = (st + n).min(last + 1);
            match &ov.pieces[i] {
                Piece::New(lines) => {
                    let mut seg: Vec<NewLine> = Vec::new();
                    for v in lo..hi {
                        let here = &lines[(v - st) as usize];
                        match it.peek() {
                            Some(w) if w.line == v => {
                                let w = it.next().expect("peeked");
                                let (cur, rep) = if forward {
                                    (&w.old, &w.new)
                                } else {
                                    (&w.new, &w.old)
                                };
                                if !matches!(cur, Piece::New(c) if c.len() == 1 && c[0] == *here) {
                                    return Err(stale());
                                }
                                match rep {
                                    Piece::New(r) => seg.extend(r.iter().cloned()),
                                    Piece::Orig { .. } => {
                                        if !seg.is_empty() {
                                            out.push(Piece::New(std::mem::take(&mut seg)));
                                        }
                                        out.push(rep.clone());
                                    }
                                }
                            }
                            _ => seg.push(here.clone()),
                        }
                    }
                    if !seg.is_empty() {
                        out.push(Piece::New(seg));
                    }
                }
                Piece::Orig { lines, bytes } => {
                    let mut cur_line = lines.start + (lo - st);
                    let mut cur_off = (lo == st).then_some(bytes.start);
                    while let Some(w) = it.peek() {
                        if w.line >= hi {
                            break;
                        }
                        let w = it.next().expect("peeked");
                        let (cur, rep) = if forward {
                            (&w.old, &w.new)
                        } else {
                            (&w.new, &w.old)
                        };
                        let ol = lines.start + (w.line - st);
                        let Piece::Orig {
                            lines: cl,
                            bytes: cb,
                        } = cur
                        else {
                            return Err(stale());
                        };
                        if cl.start != ol || cl.end != ol + 1 {
                            return Err(stale());
                        }
                        if ol > cur_line {
                            let from = cur_off.ok_or_else(stale)?;
                            out.push(Piece::Orig {
                                lines: cur_line..ol,
                                bytes: from..cb.start,
                            });
                        }
                        out.push(rep.clone());
                        cur_line = ol + 1;
                        cur_off = Some(cb.end);
                    }
                    let end = lines.start + (hi - st);
                    if end > cur_line {
                        if hi != st + n {
                            return Err(stale());
                        }
                        let from = cur_off.ok_or_else(stale)?;
                        out.push(Piece::Orig {
                            lines: cur_line..end,
                            bytes: from..bytes.end,
                        });
                    }
                }
            }
        }
        if it.next().is_some() {
            return Err(stale());
        }
        let off = self.off_fn();
        let (i0, i1) = ov.prepare(first, last + 1 - first, &off)?;
        // What was there is either in the swaps or shared with `out`: nothing to keep.
        ov.splice_at(i0, i1, out);
        Ok(())
    }

    // ---- saving --------------------------------------------------------------------------------------

    /// Compares the file at the path with what was opened, last saved or last read again.
    pub fn check_disk(&self) -> Result<DiskState> {
        let now = fingerprint(&self.file.path())?;
        let then = lock(&self.fp).clone();
        Ok(DiskState {
            changed: now.is_some() && now != then,
            missing: now.is_none(),
        })
    }

    /// The file at `path` is the one the index describes: the same fingerprint as when it was opened, saved or read again,
    /// and that fingerprint is of a file of the indexed size (data appended after the last refresh is a change too).
    fn check_unchanged(&self, path: &Path, ix: &Indexed) -> Result<()> {
        let now = fingerprint(path)?;
        let then = lock(&self.fp).clone();
        if now.is_none() || now != then || then.is_some_and(|f| f.size != ix.size) {
            return Err(Error::Conflict(path.display().to_string()));
        }
        Ok(())
    }

    /// Saves the edited text: to the file itself (`to` is `None`), or to `to` ("Save As"; the document then belongs to
    /// that path). Without `force`, overwriting the file itself (also when `to` names it) is refused with
    /// [`Error::Conflict`] when it changed on disk since it was opened, last saved or last read again. See the module
    /// documentation for how the file is written. Set `cancel` to stop; nothing is written then.
    pub fn save(&self, to: Option<&Path>, force: bool, cancel: &AtomicBool) -> Result<Saved> {
        self.save_at(None, to, force, cancel)
    }

    /// Like [`LargeDoc::save`], refused with [`Error::Stale`] when `generation` is not the current one.
    pub fn save_at(
        &self,
        generation: Option<u64>,
        to: Option<&Path>,
        force: bool,
        cancel: &AtomicBool,
    ) -> Result<Saved> {
        if self.detached.load(Ordering::Acquire) {
            return Err(detached_error());
        }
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
        self.check_gen(None, generation)?;
        let fresh;
        let ov = match g.as_ref() {
            Some(o) if o.dirty() => {
                if o.ix != ix || o.gen != self.generation() {
                    return Err(Error::Stale(
                        "the edits refer to another version of the file; nothing was written"
                            .into(),
                    ));
                }
                o
            }
            _ => {
                fresh = Overlay::fresh(ix, self.generation());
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
            self.check_unchanged(&src_path, &ix)?;
        }
        let real = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
        if sys::is_read_only(&real) {
            return Err(Error::Msg(format!(
                "{} is read-only; nothing was written. Use Save As to save it under another name",
                target.display()
            )));
        }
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
        // Readable by the current user only while it is written (and if the app is stopped half-way): the file's own
        // permissions are put on it just before it replaces the file.
        let (tmp_file, tmp_path) = fileio::create_temp_in(&dir, &name, true).map_err(|e| {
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
        if let Err(e) = self.stream(ov, &ix, &mut out, cancel) {
            if !matches!(e, Error::Detached(_)) {
                return Err(e);
            }
            if g.as_ref().is_some_and(Overlay::dirty) {
                // The lines the edits refer to are gone from the file: from now on they can only be exported.
                self.detached.store(true, Ordering::Release);
                return Err(e);
            }
            // Without edits the document is just the file: it is read again as it is now (and indexed anew), and a save
            // afterwards copies that.
            drop(out);
            drop(tmp);
            drop(g);
            let mut g = wlock(&self.ov);
            // The undo history refers to the version that is gone.
            *g = None;
            self.file.reopen()?;
            let now = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
            self.reset_gen.store(now, Ordering::Release);
            *lock(&self.fp) = fingerprint_of(&self.file.handle()).ok();
            return Err(Error::Stale(
                "the file was changed by another program and has been read again; nothing was written".into(),
            ));
        }
        let (file, scan) = out.finish()?;
        if scan.len() != size {
            return Err(Error::Msg(format!(
                "internal: wrote {} bytes instead of {size}; nothing was saved",
                scan.len()
            )));
        }
        // The permissions of the file it replaces, or (a new file) those of the file it was made from.
        let perms = std::fs::metadata(&real)
            .or_else(|_| self.file.handle().metadata())
            .map(|m| m.permissions());
        if let Ok(p) = perms {
            let _ = file.set_permissions(p);
        }
        drop(file);
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        // Once more just before the file is replaced: the save may have taken a while.
        if same && !force {
            self.check_unchanged(&src_path, &ix)?;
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
        // The file is written. From here on the document is the new file, whatever happens next.
        let mut g = wlock(&self.ov);
        *g = None;
        self.gen.fetch_add(1, Ordering::AcqRel);
        self.detached.store(false, Ordering::Release);
        #[cfg(test)]
        let injected = self.fail_reopen.load(Ordering::Relaxed);
        #[cfg(not(test))]
        let injected = false;
        let opened = if injected {
            Err(io::Error::other("injected failure to read the file again"))
        } else {
            File::open(&real)
        };
        let adopted = opened.and_then(|f| {
            let fp = fingerprint_of(&f).ok();
            self.file
                .adopt(target.clone(), f, scan)
                .map_err(|e| io::Error::other(e.to_string()))?;
            Ok(fp)
        });
        match adopted {
            Ok(fp) => *lock(&self.fp) = fp,
            Err(e) => {
                *lock(&self.fp) = None;
                return Err(Error::Reopen(format!(
                    "{} was saved, but could not be read again afterwards ({e}); close it and open it again",
                    target.display()
                )));
            }
        }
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
            return Err(detached_error());
        }
        Ok(())
    }
}

/// The refusal for a file that another program changed in place: what the edits refer to is gone.
fn detached_error() -> Error {
    Error::Detached(
        "the file was changed in place by another program while it was open, so the edits no longer fit it and cannot be saved; nothing was written. Export the edits as a patch to apply them to a copy of the version you opened"
            .into(),
    )
}

/// One changed region of the opened version: lines `[first, end)` (0-based) are replaced by `lines`.
struct Hunk<'a> {
    first: u64,
    end: u64,
    lines: Vec<&'a NewLine>,
}

/// The changed regions, in file order, and the typed line that is the last line of the edited text (if one is).
fn hunks(ov: &Overlay) -> (Vec<Hunk<'_>>, Option<&NewLine>) {
    let mut out = Vec::new();
    let mut at = 0u64;
    let mut pending: Vec<&NewLine> = Vec::new();
    for p in &ov.pieces {
        match p {
            Piece::Orig { lines, .. } => {
                if lines.start > at || !pending.is_empty() {
                    out.push(Hunk {
                        first: at,
                        end: lines.start,
                        lines: std::mem::take(&mut pending),
                    });
                }
                at = lines.end;
            }
            Piece::New(v) => pending.extend(v.iter()),
        }
    }
    let last = match ov.pieces.last() {
        Some(Piece::New(v)) => v.last(),
        _ => None,
    };
    if at < ov.ix.lines || !pending.is_empty() {
        out.push(Hunk {
            first: at,
            end: ov.ix.lines,
            lines: pending,
        });
    }
    (out, last)
}

impl LargeDoc {
    /// An export never replaces the document's own file (nor the note next to it).
    fn check_export_target(&self, to: &Path) -> Result<()> {
        let own = self.file.path();
        let mut own_note = own.as_os_str().to_owned();
        own_note.push(".base.txt");
        if same_file(to, &own) || same_file(to, Path::new(&own_note)) {
            return Err(Error::Msg(
                "the edits cannot be exported over the file itself; pick another name".into(),
            ));
        }
        Ok(())
    }

    /// How the opened version looks, for the exports: what a patch applies to.
    fn base_header(&self, ov: &Overlay) -> String {
        let ix = &ov.ix;
        let path = self.file.path();
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let enc = self.file.encoding();
        let bom = match (enc, ix.base) {
            (_, 0) => "none",
            (TextEncoding::Utf16Le, _) => "yes (FF FE)",
            (TextEncoding::Utf16Be, _) => "yes (FE FF)",
            _ => "yes (EF BB BF)",
        };
        let eol = match self.dominant() {
            Term::CrLf => "CR LF",
            _ => "LF",
        };
        format!(
            "File: {name}\nBase: the version that was opened, {} bytes, {} lines, CRC-32 {:08x} ({} in decimal)\nEncoding: {}\nByte order mark: {bom}\nLine ending: {eol}\n",
            ix.size,
            ix.lines,
            ix.crc,
            ix.crc,
            enc.label()
        )
    }

    /// The edits as an `ed` script in `enc`, and the number of changes in it. A typed line that is a lone `.` is written
    /// the way `diff -e` writes it (`..`, end of text, `s/.//`, `a` for the rest), which both `ed` and `patch -e` accept.
    fn ed_script(&self, ov: &Overlay, enc: TextEncoding) -> (Vec<u8>, u64) {
        let (hunks, last) = hunks(ov);
        let mut out = Vec::new();
        let range = |a: u64, b: u64| {
            if b == a + 1 {
                format!("{b}")
            } else {
                format!("{},{b}", a + 1)
            }
        };
        for h in hunks.iter().rev() {
            let cmd = if h.first == h.end {
                format!("{}a\n", h.first)
            } else if h.lines.is_empty() {
                format!("{}d\n", range(h.first, h.end))
            } else {
                format!("{}c\n", range(h.first, h.end))
            };
            out.extend_from_slice(cmd.as_bytes());
            if h.lines.is_empty() {
                continue;
            }
            let mut open = true;
            for l in &h.lines {
                if !open {
                    out.extend_from_slice(b"a\n");
                    open = true;
                }
                let is_last = last.is_some_and(|x| std::ptr::eq(x, *l));
                let term = self.out_term(l.term, is_last);
                let text: &str = &l.text;
                if text == "." && term != Term::CrLf {
                    // `..` ends nothing; the `.` after it ends the text, and `s/.//` makes the line a lone `.` again.
                    out.extend_from_slice(b"..\n.\ns/.//\n");
                    open = false;
                    continue;
                }
                match encode_line(text, enc) {
                    Some(b) => out.extend_from_slice(&b),
                    None => out.extend_from_slice(&encoding::encode(text, enc).bytes),
                }
                if matches!(term, Term::CrLf | Term::Cr) {
                    out.push(b'\r');
                }
                out.push(b'\n');
            }
            if open {
                out.extend_from_slice(b".\n");
            }
        }
        (out, hunks.len() as u64)
    }

    /// Writes the edits as an `ed` script against the line numbers of the file as it was opened (or last saved): `c`, `d`
    /// and `a` commands, last change first, built from the pieces alone, so it works also when the file itself has changed
    /// since. `patch -e COPY SCRIPT` (or `ed`) applies it to a copy of that version; it has no context, so applied to any
    /// other version it changes the wrong lines. Next to it, `SCRIPT.base.txt` names the version it applies to. The script
    /// is in the file's encoding (UTF-8 for UTF-16 files); line endings are the ones a save would write. Returns the number
    /// of changes.
    pub fn export_patch(&self, to: &Path) -> Result<u64> {
        self.export_patch_with(to, false)
    }

    /// Like [`LargeDoc::export_patch`]. An existing `SCRIPT.base.txt` is replaced only with `replace_note`; without, the
    /// export is refused with [`Error::Conflict`] naming it, and nothing is written.
    pub fn export_patch_with(&self, to: &Path, replace_note: bool) -> Result<u64> {
        self.check_export_target(to)?;
        let mut side = to.as_os_str().to_owned();
        side.push(".base.txt");
        let side = PathBuf::from(side);
        if !replace_note && std::fs::symlink_metadata(&side).is_ok() {
            return Err(Error::Conflict(side.display().to_string()));
        }
        let g = rlock(&self.ov);
        let Some(ov) = g.as_ref().filter(|o| o.dirty()) else {
            return Err(Error::Msg("there are no edits to export".into()));
        };
        let enc = match self.file.encoding() {
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => TextEncoding::Utf8,
            e => e,
        };
        let (script, n) = self.ed_script(ov, enc);
        let mut base = format!(
            "Nimble Newt: the edits in {} as an ed script\n\n",
            to.file_name()
                .map_or(String::new(), |n| n.to_string_lossy().into_owned())
        );
        base.push_str(&self.base_header(ov));
        base.push_str(concat!(
            "\nThe script has no context: it only works on a copy of exactly this version (check the size, line count and\n",
            "CRC-32 above: `crc32 FILE` prints it in hex, `cksum -a crc32b FILE` with GNU coreutils 9.6 or later in\n",
            "decimal). Applied to any other version it changes the wrong lines\n",
            "without a warning. Apply it with `patch -e COPY SCRIPT` (GNU patch runs `ed`, which must be installed) or with\n",
            "`ed`. A file in UTF-16, or with a byte order mark, must be converted to UTF-8 without a BOM first, and back\n",
            "afterwards. ed ends the file with a line break.\n",
        ));
        fileio::write_bytes_atomic(to, &script)?;
        fileio::write_bytes_atomic(&side, base.as_bytes())?;
        Ok(n)
    }

    /// Writes the edits as UTF-8 text anyone can read and apply by hand on any system: a header naming the version they
    /// apply to, then every changed region with its line range in that version and the full new text. Returns the number
    /// of changes.
    pub fn export_text(&self, to: &Path) -> Result<u64> {
        self.check_export_target(to)?;
        let g = rlock(&self.ov);
        let Some(ov) = g.as_ref().filter(|o| o.dirty()) else {
            return Err(Error::Msg("there are no edits to export".into()));
        };
        let (hunks, _) = hunks(ov);
        let mut s = String::from("Nimble Newt: edits to a large file, as text\n\n");
        s.push_str(&self.base_header(ov));
        s.push_str(concat!(
            "\nThe changes refer to the line numbers of that version (the first line is line 1). Every new line is shown\n",
            "after \"> \", which is not part of it. Apply the changes from the last to the first, so that the line numbers\n",
            "of the earlier ones stay right.\n",
        ));
        let plural = |n: usize| if n == 1 { "line" } else { "lines" };
        for (i, h) in hunks.iter().enumerate() {
            let what = if h.first == h.end {
                if h.first == 0 {
                    format!(
                        "before line 1, insert {} {}:",
                        h.lines.len(),
                        plural(h.lines.len())
                    )
                } else {
                    format!(
                        "after line {}, insert {} {}:",
                        h.first,
                        h.lines.len(),
                        plural(h.lines.len())
                    )
                }
            } else {
                let lines = if h.end == h.first + 1 {
                    format!("line {}", h.end)
                } else {
                    format!("lines {} to {}", h.first + 1, h.end)
                };
                if h.lines.is_empty() {
                    format!("delete {lines}.")
                } else {
                    format!(
                        "replace {lines} with {} {}:",
                        h.lines.len(),
                        plural(h.lines.len())
                    )
                }
            };
            s.push_str(&format!("\nChange {}: {what}\n", i + 1));
            for l in &h.lines {
                s.push_str("> ");
                s.push_str(&l.text);
                s.push('\n');
            }
        }
        fileio::write_bytes_atomic(to, s.as_bytes())?;
        Ok(hunks.len() as u64)
    }
}

/// The two paths name the same file (or, when either cannot be looked at, the same path).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
