//! A look at the files of a repository before `gix` opens them.
//!
//! A repository that came from somewhere else (an archive, a download) is input from outside. `gix` reads a handful of
//! its files in full, and follows a few paths the files name. This module finds the repository that the folder of a
//! file belongs to, and checks all of that first:
//!
//! * the files `gix` reads (`.git`, `HEAD`, the branch `HEAD` names, `commondir`, `config`, `packed-refs`, the pack
//!   folder) must be regular files of a sensible size: a pipe, a device or a file of many gigabytes would make the
//!   lookup wait for ever or use all the memory;
//! * the repository must be on this computer. `objects/info/alternates` is refused whatever it says. A path that the
//!   repository names (a `gitdir:` line, `commondir`, `gitdir`, `core.worktree`) or that is a symbolic link inside it is
//!   judged before anything is opened there: it must not start with `\\`, `//`, `/net/`, `/Network/` or `/afs/` (UNC
//!   paths, and the folders where macOS and others connect to other computers when they are looked at), and what it
//!   points to must not be on a network file system or drive. A link is read, not followed, and its target judged;
//! * the repository, its work tree and its git folder must belong to the user of the program, as Git wants.
//!
//! The repository is the innermost one that discovery would use: the first `.git` on the way up that has a `HEAD` and
//! either `objects` and `refs` or a `commondir`. A `.git` further up is not looked at (and cannot make an inner
//! repository fail). The caller opens that repository directly, not by searching, so what was checked is what is opened.
//!
//! Redirects to other places on this computer are followed, like Git does (a work tree that keeps its repository
//! somewhere else, a linked work tree). What the checks cannot do: the files are opened again by `gix` a moment later,
//! so something that swaps a file in between is not caught (that needs a program on this computer that is racing the
//! editor).

use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Why a repository is not looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reject {
    /// A file is the wrong kind, too big, or cannot be read.
    Broken,
    /// The repository reaches outside this computer (alternates, a network path or drive, a link to one).
    Refused,
    /// The repository belongs to another user, or its drive cannot tell who owns it.
    Untrusted,
}

/// What was seen of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    /// A `.git` folder: only that it is there (its time changes with every commit).
    Dir,
    /// The time and size of a file, or `None` when there was no file.
    Meta(Option<(SystemTime, u64)>),
    /// A hash of what a small file said. Content, not time: a branch file always has the same size, and a change within
    /// the resolution of the file system's clock would otherwise go unseen.
    Content([u8; 20]),
}

/// What was looked at: every file that decides what the lookup finds (`.git`, `HEAD`, the branch, `commondir`, the
/// configuration, `packed-refs`). When it is the same as the last time, so is the answer.
pub(crate) type Stamp = Vec<(PathBuf, Seen)>;

/// A repository that passed the checks.
pub(crate) struct Checked {
    pub stamp: Stamp,
    /// The folder that holds the `.git` that is used: the work tree.
    pub work_dir: PathBuf,
}

const SMALL: u64 = 64 * 1024;
const CONFIG: u64 = 1024 * 1024;
const PACKED_REFS: u64 = 256 * 1024 * 1024;
/// A folder of packs with more entries than this is not looked at.
const MAX_PACK_ENTRIES: usize = 4096;
/// A reference that points to another reference, and so on: more than this is a loop.
const MAX_REF_DEPTH: usize = 6;
/// Symbolic links followed on the way to one path.
const MAX_LINKS: usize = 40;

// ---- which paths are on this computer ------------------------------------------------------------------------------

/// `true` for a path that names another computer, or a place where a program connects to one when the path is looked at:
/// `\\server\share`, `//server/share`, `\\?\UNC\...`, `\\.\...`, `/net/host`, `/Network/Servers/...`, `/afs/...`. The test
/// is on the text, and the same on every system, so no file system is touched to find out.
pub(crate) fn looks_remote(path: &str) -> bool {
    let p = path.trim_start();
    let mut c = p.chars();
    if matches!((c.next(), c.next()), (Some('/' | '\\'), Some('/' | '\\'))) {
        return true;
    }
    let lower = p.to_ascii_lowercase();
    ["/net", "/network", "/afs"]
        .iter()
        .any(|d| lower == *d || lower.starts_with(&format!("{d}/")))
}

