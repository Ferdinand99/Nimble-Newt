//! Git change markers and the branch name, read only.
//!
//! What this module does: it finds the repository a file belongs to, reads the name of the branch `HEAD` points to
//! and the version of the file in the commit `HEAD` points to, and compares the text in the editor with it, so the
//! gutter can mark added, changed and removed lines.
//!
//! What it never does, and how that is kept true (see `docs/git.md`):
//!
//! * It never starts a program. Not `git`, and not whatever a repository's configuration names (`core.fsmonitor`,
//!   `core.sshCommand`, `core.hooksPath`, `core.pager`, `diff.external`, `filter.*`, `credential.helper`, `gpg.program`,
//!   an `include` of another file). The `gix` crate is used with only the `sha1` feature: the parts of it that start
//!   processes (filters and attributes, credential helpers, the network transports, signing) are not compiled in
//!   with a code path that this module can reach, and the one place in `gix` that runs `git` itself (to find the
//!   configuration of an installation) is switched off by [`open_options`]. A test starts the code with a fake `git`
//!   and every kind of program-naming configuration and checks that nothing ran.
//! * It never writes: no index, no lock files, no objects, no references.
//! * It never reads the working tree's index, `.gitattributes` or `.gitignore`, and applies no filters: the bytes of
//!   the blob in `HEAD` are what is compared. Line endings are normalised on both sides (see [`crate::diff::lines_of`])
//!   so that `core.autocrlf` does not make every line look changed.
//! * It uses no network: a missing object (a partial clone) means "no markers", not a fetch.
//!
//! A repository owned by another user is ignored, the way Git refuses it without `safe.directory`. The setting
//! itself is not read: a configuration file outside the repository (system, global, user, the environment) is not
//! consulted at all.

use crate::diff::{self, DiffOptions, HunkKind};
use crate::encoding::{self, TextEncoding};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The largest text that gets markers, in bytes: both the file's version in `HEAD` and the text in the editor.
pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// The largest repository that gets markers: the total size of its pack files. Looking up one file does not depend on
/// the size of the repository, so this is a guard for what the object store has to map, not a cost estimate.
pub const MAX_PACK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// How many directory levels of a path, and how big a tree or commit object, are looked at on the way to the file.
const MAX_DEPTH: usize = 64;
const MAX_TREE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_COMMIT_BYTES: u64 = 1024 * 1024;
/// How many files keep their `HEAD` version in memory.
const CACHE_FILES: usize = 24;
/// Longest wait for the line comparison of one update.
const DIFF_TIMEOUT_MS: u64 = 400;

/// What is known about a file and its repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileState {
    /// The file is not inside a repository (or the folder cannot be read).
    NoRepo,
    /// A repository was found, but it is owned by another user: it is ignored.
    Untrusted,
    /// A repository was found but cannot be read (a broken `.git`, an object format that is not supported).
    Broken,
    /// The file is in `HEAD`: markers are shown.
    Tracked,
    /// The file is not in `HEAD` (new, ignored, or the repository has no commits yet).
    Untracked,
    /// The file in `HEAD` is a binary file or a link, not text.
    Unsupported,
    /// The file (in `HEAD` or in the editor) is bigger than [`MAX_TEXT_BYTES`].
    TooLarge,
    /// The repository is bigger than [`MAX_PACK_BYTES`].
    RepoTooLarge,
}

impl FileState {
    /// Whether markers can be shown for the file.
    pub fn has_markers(self) -> bool {
        self == FileState::Tracked
    }
}

/// The result of looking at a file: the branch for the status bar and whether markers can be shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub state: FileState,
    /// The short name of the branch `HEAD` points to; when `HEAD` is detached, the first characters of the commit id.
    pub branch: Option<String>,
    /// `HEAD` points at a commit and not at a branch.
    pub detached: bool,
    /// The branch has no commit yet.
    pub unborn: bool,
}

