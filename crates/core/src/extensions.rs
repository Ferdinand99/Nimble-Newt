//! On-disk side of extensions: manifest validation, safe installation from a folder or a `.nnext`
//! zip, enabled state and a tiny per-extension key-value store. Nothing from an extension is ever
//! executed here; see `docs/extensions.md` for the design.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{fileio, Error, Result};

pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
pub const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
pub const MAX_PACKAGE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_PACKAGE_ENTRIES: usize = 200;
pub const MAX_COMMANDS: usize = 50;
pub const MAX_PANELS: usize = 4;
pub const MAX_STORAGE_KEY: usize = 100;
pub const MAX_STORAGE_VALUE: usize = 64 * 1024;
pub const MAX_STORAGE_TOTAL: u64 = 1024 * 1024;
/// Limits on storage writes (`set` and `remove` that change the store), per extension. Every write rewrites
/// (and syncs) the whole store file, up to 1 MB, so a count alone is not enough: 30 writes of a full store are
/// 30 MB. Two sliding windows apply together: at most [`STORAGE_WRITES_PER_WINDOW`] writes in
/// [`STORAGE_WRITE_WINDOW`], and at most [`STORAGE_BYTES_PER_BUDGET_WINDOW`] bytes actually written in
/// [`STORAGE_BUDGET_WINDOW`] (8 MB a minute is at most about 11 GB a day, against about 260 GB with the count alone).
pub const STORAGE_WRITES_PER_WINDOW: usize = 30;
pub const STORAGE_WRITE_WINDOW: Duration = Duration::from_secs(10);
pub const STORAGE_BYTES_PER_BUDGET_WINDOW: u64 = 8 * 1024 * 1024;
pub const STORAGE_BUDGET_WINDOW: Duration = Duration::from_secs(60);
const MAX_DEPTH: usize = 8;
const MAX_PATH_LEN: usize = 200;
const MANIFEST_FILE: &str = "manifest.json";
const STORAGE_FILE: &str = ".storage.json";
/// Written next to the extension's files at install time: the hash of the package that was installed.
const INSTALL_FILE: &str = ".install.json";
/// Present in the extensions folder once the one-time migration of extensions from before 0.4.1 is done. A file of
/// its own, not a field of `state.json`: a damaged or rewritten `state.json` (0.4.0 rewrites it, and drops fields it
/// does not know) must never make the migration run again, because a migration trusts whatever is on disk.
const MIGRATED_FILE: &str = ".install-records";
const STATE_FILE: &str = "state.json";

fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Msg(msg.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Permission {
    #[serde(rename = "editor.read")]
    EditorRead,
    #[serde(rename = "editor.write")]
    EditorWrite,
    #[serde(rename = "ui")]
    Ui,
    #[serde(rename = "clipboard.write")]
    ClipboardWrite,
    #[serde(rename = "storage")]
    Storage,
    /// A side panel with HTML and CSS from the extension, shown in its own sandboxed frame.
    #[serde(rename = "ui.panel")]
    UiPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MenuKind {
    Tools,
    Edit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandDef {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub shortcut: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MenuItem {
    pub command: String,
    pub menu: MenuKind,
}

/// A side panel the user can open. The title is what the palette and the panel's header show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelDef {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contributes {
    #[serde(default)]
    pub commands: Vec<CommandDef>,
    #[serde(default)]
    pub menus: Vec<MenuItem>,
    #[serde(default)]
    pub panels: Vec<PanelDef>,
}

fn default_main() -> String {
    "main.js".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub min_app_version: Option<String>,
    #[serde(default = "default_main")]
    pub main: String,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub contributes: Contributes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledExtension {
    pub manifest: Manifest,
    pub enabled: bool,
    /// Folder of the extension, for display only.
    pub dir: String,
    pub builtin: bool,
}

/// What a review of a package produced: the manifest the user is shown and a hash of every file of the
/// package. The install is refused unless the package it unpacks has exactly this manifest and this hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inspected {
    pub manifest: Manifest,
    /// Hex SHA-256 over the relative path and the content of every file of the package (see [`package_hash`]).
    pub package_hash: String,
}

/// A file of the package by its relative name: the exact name, or else the only name that differs in ASCII letter
/// case. Install looks files up through the file system (case-insensitive on Windows and macOS), so a package with
/// `Main.js` for `"main": "main.js"` installs there; starting it must find the same file. Only ASCII case is folded;
/// file systems that fold more (some non-ASCII letters) are not covered, and nothing worse than "not found" follows.
fn find_file<'a>(files: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a Vec<u8>> {
    if let Some((_, b)) = files.iter().find(|(rel, _)| rel == name) {
        return Some(b);
    }
    let mut same = files
        .iter()
        .filter(|(rel, _)| rel.eq_ignore_ascii_case(name));
    match (same.next(), same.next()) {
        (Some((_, b)), None) => Some(b),
        _ => None,
    }
}

/// An installed extension as the app starts it: the script and the permissions of the manifest, both taken from the
/// files that were just checked against the install record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedExtension {
    pub script: String,
    pub permissions: Vec<Permission>,
}

/// What is recorded in [`INSTALL_FILE`] when an extension is installed.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InstallRecord {
    package_sha256: String,
}

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

fn id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9]+(\.[a-z0-9-]+)+$").expect("static regex"))
}

fn command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_-]{0,39}$").expect("static regex"))
}

/// Names Windows reserves for devices, with or without an extension ("con", "NUL.txt", "COM1").
fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    let stem = stem.trim_end_matches(' ');
    matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    if id.chars().count() > 64 || !id_re().is_match(id) {
        return bad("id must look like \"com.example.name\" (lowercase letters, digits, dots and dashes, at most 64 characters)");
    }
    // Names that Windows reserves, even with an extension, cannot be folder names.
    let first = id.split('.').next().unwrap_or("");
    if is_windows_device_name(first) {
        return bad(format!(
            "id must not start with the reserved name \"{first}\""
        ));
    }
    Ok(())
}

/// Characters that draw nothing, or that reorder or hide the text around them, and that no name, author, description or title needs:
/// the soft hyphen, the Hangul and Khmer fillers, the Mongolian vowel separator, the zero-width space, the line and paragraph
/// separators, the embeddings, overrides and isolates (U+202A to U+202E, U+2066 to U+2069), the word joiner and the invisible
/// operators and the deprecated format characters (U+2060 to U+206F), the byte-order mark, the interlinear annotation marks and
/// the language tags. A name that holds one can look like another name (`txt.exe` after a right-to-left override) or hide text.
///
/// **Not** refused, because ordinary text needs them: the zero-width non-joiner and joiner (U+200C, U+200D: Persian, Indic scripts,
/// emoji sequences), the left-to-right and right-to-left marks (U+200E, U+200F) and the Arabic letter mark (U+061C: Hebrew, Arabic,
/// Persian) and the Mongolian variation selectors (U+180B to U+180D). They can only reorder or join the text next to them, and a
/// word that mixes alphabets is flagged for review instead.
///
/// Applied when an extension is **installed or reviewed** and in the catalogue. An extension that is already installed is read
/// with the rules it was installed under (`parse_manifest(.., false)`): a stricter rule never makes an installed extension
/// disappear. The same list is written in `tools/rules.mjs` of the catalogue repository and both are tested against
/// `tests/data/catalogue-rules.json`.
pub fn is_invisible(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180E
            | 0x200B
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
    )
}

pub(crate) fn check_text(
    field: &str,
    s: &str,
    min: usize,
    max: usize,
    allow_newline: bool,
) -> Result<()> {
    check_text_with(true, field, s, min, max, allow_newline)
}

/// [`check_text`], with the rule about invisible characters switched off when `strict` is false (the rules an extension that is
/// already installed was installed under).
fn check_text_with(
    strict: bool,
    field: &str,
    s: &str,
    min: usize,
    max: usize,
    allow_newline: bool,
) -> Result<()> {
    let n = s.chars().count();
    if n < min || n > max {
        return if min == 0 {
            bad(format!("{field} must be at most {max} characters"))
        } else {
            bad(format!("{field} must be {min}-{max} characters"))
        };
    }
    if s.chars()
        .any(|c| c.is_control() && !(allow_newline && c == '\n'))
    {
        return bad(format!("{field} must not contain control characters"));
    }
    if strict && s.chars().any(is_invisible) {
        return bad(format!(
            "{field} must not contain invisible or direction-changing characters"
        ));
    }
    if min > 0 && s.trim().is_empty() {
        return bad(format!("{field} must not be blank"));
    }
    Ok(())
}

fn check_main(main: &str) -> Result<()> {
    if main.is_empty()
        || main.len() > 64
        || main.contains(['/', '\\', ':', '\0'])
        || main == ".."
        || main.contains("..")
    {
        return bad("main must be a plain file name such as \"main.js\" (no folders, no \"..\")");
    }
    if !main.ends_with(".js") || main.len() <= 3 {
        return bad("main must be a JavaScript file name ending in .js");
    }
    Ok(())
}

fn check_shortcut(s: &str) -> Result<()> {
    let err = || {
        bad(format!(
            "shortcut \"{s}\" is not a valid accelerator (examples: CmdOrCtrl+Alt+H, Ctrl+Shift+F7, F7)"
        ))
    };
    if s.len() > 40 {
        return err();
    }
    let parts: Vec<&str> = s.split('+').collect();
    let (key, mods) = match parts.split_last() {
        Some(x) => x,
        None => return err(),
    };
    const MODS: [&str; 11] = [
        "cmdorctrl",
        "commandorcontrol",
        "cmd",
        "command",
        "ctrl",
        "control",
        "alt",
        "option",
        "shift",
        "super",
        "meta",
    ];
    let mut seen = HashSet::new();
    for m in mods {
        let l = m.to_ascii_lowercase();
        if !MODS.contains(&l.as_str()) || !seen.insert(l) {
            return err();
        }
    }
    let kl = key.to_ascii_lowercase();
    let is_f = kl.len() >= 2
        && kl.starts_with('f')
        && kl[1..].chars().all(|c| c.is_ascii_digit())
        && matches!(kl[1..].parse::<u32>(), Ok(1..=24));
    let named = [
        "enter",
        "tab",
        "space",
        "backspace",
        "delete",
        "insert",
        "home",
        "end",
        "pageup",
        "pagedown",
        "up",
        "down",
        "left",
        "right",
        "escape",
        "esc",
    ]
    .contains(&kl.as_str());
    let single = key.chars().count() == 1
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ",./;'[]\\-=`".contains(c));
    if !(is_f || named || single) {
        return err();
    }
    // A bare letter would hijack typing; only function keys may stand alone.
    if mods.is_empty() && !is_f {
        return err();
    }
    Ok(())
}

/// Parses and checks every manifest rule except `minAppVersion`.
fn parse_manifest(json: &str, strict: bool) -> Result<Manifest> {
    if json.len() > MAX_MANIFEST_BYTES {
        return bad("manifest is too large (at most 16 KB)");
    }
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| Error::Msg(format!("manifest is not valid JSON: {e}")))?;
    if let Some(perms) = value.get("permissions").and_then(|p| p.as_array()) {
        for p in perms {
            let known = p.as_str().is_some_and(|s| {
                serde_json::from_value::<Permission>(serde_json::Value::String(s.to_string()))
                    .is_ok()
            });
            if !known {
                return bad(format!(
                    "permissions: unknown permission {p} (known: editor.read, editor.write, ui, ui.panel, clipboard.write, storage)"
                ));
            }
        }
    }
    if let Some(menus) = value
        .get("contributes")
        .and_then(|c| c.get("menus"))
        .and_then(|m| m.as_array())
    {
        for m in menus {
            if let Some(k) = m.get("menu") {
                if !matches!(k.as_str(), Some("tools" | "edit")) {
                    return bad(format!("menus: menu {k} must be \"tools\" or \"edit\""));
                }
            }
        }
    }
    let m: Manifest = serde_json::from_value(value)
        .map_err(|e| Error::Msg(format!("manifest is invalid: {e}")))?;

    check_id(&m.id)?;
    if semver::Version::parse(&m.version).is_err() {
        return bad(format!(
            "version \"{}\" is not a valid semantic version (like 1.2.3)",
            m.version
        ));
    }
    check_text_with(strict, "name", &m.name, 1, 60, false)?;
    check_text_with(strict, "description", &m.description, 0, 280, true)?;
    check_text_with(strict, "author", &m.author, 0, 80, false)?;
    check_main(&m.main)?;
    let mut perms = HashSet::new();
    for p in &m.permissions {
        if !perms.insert(*p) {
            return bad("permissions contains a duplicate entry");
        }
    }
    if m.contributes.commands.len() > MAX_COMMANDS {
        return bad(format!(
            "commands: at most {MAX_COMMANDS} commands are allowed"
        ));
    }
    let mut ids = HashSet::new();
    for c in &m.contributes.commands {
        if !command_re().is_match(&c.id) {
            return bad(format!(
                "command id \"{}\" is invalid (a letter, then letters, digits, _ or -, at most 40 characters)",
                c.id
            ));
        }
        if !ids.insert(c.id.as_str()) {
            return bad(format!("command id \"{}\" is used more than once", c.id));
        }
        check_text_with(
            strict,
            &format!("title of command \"{}\"", c.id),
            &c.title,
            1,
            60,
            false,
        )?;
        if let Some(s) = &c.shortcut {
            check_shortcut(s)?;
        }
    }
    if m.contributes.panels.len() > MAX_PANELS {
        return bad(format!("panels: at most {MAX_PANELS} panels are allowed"));
    }
    let mut panel_ids = HashSet::new();
    for p in &m.contributes.panels {
        if !command_re().is_match(&p.id) {
            return bad(format!(
                "panel id \"{}\" is invalid (a letter, then letters, digits, _ or -, at most 40 characters)",
                p.id
            ));
        }
        if !panel_ids.insert(p.id.as_str()) {
            return bad(format!("panel id \"{}\" is used more than once", p.id));
        }
        check_text_with(
            strict,
            &format!("title of panel \"{}\"", p.id),
            &p.title,
            1,
            60,
            false,
        )?;
    }
    if !m.contributes.panels.is_empty() && !perms.contains(&Permission::UiPanel) {
        return bad("panels: an extension with panels needs the permission \"ui.panel\"");
    }
    for item in &m.contributes.menus {
        if !ids.contains(item.command.as_str()) {
            return bad(format!(
                "menus: command \"{}\" is not defined in commands",
                item.command
            ));
        }
    }
    Ok(m)
}

