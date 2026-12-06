//! EditorConfig support: finds the `.editorconfig` files that apply to a file and turns them into plain settings.
//!
//! The files are only ever read, never created or changed. The search goes up from the folder of the file to the
//! first file with `root = true` (or to the top of the drive). A file that cannot be used is ignored and reported in
//! [`Resolved::warnings`]; nothing here panics or fails because of a bad `.editorconfig`.
//!
//! Which properties are used, and where, is decided by the editor: `indent_style`, `indent_size`, `tab_width`,
//! `end_of_line` and `charset` when the file is opened, `trim_trailing_whitespace` and `insert_final_newline` when it
//! is saved.

use crate::encoding::TextEncoding;
use crate::eol::Eol;
use ec4rs::property as prop;
use ec4rs::{ConfigParser, ParseError, Properties, PropertiesSource, PropertyKey, PropertyValue};
use serde::Serialize;
use std::fs::File;
use std::io::{BufReader, Read, Take};
use std::path::{Path, PathBuf};

/// The editor never needs a configuration file bigger than this; a larger one is ignored (a runaway or hostile file).
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The sizes the editor can show; anything else is ignored with a warning.
const SIZE_RANGE: std::ops::RangeInclusive<usize> = 1..=16;
const FILE_NAME: &str = ".editorconfig";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IndentStyle {
    Tab,
    Space,
}

/// What the `.editorconfig` files say about one file. `None` means "not set": the editor keeps its own choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    pub indent_style: Option<IndentStyle>,
    /// The width of one indent step in columns; for tabs, the width a tab is shown with.
    pub indent_size: Option<usize>,
    pub eol: Option<Eol>,
    pub charset: Option<TextEncoding>,
    pub trim_trailing_whitespace: Option<bool>,
    pub insert_final_newline: Option<bool>,
    /// The `.editorconfig` files that were read and used, nearest first.
    pub files: Vec<String>,
    /// Why a file, or a value in it, was ignored.
    pub warnings: Vec<String>,
}

impl Resolved {
    /// True when at least one property applies to the file.
    pub fn is_active(&self) -> bool {
        self.indent_style.is_some()
            || self.indent_size.is_some()
            || self.eol.is_some()
            || self.charset.is_some()
            || self.trim_trailing_whitespace.is_some()
            || self.insert_final_newline.is_some()
    }
}

/// Finds and merges the `.editorconfig` files for `path`. Never fails: problems end up in `warnings`.
pub fn resolve(path: &Path) -> Resolved {
    let mut out = Resolved::default();
    let target = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());

    // Nearest first while walking up; applied farthest first so that nearer files win.
    let mut found: Vec<Found> = Vec::new();
    for dir in target.ancestors().skip(1) {
        let candidate = dir.join(FILE_NAME);
        match usable(&candidate) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(w) => {
                out.warnings.push(w);
                continue;
            }
        }
        match open_config(&candidate) {
            Ok(file) => {
                let root = file.parser.is_root;
                found.push(file);
                if root {
                    break;
                }
            }
            Err(w) => out.warnings.push(w),
        }
    }

    let mut props = Properties::new();
    let mut used = Vec::new();
    for mut file in found.into_iter().rev() {
        // Apply to a copy: a file with an error halfway is ignored as a whole, not half used.
        let mut next = props.clone();
        // A section's pattern is matched against the path of the file relative to the folder of its `.editorconfig`.
        let relative = file
            .path
            .parent()
            .and_then(|dir| target.strip_prefix(dir).ok())
            .unwrap_or(&target)
            .to_path_buf();
        match (&mut file.parser).apply_to(&mut next, &relative) {
            Ok(()) => {
                props = next;
                used.push(file.path.to_string_lossy().into_owned());
            }
            Err(ec4rs::Error::Parse(e)) => {
                out.warnings
                    .push(describe(&file.path, Some(file.parser.line_no()), &e));
            }
            Err(e) => out.warnings.push(format!("{}: {e}", file.path.display())),
        }
    }
    used.reverse();
    out.files = used;

    warn_about_unusable_values(&props, &mut out);
    props.use_fallbacks();
    read_properties(&props, &mut out);
    out
}