impl GitStatus {
    fn none(state: FileState) -> Self {
        GitStatus {
            state,
            branch: None,
            detached: false,
            unborn: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkKind {
    Added,
    Changed,
    /// Lines were removed just above `line`.
    Removed,
    /// Lines were removed after the last line, which is `line`.
    RemovedEnd,
}

/// A run of marked lines. `line` is 1-based; `len` is 1 for the two removal kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub kind: MarkKind,
    pub line: usize,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Marks {
    pub state: FileState,
    pub marks: Vec<Mark>,
    /// The comparison hit its time limit and the marks are coarser than they could be.
    pub timed_out: bool,
}

// ---- opening a repository -------------------------------------------------------------------------------------

/// Options for opening a repository: nothing outside the repository is read, no `include` is followed, no
/// environment variable (`GIT_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_CONFIG_*`, ...) is used, and the program `git` is not
/// asked for the configuration of its installation.
fn open_options(options: gix::open::Options, _trust: gix::sec::Trust) -> gix::open::Options {
    options.permissions(gix::open::Permissions::isolated())
}

enum Opened {
    Repo(Box<gix::Repository>),
    Missing,
    Untrusted,
    Broken,
}

fn open_repo(dir: &Path) -> Opened {
    let discover = gix::discover::upwards::Options {
        // Only repositories owned by the current user, like Git without `safe.directory`.
        trust: gix::discover::upwards::TrustPolicy::Required(gix::sec::Trust::Full),
        ..Default::default()
    };
    match gix::ThreadSafeRepository::discover_opts(dir, discover, open_options) {
        Ok(r) => Opened::Repo(Box::new(r.to_thread_local())),
        Err(e) => {
            use gix::discover::upwards::Error as Up;
            match e.downcast_any_ref::<Up>() {
                Some(Up::NoTrustedGitRepository { .. }) => Opened::Untrusted,
                Some(Up::NoGitRepository { .. })
                | Some(Up::NoGitRepositoryWithinCeiling { .. })
                | Some(Up::NoGitRepositoryWithinFs { .. }) => Opened::Missing,
                _ => Opened::Broken,
            }
        }
    }
}

/// The total size of the pack files of the repository, stopping as soon as `limit` is passed.
fn pack_bytes_over(repo: &gix::Repository, limit: u64) -> bool {
    let dir = repo.common_dir().join("objects").join("pack");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut total = 0u64;
    for e in entries.flatten() {
        if e.path().extension().is_some_and(|x| x == "pack") {
            total = total.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
            if total > limit {
                return true;
            }
        }
    }
    false
}

/// What a lookup found: the status for the status bar and, for a tracked file, its text in `HEAD`.
struct Found {
    status: GitStatus,
    /// The blob and the text decoded from it.
    head: Option<(gix::ObjectId, Arc<String>)>,
}

fn found(status: GitStatus) -> Found {
    Found { status, head: None }
}

/// Checks the size of an object before it is read, so a hostile repository cannot make us read gigabytes.
fn object_size(repo: &gix::Repository, id: gix::ObjectId) -> Option<u64> {
    repo.find_header(id).ok().map(|h| h.size())
}

/// Finds `rela` (components relative to the work tree) in the tree of `HEAD`. `Ok(None)`: the path is not there.
fn find_in_head(
    repo: &gix::Repository,
    commit_id: gix::ObjectId,
    rela: &[&std::ffi::OsStr],
) -> Result<Option<(gix::ObjectId, gix::objs::tree::EntryMode)>, ()> {
    if object_size(repo, commit_id).ok_or(())? > MAX_COMMIT_BYTES {
        return Err(());
    }
    let commit = repo.find_commit(commit_id).map_err(|_| ())?;
    let mut tree_id = commit.tree_id().map_err(|_| ())?.detach();
    for (i, name) in rela.iter().enumerate() {
        if object_size(repo, tree_id).ok_or(())? > MAX_TREE_BYTES {
            return Err(());
        }
        let tree = repo.find_tree(tree_id).map_err(|_| ())?;
        let wanted = name.as_encoded_bytes();
        let Some(entry) = tree.lookup_entry([wanted]).map_err(|_| ())? else {
            return Ok(None);
        };
        let (mode, id) = (entry.mode(), entry.object_id());
        if i + 1 == rela.len() {
            return Ok(Some((id, mode)));
        }
        if !mode.is_tree() {
            return Ok(None);
        }
        tree_id = id;
    }
    Ok(None)
}

/// A string of the first characters of a commit id.
fn short_id(id: gix::ObjectId) -> String {
    id.to_hex_with_len(7).to_string()
}

fn components_below<'a>(root: &Path, file: &'a Path) -> Option<Vec<&'a std::ffi::OsStr>> {
    let rel = file.strip_prefix(root).ok()?;
    let mut out = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => out.push(n),
            _ => return None,
        }
    }
    (!out.is_empty() && out.len() <= MAX_DEPTH).then_some(out)
}

/// `std::fs::canonicalize`, without the `\\?\` prefix that Windows adds: it is the same path in another spelling, and
/// the repository code compares paths as they are written.
fn real_path(path: &Path) -> Option<PathBuf> {
    let p = std::fs::canonicalize(path).ok()?;
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Some(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Some(PathBuf::from(rest));
        }
    }
    Some(p)
}