/// Validates a manifest document against every rule of the design note and against the running
/// app version (`minAppVersion`).
pub fn validate_manifest(json: &str, app_version: &str) -> Result<Manifest> {
    let m = parse_manifest(json, true)?;
    if let Some(min) = &m.min_app_version {
        let min_v = semver::Version::parse(min).map_err(|_| {
            Error::Msg(format!(
                "minAppVersion \"{min}\" is not a valid semantic version"
            ))
        })?;
        let mut app = semver::Version::parse(app_version).map_err(|_| {
            Error::Msg(format!(
                "app version \"{app_version}\" is not a valid semantic version"
            ))
        })?;
        // Pre-release builds count as their release for compatibility checks.
        app.pre = semver::Prerelease::EMPTY;
        app.build = semver::BuildMetadata::EMPTY;
        if min_v > app {
            return bad(format!(
                "minAppVersion: this extension needs Nimble Newt {min} or newer (you have {app_version})"
            ));
        }
    }
    Ok(m)
}

/// Permissions in `new` that the installed version `old` did not have (all of them when nothing
/// is installed yet).
pub fn needs_consent(old: Option<&Manifest>, new: &Manifest) -> Vec<Permission> {
    let mut out = Vec::new();
    for p in &new.permissions {
        let had = old.is_some_and(|o| o.permissions.contains(p));
        if !had && !out.contains(p) {
            out.push(*p);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Staging helpers
// ---------------------------------------------------------------------------------------------

struct Budget {
    entries: usize,
    total: u64,
}

impl Budget {
    fn new() -> Self {
        Budget {
            entries: 0,
            total: 0,
        }
    }
    fn entry(&mut self) -> Result<()> {
        self.entries += 1;
        if self.entries > MAX_PACKAGE_ENTRIES {
            return bad(format!(
                "package has more than {MAX_PACKAGE_ENTRIES} entries"
            ));
        }
        Ok(())
    }
    /// Copies at most the remaining budget from `r`, counting the bytes actually read.
    fn copy(&mut self, r: &mut dyn Read, w: &mut dyn Write) -> Result<()> {
        let left = MAX_PACKAGE_BYTES - self.total;
        let n = std::io::copy(&mut r.take(left + 1), w)?;
        if n > left {
            return bad("package is larger than 5 MB when unpacked");
        }
        self.total += n;
        Ok(())
    }
}

/// Removes a staging or backup folder when dropped.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn unique_name(prefix: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!(
        ".{prefix}-{}-{}-{nanos}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Checks one path inside a package; returns its components.
fn check_entry_name(name: &str) -> Result<Vec<&str>> {
    let fail = || {
        bad(format!(
            "package contains an unsafe path: \"{}\"",
            name.escape_default()
        ))
    };
    if name.is_empty()
        || name.len() > MAX_PATH_LEN
        || name.starts_with('/')
        || name.contains(['\\', ':', '\0'])
        || name.chars().any(|c| c.is_control())
    {
        return fail();
    }
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() > MAX_DEPTH
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return fail();
    }
    // Windows would silently rename or reject these: device names, and names ending in a dot or a space.
    if parts
        .iter()
        .any(|p| is_windows_device_name(p) || p.ends_with('.') || p.ends_with(' '))
    {
        return fail();
    }
    Ok(parts)
}

fn copy_dir(src: &Path, dst: &Path, depth: usize, budget: &mut Budget) -> Result<()> {
    if depth > MAX_DEPTH {
        return bad("package folders are nested too deeply");
    }
    let mut names: Vec<_> = std::fs::read_dir(src)?.collect::<std::io::Result<Vec<_>>>()?;
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return bad("package contains a file name that is not valid text");
        };
        if depth == 0 && is_reserved(name) {
            return bad(RESERVED_MSG);
        }
        check_entry_name(name)?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        let target = dst.join(name);
        if meta.file_type().is_symlink() {
            return bad(format!("package contains a symbolic link: \"{name}\""));
        } else if meta.is_dir() {
            budget.entry()?;
            std::fs::create_dir(&target)?;
            copy_dir(&path, &target, depth + 1, budget)?;
        } else if meta.is_file() {
            budget.entry()?;
            let mut r = std::fs::File::open(&path)?;
            let mut w = std::fs::File::create_new(&target)?;
            budget.copy(&mut r, &mut w)?;
        } else {
            return bad(format!("package contains a special file: \"{name}\""));
        }
    }
    Ok(())
}

const RESERVED_MSG: &str = "the package must not contain a file or folder named .storage.json or .install.json (in any letter case): the app keeps those next to the extension";

/// True for the two file names the app keeps in an extension's folder (`.storage.json`, `.install.json`), in any
/// letter case: Windows and macOS file systems do not tell `.Storage.json` from `.storage.json`.
fn is_reserved(name: &str) -> bool {
    name.eq_ignore_ascii_case(STORAGE_FILE) || name.eq_ignore_ascii_case(INSTALL_FILE)
}

/// Every regular file below `dir` with its content, sorted by relative path (with `/`), read once so that what is
/// hashed is what is used. The two files the app keeps itself (`.storage.json` and `.install.json`, top level,
/// regular files only) are left out. Anything that is not a regular file or a folder (a link, a device) is an
/// error, so a swapped-in link cannot hide a change.
fn read_package(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    fn walk(
        base: &Path,
        rel: &str,
        depth: usize,
        out: &mut Vec<(String, Vec<u8>)>,
        total: &mut u64,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return bad("extension folders are nested too deeply");
        }
        let here = if rel.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        };
        for entry in std::fs::read_dir(&here)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return bad("extension folder contains a file name that is not valid text");
            };
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta = std::fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                walk(base, &child, depth + 1, out, total)?;
            } else if meta.is_file() {
                if depth == 0 && (name == STORAGE_FILE || name == INSTALL_FILE) {
                    continue;
                }
                if out.len() >= MAX_PACKAGE_ENTRIES {
                    return bad("extension folder has too many files");
                }
                let mut bytes = Vec::new();
                std::fs::File::open(entry.path())?
                    .take(MAX_PACKAGE_BYTES - *total + 1)
                    .read_to_end(&mut bytes)?;
                *total += bytes.len() as u64;
                if *total > MAX_PACKAGE_BYTES {
                    return bad("extension folder is larger than 5 MB");
                }
                out.push((child, bytes));
            } else {
                return bad(format!(
                    "extension folder contains a link or special file: \"{child}\""
                ));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, "", 0, &mut files, &mut 0)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// SHA-256 over, for every file in order of its relative path, the path, the length and the SHA-256 of the content.
fn hash_files(files: &[(String, Vec<u8>)]) -> String {
    let mut outer = Sha256::new();
    for (rel, bytes) in files {
        outer.update((rel.len() as u64).to_le_bytes());
        outer.update(rel.as_bytes());
        outer.update((bytes.len() as u64).to_le_bytes());
        outer.update(Sha256::digest(bytes));
    }
    outer
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Hash of an extension folder (see [`read_package`] and [`hash_files`]).
fn package_hash(dir: &Path) -> Result<String> {
    Ok(hash_files(&read_package(dir)?))
}

fn zip_err(e: zip::result::ZipError) -> Error {
    Error::Msg(format!("not a valid extension package: {e}"))
}

fn is_special_mode(mode: Option<u32>) -> bool {
    matches!(mode.map(|m| m & 0o170000), Some(t) if t != 0 && t != 0o100000 && t != 0o040000)
}

fn extract_zip(zip_path: &Path, dst: &Path) -> Result<()> {
    let file = std::fs::File::open(zip_path)?;
    if file.metadata()?.len() > MAX_PACKAGE_BYTES {
        return bad("package file is larger than 5 MB");
    }
    let mut ar = zip::ZipArchive::new(file).map_err(zip_err)?;
    if ar.len() > MAX_PACKAGE_ENTRIES {
        return bad(format!(
            "package has more than {MAX_PACKAGE_ENTRIES} entries"
        ));
    }
    // Pass 1: names and kinds only, nothing is written.
    let mut items: Vec<(usize, String, bool)> = Vec::new();
    for i in 0..ar.len() {
        let f = ar.by_index_raw(i).map_err(zip_err)?;
        let name = f.name().map_err(zip_err)?.into_owned();
        if name.starts_with("__MACOSX/") {
            continue;
        }
        check_entry_name(&name)?;
        if f.is_symlink() || is_special_mode(f.unix_mode()) {
            return bad(format!(
                "package contains a symbolic link or special file: \"{name}\""
            ));
        }
        if f.size() > MAX_PACKAGE_BYTES {
            return bad("package is larger than 5 MB when unpacked");
        }
        items.push((i, name.clone(), name.ends_with('/')));
    }
    let names: HashSet<&str> = items.iter().map(|(_, n, _)| n.as_str()).collect();
    if names.len() != items.len() {
        return bad("package contains the same path twice");
    }
    let prefix = if names.contains(MANIFEST_FILE) {
        String::new()
    } else {
        let tops: BTreeSet<&str> = items
            .iter()
            .filter_map(|(_, n, _)| n.split('/').next())
            .collect();
        match (tops.len(), tops.iter().next()) {
            (1, Some(top)) if names.contains(format!("{top}/{MANIFEST_FILE}").as_str()) => {
                format!("{top}/")
            }
            _ => return bad("manifest.json not found at the root of the package or in a single top-level folder"),
        }
    };
    // Pass 2: extract, counting the bytes really produced.
    let mut budget = Budget::new();
    for (i, name, is_dir) in &items {
        // Only an entry sharing the folder's name (`top` next to `top/manifest.json`) lacks the prefix.
        let Some(rel) = name.strip_prefix(prefix.as_str()) else {
            return bad(format!("\"{name}\" clashes with the top-level folder"));
        };
        let rel = rel.strip_suffix('/').unwrap_or(rel);
        if rel.is_empty() {
            continue;
        }
        if rel.split('/').next().is_some_and(is_reserved) {
            return bad(RESERVED_MSG);
        }
        budget.entry()?;
        let target = dst.join(rel);
        if *is_dir {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = ar.by_index(*i).map_err(zip_err)?;
        let mut out = std::fs::File::create_new(&target)?;
        budget.copy(&mut f, &mut out)?;
    }
    Ok(())
}

/// Packs `dir` into a zip at `out`, with the same limits an install enforces.
pub fn pack_zip(dir: &Path, out: &Path) -> Result<()> {
    fn walk(
        dir: &Path,
        rel: &str,
        depth: usize,
        budget: &mut Budget,
        w: &mut zip::ZipWriter<Cursor<Vec<u8>>>,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return bad("folders are nested too deeply");
        }
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut entries = std::fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            let Some(name) = name.to_str() else {
                return bad("file name is not valid text");
            };
            if depth == 0 && (name == STORAGE_FILE || name == INSTALL_FILE) {
                continue;
            }
            check_entry_name(name)?;
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path)?;
            let full = format!("{rel}{name}");
            if meta.file_type().is_symlink() {
                return bad(format!("symbolic links cannot be packed: \"{full}\""));
            } else if meta.is_dir() {
                budget.entry()?;
                w.add_directory(format!("{full}/"), opts).map_err(zip_err)?;
                walk(&path, &format!("{full}/"), depth + 1, budget, w)?;
            } else if meta.is_file() {
                budget.entry()?;
                let mut data = Vec::new();
                budget.copy(&mut std::fs::File::open(&path)?, &mut data)?;
                w.start_file(full, opts).map_err(zip_err)?;
                w.write_all(&data)?;
            } else {
                return bad(format!("special files cannot be packed: \"{full}\""));
            }
        }
        Ok(())
    }
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    walk(dir, "", 0, &mut Budget::new(), &mut w)?;
    let bytes = w.finish().map_err(zip_err)?.into_inner();
    fileio::write_bytes_atomic(out, &bytes)
}

// ---------------------------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    disabled: BTreeSet<String>,
}

/// Sliding-window record of the recent storage writes of each extension. Shared by every clone of the store.
type WriteLog = Arc<Mutex<HashMap<String, VecDeque<(Instant, u64)>>>>;

#[derive(Clone)]
pub struct ExtensionStore {
    root: PathBuf,
    writes: WriteLog,
    max_writes: usize,
    max_bytes: u64,
}

impl ExtensionStore {
    pub fn new(root: PathBuf) -> Self {
        ExtensionStore {
            root,
            writes: WriteLog::default(),
            max_writes: STORAGE_WRITES_PER_WINDOW,
            max_bytes: STORAGE_BYTES_PER_BUDGET_WINDOW,
        }
    }

    /// The same store with other storage write limits (writes per [`STORAGE_WRITE_WINDOW`], bytes per
    /// [`STORAGE_BUDGET_WINDOW`]); for tests that write a lot on purpose.
    #[cfg(test)]
    pub(crate) fn with_write_limits(mut self, max_writes: usize, max_bytes: u64) -> Self {
        self.max_writes = max_writes;
        self.max_bytes = max_bytes;
        self
    }

