//! A look at the files of a repository before `gix` opens them.
//!
//! A repository that came from somewhere else (an archive, a download) is input from outside, and `gix` follows many
//! things a repository's files name: other folders (`gitdir:`, `commondir`, `core.worktree`, `alternates`), links, and,
//! when it does not like a `.git`, the folder itself as a repository. Checking all of that in a second implementation
//! next to `gix` kept leaving a difference between what was checked and what was opened. So the scope is small:
//!
//! **Supported: a plain repository.** A real `.git` *folder* (not a file, not a link) in the folder of the file or in
//! one above it, whose `HEAD`, `objects` and `refs` are real files and folders. Nothing is followed anywhere:
//!
//! * a `.git` that is a file (a linked work tree, a submodule) or a link is not supported (`Reject::Layout`);
//! * a `commondir` or `gitdir` file, `objects/info/alternates`, a `core.worktree` in `config` or `config.worktree`
//!   (any value), or a symbolic link anywhere below the folder of the repository on the way to a file that `gix` reads,
//!   is not supported (`Reject::Config`). Links are looked at with `symlink_metadata`, so no link is ever followed and
//!   no `..` has to be understood;
//! * the files `gix` reads (`HEAD`, the branch `HEAD` names, `config`, `packed-refs`, the pack folder, loose objects)
//!   must be regular files of a sensible size, opened without waiting: a pipe, a device or a file of many gigabytes
//!   would make the lookup wait for ever or use all the memory;
//! * the repository and its folder must belong to the user of the program, as Git wants, and must not be on a network
//!   drive or file system.
//!
//! The caller opens exactly the `.git` folder found here, with an option that never turns to another folder, so
//! `gix` reads the files that were checked and no others. What the checks cannot do: `gix` opens the files again a
//! moment later, so something that swaps a file in between is not caught (that needs a program on this computer
//! that is racing the editor).