/// Looks the file up. `cached` is what the cache already holds for it, so a file whose blob did not change since the
/// last time is not read and decoded again.
fn lookup(path: &Path, enc: TextEncoding, cached: Option<&CacheEntry>) -> Found {
    let Some(file) = real_path(path) else {
        return found(GitStatus::none(FileState::NoRepo));
    };
    let Some(dir) = file.parent() else {
        return found(GitStatus::none(FileState::NoRepo));
    };
    let repo = match open_repo(dir) {
        Opened::Repo(r) => r,
        Opened::Missing => return found(GitStatus::none(FileState::NoRepo)),
        Opened::Untrusted => return found(GitStatus::none(FileState::Untrusted)),
        Opened::Broken => return found(GitStatus::none(FileState::Broken)),
    };
    let broken = || found(GitStatus::none(FileState::Broken));
    let Ok(head) = repo.head() else {
        return broken();
    };
    let mut status = GitStatus {
        state: FileState::Untracked,
        branch: None,
        detached: false,
        unborn: false,
    };
    if head.is_unborn() {
        status.unborn = true;
        status.branch = head.referent_name().map(|n| n.shorten().to_string());
    } else if head.is_detached() {
        status.detached = true;
        status.branch = head.id().map(|id| short_id(id.detach()));
    } else {
        status.branch = head.referent_name().map(|n| n.shorten().to_string());
    }
    let Some(commit_id) = head.id().map(gix::Id::detach) else {
        return found(status); // no commit yet: nothing to compare with
    };
    if pack_bytes_over(&repo, MAX_PACK_BYTES) {
        status.state = FileState::RepoTooLarge;
        return found(status);
    }
    let Some(workdir) = repo.workdir().and_then(real_path) else {
        return found(status); // a bare repository: the file is not in a work tree
    };
    let Some(rela) = components_below(&workdir, &file) else {
        return found(status);
    };
    let (blob, mode) = match find_in_head(&repo, commit_id, &rela) {
        Ok(Some(x)) => x,
        Ok(None) => return found(status),
        Err(()) => {
            status.state = FileState::Broken;
            return found(status);
        }
    };
    if !mode.is_blob() {
        // A link, or a folder or submodule where the file is.
        status.state = FileState::Unsupported;
        return found(status);
    }
    if let Some(c) = cached {
        if c.blob == blob && c.encoding == enc {
            status.state = FileState::Tracked;
            return Found {
                status,
                head: Some((blob, c.text.clone())),
            };
        }
    }
    let Some(size) = object_size(&repo, blob) else {
        status.state = FileState::Broken; // for example a partial clone without the object
        return found(status);
    };
    if size > MAX_TEXT_BYTES as u64 {
        status.state = FileState::TooLarge;
        return found(status);
    }
    let Ok(object) = repo.find_object(blob) else {
        status.state = FileState::Broken;
        return found(status);
    };
    let bytes = &object.data;
    let utf16 = matches!(enc, TextEncoding::Utf16Le | TextEncoding::Utf16Be);
    if !utf16 && bytes.contains(&0) {
        status.state = FileState::Unsupported;
        return found(status);
    }
    status.state = FileState::Tracked;
    Found {
        status,
        head: Some((blob, Arc::new(normalise(bytes, enc)))),
    }
}

/// The text of a blob as the editor sees a file: decoded with the tab's encoding, no byte order mark, `\n` line ends.
fn normalise(bytes: &[u8], enc: TextEncoding) -> String {
    let (text, _lossy) = encoding::decode_as(bytes, enc);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

// ---- the cache ------------------------------------------------------------------------------------------------

struct CacheEntry {
    path: PathBuf,
    blob: gix::ObjectId,
    encoding: TextEncoding,
    text: Arc<String>,
}

/// The `HEAD` version of the files that are open, so typing only compares text and reads no repository.
#[derive(Default)]
pub struct GitCache {
    entries: Mutex<Vec<CacheEntry>>,
}

impl GitCache {
    /// Looks the file up again (the branch may have changed, a commit may have been made) and remembers its `HEAD`
    /// version when it has one. `encoding` is the encoding the file on disk has; an unknown label means UTF-8.
    pub fn refresh(&self, path: &Path, encoding: &str) -> GitStatus {
        let enc = TextEncoding::from_label(encoding).unwrap_or(TextEncoding::Utf8);
        let cached = {
            let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            guard.iter().find(|e| e.path == path).map(|e| CacheEntry {
                path: e.path.clone(),
                blob: e.blob,
                encoding: e.encoding,
                text: e.text.clone(),
            })
        };
        let result = lookup(path, enc, cached.as_ref());
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|e| e.path != path);
        if let Some((blob, text)) = result.head {
            guard.push(CacheEntry {
                path: path.to_path_buf(),
                blob,
                encoding: enc,
                text,
            });
            if guard.len() > CACHE_FILES {
                guard.remove(0);
            }
        }
        result.status
    }

    /// Forgets a file (its tab was closed).
    pub fn forget(&self, path: &Path) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|e| e.path != path);
    }

    /// Compares `text`, the text in the editor, with the `HEAD` version that [`GitCache::refresh`] found.
    pub fn marks(&self, path: &Path, text: &str) -> Marks {
        let head = {
            let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .find(|e| e.path == path)
                .map(|e| e.text.clone())
        };
        let Some(head) = head else {
            return Marks {
                state: FileState::Untracked,
                marks: Vec::new(),
                timed_out: false,
            };
        };
        marks_between(&head, text)
    }
}

