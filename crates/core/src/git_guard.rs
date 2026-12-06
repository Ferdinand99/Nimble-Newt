//! A look at the files of a repository before `gix` opens them.
//!
//! A repository that came from somewhere else (an archive, a download) is input from outside. `gix` reads a handful of
//! its files in full, and follows a few paths the files name. This module checks those files first, with the same
//! care the `.editorconfig` reader has:
//!
//! * the files `gix` reads (`.git`, `HEAD`, the branch `HEAD` names, `commondir`, `config`, `packed-refs`, the pack
//!   folder) must be regular files of a sensible size: a pipe, a device or a file of many gigabytes would make the
//!   lookup wait for ever or use all the memory;
//! * the repository must be on this computer: `objects/info/alternates` is refused whatever it says, and a `gitdir:`
//!   line, `commondir` or `core.worktree` that names a network path (`\\server\share`, `//server/share`, a drive that
//!   is a network drive) is refused before anything is opened there. On Windows opening such a path makes the computer
//!   connect and send credentials.
//!
//! Redirects to other places on this computer are followed, like Git does (a work tree that keeps its repository
//! somewhere else, a linked work tree).

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Why a repository is not looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reject {
    /// A file is the wrong kind, too big, or cannot be read.
    Broken,
    /// The repository reaches outside this computer (alternates, a network path) or uses alternates at all.
    Refused,
}

/// What was seen of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    /// A `.git` folder: only that it is there (its time changes with every commit).
    Dir,
    /// The time and size of a file, or `None` when there was no file.
    Meta(Option<(SystemTime, u64)>),
    /// What a small file said. Content, not time: a branch file always has the same size, and a change within the
    /// resolution of the file system's clock would otherwise go unseen.
    Content(Vec<u8>),
}

/// What was looked at: every file that decides what the lookup finds (`.git`, `HEAD`, the branch, `commondir`, the
/// configuration, `packed-refs`). When it is the same as the last time, so is the answer.
pub(crate) type Stamp = Vec<(PathBuf, Seen)>;

const SMALL: u64 = 64 * 1024;
const CONFIG: u64 = 1024 * 1024;
const PACKED_REFS: u64 = 256 * 1024 * 1024;
/// A folder of packs with more entries than this is not looked at.
const MAX_PACK_ENTRIES: usize = 4096;
/// A reference that points to another reference, and so on: more than this is a loop.
const MAX_REF_DEPTH: usize = 6;

/// `true` for a path that names another computer: `\\server\share`, `//server/share`, `\\?\UNC\...`, `\\.\...`. The
/// test is on the text, and the same on every system, so no file system is touched to find out.
pub(crate) fn looks_remote(path: &str) -> bool {
    let mut c = path.trim_start().chars();
    matches!((c.next(), c.next()), (Some('/' | '\\'), Some('/' | '\\')))
}

/// Whether the drive a path is on is a network drive (Windows only; always `false` elsewhere).
#[cfg(windows)]
fn on_network_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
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

#[cfg(not(windows))]
fn on_network_drive(_path: &Path) -> bool {
    false
}

/// Whether a path a repository names (a redirect) may be followed: it must not name another computer.
pub(crate) fn local(path: &Path) -> bool {
    !looks_remote(&path.to_string_lossy()) && !on_network_drive(path)
}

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

/// Whether `path` is a regular file no bigger than `cap`, without reading it (for files that `gix` maps or streams).
/// `Ok(None)` when it does not exist.
fn regular_file(path: &Path, cap: u64) -> Result<Option<u64>, Reject> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= cap => Ok(Some(m.len())),
        Ok(_) => Err(Reject::Broken),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Reject::Broken),
    }
}

fn stamp_of(path: &Path) -> (PathBuf, Seen) {
    let s = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
    (path.to_path_buf(), Seen::Meta(s))
}

/// `read_small`, and what it found (or that there was nothing) goes into the stamp.
fn read_stamped(path: &Path, cap: u64, stamp: &mut Stamp) -> Result<Option<Vec<u8>>, Reject> {
    let read = read_small(path, cap)?;
    stamp.push(match &read {
        Some(bytes) => (path.to_path_buf(), Seen::Content(bytes.clone())),
        None => (path.to_path_buf(), Seen::Meta(None)),
    });
    Ok(read)
}

/// `true` for text that is a path on this computer, after the line has been cleaned.
fn text_path(bytes: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(bytes).ok()?;
    let line = s.lines().next().unwrap_or("").trim();
    (!line.is_empty() && !line.contains('\0')).then(|| line.to_owned())
}

/// Checks the repository that the folder `dir` belongs to, and every `.git` between it and the root of the drive:
/// `gix` goes up looking for one that it can use, so each of them is a candidate for being opened.
pub(crate) fn check(dir: &Path) -> Result<Stamp, Reject> {
    let mut stamp = Stamp::new();
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        match std::fs::symlink_metadata(&dot_git) {
            Ok(_) => check_candidate(&dot_git, &mut stamp)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Not a folder (a file in the way), permission, a broken link: gix will not use it either.
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {}
            Err(_) => return Err(Reject::Broken),
        }
    }
    Ok(stamp)
}

