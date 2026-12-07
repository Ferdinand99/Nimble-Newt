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
//!   (any value), references kept in another format (`extensions.refStorage`, such as `reftable`), a `tags`, `heads`
//!   or `remotes` entry directly in `.git` (see [`NOT_REFERENCE_FOLDERS`]), a `multi-pack-index` that names anything
//!   but packs of its own folder, or a symbolic link anywhere below the folder of the repository on the way to a file
//!   that `gix` touches (including every entry of `objects` and of its loose-object folders, and `index`), or a
//!   loose-object folder named in upper case (`gix` reads `objects/1a`; a file system that ignores case gives it
//!   `objects/1A`), is not supported (`Reject::Config`). Links are looked at with `symlink_metadata` (or the type of a folder entry), so no
//!   link is ever followed and no `..` has to be understood;
//! * the files that are read (`HEAD`, the references it leads to, `config`, `config.worktree`, `packed-refs`, the pack
//!   folder and its `multi-pack-index`, loose objects) must be regular files of a sensible size, opened without
//!   waiting: a pipe, a device or a file of many gigabytes would make the lookup wait for ever or use all the memory.
//!   There may be at most [`MAX_OBJECT_ENTRIES`] entries in `objects` and its loose-object folders (`Reject::TooLarge`);
//! * the repository and its folder must belong to the user of the program, as Git wants, and must not be on a network
//!   drive or file system.
//!
//! `HEAD` and the branch it names are resolved here ([`Head`]), from the loose reference files and `packed-refs`, so
//! `gix` is only asked for objects by their ids, never to find a reference (`gix-ref` looks in more places than Git
//! when a reference is missing). The caller opens exactly the `.git` folder found here, with an option that never
//! turns to another folder. `gix` then touches only what was looked at here: [`Checked::looked_at`] and the entries of
//! [`Checked::listed`]. A Linux test (`git::traced`) runs lookups under `strace` and fails when it touches anything
//! else inside `.git`. What the checks cannot do: `gix` opens the files again a moment later, so something that swaps
//! a file in between is not caught (that needs a program on this computer that is racing the editor).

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
    /// A repository with shared objects, a moved work tree, links inside `.git`, references kept in another format, or
    /// files where Git keeps none: not supported.
    Config,
    /// More loose objects than are looked at.
    TooLarge,
}

/// What `HEAD` leads to. It is worked out here, from files that were checked, so `gix` is never asked to find a
/// reference: when a reference is not where it should be, `gix` looks for it in other places too (see
/// [`NOT_REFERENCE_FOLDERS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Head {
    /// `HEAD` holds a commit id.
    Detached(gix::ObjectId),
    /// `HEAD` names a branch (the full name of the last reference on the way) that holds this commit id.
    Branch(String, gix::ObjectId),
    /// `HEAD` names a branch that is neither a loose file nor a line in `packed-refs`: it has no commit yet.
    Unborn(String),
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
    /// Where `HEAD` leads.
    pub head: Head,
    /// Every path that was looked at (a part of the path that is not there counts too: it was seen not to be there).
    #[cfg_attr(not(test), allow(dead_code))]
    pub looked_at: Vec<PathBuf>,
    /// The folders whose entries were all looked at: anything directly in them was seen (or seen not to be there).
    #[cfg_attr(not(test), allow(dead_code))]
    pub listed: Vec<PathBuf>,
}