/// The markers for `text` against the version in `HEAD`.
pub fn marks_between(head: &str, text: &str) -> Marks {
    if text.len() > MAX_TEXT_BYTES {
        return Marks {
            state: FileState::TooLarge,
            marks: Vec::new(),
            timed_out: false,
        };
    }
    let options = DiffOptions {
        timeout_ms: DIFF_TIMEOUT_MS,
        ..Default::default()
    };
    let c = diff::compare(head, text, &options);
    let lines = c.b_lines;
    let marks = c
        .hunks
        .iter()
        .map(|h| match h.kind {
            HunkKind::Added => Mark {
                kind: MarkKind::Added,
                line: h.b_start + 1,
                len: h.b_len,
            },
            HunkKind::Changed => Mark {
                kind: MarkKind::Changed,
                line: h.b_start + 1,
                len: h.b_len,
            },
            HunkKind::Removed if lines == 0 => Mark {
                kind: MarkKind::Removed,
                line: 1,
                len: 1,
            },
            HunkKind::Removed if h.b_start >= lines => Mark {
                kind: MarkKind::RemovedEnd,
                line: lines,
                len: 1,
            },
            HunkKind::Removed => Mark {
                kind: MarkKind::Removed,
                line: h.b_start + 1,
                len: 1,
            },
        })
        .collect();
    Marks {
        state: FileState::Tracked,
        marks,
        timed_out: c.timed_out,
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Builds repositories for the tests with the real `git` program (never used by the code under test).
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn git(dir: &Path, args: &[&str]) -> String {
        let empty = dir.join("..").join("empty-gitconfig");
        let _ = std::fs::write(&empty, "");
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", &empty)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("the tests need the git program to build repositories");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub fn commit_all(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(
            dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    }

    /// A folder with a repository (branch `main`) with one commit: `a.txt` = "one\ntwo\nthree\n".
    pub fn repo_with_commit() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        commit_all(&work, "first");
        (root, work)
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    fn status(path: &Path) -> GitStatus {
        GitCache::default().refresh(path, "UTF-8")
    }

    fn kinds(m: &Marks) -> Vec<(MarkKind, usize, usize)> {
        m.marks.iter().map(|m| (m.kind, m.line, m.len)).collect()
    }

    #[test]
    fn a_tracked_file_has_the_branch_and_marks_against_head() {
        let (_r, work) = repo_with_commit();
        let file = work.join("a.txt");
        let cache = GitCache::default();
        let s = cache.refresh(&file, "UTF-8");
        assert_eq!(s.state, FileState::Tracked);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert!(!s.detached && !s.unborn);
        assert!(cache.marks(&file, "one\ntwo\nthree\n").marks.is_empty());
        let m = cache.marks(&file, "one\nTWO\nthree\nfour\n");
        assert_eq!(
            kinds(&m),
            vec![(MarkKind::Changed, 2, 1), (MarkKind::Added, 4, 1)]
        );
        let m = cache.marks(&file, "one\nthree\n");
        assert_eq!(kinds(&m), vec![(MarkKind::Removed, 2, 1)]);
    }

    #[test]
    fn removed_lines_at_the_end_and_in_an_empty_text() {
        let m = marks_between("a\nb\nc\n", "a\nb\n");
        assert_eq!(kinds(&m), vec![(MarkKind::RemovedEnd, 2, 1)]);
        let m = marks_between("a\nb\nc\n", "");
        assert_eq!(kinds(&m), vec![(MarkKind::Removed, 1, 1)]);
        let m = marks_between("b\nc\n", "c\n");
        assert_eq!(kinds(&m), vec![(MarkKind::Removed, 1, 1)]);
        assert!(marks_between("", "a\nb\n")
            .marks
            .iter()
            .all(|m| m.kind == MarkKind::Added));
    }

    #[test]
    fn line_endings_do_not_make_lines_look_changed() {
        let (_r, work) = repo_with_commit();
        let file = work.join("crlf.txt");
        std::fs::write(&file, "a\r\nb\r\nc\r\n").unwrap();
        commit_all(&work, "crlf");
        let cache = GitCache::default();
        assert_eq!(cache.refresh(&file, "UTF-8").state, FileState::Tracked);
        // The editor holds `\n` whatever the file has.
        assert!(cache.marks(&file, "a\nb\nc\n").marks.is_empty());
        assert!(cache.marks(&file, "a\r\nb\r\nc\r\n").marks.is_empty());
        let m = cache.marks(&file, "a\nB\nc\n");
        assert_eq!(kinds(&m), vec![(MarkKind::Changed, 2, 1)]);
        // A file that has CRLF in the working tree against LF in HEAD (core.autocrlf = true) is the same case the other way.
        let lf = work.join("a.txt");
        assert!(cache.refresh(&lf, "UTF-8").state.has_markers());
        assert!(cache.marks(&lf, "one\r\ntwo\r\nthree\r\n").marks.is_empty());
        // A missing final line break is not a change either.
        assert!(cache.marks(&lf, "one\ntwo\nthree").marks.is_empty());
    }

    #[test]
    fn a_lone_cr_in_head_is_a_line_ending() {
        assert_eq!(normalise(b"a\rb\r\nc\n", TextEncoding::Utf8), "a\nb\nc\n");
    }

    #[test]
    fn head_is_decoded_with_the_encoding_of_the_tab() {
        let (_r, work) = repo_with_commit();
        let file = work.join("latin.txt");
        std::fs::write(&file, b"caf\xE9\nline\n").unwrap();
        commit_all(&work, "latin");
        let cache = GitCache::default();
        assert!(cache.refresh(&file, "Windows-1252").state.has_markers());
        assert!(cache.marks(&file, "café\nline\n").marks.is_empty());
        // With the wrong encoding the first line differs; asking again with the right one clears it.
        cache.refresh(&file, "UTF-8");
        assert_eq!(
            kinds(&cache.marks(&file, "café\nline\n")),
            vec![(MarkKind::Changed, 1, 1)]
        );
        cache.refresh(&file, "ISO-8859-1");
        assert!(cache.marks(&file, "café\nline\n").marks.is_empty());
    }

    #[test]
    fn utf16_files_are_text_and_a_byte_order_mark_is_ignored() {
        let (_r, work) = repo_with_commit();
        let file = work.join("wide.txt");
        let mut bytes = vec![0xFF, 0xFE];
        for u in "hi\nthere\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&file, &bytes).unwrap();
        let bom = work.join("bom.txt");
        std::fs::write(&bom, b"\xEF\xBB\xBFx\ny\n").unwrap();
        commit_all(&work, "wide");
        let cache = GitCache::default();
        assert!(cache.refresh(&file, "UTF-16 LE").state.has_markers());
        assert!(cache.marks(&file, "hi\nthere\n").marks.is_empty());
        // The same bytes read as UTF-8 contain NUL bytes: binary.
        assert_eq!(cache.refresh(&file, "UTF-8").state, FileState::Unsupported);
        assert!(cache.refresh(&bom, "UTF-8").state.has_markers());
        assert!(cache.marks(&bom, "x\ny\n").marks.is_empty());
    }

    #[test]
    fn a_repository_without_commits_has_a_branch_and_no_markers() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("w");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "trunk"]);
        let file = work.join("new.txt");
        std::fs::write(&file, "x\n").unwrap();
        let cache = GitCache::default();
        let s = cache.refresh(&file, "UTF-8");
        assert_eq!(s.state, FileState::Untracked);
        assert_eq!(s.branch.as_deref(), Some("trunk"));
        assert!(s.unborn && !s.detached);
        assert!(cache.marks(&file, "x\n").marks.is_empty());
    }

    #[test]
    fn a_detached_head_shows_the_commit() {
        let (_r, work) = repo_with_commit();
        let id = git(&work, &["rev-parse", "HEAD"]);
        git(&work, &["checkout", "-q", "--detach"]);
        let s = status(&work.join("a.txt"));
        assert_eq!(s.state, FileState::Tracked);
        assert!(s.detached);
        assert_eq!(s.branch.as_deref(), Some(&id[..7]));
    }

    #[test]
    fn a_file_outside_a_repository_has_nothing() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("plain.txt");
        std::fs::write(&f, "x\n").unwrap();
        let s = status(&f);
        assert_eq!(s, GitStatus::none(FileState::NoRepo));
        assert_eq!(
            status(&d.path().join("missing.txt")).state,
            FileState::NoRepo
        );
        assert_eq!(status(Path::new("")).state, FileState::NoRepo);
    }

    #[test]
    fn an_untracked_or_new_file_has_the_branch_but_no_markers() {
        let (_r, work) = repo_with_commit();
        let f = work.join("new.txt");
        std::fs::write(&f, "x\n").unwrap();
        let cache = GitCache::default();
        let s = cache.refresh(&f, "UTF-8");
        assert_eq!(s.state, FileState::Untracked);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert!(cache.marks(&f, "x\n").marks.is_empty());
        // A file in a folder that HEAD does not have.
        std::fs::create_dir(work.join("sub")).unwrap();
        let g = work.join("sub").join("deep.txt");
        std::fs::write(&g, "x\n").unwrap();
        assert_eq!(cache.refresh(&g, "UTF-8").state, FileState::Untracked);
    }

    #[test]
    fn files_in_folders_are_found() {
        let (_r, work) = repo_with_commit();
        let dir = work.join("src").join("deep");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.txt"), "1\n2\n").unwrap();
        commit_all(&work, "deep");
        let cache = GitCache::default();
        let f = dir.join("f.txt");
        assert_eq!(cache.refresh(&f, "UTF-8").state, FileState::Tracked);
        assert_eq!(
            kinds(&cache.marks(&f, "1\n2\n3\n")),
            vec![(MarkKind::Added, 3, 1)]
        );
        // A path that goes through a link to another place is followed to the real file.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, work.join("shortcut")).unwrap();
            assert_eq!(
                cache
                    .refresh(&work.join("shortcut").join("f.txt"), "UTF-8")
                    .state,
                FileState::Tracked
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_link_in_head_is_not_text() {
        let (_r, work) = repo_with_commit();
        std::os::unix::fs::symlink("a.txt", work.join("b.txt")).unwrap();
        commit_all(&work, "link");
        std::fs::remove_file(work.join("b.txt")).unwrap();
        std::fs::write(work.join("b.txt"), "now a file\n").unwrap();
        assert_eq!(status(&work.join("b.txt")).state, FileState::Unsupported);
    }

    #[test]
    fn a_binary_file_gets_no_markers() {
        let (_r, work) = repo_with_commit();
        std::fs::write(work.join("bin.dat"), b"abc\0def\n").unwrap();
        commit_all(&work, "bin");
        assert_eq!(status(&work.join("bin.dat")).state, FileState::Unsupported);
    }

    #[test]
    fn big_files_get_no_markers_and_are_not_read() {
        let (_r, work) = repo_with_commit();
        let big = "x\n".repeat(MAX_TEXT_BYTES / 2 + 10);
        std::fs::write(work.join("big.txt"), &big).unwrap();
        commit_all(&work, "big");
        let cache = GitCache::default();
        let s = cache.refresh(&work.join("big.txt"), "UTF-8");
        assert_eq!(s.state, FileState::TooLarge);
        assert_eq!(s.branch.as_deref(), Some("main"));
        // The text in the editor can be too big on its own too.
        let m = marks_between("a\n", &big);
        assert_eq!(m.state, FileState::TooLarge);
        assert!(m.marks.is_empty());
    }

    #[test]
    fn a_new_commit_is_seen_by_the_next_refresh() {
        let (_r, work) = repo_with_commit();
        let f = work.join("a.txt");
        let cache = GitCache::default();
        cache.refresh(&f, "UTF-8");
        assert_eq!(cache.marks(&f, "one\ntwo\nthree\nfour\n").marks.len(), 1);
        std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        commit_all(&work, "four");
        git(&work, &["checkout", "-q", "-b", "other"]);
        let s = cache.refresh(&f, "UTF-8");
        assert_eq!(s.branch.as_deref(), Some("other"));
        assert!(cache.marks(&f, "one\ntwo\nthree\nfour\n").marks.is_empty());
        cache.forget(&f);
        assert_eq!(cache.marks(&f, "x\n").state, FileState::Untracked);
    }

    #[test]
    fn the_cache_keeps_a_limited_number_of_files() {
        let (_r, work) = repo_with_commit();
        let cache = GitCache::default();
        for i in 0..(CACHE_FILES + 5) {
            std::fs::write(work.join(format!("f{i}.txt")), format!("{i}\n")).unwrap();
        }
        commit_all(&work, "many");
        for i in 0..(CACHE_FILES + 5) {
            cache.refresh(&work.join(format!("f{i}.txt")), "UTF-8");
        }
        assert!(cache.entries.lock().unwrap().len() <= CACHE_FILES);
        // The oldest was dropped; the newest is kept.
        assert!(cache.marks(&work.join("f0.txt"), "x\n").marks.is_empty());
        assert_eq!(
            cache
                .marks(&work.join(format!("f{}.txt", CACHE_FILES + 4)), "x\n")
                .marks
                .len(),
            1
        );
    }

    #[test]
    fn a_linked_worktree_uses_its_own_head() {
        let (_r, work) = repo_with_commit();
        let wt = work.parent().unwrap().join("wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature/x",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::write(wt.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        let cache = GitCache::default();
        let s = cache.refresh(&wt.join("a.txt"), "UTF-8");
        assert_eq!(s.state, FileState::Tracked);
        assert_eq!(s.branch.as_deref(), Some("feature/x"));
        assert_eq!(
            kinds(&cache.marks(&wt.join("a.txt"), "one\nTWO\nthree\n")),
            vec![(MarkKind::Changed, 2, 1)]
        );
        // The main work tree still has its own branch.
        assert_eq!(
            cache
                .refresh(&work.join("a.txt"), "UTF-8")
                .branch
                .as_deref(),
            Some("main")
        );
        // A work tree whose HEAD is detached.
        let wt2 = work.parent().unwrap().join("wt2");
        git(
            &work,
            &["worktree", "add", "-q", "--detach", wt2.to_str().unwrap()],
        );
        let s = cache.refresh(&wt2.join("a.txt"), "UTF-8");
        assert!(s.detached && s.state.has_markers());
    }

    #[test]
    fn a_file_in_a_submodule_belongs_to_the_submodule() {
        let (_r, work) = repo_with_commit();
        let sub_src = work.parent().unwrap().join("subsrc");
        std::fs::create_dir(&sub_src).unwrap();
        git(&sub_src, &["init", "-q", "-b", "inner"]);
        std::fs::write(sub_src.join("s.txt"), "s1\ns2\n").unwrap();
        commit_all(&sub_src, "sub");
        git(
            &work,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_src.to_str().unwrap(),
                "sub",
            ],
        );
        commit_all(&work, "add sub");
        let cache = GitCache::default();
        let f = work.join("sub").join("s.txt");
        let s = cache.refresh(&f, "UTF-8");
        assert_eq!(s.state, FileState::Tracked);
        assert_eq!(s.branch.as_deref(), Some("inner"));
        assert_eq!(
            kinds(&cache.marks(&f, "s1\nchanged\n")),
            vec![(MarkKind::Changed, 2, 1)]
        );
        // The super project's own files are not affected.
        assert_eq!(
            cache
                .refresh(&work.join("a.txt"), "UTF-8")
                .branch
                .as_deref(),
            Some("main")
        );
        // A submodule that has not been initialised is an empty folder: the file is not there to open, and the path of
        // the submodule itself is a commit entry in HEAD, not a file.
        assert_eq!(
            cache.refresh(&work.join("sub"), "UTF-8").state,
            FileState::Unsupported
        );
    }

    #[test]
    fn a_broken_dot_git_never_panics() {
        // An empty folder named .git.
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join(".git")).unwrap();
        std::fs::write(d.path().join("f.txt"), "x\n").unwrap();
        assert!(!status(&d.path().join("f.txt")).state.has_markers());
        // A .git file that points nowhere, or at itself, or is binary garbage.
        for content in [
            &b"gitdir: /does/not/exist\n"[..],
            b"gitdir: .git\n",
            b"\0\0\0\xff\xfe",
            b"",
        ] {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join(".git"), content).unwrap();
            std::fs::write(d.path().join("f.txt"), "x\n").unwrap();
            let s = status(&d.path().join("f.txt"));
            assert!(!s.state.has_markers());
            assert_eq!(s.branch, None);
        }
    }

    #[test]
    fn damaged_repository_files_are_reported_not_fatal() {
        type Damage = (&'static str, fn(&Path));
        let damage: &[Damage] = &[
            ("HEAD is garbage", |g| {
                std::fs::write(g.join("HEAD"), b"\xff\xfe nonsense").unwrap()
            }),
            ("HEAD names a missing file", |g| {
                std::fs::write(g.join("HEAD"), b"ref: refs/heads/gone\n").unwrap()
            }),
            ("HEAD is empty", |g| {
                std::fs::write(g.join("HEAD"), b"").unwrap()
            }),
            ("the branch holds garbage", |g| {
                std::fs::write(g.join("refs/heads/main"), b"zzzz\n").unwrap()
            }),
            ("the branch points to nothing", |g| {
                std::fs::write(g.join("refs/heads/main"), format!("{}\n", "ab".repeat(20))).unwrap()
            }),
            ("config is garbage", |g| {
                std::fs::write(g.join("config"), b"[[[ \0 = \n").unwrap()
            }),
            ("an unknown object format", |g| {
                std::fs::write(g.join("config"), "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectformat = sha256\n").unwrap()
            }),
            ("objects are gone", |g| {
                std::fs::rename(g.join("objects"), g.join("objects-moved")).unwrap()
            }),
        ];
        for (what, f) in damage {
            let (_r, work) = repo_with_commit();
            f(&work.join(".git"));
            let s = status(&work.join("a.txt"));
            assert!(!s.state.has_markers(), "{what}: {s:?}");
        }
    }

    #[test]
    fn corrupted_objects_are_reported_not_fatal() {
        let (_r, work) = repo_with_commit();
        // Every loose object: replace with garbage, cut short, or empty.
        let objects = work.join(".git").join("objects");
        let mut files = Vec::new();
        for d in std::fs::read_dir(&objects).unwrap().flatten() {
            if d.file_name().len() == 2 {
                for f in std::fs::read_dir(d.path()).unwrap().flatten() {
                    files.push(f.path());
                }
            }
        }
        assert!(files.len() >= 3);
        for variant in 0..3 {
            let (_r2, w2) = repo_with_commit();
            let o2 = w2.join(".git").join("objects");
            for d in std::fs::read_dir(&o2).unwrap().flatten() {
                if d.file_name().len() == 2 {
                    for f in std::fs::read_dir(d.path()).unwrap().flatten() {
                        let p = f.path();
                        let mut perm = std::fs::metadata(&p).unwrap().permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        let _ = std::fs::set_permissions(&p, perm);
                        let bytes = std::fs::read(&p).unwrap();
                        let new: Vec<u8> = match variant {
                            0 => b"not zlib at all".to_vec(),
                            1 => bytes[..bytes.len() / 2].to_vec(),
                            _ => Vec::new(),
                        };
                        std::fs::write(&p, new).unwrap();
                    }
                }
            }
            let s = status(&w2.join("a.txt"));
            assert!(!s.state.has_markers(), "variant {variant}: {s:?}");
        }
    }

    /// Flips bytes in the files of a repository, with a fixed sequence of "random" numbers, and looks a file up each
    /// time. Nothing may panic (in a release build a panic would end the program).
    #[test]
    fn random_damage_to_a_repository_never_panics() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..40 {
            let (_r, work) = repo_with_commit();
            if round % 2 == 0 {
                git(&work, &["gc", "-q"]); // packs, so pack files and indexes are hit as well
            }
            let mut files = Vec::new();
            let mut stack = vec![work.join(".git")];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).unwrap().flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else {
                        files.push(p);
                    }
                }
            }
            files.sort();
            for _ in 0..(1 + next() % 4) {
                let p = &files[(next() % files.len() as u64) as usize];
                let mut perm = std::fs::metadata(p).unwrap().permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
                let mut bytes = std::fs::read(p).unwrap();
                if bytes.is_empty() {
                    continue;
                }
                match next() % 3 {
                    0 => {
                        for _ in 0..(1 + next() % 8) {
                            let i = (next() % bytes.len() as u64) as usize;
                            bytes[i] ^= 1 << (next() % 8);
                        }
                    }
                    1 => bytes.truncate((next() % bytes.len() as u64) as usize),
                    _ => {
                        let i = (next() % bytes.len() as u64) as usize;
                        bytes.splice(i..i, std::iter::repeat_n(0xFF, 16));
                    }
                }
                std::fs::write(p, bytes).unwrap();
            }
            let cache = GitCache::default();
            let s = cache.refresh(&work.join("a.txt"), "UTF-8");
            let _ = cache.marks(&work.join("a.txt"), "one\nx\n");
            let _ = s;
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_repository_owned_by_someone_else_is_ignored() {
        // Only as root can a file be given to another user; elsewhere the check cannot be set up.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("skipped: not running as root");
            return;
        }
        let (_r, work) = repo_with_commit();
        let ok = std::process::Command::new("chown")
            .args(["-R", "12345:12345"])
            .arg(&work)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let s = status(&work.join("a.txt"));
        assert_eq!(s, GitStatus::none(FileState::Untrusted));
    }

    #[test]
    fn a_huge_pack_total_switches_the_repository_off() {
        let (_r, work) = repo_with_commit();
        git(&work, &["gc", "-q"]);
        let repo = match open_repo(&work) {
            Opened::Repo(r) => r,
            _ => panic!("not opened"),
        };
        assert!(!pack_bytes_over(&repo, MAX_PACK_BYTES));
        assert!(
            pack_bytes_over(&repo, 10),
            "the pack of a tiny repository is more than 10 bytes"
        );
    }

    #[test]
    fn the_diff_of_a_big_text_stays_fast() {
        let head: String = (0..40_000).map(|i| format!("line {i}\n")).collect();
        let mut text = head.clone();
        text.push_str("added at the end\n");
        let text = text.replacen("line 20000\n", "changed\n", 1);
        let t = std::time::Instant::now();
        let m = marks_between(&head, &text);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            t.elapsed()
        );
        assert_eq!(m.marks.len(), 2);
    }
}
