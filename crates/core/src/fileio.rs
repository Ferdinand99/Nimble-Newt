//! Reading and writing text files with encoding and line-ending awareness.

use crate::encoding::{self, TextEncoding};
use crate::eol::{self, Eol};
use crate::{Error, Result};
use serde::Serialize;
use std::collections::hash_map::RandomState;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

/// Files above this size are refused for now; chunked viewing of huge files is on the roadmap.
pub const MAX_EDITABLE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedFile {
    pub path: String,
    pub text: String,
    pub encoding: TextEncoding,
    pub eol: Eol,
    pub lossy: bool,
    pub mtime_ms: i64,
    pub size: u64,
    /// What the `.editorconfig` files say about this file; only set when the caller asked for it (see the `open_file` command).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editorconfig: Option<crate::editorconfig::Resolved>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteResult {
    pub mtime_ms: i64,
    /// Some characters could not be represented in the chosen encoding.
    pub lossy: bool,
}

pub fn mtime_ms(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(match m.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    })
}

/// True when the bytes look like a binary file (NUL bytes that do not belong to UTF-16 text).
pub fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    if !sample.contains(&0) {
        return false;
    }
    !matches!(
        encoding::detect_sample(sample),
        TextEncoding::Utf16Le | TextEncoding::Utf16Be
    )
}

/// Refuses files too big to load whole into the editor; they belong in the large-file viewer.
fn check_editable_size(path: &Path, len: u64) -> Result<()> {
    if len > MAX_EDITABLE_BYTES {
        return Err(Error::Msg(format!(
            "{} is too large to edit ({} MB, limit {} MB)",
            path.display(),
            len / 1_048_576,
            MAX_EDITABLE_BYTES / 1_048_576
        )));
    }
    Ok(())
}

/// Metadata of `path` (symbolic links followed), refusing anything but a regular file.
/// A FIFO or device would block or never end when read, so this runs before the file is opened.
pub fn regular_file_metadata(path: &Path) -> Result<std::fs::Metadata> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::Msg(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(meta)
}

/// Reads `path`. `default_eol` is used when the file has no line break at all.
pub fn read(path: &Path, default_eol: Eol) -> Result<OpenedFile> {
    read_with_charset(path, default_eol, None)
}

/// Like [`read`], with the encoding a `.editorconfig` declares for the file. The declared encoding is only taken when
/// it reads the very same text as the detected one (a BOM or no BOM, ASCII text called Latin-1): it can change how the
/// file is written back, never what it says. A declaration that would turn the text into something else is ignored.
pub fn read_with_charset(
    path: &Path,
    default_eol: Eol,
    declared: Option<TextEncoding>,
) -> Result<OpenedFile> {
    let meta = regular_file_metadata(path)?;
    check_editable_size(path, meta.len())?;
    let bytes = std::fs::read(path)?;
    if looks_binary(&bytes) {
        return Err(Error::Msg(format!(
            "{} looks like a binary file",
            path.display()
        )));
    }
    let d = encoding::decode(&bytes);
    let enc = match declared {
        Some(want) if want != d.encoding && !d.lossy => {
            let (text, lossy) = encoding::decode_as(&bytes, want);
            if !lossy && text == d.text {
                want
            } else {
                d.encoding
            }
        }
        _ => d.encoding,
    };
    Ok(OpenedFile {
        path: path.to_string_lossy().into_owned(),
        text: d.text,
        encoding: enc,
        eol: d.eol.unwrap_or(default_eol),
        lossy: d.lossy,
        mtime_ms: mtime_ms(path).unwrap_or(0),
        size: meta.len(),
        editorconfig: None,
    })
}