const SMALL: u64 = 64 * 1024;
const CONFIG: u64 = 1024 * 1024;
const PACKED_REFS: u64 = 256 * 1024 * 1024;
/// The longest line of `packed-refs` (an id, a space and a reference name of less than 1024 bytes).
const PACKED_REFS_LINE: u64 = 2048;
/// A `multi-pack-index` (about 40 bytes for each object) bigger than this is not looked at.
const MULTI_PACK_INDEX: u64 = 256 * 1024 * 1024;
/// A folder of packs with more entries than this is not looked at.
const MAX_PACK_ENTRIES: usize = 4096;
/// A repository with more entries than this in `objects` and its loose-object folders is not looked at (Git packs
/// loose objects once there are about 6 700 of them).
pub(crate) const MAX_OBJECT_ENTRIES: usize = 200_000;
/// The memory `gix` may use to read the names in a `multi-pack-index`.
const NAME_ALLOC_LIMIT: usize = 64 * 1024 * 1024;
/// A reference that points to another reference, and so on: more than this is a loop.
const MAX_REF_DEPTH: usize = 6;
/// Folders of `.git` where `gix` 0.91 (`gix-ref`, `store/file/find.rs`) also looks for a reference that is not where it
/// should be: `<name>` under each of them, and `remotes/<name>/HEAD`. A plain repository has none of them (`remotes`
/// was used by Git before 1.5). The program resolves references itself, so `gix` does not look there; refusing a
/// repository that has them is a second line. The list belongs to `gix-ref`'s rules for finding a reference: check
/// it again when `gix` is updated.
pub(crate) const NOT_REFERENCE_FOLDERS: [&str; 3] = ["tags", "heads", "remotes"];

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

/// Tests only: something to call while the guard lists folders.
#[cfg(test)]
pub(crate) type ListingHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Tests only: called with each folder the guard is about to list and with each entry it listed, before it looks at
    /// it, to change the repository at that moment as a `git gc` running alongside can.
    pub(crate) static WHILE_LISTING: std::cell::RefCell<Option<ListingHook>> =
        const { std::cell::RefCell::new(None) };
}

/// See [`WHILE_LISTING`]; nothing outside the tests.
fn while_listing(_path: &Path) {
    #[cfg(test)]
    WHILE_LISTING.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(_path);
        }
    });
}

/// What the checks have seen so far.
struct Guard {
    /// The folder with the `.git`.
    root: PathBuf,
    stamp: Stamp,
    looked_at: Vec<PathBuf>,
    listed: Vec<PathBuf>,
}

impl Guard {
    fn meta(&mut self, path: &Path) -> Result<Option<Metadata>, Reject> {
        self.looked_at.push(path.to_path_buf());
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
        self.looked_at.push(dot_git.clone());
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
        Ok(true)
    }

    /// The checks of a `.git` folder that has a `HEAD` and `objects` and `refs` folders; returns where `HEAD` leads.
    fn check_repository(&mut self, git_dir: &Path) -> Result<Head, Reject> {
        // A linked work tree has these; a plain repository does not.
        for name in ["commondir", "gitdir"] {
            if self.meta(&git_dir.join(name))?.is_some() {
                return Err(Reject::Layout);
            }
        }
        for name in NOT_REFERENCE_FOLDERS {
            if self.meta(&git_dir.join(name))?.is_some() {
                return Err(Reject::Config);
            }
        }
        for name in ["config", "config.worktree"] {
            if let Some(bytes) = self.read(&git_dir.join(name), CONFIG)? {
                if unsupported_config(&bytes)? {
                    return Err(Reject::Config);
                }
            }
        }
        // `gix` looks at the index (a `stat`, which follows a link) when it opens the repository; it is never read.
        // Being looked at through `meta`, a link there is not supported.
        self.meta(&git_dir.join("index"))?;
        let packed = git_dir.join("packed-refs");
        if let Some(m) = self.meta(&packed)? {
            if !m.is_file() || m.len() > PACKED_REFS {
                return Err(Reject::Broken);
            }
        }
        self.stamp.push(stamp_of(&packed));
        let head = self.resolve_head(git_dir)?;
        let objects = git_dir.join("objects");
        // Objects borrowed from another repository: not supported, whatever the line says.
        let alternates = objects.join("info").join("alternates");
        match self.meta(&alternates)? {
            Some(m) if m.is_file() && m.len() == 0 => {}
            Some(_) => return Err(Reject::Config),
            None => {}
        }
        self.check_loose_objects(&objects, MAX_OBJECT_ENTRIES)?;
        self.check_packs(&objects.join("pack"))?;
        Ok(head)
    }