/// Removes `.` and `..` from a path without asking the file system (a `..` cannot go above the root).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut rooted = false;
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // Above the root there is nothing: `/../x` is `/x`.
                if !out.pop() && !rooted {
                    out.push("..");
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                rooted = true;
                out.push(c.as_os_str());
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether the drive a path is on is a network drive (Windows).
#[cfg(windows)]
fn on_network(path: &Path) -> bool {
    use std::path::Prefix;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(p)) = path.components().next() else {
        return false;
    };
    let letter = match p.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
        // A server name, or a device: not a drive of this computer.
        _ => return true,
    };
    let root: Vec<u16> = format!("{}:\\", char::from(letter))
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `root` is a NUL-terminated UTF-16 string that lives for the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

/// The file system types that are other computers, by the number `statfs` reports (Linux): NFS, SMB, CIFS, SMB2, AFS,
/// Coda, autofs, Ceph and NCP.
#[cfg(target_os = "linux")]
fn network_magic(magic: u64) -> bool {
    matches!(
        magic & 0xFFFF_FFFF,
        0x6969
            | 0x517B
            | 0xFF53_4D42
            | 0xFE53_4D42
            | 0x5346_414F
            | 0x7375_7245
            | 0x0187
            | 0x00C3_6400
            | 0x564C
    )
}

/// The file system types that are other computers, by the name `statfs` reports (macOS, BSD).
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn network_name(name: &str) -> bool {
    matches!(
        name,
        "nfs" | "smbfs" | "afpfs" | "webdav" | "autofs" | "cifs" | "ftp"
    )
}