fn check_candidate(dot_git: &Path, stamp: &mut Stamp) -> Result<(), Reject> {
    let meta = std::fs::metadata(dot_git).map_err(|_| Reject::Broken)?;
    if meta.is_dir() {
        // The time of a folder changes whenever a file in it is made or renamed (every commit), so only its name is kept.
        stamp.push((dot_git.to_path_buf(), Seen::Dir));
        return check_git_dir(dot_git, stamp);
    }
    if !meta.is_file() {
        return Err(Reject::Broken);
    }
    // A `.git` file: `gitdir: <path>`.
    let Some(bytes) = read_stamped(dot_git, SMALL, stamp)? else {
        return Ok(());
    };
    let text = String::from_utf8_lossy(&bytes);
    let Some(rest) = text.trim_start().strip_prefix("gitdir:") else {
        // Not a link to a repository: gix does not use it, and nothing is followed.
        return Ok(());
    };
    let line = rest.lines().next().unwrap_or("").trim();
    if line.is_empty() || line.contains('\0') {
        return Ok(());
    }
    let target = resolve(dot_git.parent().unwrap_or(Path::new("")), line)?;
    check_git_dir(&target, stamp)
}

/// The place a redirect names, relative to `base`; a network path is refused before anything touches it.
fn resolve(base: &Path, named: &str) -> Result<PathBuf, Reject> {
    if looks_remote(named) {
        return Err(Reject::Refused);
    }
    let p = Path::new(named);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    if !local(&full) {
        return Err(Reject::Refused);
    }
    Ok(full)
}

fn check_git_dir(dir: &Path, stamp: &mut Stamp) -> Result<(), Reject> {
    match std::fs::metadata(dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(Reject::Broken),
        // A link to nothing: gix will find no repository either.
        Err(_) => return Ok(()),
    }
    // The folder that holds the shared files (a linked work tree names it in `commondir`).
    let common = match read_stamped(&dir.join("commondir"), SMALL, stamp)? {
        Some(bytes) => match text_path(&bytes) {
            Some(line) => resolve(dir, &line)?,
            None => dir.to_path_buf(),
        },
        None => dir.to_path_buf(),
    };
    check_head(dir, &common, stamp)?;
    for (folder, name) in [(common.as_path(), "config"), (dir, "config.worktree")] {
        let path = folder.join(name);
        if let Some(bytes) = read_stamped(&path, CONFIG, stamp)? {
            for value in worktree_values(&String::from_utf8_lossy(&bytes)) {
                resolve(folder, &value)?;
            }
        }
    }
    let packed = common.join("packed-refs");
    regular_file(&packed, PACKED_REFS)?;
    stamp.push(stamp_of(&packed));
    regular_file(&dir.join("index"), u64::MAX)?;
    // Objects borrowed from another repository: refused, whatever the line says.
    match std::fs::metadata(common.join("objects").join("info").join("alternates")) {
        Ok(m) if m.is_file() && m.len() == 0 => {}
        Ok(_) => return Err(Reject::Refused),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Reject::Broken),
    }
    check_packs(&common.join("objects").join("pack"))
}

/// `HEAD` and the references it leads to (loose files; packed ones are in `packed-refs`).
fn check_head(dir: &Path, common: &Path, stamp: &mut Stamp) -> Result<(), Reject> {
    let Some(bytes) = read_stamped(&dir.join("HEAD"), SMALL, stamp)? else {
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
            if let Some(b) = read_stamped(&folder.join(name), SMALL, stamp)? {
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

fn valid_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && name.len() < 1024
        && !name.contains("..")
        && !name.contains(['\0', '\\', ':'])
        && !name
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
}

/// The values of `worktree = ...` lines of a configuration file (any section: a false match only costs a refusal
/// when the value names another computer).
fn worktree_values(config: &str) -> Vec<String> {
    config
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let (key, value) = l.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("worktree")
                .then(|| value.trim().trim_matches('"').to_owned())
        })
        .filter(|v| !v.is_empty())
        .collect()
}

/// Every entry of the pack folder must be a regular file, and there must not be thousands of them.
fn check_packs(pack_dir: &Path) -> Result<(), Reject> {
    let entries = match std::fs::read_dir(pack_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(Reject::Broken),
    };
    for (n, entry) in entries.enumerate() {
        if n >= MAX_PACK_ENTRIES {
            return Err(Reject::Broken);
        }
        let entry = entry.map_err(|_| Reject::Broken)?;
        match std::fs::metadata(entry.path()) {
            Ok(m) if m.is_file() => {}
            _ => return Err(Reject::Broken),
        }
    }
    Ok(())
}

/// A loose object `gix` is about to read must be a regular file of a sensible size (a pipe would block, a huge file
/// would be mapped and read). `Ok` when it is not there (the object is in a pack).
pub(crate) fn loose_object_ok(objects_dir: &Path, hex: &str) -> bool {
    if hex.len() < 3 {
        return false;
    }
    let path = objects_dir.join(&hex[..2]).join(&hex[2..]);
    match std::fs::metadata(path) {
        Ok(m) => m.is_file() && m.len() <= 64 * 1024 * 1024,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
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
            "///",
        ] {
            // `///` is the same as `/` for most programs but is refused to stay on the safe side.
            assert_eq!(looks_remote(s), s == "///", "{s}");
        }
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
    fn worktree_lines_are_found_in_any_spelling() {
        let c = "[core]\n\tbare = false\n\tWorkTree = \"//host/x\"\n  worktree=../w\n[x]\n\tother = 1\n";
        assert_eq!(worktree_values(c), vec!["//host/x", "../w"]);
    }
}