    /// Where `HEAD` leads: a commit id, or the branch it names, followed through loose reference files and
    /// `packed-refs`. A branch that is in neither has no commit yet.
    fn resolve_head(&mut self, git_dir: &Path) -> Result<Head, Reject> {
        let Some(bytes) = self.read(&git_dir.join("HEAD"), SMALL)? else {
            return Err(Reject::Broken); // it was there a moment ago
        };
        let Some(mut name) = symbolic(&bytes)? else {
            return object_id(&bytes).map(Head::Detached);
        };
        for _ in 0..MAX_REF_DEPTH {
            let loose = git_dir.join(&name);
            let content = match self.meta(&loose)? {
                // A folder: there are branches below this name (`name/x`), but not this one as a loose file.
                Some(m) if m.is_dir() => None,
                Some(_) => self.read(&loose, SMALL)?,
                None => {
                    self.stamp.push((loose.clone(), Seen::Meta(None)));
                    None
                }
            };
            let Some(bytes) = content else {
                return Ok(match self.packed_ref(git_dir, &name)? {
                    Some(id) => Head::Branch(name, id),
                    None => Head::Unborn(name),
                });
            };
            match symbolic(&bytes)? {
                Some(next) => name = next,
                None => return object_id(&bytes).map(|id| Head::Branch(name, id)),
            }
        }
        Err(Reject::Broken)
    }

    /// The id `packed-refs` holds for `name`, read line by line from a regular file of a sensible size.
    fn packed_ref(&mut self, git_dir: &Path, name: &str) -> Result<Option<gix::ObjectId>, Reject> {
        use std::io::BufRead;
        let path = git_dir.join("packed-refs");
        if self.meta(&path)?.is_none() {
            return Ok(None);
        }
        let file = open_without_waiting(&path).map_err(|_| Reject::Broken)?;
        let meta = file.metadata().map_err(|_| Reject::Broken)?;
        if !meta.is_file() || meta.len() > PACKED_REFS {
            return Err(Reject::Broken);
        }
        let mut reader = std::io::BufReader::new(file.take(PACKED_REFS));
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = (&mut reader)
                .take(PACKED_REFS_LINE)
                .read_until(b'\n', &mut line)
                .map_err(|_| Reject::Broken)?;
            if n == 0 {
                return Ok(None);
            }
            if line.last() != Some(&b'\n') && n as u64 == PACKED_REFS_LINE {
                return Err(Reject::Broken); // a line that does not end
            }
            let text = line.trim_ascii_end();
            if text.is_empty() || text.starts_with(b"#") || text.starts_with(b"^") {
                continue; // the header, and the commit a tag on the line above points to
            }
            let Some(space) = text.iter().position(|b| *b == b' ') else {
                return Err(Reject::Broken);
            };
            if &text[space + 1..] == name.as_bytes() {
                return object_id(&text[..space]).map(Some);
            }
        }
    }

    /// `objects` and every loose-object folder in it (`00` to `ff`): no entry may be a link, a loose object must be a
    /// regular file, and there must not be more than `cap` entries in all. `gix` reads loose objects that this program
    /// does not ask for (the base of a change in a pack can be one), so all of them are looked at.
    fn check_loose_objects(&mut self, objects: &Path, cap: usize) -> Result<(), Reject> {
        let mut seen = 0usize;
        let mut one_more = || {
            seen += 1;
            if seen > cap {
                Err(Reject::TooLarge)
            } else {
                Ok(())
            }
        };
        while_listing(objects);
        let entries = std::fs::read_dir(objects).map_err(|_| Reject::Broken)?;
        for entry in entries {
            let entry = entry.map_err(|_| Reject::Broken)?;
            while_listing(&entry.path());
            one_more()?;
            let Some(kind) = kind_of(&entry)? else {
                continue; // gone since it was listed
            };
            if kind.is_symlink() {
                return Err(Reject::Config);
            }
            match loose_object_folder(&entry.file_name()) {
                None => continue,
                // `gix` reads `objects/ab/...`; where the file system ignores case that is this folder too. Git never
                // names one in upper case.
                Some(false) => return Err(Reject::Config),
                Some(true) => {}
            }
            if !kind.is_dir() {
                return Err(Reject::Broken);
            }
            let inner_entries = match std::fs::read_dir(entry.path()) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // gone since it was listed
                Err(_) => return Err(Reject::Broken),
            };
            for inner in inner_entries {
                let inner = inner.map_err(|_| Reject::Broken)?;
                while_listing(&inner.path());
                one_more()?;
                let Some(kind) = kind_of(&inner)? else {
                    continue;
                };
                if kind.is_symlink() {
                    return Err(Reject::Config);
                }
                if !kind.is_file() {
                    return Err(Reject::Broken);
                }
            }
            self.listed.push(entry.path());
        }
        self.listed.push(objects.to_path_buf());
        Ok(())
    }

    /// Every entry of the pack folder must be a regular file, and there must not be thousands of them. A
    /// `multi-pack-index` may only name packs of this folder.
    fn check_packs(&mut self, pack_dir: &Path) -> Result<(), Reject> {
        match self.meta(pack_dir)? {
            Some(m) if m.is_dir() => {}
            Some(_) => return Err(Reject::Broken),
            None => return Ok(()),
        }
        while_listing(pack_dir);
        let entries = std::fs::read_dir(pack_dir).map_err(|_| Reject::Broken)?;
        let mut names = std::collections::HashSet::new();
        for (n, entry) in entries.enumerate() {
            if n >= MAX_PACK_ENTRIES {
                return Err(Reject::Broken);
            }
            let entry = entry.map_err(|_| Reject::Broken)?;
            while_listing(&entry.path());
            match self.meta(&entry.path())? {
                Some(m) if m.is_file() => {}
                // Gone since it was listed (a `git gc` or `repack` alongside): it cannot be read either.
                None => continue,
                Some(_) => return Err(Reject::Broken),
            }
            names.insert(entry.file_name());
        }
        self.listed.push(pack_dir.to_path_buf());
        if names.contains(std::ffi::OsStr::new("multi-pack-index")) {
            check_multi_pack_index(&pack_dir.join("multi-pack-index"), &names)?;
        }
        Ok(())
    }
}