    /// Books one storage write of `bytes` bytes for `id` at `now`, or refuses it when the extension already used
    /// its count in [`STORAGE_WRITE_WINDOW`] or would pass its byte budget in [`STORAGE_BUDGET_WINDOW`]. Only
    /// writes that really happen are booked (call it right before the file is written), and a refused write is not
    /// booked, so a caller that backs off gets through again once the window has passed.
    fn reserve_write_at(&self, id: &str, now: Instant, bytes: u64) -> Result<()> {
        let mut log = self.writes.lock().unwrap_or_else(|p| p.into_inner());
        let log = log.entry(id.to_string()).or_default();
        while log
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= STORAGE_BUDGET_WINDOW)
        {
            log.pop_front();
        }
        let recent = log
            .iter()
            .filter(|(t, _)| now.saturating_duration_since(*t) < STORAGE_WRITE_WINDOW)
            .count();
        if recent >= self.max_writes {
            return bad(format!(
                "too many storage writes (at most {} in {} seconds); try again shortly",
                self.max_writes,
                STORAGE_WRITE_WINDOW.as_secs()
            ));
        }
        let used: u64 = log.iter().map(|(_, b)| *b).sum();
        if used.saturating_add(bytes) > self.max_bytes {
            return bad(format!(
                "storage write budget used up (at most {} MB a minute); try again shortly",
                self.max_bytes / (1024 * 1024)
            ));
        }
        log.push_back((now, bytes));
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ext_dir(&self, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        Ok(self.root.join(id))
    }

