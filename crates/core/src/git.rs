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
use crate::git_guard::{self, Reject};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The largest text that gets markers, in bytes: both the file's version in `HEAD` and the text in the editor.
pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// The largest repository that gets markers: the total size of its pack files. Looking up one file does not depend on
/// the size of the repository, so this is a guard for what the object store has to map, not a cost estimate.
pub const MAX_PACK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// How many directory levels of a path, and how big a tree or commit object, are looked at on the way to the file.
const MAX_DEPTH: usize = 64;
const MAX_TREE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_COMMIT_BYTES: u64 = 1024 * 1024;
/// The most memory one object may take while it is unpacked, delta bases included. `gix` sizes its buffers from what a
/// pack says about itself, and a damaged or hostile pack can claim gigabytes for a few bytes of data.
const ALLOC_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
/// The longest chain of changes (deltas) an object in a pack may be stored as (Git itself stops at 4095; `gc` uses 50).
const MAX_DELTAS: u32 = 512;
/// The most changes (deltas) that all the objects one lookup reads may add up to.
const MAX_LOOKUP_DELTAS: u32 = 1024;
/// The longest branch name that is shown.
const MAX_BRANCH_CHARS: usize = 200;
/// How many files keep their `HEAD` version in memory.
const CACHE_FILES: usize = 24;
/// Longest wait for the line comparison of one update.
const DIFF_TIMEOUT_MS: u64 = 400;
/// How long a lookup waits for another lookup in the same repository to finish. A little longer than the front end
/// waits for an answer (5 s), so a repository that does not answer is reported by the front end as such, and the
/// waiting thread is free again soon after.
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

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
    /// A repository was found, but it is on another computer (a network drive or file system): it is not opened.
    Refused,
    /// A linked work tree, a submodule, or a `.git` that is a link: only a plain repository is supported.
    LinkedTree,
    /// A repository with shared objects (`alternates`), a moved work tree (`core.worktree`), references in another format
    /// (`reftable`), a `multi-pack-index` that names packs elsewhere, files where Git keeps no references, or links
    /// inside `.git`: only a plain repository is supported.
    UnsupportedConfig,
    /// The file is in `HEAD`: markers are shown.
    Tracked,
    /// The file is not in `HEAD` (new, ignored, or the repository has no commits yet).
    Untracked,
    /// The file in `HEAD` is a binary file or a link, not text.
    Unsupported,
    /// The file (in `HEAD` or in the editor) is bigger than [`MAX_TEXT_BYTES`].
    TooLarge,
    /// The repository is bigger than [`MAX_PACK_BYTES`], or has more loose objects than are looked at
    /// (`git_guard::MAX_OBJECT_ENTRIES`).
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
///
/// The overrides are set through the API, so the configuration of the repository cannot change them: a limit on the
/// memory one object may take, and no replacement objects (`refs/replace`, which would mean listing a folder the
/// repository fills).
///
/// `gix` reads `core.worktree` of the repository and looks at the folder it names while it opens the repository; no
/// option stops that. So `git_guard::check` reads the key first, with the same parser, and refuses a repository that
/// has one at all. The work tree used here for finding the file in the tree is where the `.git` was found.
fn open_options(options: gix::open::Options) -> gix::open::Options {
    options
        .permissions(gix::open::Permissions::isolated())
        .config_overrides([
            format!("gitoxide.objects.allocLimit={ALLOC_LIMIT_BYTES}"),
            "core.useReplaceRefs=false".to_owned(),
        ])
}

enum Opened {
    Repo(Box<gix::Repository>),
    Broken,
}

/// The answers of recent lookups. While every file that decides the answer (`.git`, `HEAD`, the branch, the
/// configuration, `packed-refs`: see `git_guard::Stamp`) is as it was, so is the answer, and a tab that is shown
/// again or a window that gets the focus does not discover the repository and parse its configuration again.
///
/// (The opened repository itself cannot be kept: without the `parallel` feature of `gix` it is not `Send`.)
struct ResultCache {
    entries: Mutex<Vec<(PathBuf, TextEncoding, git_guard::Stamp, GitStatus)>>,
    /// How many times the repository was really opened (for the tests).
    lookups: AtomicUsize,
    /// The repositories that are being read right now. A second lookup in one waits until the first is done (two tabs
    /// of one repository, switched quickly), for at most `busy_wait`, so a read that never ends holds one thread and
    /// not one more for every file and every retry.
    busy: Mutex<std::collections::HashSet<PathBuf>>,
    /// Told when a repository is free again.
    freed: Condvar,
    busy_wait: Duration,
}

impl Default for ResultCache {
    fn default() -> Self {
        ResultCache {
            entries: Mutex::default(),
            lookups: AtomicUsize::default(),
            busy: Mutex::default(),
            freed: Condvar::new(),
            busy_wait: BUSY_WAIT,
        }
    }
}

/// A repository that is being read; it is free again when this is dropped.
struct Busy<'a> {
    cache: &'a ResultCache,
    dir: PathBuf,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut busy = self.cache.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.remove(&self.dir);
        self.cache.freed.notify_all();
    }
}

impl ResultCache {
    fn get(&self, file: &Path, enc: TextEncoding, stamp: &git_guard::Stamp) -> Option<GitStatus> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .find(|(f, e, s, _)| f == file && *e == enc && s == stamp)
            .map(|(_, _, _, status)| status.clone())
    }

    fn put(&self, file: &Path, enc: TextEncoding, stamp: git_guard::Stamp, status: GitStatus) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(f, _, _, _)| f != file);
        guard.push((file.to_path_buf(), enc, stamp, status));
        if guard.len() > CACHE_FILES {
            guard.remove(0);
        }
    }

    /// Takes the repository in `dir` for reading, waiting for a lookup in it that has not finished; `None` when that
    /// one is still not finished after `busy_wait`.
    fn begin(&self, dir: &Path) -> Option<Busy<'_>> {
        let deadline = Instant::now() + self.busy_wait;
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if busy.insert(dir.to_path_buf()) {
                return Some(Busy {
                    cache: self,
                    dir: dir.to_path_buf(),
                });
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            busy = self
                .freed
                .wait_timeout(busy, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn forget(&self, file: &Path) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(f, _, _, _)| f != file);
    }
}