/// `gix` takes the names of the packs a `multi-pack-index` lists as they are and joins them to the pack folder, so an
/// absolute name (`/net/...`, `\\server\share\...`) or one with `..` would be opened wherever it points. Each name must
/// be `pack-<id>.idx` and that index and its pack must be in the folder (`names`). The file is read with the parser
/// `gix` uses.
fn check_multi_pack_index(
    path: &Path,
    names: &std::collections::HashSet<std::ffi::OsString>,
) -> Result<(), Reject> {
    let len = std::fs::symlink_metadata(path)
        .map_err(|_| Reject::Broken)?
        .len();
    if len > MULTI_PACK_INDEX {
        return Err(Reject::Config);
    }
    let index = gix::odb::pack::multi_index::File::at(path, Some(NAME_ALLOC_LIMIT))
        .map_err(|_| Reject::Config)?;
    for name in index.index_names() {
        let Some(name) = name.to_str().filter(|n| is_pack_index_name(n)) else {
            return Err(Reject::Config);
        };
        let pack = format!("{}.pack", &name[..name.len() - ".idx".len()]);
        if !names.contains(std::ffi::OsStr::new(name))
            || !names.contains(std::ffi::OsStr::new(&pack))
        {
            return Err(Reject::Config);
        }
    }
    Ok(())
}