use sha1::{Digest, Sha1};
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Why a repository is not looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reject {
    /// A file is the wrong kind, too big, or cannot be read.
    Broken,
    /// The repository is on another computer (a network drive or file system).
    Refused,
    /// The repository belongs to another user, or its drive cannot tell who owns it.
    Untrusted,
    /// A linked work tree, a submodule, or a `.git` that is a link: not supported.
    Layout,
    /// A repository with shared objects, a moved work tree, or links inside `.git`: not supported.
    Config,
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

/// What was looked at: every file that decides what the lookup finds. When it is the same as the last time, so is the
/// answer.
pub(crate) type Stamp = Vec<(PathBuf, Seen)>;

/// A repository that passed the checks.
pub(crate) struct Checked {
    pub stamp: Stamp,
    /// The folder that holds the `.git`: the work tree.
    pub work_dir: PathBuf,
    /// The `.git` folder, which is what is opened.
    pub git_dir: PathBuf,
}

const SMALL: u64 = 64 * 1024;
const CONFIG: u64 = 1024 * 1024;
const PACKED_REFS: u64 = 256 * 1024 * 1024;
/// A folder of packs with more entries than this is not looked at.
const MAX_PACK_ENTRIES: usize = 4096;
/// A reference that points to another reference, and so on: more than this is a loop.
const MAX_REF_DEPTH: usize = 6;

// ---- which paths are on this computer ------------------------------------------------------------------------------

/// `true` for a path that names another computer: `\\server\share`, `//server/share`, `\\?\UNC\...`, `\\.\...`, or a
/// folder where macOS and others connect to a server when it is looked at (`/net`, `/Network`, `/afs`). The test is on
/// the text, and the same on every system, so no file system is touched to find out.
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

/// The metadata of `path` and of every part of it below `root`, none of them followed: `Ok(None)` when something is not
/// there, `Err(Config)` when a part is a symbolic link (or, on Windows, a junction). Parts above `root` (the folder
/// of the repository) are the user's own path and are not looked at.
fn plain_meta(root: &Path, path: &Path) -> Result<Option<Metadata>, Reject> {
    let Ok(rel) = path.strip_prefix(root) else {
        return Err(Reject::Broken);
    };
    let mut current = root.to_path_buf();
    let mut last = None;
    for part in rel.components() {
        match part {
            Component::Normal(name) => current.push(name),
            _ => return Err(Reject::Broken),
        }
        match std::fs::symlink_metadata(&current) {
            Ok(m) if m.file_type().is_symlink() => return Err(Reject::Config),
            Ok(m) => last = Some(m),
            Err(e) if missing(&e) => return Ok(None),
            Err(_) => return Err(Reject::Broken),
        }
    }
    Ok(last)
}

/// What the checks have seen so far.
struct Guard {
    /// The folder with the `.git`.
    root: PathBuf,
    stamp: Stamp,
}

impl Guard {
    fn meta(&self, path: &Path) -> Result<Option<Metadata>, Reject> {
        plain_meta(&self.root, path)
    }

    /// A small file; what it said (or that there was none) goes into the stamp.
    fn read(&mut self, path: &Path, cap: u64) -> Result<Option<Vec<u8>>, Reject> {
        if self.meta(path)?.is_none() {
            self.stamp.push((path.to_path_buf(), Seen::Meta(None)));
            return Ok(None);
        }
        let read = read_small(path, cap)?;
        self.stamp.push(match &read {
            Some(bytes) => (path.to_path_buf(), Seen::Content(digest(bytes))),
            None => (path.to_path_buf(), Seen::Meta(None)),
        });
        Ok(read)
    }

    /// Whether the folder `ancestor` has a `.git` that is a plain repository (`Ok(true)`), nothing that is a repository
    /// (`Ok(false)`: go on looking higher), or something that is not supported or not safe.
    fn candidate(&mut self, ancestor: &Path) -> Result<bool, Reject> {
        let dot_git = ancestor.join(".git");
        let meta = match std::fs::symlink_metadata(&dot_git) {
            Ok(m) => m,
            Err(e) if missing(&e) => return Ok(false),
            Err(_) => return Err(Reject::Broken),
        };
        if meta.file_type().is_symlink() {
            return Err(Reject::Layout);
        }
        if meta.is_file() {
            // A `.git` file that links to another folder: a linked work tree or a submodule. Anything else is not a
            // repository.
            let Some(bytes) = read_small(&dot_git, SMALL)? else {
                return Ok(false);
            };
            let text = String::from_utf8_lossy(&bytes);
            return if text.trim_start().starts_with("gitdir:") {
                Err(Reject::Layout)
            } else {
                Ok(false)
            };
        }
        if !meta.is_dir() {
            return Err(Reject::Broken);
        }
        self.root = ancestor.to_path_buf();
        // Is it a repository? A folder without these is something else that happens to be called `.git`.
        for (name, folder) in [("HEAD", false), ("objects", true), ("refs", true)] {
            match self.meta(&dot_git.join(name))? {
                Some(m) if m.is_dir() == folder => {}
                _ => return Ok(false),
            }
        }
        // From here on this is the repository. Before anything of it is read: does it belong to the user, and is it here?
        for owned in [dot_git.as_path(), ancestor] {
            if !matches!(
                gix::sec::Trust::from_path_ownership(owned),
                Ok(gix::sec::Trust::Full)
            ) {
                return Err(Reject::Untrusted);
            }
        }
        if on_network(ancestor) || on_network(&dot_git) {
            return Err(Reject::Refused);
        }
        self.stamp.push((dot_git.clone(), Seen::Dir));
        self.check_repository(&dot_git)?;
        Ok(true)
    }

    fn check_repository(&mut self, git_dir: &Path) -> Result<(), Reject> {
        // A linked work tree has these; a plain repository does not.
        for name in ["commondir", "gitdir"] {
            if self.meta(&git_dir.join(name))?.is_some() {
                return Err(Reject::Layout);
            }
        }
        self.check_head(git_dir)?;
        for name in ["config", "config.worktree"] {
            if let Some(bytes) = self.read(&git_dir.join(name), CONFIG)? {
                // Any `core.worktree` at all, read as `gix` reads it (every way of writing a key, quoting and joining
                // lines), is not supported.
                if !worktree_values(&bytes)?.is_empty() {
                    return Err(Reject::Config);
                }
            }
        }
        let packed = git_dir.join("packed-refs");
        if let Some(m) = self.meta(&packed)? {
            if !m.is_file() || m.len() > PACKED_REFS {
                return Err(Reject::Broken);
            }
        }
        self.stamp.push(stamp_of(&packed));
        // Objects borrowed from another repository: not supported, whatever the line says.
        let alternates = git_dir.join("objects").join("info").join("alternates");
        match self.meta(&alternates)? {
            Some(m) if m.is_file() && m.len() == 0 => {}
            Some(_) => return Err(Reject::Config),
            None => {}
        }
        self.check_packs(&git_dir.join("objects").join("pack"))
    }

    /// `HEAD` and the references it leads to (loose files; packed ones are in `packed-refs`).
    fn check_head(&mut self, git_dir: &Path) -> Result<(), Reject> {
        let Some(bytes) = self.read(&git_dir.join("HEAD"), SMALL)? else {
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
            match self.read(&git_dir.join(name), SMALL)? {
                Some(b) => current = String::from_utf8_lossy(&b).trim().to_owned(),
                None => return Ok(()), // not a loose file: packed, or not born yet
            }
        }
        Err(Reject::Broken)
    }

    /// Every entry of the pack folder must be a regular file, and there must not be thousands of them.
    fn check_packs(&mut self, pack_dir: &Path) -> Result<(), Reject> {
        match self.meta(pack_dir)? {
            Some(m) if m.is_dir() => {}
            Some(_) => return Err(Reject::Broken),
            None => return Ok(()),
        }
        let entries = std::fs::read_dir(pack_dir).map_err(|_| Reject::Broken)?;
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
    let mut guard = Guard {
        root: PathBuf::new(),
        stamp: Stamp::new(),
    };
    for ancestor in dir.ancestors() {
        if guard.candidate(ancestor)? {
            return Ok(Some(Checked {
                stamp: guard.stamp,
                work_dir: ancestor.to_path_buf(),
                git_dir: ancestor.join(".git"),
            }));
        }
    }
    Ok(None)
}

/// A loose object `gix` is about to read must be a regular file of a sensible size (a pipe would block, a huge file
/// would be mapped and read), and neither it nor the folder it is in may be a link. `true` when it is not there (the
/// object is in a pack).
pub(crate) fn loose_object_ok(objects_dir: &Path, hex: &str) -> bool {
    if hex.len() < 3 {
        return false;
    }
    let folder = objects_dir.join(&hex[..2]);
    let Some(root) = objects_dir.parent() else {
        return false;
    };
    match plain_meta(root, &folder.join(&hex[2..])) {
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