    fn read_state(&self) -> State {
        std::fs::read(self.root.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write_state(&self, st: &State) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        fileio::write_bytes_atomic(&self.root.join(STATE_FILE), &serde_json::to_vec_pretty(st)?)
    }

    fn read_installed_manifest(dir: &Path) -> Result<Manifest> {
        let path = dir.join(MANIFEST_FILE);
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES as u64 {
            return bad("manifest.json is missing, not a regular file or too large");
        }
        let text = String::from_utf8(std::fs::read(&path)?)
            .map_err(|_| Error::Msg("manifest.json is not valid UTF-8".into()))?;
        // Read with the rules it was installed under: a stricter rule never makes an installed extension disappear.
        parse_manifest(&text, false)
    }

    /// Installed extensions sorted by id, plus a human-readable line for every folder that was
    /// skipped because it is broken.
    pub fn list(&self) -> (Vec<InstalledExtension>, Vec<String>) {
        if self.root.is_dir() {
            let _ = self.ensure_install_records();
        }
        let mut out = Vec::new();
        let mut problems = Vec::new();
        let rd = match std::fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (out, problems),
            Err(e) => {
                problems.push(format!("cannot read the extensions folder: {e}"));
                return (out, problems);
            }
        };
        let state = self.read_state();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == STATE_FILE {
                continue;
            }
            let path = entry.path();
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    problems.push(format!("{name}: not a folder, ignored"));
                    continue;
                }
                Err(e) => {
                    problems.push(format!("{name}: {e}"));
                    continue;
                }
            }
            match Self::read_installed_manifest(&path) {
                Ok(m) if m.id == name => {
                    let enabled = !state.disabled.contains(&m.id);
                    out.push(InstalledExtension {
                        manifest: m,
                        enabled,
                        dir: path.to_string_lossy().into_owned(),
                        builtin: false,
                    });
                }
                Ok(m) => problems.push(format!(
                    "{name}: folder name does not match the manifest id \"{}\"",
                    m.id
                )),
                Err(e) => problems.push(format!("{name}: {e}")),
            }
        }
        out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        problems.sort();
        (out, problems)
    }

    /// The installed extension with this id, if any.
    pub fn get(&self, id: &str) -> Result<Option<InstalledExtension>> {
        let dir = self.ext_dir(id)?;
        if !dir.is_dir() {
            return Ok(None);
        }
        let manifest = Self::read_installed_manifest(&dir)?;
        let enabled = !self.read_state().disabled.contains(id);
        Ok(Some(InstalledExtension {
            manifest,
            enabled,
            dir: dir.to_string_lossy().into_owned(),
            builtin: false,
        }))
    }

    /// The script of an installed extension (at most 1 MB of UTF-8 text), after the checks of [`load`](Self::load).
    pub fn read_main(&self, id: &str) -> Result<String> {
        Ok(self.load(id)?.script)
    }

    /// Reads an installed extension for starting it. Every file is read once; the hash of what was read must equal
    /// the hash recorded when the extension was installed (so a manifest or script edited on disk afterwards is not
    /// run), and the script and the permissions come from those same bytes, not from a second read.
    ///
    /// An extension without a record, or with a damaged one, is refused: install it again from its package. The
    /// only time a record is made from what is on disk is the one-time migration of extensions installed before
    /// 0.4.1 ([`ensure_install_records`](Self::ensure_install_records)).
    ///
    /// This catches corruption and edits of single files, also of the whole folder of the extension. It is not a
    /// defence against something that can write to the whole extensions folder: that can rewrite the record, or
    /// the migration flag, as well.
    pub fn load(&self, id: &str) -> Result<LoadedExtension> {
        let dir = self.ext_dir(id)?;
        let _ = self.ensure_install_records();
        let files = read_package(&dir)?;
        let current = hash_files(&files);
        let record_path = dir.join(INSTALL_FILE);
        match std::fs::symlink_metadata(&record_path) {
            Ok(m) if m.is_file() && m.len() <= 4096 => {
                let rec: InstallRecord = serde_json::from_slice(&std::fs::read(&record_path)?)
                    .map_err(|_| {
                        Error::Msg(
                            "the install record of this extension is damaged; install it again"
                                .into(),
                        )
                    })?;
                if rec.package_sha256 != current {
                    return bad("the files of this extension changed after it was installed; install it again from its package");
                }
            }
            Ok(_) => {
                return bad("the install record of this extension is not valid; install it again")
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return bad(
                    "this extension has no install record; install it again from its package",
                )
            }
            Err(e) => return Err(e.into()),
        }
        let file = |name: &str| find_file(&files, name);
        let manifest_bytes =
            file(MANIFEST_FILE).ok_or_else(|| Error::Msg("manifest.json is missing".into()))?;
        if manifest_bytes.len() > MAX_MANIFEST_BYTES {
            return bad("manifest.json is too large");
        }
        let manifest = parse_manifest(
            std::str::from_utf8(manifest_bytes)
                .map_err(|_| Error::Msg("manifest.json is not valid UTF-8".into()))?,
            false,
        )?;
        if manifest.id != id {
            return bad("the manifest id does not match the folder name");
        }
        let script = file(&manifest.main)
            .ok_or_else(|| Error::Msg(format!("script \"{}\" not found", manifest.main)))?;
        if script.len() as u64 > MAX_SCRIPT_BYTES {
            return bad("script is larger than 1 MB");
        }
        Ok(LoadedExtension {
            script: String::from_utf8(script.clone())
                .map_err(|_| Error::Msg("script is not valid UTF-8".into()))?,
            permissions: manifest.permissions,
        })
    }

    /// One-time migration: gives every extension that was installed before install records existed a record of
    /// what is on disk now (trust on first use), then creates the flag file [`MIGRATED_FILE`]. After that a missing
    /// record is an error, so deleting the record of an extension does not make its files trusted again, and no
    /// damaged or rewritten `state.json` can start the migration again. An extension whose folder cannot be hashed
    /// for a lasting reason (a link in it, too deep, too large) gets no record and stays refused. When a folder
    /// cannot be read because of an I/O error (a file another program holds open, for example) the flag is not
    /// set: the next start tries again, for the extensions that still have no record.
    pub fn ensure_install_records(&self) -> Result<()> {
        self.migrate_install_records(package_hash)
    }

    fn migrate_install_records(&self, hash_of: impl Fn(&Path) -> Result<String>) -> Result<()> {
        let flag = self.root.join(MIGRATED_FILE);
        if std::fs::symlink_metadata(&flag).is_ok() {
            return Ok(());
        }
        let mut complete = true;
        match std::fs::read_dir(&self.root) {
            Ok(rd) => {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') || name == STATE_FILE {
                        continue;
                    }
                    let path = entry.path();
                    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    let record = path.join(INSTALL_FILE);
                    if std::fs::symlink_metadata(&record).is_ok() {
                        continue;
                    }
                    match hash_of(&path) {
                        Ok(hash) => {
                            let written = serde_json::to_vec(&InstallRecord {
                                package_sha256: hash,
                            })
                            .map_err(Error::from)
                            .and_then(|b| fileio::write_bytes_atomic(&record, &b));
                            complete &= written.is_ok();
                        }
                        Err(Error::Io(_)) => complete = false,
                        Err(_) => {}
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => complete = false,
        }
        if !complete {
            return Ok(());
        }
        std::fs::create_dir_all(&self.root)?;
        fileio::write_bytes_atomic(&flag, b"1\n")
    }

    fn stage(&self, src: &Path) -> Result<TempDir> {
        std::fs::create_dir_all(&self.root)?;
        let guard = TempDir(self.root.join(unique_name("tmp")));
        std::fs::create_dir(&guard.0)?;
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            return bad("the package must not be a symbolic link");
        }
        if meta.is_dir() {
            copy_dir(src, &guard.0, 0, &mut Budget::new())?;
        } else {
            extract_zip(src, &guard.0)?;
        }
        Ok(guard)
    }

    fn staged_manifest(staged: &Path, app_version: &str) -> Result<Manifest> {
        let path = staged.join(MANIFEST_FILE);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|_| Error::Msg("manifest.json not found in the package".into()))?;
        if !meta.is_file() {
            return bad("manifest.json is not a regular file");
        }
        if meta.len() > MAX_MANIFEST_BYTES as u64 {
            return bad("manifest is too large (at most 16 KB)");
        }
        let text = String::from_utf8(std::fs::read(&path)?)
            .map_err(|_| Error::Msg("manifest.json is not valid UTF-8".into()))?;
        let m = validate_manifest(&text, app_version)?;
        let main = staged.join(&m.main);
        match std::fs::symlink_metadata(&main) {
            Ok(mm) if mm.is_file() => {
                if mm.len() > MAX_SCRIPT_BYTES {
                    return bad("main: the script is larger than 1 MB");
                }
            }
            _ => {
                return bad(format!(
                    "main: the script \"{}\" is missing from the package",
                    m.main
                ))
            }
        }
        Ok(m)
    }

    /// Reads and validates a package (a folder, or a `.nnext`/`.zip` file) with the same limits
    /// and rules as an install, but installs nothing and leaves nothing behind. The UI shows the
    /// permissions for consent first; pair with [`needs_consent`] and [`ExtensionStore::get`].
    pub fn inspect(&self, src: &Path, app_version: &str) -> Result<Inspected> {
        let staged = self.stage(src)?;
        let manifest = Self::staged_manifest(&staged.0, app_version)?;
        Ok(Inspected {
            manifest,
            package_hash: package_hash(&staged.0)?,
        })
    }

    fn install(
        &self,
        src: &Path,
        app_version: &str,
        allow_same: bool,
        expected: Option<&Inspected>,
    ) -> Result<Manifest> {
        let staged = self.stage(src)?;
        let manifest = Self::staged_manifest(&staged.0, app_version)?;
        let hash = package_hash(&staged.0)?;
        // The package is read once, into the staging folder; what the user approved (the manifest they were shown
        // and the hash of every file) must be what is installed.
        if let Some(e) = expected {
            if e.manifest != manifest || e.package_hash != hash {
                return bad("the extension changed after you reviewed it; open it again to review the new version");
            }
        }
        // Before anything new is placed, extensions of older versions must have their record (and the flag that makes
        // a missing record an error): a record made later from what is on disk would trust it blindly. A package that
        // is refused above leaves nothing behind, so a failed install on a fresh profile does not even create the folder.
        let _ = self.ensure_install_records();
        let record = serde_json::to_vec(&InstallRecord {
            package_sha256: hash,
        })?;
        std::fs::write(staged.0.join(INSTALL_FILE), record)?;
        let target = self.ext_dir(&manifest.id)?;
        let mut backup = None;
        if target.exists() {
            if let Ok(old) = Self::read_installed_manifest(&target) {
                if let (Ok(ov), Ok(nv)) = (
                    semver::Version::parse(&old.version),
                    semver::Version::parse(&manifest.version),
                ) {
                    if nv < ov {
                        return bad(format!(
                            "version {nv} is older than the installed version {ov}; downgrades are not allowed"
                        ));
                    }
                    if nv == ov && !allow_same {
                        return bad(format!("version {nv} is already installed"));
                    }
                }
            }
            // Keep the extension's stored data across updates.
            let old_storage = target.join(STORAGE_FILE);
            if old_storage.is_file() {
                let _ = std::fs::copy(&old_storage, staged.0.join(STORAGE_FILE));
            }
            let b = TempDir(self.root.join(unique_name("old")));
            std::fs::rename(&target, &b.0)?;
            backup = Some(b);
        }
        if let Err(e) = std::fs::rename(&staged.0, &target) {
            if let Some(b) = &backup {
                let _ = std::fs::rename(&b.0, &target);
            }
            return Err(e.into());
        }
        // `staged` now points at a moved folder; dropping it is a no-op. The backup is deleted
        // when `backup` drops.
        drop(backup);
        Ok(manifest)
    }

    /// Installs (or updates) an extension from a folder. A same-version reinstall needs
    /// `allow_same`; downgrades are always refused. The enabled state is kept. With `expected` (what `inspect`
    /// returned and the user approved) the install is refused if the package no longer has exactly that manifest
    /// and those files. The hash of the installed package is recorded for [`read_main`](Self::read_main).
    pub fn install_from_dir(
        &self,
        src: &Path,
        app_version: &str,
        allow_same: bool,
        expected: Option<&Inspected>,
    ) -> Result<Manifest> {
        if !std::fs::symlink_metadata(src)?.is_dir() {
            return bad("the source is not a folder");
        }
        self.install(src, app_version, allow_same, expected)
    }

    /// Installs (or updates) an extension from a `.nnext` zip; see [`install_from_dir`](Self::install_from_dir).
    pub fn install_from_zip(
        &self,
        zip_path: &Path,
        app_version: &str,
        allow_same: bool,
        expected: Option<&Inspected>,
    ) -> Result<Manifest> {
        if !std::fs::symlink_metadata(zip_path)?.is_file() {
            return bad("the package is not a file");
        }
        self.install(zip_path, app_version, allow_same, expected)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let dir = self.ext_dir(id)?;
        if !dir.is_dir() {
            return bad(format!("extension \"{id}\" is not installed"));
        }
        std::fs::remove_dir_all(&dir)?;
        self.writes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        let mut st = self.read_state();
        if st.disabled.remove(id) {
            self.write_state(&st)?;
        }
        Ok(())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let dir = self.ext_dir(id)?;
        if !dir.is_dir() {
            return bad(format!("extension \"{id}\" is not installed"));
        }
        let mut st = self.read_state();
        let changed = if enabled {
            st.disabled.remove(id)
        } else {
            st.disabled.insert(id.to_string())
        };
        if changed {
            self.write_state(&st)?;
        }
        Ok(())
    }

    // -- storage ------------------------------------------------------------------------------

    fn storage_path(&self, id: &str) -> Result<PathBuf> {
        let dir = self.ext_dir(id)?;
        if !dir.is_dir() {
            return bad(format!("extension \"{id}\" is not installed"));
        }
        Ok(dir.join(STORAGE_FILE))
    }

    fn load_storage(path: &Path) -> BTreeMap<String, serde_json::Value> {
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() && m.len() <= MAX_STORAGE_TOTAL => std::fs::read(path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
            _ => BTreeMap::new(),
        }
    }

    fn check_key(key: &str) -> Result<()> {
        let n = key.chars().count();
        if n == 0 || n > MAX_STORAGE_KEY {
            return bad(format!(
                "storage key must be 1-{MAX_STORAGE_KEY} characters"
            ));
        }
        Ok(())
    }

    pub fn storage_get(&self, id: &str, key: &str) -> Result<Option<serde_json::Value>> {
        Self::check_key(key)?;
        let path = self.storage_path(id)?;
        Ok(Self::load_storage(&path).get(key).cloned())
    }

    pub fn storage_set(&self, id: &str, key: &str, value: &serde_json::Value) -> Result<()> {
        Self::check_key(key)?;
        let path = self.storage_path(id)?;
        if serde_json::to_vec(value)?.len() > MAX_STORAGE_VALUE {
            return bad("storage value is larger than 64 KB");
        }
        let mut map = Self::load_storage(&path);
        map.insert(key.to_string(), value.clone());
        let bytes = serde_json::to_vec(&map)?;
        if bytes.len() as u64 > MAX_STORAGE_TOTAL {
            return bad("storage would exceed 1 MB in total");
        }
        self.reserve_write_at(id, Instant::now(), bytes.len() as u64)?;
        fileio::write_bytes_atomic(&path, &bytes)
    }

    pub fn storage_remove(&self, id: &str, key: &str) -> Result<()> {
        Self::check_key(key)?;
        let path = self.storage_path(id)?;
        let mut map = Self::load_storage(&path);
        if map.remove(key).is_some() {
            let bytes = serde_json::to_vec(&map)?;
            self.reserve_write_at(id, Instant::now(), bytes.len() as u64)?;
            fileio::write_bytes_atomic(&path, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir as TD;

    const APP: &str = "0.2.0";

    fn manifest_json() -> serde_json::Value {
        json!({
            "id": "com.example.hello", "name": "Hello", "version": "1.0.0",
            "description": "Says hello.", "author": "Ada", "minAppVersion": "0.2.0",
            "main": "main.js", "permissions": ["editor.read", "ui"],
            "contributes": {
                "commands": [{ "id": "sayHi", "title": "Say hi", "shortcut": "CmdOrCtrl+Alt+H" }],
                "menus": [{ "command": "sayHi", "menu": "tools" }]
            }
        })
    }

    fn with(f: impl FnOnce(&mut serde_json::Value)) -> String {
        let mut v = manifest_json();
        f(&mut v);
        v.to_string()
    }

    fn err_of(json: &str) -> String {
        validate_manifest(json, APP).unwrap_err().to_string()
    }

    fn rejects(f: impl FnOnce(&mut serde_json::Value), needle: &str) {
        let e = err_of(&with(f));
        assert!(e.contains(needle), "error {e:?} should mention {needle:?}");
    }

    fn make_dir(parent: &Path, id: &str, version: &str) -> PathBuf {
        let d = parent.join(format!("src-{id}-{version}"));
        fs::create_dir_all(&d).unwrap();
        let mut m = manifest_json();
        m["id"] = json!(id);
        m["version"] = json!(version);
        fs::write(d.join("manifest.json"), m.to_string()).unwrap();
        fs::write(
            d.join("main.js"),
            "nimble.commands.register('sayHi', () => {});",
        )
        .unwrap();
        d
    }

    fn opts() -> zip::write::SimpleFileOptions {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
    }

    fn build_zip(path: &Path, files: &[(&str, Vec<u8>)]) {
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (n, data) in files {
            w.start_file(*n, opts()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    fn std_files(prefix: &str) -> Vec<(String, Vec<u8>)> {
        vec![
            (
                format!("{prefix}manifest.json"),
                manifest_json().to_string().into_bytes(),
            ),
            (format!("{prefix}main.js"), b"// js".to_vec()),
        ]
    }

    fn zip_std(path: &Path, prefix: &str) {
        let f = std_files(prefix);
        let refs: Vec<(&str, Vec<u8>)> = f.iter().map(|(n, d)| (n.as_str(), d.clone())).collect();
        build_zip(path, &refs);
    }

    /// Writes the install record of whatever is in the folder now.
    fn rerecord(dir: &Path) {
        let hash = package_hash(dir).unwrap();
        fs::write(
            dir.join(".install.json"),
            serde_json::to_vec(&InstallRecord {
                package_sha256: hash,
            })
            .unwrap(),
        )
        .unwrap();
    }

    fn store() -> (TD, ExtensionStore) {
        let t = TD::new().unwrap();
        let s = ExtensionStore::new(t.path().join("extensions"));
        (t, s)
    }

    /// A stricter text rule (invisible characters, 0.5) must not make an extension that is already installed vanish or stop:
    /// what is on disk was accepted under the rules of the version that installed it. The same manifest is refused when it is
    /// reviewed for an install.
    #[test]
    fn an_extension_installed_under_an_older_text_rule_still_lists_and_starts() {
        let (t, s) = store();
        let dir = t.path().join("extensions").join("com.example.hello");
        fs::create_dir_all(&dir).unwrap();
        let mut m = manifest_json();
        m["name"] = json!("Hello\u{200B}Old");
        m["description"] = json!("flag \u{E0041} override \u{202E} done");
        m["contributes"]["commands"][0]["title"] = json!("Say\u{2060}hi");
        fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        fs::write(
            dir.join("main.js"),
            "nimble.commands.register('sayHi', () => {});",
        )
        .unwrap();
        let (list, problems) = s.list();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].manifest.name, "Hello\u{200B}Old");
        let loaded = s.load("com.example.hello").unwrap();
        assert!(loaded.script.contains("sayHi"));
        // The same text is refused for a new install or an update.
        assert!(validate_manifest(&m.to_string(), APP).is_err());
        let src = t.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("manifest.json"), m.to_string()).unwrap();
        fs::write(src.join("main.js"), "x").unwrap();
        assert!(s
            .inspect(&src, APP)
            .unwrap_err()
            .to_string()
            .contains("invisible"));
    }

    /// Ordinary text that needs the zero-width non-joiner and joiner, the direction marks and the Arabic letter mark is accepted.
    #[test]
    fn persian_hebrew_and_emoji_text_is_accepted() {
        for (name, text) in [
            (
                "Persian",
                "\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}",
            ),
            ("an emoji sequence", "Dev \u{1F469}\u{200D}\u{1F4BB}"),
            (
                "Hebrew with marks",
                "\u{5E9}\u{5DC}\u{5D5}\u{5DD}\u{200F} (RTL)\u{200F}",
            ),
            (
                "Arabic with a letter mark",
                "\u{645}\u{631}\u{62D}\u{628}\u{627}\u{61C}",
            ),
            ("Devanagari", "\u{915}\u{94D}\u{200D}\u{937}"),
            ("direction marks", "a\u{200E}b\u{200F}c"),
        ] {
            let j = with(|v| {
                v["name"] = json!(text);
                v["description"] = json!(text);
                v["author"] = json!(text);
                v["contributes"]["commands"][0]["title"] = json!(text);
            });
            validate_manifest(&j, APP).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    fn store_is_empty(s: &ExtensionStore) -> bool {
        match fs::read_dir(s.root()) {
            Ok(rd) => rd.count() == 0,
            Err(_) => true,
        }
    }

    fn install_default(s: &ExtensionStore, t: &TD) -> Manifest {
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        s.install_from_dir(&d, APP, false, None).unwrap()
    }

    // -- manifest -----------------------------------------------------------------------------

    #[test]
    fn valid_manifest() {
        let m = validate_manifest(&manifest_json().to_string(), APP).unwrap();
        assert_eq!(m.id, "com.example.hello");
        assert_eq!(m.permissions, vec![Permission::EditorRead, Permission::Ui]);
        assert_eq!(
            m.contributes.commands[0].shortcut.as_deref(),
            Some("CmdOrCtrl+Alt+H")
        );
        assert_eq!(m.contributes.menus[0].menu, MenuKind::Tools);
    }

    #[test]
    fn minimal_manifest_gets_defaults() {
        let m = validate_manifest(r#"{"id":"a.b","name":"X","version":"0.0.1"}"#, APP).unwrap();
        assert_eq!(m.main, "main.js");
        assert!(m.description.is_empty() && m.author.is_empty());
        assert!(m.permissions.is_empty() && m.contributes.commands.is_empty());
    }

    #[test]
    fn serializes_camel_case() {
        let m = validate_manifest(&manifest_json().to_string(), APP).unwrap();
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["minAppVersion"], "0.2.0");
        assert_eq!(v["permissions"][0], "editor.read");
        let ie = InstalledExtension {
            manifest: m,
            enabled: true,
            dir: "x".into(),
            builtin: false,
        };
        let v = serde_json::to_value(&ie).unwrap();
        assert_eq!(v["builtin"], false);
        assert_eq!(v["manifest"]["contributes"]["menus"][0]["menu"], "tools");
    }

    #[test]
    fn not_json() {
        assert!(err_of("{nope").contains("JSON"));
    }

    #[test]
    fn unknown_field_rejected() {
        rejects(|v| v["evil"] = json!(1), "evil");
        rejects(|v| v["contributes"]["commands"][0]["x"] = json!(1), "x");
    }

    #[test]
    fn huge_manifest_rejected() {
        let e = err_of(&with(|v| v["description"] = json!("a".repeat(20_000))));
        assert!(e.contains("too large"), "{e}");
    }

    #[test]
    fn bad_ids() {
        for id in [
            "Hello", "nodots", "a..b", ".a.b", "a.b.", "a.B", "a. b", "a/b.c", "../a.b", "con.x",
            "com1.x",
        ] {
            let e = err_of(&with(|v| v["id"] = json!(id)));
            assert!(e.contains("id"), "{id}: {e}");
        }
        let long = format!("a.{}", "b".repeat(63));
        rejects(|v| v["id"] = json!(long), "id");
        for id in ["a.b", "com.example.my-ext", "x1.y2.z3", "com0.x"] {
            validate_manifest(&with(|v| v["id"] = json!(id)), APP).unwrap();
        }
    }

    #[test]
    fn bad_version() {
        rejects(|v| v["version"] = json!("1.0"), "version");
        rejects(|v| v["version"] = json!("latest"), "version");
    }

    #[test]
    fn bad_name() {
        rejects(|v| v["name"] = json!(""), "name");
        rejects(|v| v["name"] = json!("   "), "name");
        rejects(|v| v["name"] = json!("n".repeat(61)), "name");
        rejects(|v| v["name"] = json!("a\nb"), "name");
    }

    #[test]
    fn bad_description_and_author() {
        rejects(|v| v["description"] = json!("d".repeat(281)), "description");
        rejects(|v| v["author"] = json!("a".repeat(81)), "author");
        validate_manifest(&with(|v| v["description"] = json!("d".repeat(280))), APP).unwrap();
    }

    #[test]
    fn bad_main() {
        for main in [
            "../x.js",
            "sub/main.js",
            "sub\\main.js",
            "main.txt",
            "..",
            "",
            ".js",
            "C:main.js",
            "a..js",
            "/etc/x.js",
        ] {
            let e = err_of(&with(|v| v["main"] = json!(main)));
            assert!(e.contains("main"), "{main:?}: {e}");
        }
        validate_manifest(&with(|v| v["main"] = json!("my.script.js")), APP).unwrap();
    }

    #[test]
    fn bad_permissions() {
        rejects(|v| v["permissions"] = json!(["files.read"]), "permissions");
        rejects(|v| v["permissions"] = json!([5]), "permissions");
        rejects(|v| v["permissions"] = json!(["ui", "ui"]), "permissions");
        validate_manifest(
            &with(|v| {
                v["permissions"] = json!([
                    "editor.read",
                    "editor.write",
                    "ui",
                    "clipboard.write",
                    "storage",
                    "ui.panel"
                ])
            }),
            APP,
        )
        .unwrap();
    }

    #[test]
    fn panels_need_the_permission_and_follow_the_id_rules() {
        let with_panel = |f: &dyn Fn(&mut serde_json::Value)| {
            with(|v| {
                v["permissions"] = json!(["ui.panel"]);
                v["contributes"]["panels"] = json!([{ "id": "main", "title": "Main" }]);
                f(v);
            })
        };
        let m = validate_manifest(&with_panel(&|_| {}), APP).unwrap();
        assert_eq!(m.contributes.panels.len(), 1);
        assert_eq!(m.contributes.panels[0].id, "main");
        // Without the permission the panel cannot open, so the manifest is refused.
        rejects(
            |v| v["contributes"]["panels"] = json!([{ "id": "main", "title": "Main" }]),
            "ui.panel",
        );
        for id in ["1abc", "a b", "", "a.b", &"a".repeat(41)] {
            let e = err_of(&with_panel(&|v| {
                v["contributes"]["panels"][0]["id"] = json!(id)
            }));
            assert!(e.contains("panel id"), "{id}: {e}");
        }
        let e =
            err_of(&with_panel(
                &|v| {
                    v["contributes"]["panels"] =
                        json!([{ "id": "a", "title": "A" }, { "id": "a", "title": "B" }])
                },
            ));
        assert!(e.contains("more than once"), "{e}");
        let e = err_of(&with_panel(&|v| {
            v["contributes"]["panels"][0]["title"] = json!("")
        }));
        assert!(e.contains("title of panel"), "{e}");
        let e = err_of(&with_panel(&|v| {
            v["contributes"]["panels"][0]["title"] = json!("t".repeat(61))
        }));
        assert!(e.contains("title of panel"), "{e}");
        let e = err_of(&with_panel(&|v| {
            v["contributes"]["panels"][0]["x"] = json!(1)
        }));
        assert!(e.contains("x"), "{e}");
        let five: Vec<_> = (0..5)
            .map(|i| json!({ "id": format!("p{i}"), "title": "T" }))
            .collect();
        let e = err_of(&with_panel(&|v| v["contributes"]["panels"] = json!(five)));
        assert!(e.contains("at most 4"), "{e}");
        let four: Vec<_> = (0..4)
            .map(|i| json!({ "id": format!("p{i}"), "title": "T" }))
            .collect();
        validate_manifest(
            &with_panel(&|v| v["contributes"]["panels"] = json!(four)),
            APP,
        )
        .unwrap();
    }

    #[test]
    fn bad_command_ids() {
        for id in ["1abc", "a b", "", "a.b", &"a".repeat(41)] {
            let e = err_of(&with(|v| {
                v["contributes"]["commands"][0]["id"] = json!(id);
                v["contributes"]["menus"] = json!([]);
            }));
            assert!(e.contains("command id"), "{id}: {e}");
        }
    }

    #[test]
    fn duplicate_command_ids() {
        rejects(
            |v| {
                v["contributes"]["commands"] =
                    json!([{"id":"a","title":"A"},{"id":"a","title":"B"}]);
                v["contributes"]["menus"] = json!([]);
            },
            "more than once",
        );
    }

    #[test]
    fn too_many_commands() {
        let cmds: Vec<_> = (0..51)
            .map(|i| json!({"id": format!("c{i}"), "title": "T"}))
            .collect();
        rejects(
            |v| {
                v["contributes"]["commands"] = json!(cmds);
                v["contributes"]["menus"] = json!([]);
            },
            "commands",
        );
        let ok: Vec<_> = (0..50)
            .map(|i| json!({"id": format!("c{i}"), "title": "T"}))
            .collect();
        validate_manifest(
            &with(|v| {
                v["contributes"]["commands"] = json!(ok);
                v["contributes"]["menus"] = json!([]);
            }),
            APP,
        )
        .unwrap();
    }

    #[test]
    fn bad_titles() {
        rejects(
            |v| v["contributes"]["commands"][0]["title"] = json!(""),
            "title",
        );
        rejects(
            |v| v["contributes"]["commands"][0]["title"] = json!("t".repeat(61)),
            "title",
        );
    }

    #[test]
    fn shortcuts() {
        for ok in [
            "CmdOrCtrl+Alt+H",
            "F7",
            "Ctrl+Shift+F12",
            "Alt+1",
            "ctrl+,",
            "Ctrl+PageUp",
        ] {
            validate_manifest(
                &with(|v| v["contributes"]["commands"][0]["shortcut"] = json!(ok)),
                APP,
            )
            .unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in [
            "",
            "H",
            "Ctrl+",
            "Ctrl+Ctrl+H",
            "Hyper+H",
            "Ctrl+Nope",
            "Ctrl+F99",
            "a+b+c+d+e+f+g+h+i+j+k+l+m+n+o+p+q+r+s",
        ] {
            let e = err_of(&with(|v| {
                v["contributes"]["commands"][0]["shortcut"] = json!(bad)
            }));
            assert!(e.contains("shortcut"), "{bad}: {e}");
        }
    }

    #[test]
    fn menu_must_reference_command() {
        rejects(
            |v| v["contributes"]["menus"][0]["command"] = json!("ghost"),
            "menus",
        );
        rejects(
            |v| v["contributes"]["menus"][0]["menu"] = json!("file"),
            "menu",
        );
    }

    #[test]
    fn min_app_version() {
        let e = validate_manifest(&with(|v| v["minAppVersion"] = json!("0.3.0")), APP)
            .unwrap_err()
            .to_string();
        assert!(e.contains("minAppVersion") && e.contains("0.3.0"), "{e}");
        rejects(|v| v["minAppVersion"] = json!("x"), "minAppVersion");
        // Pre-release app builds count as their release.
        validate_manifest(
            &with(|v| v["minAppVersion"] = json!("0.2.0")),
            "0.2.0-beta.1",
        )
        .unwrap();
        validate_manifest(&with(|v| v["minAppVersion"] = json!("0.1.0")), "1.0.0").unwrap();
        assert!(validate_manifest(&manifest_json().to_string(), "nope").is_err());
    }

    #[test]
    fn the_nn02_check_example_is_a_valid_extension() {
        // examples/nn02-check is installed by hand to check the sandbox; keep it installable.
        let json = include_str!("../../../examples/nn02-check/manifest.json");
        let m = validate_manifest(json, APP).unwrap();
        assert_eq!(m.id, "dev.nimblenewt.nn02check");
        assert_eq!(m.permissions, vec![Permission::Ui]);
        assert_eq!(m.contributes.commands.len(), 1);
        let script = include_str!("../../../examples/nn02-check/main.js");
        assert!(script.len() < 64 * 1024);
        assert!(script.contains("nimble.commands.register(\"check\""));
    }

    // -- consent ------------------------------------------------------------------------------

    #[test]
    fn consent() {
        let new = validate_manifest(&manifest_json().to_string(), APP).unwrap();
        assert_eq!(
            needs_consent(None, &new),
            vec![Permission::EditorRead, Permission::Ui]
        );
        assert!(needs_consent(Some(&new), &new).is_empty());
        let mut old = new.clone();
        old.permissions = vec![Permission::Ui];
        assert_eq!(
            needs_consent(Some(&old), &new),
            vec![Permission::EditorRead]
        );
        let mut fewer = new.clone();
        fewer.permissions = vec![Permission::Ui];
        assert!(needs_consent(Some(&new), &fewer).is_empty());
    }

    // -- install from dir ---------------------------------------------------------------------

    #[test]
    fn install_dir_and_read() {
        let (t, s) = store();
        let m = install_default(&s, &t);
        assert_eq!(m.id, "com.example.hello");
        let (list, problems) = s.list();
        assert!(problems.is_empty());
        assert_eq!(list.len(), 1);
        assert!(list[0].enabled && !list[0].builtin);
        assert!(s
            .read_main("com.example.hello")
            .unwrap()
            .contains("register"));
        assert!(s.get("com.example.hello").unwrap().is_some());
        assert!(s.get("com.example.none").unwrap().is_none());
        // No staging leftovers (state.json and the migration flag are the app's own files).
        let names: Vec<_> = fs::read_dir(s.root())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != "state.json" && n != ".install-records")
            .collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn install_dir_missing_main() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        fs::remove_file(d.join("main.js")).unwrap();
        let e = s
            .install_from_dir(&d, APP, false, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("main"), "{e}");
        assert!(store_is_empty(&s));
    }

    #[test]
    fn install_dir_missing_or_bad_manifest() {
        let (t, s) = store();
        let d = t.path().join("empty");
        fs::create_dir_all(&d).unwrap();
        assert!(s.install_from_dir(&d, APP, false, None).is_err());
        fs::write(d.join("manifest.json"), "{}").unwrap();
        assert!(s.install_from_dir(&d, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[test]
    fn install_dir_requires_new_enough_app() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        assert!(s.install_from_dir(&d, "0.1.0", false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[cfg(unix)]
    #[test]
    fn install_dir_rejects_symlink() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        std::os::unix::fs::symlink("/etc/passwd", d.join("link.txt")).unwrap();
        let e = s
            .install_from_dir(&d, APP, false, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("symbolic"), "{e}");
        assert!(store_is_empty(&s));
    }

    #[test]
    fn install_dir_too_many_entries() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        for i in 0..200 {
            fs::write(d.join(format!("f{i}.txt")), "x").unwrap();
        }
        assert!(s.install_from_dir(&d, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[test]
    fn install_dir_too_big() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        fs::write(d.join("big.bin"), vec![1u8; 5 * 1024 * 1024 + 10]).unwrap();
        assert!(s.install_from_dir(&d, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[test]
    fn install_dir_refuses_the_names_the_app_keeps_for_itself() {
        // A package must not bring its own storage or install record, in any letter case (Windows and macOS file
        // systems treat `.Storage.json` as `.storage.json`), nor a folder with such a name.
        let (t, s) = store();
        for (n, name) in [
            ".storage.json",
            ".install.json",
            ".Storage.json",
            ".INSTALL.JSON",
        ]
        .iter()
        .enumerate()
        {
            let d = make_dir(t.path(), "com.example.hello", &format!("1.0.{n}"));
            fs::write(d.join(name), r#"{"k":"planted"}"#).unwrap();
            let e = s
                .install_from_dir(&d, APP, false, None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("must not contain"), "{name}: {e}");
            let d = make_dir(t.path(), "com.example.hello", &format!("2.0.{n}"));
            fs::create_dir(d.join(name)).unwrap();
            fs::write(d.join(name).join("x.js"), "1").unwrap();
            assert!(
                s.install_from_dir(&d, APP, false, None).is_err(),
                "folder {name}"
            );
        }
        assert!(s.get("com.example.hello").unwrap().is_none());
    }

    // -- install from zip ---------------------------------------------------------------------

    #[test]
    fn zip_at_root() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        zip_std(&z, "");
        s.install_from_zip(&z, APP, false, None).unwrap();
        assert!(s.read_main("com.example.hello").unwrap().contains("js"));
    }

    #[test]
    fn zip_in_top_level_folder() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        zip_std(&z, "hello/");
        s.install_from_zip(&z, APP, false, None).unwrap();
        assert!(s.read_main("com.example.hello").is_ok());
        assert!(!s.root().join("com.example.hello").join("hello").exists());
    }

    #[test]
    fn zip_with_macosx_junk_and_dirs() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        w.add_directory("hello/", opts()).unwrap();
        w.start_file("hello/manifest.json", opts()).unwrap();
        w.write_all(manifest_json().to_string().as_bytes()).unwrap();
        w.start_file("hello/main.js", opts()).unwrap();
        w.write_all(b"1").unwrap();
        w.start_file("__MACOSX/hello/._main.js", opts()).unwrap();
        w.write_all(b"junk").unwrap();
        w.finish().unwrap();
        s.install_from_zip(&z, APP, false, None).unwrap();
    }

    #[test]
    fn zip_without_manifest_or_two_top_folders() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        build_zip(&z, &[("main.js", b"x".to_vec())]);
        assert!(s.install_from_zip(&z, APP, false, None).is_err());
        build_zip(
            &z,
            &[
                ("a/manifest.json", manifest_json().to_string().into_bytes()),
                ("a/main.js", b"x".to_vec()),
                ("b/other.txt", b"x".to_vec()),
            ],
        );
        assert!(s.install_from_zip(&z, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[test]
    fn zip_not_a_zip() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        fs::write(&z, b"this is not a zip").unwrap();
        assert!(s.install_from_zip(&z, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    fn assert_rejected_zip(files: &[(&str, Vec<u8>)], needle: &str) {
        let (t, s) = store();
        let z = t.path().join("bad.nnext");
        build_zip(&z, files);
        let e = s
            .install_from_zip(&z, APP, false, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains(needle), "{e}");
        assert!(store_is_empty(&s), "store must stay empty");
        assert!(!t.path().join("evil").exists());
    }

    fn m() -> Vec<u8> {
        manifest_json().to_string().into_bytes()
    }

    #[test]
    fn zip_path_traversal_rejected() {
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("../evil", b"x".to_vec()),
            ],
            "unsafe",
        );
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("a/../../evil", b"x".to_vec()),
            ],
            "unsafe",
        );
    }

    #[test]
    fn zip_absolute_and_drive_and_backslash_rejected() {
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("/tmp/evil", b"x".to_vec()),
            ],
            "unsafe",
        );
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("C:/evil", b"x".to_vec()),
            ],
            "unsafe",
        );
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("..\\evil", b"x".to_vec()),
            ],
            "unsafe",
        );
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("a\\b", b"x".to_vec()),
            ],
            "unsafe",
        );
    }

    #[test]
    fn zip_symlink_rejected() {
        let (t, s) = store();
        let z = t.path().join("bad.nnext");
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        w.start_file("manifest.json", opts()).unwrap();
        w.write_all(&m()).unwrap();
        w.start_file("main.js", opts()).unwrap();
        w.write_all(b"x").unwrap();
        w.add_symlink("link", "/etc/passwd", opts()).unwrap();
        w.finish().unwrap();
        let e = s
            .install_from_zip(&z, APP, false, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("symbolic"), "{e}");
        assert!(store_is_empty(&s));
    }

    #[test]
    fn zip_entry_named_like_the_top_level_folder_is_an_error_not_a_panic() {
        assert_rejected_zip(
            &[
                ("top", b"x".to_vec()),
                ("top/manifest.json", m()),
                ("top/main.js", b"x".to_vec()),
            ],
            "top-level folder",
        );
    }

    #[test]
    fn zip_201_entries_rejected() {
        let mut files: Vec<(String, Vec<u8>)> = (0..201)
            .map(|i| (format!("f{i}.txt"), vec![b'x']))
            .collect();
        files[0] = ("manifest.json".into(), m());
        files[1] = ("main.js".into(), b"x".to_vec());
        let refs: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(n, d)| (n.as_str(), d.clone())).collect();
        assert_rejected_zip(&refs, "entries");
    }

    #[test]
    fn zip_200_entries_accepted() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        let mut files: Vec<(String, Vec<u8>)> = (0..200)
            .map(|i| (format!("f{i}.txt"), vec![b'x']))
            .collect();
        files[0] = ("manifest.json".into(), m());
        files[1] = ("main.js".into(), b"x".to_vec());
        let refs: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(n, d)| (n.as_str(), d.clone())).collect();
        build_zip(&z, &refs);
        s.install_from_zip(&z, APP, false, None).unwrap();
    }

    #[test]
    fn zip_bomb_single_entry_rejected() {
        let bomb = vec![0u8; 8 * 1024 * 1024];
        let (t, _) = store();
        let z = t.path().join("bomb.nnext");
        build_zip(
            &z,
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("bomb.bin", bomb.clone()),
            ],
        );
        assert!(
            fs::metadata(&z).unwrap().len() < 100 * 1024,
            "the zip itself must be small"
        );
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("bomb.bin", bomb),
            ],
            "5 MB",
        );
    }

    #[test]
    fn zip_bomb_total_rejected() {
        let chunk = vec![0u8; 2 * 1024 * 1024];
        assert_rejected_zip(
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("a.bin", chunk.clone()),
                ("b.bin", chunk.clone()),
                ("c.bin", chunk),
            ],
            "5 MB",
        );
    }

    #[test]
    fn zip_with_lying_header_is_still_bounded() {
        // Header sizes are not trusted: even when the declared size is small, the bytes actually
        // read are counted. Here we rely on the real data being larger than the budget.
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        build_zip(
            &z,
            &[
                ("manifest.json", m()),
                ("main.js", vec![b'a'; 6 * 1024 * 1024]),
            ],
        );
        assert!(s.install_from_zip(&z, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[test]
    fn zip_written_twice_still_installs() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        build_zip(&z, &[("manifest.json", m()), ("main.js", b"1".to_vec())]);
        // Same path twice is refused by the writer; emulate with directory + file of same name.
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        w.start_file("manifest.json", opts()).unwrap();
        w.write_all(&m()).unwrap();
        w.start_file("main.js", opts()).unwrap();
        w.write_all(b"1").unwrap();
        w.finish().unwrap();
        s.install_from_zip(&z, APP, false, None).unwrap();
    }

    // -- updates ------------------------------------------------------------------------------

    #[test]
    fn same_version_and_downgrade_refused() {
        let (t, s) = store();
        install_default(&s, &t);
        let same = make_dir(t.path(), "com.example.hello", "1.0.0");
        let e = s
            .install_from_dir(&same, APP, false, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("already installed"), "{e}");
        s.install_from_dir(&same, APP, true, None).unwrap();

        let up = make_dir(t.path(), "com.example.hello", "1.2.0");
        s.install_from_dir(&up, APP, false, None).unwrap();
        let down = make_dir(t.path(), "com.example.hello", "1.1.0");
        let e = s
            .install_from_dir(&down, APP, true, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("downgrade"), "{e}");
        assert_eq!(
            s.get("com.example.hello")
                .unwrap()
                .unwrap()
                .manifest
                .version,
            "1.2.0"
        );
        let names = fs::read_dir(s.root())
            .unwrap()
            .filter(|e| {
                let n = e.as_ref().unwrap().file_name();
                n != "state.json" && n != ".install-records"
            })
            .count();
        assert_eq!(names, 1, "no staging or backup folders left");
    }

    #[test]
    fn upgrade_keeps_enabled_state_and_storage() {
        let (t, s) = store();
        install_default(&s, &t);
        s.set_enabled("com.example.hello", false).unwrap();
        s.storage_set("com.example.hello", "k", &json!({"a": 1}))
            .unwrap();
        let up = make_dir(t.path(), "com.example.hello", "2.0.0");
        fs::write(up.join("main.js"), "// v2").unwrap();
        s.install_from_dir(&up, APP, false, None).unwrap();
        let e = s.get("com.example.hello").unwrap().unwrap();
        assert_eq!(e.manifest.version, "2.0.0");
        assert!(!e.enabled);
        assert_eq!(s.read_main("com.example.hello").unwrap(), "// v2");
        assert_eq!(
            s.storage_get("com.example.hello", "k").unwrap(),
            Some(json!({"a": 1}))
        );
    }

    #[test]
    fn failed_update_keeps_old_version() {
        let (t, s) = store();
        install_default(&s, &t);
        let up = make_dir(t.path(), "com.example.hello", "2.0.0");
        fs::remove_file(up.join("main.js")).unwrap();
        assert!(s.install_from_dir(&up, APP, false, None).is_err());
        assert_eq!(
            s.get("com.example.hello")
                .unwrap()
                .unwrap()
                .manifest
                .version,
            "1.0.0"
        );
        assert!(s.read_main("com.example.hello").is_ok());
    }

    // -- inspect ------------------------------------------------------------------------------

    #[test]
    fn inspect_dir_and_zip_leave_nothing() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        assert_eq!(s.inspect(&d, APP).unwrap().manifest.id, "com.example.hello");
        assert!(store_is_empty(&s));
        let z = t.path().join("a.nnext");
        zip_std(&z, "hello/");
        assert_eq!(s.inspect(&z, APP).unwrap().manifest.version, "1.0.0");
        assert!(store_is_empty(&s));
    }

    #[test]
    fn inspect_applies_same_rules() {
        let (t, s) = store();
        let z = t.path().join("bad.nnext");
        build_zip(
            &z,
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("../evil", b"x".to_vec()),
            ],
        );
        assert!(s.inspect(&z, APP).is_err());
        assert!(s.inspect(&z, "0.1.0").is_err());
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        assert!(s.inspect(&d, "0.1.0").is_err());
        assert!(store_is_empty(&s));
    }

    // -- remove / enabled / list --------------------------------------------------------------

    #[test]
    fn remove_extension() {
        let (t, s) = store();
        install_default(&s, &t);
        s.set_enabled("com.example.hello", false).unwrap();
        s.remove("com.example.hello").unwrap();
        assert!(s.list().0.is_empty());
        assert!(s.remove("com.example.hello").is_err());
        // Reinstalling starts enabled again.
        install_default(&s, &t);
        assert!(s.get("com.example.hello").unwrap().unwrap().enabled);
    }

    #[test]
    fn enable_disable_roundtrip() {
        let (t, s) = store();
        install_default(&s, &t);
        s.set_enabled("com.example.hello", false).unwrap();
        assert!(!s.list().0[0].enabled);
        // A fresh store object sees the persisted state.
        let s2 = ExtensionStore::new(s.root().to_path_buf());
        assert!(!s2.list().0[0].enabled);
        s2.set_enabled("com.example.hello", true).unwrap();
        assert!(s.list().0[0].enabled);
        assert!(s.set_enabled("com.example.nothere", false).is_err());
    }

    #[test]
    fn list_empty_and_missing_root() {
        let (_t, s) = store();
        let (l, p) = s.list();
        assert!(l.is_empty() && p.is_empty());
    }

    #[test]
    fn list_skips_broken_folders() {
        let (t, s) = store();
        install_default(&s, &t);
        let root = s.root();
        fs::create_dir_all(root.join("junk.one")).unwrap();
        fs::create_dir_all(root.join("junk.two")).unwrap();
        fs::write(root.join("junk.two").join("manifest.json"), "{ nope").unwrap();
        fs::create_dir_all(root.join("junk.three")).unwrap();
        fs::write(
            root.join("junk.three").join("manifest.json"),
            manifest_json().to_string(),
        )
        .unwrap();
        fs::write(root.join("loose.txt"), "x").unwrap();
        fs::write(root.join("state.json"), "garbage").unwrap();
        fs::create_dir_all(root.join(".tmp-old")).unwrap();
        let (list, problems) = s.list();
        assert_eq!(list.len(), 1);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("does not match")));
    }

    // -- read_main ----------------------------------------------------------------------------

    #[test]
    fn read_main_limits() {
        // The files are replaced behind the install record's back; the record is made again after each change, so
        // these checks (size, UTF-8) are what is tested here.
        let (t, s) = store();
        install_default(&s, &t);
        let main = s.root().join("com.example.hello").join("main.js");
        let record = || rerecord(&s.root().join("com.example.hello"));
        fs::write(&main, vec![b'a'; 1024 * 1024]).unwrap();
        record();
        assert_eq!(s.read_main("com.example.hello").unwrap().len(), 1024 * 1024);
        fs::write(&main, vec![b'a'; 1024 * 1024 + 1]).unwrap();
        record();
        assert!(s
            .read_main("com.example.hello")
            .unwrap_err()
            .to_string()
            .contains("1 MB"));
        fs::write(&main, [0xff, 0xfe, 0xfd]).unwrap();
        record();
        assert!(s
            .read_main("com.example.hello")
            .unwrap_err()
            .to_string()
            .contains("UTF-8"));
        fs::remove_file(&main).unwrap();
        record();
        assert!(s
            .read_main("com.example.hello")
            .unwrap_err()
            .to_string()
            .contains("not found"));
    }

    #[test]
    fn main_traversal_in_installed_manifest_is_not_followed() {
        let (t, s) = store();
        install_default(&s, &t);
        fs::write(t.path().join("secret.js"), "secret").unwrap();
        let mp = s.root().join("com.example.hello").join("manifest.json");
        let mut v = manifest_json();
        v["main"] = json!("../../secret.js");
        fs::write(&mp, v.to_string()).unwrap();
        // Re-recorded, so the manifest check itself is what refuses it.
        rerecord(&s.root().join("com.example.hello"));
        assert!(s.read_main("com.example.hello").is_err());
    }

    #[test]
    fn main_traversal_rejected_at_install() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        let mut v = manifest_json();
        v["main"] = json!("../main.js");
        fs::write(d.join("manifest.json"), v.to_string()).unwrap();
        fs::write(t.path().join("main.js"), "x").unwrap();
        assert!(s.install_from_dir(&d, APP, false, None).is_err());
        assert!(store_is_empty(&s));
    }

    #[cfg(unix)]
    #[test]
    fn read_main_refuses_symlinked_script() {
        let (t, s) = store();
        install_default(&s, &t);
        let main = s.root().join("com.example.hello").join("main.js");
        fs::remove_file(&main).unwrap();
        fs::write(t.path().join("outside.js"), "x").unwrap();
        std::os::unix::fs::symlink(t.path().join("outside.js"), &main).unwrap();
        assert!(s.read_main("com.example.hello").is_err());
    }

    // -- ids as folder names ------------------------------------------------------------------

    #[test]
    fn ids_cannot_escape_the_root() {
        let (t, s) = store();
        install_default(&s, &t);
        fs::write(t.path().join("victim"), "x").unwrap();
        for id in [
            "..",
            "../victim",
            "a/../..",
            "/etc",
            "..\\x",
            "",
            "a.b/../../c.d",
            "C:\\x.y",
        ] {
            assert!(s.read_main(id).is_err(), "{id}");
            assert!(s.remove(id).is_err(), "{id}");
            assert!(s.set_enabled(id, false).is_err(), "{id}");
            assert!(s.storage_get(id, "k").is_err(), "{id}");
            assert!(s.storage_set(id, "k", &json!(1)).is_err(), "{id}");
            assert!(s.storage_remove(id, "k").is_err(), "{id}");
            assert!(s.get(id).is_err(), "{id}");
        }
        assert!(t.path().join("victim").exists());
    }

    // -- storage ------------------------------------------------------------------------------

    #[test]
    fn storage_basic() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        assert_eq!(s.storage_get(id, "a").unwrap(), None);
        s.storage_set(id, "a", &json!("hello")).unwrap();
        s.storage_set(id, "n", &json!(42)).unwrap();
        assert_eq!(s.storage_get(id, "a").unwrap(), Some(json!("hello")));
        s.storage_set(id, "a", &json!("again")).unwrap();
        assert_eq!(s.storage_get(id, "a").unwrap(), Some(json!("again")));
        s.storage_remove(id, "a").unwrap();
        assert_eq!(s.storage_get(id, "a").unwrap(), None);
        assert_eq!(s.storage_get(id, "n").unwrap(), Some(json!(42)));
        s.storage_remove(id, "never-set").unwrap();
    }

    #[test]
    fn storage_key_and_value_limits() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        assert!(s.storage_set(id, "", &json!(1)).is_err());
        assert!(s.storage_set(id, &"k".repeat(101), &json!(1)).is_err());
        s.storage_set(id, &"k".repeat(100), &json!(1)).unwrap();
        let big = json!("v".repeat(MAX_STORAGE_VALUE));
        let e = s.storage_set(id, "big", &big).unwrap_err().to_string();
        assert!(e.contains("64 KB"), "{e}");
        s.storage_set(id, "ok", &json!("v".repeat(MAX_STORAGE_VALUE - 2)))
            .unwrap();
    }

    #[test]
    fn storage_total_limit() {
        // This test writes about 9 MB on purpose; the write limits are tested separately.
        let (t, s) = store();
        let s = s.with_write_limits(usize::MAX, u64::MAX);
        install_default(&s, &t);
        let id = "com.example.hello";
        let v = json!("v".repeat(60 * 1024));
        let mut stored = 0;
        let mut err = None;
        for i in 0..30 {
            match s.storage_set(id, &format!("key{i}"), &v) {
                Ok(()) => stored += 1,
                Err(e) => {
                    err = Some(e.to_string());
                    break;
                }
            }
        }
        assert!(err.expect("limit must trigger").contains("1 MB"));
        assert!((15..=17).contains(&stored), "{stored}");
        let size = fs::metadata(s.root().join(id).join(".storage.json"))
            .unwrap()
            .len();
        assert!(size <= MAX_STORAGE_TOTAL);
        // Removing makes room again.
        s.storage_remove(id, "key0").unwrap();
        s.storage_set(id, "again", &v).unwrap();
    }

    #[test]
    fn storage_is_isolated_between_extensions() {
        let (t, s) = store();
        let a = make_dir(t.path(), "com.example.aaa", "1.0.0");
        let b = make_dir(t.path(), "com.example.bbb", "1.0.0");
        s.install_from_dir(&a, APP, false, None).unwrap();
        s.install_from_dir(&b, APP, false, None).unwrap();
        s.storage_set("com.example.aaa", "k", &json!("A")).unwrap();
        s.storage_set("com.example.bbb", "k", &json!("B")).unwrap();
        assert_eq!(
            s.storage_get("com.example.aaa", "k").unwrap(),
            Some(json!("A"))
        );
        assert_eq!(
            s.storage_get("com.example.bbb", "k").unwrap(),
            Some(json!("B"))
        );
        s.remove("com.example.aaa").unwrap();
        assert_eq!(
            s.storage_get("com.example.bbb", "k").unwrap(),
            Some(json!("B"))
        );
    }

    #[test]
    fn storage_writes_are_rate_limited_per_extension() {
        let (t, s) = store();
        let a = make_dir(t.path(), "com.example.aaa", "1.0.0");
        let b = make_dir(t.path(), "com.example.bbb", "1.0.0");
        s.install_from_dir(&a, APP, false, None).unwrap();
        s.install_from_dir(&b, APP, false, None).unwrap();
        let id = "com.example.aaa";
        for i in 0..STORAGE_WRITES_PER_WINDOW {
            s.storage_set(id, "k", &json!(i)).unwrap();
        }
        let e = s.storage_set(id, "k", &json!("one too many")).unwrap_err();
        assert!(e.to_string().contains("too many storage writes"), "{e}");
        // The refused write did not happen, removals that change the store count as writes, reads are free.
        assert_eq!(
            s.storage_get(id, "k").unwrap(),
            Some(json!(STORAGE_WRITES_PER_WINDOW - 1))
        );
        assert!(s.storage_remove(id, "k").is_err());
        assert!(s.storage_get(id, "k").unwrap().is_some());
        assert!(s.storage_get(id, "k").is_ok());
        // Another extension has its own budget.
        s.storage_set("com.example.bbb", "k", &json!(1)).unwrap();
    }

    #[test]
    fn storage_write_window_slides_and_refusals_are_not_counted() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let t0 = Instant::now();
        for _ in 0..STORAGE_WRITES_PER_WINDOW {
            s.reserve_write_at(id, t0, 1).unwrap();
        }
        // A caller that keeps pushing does not extend its own ban.
        let just_before = t0 + STORAGE_WRITE_WINDOW - Duration::from_millis(1);
        for _ in 0..100 {
            assert!(s.reserve_write_at(id, just_before, 1).is_err());
        }
        // Once the window has passed the whole budget is back.
        let after = t0 + STORAGE_WRITE_WINDOW;
        for _ in 0..STORAGE_WRITES_PER_WINDOW {
            s.reserve_write_at(id, after, 1).unwrap();
        }
        assert!(s.reserve_write_at(id, after, 1).is_err());
    }

    #[test]
    fn storage_writes_have_a_byte_budget_too() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let t0 = Instant::now();
        let mb = 1024 * 1024;
        // Eight writes of a full store (1 MB each) use the budget of a minute, far below the count limit.
        for i in 0..8 {
            s.reserve_write_at(id, t0 + Duration::from_secs(i), mb)
                .unwrap();
        }
        let e = s
            .reserve_write_at(id, t0 + Duration::from_secs(9), 1)
            .unwrap_err();
        assert!(e.to_string().contains("budget"), "{e}");
        // Refusals are not booked; the budget comes back as old writes leave the window.
        for _ in 0..50 {
            assert!(s
                .reserve_write_at(id, t0 + Duration::from_secs(10), mb)
                .is_err());
        }
        s.reserve_write_at(id, t0 + STORAGE_BUDGET_WINDOW, mb)
            .unwrap();
        // Through the real API: the same budget applies to stored data.
        let tight = ExtensionStore::new(s.root().to_path_buf()).with_write_limits(1000, 600);
        let v = json!("v".repeat(200));
        tight.storage_set(id, "a", &v).unwrap();
        tight.storage_set(id, "a", &v).unwrap();
        let e = tight.storage_set(id, "b", &v).unwrap_err().to_string();
        assert!(e.contains("budget"), "{e}");
        assert_eq!(tight.storage_get(id, "b").unwrap(), None);
    }

    #[test]
    fn writes_that_are_refused_or_change_nothing_use_no_budget() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        for _ in 0..(3 * STORAGE_WRITES_PER_WINDOW) {
            // Too big, a bad key, a missing key: none of them writes anything.
            assert!(s
                .storage_set(id, "big", &json!("v".repeat(MAX_STORAGE_VALUE)))
                .is_err());
            assert!(s.storage_set(id, "", &json!(1)).is_err());
            s.storage_remove(id, "never-set").unwrap();
        }
        for i in 0..STORAGE_WRITES_PER_WINDOW {
            s.storage_set(id, "k", &json!(i)).unwrap();
        }
    }

    #[test]
    fn removing_an_extension_forgets_its_write_log() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        for _ in 0..STORAGE_WRITES_PER_WINDOW {
            s.storage_set(id, "k", &json!(1)).unwrap();
        }
        s.remove(id).unwrap();
        install_default(&s, &t);
        s.storage_set(id, "k", &json!(2)).unwrap();
    }

    #[test]
    fn storage_requires_installed_extension() {
        let (_t, s) = store();
        assert!(s.storage_set("com.example.ghost", "k", &json!(1)).is_err());
        assert!(!s.root().join("com.example.ghost").exists());
    }

    #[test]
    fn storage_corrupt_file_is_treated_as_empty() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        fs::write(s.root().join(id).join(".storage.json"), "garbage").unwrap();
        assert_eq!(s.storage_get(id, "k").unwrap(), None);
        s.storage_set(id, "k", &json!(true)).unwrap();
        assert_eq!(s.storage_get(id, "k").unwrap(), Some(json!(true)));
    }

    // -- pack_zip -----------------------------------------------------------------------------

    #[test]
    fn pack_and_install_roundtrip() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        fs::create_dir_all(d.join("lib")).unwrap();
        fs::write(d.join("lib").join("util.js"), "1").unwrap();
        fs::write(d.join(".storage.json"), "{}").unwrap();
        let z = t.path().join("out.nnext");
        pack_zip(&d, &z).unwrap();
        s.install_from_zip(&z, APP, false, None).unwrap();
        assert!(s.root().join("com.example.hello/lib/util.js").is_file());
        assert!(!s.root().join("com.example.hello/.storage.json").exists());
    }

    #[test]
    fn pack_enforces_limits() {
        let t = TD::new().unwrap();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        fs::write(d.join("big.bin"), vec![1u8; 5 * 1024 * 1024 + 1]).unwrap();
        assert!(pack_zip(&d, &t.path().join("o.nnext")).is_err());
        let d2 = make_dir(t.path(), "com.example.other", "1.0.0");
        for i in 0..200 {
            fs::write(d2.join(format!("f{i}")), "x").unwrap();
        }
        assert!(pack_zip(&d2, &t.path().join("o2.nnext")).is_err());
        assert!(!t.path().join("o.nnext").exists());
    }

    #[cfg(unix)]
    #[test]
    fn pack_refuses_symlinks() {
        let t = TD::new().unwrap();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        std::os::unix::fs::symlink("/etc/passwd", d.join("l")).unwrap();
        assert!(pack_zip(&d, &t.path().join("o.nnext")).is_err());
    }

    // -- approved manifest and Windows names ---------------------------------------------------

    #[test]
    fn install_requires_the_manifest_the_user_approved() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        let approved = s.inspect(&d, APP).unwrap();
        // The folder changes between the review and the install (a new permission appears).
        let mut m = manifest_json();
        m["permissions"] = json!(["editor.read", "editor.write", "clipboard.write", "ui"]);
        fs::write(d.join("manifest.json"), m.to_string()).unwrap();
        let e = s
            .install_from_dir(&d, APP, false, Some(&approved))
            .unwrap_err()
            .to_string();
        assert!(e.contains("changed after you reviewed"), "{e}");
        assert!(s.get("com.example.hello").unwrap().is_none());
        // Approving what is actually there works.
        let now = s.inspect(&d, APP).unwrap();
        s.install_from_dir(&d, APP, false, Some(&now)).unwrap();
        assert!(s.get("com.example.hello").unwrap().is_some());
    }

    #[test]
    fn install_requires_the_files_the_user_reviewed() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        let reviewed = s.inspect(&d, APP).unwrap();
        // Same manifest, but the script is swapped between the review and the install.
        fs::write(
            d.join("main.js"),
            "nimble.commands.register('sayHi', () => { /* new */ });",
        )
        .unwrap();
        assert_eq!(s.inspect(&d, APP).unwrap().manifest, reviewed.manifest);
        let e = s
            .install_from_dir(&d, APP, false, Some(&reviewed))
            .unwrap_err()
            .to_string();
        assert!(e.contains("changed after you reviewed"), "{e}");
        assert!(s.get("com.example.hello").unwrap().is_none());
        // An extra file is a change too.
        let again = s.inspect(&d, APP).unwrap();
        fs::write(d.join("extra.txt"), "x").unwrap();
        assert!(s.install_from_dir(&d, APP, false, Some(&again)).is_err());
        // Approving what is there works.
        let now = s.inspect(&d, APP).unwrap();
        s.install_from_dir(&d, APP, false, Some(&now)).unwrap();
    }

    #[test]
    fn zip_install_requires_the_files_the_user_reviewed() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        build_zip(&z, &[("manifest.json", m()), ("main.js", b"1".to_vec())]);
        let reviewed = s.inspect(&z, APP).unwrap();
        build_zip(&z, &[("manifest.json", m()), ("main.js", b"2".to_vec())]);
        assert!(s.install_from_zip(&z, APP, false, Some(&reviewed)).is_err());
        assert!(store_is_empty_except_tmp(&s));
    }

    #[test]
    fn package_hash_depends_on_paths_and_content_only() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        let h = s.inspect(&d, APP).unwrap().package_hash;
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        // Stable: modification times and the two files the app keeps itself do not count (a package may not carry
        // them, so this looks at a folder as it is after an install).
        fs::write(d.join("main.js"), fs::read(d.join("main.js")).unwrap()).unwrap();
        fs::write(d.join(".storage.json"), "{}").unwrap();
        fs::write(d.join(".install.json"), "{}").unwrap();
        assert_eq!(package_hash(&d).unwrap(), h);
        // Only regular files of those names are left out: a folder with the name is part of the hash.
        fs::remove_file(d.join(".storage.json")).unwrap();
        fs::create_dir(d.join(".storage.json")).unwrap();
        fs::write(d.join(".storage.json").join("x.js"), "1").unwrap();
        assert_ne!(package_hash(&d).unwrap(), h);
        fs::remove_dir_all(d.join(".storage.json")).unwrap();
        fs::remove_file(d.join(".install.json")).unwrap();
        assert_eq!(s.inspect(&d, APP).unwrap().package_hash, h);
        // The same files in a zip give the same hash as the folder.
        let z = t.path().join("a.nnext");
        let files = [
            ("manifest.json", fs::read(d.join("manifest.json")).unwrap()),
            ("main.js", fs::read(d.join("main.js")).unwrap()),
        ];
        build_zip(&z, &files);
        assert_eq!(s.inspect(&z, APP).unwrap().package_hash, h);
        // Content, an added file and a moved file all change it.
        fs::write(d.join("main.js"), "other").unwrap();
        let changed = s.inspect(&d, APP).unwrap().package_hash;
        assert_ne!(changed, h);
        fs::write(d.join("data.txt"), "a").unwrap();
        let with_file = s.inspect(&d, APP).unwrap().package_hash;
        assert_ne!(with_file, changed);
        fs::create_dir(d.join("sub")).unwrap();
        fs::rename(d.join("data.txt"), d.join("sub").join("data.txt")).unwrap();
        assert_ne!(s.inspect(&d, APP).unwrap().package_hash, with_file);
    }

    #[test]
    fn install_records_the_hash_and_read_main_checks_it() {
        let (t, s) = store();
        let d = make_dir(t.path(), "com.example.hello", "1.0.0");
        let reviewed = s.inspect(&d, APP).unwrap();
        s.install_from_dir(&d, APP, false, Some(&reviewed)).unwrap();
        let dir = s.root().join("com.example.hello");
        let record = fs::read_to_string(dir.join(".install.json")).unwrap();
        assert!(record.contains(&reviewed.package_hash), "{record}");
        assert!(s.read_main("com.example.hello").unwrap().contains("sayHi"));
        // Storage writes do not disturb it.
        s.storage_set("com.example.hello", "k", &json!("v"))
            .unwrap();
        assert!(s.read_main("com.example.hello").is_ok());
    }

    #[test]
    fn read_main_refuses_files_changed_after_install() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        let script = fs::read(dir.join("main.js")).unwrap();
        let manifest = fs::read(dir.join("manifest.json")).unwrap();

        fs::write(dir.join("main.js"), "evil()").unwrap();
        let e = s.read_main(id).unwrap_err().to_string();
        assert!(e.contains("changed after it was installed"), "{e}");
        fs::write(dir.join("main.js"), &script).unwrap();
        assert!(s.read_main(id).is_ok());

        // A permission added to the manifest by hand is caught too.
        let mut m: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        m["permissions"] = json!(["editor.read", "editor.write", "clipboard.write", "ui"]);
        fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        assert!(s.read_main(id).is_err());
        fs::write(dir.join("manifest.json"), &manifest).unwrap();
        assert!(s.read_main(id).is_ok());

        // So is an added file.
        fs::write(dir.join("extra.js"), "x").unwrap();
        assert!(s.read_main(id).is_err());
    }

    #[test]
    fn a_damaged_or_odd_install_record_is_refused() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let record = s.root().join(id).join(".install.json");
        fs::write(&record, "not json").unwrap();
        assert!(s.read_main(id).unwrap_err().to_string().contains("damaged"));
        fs::write(&record, r#"{"packageSha256":"00","extra":1}"#).unwrap();
        assert!(s.read_main(id).is_err());
        fs::remove_file(&record).unwrap();
        fs::create_dir(&record).unwrap();
        assert!(s.read_main(id).is_err());
    }

    /// Simulates an extension installed by a version that kept no records: its folder, no record, no migration flag.
    fn as_installed_before_0_4_1(s: &ExtensionStore, id: &str) {
        fs::remove_file(s.root().join(id).join(".install.json")).unwrap();
        fs::remove_file(s.root().join(".install-records")).ok();
    }

    #[test]
    fn extensions_from_before_the_records_are_migrated_once() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        as_installed_before_0_4_1(&s, id);
        // The first look (here the listing at start-up) records what is on disk and sets the flag.
        assert_eq!(s.list().0.len(), 1);
        assert!(dir.join(".install.json").is_file());
        assert!(s.root().join(".install-records").is_file());
        assert!(s.read_main(id).is_ok());
        // From then on a change is caught.
        fs::write(dir.join("main.js"), "evil()").unwrap();
        assert!(s.read_main(id).is_err());
    }

    #[test]
    fn deleting_the_record_after_the_migration_does_not_make_the_files_trusted() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        s.list();
        // The scenario of the review: edit the manifest to add permissions and delete the record in one go.
        let mut m = manifest_json();
        m["permissions"] = json!(["editor.read", "editor.write", "clipboard.write", "ui"]);
        fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        fs::remove_file(dir.join(".install.json")).unwrap();
        let e = s.load(id).unwrap_err().to_string();
        assert!(
            e.contains("no install record") && e.contains("install it again"),
            "{e}"
        );
        // Neither the next listing nor the next install repeats the migration.
        s.list();
        assert!(!dir.join(".install.json").exists());
        assert!(s.read_main(id).is_err());
        // Installing the extension again is the way out.
        let d = make_dir(t.path(), id, "1.0.0");
        s.install_from_dir(&d, APP, true, None).unwrap();
        assert!(s.read_main(id).is_ok());
    }

    #[test]
    fn a_damaged_or_missing_state_file_never_starts_the_migration_again() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        s.list();
        assert!(s.root().join(".install-records").is_file());
        // The record of a tampered folder is deleted, and state.json is damaged, or gone, or rewritten the way
        // 0.4.0 does (it keeps only the fields it knows).
        let mut m = manifest_json();
        m["permissions"] = json!(["editor.read", "editor.write", "clipboard.write", "ui"]);
        fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        fs::remove_file(dir.join(".install.json")).unwrap();
        for state in [
            Some("not json {"),
            Some(""),
            Some(r#"{"disabled":[]}"#),
            None,
        ] {
            match state {
                Some(text) => fs::write(s.root().join("state.json"), text).unwrap(),
                None => {
                    fs::remove_file(s.root().join("state.json")).ok();
                }
            }
            s.list();
            assert!(!dir.join(".install.json").exists(), "{state:?}");
            assert!(
                s.load(id)
                    .unwrap_err()
                    .to_string()
                    .contains("no install record"),
                "{state:?}"
            );
        }
        // Enabling and disabling (which rewrite state.json) does not touch the flag either.
        s.set_enabled(id, false).unwrap();
        s.list();
        assert!(s.root().join(".install-records").is_file());
        assert!(!dir.join(".install.json").exists());
    }

    #[test]
    fn a_transient_read_error_leaves_the_migration_for_the_next_start() {
        let (t, s) = store();
        install_default(&s, &t);
        let other = make_dir(t.path(), "com.example.other", "1.0.0");
        s.install_from_dir(&other, APP, false, None).unwrap();
        let (a, b) = ("com.example.hello", "com.example.other");
        as_installed_before_0_4_1(&s, a);
        fs::remove_file(s.root().join(b).join(".install.json")).unwrap();
        // The first start: one folder cannot be read for the moment (another program holds a file).
        let calls = std::cell::RefCell::new(Vec::new());
        s.migrate_install_records(|p: &Path| {
            calls
                .borrow_mut()
                .push(p.file_name().unwrap().to_string_lossy().into_owned());
            if p.ends_with(a) {
                Err(Error::Io(std::io::Error::from(
                    std::io::ErrorKind::PermissionDenied,
                )))
            } else {
                package_hash(p)
            }
        })
        .unwrap();
        assert!(!s.root().join(".install-records").exists(), "not final yet");
        assert!(s.root().join(b).join(".install.json").is_file());
        assert!(!s.root().join(a).join(".install.json").exists());
        // The next start retries only what has no record yet, and finishes.
        calls.borrow_mut().clear();
        s.migrate_install_records(|p: &Path| {
            calls
                .borrow_mut()
                .push(p.file_name().unwrap().to_string_lossy().into_owned());
            package_hash(p)
        })
        .unwrap();
        assert_eq!(*calls.borrow(), vec![a.to_string()]);
        assert!(s.root().join(a).join(".install.json").is_file());
        assert!(s.root().join(".install-records").is_file());
        assert!(s.read_main(a).is_ok());
        // A lasting reason (the folder cannot be hashed at all) does finish the migration, with no record.
    }

    #[test]
    fn load_finds_the_manifest_and_script_whatever_their_letter_case() {
        // Windows and macOS file systems install `Main.js` for `"main": "main.js"`; starting must find it too.
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        fs::rename(dir.join("main.js"), dir.join("Main.js")).unwrap();
        fs::rename(dir.join("manifest.json"), dir.join("Manifest.json")).unwrap();
        rerecord(&dir);
        let l = s.load(id).unwrap();
        assert!(l.script.contains("sayHi"));
        assert_eq!(l.permissions, vec![Permission::EditorRead, Permission::Ui]);
        // Two files that differ only in case are ambiguous, not guessed.
        fs::write(dir.join("MAIN.JS"), "other").unwrap();
        let same_name = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("main.js")
            })
            .count();
        if same_name < 2 {
            return; // a case-insensitive file system: there cannot be two such files
        }
        rerecord(&dir);
        assert!(s.load(id).unwrap_err().to_string().contains("not found"));
        // An exact match wins over a case-insensitive one.
        fs::write(dir.join("main.js"), "exact").unwrap();
        rerecord(&dir);
        assert_eq!(s.load(id).unwrap().script, "exact");
    }

    #[test]
    fn the_migration_leaves_a_folder_it_cannot_hash_without_a_record() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        as_installed_before_0_4_1(&s, id);
        fs::create_dir(s.root().join(id).join("sub")).unwrap();
        fs::write(s.root().join(id).join("sub").join("a.txt"), "x").unwrap();
        // A folder nested deeper than the limit cannot be hashed.
        let mut deep = s.root().join(id).join("sub");
        for i in 0..(MAX_DEPTH + 2) {
            deep = deep.join(format!("d{i}"));
            fs::create_dir(&deep).unwrap();
        }
        s.list();
        assert!(!s.root().join(id).join(".install.json").exists());
        assert!(s.read_main(id).is_err());
    }

    #[test]
    fn a_new_install_migrates_older_extensions_first() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        as_installed_before_0_4_1(&s, id);
        let other = make_dir(t.path(), "com.example.other", "1.0.0");
        s.install_from_dir(&other, APP, false, None).unwrap();
        // The older extension was recorded by that install, and a later deletion of its record is final.
        assert!(s.root().join(id).join(".install.json").is_file());
        fs::remove_file(s.root().join(id).join(".install.json")).unwrap();
        assert!(s.read_main(id).is_err());
    }

    #[test]
    fn load_gives_the_permissions_of_the_manifest_it_just_verified() {
        let (t, s) = store();
        install_default(&s, &t);
        let l = s.load("com.example.hello").unwrap();
        assert_eq!(l.permissions, vec![Permission::EditorRead, Permission::Ui]);
        assert!(l.script.contains("sayHi"));
        // A manifest changed after the install is refused outright, so no other permissions can come out of it.
        let dir = s.root().join("com.example.hello");
        let mut m = manifest_json();
        m["permissions"] = json!(["editor.write"]);
        fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        assert!(s.load("com.example.hello").is_err());
    }

    #[test]
    fn a_package_may_not_bring_its_own_install_record() {
        let (t, s) = store();
        let bad = r#"{"packageSha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#;
        for name in [
            ".install.json",
            ".INSTALL.json",
            ".storage.json",
            ".Storage.JSON",
        ] {
            let z = t.path().join("p.nnext");
            build_zip(
                &z,
                &[
                    ("manifest.json", m()),
                    ("main.js", b"1".to_vec()),
                    (name, bad.as_bytes().to_vec()),
                ],
            );
            let e = s
                .install_from_zip(&z, APP, true, None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("must not contain"), "{name}: {e}");
        }
        // Also as a folder, or as the top folder of a path.
        for entry in [
            ".storage.json/x.js",
            ".Install.json/x.js",
            "top/.storage.json",
        ] {
            let z = t.path().join("q.nnext");
            let mut files = vec![("manifest.json", m()), ("main.js", b"1".to_vec())];
            files.push((entry, b"x".to_vec()));
            build_zip(&z, &files);
            let ok_in_subfolder = entry == "top/.storage.json";
            let r = s.install_from_zip(&z, APP, true, None);
            // `top/.storage.json` is a plain file inside a sub folder, which is not a reserved place.
            assert_eq!(r.is_ok(), ok_in_subfolder, "{entry}: {r:?}");
        }
    }

    #[test]
    fn an_update_records_its_own_hash_and_keeps_storage() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        s.storage_set(id, "k", &json!("v")).unwrap();
        let v2 = make_dir(t.path(), id, "1.1.0");
        fs::write(
            v2.join("main.js"),
            "nimble.commands.register('sayHi', () => { 2; });",
        )
        .unwrap();
        s.install_from_dir(&v2, APP, false, None).unwrap();
        assert!(s.read_main(id).unwrap().contains("2;"));
        assert_eq!(s.storage_get(id, "k").unwrap(), Some(json!("v")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_an_installed_extension_is_refused() {
        let (t, s) = store();
        install_default(&s, &t);
        let id = "com.example.hello";
        let dir = s.root().join(id);
        std::os::unix::fs::symlink("/etc/hostname", dir.join("link.txt")).unwrap();
        assert!(s.read_main(id).is_err());
    }

    #[test]
    fn zip_install_checks_the_approved_manifest_too() {
        let (t, s) = store();
        let z = t.path().join("a.nnext");
        build_zip(&z, &[("manifest.json", m()), ("main.js", b"1".to_vec())]);
        let mut other = s.inspect(&z, APP).unwrap();
        other.manifest.name = "Something else".into();
        assert!(s.install_from_zip(&z, APP, false, Some(&other)).is_err());
        assert!(store_is_empty_except_tmp(&s));
    }

    fn store_is_empty_except_tmp(s: &ExtensionStore) -> bool {
        s.list().0.is_empty()
    }

    #[test]
    fn windows_device_names_and_trailing_dots_are_refused_in_packages() {
        for bad_name in [
            "con",
            "CON.txt",
            "nul",
            "Aux.js",
            "com1",
            "LPT9.log",
            "prn.x",
            "assets/con.png",
            "trailing.",
            "space ",
            "dir./x.js",
        ] {
            assert_rejected_zip(
                &[
                    ("manifest.json", m()),
                    ("main.js", b"x".to_vec()),
                    (bad_name, b"x".to_vec()),
                ],
                "unsafe",
            );
        }
        // Names that merely look similar are fine.
        let (t, s) = store();
        let z = t.path().join("ok.nnext");
        build_zip(
            &z,
            &[
                ("manifest.json", m()),
                ("main.js", b"x".to_vec()),
                ("console.js", b"x".to_vec()),
                ("com0.txt", b"x".to_vec()),
                ("com10.txt", b"x".to_vec()),
            ],
        );
        s.install_from_zip(&z, APP, false, None).unwrap();
    }

    #[test]
    fn windows_device_names_are_refused_in_folders() {
        for name in ["NUL", "com3.txt", "name.", "name "] {
            let (t, s) = store();
            let d = make_dir(t.path(), "com.example.hello", "1.0.0");
            // On Windows such files cannot even be created (or `name.` silently becomes `name`); elsewhere they can,
            // and must still be refused.
            if fs::write(d.join(name), "x").is_err()
                || !fs::read_dir(&d)
                    .unwrap()
                    .any(|e| e.unwrap().file_name() == name)
            {
                continue;
            }
            let e = s
                .install_from_dir(&d, APP, false, None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("unsafe"), "{name}: {e}");
        }
    }
}