/// `pack-` and 40 (SHA-1) or 64 (SHA-256) lower-case hexadecimal digits and `.idx`: a plain file name.
fn is_pack_index_name(name: &str) -> bool {
    let Some(id) = name
        .strip_prefix("pack-")
        .and_then(|n| n.strip_suffix(".idx"))
    else {
        return false;
    };
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether an entry of `objects` is named like a loose-object folder (two hexadecimal digits): `Some(true)` for the
/// lower-case name Git writes and `gix` reads, `Some(false)` for one with an upper-case letter (which a file system
/// that ignores case would give `gix` as the same folder), `None` for anything else.
fn loose_object_folder(name: &std::ffi::OsStr) -> Option<bool> {
    let n = name.to_str()?;
    (n.len() == 2 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| !n.bytes().any(|b| b.is_ascii_uppercase()))
}

/// The type of a listed entry, without following a link; `None` when it is gone since it was listed.
fn kind_of(entry: &std::fs::DirEntry) -> Result<Option<std::fs::FileType>, Reject> {
    match entry.file_type() {
        Ok(kind) => Ok(Some(kind)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Reject::Broken),
    }
}

/// The name a reference file holds (`ref: refs/heads/main`), `None` for anything else (an id). A name that would
/// leave the references is `Broken`.
fn symbolic(bytes: &[u8]) -> Result<Option<String>, Reject> {
    let text = String::from_utf8_lossy(bytes);
    let Some(name) = text.trim().strip_prefix("ref:") else {
        return Ok(None);
    };
    let name = name.trim();
    if !valid_ref_name(name) {
        return Err(Reject::Broken);
    }
    Ok(Some(name.to_owned()))
}

/// The commit id a reference file holds. Anything else (including an id of another hash kind) is `Broken`.
fn object_id(bytes: &[u8]) -> Result<gix::ObjectId, Reject> {
    gix::ObjectId::from_hex(bytes.trim_ascii()).map_err(|_| Reject::Broken)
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

fn parse_config(config: &[u8]) -> Result<gix::config::File, Reject> {
    gix::config::File::from_bytes_no_includes(
        config,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    )
    .map_err(|_| Reject::Broken)
}

/// The values of every `key` in every `[section]` of a configuration file, read with the parser `gix` uses (every way
/// of writing a key, quoting and joining lines). A file that does not parse is `Broken`: `gix` would not open the
/// repository either.
fn config_values(config: &[u8], section: &str, key: &str) -> Result<Vec<String>, Reject> {
    let file = parse_config(config)?;
    let mut out = Vec::new();
    for s in file.sections_by_name(section).into_iter().flatten() {
        for value in s.values(key) {
            out.push(String::from_utf8_lossy(&value).into_owned());
        }
    }
    Ok(out)
}

/// The values of every `core.worktree` of a configuration file.
fn worktree_values(config: &[u8]) -> Result<Vec<String>, Reject> {
    config_values(config, "core", "worktree")
}

/// Whether a configuration file asks for something that is not supported: any `core.worktree` at all (the work tree
/// somewhere else), or references kept in another format than files (`extensions.refStorage`, such as `reftable`).
fn unsupported_config(config: &[u8]) -> Result<bool, Reject> {
    Ok(!worktree_values(config)?.is_empty()
        || config_values(config, "extensions", "refStorage")?
            .iter()
            .any(|v| !v.eq_ignore_ascii_case("files")))
}

/// Finds the repository that a folder belongs to and checks it (see the top of this file). `Ok(None)`: there is none.
pub(crate) fn check(dir: &Path) -> Result<Option<Checked>, Reject> {
    if looks_remote(&dir.to_string_lossy()) {
        return Err(Reject::Refused);
    }
    let mut guard = Guard {
        root: PathBuf::new(),
        stamp: Stamp::new(),
        looked_at: Vec::new(),
        listed: Vec::new(),
    };
    for ancestor in dir.ancestors() {
        if guard.candidate(ancestor)? {
            let git_dir = ancestor.join(".git");
            let head = guard.check_repository(&git_dir)?;
            return Ok(Some(Checked {
                stamp: guard.stamp,
                work_dir: ancestor.to_path_buf(),
                git_dir,
                head,
                looked_at: guard.looked_at,
                listed: guard.listed,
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
    fn references_in_other_formats_are_not_supported() {
        assert!(unsupported_config(
            b"[extensions]
	refStorage = reftable
"
        )
        .unwrap());
        assert!(unsupported_config(
            b"[Extensions]
	REFSTORAGE = \"reftable\"
"
        )
        .unwrap());
        assert!(!unsupported_config(
            b"[extensions]
	refStorage = files
"
        )
        .unwrap());
        assert!(!unsupported_config(
            b"[core]
	bare = false
"
        )
        .unwrap());
        assert!(unsupported_config(
            b"[core]
	worktree = x
"
        )
        .unwrap());
    }

    #[test]
    fn only_plain_pack_names_are_accepted_from_a_multi_pack_index() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        assert!(is_pack_index_name(&format!("pack-{id}.idx")));
        assert!(is_pack_index_name(&format!("pack-{id}{}.idx", &id[..24])));
        for bad in [
            format!("pack-{}.idx", id.to_uppercase()),
            format!("pack-{id}.pack"),
            format!("pack-{}.idx", &id[..39]),
            format!("/net/x/pack-{id}.idx"),
            format!("../pack-{id}.idx"),
            format!(r"\\host\share\pack-{id}.idx"),
            format!("pack-{id}.idx/x"),
            String::new(),
        ] {
            assert!(!is_pack_index_name(&bad), "{bad}");
        }
    }

    #[test]
    fn reference_files_are_read_as_names_or_ids() {
        assert_eq!(
            symbolic(
                b"ref: refs/heads/main
"
            )
            .unwrap()
            .as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(
            symbolic(b"ref:refs/heads/x").unwrap().as_deref(),
            Some("refs/heads/x")
        );
        assert_eq!(
            symbolic(
                b"ref: ../../etc/passwd
"
            )
            .unwrap_err(),
            Reject::Broken
        );
        assert_eq!(
            symbolic(
                b"0123456789abcdef0123456789abcdef01234567
"
            )
            .unwrap(),
            None
        );
        assert!(object_id(
            b"0123456789abcdef0123456789abcdef01234567
"
        )
        .is_ok());
        for bad in [
            &b"zz"[..],
            b"",
            b"0123456789abcdef0123456789abcdef0123456",
            &[b'a'; 64],
        ] {
            assert_eq!(object_id(bad).unwrap_err(), Reject::Broken);
        }
    }

    fn guard() -> Guard {
        Guard {
            root: PathBuf::new(),
            stamp: Stamp::new(),
            looked_at: Vec::new(),
            listed: Vec::new(),
        }
    }

    #[test]
    fn the_loose_objects_are_counted_and_too_many_are_not_looked_at() {
        let d = tempfile::tempdir().unwrap();
        let objects = d.path().join("objects");
        for folder in ["00", "ab", "ff"] {
            std::fs::create_dir_all(objects.join(folder)).unwrap();
            for i in 0..3 {
                std::fs::write(objects.join(folder).join(format!("{i:038}")), b"x").unwrap();
            }
        }
        std::fs::create_dir_all(objects.join("info")).unwrap();
        std::fs::create_dir_all(objects.join("pack")).unwrap();
        // 5 entries in `objects`, 9 in its loose-object folders.
        assert_eq!(guard().check_loose_objects(&objects, 14), Ok(()));
        assert_eq!(
            guard().check_loose_objects(&objects, 13),
            Err(Reject::TooLarge)
        );
        let mut g = guard();
        g.check_loose_objects(&objects, 14).unwrap();
        assert_eq!(g.listed.len(), 4);
        // A folder where a loose-object folder should be is fine only as a folder.
        std::fs::write(objects.join("12"), b"").unwrap();
        assert_eq!(
            guard().check_loose_objects(&objects, 100),
            Err(Reject::Broken)
        );
        std::fs::remove_file(objects.join("12")).unwrap();
        // A folder where a loose object should be.
        std::fs::create_dir(objects.join("ab").join("sub")).unwrap();
        assert_eq!(
            guard().check_loose_objects(&objects, 100),
            Err(Reject::Broken)
        );
    }

    #[test]
    fn a_loose_object_folder_in_upper_case_is_not_supported() {
        // `gix` reads `objects/ab/...`; where the file system ignores case, that is also the folder `AB`.
        for name in ["AB", "aB", "Ab", "0F"] {
            let d = tempfile::tempdir().unwrap();
            let objects = d.path().join("objects");
            std::fs::create_dir_all(objects.join(name)).unwrap();
            std::fs::write(objects.join(name).join("x".repeat(38)), b"x").unwrap();
            assert_eq!(
                guard().check_loose_objects(&objects, 100),
                Err(Reject::Config),
                "{name}"
            );
        }
        // Names that are not two hexadecimal digits are none of Git's (and none `gix` reads).
        let d = tempfile::tempdir().unwrap();
        let objects = d.path().join("objects");
        for name in ["zz", "ABC", "info"] {
            std::fs::create_dir_all(objects.join(name)).unwrap();
        }
        assert_eq!(guard().check_loose_objects(&objects, 100), Ok(()));
    }

    /// Runs `check` on `work` with `hook` called while the guard lists folders.
    fn check_while(
        work: &Path,
        hook: impl FnMut(&Path) + 'static,
    ) -> Result<Option<Checked>, Reject> {
        WHILE_LISTING.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let result = check(work);
        WHILE_LISTING.with(|h| *h.borrow_mut() = None);
        result
    }

    #[test]
    fn entries_that_go_away_while_they_are_listed_are_passed_over() {
        use crate::git::testutil::{commit_all, git, repo_with_commit};
        // A `git gc` or `repack` alongside removes packs and loose objects (and their folders) between the listing and
        // the look at each entry: what is gone cannot be read either.
        for gone in ["a pack file", "a loose object", "a loose-object folder"] {
            let (_r, work) = repo_with_commit();
            git(&work, &["gc", "-q"]);
            std::fs::write(work.join("b.txt"), "b\n").unwrap();
            commit_all(&work, "loose");
            let mut done = false;
            let result = check_while(&work, move |p| {
                let in_pack = p.parent().is_some_and(|d| d.ends_with("pack"));
                let loose_file = p
                    .parent()
                    .is_some_and(|d| d.file_name().is_some_and(|n| n.len() == 2));
                let loose_folder = p.file_name().is_some_and(|n| n.len() == 2);
                let hit = match gone {
                    "a pack file" => in_pack && p.extension().is_some_and(|x| x == "pack"),
                    "a loose object" => loose_file,
                    _ => loose_folder,
                };
                if hit && !done {
                    done = true;
                    let _ = std::fs::remove_dir_all(p).or_else(|_| {
                        let mut perm = std::fs::metadata(p)?.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        std::fs::set_permissions(p, perm)?;
                        std::fs::remove_file(p)
                    });
                }
            });
            assert!(matches!(result, Ok(Some(_))), "{gone}: {:?}", result.err());
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_link_anywhere_among_the_loose_objects_is_not_supported() {
        for place in ["info-link", "ab", "ab/obj"] {
            let d = tempfile::tempdir().unwrap();
            let objects = d.path().join("objects");
            std::fs::create_dir_all(objects.join("ab")).unwrap();
            std::fs::write(objects.join("ab/kept"), b"x").unwrap();
            let link = objects.join(place);
            if place == "ab" {
                std::fs::rename(&link, d.path().join("kept-ab")).unwrap();
                std::os::unix::fs::symlink(d.path().join("kept-ab"), &link).unwrap();
            } else {
                std::os::unix::fs::symlink(objects.join("ab/kept"), &link).unwrap();
            }
            assert_eq!(
                guard().check_loose_objects(&objects, 100),
                Err(Reject::Config),
                "{place}"
            );
        }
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