/// Whether the file system that holds `path` (or its nearest folder that exists) is a network file system.
#[cfg(unix)]
fn on_network(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let mut p = Some(path);
    while let Some(current) = p {
        let Ok(c) = CString::new(current.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `statfs` writes to `s`, which is plain data that is valid when zeroed, and `c` is a NUL-terminated path.
        let (rc, s) = unsafe {
            let mut s: libc::statfs = std::mem::zeroed();
            (libc::statfs(c.as_ptr(), &mut s), s)
        };
        if rc == 0 {
            #[cfg(target_os = "linux")]
            return network_magic(s.f_type as u64);
            #[cfg(any(target_os = "macos", target_os = "freebsd"))]
            {
                let name: Vec<u8> = s
                    .f_fstypename
                    .iter()
                    .take_while(|b| **b != 0)
                    .map(|b| *b as u8)
                    .collect();
                return network_name(&String::from_utf8_lossy(&name));
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
            {
                let _ = s;
                return false;
            }
        }
        p = current.parent().filter(|q| !q.as_os_str().is_empty());
    }
    false
}

// ---- reading files carefully -----------------------------------------------------------------------------------------

/// Opens for reading without waiting for anything: opening a pipe that nobody writes to would block until a writer
/// shows up. The handle then tells what it is.
fn open_without_waiting(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

/// `Ok(None)` when there is no such file, the content (at most `cap` bytes) of a regular file, `Err` for anything else
/// (a folder, a pipe, a device, a file that is bigger than `cap`, a file that cannot be read).
fn read_small(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, Reject> {
    let file = match open_without_waiting(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Reject::Broken),
    };
    let meta = file.metadata().map_err(|_| Reject::Broken)?;
    if !meta.is_file() || meta.len() > cap {
        return Err(Reject::Broken);
    }
    let mut out = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut out)
        .map_err(|_| Reject::Broken)?;
    if out.len() as u64 > cap {
        return Err(Reject::Broken);
    }
    Ok(Some(out))
}

fn digest(bytes: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    out.copy_from_slice(&Sha1::digest(bytes));
    out
}

fn missing(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// What the checks have seen so far.
#[derive(Default)]
struct Guard {
    /// Paths whose every part was looked at (and is not a link).
    seen: HashSet<PathBuf>,
    stamp: Stamp,
}

impl Guard {
    /// Walks a path part by part without following links: a link is read, and the path it names is judged the same
    /// way (and the rest of the path after it). A path on another computer is refused before the file system is asked
    /// about it.
    fn vet(&mut self, path: &Path) -> Result<(), Reject> {
        self.vet_hops(path, 0)
    }

    fn vet_hops(&mut self, path: &Path, hops: usize) -> Result<(), Reject> {
        if hops > MAX_LINKS {
            return Err(Reject::Broken);
        }
        if looks_remote(&path.to_string_lossy()) {
            return Err(Reject::Refused);
        }
        let parts: Vec<Component> = path.components().collect();
        let mut current = PathBuf::new();
        for (i, part) in parts.iter().enumerate() {
            current.push(part.as_os_str());
            if matches!(
                part,
                Component::Prefix(_) | Component::RootDir | Component::CurDir
            ) || self.seen.contains(&current)
            {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                Ok(m) if m.file_type().is_symlink() => {
                    let target = std::fs::read_link(&current).map_err(|_| Reject::Broken)?;
                    let from = current.parent().unwrap_or(Path::new(""));
                    let full = if target.is_absolute() {
                        target.clone()
                    } else {
                        from.join(&target)
                    };
                    let resolved = normalize(&full);
                    if looks_remote(&target.to_string_lossy())
                        || looks_remote(&resolved.to_string_lossy())
                    {
                        return Err(Reject::Refused);
                    }
                    let mut rest = resolved;
                    for later in &parts[i + 1..] {
                        rest.push(later.as_os_str());
                    }
                    self.vet_hops(&rest, hops + 1)?;
                    return Ok(());
                }
                Ok(_) => {
                    self.seen.insert(current.clone());
                }
                Err(e) if missing(&e) => return Ok(()),
                Err(_) => return Err(Reject::Broken),
            }
        }
        Ok(())
    }

    /// Metadata of what a path leads to (links followed, after they were judged); `None` when there is nothing.
    fn meta(&mut self, path: &Path) -> Result<Option<std::fs::Metadata>, Reject> {
        self.vet(path)?;
        match std::fs::metadata(path) {
            Ok(m) => Ok(Some(m)),
            Err(e) if missing(&e) => Ok(None),
            Err(_) => Err(Reject::Broken),
        }
    }

    /// A small file; what it said (or that there was none) goes into the stamp.
    fn read(&mut self, path: &Path, cap: u64) -> Result<Option<Vec<u8>>, Reject> {
        self.vet(path)?;
        let read = read_small(path, cap)?;
        self.stamp.push(match &read {
            Some(bytes) => (path.to_path_buf(), Seen::Content(digest(bytes))),
            None => (path.to_path_buf(), Seen::Meta(None)),
        });
        Ok(read)
    }

    /// A path a repository names, relative to `base`: on this computer, or refused.
    fn resolve(&mut self, base: &Path, named: &str) -> Result<PathBuf, Reject> {
        if looks_remote(named) {
            return Err(Reject::Refused);
        }
        let p = Path::new(named);
        let full = normalize(&if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        });
        if looks_remote(&full.to_string_lossy()) {
            return Err(Reject::Refused);
        }
        self.vet(&full)?;
        if on_network(&full) {
            return Err(Reject::Refused);
        }
        Ok(full)
    }

    /// The repository of the first `.git` in `ancestor`, if it is one.
    fn candidate(&mut self, ancestor: &Path) -> Result<bool, Reject> {
        let dot_git = ancestor.join(".git");
        let Some(meta) = self.meta(&dot_git)? else {
            return Ok(false);
        };
        let git_dir = if meta.is_dir() {
            self.stamp.push((dot_git.clone(), Seen::Dir));
            dot_git.clone()
        } else if meta.is_file() {
            // A `.git` file: `gitdir: <path>`.
            let Some(bytes) = self.read(&dot_git, SMALL)? else {
                return Ok(false);
            };
            let text = String::from_utf8_lossy(&bytes);
            let Some(rest) = text.trim_start().strip_prefix("gitdir:") else {
                return Ok(false); // not a link to a repository: gix does not use it either
            };
            let line = rest.lines().next().unwrap_or("").trim();
            if line.is_empty() || line.contains('\0') {
                return Ok(false);
            }
            self.resolve(ancestor, line)?
        } else {
            return Err(Reject::Broken);
        };
        let Some(common) = self.plausible(&git_dir)? else {
            return Ok(false);
        };
        // From here on this is the repository. Before anything of it is read: does it belong to the user, and is it here?
        for owned in [dot_git.as_path(), &git_dir, &common, ancestor] {
            if !matches!(
                gix::sec::Trust::from_path_ownership(owned),
                Ok(gix::sec::Trust::Full)
            ) {
                return Err(Reject::Untrusted);
            }
        }
        for place in [git_dir.as_path(), &common, ancestor] {
            if on_network(place) {
                return Err(Reject::Refused);
            }
        }
        self.check_repository(&git_dir, &common)?;
        Ok(true)
    }

    /// `Some(the folder with the shared files)` when `git_dir` looks like a repository that discovery would use: a
    /// `HEAD`, and either `objects` and `refs` or a `commondir` that leads to them.
    fn plausible(&mut self, git_dir: &Path) -> Result<Option<PathBuf>, Reject> {
        match self.meta(&git_dir.join("HEAD"))? {
            Some(m) if m.is_file() => {}
            _ => return Ok(None),
        }
        if let Some(bytes) = self.read(&git_dir.join("commondir"), SMALL)? {
            return Ok(match text_line(&bytes) {
                Some(line) => {
                    let common = self.resolve(git_dir, &line)?;
                    matches!(self.meta(&common)?, Some(m) if m.is_dir()).then_some(common)
                }
                None => None,
            });
        }
        for name in ["objects", "refs"] {
            if !matches!(self.meta(&git_dir.join(name))?, Some(m) if m.is_dir()) {
                return Ok(None);
            }
        }
        Ok(Some(git_dir.to_path_buf()))
    }

    fn check_repository(&mut self, dir: &Path, common: &Path) -> Result<(), Reject> {
        // A linked work tree says where its `.git` file is.
        if let Some(bytes) = self.read(&dir.join("gitdir"), SMALL)? {
            if let Some(line) = text_line(&bytes) {
                self.resolve(dir, &line)?;
            }
        }
        self.check_head(dir, common)?;
        for (folder, name) in [(common, "config"), (dir, "config.worktree")] {
            if let Some(bytes) = self.read(&folder.join(name), CONFIG)? {
                // `core.worktree` is read as `gix` reads it (every way of writing a key, quoting and joining lines).
                for value in worktree_values(&bytes)? {
                    self.resolve(folder, &value)?;
                }
            }
        }
        let packed = common.join("packed-refs");
        if let Some(m) = self.meta(&packed)? {
            if !m.is_file() || m.len() > PACKED_REFS {
                return Err(Reject::Broken);
            }
        }
        self.stamp.push(stamp_of(&packed));
        if let Some(m) = self.meta(&dir.join("index"))? {
            if !m.is_file() {
                return Err(Reject::Broken);
            }
        }
        // Objects borrowed from another repository: refused, whatever the line says.
        let alternates = common.join("objects").join("info").join("alternates");
        match self.meta(&alternates)? {
            Some(m) if m.is_file() && m.len() == 0 => {}
            Some(_) => return Err(Reject::Refused),
            None => {}
        }
        self.check_packs(&common.join("objects").join("pack"))
    }

    /// `HEAD` and the references it leads to (loose files; packed ones are in `packed-refs`).
    fn check_head(&mut self, dir: &Path, common: &Path) -> Result<(), Reject> {
        let Some(bytes) = self.read(&dir.join("HEAD"), SMALL)? else {
            return Ok(());
        };
        let mut current = String::from_utf8_lossy(&bytes).trim().to_owned();
        for _ in 0..MAX_REF_DEPTH {
            let Some(name) = current.strip_prefix("ref:") else {
                return Ok(()); // an object id, or something gix will refuse
            };
            let name = name.trim();
            if !valid_ref_name(name) {
                return Err(Reject::Broken);
            }
            let mut next = None;
            for folder in [dir, common] {
                if let Some(b) = self.read(&folder.join(name), SMALL)? {
                    next = Some(String::from_utf8_lossy(&b).trim().to_owned());
                    break;
                }
            }
            match next {
                Some(n) => current = n,
                None => return Ok(()), // not a loose file: packed, or not born yet
            }
        }
        Err(Reject::Broken)
    }

    /// Every entry of the pack folder must be a regular file, and there must not be thousands of them.
    fn check_packs(&mut self, pack_dir: &Path) -> Result<(), Reject> {
        self.vet(pack_dir)?;
        let entries = match std::fs::read_dir(pack_dir) {
            Ok(e) => e,
            Err(e) if missing(&e) => return Ok(()),
            Err(_) => return Err(Reject::Broken),
        };
        for (n, entry) in entries.enumerate() {
            if n >= MAX_PACK_ENTRIES {
                return Err(Reject::Broken);
            }
            let entry = entry.map_err(|_| Reject::Broken)?;
            match self.meta(&entry.path())? {
                Some(m) if m.is_file() => {}
                _ => return Err(Reject::Broken),
            }
        }
        Ok(())
    }
}

fn stamp_of(path: &Path) -> (PathBuf, Seen) {
    let s = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
    (path.to_path_buf(), Seen::Meta(s))
}

/// The first line of a small file that holds a path, when there is one.
fn text_line(bytes: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(bytes).ok()?;
    let line = s.lines().next().unwrap_or("").trim();
    (!line.is_empty() && !line.contains('\0')).then(|| line.to_owned())
}

fn valid_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && name.len() < 1024
        && !name.contains("..")
        && !name.contains(['\0', '\\', ':'])
        && !name
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
}

/// The values of every `core.worktree` of a configuration file, read with the parser `gix` uses. A file that does not
/// parse is `Broken`: `gix` would not open the repository either.
fn worktree_values(config: &[u8]) -> Result<Vec<String>, Reject> {
    let file = gix::config::File::from_bytes_no_includes(
        config,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    )
    .map_err(|_| Reject::Broken)?;
    let mut out = Vec::new();
    for section in file.sections_by_name("core").into_iter().flatten() {
        for value in section.values("worktree") {
            out.push(String::from_utf8_lossy(&value).into_owned());
        }
    }
    Ok(out)
}

/// Finds the repository that a folder belongs to and checks it (see the top of this file). `Ok(None)`: there is none.
pub(crate) fn check(dir: &Path) -> Result<Option<Checked>, Reject> {
    if looks_remote(&dir.to_string_lossy()) {
        return Err(Reject::Refused);
    }
    let mut guard = Guard::default();
    for ancestor in dir.ancestors() {
        if guard.candidate(ancestor)? {
            return Ok(Some(Checked {
                stamp: guard.stamp,
                work_dir: ancestor.to_path_buf(),
            }));
        }
    }
    Ok(None)
}

/// A loose object `gix` is about to read must be a regular file of a sensible size (a pipe would block, a huge file
/// would be mapped and read), and no folder on the way may be a link to another computer. `true` when it is not there
/// (the object is in a pack).
pub(crate) fn loose_object_ok(objects_dir: &Path, hex: &str) -> bool {
    if hex.len() < 3 {
        return false;
    }
    let path = objects_dir.join(&hex[..2]).join(&hex[2..]);
    let mut guard = Guard::default();
    match guard.meta(&path) {
        Ok(Some(m)) => m.is_file() && m.len() <= 64 * 1024 * 1024,
        Ok(None) => true,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_other_computers_are_recognised_on_every_system() {
        for s in [
            r"\\server\share\x",
            "//server/share/x",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            r"\\?\C:\x",
            "/\\server",
            "  //x",
            "/net/attacker.example/x.git",
            "/net",
            "/Network/Servers/host/x",
            "/NETWORK/x",
            "/afs/cell/x",
        ] {
            assert!(looks_remote(s), "{s}");
        }
        for s in [
            "/home/x/.git",
            r"C:\x\.git",
            "../x",
            "x/y",
            "",
            "/",
            "C:/x",
            "/netflix/x",
            "/network-drive/x",
            "/Users/x/net/y",
            "/mnt/afs",
        ] {
            assert!(!looks_remote(s), "{s}");
        }
        // `///` is the same as `/` for most programs but is refused to stay on the safe side.
        assert!(looks_remote("///"));
    }

    #[test]
    fn paths_are_cleaned_up_on_paper() {
        assert_eq!(
            normalize(Path::new("/a/b/../../net/x")),
            PathBuf::from("/net/x")
        );
        assert_eq!(normalize(Path::new("/a/./b")), PathBuf::from("/a/b"));
        assert_eq!(normalize(Path::new("/../../x")), PathBuf::from("/x"));
        // A relative redirect that leads into an automount is caught after it is cleaned.
        assert!(looks_remote(
            &normalize(Path::new("/tmp/x/../../net/host")).to_string_lossy()
        ));
    }

    #[test]
    fn ref_names_that_leave_the_refs_folder_are_refused() {
        assert!(valid_ref_name("refs/heads/main"));
        assert!(valid_ref_name("refs/heads/feature/x"));
        for bad in [
            "refs/../HEAD",
            "/refs/heads/x",
            "HEAD",
            "refs/heads//x",
            "refs/heads/x\\y",
            "refs/heads/./x",
            "refs/heads/a:b",
            "",
        ] {
            assert!(!valid_ref_name(bad), "{bad}");
        }
    }

    #[test]
    fn worktree_is_found_in_every_way_git_can_write_it() {
        let found = |c: &str| worktree_values(c.as_bytes()).unwrap();
        // The key on its own line, in any case.
        assert_eq!(
            found("[core]\n\tbare = false\n\tWorkTree = \"//host/x\"\n  worktree=../w\n[x]\n\tother = 1\n"),
            vec!["//host/x", "../w"]
        );
        // The key on the line of the section header.
        assert_eq!(
            found("[core] worktree = //attacker.example/share\n"),
            vec!["//attacker.example/share"]
        );
        // A value continued on the next line.
        assert_eq!(
            found("[core]\n\tworktree = \\\n//attacker.example/share\n"),
            vec!["//attacker.example/share"]
        );
        // A value that is partly quoted.
        assert_eq!(
            found("[core]\n\tworktree = \"/\"/attacker.example/share\n"),
            vec!["//attacker.example/share"]
        );
        // Several sections.
        assert_eq!(
            found("[core]\n\tworktree = a\n[core]\n\tworktree = b\n"),
            vec!["a", "b"]
        );
        assert!(found("[core]\n\tbare = true\n[other]\n\tworktree = //x/y\n").is_empty());
        // A file that is not a configuration file.
        assert_eq!(worktree_values(b"[[[ \0 = \n").unwrap_err(), Reject::Broken);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn network_file_systems_are_known_by_their_number() {
        for magic in [
            0x6969u64,
            0x517B,
            0xFF53_4D42,
            0xFE53_4D42,
            0x5346_414F,
            0x0187,
        ] {
            assert!(network_magic(magic), "{magic:x}");
        }
        // ext4, tmpfs, btrfs, xfs, overlayfs, zfs.
        for magic in [
            0xEF53u64,
            0x0102_1994,
            0x9123_683E,
            0x5846_5342,
            0x794C_7630,
            0x2FC1_2FC1,
        ] {
            assert!(!network_magic(magic), "{magic:x}");
        }
        // The temporary folders of the tests are not on one.
        assert!(!on_network(&std::env::temp_dir()));
        assert!(!on_network(Path::new("/does/not/exist/at/all")));
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    fn network_file_systems_are_known_by_their_name() {
        for name in ["nfs", "smbfs", "afpfs", "webdav", "autofs"] {
            assert!(network_name(name), "{name}");
        }
        for name in ["apfs", "hfs", "msdos", "exfat", "ufs"] {
            assert!(!network_name(name), "{name}");
        }
        assert!(!on_network(&std::env::temp_dir()));
    }

    #[test]
    #[cfg(windows)]
    fn a_local_drive_is_not_a_network_drive() {
        assert!(!on_network(&std::env::temp_dir()));
        assert!(on_network(Path::new(r"\\attacker.example\share\x")));
    }
}