/// Opens the `.git` folder that `git_guard::check` looked at, and no other folder: `open_path_as_is` takes the path as
/// the git folder, with no search upwards and no turning to the work tree when it is not liked (`gix` does that
/// otherwise, and would read a folder that was never checked as a repository). Whatever else it turns out to be (not
/// the folder that was checked, or one that shares things with another) is `Broken`.
fn open_repo(git_dir: &Path) -> Opened {
    let options = open_options(gix::open::Options::default_for_level(gix::sec::Trust::Full))
        .open_path_as_is(true);
    let Ok(opened) = gix::ThreadSafeRepository::open_opts(git_dir, options) else {
        return Opened::Broken;
    };
    let repo = opened.to_thread_local();
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same(repo.git_dir(), git_dir) && same(repo.common_dir(), git_dir) {
        Opened::Repo(Box::new(repo))
    } else {
        Opened::Broken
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

/// Checks the size of an object before it is read. This is the size of the object itself: what a pack needs to build it
/// (the objects it is a change of) is limited by `ALLOC_LIMIT_BYTES`.
fn object_size(repo: &gix::Repository, id: gix::ObjectId, budget: &mut u32) -> Option<u64> {
    // A loose object that is a pipe or a huge file is not touched.
    if !git_guard::loose_object_ok(&repo.common_dir().join("objects"), &id.to_hex().to_string()) {
        return None;
    }
    let header = repo.find_header(id).ok()?;
    // A chain of thousands of small changes stays under the memory limit and still takes minutes to apply.
    if header.num_deltas().is_some_and(|n| n > MAX_DELTAS) {
        return None;
    }
    // And the whole lookup (the commit, the trees, the file) has a budget of its own.
    *budget = budget.saturating_add(header.num_deltas().unwrap_or(0));
    if *budget > MAX_LOOKUP_DELTAS {
        return None;
    }
    Some(header.size())
}

/// Finds `rela` (components relative to the work tree) in the tree of `HEAD`. `Ok(None)`: the path is not there.
fn find_in_head(
    repo: &gix::Repository,
    commit_id: gix::ObjectId,
    rela: &[&std::ffi::OsStr],
    ignore_case: bool,
    budget: &mut u32,
) -> Result<Option<(gix::ObjectId, gix::objs::tree::EntryMode)>, ()> {
    if object_size(repo, commit_id, budget).ok_or(())? > MAX_COMMIT_BYTES {
        return Err(());
    }
    let commit = repo.find_commit(commit_id).map_err(|_| ())?;
    let mut tree_id = commit.tree_id().map_err(|_| ())?.detach();
    for (i, name) in rela.iter().enumerate() {
        if object_size(repo, tree_id, budget).ok_or(())? > MAX_TREE_BYTES {
            return Err(());
        }
        let tree = repo.find_tree(tree_id).map_err(|_| ())?;
        let wanted = name.as_encoded_bytes();
        let found = match tree.lookup_entry([wanted]).map_err(|_| ())? {
            Some(entry) => Some((entry.mode(), entry.object_id())),
            None if ignore_case => same_name_ignoring_case(&tree, wanted)?,
            None => None,
        };
        let Some((mode, id)) = found else {
            return Ok(None);
        };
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

/// On a file system that does not tell `Readme.md` from `README.md` (Windows, macOS), the file on disk may be spelled
/// differently from the tree. The one entry that differs only in case is taken; two such entries are ambiguous and
/// match nothing.
fn same_name_ignoring_case(
    tree: &gix::Tree<'_>,
    wanted: &[u8],
) -> Result<Option<(gix::objs::tree::EntryMode, gix::ObjectId)>, ()> {
    let fold = |b: &[u8]| String::from_utf8_lossy(b).to_lowercase();
    let wanted = fold(wanted);
    let mut hit = None;
    for entry in tree.iter() {
        let entry = entry.map_err(|_| ())?;
        if fold(entry.filename()) == wanted {
            if hit.is_some() {
                return Ok(None);
            }
            hit = Some((entry.mode(), entry.oid().to_owned()));
        }
    }
    Ok(hit)
}

/// The name of a branch as shown: characters that change how text is drawn (the direction of text, invisible
/// characters, control characters) are left out, and a very long name is cut. The name comes from the repository.
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    *c,
                    '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{206F}'
                        | '\u{061C}'
                        | '\u{FEFF}'
                        | '\u{FFF9}'..='\u{FFFB}'
                )
        })
        .take(MAX_BRANCH_CHARS)
        .collect()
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
fn lookup(
    path: &Path,
    enc: TextEncoding,
    cached: Option<&CacheEntry>,
    results: &ResultCache,
    ignore_case: bool,
) -> Found {
    let Some(file) = real_path(path) else {
        return found(GitStatus::none(FileState::NoRepo));
    };
    let Some(dir) = file.parent() else {
        return found(GitStatus::none(FileState::NoRepo));
    };
    // The repository is found and its files are looked at before `gix` opens any of them.
    // A `git gc` or `repack` running alongside can change the folders while they are listed: one more look.
    let checked = match git_guard::check(dir).or_else(|e| match e {
        Reject::Broken | Reject::Config => git_guard::check(dir),
        other => Err(other),
    }) {
        Ok(Some(c)) => c,
        Ok(None) => return found(GitStatus::none(FileState::NoRepo)),
        Err(Reject::Refused) => return found(GitStatus::none(FileState::Refused)),
        Err(Reject::Layout) => return found(GitStatus::none(FileState::LinkedTree)),
        Err(Reject::Config) => return found(GitStatus::none(FileState::UnsupportedConfig)),
        Err(Reject::Untrusted) => return found(GitStatus::none(FileState::Untrusted)),
        Err(Reject::Broken) => return found(GitStatus::none(FileState::Broken)),
        Err(Reject::TooLarge) => return found(GitStatus::none(FileState::RepoTooLarge)),
    };
    if let Some(status) = results.get(&file, enc, &checked.stamp) {
        match (status.state, cached) {
            (FileState::Tracked, Some(c)) if c.encoding == enc => {
                return Found {
                    status,
                    head: Some((c.blob, c.text.clone())),
                }
            }
            (FileState::Tracked, _) => {}
            _ => return found(status),
        }
    }
    let found_now = match &checked.head {
        // No commit yet: there is nothing to read, and `gix` is not opened.
        git_guard::Head::Unborn(name) => found(GitStatus {
            state: FileState::Untracked,
            branch: Some(clean_name(short_ref_name(name))),
            detached: false,
            unborn: true,
        }),
        head => {
            let Some(_busy) = results.begin(&checked.work_dir) else {
                // The lookup that is reading the repository did not finish in time (the front end has given up on
                // this call by now, and says so).
                return found(GitStatus::none(FileState::Broken));
            };
            results.lookups.fetch_add(1, Ordering::Relaxed);
            lookup_in_repo(
                &file,
                &checked.work_dir,
                &checked.git_dir,
                head,
                enc,
                cached,
                ignore_case,
            )
        }
    };
    // Only what follows from the commit is kept: a repository that could not be read, or is too big, may be fine the next
    // time without any of the files above changing (an object was fetched, a pack was made).
    if matches!(
        found_now.status.state,
        FileState::Tracked | FileState::Untracked | FileState::Unsupported | FileState::TooLarge
    ) {
        results.put(&file, enc, checked.stamp, found_now.status.clone());
    }
    found_now
}

/// The short name of a reference as Git shows it: `main` for `refs/heads/main`, `origin/x` for `refs/remotes/origin/x`.
fn short_ref_name(name: &str) -> &str {
    ["refs/heads/", "refs/tags/", "refs/remotes/", "refs/"]
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .unwrap_or(name)
}

/// Reads the file's version in the commit `head` leads to. `HEAD` and the references were resolved by
/// `git_guard::check` from files it checked; `gix` only reads objects, by their ids, and is never asked to find a
/// reference (it would look in other places too when one is not there).
fn lookup_in_repo(
    file: &Path,
    work_dir: &Path,
    git_dir: &Path,
    head: &git_guard::Head,
    enc: TextEncoding,
    cached: Option<&CacheEntry>,
    ignore_case: bool,
) -> Found {
    let mut status = GitStatus {
        state: FileState::Untracked,
        branch: None,
        detached: false,
        unborn: false,
    };
    let commit_id = match head {
        git_guard::Head::Detached(id) => {
            status.detached = true;
            status.branch = Some(short_id(*id));
            *id
        }
        git_guard::Head::Branch(name, id) => {
            status.branch = Some(clean_name(short_ref_name(name)));
            *id
        }
        git_guard::Head::Unborn(name) => {
            status.unborn = true;
            status.branch = Some(clean_name(short_ref_name(name)));
            return found(status); // no commit yet: nothing to compare with
        }
    };
    let repo = match open_repo(git_dir) {
        Opened::Repo(r) => r,
        Opened::Broken => return found(GitStatus::none(FileState::Broken)),
    };
    if pack_bytes_over(&repo, MAX_PACK_BYTES) {
        status.state = FileState::RepoTooLarge;
        return found(status);
    }
    let Some(workdir) = real_path(work_dir) else {
        return found(status);
    };
    let Some(rela) = components_below(&workdir, file) else {
        return found(status);
    };
    let mut budget = 0u32;
    let (blob, mode) = match find_in_head(&repo, commit_id, &rela, ignore_case, &mut budget) {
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
    let Some(size) = object_size(&repo, blob, &mut budget) else {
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
pub struct GitCache {
    entries: Mutex<Vec<CacheEntry>>,
    results: ResultCache,
    /// Names are compared without regard to case where the file system does so (Windows, macOS).
    ignore_case: bool,
}

// Not derivable: the case rule differs by system.
#[allow(clippy::derivable_impls)]
impl Default for GitCache {
    fn default() -> Self {
        GitCache {
            entries: Mutex::default(),
            results: ResultCache::default(),
            ignore_case: cfg!(any(windows, target_os = "macos")),
        }
    }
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
        let result = lookup(path, enc, cached.as_ref(), &self.results, self.ignore_case);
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
        drop(guard);
        self.results
            .forget(&real_path(path).unwrap_or_else(|| path.to_path_buf()));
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
    let mut marks: Vec<Mark> = c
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
    // Like Git, a missing final line break is a change of the last line ("\ No newline at end of file").
    if lines > 0
        && !head.is_empty()
        && head.ends_with('\n') != text.ends_with('\n')
        && !marks.iter().any(|m| {
            matches!(m.kind, MarkKind::Added | MarkKind::Changed)
                && (m.line..m.line + m.len).contains(&lines)
        })
    {
        marks.push(Mark {
            kind: MarkKind::Changed,
            line: lines,
            len: 1,
        });
    }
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
        // No automatic maintenance (newer Git runs it in the background after a commit), so a repository does not
        // change while a test looks at it.
        let _ = std::fs::write(&empty, "[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n");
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
        // A missing final line break is a change of the last line, as in Git.
        assert_eq!(
            kinds(&cache.marks(&lf, "one\ntwo\nthree")),
            vec![(MarkKind::Changed, 3, 1)]
        );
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
        let repo = match open_repo(&work.join(".git")) {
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

/// Repositories that are made to hurt: a pack that lies about its sizes, files that are huge or pipes, redirects off the
/// machine. Nothing may crash, hang or use memory without bound, and nothing may reach another computer.
#[cfg(test)]
mod hostile {
    use super::testutil::*;
    use super::*;
    use std::time::{Duration, Instant};

    fn blob_of_a(work: &Path) -> String {
        git(work, &["rev-parse", "HEAD:a.txt"])
    }

    /// Looks the file up on another thread, so a lookup that waits for ever fails the test instead of hanging it.
    fn status_within(path: &Path) -> GitStatus {
        let p = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(GitCache::default().refresh(&p, "UTF-8"));
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the lookup did not return")
    }

    /// Like `status_within`, and says how many times `gix` was opened.
    fn refresh_counting(path: &Path) -> (GitStatus, usize) {
        let p = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let cache = GitCache::default();
            let status = cache.refresh(&p, "UTF-8");
            let _ = tx.send((status, cache.results.lookups.load(Ordering::Relaxed)));
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the lookup did not return")
    }

    fn make_writable(p: &Path) {
        if let Ok(m) = std::fs::metadata(p) {
            let mut perm = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(p, perm);
        }
    }

    fn sparse(p: &Path, len: u64) {
        make_writable(p);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(p)
            .unwrap();
        f.set_len(len).unwrap();
    }

    #[test]
    fn a_pack_that_claims_a_huge_base_is_refused_quickly() {
        // The base says it is 6 GB (or 3 GB, three steps deep) and holds a few bytes. Without a limit on what one
        // object may take, the delta is built in a buffer of that size.
        for (claimed, depth) in [(6u64 << 30, 1usize), (3u64 << 30, 3)] {
            let (_r, work) = repo_with_commit();
            crate::git_testpack::craft(
                &work,
                &blob_of_a(&work),
                b"one\ntwo\nthree\n",
                claimed,
                depth,
            );
            let t = Instant::now();
            let s = status_within(&work.join("a.txt"));
            assert_eq!(s.state, FileState::Broken, "{claimed} {depth}: {s:?}");
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "took {:?}",
                t.elapsed()
            );
        }
    }

    #[test]
    fn the_memory_limit_is_set_by_the_program_and_the_repository_cannot_raise_it() {
        let (_r, work) = repo_with_commit();
        let config = work.join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(
            "[gitoxide \"objects\"]\n\tallocLimit = 99999999999\n[core]\n\tuseReplaceRefs = true\n",
        );
        std::fs::write(&config, text).unwrap();
        let Opened::Repo(repo) = open_repo(&work.join(".git")) else {
            panic!("the repository was not opened");
        };
        let c = repo.config_snapshot();
        assert_eq!(
            c.integer("gitoxide.objects.allocLimit"),
            Some(ALLOC_LIMIT_BYTES as i64)
        );
        assert_eq!(c.boolean("core.useReplaceRefs"), Some(false));
    }

    #[test]
    fn files_that_are_too_big_are_not_read() {
        let cases: &[(&str, u64)] = &[
            (".git/HEAD", 64 * 1024 + 1),
            (".git/refs/heads/main", 64 * 1024 + 1),
            (".git/config", 1024 * 1024 + 1),
            (".git/packed-refs", 256 * 1024 * 1024 + 1),
            (".git/commondir", 64 * 1024 + 1),
        ];
        for (file, len) in cases {
            let (_r, work) = repo_with_commit();
            sparse(&work.join(file), *len);
            let t = Instant::now();
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert!(
                !s.state.has_markers() && s.branch.is_none(),
                "{file}: {s:?}"
            );
            assert_eq!(lookups, 0, "{file}: gix was reached");
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "{file} took {:?}",
                t.elapsed()
            );
        }
        // A `.git` file, and a loose object, that are too big.
        let (_r, work) = repo_with_commit();
        let moved = work.join("moved.git");
        std::fs::rename(work.join(".git"), &moved).unwrap();
        sparse(&work.join(".git"), 64 * 1024 + 1);
        assert!(!status_within(&work.join("a.txt")).state.has_markers());
        let (_r, work) = repo_with_commit();
        let hex = blob_of_a(&work);
        sparse(
            &work.join(".git/objects").join(&hex[..2]).join(&hex[2..]),
            65 * 1024 * 1024,
        );
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Broken);
    }

    #[test]
    #[cfg(unix)]
    fn pipes_and_devices_do_not_make_the_lookup_wait_or_read_for_ever() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let fifo = |p: &Path| {
            let _ = std::fs::remove_file(p);
            let c = CString::new(p.as_os_str().as_bytes()).unwrap();
            // SAFETY: `c` is a NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        };
        for file in [
            ".git/HEAD",
            ".git/refs/heads/main",
            ".git/config",
            ".git/packed-refs",
            ".git/commondir",
        ] {
            let (_r, work) = repo_with_commit();
            fifo(&work.join(file));
            let s = status_within(&work.join("a.txt"));
            assert!(!s.state.has_markers(), "{file}: {s:?}");
        }
        // A pipe where a pack or a loose object is.
        let (_r, work) = repo_with_commit();
        git(&work, &["gc", "-q"]);
        let pack = std::fs::read_dir(work.join(".git/objects/pack"))
            .unwrap()
            .flatten()
            .find(|e| e.path().extension().is_some_and(|x| x == "idx"))
            .unwrap()
            .path();
        make_writable(&pack);
        fifo(&pack);
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Broken);
        let (_r, work) = repo_with_commit();
        let hex = blob_of_a(&work);
        let loose = work.join(".git/objects").join(&hex[..2]).join(&hex[2..]);
        make_writable(&loose);
        fifo(&loose);
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Broken);
        // `HEAD` that is a link to a device that never ends.
        let (_r, work) = repo_with_commit();
        std::fs::remove_file(work.join(".git/HEAD")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", work.join(".git/HEAD")).unwrap();
        let t = Instant::now();
        assert!(!status_within(&work.join("a.txt")).state.has_markers());
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_pack_folder_with_thousands_of_entries_is_not_looked_at() {
        let (_r, work) = repo_with_commit();
        let dir = work.join(".git/objects/pack");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4200 {
            std::fs::write(dir.join(format!("junk-{i}")), b"").unwrap();
        }
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Broken);
    }

    #[test]
    fn a_file_name_that_differs_in_case_matches_where_the_file_system_ignores_case() {
        let (_r, work) = repo_with_commit();
        std::fs::write(work.join("Readme.md"), "# one\n").unwrap();
        commit_all(&work, "readme");
        std::fs::rename(work.join("Readme.md"), work.join("README.md")).unwrap();
        let file = work.join("README.md");
        let strict = GitCache {
            ignore_case: false,
            ..GitCache::default()
        };
        assert_eq!(strict.refresh(&file, "UTF-8").state, FileState::Untracked);
        let lenient = GitCache {
            ignore_case: true,
            ..GitCache::default()
        };
        assert_eq!(lenient.refresh(&file, "UTF-8").state, FileState::Tracked);
        assert!(lenient.marks(&file, "# one\n").marks.is_empty());
        // Two entries that differ only in case are ambiguous: no match. (Not where the file system keeps one file for both.)
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            std::fs::write(work.join("Ab.txt"), "1\n").unwrap();
            std::fs::write(work.join("aB.txt"), "2\n").unwrap();
            commit_all(&work, "two");
            std::fs::write(work.join("AB.txt"), "3\n").unwrap();
            assert_eq!(
                lenient.refresh(&work.join("AB.txt"), "UTF-8").state,
                FileState::Untracked
            );
        }
    }

    #[test]
    fn a_missing_final_line_break_is_a_change_of_the_last_line_like_in_git() {
        let kinds = |m: &Marks| m.marks.iter().map(|m| (m.kind, m.line)).collect::<Vec<_>>();
        assert_eq!(
            kinds(&marks_between("a\nb\n", "a\nb")),
            vec![(MarkKind::Changed, 2)]
        );
        assert_eq!(
            kinds(&marks_between("a\nb", "a\nb\n")),
            vec![(MarkKind::Changed, 2)]
        );
        assert!(marks_between("a\nb", "a\nb").marks.is_empty());
        assert!(marks_between("a\nb\n", "a\nb\n").marks.is_empty());
        // Already marked: not marked twice. Empty texts have no last line.
        assert_eq!(
            kinds(&marks_between("a\nb\n", "a\nX")),
            vec![(MarkKind::Changed, 2)]
        );
        assert!(marks_between("", "a")
            .marks
            .iter()
            .all(|m| m.kind == MarkKind::Added));
        assert!(marks_between("a\n", "")
            .marks
            .iter()
            .all(|m| m.kind == MarkKind::Removed));
    }

    #[test]
    fn a_branch_name_is_shown_without_characters_that_change_how_text_is_drawn() {
        assert_eq!(clean_name("feature/x"), "feature/x");
        assert_eq!(
            clean_name("a\u{202E}b\u{2066}c\u{200B}d\u{7}e\u{FEFF}"),
            "abcde"
        );
        assert_eq!(clean_name("blåbær-日本"), "blåbær-日本");
        assert_eq!(
            clean_name(&"x".repeat(500)).chars().count(),
            MAX_BRANCH_CHARS
        );
    }

    #[test]
    fn the_repository_is_looked_at_again_only_when_its_files_changed() {
        let lookups = |c: &GitCache| c.results.lookups.load(Ordering::Relaxed);
        let (_r, work) = repo_with_commit();
        let f = work.join("a.txt");
        let cache = GitCache::default();
        assert_eq!(cache.refresh(&f, "UTF-8").state, FileState::Tracked);
        cache.refresh(&f, "UTF-8");
        cache.refresh(&f, "UTF-8");
        assert_eq!(lookups(&cache), 1);
        assert_eq!(cache.marks(&f, "one\nTWO\nthree\n").marks.len(), 1);
        // A new commit and a new branch are seen.
        std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        commit_all(&work, "four");
        git(&work, &["checkout", "-q", "-b", "other"]);
        assert_eq!(cache.refresh(&f, "UTF-8").branch.as_deref(), Some("other"));
        assert!(cache.marks(&f, "one\ntwo\nthree\nfour\n").marks.is_empty());
        assert_eq!(lookups(&cache), 2);
        cache.refresh(&f, "UTF-8");
        assert_eq!(lookups(&cache), 2);
        // A commit on the same branch (the branch file keeps its size, and can keep its time) is seen too.
        std::fs::write(&f, "five\n").unwrap();
        commit_all(&work, "five");
        assert!(cache.refresh(&f, "UTF-8").state.has_markers());
        assert_eq!(lookups(&cache), 3);
        assert!(cache.marks(&f, "five\n").marks.is_empty());
        // Another encoding is another answer; a change of the configuration is one too.
        cache.refresh(&f, "ISO-8859-1");
        assert_eq!(lookups(&cache), 4);
        let config = work.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[user]\n\tname = Someone Else\n");
        std::fs::write(&config, text).unwrap();
        cache.refresh(&f, "ISO-8859-1");
        assert_eq!(lookups(&cache), 5);
        // A tab that was closed is forgotten.
        cache.forget(&f);
        cache.refresh(&f, "ISO-8859-1");
        assert_eq!(lookups(&cache), 6);
    }

    #[test]
    fn the_innermost_repository_is_used_and_one_further_up_cannot_get_in_the_way() {
        // An outer repository that is hostile in different ways, and a good one inside it.
        for spoil in ["alternates", "fifo-head", "huge-head"] {
            let (_r, outer) = repo_with_commit();
            match spoil {
                "alternates" => {
                    let a = outer.join(".git/objects/info/alternates");
                    std::fs::create_dir_all(a.parent().unwrap()).unwrap();
                    std::fs::write(&a, "/somewhere/objects\n").unwrap();
                }
                "huge-head" => sparse(&outer.join(".git/HEAD"), 70_000),
                #[cfg(unix)]
                "fifo-head" => {
                    use std::ffi::CString;
                    use std::os::unix::ffi::OsStrExt;
                    let p = outer.join(".git/HEAD");
                    std::fs::remove_file(&p).unwrap();
                    let c = CString::new(p.as_os_str().as_bytes()).unwrap();
                    // SAFETY: `c` is a NUL-terminated path.
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }
                _ => {}
            }
            let inner = outer.join("inner");
            std::fs::create_dir(&inner).unwrap();
            git(&inner, &["init", "-q", "-b", "innerbranch"]);
            std::fs::write(inner.join("b.txt"), "x\n").unwrap();
            commit_all(&inner, "inner");
            let s = status_within(&inner.join("b.txt"));
            assert_eq!(s.state, FileState::Tracked, "{spoil}: {s:?}");
            assert_eq!(s.branch.as_deref(), Some("innerbranch"), "{spoil}");
        }
        // A `.git` that is not a repository (an empty folder) does not stop the search.
        let (_r, outer) = repo_with_commit();
        std::fs::create_dir_all(outer.join("sub/.git")).unwrap();
        std::fs::write(outer.join("sub/f.txt"), "x\n").unwrap();
        let s = status_within(&outer.join("sub/f.txt"));
        assert_eq!(
            (s.state, s.branch.as_deref()),
            (FileState::Untracked, Some("main"))
        );
    }

    #[test]
    fn a_repository_that_could_not_be_read_is_looked_at_again_when_what_was_wrong_is_fixed() {
        let (_r, work) = repo_with_commit();
        let f = work.join("a.txt");
        let hex = blob_of_a(&work);
        let loose = work.join(".git/objects").join(&hex[..2]).join(&hex[2..]);
        let cache = GitCache::default();
        assert_eq!(cache.refresh(&f, "UTF-8").state, FileState::Tracked);
        // The object is gone (as in a partial clone), and comes back (as after a fetch), without a file the cache looks
        // at being touched.
        let kept = work.parent().unwrap().join("kept-object");
        make_writable(&loose);
        std::fs::rename(&loose, &kept).unwrap();
        let cache2 = GitCache::default();
        assert_eq!(cache2.refresh(&f, "UTF-8").state, FileState::Broken);
        std::fs::rename(&kept, &loose).unwrap();
        assert_eq!(cache2.refresh(&f, "UTF-8").state, FileState::Tracked);
    }

    #[test]
    fn a_long_chain_of_changes_is_refused_and_a_short_one_is_read() {
        let content = b"one\ntwo\nthree\n";
        for (depth, want) in [(20usize, FileState::Tracked), (700, FileState::Broken)] {
            let (_r, work) = repo_with_commit();
            crate::git_testpack::craft(
                &work,
                &blob_of_a(&work),
                content,
                content.len() as u64,
                depth,
            );
            let t = Instant::now();
            let s = status_within(&work.join("a.txt"));
            assert_eq!(s.state, want, "{depth} deltas: {s:?}");
            assert!(t.elapsed() < Duration::from_secs(5));
        }
    }

    /// A folder that looks like a bare repository (a `HEAD`, `objects`, `refs`, a configuration), with things in it that
    /// must never be read: a work tree on another computer and objects on another computer.
    fn dress_as_a_repository(w: &Path) {
        std::fs::create_dir_all(w.join("objects/info")).unwrap();
        std::fs::create_dir_all(w.join("refs/heads")).unwrap();
        std::fs::write(w.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            w.join("config"),
            "[core]\n\tbare = false\n\tworktree = //attacker.example/share\n",
        )
        .unwrap();
        std::fs::write(
            w.join("objects/info/alternates"),
            "/net/attacker.example/x/.git/objects\n",
        )
        .unwrap();
    }

    #[cfg(unix)]
    fn make_fifo(p: &Path) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let _ = std::fs::remove_file(p);
        let c = CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn a_folder_dressed_as_a_repository_next_to_a_bad_dot_git_is_never_opened() {
        // The `.git` in each is something this program does not support or does not accept, and the folder around it is
        // laid out like a bare repository whose files are all things that must not be read. `gix` turns to the folder
        // itself when it does not like `.git` (unless it is told to open that one path and nothing else).
        let good = tempfile::tempdir().unwrap();
        git(good.path(), &["init", "-q", "-b", "main"]);
        type Spoil<'a> = (&'a str, &'a dyn Fn(&Path));
        let spoil: &[Spoil] = &[
            ("gitdir without a space", &|w| {
                std::fs::write(
                    w.join(".git"),
                    format!("gitdir:{}\n", good.path().join(".git").display()),
                )
                .unwrap()
            }),
            ("gitdir after a blank", &|w| {
                std::fs::write(
                    w.join(".git"),
                    format!(" gitdir: {}\n", good.path().join(".git").display()),
                )
                .unwrap()
            }),
            ("a folder with a HEAD and a commondir", &|w| {
                std::fs::create_dir_all(w.join(".git")).unwrap();
                std::fs::write(w.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
                std::fs::create_dir_all(w.join("empty")).unwrap();
                std::fs::write(w.join(".git/commondir"), "../empty\n").unwrap();
            }),
        ];
        for (name, make) in spoil {
            for hostile in ["config-and-alternates", "fifo-head", "huge-branch"] {
                let (_r, work) = repo_with_commit();
                std::fs::remove_dir_all(work.join(".git")).unwrap();
                dress_as_a_repository(&work);
                match hostile {
                    #[cfg(unix)]
                    "fifo-head" => make_fifo(&work.join("HEAD")),
                    "huge-branch" => sparse(&work.join("refs/heads/main"), 70_000),
                    _ => {}
                }
                make(&work);
                std::fs::write(work.join("a.txt"), "x\n").unwrap();
                let t = Instant::now();
                let (s, lookups) = refresh_counting(&work.join("a.txt"));
                assert!(
                    !s.state.has_markers() && s.branch.is_none(),
                    "{name} / {hostile}: {s:?}"
                );
                assert_eq!(lookups, 0, "{name} / {hostile}: gix was opened");
                assert!(t.elapsed() < Duration::from_secs(5), "{name} / {hostile}");
            }
        }
    }

    #[test]
    fn opening_the_dot_git_that_was_checked_never_turns_to_the_folder_around_it() {
        // A `.git` folder that `gix` does not accept (it has a `HEAD` and nothing else), inside a folder that `gix`
        // would accept as a repository on its own (and that has the files above). Given the path of the `.git`, it
        // must say no, not open the folder around it.
        let (_r, work) = repo_with_commit();
        let dot_git = work.join(".git");
        std::fs::remove_dir_all(&dot_git).unwrap();
        dress_as_a_repository(&work);
        std::fs::create_dir_all(&dot_git).unwrap();
        std::fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(
            matches!(open_repo(&dot_git), Opened::Broken),
            "the folder around the .git was opened as a repository"
        );
        // And as a whole: that `.git` is not a repository, so nothing is found there or opened.
        let (s, lookups) = refresh_counting(&work.join("a.txt"));
        assert_eq!((s.state, lookups), (FileState::NoRepo, 0));
    }

    #[test]
    fn only_a_plain_repository_is_supported_and_the_rest_says_why() {
        let none = |s: FileState| GitStatus::none(s);
        // A linked work tree, and a submodule: their `.git` is a file.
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
        assert_eq!(
            status_within(&wt.join("a.txt")),
            none(FileState::LinkedTree)
        );
        // The repository the work tree was made from is a plain one.
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Tracked);
        // A `.git` that is a link.
        #[cfg(unix)]
        {
            let (_r, work) = repo_with_commit();
            let kept = work.parent().unwrap().join("kept-git");
            std::fs::rename(work.join(".git"), &kept).unwrap();
            std::os::unix::fs::symlink(&kept, work.join(".git")).unwrap();
            assert_eq!(
                status_within(&work.join("a.txt")),
                none(FileState::LinkedTree)
            );
        }
        // A linked work tree's own marks in the git folder: a `commondir` or a `gitdir` file.
        for name in ["commondir", "gitdir"] {
            let (_r, work) = repo_with_commit();
            std::fs::write(work.join(".git").join(name), "../elsewhere\n").unwrap();
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert_eq!((s, lookups), (none(FileState::LinkedTree), 0), "{name}");
        }
        // Shared objects, in any spelling of the line, and a moved work tree, in any spelling of the key.
        let (_r, work) = repo_with_commit();
        let alt = work.join(".git/objects/info/alternates");
        std::fs::create_dir_all(alt.parent().unwrap()).unwrap();
        std::fs::write(&alt, "/somewhere/objects\n").unwrap();
        let (s, lookups) = refresh_counting(&work.join("a.txt"));
        assert_eq!((s, lookups), (none(FileState::UnsupportedConfig), 0));
        std::fs::write(&alt, "").unwrap();
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Tracked);
        for value in [
            "/tmp/other",
            "../other",
            "//attacker.example/share",
            "",
            "x",
        ] {
            for spelling in [
                format!("[core]\n\tworktree = \"{value}\"\n"),
                format!("[core] worktree = \"{value}\"\n"),
                format!("[core]\n\tworktree = \"{value}\"\n[core]\n\tbare = false\n"),
                format!("[core]\n\tWorkTree = {value}\n"),
            ] {
                for file in ["config", "config.worktree"] {
                    let (_r, work) = repo_with_commit();
                    let path = work.join(".git").join(file);
                    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
                    text.push_str(&spelling);
                    std::fs::write(&path, text).unwrap();
                    let (s, lookups) = refresh_counting(&work.join("a.txt"));
                    assert_eq!(
                        (s, lookups),
                        (none(FileState::UnsupportedConfig), 0),
                        "{file}: {spelling:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn links_inside_the_git_folder_are_not_followed_and_not_supported() {
        use std::os::unix::fs::symlink;
        for target in [
            "/net/attacker.example/x",
            "//attacker.example/x",
            "/tmp",
            "../kept",
        ] {
            for inside in [
                "HEAD",
                "config",
                "refs",
                "refs/heads/main",
                "objects",
                "packed-refs",
                "objects/pack",
                "objects/info/alternates",
                "index",
            ] {
                let (_r, work) = repo_with_commit();
                let path = work.join(".git").join(inside);
                if path.is_dir() {
                    std::fs::remove_dir_all(&path).unwrap();
                } else {
                    let _ = std::fs::remove_file(&path);
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                symlink(target, &path).unwrap();
                let (s, lookups) = refresh_counting(&work.join("a.txt"));
                assert_eq!(
                    (s.state, lookups),
                    (FileState::UnsupportedConfig, 0),
                    "{inside} -> {target}"
                );
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_loose_object_folder_that_is_a_link_is_not_followed() {
        // The link leads to a folder that is really there and holds the objects: without the check the file is found.
        let (_r, work) = repo_with_commit();
        let hex = blob_of_a(&work);
        let dir = work.join(".git/objects").join(&hex[..2]);
        let kept = work.parent().unwrap().join("kept-objects");
        std::fs::rename(&dir, &kept).unwrap();
        std::os::unix::fs::symlink(&kept, &dir).unwrap();
        assert!(!git_guard::loose_object_ok(
            &work.join(".git/objects"),
            &hex
        ));
        // And the repository is not supported at all: the folders of the loose objects are all looked at first.
        let (s, lookups) = refresh_counting(&work.join("a.txt"));
        assert_eq!((s.state, lookups), (FileState::UnsupportedConfig, 0));
    }

    #[test]
    fn a_second_lookup_in_a_repository_that_is_being_read_waits_for_the_first() {
        let (_r, work) = repo_with_commit();
        let f = work.join("a.txt");
        let cache = GitCache::default();
        // The folder as the lookup spells it (with the links of the path resolved).
        let dir = real_path(&work).unwrap();
        let busy = cache.results.begin(&dir).expect("free");
        std::thread::scope(|s| {
            let second = s.spawn(|| cache.refresh(&f, "UTF-8"));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!second.is_finished(), "the second lookup did not wait");
            assert_eq!(cache.results.lookups.load(Ordering::Relaxed), 0);
            drop(busy);
            assert_eq!(second.join().unwrap().state, FileState::Tracked);
        });
        assert_eq!(cache.results.lookups.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_lookup_that_waited_too_long_for_another_gives_up() {
        let (_r, work) = repo_with_commit();
        let f = work.join("a.txt");
        let mut cache = GitCache::default();
        cache.results.busy_wait = Duration::from_millis(200);
        let dir = real_path(&work).unwrap();
        let busy = cache.results.begin(&dir).expect("free");
        let t = Instant::now();
        assert_eq!(cache.refresh(&f, "UTF-8").state, FileState::Broken);
        assert!(t.elapsed() >= Duration::from_millis(200));
        assert_eq!(cache.results.lookups.load(Ordering::Relaxed), 0);
        drop(busy);
        assert_eq!(cache.refresh(&f, "UTF-8").state, FileState::Tracked);
    }

    #[test]
    fn all_the_objects_of_one_lookup_share_a_budget_of_changes() {
        let content = b"one\ntwo\nthree\n";
        let (_r, work) = repo_with_commit();
        crate::git_testpack::craft(&work, &blob_of_a(&work), content, content.len() as u64, 500);
        let Opened::Repo(repo) = open_repo(&work.join(".git")) else {
            panic!("the repository was not opened");
        };
        let id = gix::ObjectId::from_hex(blob_of_a(&work).as_bytes()).unwrap();
        let mut budget = 0u32;
        assert_eq!(
            object_size(&repo, id, &mut budget),
            Some(content.len() as u64)
        );
        assert!((499..=501).contains(&budget), "{budget}");
        // The same object again, when the lookup has already used most of the budget.
        let mut budget = MAX_LOOKUP_DELTAS - 100;
        assert_eq!(object_size(&repo, id, &mut budget), None);
    }

    #[test]
    fn a_submodule_is_not_supported_but_the_project_around_it_is() {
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
        assert_eq!(
            cache.refresh(&work.join("sub").join("s.txt"), "UTF-8"),
            GitStatus::none(FileState::LinkedTree)
        );
        assert_eq!(
            cache
                .refresh(&work.join("a.txt"), "UTF-8")
                .branch
                .as_deref(),
            Some("main")
        );
        // The path of the submodule itself is a commit entry in HEAD, not a file.
        assert_eq!(
            cache.refresh(&work.join("sub"), "UTF-8").state,
            FileState::Unsupported
        );
    }

    /// The text of the blob of `a.txt` in a repository from `repo_with_commit`.
    const A_TXT: &[u8] = b"one\ntwo\nthree\n";

    #[test]
    fn a_missing_branch_never_makes_the_lookup_read_other_folders() {
        // When the branch `HEAD` names is not there, `gix` also looks under `.git/tags`, `.git/heads` and `.git/remotes`,
        // and reads what it finds there without a limit. A huge file there, a pipe, or a link to another computer must
        // not matter: the answer comes within seconds and nothing is taken from there.
        let big: u64 = if cfg!(unix) { 6 << 30 } else { 64 << 20 };
        // A fresh repository without a commit, with a huge file where the branch would be under `tags`.
        let root = tempfile::tempdir().unwrap();
        let fresh = root.path().join("fresh");
        std::fs::create_dir(&fresh).unwrap();
        git(&fresh, &["init", "-q", "-b", "main"]);
        std::fs::write(fresh.join("a.txt"), "one\n").unwrap();
        std::fs::create_dir_all(fresh.join(".git/tags/refs/heads")).unwrap();
        sparse(&fresh.join(".git/tags/refs/heads/main"), big);
        #[allow(unused_mut)]
        let mut cases = vec![("huge file under tags", fresh.join("a.txt"))];
        // A repository with commits whose `HEAD` names a branch that is not there, and a pipe under `heads`.
        #[cfg(unix)]
        let (_r1, _r2) = {
            let (r1, work) = repo_with_commit();
            std::fs::write(work.join(".git/HEAD"), "ref: refs/heads/nope\n").unwrap();
            std::fs::create_dir_all(work.join(".git/heads/refs/heads")).unwrap();
            make_fifo(&work.join(".git/heads/refs/heads/nope"));
            cases.push(("pipe under heads", work.join("a.txt")));
            // The same, with `remotes` a link to a folder that names another branch.
            let (r2, work) = repo_with_commit();
            std::fs::write(work.join(".git/HEAD"), "ref: refs/heads/nope\n").unwrap();
            let elsewhere = work.parent().unwrap().join("elsewhere");
            std::fs::create_dir_all(elsewhere.join("refs/heads/nope")).unwrap();
            std::fs::write(
                elsewhere.join("refs/heads/nope/HEAD"),
                "ref: refs/heads/from-elsewhere\n",
            )
            .unwrap();
            std::os::unix::fs::symlink(&elsewhere, work.join(".git/remotes")).unwrap();
            cases.push(("link as remotes", work.join("a.txt")));
            (r1, r2)
        };
        for (what, file) in cases {
            let t = Instant::now();
            let (s, lookups) = refresh_counting(&file);
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "{what}: took {:?}",
                t.elapsed()
            );
            assert_eq!(
                (s.state, s.branch.as_deref(), lookups),
                (FileState::UnsupportedConfig, None, 0),
                "{what}"
            );
        }
    }

    #[test]
    fn folders_where_git_keeps_no_references_make_a_repository_unsupported() {
        for name in ["tags", "heads", "remotes"] {
            for folder in [true, false] {
                let (_r, work) = repo_with_commit();
                let path = work.join(".git").join(name);
                if folder {
                    std::fs::create_dir(&path).unwrap();
                } else {
                    std::fs::write(&path, "").unwrap();
                }
                let (s, lookups) = refresh_counting(&work.join("a.txt"));
                assert_eq!(
                    (s.state, lookups),
                    (FileState::UnsupportedConfig, 0),
                    "{name} (folder: {folder})"
                );
            }
        }
    }

    #[test]
    fn head_and_the_branch_are_read_from_loose_and_packed_references() {
        // Packed: no loose file for the branch.
        let (_r, work) = repo_with_commit();
        git(&work, &["gc", "-q"]);
        git(&work, &["pack-refs", "--all"]);
        assert!(!work.join(".git/refs/heads/main").exists());
        let s = status_within(&work.join("a.txt"));
        assert_eq!(
            (s.state, s.branch.as_deref()),
            (FileState::Tracked, Some("main"))
        );
        // A loose branch file wins over an older packed line.
        std::fs::write(work.join("a.txt"), "changed\n").unwrap();
        commit_all(&work, "second");
        assert!(work.join(".git/refs/heads/main").exists());
        let cache = GitCache::default();
        assert_eq!(
            cache.refresh(&work.join("a.txt"), "UTF-8").state,
            FileState::Tracked
        );
        assert!(cache
            .marks(&work.join("a.txt"), "changed\n")
            .marks
            .is_empty());
        // A branch that points to another branch: the one that holds the commit is shown, as Git does.
        let (_r, work) = repo_with_commit();
        std::fs::write(work.join(".git/refs/heads/alias"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(work.join(".git/HEAD"), "ref: refs/heads/alias\n").unwrap();
        let s = status_within(&work.join("a.txt"));
        assert_eq!(
            (s.state, s.branch.as_deref()),
            (FileState::Tracked, Some("main"))
        );
        // `HEAD` names a branch that is not there, in a repository with commits: that branch has no commits yet.
        let (_r, work) = repo_with_commit();
        std::fs::write(work.join(".git/HEAD"), "ref: refs/heads/nope\n").unwrap();
        let s = status_within(&work.join("a.txt"));
        assert_eq!(
            (s.state, s.branch.as_deref(), s.unborn),
            (FileState::Untracked, Some("nope"), true)
        );
    }

    #[test]
    fn a_repository_that_keeps_references_in_a_reftable_says_so() {
        // The layout Git (2.45 and later) makes with `--ref-format=reftable`, made by hand.
        let (_r, work) = repo_with_commit();
        let g = work.join(".git");
        std::fs::write(
            g.join("config"),
            "[core]\n\trepositoryformatversion = 1\n\tbare = false\n[extensions]\n\trefStorage = reftable\n",
        )
        .unwrap();
        std::fs::remove_dir_all(g.join("refs")).unwrap();
        std::fs::create_dir_all(g.join("refs")).unwrap();
        std::fs::write(
            g.join("refs/heads"),
            "this repository uses the reftable format\n",
        )
        .unwrap();
        std::fs::create_dir_all(g.join("reftable")).unwrap();
        std::fs::write(g.join("HEAD"), "ref: refs/heads/.invalid\n").unwrap();
        let (s, lookups) = refresh_counting(&work.join("a.txt"));
        assert_eq!((s.state, lookups), (FileState::UnsupportedConfig, 0));
    }

    /// A repository whose objects are in one pack, with a `multi-pack-index` for it.
    fn repo_with_multi_pack_index() -> (tempfile::TempDir, PathBuf) {
        let (r, work) = repo_with_commit();
        git(&work, &["gc", "-q"]);
        git(&work, &["multi-pack-index", "write"]);
        (r, work)
    }

    #[test]
    fn the_packs_a_multi_pack_index_names_must_be_packs_of_its_own_folder() {
        let (_r, work) = repo_with_multi_pack_index();
        assert_eq!(status_within(&work.join("a.txt")).state, FileState::Tracked);
        // As long as the name it replaces (`pack-` and 40 digits and `.idx`).
        let name = |start: &str| format!("{start:a<45.45}.idx");
        for wrong in [
            name("/net/attacker.example/"),
            name("../../../../../../../tmp/escape/"),
            name(r"\\attacker.example\share\"),
            name("C:/elsewhere/"),
            format!("pack-{}.idx", "0".repeat(40)),
            format!("pack-{}.idx", "A".repeat(40)),
        ] {
            let (_r, work) = repo_with_multi_pack_index();
            let midx = work.join(".git/objects/pack/multi-pack-index");
            crate::git_testpack::rename_pack_in_multi_pack_index(&midx, &wrong);
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert_eq!(
                (s.state, lookups),
                (FileState::UnsupportedConfig, 0),
                "{wrong}"
            );
        }
        // A plain name, but its index or its pack is not in the folder.
        for gone in ["idx", "pack"] {
            let (_r, work) = repo_with_multi_pack_index();
            let dir = work.join(".git/objects/pack");
            let file = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|x| x == gone))
                .unwrap();
            make_writable(&file);
            std::fs::remove_file(&file).unwrap();
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert_eq!(
                (s.state, lookups),
                (FileState::UnsupportedConfig, 0),
                "no .{gone}"
            );
        }
    }

    /// A repository in which the blob of `a.txt` is a change of another blob that is a loose object, named by its id
    /// (a `REF_DELTA` whose base is not in the pack). Returns the id of the base.
    fn repo_with_a_loose_delta_base() -> (tempfile::TempDir, PathBuf, String) {
        repo_with_a_loose_delta_base_of("base content for the delta\n")
    }

    /// The same, with a base whose folder name has a letter in it (`1a`, `e5`), found by trying texts.
    fn repo_with_a_loose_delta_base_in_a_lettered_folder() -> (tempfile::TempDir, PathBuf, String) {
        use sha1::{Digest, Sha1};
        let text = (0..)
            .map(|i| format!("base content {i}\n"))
            .find(|t| {
                let id = Sha1::digest(format!("blob {}\0{t}", t.len()).as_bytes());
                format!("{:02x}", id[0])
                    .bytes()
                    .any(|b| b.is_ascii_alphabetic())
            })
            .unwrap();
        repo_with_a_loose_delta_base_of(&text)
    }

    fn repo_with_a_loose_delta_base_of(text: &str) -> (tempfile::TempDir, PathBuf, String) {
        let (r, work) = repo_with_commit();
        let base_file = work.parent().unwrap().join("base.txt");
        std::fs::write(&base_file, text).unwrap();
        let base = git(&work, &["hash-object", "-w", base_file.to_str().unwrap()]);
        let blob = blob_of_a(&work);
        crate::git_testpack::craft_ref_delta(&work, &blob, A_TXT, &base, text.len() as u64);
        (r, work, base)
    }

    #[test]
    fn a_delta_base_that_is_a_loose_object_is_only_read_from_a_plain_folder() {
        let (_r, work, _) = repo_with_a_loose_delta_base();
        let cache = GitCache::default();
        assert_eq!(
            cache.refresh(&work.join("a.txt"), "UTF-8").state,
            FileState::Tracked
        );
        assert!(cache
            .marks(&work.join("a.txt"), "one\ntwo\nthree\n")
            .marks
            .is_empty());
        #[cfg(unix)]
        {
            // The folder of the base is a link to a folder that holds it, or the base itself is a link to it.
            for whole_folder in [true, false] {
                let (_r, work, base) = repo_with_a_loose_delta_base();
                let folder = work.join(".git/objects").join(&base[..2]);
                let (from, to) = if whole_folder {
                    (folder.clone(), work.parent().unwrap().join("kept-folder"))
                } else {
                    (
                        folder.join(&base[2..]),
                        work.parent().unwrap().join("kept-file"),
                    )
                };
                std::fs::rename(&from, &to).unwrap();
                std::os::unix::fs::symlink(&to, &from).unwrap();
                let (s, lookups) = refresh_counting(&work.join("a.txt"));
                assert_eq!(
                    (s.state, lookups),
                    (FileState::UnsupportedConfig, 0),
                    "whole folder: {whole_folder}"
                );
            }
            // The base is a pipe.
            let (_r, work, base) = repo_with_a_loose_delta_base();
            let file = work.join(".git/objects").join(&base[..2]).join(&base[2..]);
            make_writable(&file);
            make_fifo(&file);
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert_eq!((s.state, lookups), (FileState::Broken, 0));
        }
    }

    #[test]
    fn a_delta_base_in_a_loose_object_folder_named_in_upper_case_is_not_supported() {
        // `gix` reads the base as `objects/1a/...`. Where the file system ignores case (macOS, Windows), that is the
        // folder `1A` too, so a folder named in upper case must not be passed over. Git never makes one.
        let upper = |work: &Path, base: &str| {
            let objects = work.join(".git/objects");
            let moved = objects.join("moving");
            std::fs::rename(objects.join(&base[..2]), &moved).unwrap();
            let folder = objects.join(base[..2].to_ascii_uppercase());
            std::fs::rename(&moved, &folder).unwrap();
            folder.join(&base[2..])
        };
        let (_r, work, base) = repo_with_a_loose_delta_base_in_a_lettered_folder();
        upper(&work, &base);
        let (s, lookups) = refresh_counting(&work.join("a.txt"));
        assert_eq!((s.state, lookups), (FileState::UnsupportedConfig, 0));
        // The base in that folder is a link to a copy of it: on macOS `gix` would follow it.
        #[cfg(unix)]
        {
            let (_r, work, base) = repo_with_a_loose_delta_base_in_a_lettered_folder();
            let file = upper(&work, &base);
            let kept = work.parent().unwrap().join("kept-base");
            std::fs::rename(&file, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, &file).unwrap();
            let (s, lookups) = refresh_counting(&work.join("a.txt"));
            assert_eq!((s.state, lookups), (FileState::UnsupportedConfig, 0));
        }
    }

    #[test]
    fn a_repository_that_changes_while_it_is_checked_is_checked_once_more() {
        // Something that is only there for a moment (here a folder in the pack folder, as a `git repack` alongside can
        // leave while it works) makes the first check fail; the second one, a moment later, passes.
        let (_r, work) = repo_with_commit();
        git(&work, &["gc", "-q"]);
        let pack_dir = real_path(&work.join(".git/objects/pack")).unwrap();
        let passing = pack_dir.join("incoming");
        let mut calls = 0;
        git_guard::WHILE_LISTING.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |p: &Path| {
                // The pack folder is seen twice in each check: as an entry of `objects`, and when it is listed.
                if p == pack_dir {
                    calls += 1;
                    match calls {
                        1 => std::fs::create_dir(&passing).unwrap(),
                        3 => std::fs::remove_dir(&passing).unwrap(),
                        _ => {}
                    }
                }
            }))
        });
        let s = GitCache::default().refresh(&work.join("a.txt"), "UTF-8");
        git_guard::WHILE_LISTING.with(|h| *h.borrow_mut() = None);
        assert_eq!(s.state, FileState::Tracked);
    }

    #[test]
    fn open_repo_opens_exactly_the_folder_it_is_given() {
        // A folder that is a repository on its own (laid out as a bare one) and has another repository in its `.git`.
        // Given the folder, the folder is what is opened, not the `.git` in it.
        let (_r, work) = repo_with_commit();
        std::fs::create_dir_all(work.join("objects")).unwrap();
        std::fs::create_dir_all(work.join("refs/heads")).unwrap();
        std::fs::write(work.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(work.join("config"), "[core]\n\tbare = true\n").unwrap();
        let Opened::Repo(repo) = open_repo(&work) else {
            panic!("the folder was not opened");
        };
        assert_eq!(
            std::fs::canonicalize(repo.git_dir()).unwrap(),
            std::fs::canonicalize(&work).unwrap()
        );
    }

    #[test]
    fn open_repo_refuses_a_git_folder_that_shares_another_repositorys_files() {
        // A `commondir` that names another repository that is fine on its own: `gix` opens it as a linked work tree of
        // that one; only the check after opening says no.
        let (_r1, other) = repo_with_commit();
        let (_r2, work) = repo_with_commit();
        std::fs::write(
            work.join(".git/commondir"),
            other.join(".git").to_string_lossy().as_bytes(),
        )
        .unwrap();
        assert!(matches!(open_repo(&work.join(".git")), Opened::Broken));
    }
}

/// The rule the guard rests on, as a test: during a lookup, `gix` opens, looks at or lists only what `git_guard::check`
/// looked at. A lookup runs in a child process (this test binary again) under `strace`, every path a system call names
/// inside the `.git` folder is collected, and each must be one the guard looked at, a folder on the way to one, or an
/// entry of a folder whose entries the guard all looked at. Linux only (`strace`); CI installs it and sets
/// `NN_TRACE_REQUIRED`, so a missing `strace` fails there instead of skipping.
#[cfg(all(test, target_os = "linux"))]
mod traced {
    use super::testutil::*;
    use super::*;
    use std::collections::HashSet;

    /// Paths the child looks at to mark where the lookup starts and ends in the trace.
    const BEGIN: &str = "/nn-trace-lookup-begins";
    const END: &str = "/nn-trace-lookup-ends";

    /// The child: does nothing unless `NN_TRACE_FILE` is set. Checks the repository (to write down what the guard looked
    /// at), then does a whole lookup between the two marks.
    #[test]
    fn traced_lookup_child() {
        let (Ok(file), Ok(out)) = (
            std::env::var("NN_TRACE_FILE"),
            std::env::var("NN_TRACE_OUT"),
        ) else {
            return;
        };
        let file = real_path(Path::new(&file)).unwrap();
        let checked = match git_guard::check(file.parent().unwrap()) {
            Ok(Some(c)) => c,
            other => {
                // What the repository holds, to tell why.
                let mut stack = vec![file.parent().unwrap().join(".git")];
                while let Some(d) = stack.pop() {
                    for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                        let kind = e.file_type().ok();
                        println!("{} {kind:?}", e.path().display());
                        if kind.is_some_and(|k| k.is_dir()) {
                            stack.push(e.path());
                        }
                    }
                }
                panic!("the guard did not accept the repository: {:?}", other.err());
            }
        };
        let mut list = format!("git {}\n", checked.git_dir.display());
        for p in &checked.looked_at {
            list.push_str(&format!("look {}\n", p.display()));
        }
        for p in &checked.listed {
            list.push_str(&format!("list {}\n", p.display()));
        }
        std::fs::write(&out, list).unwrap();
        let _ = std::fs::metadata(BEGIN);
        let status = GitCache::default().refresh(&file, "UTF-8");
        let _ = std::fs::metadata(END);
        std::fs::write(format!("{out}.state"), format!("{:?}", status.state)).unwrap();
    }

    /// The path a line of `strace -y` output names, joined to the folder of its file handle when it is relative.
    /// A string as `strace` prints it, from just after its opening quote to `end`: `\\`, `\"`, `\n` and the like, and
    /// bytes that are not printable as `\` and up to three octal digits. Returns the bytes and the rest after `end`.
    fn unescape(text: &str, end: u8) -> Option<(Vec<u8>, &str)> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b if b == end => return Some((out, &text[i + 1..])),
                b'\\' => {
                    let next = *bytes.get(i + 1)?;
                    let digits = bytes[i + 1..]
                        .iter()
                        .take(3)
                        .take_while(|b| (b'0'..=b'7').contains(b))
                        .count();
                    if digits > 0 {
                        let octal = std::str::from_utf8(&bytes[i + 1..i + 1 + digits]).ok()?;
                        out.push(u8::from_str_radix(octal, 8).ok()?);
                        i += 1 + digits;
                        continue;
                    }
                    out.push(match next {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        b'v' => 0x0B,
                        b'f' => 0x0C,
                        other => other,
                    });
                    i += 2;
                }
                b => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        None
    }

    fn path_from(bytes: Vec<u8>) -> PathBuf {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }

    /// The path a line of `strace -y` output names, joined to the folder of its file handle when it is relative.
    fn path_of(line: &str) -> Option<PathBuf> {
        let args = &line[line.find('(')? + 1..];
        let quote = args.find('"')?;
        let (bytes, _) = unescape(&args[quote + 1..], b'"')?;
        if bytes.is_empty() {
            return None; // the file handle itself (`AT_EMPTY_PATH`)
        }
        let path = path_from(bytes);
        if path.is_absolute() {
            return Some(path);
        }
        // `3</some/folder>, "name"`: relative to the folder of the handle.
        let before = &args[..quote];
        let start = before.find('<')? + 1;
        let (dir, _) = unescape(&before[start..], b'>')?;
        Some(path_from(dir).join(path))
    }

    /// Where the file handle a call returned really is (`= 3</real/path>`), when it returned one.
    fn opened_target(line: &str) -> Option<PathBuf> {
        let result = &line[line.rfind(") = ")? + 4..];
        let start = result.find('<')?;
        if !result[..start].bytes().all(|b| b.is_ascii_digit()) || start == 0 {
            return None;
        }
        let (bytes, _) = unescape(&result[start + 1..], b'>')?;
        Some(path_from(bytes))
    }

    fn ancestors_of(paths: &[PathBuf]) -> HashSet<PathBuf> {
        paths
            .iter()
            .flat_map(|p| p.ancestors().map(Path::to_path_buf))
            .collect()
    }

    /// Runs one lookup of `file` under `strace` and returns the state it found and every path inside the `.git` folder
    /// that the lookup touched although the guard had not looked at it.
    fn unchecked_paths(what: &str, file: &Path) -> Option<(String, Vec<String>)> {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("checked");
        let trace = dir.path().join("trace");
        let run = std::process::Command::new("strace")
            .args(["-f", "-qq", "-y", "-s", "4096", "-e", "trace=%file", "-o"])
            .arg(&trace)
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git::traced::traced_lookup_child",
                "--test-threads=1",
            ])
            .env("NN_TRACE_FILE", file)
            .env("NN_TRACE_OUT", &out)
            .output();
        let run = match run {
            Ok(r) => r,
            Err(e) => {
                assert!(
                    std::env::var_os("NN_TRACE_REQUIRED").is_none(),
                    "strace is needed for this test: {e}"
                );
                eprintln!("skipped: strace cannot be started ({e})");
                return None;
            }
        };
        assert!(
            run.status.success(),
            "{what}: the traced lookup failed: {}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        let checked = std::fs::read_to_string(&out).unwrap();
        let state = std::fs::read_to_string(format!("{}.state", out.display())).unwrap();
        let mut git_dir = PathBuf::new();
        let (mut looked_at, mut listed) = (Vec::new(), HashSet::new());
        for line in checked.lines() {
            let (kind, p) = line.split_once(' ').unwrap();
            match kind {
                "git" => git_dir = PathBuf::from(p),
                "look" => looked_at.push(PathBuf::from(p)),
                _ => {
                    listed.insert(PathBuf::from(p));
                }
            }
        }
        let on_the_way = ancestors_of(&looked_at);
        let looked_at: HashSet<_> = looked_at.into_iter().collect();
        let allowed = |p: &Path| {
            looked_at.contains(p)
                || on_the_way.contains(p)
                || p.parent().is_some_and(|d| listed.contains(d))
        };
        let text = std::fs::read_to_string(&trace).unwrap();
        let begin = text.find(BEGIN).expect("the trace has the start mark");
        let end = text.find(END).expect("the trace has the end mark");
        let mut bad = Vec::new();
        for line in text[begin..end].lines().skip(1) {
            if leads_elsewhere(line, &git_dir) {
                bad.push(line.to_owned());
                continue;
            }
            let Some(p) = path_of(line) else { continue };
            if looks_remote(&p) || (p.starts_with(&git_dir) && !allowed(&p)) {
                bad.push(line.to_owned());
            }
        }
        assert!(
            text[begin..end].contains(git_dir.to_str().unwrap()),
            "the trace shows no access to the repository"
        );
        Some((state, bad))
    }

    fn looks_remote(p: &Path) -> bool {
        git_guard::looks_remote(&p.to_string_lossy())
    }

    /// Whether a call opened a file that really is on another computer, or that is named inside `git_dir` but really is
    /// outside it (`= 3</real/path>` shows where the handle is: a link on the way shows up only there).
    fn leads_elsewhere(line: &str, git_dir: &Path) -> bool {
        let Some(target) = opened_target(line) else {
            return false;
        };
        looks_remote(&target)
            || (path_of(line).is_some_and(|p| p.starts_with(git_dir))
                && !target.starts_with(git_dir))
    }

    #[test]
    fn gix_touches_only_what_the_guard_looked_at() {
        type Make = fn(&Path);
        let root = tempfile::tempdir().unwrap();
        let cases: &[(&str, &str, Make)] = &[
            ("loose objects", "Tracked", |_| {}),
            ("a file in a folder", "Tracked", |w| {
                std::fs::create_dir_all(w.join("d/e")).unwrap();
                std::fs::write(w.join("d/e/f.txt"), "x\n").unwrap();
                commit_all(w, "deep");
            }),
            (
                "packed, with packed refs, a multi-pack-index and a commit graph",
                "Tracked",
                |w| {
                    git(w, &["gc", "-q"]);
                    git(w, &["pack-refs", "--all"]);
                    git(w, &["multi-pack-index", "write"]);
                    git(w, &["commit-graph", "write", "--reachable"]);
                },
            ),
            ("several packs and loose objects", "Tracked", |w| {
                for i in 0..3 {
                    std::fs::write(w.join(format!("f{i}.txt")), format!("{i}\n")).unwrap();
                    commit_all(w, "more");
                    git(w, &["repack", "-q"]);
                }
                std::fs::write(w.join("a.txt"), "loose\n").unwrap();
                commit_all(w, "loose");
            }),
            ("detached", "Tracked", |w| {
                git(w, &["checkout", "-q", "--detach"]);
            }),
            ("a branch that is not there", "Untracked", |w| {
                std::fs::write(w.join(".git/HEAD"), "ref: refs/heads/nope\n").unwrap()
            }),
            ("a fresh repository", "Untracked", |w| {
                std::fs::remove_dir_all(w.join(".git")).unwrap();
                git(w, &["init", "-q", "-b", "main"]);
            }),
        ];
        let mut any = false;
        for (i, (what, want, make)) in cases.iter().enumerate() {
            let work = root.path().join(format!("w{i}"));
            std::fs::create_dir(&work).unwrap();
            git(&work, &["init", "-q", "-b", "main"]);
            std::fs::write(work.join("a.txt"), "one\ntwo\nthree\n").unwrap();
            commit_all(&work, "first");
            make(&work);
            let Some((state, bad)) = unchecked_paths(what, &work.join("a.txt")) else {
                return;
            };
            any = true;
            assert_eq!(state, *want, "{what}");
            assert!(
                bad.is_empty(),
                "{what}: touched without being looked at:\n{}",
                bad.join("\n")
            );
        }
        assert!(any);
    }

    #[test]
    fn a_delta_base_that_is_a_loose_object_was_looked_at_too() {
        let (_r, work) = repo_with_commit();
        let base_file = work.parent().unwrap().join("base.txt");
        std::fs::write(&base_file, "base content for the delta\n").unwrap();
        let base = git(&work, &["hash-object", "-w", base_file.to_str().unwrap()]);
        let blob = git(&work, &["rev-parse", "HEAD:a.txt"]);
        crate::git_testpack::craft_ref_delta(&work, &blob, b"one\ntwo\nthree\n", &base, 27);
        let Some((state, bad)) = unchecked_paths("a loose delta base", &work.join("a.txt")) else {
            return;
        };
        assert_eq!(state, "Tracked");
        assert!(
            bad.is_empty(),
            "touched without being looked at:\n{}",
            bad.join("\n")
        );
    }

    #[test]
    fn the_trace_reader_finds_paths() {
        assert_eq!(
            path_of(r#"12 openat(AT_FDCWD</src>, "/a/.git/HEAD", O_RDONLY) = 3</a/.git/HEAD>"#),
            Some(PathBuf::from("/a/.git/HEAD"))
        );
        assert_eq!(
            path_of(r#"12 openat(5</a/.git/objects>, "pack", O_RDONLY) = 6"#),
            Some(PathBuf::from("/a/.git/objects/pack"))
        );
        assert_eq!(
            path_of(r#"12 newfstatat(5</a>, "", {st_mode=S_IFDIR}, AT_EMPTY_PATH) = 0"#),
            None
        );
        assert_eq!(
            path_of(
                r#"12 statx(AT_FDCWD, "/x\"y", AT_STATX_SYNC_AS_STAT, STATX_ALL, 0x1) = -1 ENOENT"#
            ),
            Some(PathBuf::from("/x\"y"))
        );
        // Bytes that are not printable come as octal escapes (`ü` is `\303\274`).
        assert_eq!(
            path_of(r#"12 openat(AT_FDCWD, "/a/\303\274", O_RDONLY) = 3</a/\303\274>"#),
            Some(PathBuf::from("/a/ü"))
        );
        // Where an opened file really is: a link on the way is seen only there.
        assert_eq!(
            opened_target(
                r#"12 openat(AT_FDCWD</src>, "/a/.git/objects/1a/b", O_RDONLY) = 3</net/host/b>"#
            ),
            Some(PathBuf::from("/net/host/b"))
        );
        assert_eq!(
            opened_target(r#"12 statx(AT_FDCWD, "/a", 0, STATX_ALL, {}) = 0"#),
            None
        );
        assert_eq!(
            opened_target(r#"12 openat(AT_FDCWD, "/a", O_RDONLY) = -1 ENOENT (No such file)"#),
            None
        );
    }

    #[test]
    fn a_file_opened_inside_the_repository_that_is_really_elsewhere_is_seen() {
        let g = Path::new("/a/.git");
        let line = |path: &str, target: &str| {
            format!("12 openat(AT_FDCWD, \"{path}\", O_RDONLY) = 3<{target}>")
        };
        assert!(leads_elsewhere(
            &line("/a/.git/objects/1a/b", "/net/host/b"),
            g
        ));
        assert!(leads_elsewhere(
            &line("/a/.git/objects/1a/b", "/tmp/kept/b"),
            g
        ));
        assert!(leads_elsewhere(&line("/home/x/y", "/net/host/y"), g));
        assert!(!leads_elsewhere(
            &line("/a/.git/objects/1a/b", "/a/.git/objects/1a/b"),
            g
        ));
        assert!(!leads_elsewhere(&line("/home/x/y", "/home/z/y"), g));
        assert!(!leads_elsewhere(
            r#"12 statx(AT_FDCWD, "/a/.git/x", 0, STATX_ALL, {}) = 0"#,
            g
        ));
    }
}
