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
use ec4rs::{ConfigFile, ParseError, Properties, PropertiesSource};
use serde::Serialize;
use std::path::Path;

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
    let mut found: Vec<ConfigFile> = Vec::new();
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
        match ConfigFile::open(&candidate) {
            Ok(file) => {
                let root = file.reader.is_root;
                found.push(file);
                if root {
                    break;
                }
            }
            Err(e) => out.warnings.push(describe(&candidate, None, &e)),
        }
    }

    let mut props = Properties::new();
    let mut used = Vec::new();
    for mut file in found.into_iter().rev() {
        // Apply to a copy: a file with an error halfway is ignored as a whole, not half used.
        let mut next = props.clone();
        match (&mut file).apply_to(&mut next, &target) {
            Ok(()) => {
                props = next;
                used.push(file.path.to_string_lossy().into_owned());
            }
            Err(ec4rs::Error::InFile(p, line, e)) => {
                out.warnings.push(describe(&p, Some(line), &e))
            }
            Err(e) => out.warnings.push(format!("{}: {e}", file.path.display())),
        }
    }
    used.reverse();
    out.files = used;

    props.use_fallbacks();
    read_properties(&props, &mut out);
    out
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
        // ISO-8859-1 is read as Windows-1252, the way the web does: the two agree except for 0x80 to 0x9F.
        prop::Charset::Latin1 => TextEncoding::Windows1252,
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
        assert_eq!(c("a.x"), Some(TextEncoding::Windows1252));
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
        assert!(r.warnings.is_empty());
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