/// Re-decodes a file with an explicit encoding (the "Reopen with encoding" action).
/// Files above [`MAX_EDITABLE_BYTES`] are refused like in [`read`].
pub fn read_as(path: &Path, enc: TextEncoding, default_eol: Eol) -> Result<OpenedFile> {
    check_editable_size(path, regular_file_metadata(path)?.len())?;
    let bytes = std::fs::read(path)?;
    let (text, lossy) = encoding::decode_as(&bytes, enc);
    Ok(OpenedFile {
        path: path.to_string_lossy().into_owned(),
        eol: eol::detect(&text).unwrap_or(default_eol),
        text,
        encoding: enc,
        lossy,
        mtime_ms: mtime_ms(path).unwrap_or(0),
        size: bytes.len() as u64,
        editorconfig: None,
    })
}

/// Writes `text` (any line endings) to `path` as `enc` with `eol` line breaks.
/// The write goes through a temporary file in the same directory so a crash never truncates the original.
/// Characters the encoding cannot represent are replaced (reported in `WriteResult::lossy`).
pub fn write(path: &Path, text: &str, enc: TextEncoding, eol: Eol) -> Result<WriteResult> {
    write_checked(path, text, enc, eol, None, true)
}

/// Like [`write`], but refuses with [`Error::Conflict`] when the file exists and its modification
/// time is not `expected_mtime_ms` (it changed on disk after the editor read it).
/// `None` skips the check: new files, "Save As" and a confirmed overwrite.
/// Without `allow_lossy`, text the encoding cannot represent is refused with [`Error::Lossy`]
/// before anything is written.
pub fn write_checked(
    path: &Path,
    text: &str,
    enc: TextEncoding,
    eol: Eol,
    expected_mtime_ms: Option<i64>,
    allow_lossy: bool,
) -> Result<WriteResult> {
    if let (Some(expected), Some(actual)) = (expected_mtime_ms, mtime_ms(path)) {
        if expected != actual {
            return Err(Error::Conflict(path.display().to_string()));
        }
    }
    let normalised = eol::convert(text, eol);
    let encoded = encoding::encode(&normalised, enc);
    if encoded.lossy && !allow_lossy {
        return Err(Error::Lossy(enc.label().to_string()));
    }
    write_bytes_atomic(path, &encoded.bytes)?;
    Ok(WriteResult {
        mtime_ms: mtime_ms(path).unwrap_or(0),
        lossy: encoded.lossy,
    })
}

/// Replaces the content of `path` atomically. Symbolic links are followed, so the link itself
/// survives and its target is updated. The temporary file gets a random name and is created
/// exclusively, so a link planted at a guessable name is never written through. When no temporary
/// file can be created next to the target (read-only directory) the file is written in place instead.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic(path, bytes, false)
}

/// Like [`write_bytes_atomic`] for data that only the current user should read (the session store holds the
/// text of unsaved tabs): on Unix the file is created with mode 0600 and keeps it, whatever mode an older
/// version of the file had. On other systems this is the same as [`write_bytes_atomic`]; Windows relies on the
/// access control list the per-user data folder already has.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic(path, bytes, true)
}

