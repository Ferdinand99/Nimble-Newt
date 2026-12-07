//! What a save needs from the operating system beyond the standard library: free space on a drive, replacing a file
//! that is open, flushing a folder, and the identity of a file.
//!
//! - Linux and macOS: `rename(2)` replaces the target atomically, also while the app has the old file open (it keeps
//!   reading the old one until it lets go). The folder is flushed with `fsync` on the folder (macOS: `F_FULLFSYNC`, as
//!   `File::sync_all` does there).
//! - Windows: a file that is open (the viewer keeps the original open) cannot be replaced with `MoveFileEx`. The
//!   temporary file is renamed over it by handle with POSIX semantics (`FileRenameInfoEx` with
//!   `FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS`, NTFS on Windows 10 1709 and later), which is
//!   atomic and leaves the open handle on the old file. A file system without it (FAT, some network shares) gets
//!   `MoveFileEx` with `MOVEFILE_WRITE_THROUGH`; replacing the open original fails there, and the user is asked to save
//!   under another name. The folder is flushed with `FlushFileBuffers` on a folder handle, where the system allows it.

use std::fs::{File, Metadata};
use std::io;
use std::path::Path;

/// Bytes free for the current user on the drive that holds `dir`; `None` when that cannot be told.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
pub(super) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: an all-zero `statvfs` is a valid value of the plain C struct.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `st` a writable `statvfs`; neither outlives the call.
    let r = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    (r == 0).then(|| (st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(unix)]
pub(super) fn replace(tmp: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(tmp, target)
}

#[cfg(unix)]
pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(unix)]
pub(super) fn file_id(_f: &File, meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(unix)]
pub(super) fn is_busy(_e: &io::Error) -> bool {
    false
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetFileInformationByHandle, MoveFileExW, SetFileInformationByHandle,
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH,
    };

    const DELETE: u32 = 0x0001_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    /// `FILE_INFO_BY_HANDLE_CLASS::FileRenameInfoEx`.
    const FILE_RENAME_INFO_EX: i32 = 22;
    const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x2;
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const ERROR_INVALID_PARAMETER: i32 = 87;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn free_space(dir: &Path) -> Option<u64> {
        let w = wide(dir);
        let mut free = 0u64;
        // SAFETY: `w` is NUL-terminated; the out pointer is a writable u64, the others may be null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }

    /// `FILE_RENAME_INFO` with the flags of `FileRenameInfoEx`, followed by the target name.
    #[repr(C)]
    struct RenameInfo {
        flags: u32,
        root: *mut c_void,
        name_len: u32,
        name: [u16; 1],
    }

    fn rename_posix(tmp: &Path, target: &Path) -> io::Result<()> {
        let f = OpenOptions::new()
            .access_mode(DELETE | SYNCHRONIZE)
            .share_mode(SHARE_ALL)
            .open(tmp)?;
        let name: Vec<u16> = target.as_os_str().encode_wide().collect();
        let header = std::mem::offset_of!(RenameInfo, name);
        let bytes = header + (name.len() + 1) * 2;
        // u64 words keep the buffer aligned for the pointer in it.
        let mut buf = vec![0u64; bytes.div_ceil(8)];
        let info = buf.as_mut_ptr().cast::<RenameInfo>();
        // SAFETY: `buf` is zeroed, aligned for `RenameInfo` and large enough for the header plus the name and a NUL; the
        // writes stay inside it. The handle stays open for the call.
        let ok = unsafe {
            (*info).flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
            (*info).root = std::ptr::null_mut();
            (*info).name_len = (name.len() * 2) as u32;
            let dst = info.cast::<u8>().add(header).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), dst, name.len());
            SetFileInformationByHandle(
                f.as_raw_handle() as _,
                FILE_RENAME_INFO_EX as _,
                info.cast::<c_void>(),
                bytes as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn replace(tmp: &Path, target: &Path) -> io::Result<()> {
        match rename_posix(tmp, target) {
            Ok(()) => Ok(()),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
                ) =>
            {
                let (a, b) = (wide(tmp), wide(target));
                // SAFETY: both names are NUL-terminated wide strings that outlive the call.
                let ok = unsafe {
                    MoveFileExW(
                        a.as_ptr(),
                        b.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn is_busy(e: &io::Error) -> bool {
        matches!(
            e.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        )
    }

    pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
        OpenOptions::new()
            .write(true)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)?
            .sync_all()
    }

    pub(super) fn file_id(f: &File) -> Option<(u64, u64)> {
        // SAFETY: an all-zero `BY_HANDLE_FILE_INFORMATION` is a valid value of the plain C struct.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for the call and `info` is writable.
        let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
        (ok != 0).then(|| {
            (
                u64::from(info.dwVolumeSerialNumber),
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            )
        })
    }
}

#[cfg(windows)]
pub(super) fn free_space(dir: &Path) -> Option<u64> {
    win::free_space(dir)
}

#[cfg(windows)]
pub(super) fn replace(tmp: &Path, target: &Path) -> io::Result<()> {
    win::replace(tmp, target)
}

/// The save failed because the file is open somewhere (only on Windows).
#[cfg(windows)]
pub(super) fn is_busy(e: &io::Error) -> bool {
    win::is_busy(e)
}

/// Best effort: some systems and file systems cannot flush a folder.
#[cfg(windows)]
pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    win::sync_dir(dir)
}

#[cfg(windows)]
pub(super) fn file_id(f: &File, _meta: &Metadata) -> Option<(u64, u64)> {
    win::file_id(f)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn free_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(not(any(unix, windows)))]
pub(super) fn replace(tmp: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(tmp, target)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub(super) fn file_id(_f: &File, _meta: &Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(not(any(unix, windows)))]
pub(super) fn is_busy(_e: &io::Error) -> bool {
    false
}

/// The target has the read-only attribute (Windows): replacing it would fail with "access denied", which would read like
/// the file being open elsewhere. On Unix a read-only file is replaced like any other (its folder decides), as the
/// editor's normal save does.
#[cfg(windows)]
pub(super) fn is_read_only(target: &Path) -> bool {
    std::fs::metadata(target).is_ok_and(|m| m.permissions().readonly())
}

#[cfg(not(windows))]
pub(super) fn is_read_only(_target: &Path) -> bool {
    false
}