/// An open `.editorconfig` with its preamble read. The reader stops after [`MAX_CONFIG_BYTES`], whatever the file does
/// after it was checked.
struct Found {
    path: PathBuf,
    parser: ConfigParser<BufReader<Take<File>>>,
}

/// Opens one config file and checks the handle that was opened, not the name: the type and size are the ones of the
/// file that is read, even if the name was swapped after [`usable`] looked at it.
fn open_config(path: &Path) -> Result<Found, String> {
    let file = open_without_waiting(path)
        .map_err(|e| format!("{}: cannot be read ({e})", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: cannot be read ({e})", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{}: ignored, it is not a regular file",
            path.display()
        ));
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{}: ignored, the file is larger than {} KB",
            path.display(),
            MAX_CONFIG_BYTES / 1024
        ));
    }
    let reader = file.take(MAX_CONFIG_BYTES);
    match ConfigParser::new_buffered_with_path(reader, Some(path)) {
        Ok(parser) => Ok(Found {
            path: path.to_path_buf(),
            parser,
        }),
        Err(e) => Err(describe(path, None, &e)),
    }
}

/// Opens for reading without waiting for anything: on Unix, opening a pipe that nobody writes to would block until a
/// writer shows up (the call would never return if a pipe was swapped in for the file after it was looked at). The
/// handle then tells what it is, and anything that is not a regular file is refused by the caller.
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