/// Makes a folder of ours accessible to the current user only (mode 0700 on Unix; a no-op elsewhere). With
/// `files`, the plain files directly inside it are narrowed to 0600 too, for files an older version created with
/// the default mode.
pub fn restrict_dir_to_user(dir: &Path, files: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        if files {
            for entry in std::fs::read_dir(dir)?.flatten() {
                // Not through links: a link in our own folder must not make us change the mode of its target.
                if entry.file_type().is_ok_and(|t| t.is_file()) {
                    let _ = std::fs::set_permissions(
                        entry.path(),
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (dir, files);
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some((mut file, tmp)) = create_temp(dir, &name, private) else {
        return write_in_place(&target, bytes, private);
    };
    let staged = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(e) = staged {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    // Preserve permissions of an existing target, set on the open handle rather than by path. Private files
    // keep the temporary file's own restrictive mode instead.
    if !private {
        if let Ok(meta) = std::fs::metadata(&target) {
            let _ = file.set_permissions(meta.permissions());
        }
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Creates a new, empty temporary file next to the target under an unpredictable name.
/// `create_new` fails if anything exists at the name, links included, and never follows one.
fn create_temp(dir: &Path, name: &str, private: bool) -> Option<(std::fs::File, PathBuf)> {
    // Keep the whole file name well below the usual 255 byte limit.
    let stem: String = name.chars().take(64).collect();
    for _ in 0..16 {
        let tmp = dir.join(format!(".{stem}.{:016x}.nimble-tmp", random_suffix()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        restrict_options(&mut options, private);
        match options.open(&tmp) {
            Ok(f) => return Some((f, tmp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// 64 random bits: `RandomState` is seeded by the operating system for every instance.
fn random_suffix() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.finish()
}

/// On Unix a private file is created with mode 0600 (the umask can only narrow that further).
fn restrict_options(options: &mut std::fs::OpenOptions, private: bool) {
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = (options, private);
}

fn write_in_place(target: &Path, bytes: &[u8], private: bool) -> Result<()> {
    write_in_place_with(target, bytes, private, set_private_mode)
}

/// Sets mode 0600 on an open file (a no-op where there are no modes).
fn set_private_mode(f: &std::fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = f;
        Ok(())
    }
}

/// Narrowing the mode is best effort here too: the file was already created with mode 0600 where the file system
/// honours that, and a file system that refuses `chmod` (some network or FUSE mounts) must not make a save fail.
fn write_in_place_with(
    target: &Path,
    bytes: &[u8],
    private: bool,
    chmod: impl Fn(&std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    restrict_options(&mut options, private);
    let mut f = options.open(target)?;
    if private {
        if let Err(e) = chmod(&f) {
            eprintln!(
                "nimble-newt: could not restrict access to {}: {e}; continuing",
                target.display()
            );
        }
    }
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_keeps_encoding_and_eol() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        let w = write(&p, "one\ntwo\n", TextEncoding::Utf16Le, Eol::Crlf).unwrap();
        assert!(!w.lossy);
        let o = read(&p, Eol::Lf).unwrap();
        assert_eq!(o.text, "one\r\ntwo\r\n");
        assert_eq!(o.encoding, TextEncoding::Utf16Le);
        assert_eq!(o.eol, Eol::Crlf);
        assert!(o.mtime_ms > 0);
    }

    fn read_declared(bytes: &[u8], declared: TextEncoding) -> OpenedFile {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, bytes).unwrap();
        read_with_charset(&p, Eol::Lf, Some(declared)).unwrap()
    }

    #[test]
    fn a_declared_charset_that_reads_the_same_text_is_taken() {
        // BOM or no BOM: the text is the same, only the way it is written back changes.
        let with_bom = read_declared(b"\xEF\xBB\xBFhi\n", TextEncoding::Utf8);
        assert_eq!(with_bom.encoding, TextEncoding::Utf8);
        assert_eq!(with_bom.text, "hi\n");
        let without = read_declared(b"hi\n", TextEncoding::Utf8Bom);
        assert_eq!(without.encoding, TextEncoding::Utf8Bom);
        assert_eq!(without.text, "hi\n");
        // ASCII text can be called Latin-1.
        let ascii = read_declared(b"plain\n", TextEncoding::Windows1252);
        assert_eq!(ascii.encoding, TextEncoding::Windows1252);
        // An empty file takes whatever is declared.
        assert_eq!(
            read_declared(b"", TextEncoding::Utf16Le).encoding,
            TextEncoding::Utf16Le
        );
    }

    #[test]
    fn a_declared_charset_that_would_change_the_text_is_ignored() {
        let utf8 = "caf\u{e9} \u{263a}\n".as_bytes();
        let o = read_declared(utf8, TextEncoding::Windows1252);
        assert_eq!(o.encoding, TextEncoding::Utf8);
        assert_eq!(o.text, "caf\u{e9} \u{263a}\n");
        let o = read_declared(utf8, TextEncoding::Utf16Be);
        assert_eq!(o.encoding, TextEncoding::Utf8);
        assert_eq!(o.text, "caf\u{e9} \u{263a}\n");
        // A Latin-1 file declared as UTF-8: the bytes are not UTF-8, so the text would be damaged.
        let o = read_declared(b"caf\xE9\n", TextEncoding::Utf8);
        assert_eq!(o.encoding, TextEncoding::Windows1252);
        assert_eq!(o.text, "caf\u{e9}\n");
        assert!(!o.lossy);
    }

    #[test]
    fn reading_without_a_declaration_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, b"\xEF\xBB\xBFhi").unwrap();
        let o = read(&p, Eol::Lf).unwrap();
        assert_eq!(o.encoding, TextEncoding::Utf8Bom);
        assert!(o.editorconfig.is_none());
    }

    #[test]
    fn single_line_uses_default_eol() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "just one line").unwrap();
        assert_eq!(read(&p, Eol::Crlf).unwrap().eol, Eol::Crlf);
    }

    #[test]
    fn binary_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.bin");
        std::fs::write(&p, [0x7f, b'E', b'L', b'F', 0, 1, 2, 0, 0, 0, 9]).unwrap();
        assert!(read(&p, Eol::Lf).is_err());
    }

    #[test]
    fn reopen_with_other_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, b"caf\xE9").unwrap();
        assert_eq!(
            read_as(&p, TextEncoding::Windows1252, Eol::Lf)
                .unwrap()
                .text,
            "café"
        );
        assert!(read_as(&p, TextEncoding::Utf8, Eol::Lf).unwrap().lossy);
    }

    #[test]
    fn atomic_write_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        write(&p, "x", TextEncoding::Utf8, Eol::Lf).unwrap();
        write(&p, "y", TextEncoding::Utf8, Eol::Lf).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "y");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn stale_mtime_is_rejected_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        let first = write(&p, "mine", TextEncoding::Utf8, Eol::Lf).unwrap();
        std::fs::write(&p, "theirs").unwrap();
        let filetime_bump = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(filetime_bump)
            .unwrap();
        let err = write_checked(
            &p,
            "overwrite",
            TextEncoding::Utf8,
            Eol::Lf,
            Some(first.mtime_ms),
            false,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Conflict(_)));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "theirs");
        // A confirmed overwrite (no expectation) goes through.
        write_checked(&p, "overwrite", TextEncoding::Utf8, Eol::Lf, None, false).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "overwrite");
    }

    #[test]
    fn matching_mtime_and_new_files_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        // New file: nothing on disk to conflict with, even with an expectation.
        let w = write_checked(&p, "one", TextEncoding::Utf8, Eol::Lf, Some(123), false).unwrap();
        write_checked(
            &p,
            "two",
            TextEncoding::Utf8,
            Eol::Lf,
            Some(w.mtime_ms),
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_kept_and_target_updated() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        let link_dir = dir.path().join("links");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();
        let target = real_dir.join("data.txt");
        std::fs::write(&target, "old").unwrap();
        let link = link_dir.join("data-link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write(&link, "new", TextEncoding::Utf8, Eol::Lf).unwrap();
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        // No temporary file is left in either directory.
        assert_eq!(std::fs::read_dir(&real_dir).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&link_dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directory_falls_back_to_writing_in_place() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ro");
        std::fs::create_dir(&sub).unwrap();
        let p = sub.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = write(&p, "new", TextEncoding::Utf8, Eol::Lf);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        r.unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 1);
    }

    #[test]
    fn in_place_write_replaces_content() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "a much longer old content").unwrap();
        write_in_place(&p, b"new", false).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
    }

    #[test]
    fn lossy_write_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        assert!(
            write(&p, "日本", TextEncoding::Windows1252, Eol::Lf)
                .unwrap()
                .lossy
        );
    }

    #[test]
    fn unrepresentable_characters_are_refused_unless_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, b"old").unwrap();
        let enc = TextEncoding::Windows1252;
        let err = write_checked(&p, "日本", enc, Eol::Lf, None, false).unwrap_err();
        assert!(matches!(&err, Error::Lossy(l) if l == "Windows-1252"));
        assert_eq!(std::fs::read(&p).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let w = write_checked(&p, "日本", enc, Eol::Lf, None, true).unwrap();
        assert!(w.lossy);
        assert_ne!(std::fs::read(&p).unwrap(), b"old");
        // Representable text is fine either way.
        assert!(
            !write_checked(&p, "café", enc, Eol::Lf, None, false)
                .unwrap()
                .lossy
        );
    }

    #[test]
    fn unicode_encodings_never_refuse() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        for enc in [
            TextEncoding::Utf8,
            TextEncoding::Utf8Bom,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
        ] {
            let w = write_checked(&p, "日本 😀 æ", enc, Eol::Lf, None, false).unwrap();
            assert!(!w.lossy);
            assert_eq!(read(&p, Eol::Lf).unwrap().text, "日本 😀 æ");
        }
    }

    #[test]
    fn reopening_a_huge_file_with_an_encoding_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("big.log");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(MAX_EDITABLE_BYTES + 1).unwrap(); // sparse: no real disk use
        drop(f);
        let err = read_as(&p, TextEncoding::Utf8, Eol::Lf).unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
        assert!(read(&p, Eol::Lf).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn planted_links_are_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "precious").unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "old").unwrap();
        // The old predictable temp name and a few other guessable ones.
        for name in [".a.txt.nimble-tmp", ".a.txt.tmp", "a.txt.nimble-tmp"] {
            std::os::unix::fs::symlink(&victim, dir.path().join(name)).unwrap();
        }
        write(&p, "new", TextEncoding::Utf8, Eol::Lf).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        // The planted links are untouched and no temp file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 5);
    }

    #[test]
    fn temp_names_are_unpredictable_and_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let (_f1, a) = create_temp(dir.path(), "a.txt", false).unwrap();
        let (_f2, b) = create_temp(dir.path(), "a.txt", false).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, dir.path().join(".a.txt.nimble-tmp"));
    }

    #[cfg(unix)]
    #[test]
    fn permissions_of_the_target_are_preserved() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("script.sh");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o750)).unwrap();
        write(&p, "new", TextEncoding::Utf8, Eol::Lf).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_0600_whatever_the_old_file_or_the_umask_was() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("secret.txt");
        write_private_atomic(&p, b"one").unwrap();
        assert_eq!(mode(&p), 0o600);
        // An older, world-readable file is narrowed by the next write (the plain writer would keep 0644).
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private_atomic(&p, b"two").unwrap();
        assert_eq!(mode(&p), 0o600);
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        let plain = dir.path().join("plain.txt");
        std::fs::write(&plain, "x").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_bytes_atomic(&plain, b"y").unwrap();
        assert_eq!(mode(&plain), 0o644);
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_refused_chmod_does_not_fail_the_fallback_save() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "old").unwrap();
        let refuse = |_: &std::fs::File| -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        write_in_place_with(&p, b"new", true, refuse).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        // The chmod is not even tried for a plain write.
        write_in_place_with(&p, b"plain", false, |_| panic!("not private")).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"plain");
    }

    #[cfg(unix)]
    #[test]
    fn private_write_in_a_read_only_folder_is_private_too() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ro");
        std::fs::create_dir(&sub).unwrap();
        let p = sub.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = write_private_atomic(&p, b"new");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        r.unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(unix)]
    #[test]
    fn restricting_a_folder_does_not_follow_links() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, "x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        let inside = dir.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        std::os::unix::fs::symlink(&outside, inside.join("link")).unwrap();
        std::fs::write(inside.join("file"), "y").unwrap();
        restrict_dir_to_user(&inside, true).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&inside), 0o700);
        assert_eq!(mode(&inside.join("file")), 0o600);
        assert_eq!(mode(&outside), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn fifos_are_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&p)
            .status()
            .unwrap()
            .success());
        let err = read(&p, Eol::Lf).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err}");
        assert!(read_as(&p, TextEncoding::Utf8, Eol::Lf).is_err());
    }

    #[test]
    fn directories_are_not_read_as_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path(), Eol::Lf).is_err());
    }
}