/// `Ok(true)` when the candidate is a regular file of a sensible size, `Ok(false)` when there is no file, and a
/// warning when there is something that must not be read (a folder, a pipe, a huge file).
fn usable(candidate: &Path) -> Result<bool, String> {
    match std::fs::metadata(candidate) {
        Ok(m) if m.is_file() && m.len() <= MAX_CONFIG_BYTES => Ok(true),
        Ok(m) if m.is_file() => Err(format!(
            "{}: ignored, the file is larger than {} KB",
            candidate.display(),
            MAX_CONFIG_BYTES / 1024
        )),
        Ok(_) => Err(format!(
            "{}: ignored, it is not a regular file",
            candidate.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: cannot be read ({e})", candidate.display())),
    }
}

fn describe(path: &Path, line: Option<usize>, e: &ParseError) -> String {
    let what = match e {
        ParseError::Io(io) => format!("cannot be read ({io})"),
        ParseError::InvalidLine => "has a line that is not valid".to_owned(),
        ParseError::EmptyCharClass => "has an empty character class in a section name".to_owned(),
        ParseError::Eof => "ended unexpectedly".to_owned(),
    };
    match line {
        Some(n) => format!("{}:{n}: ignored, the file {what}", path.display()),
        None => format!("{}: ignored, the file {what}", path.display()),
    }
}

/// A known property with a value that cannot be used is dropped by the parser. Says so, once per property, so that a
/// setting that does not apply is not a mystery. Looked at before the fallbacks copy a value from one size to the other.
fn warn_about_unusable_values(props: &Properties, out: &mut Resolved) {
    fn check<K: PropertyKey + PropertyValue>(props: &Properties, name: &str, out: &mut Resolved) {
        let raw = props.get_raw::<K>().filter_unset();
        let Some(value) = raw.into_option() else {
            return;
        };
        if raw.parse::<K>().is_ok() {
            return;
        }
        let hint = if value.contains('#') || value.contains(';') {
            " (a comment after a value is part of the value in EditorConfig, put it on a line of its own)"
        } else {
            ""
        };
        out.warnings.push(format!(
            "{name} = {value} is ignored, it is not a valid value{hint}"
        ));
    }
    check::<prop::IndentStyle>(props, "indent_style", out);
    check::<prop::IndentSize>(props, "indent_size", out);
    check::<prop::TabWidth>(props, "tab_width", out);
    check::<prop::EndOfLine>(props, "end_of_line", out);
    check::<prop::Charset>(props, "charset", out);
    check::<prop::TrimTrailingWs>(props, "trim_trailing_whitespace", out);
    check::<prop::FinalNewline>(props, "insert_final_newline", out);
}

fn read_properties(props: &Properties, out: &mut Resolved) {
    let style = props.get::<prop::IndentStyle>().ok();
    let tab_width = size(
        props
            .get::<prop::TabWidth>()
            .ok()
            .map(|prop::TabWidth::Value(n)| n),
        out,
    );
    let indent_size = match props.get::<prop::IndentSize>() {
        Ok(prop::IndentSize::Value(n)) => size(Some(n), out),
        // `indent_size = tab` means "as wide as a tab".
        Ok(prop::IndentSize::UseTabWidth) => tab_width,
        Err(_) => None,
    };
    out.indent_style = style.map(|s| match s {
        prop::IndentStyle::Tabs => IndentStyle::Tab,
        prop::IndentStyle::Spaces => IndentStyle::Space,
    });
    out.indent_size = match style {
        // Tabs are shown as `tab_width` wide; without it the indent size is the best guess.
        Some(prop::IndentStyle::Tabs) => tab_width.or(indent_size),
        _ => indent_size,
    };
    out.eol = props.get::<prop::EndOfLine>().ok().map(|e| match e {
        prop::EndOfLine::Lf => Eol::Lf,
        prop::EndOfLine::CrLf => Eol::Crlf,
        prop::EndOfLine::Cr => Eol::Cr,
    });
    out.charset = props.get::<prop::Charset>().ok().map(|c| match c {
        prop::Charset::Utf8 => TextEncoding::Utf8,
        prop::Charset::Utf8Bom => TextEncoding::Utf8Bom,
        prop::Charset::Utf16Le => TextEncoding::Utf16Le,
        prop::Charset::Utf16Be => TextEncoding::Utf16Be,
        prop::Charset::Latin1 => TextEncoding::Latin1,
    });
    out.trim_trailing_whitespace = props
        .get::<prop::TrimTrailingWs>()
        .ok()
        .map(|prop::TrimTrailingWs::Value(b)| b);
    out.insert_final_newline = props
        .get::<prop::FinalNewline>()
        .ok()
        .map(|prop::FinalNewline::Value(b)| b);
}

/// Keeps a size the editor can show; reports and drops anything else.
/// (`indent_size` and `tab_width` fall back to each other, so the same bad number can show up twice: one warning.)
fn size(value: Option<usize>, out: &mut Resolved) -> Option<usize> {
    let n = value?;
    if SIZE_RANGE.contains(&n) {
        return Some(n);
    }
    let warning = format!(
        "a size of {n} is ignored, the editor supports {} to {}",
        SIZE_RANGE.start(),
        SIZE_RANGE.end()
    );
    if !out.warnings.contains(&warning) {
        out.warnings.push(warning);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn no_config_means_nothing_is_set() {
        let d = tmp();
        // A root file at the top of the temporary folder keeps any `.editorconfig` further up out of the test.
        write(d.path(), ".editorconfig", "root = true\n");
        let r = resolve(&write(d.path(), "a.txt", "x"));
        assert!(!r.is_active());
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn a_missing_file_still_resolves() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_size = 3\n",
        );
        let r = resolve(&d.path().join("deep/er/not-yet.txt"));
        assert_eq!(r.indent_size, Some(3));
    }

    #[test]
    fn merges_over_several_levels_and_nearer_files_win() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ninsert_final_newline = true\n",
        );
        write(
            d.path(),
            "a/.editorconfig",
            "[*.py]\nindent_size = 2\ntrim_trailing_whitespace = true\n",
        );
        write(
            d.path(),
            "a/b/.editorconfig",
            "[*.py]\nend_of_line = crlf\n",
        );
        let deep = resolve(&d.path().join("a/b/x.py"));
        assert_eq!(deep.indent_style, Some(IndentStyle::Space));
        assert_eq!(deep.indent_size, Some(2));
        assert_eq!(deep.eol, Some(Eol::Crlf));
        assert_eq!(deep.trim_trailing_whitespace, Some(true));
        assert_eq!(deep.insert_final_newline, Some(true));
        assert_eq!(deep.files.len(), 3);
        assert!(deep.files[0].replace('\\', "/").contains("a/b/"));
        // Another extension in the same folder only gets the top file and the inner `*.py` sections do not apply.
        let other = resolve(&d.path().join("a/b/x.txt"));
        assert_eq!(other.indent_size, Some(4));
        assert_eq!(other.eol, Some(Eol::Lf));
        assert_eq!(other.trim_trailing_whitespace, None);
        // Across the second level only.
        let mid = resolve(&d.path().join("a/y.py"));
        assert_eq!(mid.indent_size, Some(2));
        assert_eq!(mid.eol, Some(Eol::Lf));
    }

    #[test]
    fn root_true_stops_the_search() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_style = tab\ntrim_trailing_whitespace = true\n",
        );
        write(
            d.path(),
            "sub/.editorconfig",
            "root = true\n[*]\nindent_style = space\nindent_size = 2\n",
        );
        let r = resolve(&d.path().join("sub/f.txt"));
        assert_eq!(r.indent_style, Some(IndentStyle::Space));
        assert_eq!(r.trim_trailing_whitespace, None);
        assert_eq!(r.files.len(), 1);
    }

    #[test]
    fn without_root_the_parent_files_are_used_too() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\ncharset = utf-8-bom\n",
        );
        write(d.path(), "sub/.editorconfig", "[*]\nindent_size = 2\n");
        let r = resolve(&d.path().join("sub/f.txt"));
        assert_eq!(r.charset, Some(TextEncoding::Utf8Bom));
        assert_eq!(r.indent_size, Some(2));
    }

    #[test]
    fn glob_patterns() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n\
             [*.{js,ts}]\nindent_size = 2\n\
             [Makefile]\nindent_style = tab\n\
             [lib/**.rs]\nindent_size = 3\n\
             [src/*.c]\nindent_size = 5\n\
             [{a,b}.cfg]\nindent_size = 7\n\
             [file[0-9].dat]\nindent_size = 9\n\
             [*.md]\ntrim_trailing_whitespace = false\n",
        );
        let size = |p: &str| resolve(&d.path().join(p)).indent_size;
        assert_eq!(size("x.js"), Some(2));
        assert_eq!(size("deep/dir/x.ts"), Some(2));
        assert_eq!(size("x.rs"), None);
        assert_eq!(
            resolve(&d.path().join("Makefile")).indent_style,
            Some(IndentStyle::Tab)
        );
        assert_eq!(
            resolve(&d.path().join("sub/Makefile")).indent_style,
            Some(IndentStyle::Tab)
        );
        assert_eq!(size("lib/a/b/c.rs"), Some(3));
        assert_eq!(size("other/c.rs"), None);
        // A slash makes the pattern relative to the folder of the `.editorconfig`; `*` does not cross folders.
        assert_eq!(size("src/m.c"), Some(5));
        assert_eq!(size("src/deeper/m.c"), None);
        assert_eq!(size("b.cfg"), Some(7));
        assert_eq!(size("c.cfg"), None);
        assert_eq!(size("file4.dat"), Some(9));
        assert_eq!(size("filex.dat"), None);
        assert_eq!(
            resolve(&d.path().join("n.md")).trim_trailing_whitespace,
            Some(false)
        );
    }

    #[test]
    fn values_are_case_insensitive_and_unset_clears_a_value() {
        let d = tmp();
        write(d.path(), ".editorconfig", "root = true\n[*]\nINDENT_STYLE = TAB\nEnd_Of_Line = CRLF\nCharset = UTF-8\ninsert_final_newline = TRUE\n");
        write(
            d.path(),
            "s/.editorconfig",
            "[*]\nindent_style = unset\nend_of_line = UNSET\n",
        );
        let top = resolve(&d.path().join("f.txt"));
        assert_eq!(top.indent_style, Some(IndentStyle::Tab));
        assert_eq!(top.eol, Some(Eol::Crlf));
        assert_eq!(top.charset, Some(TextEncoding::Utf8));
        assert_eq!(top.insert_final_newline, Some(true));
        let s = resolve(&d.path().join("s/f.txt"));
        assert_eq!(s.indent_style, None);
        assert_eq!(s.eol, None);
        assert_eq!(s.charset, Some(TextEncoding::Utf8));
    }

    #[test]
    fn tab_and_indent_sizes() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n\
             [a.*]\nindent_style = tab\n\
             [b.*]\nindent_style = tab\ntab_width = 8\n\
             [c.*]\nindent_style = tab\nindent_size = 4\ntab_width = 8\n\
             [d.*]\nindent_style = space\nindent_size = tab\ntab_width = 6\n\
             [e.*]\ntab_width = 3\n\
             [f.*]\nindent_style = space\nindent_size = 2\ntab_width = 8\n",
        );
        let r = |p: &str| {
            let r = resolve(&d.path().join(p));
            (r.indent_style, r.indent_size)
        };
        assert_eq!(r("a.x"), (Some(IndentStyle::Tab), None));
        assert_eq!(r("b.x"), (Some(IndentStyle::Tab), Some(8)));
        assert_eq!(r("c.x"), (Some(IndentStyle::Tab), Some(8)));
        assert_eq!(r("d.x"), (Some(IndentStyle::Space), Some(6)));
        assert_eq!(r("e.x"), (None, Some(3)));
        assert_eq!(r("f.x"), (Some(IndentStyle::Space), Some(2)));
    }

    #[test]
    fn sizes_the_editor_cannot_show_are_ignored_with_a_warning() {
        let d = tmp();
        write(d.path(), ".editorconfig", "root = true\n[*]\nindent_style = space\nindent_size = 0\n[b.*]\nindent_size = 99\n[c.*]\nindent_size = lots\n");
        let a = resolve(&d.path().join("a.x"));
        assert_eq!(a.indent_style, Some(IndentStyle::Space));
        assert_eq!(a.indent_size, None);
        assert_eq!(a.warnings.len(), 1, "{:?}", a.warnings);
        assert_eq!(resolve(&d.path().join("b.x")).indent_size, None);
        // A word that is not a number is just not a value.
        assert_eq!(resolve(&d.path().join("c.x")).indent_size, None);
    }

    #[test]
    fn charset_values() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[a.*]\ncharset = latin1\n[b.*]\ncharset = utf-16le\n[c.*]\ncharset = utf-16be\n[d.*]\ncharset = nonsense\n",
        );
        let c = |p: &str| resolve(&d.path().join(p)).charset;
        // Real ISO-8859-1, not the Windows code page the web calls by that name.
        assert_eq!(c("a.x"), Some(TextEncoding::Latin1));
        assert_eq!(c("b.x"), Some(TextEncoding::Utf16Le));
        assert_eq!(c("c.x"), Some(TextEncoding::Utf16Be));
        assert_eq!(c("d.x"), None);
    }

    #[test]
    fn an_invalid_file_is_ignored_with_a_warning_and_the_rest_still_applies() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_size = 4\n",
        );
        write(
            d.path(),
            "a/.editorconfig",
            "[*]\nindent_size = 2\nthis line has no equals sign\n[*.txt]\nindent_style = tab\n",
        );
        let r = resolve(&d.path().join("a/f.txt"));
        // The broken file is dropped as a whole, so none of its values (also those before the bad line) are used.
        assert_eq!(r.indent_size, Some(4));
        assert_eq!(r.indent_style, None);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("not valid"), "{:?}", r.warnings);
        assert!(r.warnings[0].contains(":3:"), "{:?}", r.warnings);
        assert_eq!(r.files.len(), 1);
    }

    #[test]
    fn a_file_that_is_not_text_is_ignored_with_a_warning() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_size = 4\n",
        );
        fs::create_dir_all(d.path().join("a")).unwrap();
        fs::write(
            d.path().join("a").join(FILE_NAME),
            [0xff, 0xfe, 0x00, 0x9f, 0x92, b'\n', b'[', 0xc3, 0x28],
        )
        .unwrap();
        let r = resolve(&d.path().join("a/f.txt"));
        assert_eq!(r.indent_size, Some(4));
        assert!(!r.warnings.is_empty());
    }

    #[test]
    fn a_folder_named_editorconfig_and_an_oversized_file_are_ignored() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_size = 4\n",
        );
        fs::create_dir_all(d.path().join("a").join(FILE_NAME)).unwrap();
        let r = resolve(&d.path().join("a/f.txt"));
        assert_eq!(r.indent_size, Some(4));
        assert_eq!(r.warnings.len(), 1);

        let big = format!("[*]\nindent_size = 2\n{}", "# padding\n".repeat(120_000));
        assert!(big.len() as u64 > MAX_CONFIG_BYTES);
        write(d.path(), "b/.editorconfig", &big);
        let r = resolve(&d.path().join("b/f.txt"));
        assert_eq!(r.indent_size, Some(4));
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("larger"));
    }

    #[test]
    fn comments_blank_lines_and_crlf_files_are_fine() {
        let d = tmp();
        write(d.path(), ".editorconfig", "# top\r\nroot = true\r\n\r\n; another comment\r\n[*]\r\nindent_size = 2 # trailing words\r\nindent_style = space\r\n");
        let r = resolve(&d.path().join("f.txt"));
        assert_eq!(r.indent_style, Some(IndentStyle::Space));
        // A value with trailing text is not a number; the other lines still count.
        assert_eq!(r.indent_size, None);
        // ...and the user is told why the setting does not apply.
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(
            r.warnings[0].contains("indent_size = 2 # trailing words"),
            "{:?}",
            r.warnings
        );
        assert!(r.warnings[0].contains("comment"), "{:?}", r.warnings);
    }

    #[test]
    fn a_known_property_with_a_value_that_cannot_be_used_gives_one_warning_each() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_style = tabs\nindent_size = lots\nend_of_line = windows\ncharset = utf-32\ntrim_trailing_whitespace = yes please\ninsert_final_newline = maybe\ntab_width = 4 ; four\nmax_line_length = 80\nunknown_thing = whatever\n",
        );
        let r = resolve(&d.path().join("f.txt"));
        assert!(!r.is_active());
        for name in [
            "indent_style",
            "indent_size",
            "end_of_line",
            "charset",
            "trim_trailing_whitespace",
            "insert_final_newline",
            "tab_width",
        ] {
            let n = r
                .warnings
                .iter()
                .filter(|w| w.starts_with(&format!("{name} = ")))
                .count();
            assert_eq!(n, 1, "{name}: {:?}", r.warnings);
        }
        // Unknown properties are not the editor's business, and `unset` is a valid value.
        assert_eq!(r.warnings.len(), 7, "{:?}", r.warnings);
        write(
            d.path(),
            "u/.editorconfig",
            "root = true\n[*]\nindent_style = unset\nindent_size = unset\n",
        );
        assert!(resolve(&d.path().join("u/f.txt")).warnings.is_empty());
    }

    #[test]
    fn numeric_ranges_in_section_names() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[file{1..3}.txt]\nindent_size = 2\n[rev{3..1}.txt]\nindent_size = 3\n[neg{-2..0}.txt]\nindent_size = 4\n[one{5..5}.txt]\nindent_size = 5\n",
        );
        let size = |p: &str| resolve(&d.path().join(p)).indent_size;
        assert_eq!(size("file1.txt"), Some(2));
        assert_eq!(size("file3.txt"), Some(2));
        assert_eq!(size("file4.txt"), None);
        assert_eq!(size("file0.txt"), None);
        assert_eq!(size("file01.txt"), None);
        // Reversed bounds mean the same range.
        assert_eq!(size("rev1.txt"), Some(3));
        assert_eq!(size("rev2.txt"), Some(3));
        assert_eq!(size("rev3.txt"), Some(3));
        assert_eq!(size("rev4.txt"), None);
        assert_eq!(size("neg-1.txt"), Some(4));
        assert_eq!(size("neg0.txt"), Some(4));
        assert_eq!(size("one5.txt"), Some(5));
    }

    #[test]
    fn section_names_match_case_sensitively_on_every_system() {
        let d = tmp();
        write(
            d.path(),
            ".editorconfig",
            "root = true\n[Makefile]\nindent_style = tab\n[*.PY]\nindent_size = 2\n",
        );
        assert_eq!(
            resolve(&d.path().join("Makefile")).indent_style,
            Some(IndentStyle::Tab)
        );
        assert_eq!(resolve(&d.path().join("makefile")).indent_style, None);
        assert_eq!(resolve(&d.path().join("a.PY")).indent_size, Some(2));
        assert_eq!(resolve(&d.path().join("a.py")).indent_size, None);
    }

    #[test]
    fn the_handle_that_is_opened_is_the_one_that_is_checked() {
        let d = tmp();
        let big = write(
            d.path(),
            "big/.editorconfig",
            &"# padding\n".repeat(120_000),
        );
        let err = open_config(&big)
            .err()
            .expect("a file over the limit is refused");
        assert!(err.contains("larger"), "{err}");
        let dir = d.path().join("dir/.editorconfig");
        fs::create_dir_all(&dir).unwrap();
        let err = open_config(&dir).err().expect("a folder is refused");
        assert!(
            err.contains("not a regular file") || err.contains("cannot be read"),
            "{err}"
        );
        let ok = write(
            d.path(),
            "ok/.editorconfig",
            "root = true\n[*]\nindent_size = 2\n",
        );
        assert!(open_config(&ok).unwrap().parser.is_root);
        assert!(open_config(&d.path().join("missing/.editorconfig")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_the_file_is_refused_without_waiting_for_a_writer() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let d = tmp();
        let fifo = d.path().join(".editorconfig");
        let c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // `open_config` skips the name check that `resolve` does first: this is the case where the pipe is swapped in
        // between that check and the open. A plain open would wait for a writer for ever.
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(open_config(&path).err());
        });
        let err = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("opening a pipe must not block")
            .expect("a pipe is refused");
        assert!(err.contains("not a regular file"), "{err}");
        // And the whole lookup, which sees it first through the name.
        let r = resolve(&d.path().join("f.txt"));
        assert!(!r.is_active());
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    }

    #[test]
    fn a_config_that_keeps_going_after_the_limit_is_read_only_up_to_it() {
        // A file of one single line, longer than the limit, is cut at the limit instead of being read whole.
        let d = tmp();
        let p = d.path().join(".editorconfig");
        let mut f = File::create(&p).unwrap();
        use std::io::Write;
        f.write_all(b"root = true\n[*]\nindent_size = 2\n#")
            .unwrap();
        f.write_all(&vec![b'x'; 3 * 1024 * 1024]).unwrap();
        drop(f);
        // The size check refuses it before anything is read; reading through `Take` would stop at the limit anyway.
        assert!(usable(&p).is_err());
        let limited = File::open(&p).unwrap().take(MAX_CONFIG_BYTES);
        let mut n = 0u64;
        std::io::copy(&mut BufReader::new(limited), &mut std::io::sink())
            .map(|c| n = c)
            .unwrap();
        assert_eq!(n, MAX_CONFIG_BYTES);
    }

    #[test]
    fn never_writes_anything() {
        let d = tmp();
        let cfg = write(
            d.path(),
            ".editorconfig",
            "root = true\n[*]\nindent_size = 2\n",
        );
        let before = fs::metadata(&cfg).unwrap().modified().unwrap();
        let file = write(d.path(), "f.txt", "x");
        let listing = |p: &Path| {
            let mut v: Vec<_> = fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            v.sort();
            v
        };
        let names = listing(d.path());
        let _ = resolve(&file);
        assert_eq!(listing(d.path()), names);
        assert_eq!(fs::metadata(&cfg).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn a_relative_path_is_taken_from_the_current_folder() {
        // `std::path::absolute` does not touch the disk; the result only has to be a clean answer, never a panic.
        let r = resolve(Path::new("nope/does-not-exist.txt"));
        let _ = r.is_active();
    }
}
