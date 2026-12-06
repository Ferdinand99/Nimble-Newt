//! Spell checking with Hunspell-compatible dictionaries that ship inside the program.
//!
//! Three parts: the word lists ([`LANGUAGES`], decoded the first time a language is used), the tokeniser ([`tokenize`]:
//! which words of a text are worth checking, with their positions) and the checker ([`SpellChecker`]: checks, suggests,
//! and keeps the user's own words, one plain text file per language). Nothing here reads the network or starts a
//! program, and nothing is downloaded: the word lists are part of the binary (see `docs/spellcheck.md` for where they
//! come from and under which licences).
//!
//! Positions in a [`Miss`] are UTF-16 code units, which is what the editor (JavaScript strings) counts in.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::SystemTime;

use serde::Serialize;
use spellbook::Dictionary;

use crate::{fileio, Error, Result};

/// A word longer than this (in characters) is never looked at: it is a hash, an identifier or a run of letters, not a word.
pub const MAX_WORD_CHARS: usize = 64;
/// The most text one call looks at (characters of the input). A longer text is cut: the caller checks the visible part.
pub const MAX_TEXT_CHARS: usize = 200_000;
/// The most misspellings one call reports. More than this is not a text that is being proofread.
pub const MAX_MISSES: usize = 1000;
/// The most suggestions offered for a word.
pub const MAX_SUGGESTIONS: usize = 8;
/// The most words in the user's dictionary of one language.
pub const MAX_USER_WORDS: usize = 50_000;
/// The biggest user dictionary file that is read (bytes).
const MAX_USER_FILE: u64 = 2 * 1024 * 1024;
/// A decoded word list is never bigger than this (bytes): a guard against a corrupt or hostile archive.
const MAX_DIC_BYTES: u64 = 64 * 1024 * 1024;
/// Words longer than this (letters) get no n-gram suggestions: they take seconds in a big list and find little.
pub const NGRAM_MAX_CHARS: usize = 18;
/// A part of a compound that is left as it is when the other part is mended is at least this long (letters).
const KEPT_MIN: usize = 5;
/// The shortest part of a compound word, and the most parts one has.
const MIN_PART: usize = 3;
const MAX_PARTS: usize = 4;
/// Words longer than this (characters) are not split into compound parts: every split point costs a lookup.
const MAX_COMPOUND_CHARS: usize = 48;

/// A dictionary that ships with the program.
pub struct Language {
    /// The language tag, also the name of the user's file: `en-US`.
    pub id: &'static str,
    /// The name in the language itself, for pickers.
    pub name: &'static str,
    aff: &'static str,
    dic_gz: &'static [u8],
    /// The list holds whole words only and has no rules for compounds, so a word that is not in it is also tried as two to
    /// four listed words written together (Norwegian, German and others write compounds as one word).
    compounds: bool,
}

/// The dictionaries, in the order pickers show them.
pub static LANGUAGES: &[Language] = &[
    Language {
        id: "en-US",
        name: "English (US)",
        aff: include_str!("../dictionaries/en-US/en_US.aff"),
        dic_gz: include_bytes!("../dictionaries/en-US/en_US.dic.gz"),
        compounds: false,
    },
    Language {
        id: "en-GB",
        name: "English (UK)",
        aff: include_str!("../dictionaries/en-GB/en_GB.aff"),
        dic_gz: include_bytes!("../dictionaries/en-GB/en_GB.dic.gz"),
        compounds: false,
    },
    Language {
        id: "nb",
        name: "Norsk bokmål",
        aff: include_str!("../dictionaries/nb/nb_NO.aff"),
        dic_gz: include_bytes!("../dictionaries/nb/nb_NO.dic.gz"),
        compounds: true,
    },
];

/// The dictionary with this id, if there is one.
pub fn language(id: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.id == id)
}

/// A language as the front end sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanguageInfo {
    pub id: &'static str,
    pub name: &'static str,
}

pub fn languages() -> Vec<LanguageInfo> {
    LANGUAGES
        .iter()
        .map(|l| LanguageInfo {
            id: l.id,
            name: l.name,
        })
        .collect()
}

// ---- tokeniser --------------------------------------------------------------------------------------------------

/// A word found in a text, with its place in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    /// UTF-16 code unit offsets: `start` is the first unit of the word, `end` the one after the last.
    pub start: usize,
    pub end: usize,
    pub text: &'a str,
}

/// Combining marks, so that a letter written as base + mark (decomposed text) stays one word.
fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Characters that can be part of a word token: letters, digits (a token with a digit is skipped later, but the digits must
/// keep it in one piece), underscores (the same), apostrophes and hyphens inside a word, and combining marks.
fn is_run_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\'' || c == '’' || c == '-' || is_mark(c)
}

/// Whether the dictionaries can judge a word written with this letter: the Latin script (with its extensions) and what
/// belongs to it. Words in other scripts are skipped, not reported: there is no dictionary for them.
fn is_latin(c: char) -> bool {
    let u = c as u32;
    u <= 0x024F || (0x1E00..=0x1EFF).contains(&u) || is_mark(c)
}

/// A URL starts at its scheme and runs to the end of the chunk, or to a character that ends a link in text and Markdown.
fn url_spans(chunk: &str, spans: &mut Vec<(usize, usize)>) {
    let b = chunk.as_bytes();
    let mut from = 0;
    while let Some(i) = chunk[from..].find("://") {
        let at = from + i;
        // The scheme: letters, digits and + - . directly before "://".
        let mut start = at;
        while start > 0
            && (b[start - 1].is_ascii_alphanumeric() || matches!(b[start - 1], b'+' | b'-' | b'.'))
        {
            start -= 1;
        }
        let end = chunk[at..]
            .find([')', ']', '>', '"', '<', '`'])
            .map_or(chunk.len(), |e| at + e);
        spans.push((start, end));
        from = end.max(at + 3);
    }
    for prefix in ["www.", "mailto:", "WWW."] {
        let mut from = 0;
        while let Some(i) = chunk[from..].find(prefix) {
            let at = from + i;
            let end = chunk[at..]
                .find([')', ']', '>', '"', '<', '`'])
                .map_or(chunk.len(), |e| at + e);
            spans.push((at, end));
            from = end.max(at + prefix.len());
        }
    }
}

/// An e-mail address: the characters around each `@` that an address can have.
fn email_spans(chunk: &str, spans: &mut Vec<(usize, usize)>) {
    let local = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-');
    for (i, c) in chunk.char_indices() {
        if c != '@' {
            continue;
        }
        let mut start = i;
        for (j, ch) in chunk[..i].char_indices().rev() {
            if !local(ch) {
                break;
            }
            start = j;
        }
        let after = &chunk[i + 1..];
        let len = after
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-')))
            .unwrap_or(after.len());
        if start < i && len > 0 {
            spans.push((start, i + 1 + len));
        }
    }
}

/// Whether the chunk is a file path: it starts like one, or has two separators or more.
fn is_path_like(chunk: &str) -> bool {
    let core = chunk.trim_start_matches(['(', '[', '{', '"', '\'', '<', '`', '*', '_']);
    if core.starts_with('/') && core.len() > 1 {
        return true;
    }
    if core.starts_with("./")
        || core.starts_with("../")
        || core.starts_with("~/")
        || core.starts_with("\\\\")
        || core.starts_with(".\\")
    {
        return true;
    }
    let b = core.as_bytes();
    if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        return true;
    }
    core.matches(['/', '\\']).count() >= 2
}

/// Finds the words of `text` that a spell checker should look at. Skipped on purpose: web addresses, e-mail addresses,
/// file paths, words with digits or an underscore (names in code, hex numbers), camelCase and PascalCase names, words in
/// capitals, words written after a backslash (escapes), `@mentions`, `#tags`, `$names`, `&entities;`, words joined to
/// others by a dot (`file.txt`, `example.com`), a single letter, words over [`MAX_WORD_CHARS`] and words in scripts the
/// dictionaries do not cover. A hyphenated word is one token; the checker looks at its parts.
pub fn tokenize(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut utf16 = 0usize;
    // Where the current chunk (a run of text without whitespace) starts: byte offset and UTF-16 offset.
    let mut chunk: Option<(usize, usize)> = None;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if let Some((b, u)) = chunk.take() {
                scan_chunk(&text[b..i], u, &mut out);
            }
        } else if chunk.is_none() {
            chunk = Some((i, utf16));
        }
        utf16 += c.len_utf16();
    }
    if let Some((b, u)) = chunk {
        scan_chunk(&text[b..], u, &mut out);
    }
    out
}

/// The words of one chunk of text (no whitespace in it). `base` is the UTF-16 offset of the chunk in the text.
fn scan_chunk<'a>(chunk: &'a str, base: usize, out: &mut Vec<Token<'a>>) {
    // A web address has slashes too, and the text around it is still words: only a chunk without one can be a path.
    if !chunk.contains("://") && is_path_like(chunk) {
        return;
    }
    let mut skip: Vec<(usize, usize)> = Vec::new();
    if chunk.contains("://")
        || chunk.contains("www.")
        || chunk.contains("WWW.")
        || chunk.contains("mailto:")
    {
        url_spans(chunk, &mut skip);
    }
    if chunk.contains('@') {
        email_spans(chunk, &mut skip);
    }
    let mut utf16 = base;
    let mut run: Option<(usize, usize, bool)> = None; // (byte start, utf16 start, dotted)
    let mut prev: Option<char> = None; // the character before the run
    let mut last: Option<char> = None; // the character before the current one
    let mut iter = chunk.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let next = iter.peek().map(|&(_, n)| n);
        let in_run = is_run_char(c)
            || (c == '.'
                && run.is_some()
                && last.is_some_and(|l| l.is_alphanumeric())
                && next.is_some_and(char::is_alphanumeric));
        if in_run {
            match &mut run {
                None => {
                    run = Some((i, utf16, false));
                    prev = last;
                }
                Some(r) => {
                    if c == '.' {
                        r.2 = true;
                    }
                }
            }
        } else if let Some((b, u, dotted)) = run.take() {
            consider(&chunk[b..i], b, u, dotted, prev, &skip, out);
        }
        utf16 += c.len_utf16();
        last = Some(c);
    }
    if let Some((b, u, dotted)) = run.take() {
        consider(&chunk[b..], b, u, dotted, prev, &skip, out);
    }
}

/// Decides about one run of word characters and adds it as a token when it is a word to check.
#[allow(clippy::too_many_arguments)]
fn consider<'a>(
    raw: &'a str,
    byte: usize,
    utf16: usize,
    dotted: bool,
    before: Option<char>,
    skip: &[(usize, usize)],
    out: &mut Vec<Token<'a>>,
) {
    if dotted || skip.iter().any(|&(s, e)| byte < e && byte + raw.len() > s) {
        return;
    }
    // Trim hyphens and apostrophes at the ends: they are punctuation there.
    let lead = raw.len() - raw.trim_start_matches(['-', '\'', '’']).len();
    let word = raw[lead..].trim_end_matches(['-', '\'', '’']);
    if word.is_empty() {
        return;
    }
    let lead_units: usize = raw[..lead].chars().map(char::len_utf16).sum();
    // What comes right before the word decides for names in markup and escapes in strings.
    let before = if lead > 0 {
        raw[..lead].chars().last()
    } else {
        before
    };
    if before.is_some_and(|c| matches!(c, '\\' | '@' | '#' | '$' | '%' | '&' | '<')) {
        return;
    }
    let mut count = 0usize;
    let mut letters = 0usize;
    let mut upper = 0usize;
    let mut prev_lower = false;
    for c in word.chars() {
        count += 1;
        if c.is_ascii_digit() || c == '_' || c.is_numeric() || (c.is_alphabetic() && !is_latin(c)) {
            return;
        }
        if c.is_alphabetic() {
            letters += 1;
            if c.is_uppercase() {
                if prev_lower {
                    return; // camelCase, PascalCase: a name in code, not a word
                }
                upper += 1;
                prev_lower = false;
            } else {
                prev_lower = true;
            }
        } else {
            prev_lower = false;
        }
    }
    if count > MAX_WORD_CHARS || letters < 2 || upper == letters {
        return;
    }
    let units: usize = word.chars().map(char::len_utf16).sum();
    let start = utf16 + lead_units;
    out.push(Token {
        start,
        end: start + units,
        text: word,
    });
}

// ---- the checker ---------------------------------------------------------------------------------------------

/// A misspelled word: its place in the text that was checked, in UTF-16 code units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Miss {
    pub start: usize,
    pub end: usize,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub misses: Vec<Miss>,
    /// The text was cut at [`MAX_TEXT_CHARS`], or there were more than [`MAX_MISSES`] misspellings.
    pub truncated: bool,
}

/// What the program remembers about the user's own words of one language.
struct UserWords {
    words: BTreeSet<String>,
    /// Words accepted until the program is closed ("Ignore"); they are not in the file.
    ignored: BTreeSet<String>,
    path: PathBuf,
    /// The modification time of the file when it was last read or written by us; a different one means somebody edited it.
    seen: Option<SystemTime>,
}

struct Loaded {
    lang: &'static Language,
    /// The word list that ships. It is never changed after it is built, so a long suggestion job never keeps anybody waiting.
    dict: Dictionary,
    /// The user's words and the ignored ones, in a small dictionary of their own that uses the same rules.
    extra: RwLock<Dictionary>,
    user: Mutex<UserWords>,
}

/// A language's slot: empty until the first use decodes the word list, then the dictionary or why that failed.
type Slot = Arc<OnceLock<std::result::Result<Arc<Loaded>, String>>>;

/// Dictionaries are decoded the first time a language is used, and kept.
pub struct SpellChecker {
    dir: PathBuf,
    langs: Mutex<HashMap<&'static str, Slot>>,
    /// Counts the questions for corrections. Only one is worked on at a time, and one that a newer question has
    /// overtaken is dropped before it starts (see [`SpellChecker::suggest`]).
    suggest_gen: AtomicU64,
    suggest_gate: Mutex<()>,
}

fn bad(msg: impl Into<String>) -> Error {
    Error::Msg(msg.into())
}

/// Whether this can be a word in the user's dictionary: letters, digits, apostrophes, hyphens and combining marks, at
/// least one letter, no spaces and no `/` (which a dictionary file uses to start the flags of a word).
pub fn valid_user_word(word: &str) -> bool {
    let n = word.chars().count();
    (1..=MAX_WORD_CHARS).contains(&n)
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '\'' | '’' | '-') || is_mark(c))
        && word.chars().any(char::is_alphabetic)
}

fn read_user_file(path: &Path) -> (BTreeSet<String>, Option<SystemTime>) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (BTreeSet::new(), None);
    };
    let seen = meta.modified().ok();
    if !meta.is_file() || meta.len() > MAX_USER_FILE {
        return (BTreeSet::new(), seen);
    }
    let text = std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let words = text
        .lines()
        .map(str::trim)
        .filter(|w| valid_user_word(w))
        .take(MAX_USER_WORDS)
        .map(str::to_owned)
        .collect();
    (words, seen)
}

/// The word list of a language, decoded and parsed.
fn build_dictionary(lang: &Language) -> Result<Dictionary> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(lang.dic_gz)
        .take(MAX_DIC_BYTES)
        .read_to_end(&mut raw)?;
    let dic = String::from_utf8(raw).map_err(|_| bad("the word list is not UTF-8"))?;
    Dictionary::new(lang.aff, &dic)
        .map_err(|e| bad(format!("the word list of {} is not valid: {e}", lang.id)))
}

/// A small dictionary with the language's rules and only the given words.
fn build_extra<'a>(
    lang: &Language,
    words: impl IntoIterator<Item = &'a String>,
) -> Result<Dictionary> {
    let mut dict = Dictionary::new(lang.aff, "0\n")
        .map_err(|e| bad(format!("the rules of {} are not valid: {e}", lang.id)))?;
    for w in words {
        let _ = dict.add(w);
    }
    Ok(dict)
}

impl SpellChecker {
    /// `dir` is the folder for the user's dictionaries (it is created when the first word is added).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            langs: Mutex::new(HashMap::new()),
            suggest_gen: AtomicU64::new(0),
            suggest_gate: Mutex::new(()),
        }
    }

    fn user_path(&self, lang: &Language) -> PathBuf {
        self.dir.join(format!("{}.txt", lang.id))
    }

    /// The path of the user's dictionary of a language. The file is created (empty) when it does not exist, so that it can be opened.
    pub fn user_dictionary_path(&self, lang: &str) -> Result<PathBuf> {
        let lang = language(lang).ok_or_else(|| bad(format!("no dictionary for {lang}")))?;
        let path = self.user_path(lang);
        if !path.exists() {
            std::fs::create_dir_all(&self.dir)?;
            fileio::write_private_atomic(&path, b"")?;
        }
        Ok(path)
    }

    fn loaded(&self, lang: &str) -> Result<Arc<Loaded>> {
        let lang = language(lang).ok_or_else(|| bad(format!("no dictionary for {lang}")))?;
        let cell = self
            .langs
            .lock()
            .unwrap()
            .entry(lang.id)
            .or_default()
            .clone();
        // The map is not locked while the word list is decoded: other languages stay usable. `get_or_init` lets
        // one caller build it while the others wait, so a list is never built twice at the same time.
        let r = cell.get_or_init(|| {
            let path = self.user_path(lang);
            let (words, seen) = read_user_file(&path);
            build_dictionary(lang)
                .and_then(|dict| {
                    let extra = build_extra(lang, &words)?;
                    Ok(Arc::new(Loaded {
                        lang,
                        dict,
                        extra: RwLock::new(extra),
                        user: Mutex::new(UserWords {
                            words,
                            ignored: BTreeSet::new(),
                            path,
                            seen,
                        }),
                    }))
                })
                .map_err(|e| e.to_string())
        });
        r.clone().map_err(Error::Msg)
    }

    /// Reads the user's file again when it changed on disk since we last looked (the user edited it, for example to remove a
    /// word). Only the small dictionary of the user's words is built again, and one caller at a time does it.
    fn refresh_user(&self, l: &Loaded) {
        let mut u = l.user.lock().unwrap();
        if std::fs::metadata(&u.path).and_then(|m| m.modified()).ok() == u.seen {
            return;
        }
        let (words, seen) = read_user_file(&u.path);
        if let Ok(extra) = build_extra(l.lang, words.iter().chain(u.ignored.iter())) {
            *l.extra.write().unwrap() = extra;
            u.words = words;
            u.seen = seen;
        }
    }

    /// Loads the dictionary of a language now (it is loaded on first use otherwise). For callers that want the delay up front.
    pub fn warm_up(&self, lang: &str) -> Result<()> {
        self.loaded(lang).map(|_| ())
    }

    /// The misspelled words of `text`, which is cut at [`MAX_TEXT_CHARS`] characters.
    pub fn check(&self, lang: &str, text: &str) -> Result<Report> {
        let l = self.loaded(lang)?;
        self.refresh_user(&l);
        let (text, cut) = match text.char_indices().nth(MAX_TEXT_CHARS) {
            Some((i, _)) => (&text[..i], true),
            None => (text, false),
        };
        let extra = l.extra.read().unwrap();
        let known = |w: &str| l.dict.check(w) || extra.check(w);
        let mut seen: HashMap<&str, bool> = HashMap::new();
        let mut misses = Vec::new();
        let mut truncated = cut;
        for t in tokenize(text) {
            let ok = *seen
                .entry(t.text)
                .or_insert_with(|| word_ok(&known, l.lang.compounds, t.text));
            if !ok {
                if misses.len() >= MAX_MISSES {
                    truncated = true;
                    break;
                }
                misses.push(Miss {
                    start: t.start,
                    end: t.end,
                });
            }
        }
        Ok(Report { misses, truncated })
    }

    /// Whether a single word is spelled right (the same rules as [`SpellChecker::check`]).
    pub fn check_word(&self, lang: &str, word: &str) -> Result<bool> {
        let l = self.loaded(lang)?;
        self.refresh_user(&l);
        let extra = l.extra.read().unwrap();
        Ok(word_ok(
            &|w: &str| l.dict.check(w) || extra.check(w),
            l.lang.compounds,
            word,
        ))
    }

    /// Corrections for a word, best first, at most [`MAX_SUGGESTIONS`].
    ///
    /// Looking for similar words in the whole list (n-gram suggestions) takes a third of a second for a short Norwegian word
    /// and seconds for a long one, so it is only done for words up to [`NGRAM_MAX_CHARS`] letters. For longer words (and,
    /// in a language with compounds, for any word that is a compound with one wrong part) the corrections are single edits
    /// of the word, and of the part that is wrong. Only one question is worked on at a time; a question that a newer one
    /// has overtaken while it waited is dropped (it returns nothing): its answer would not be looked at. Nothing here
    /// holds a lock that "Add to dictionary" needs.
    pub fn suggest(&self, lang: &str, word: &str) -> Result<Vec<String>> {
        let l = self.loaded(lang)?;
        let n = word.chars().count();
        if n > MAX_WORD_CHARS {
            return Ok(Vec::new());
        }
        let mine = self.suggest_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let _turn = self.suggest_gate.lock().unwrap();
        if self.suggest_gen.load(Ordering::SeqCst) != mine {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        l.dict
            .suggester()
            .with_ngram_suggestions(n <= NGRAM_MAX_CHARS)
            .suggest(word, &mut out);
        if l.lang.compounds && out.len() < MAX_SUGGESTIONS {
            let extra = l.extra.read().unwrap();
            let known = |w: &str| l.dict.check(w) || extra.check(w);
            let mut mended = Vec::new();
            compound_suggestions(&l.dict, &known, word, &mut mended);
            // For a long word they are the best there are; for a short one the similar words come first.
            if n > NGRAM_MAX_CHARS {
                mended.append(&mut out);
                out = mended;
            } else {
                out.append(&mut mended);
            }
        }
        let mut seen = BTreeSet::new();
        out.retain(|s| {
            s != word
                && s.chars().next().is_some_and(char::is_alphanumeric)
                && seen.insert(s.clone())
        });
        out.truncate(MAX_SUGGESTIONS);
        Ok(out)
    }

    /// Adds a word to the user's dictionary of this language: it is right from now on, and the file keeps it. Returns
    /// `false` when it was there already.
    pub fn add_word(&self, lang: &str, word: &str) -> Result<bool> {
        let word = word.trim();
        if !valid_user_word(word) {
            return Err(bad(
                "this is not a word that can be added to the dictionary",
            ));
        }
        let l = self.loaded(lang)?;
        self.refresh_user(&l);
        let mut user = l.user.lock().unwrap();
        if user.words.contains(word) {
            return Ok(false);
        }
        if user.words.len() >= MAX_USER_WORDS {
            return Err(bad("the user dictionary is full"));
        }
        let mut next = user.words.clone();
        next.insert(word.to_owned());
        let mut text = next
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        if let Some(parent) = user.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        fileio::write_private_atomic(&user.path, text.as_bytes())?;
        user.seen = std::fs::metadata(&user.path)
            .and_then(|m| m.modified())
            .ok();
        user.words = next;
        let _ = l.extra.write().unwrap().add(word);
        Ok(true)
    }

    /// Accepts a word until the program is closed, without writing it anywhere. It also stays accepted when the user's
    /// file is read again.
    pub fn ignore_word(&self, lang: &str, word: &str) -> Result<()> {
        let word = word.trim();
        if !valid_user_word(word) {
            return Err(bad("this is not a word that can be ignored"));
        }
        let l = self.loaded(lang)?;
        let mut user = l.user.lock().unwrap();
        if user.ignored.len() < MAX_USER_WORDS {
            user.ignored.insert(word.to_owned());
        }
        let _ = l.extra.write().unwrap().add(word);
        Ok(())
    }
}

/// Whether the dictionary accepts the word (`known` looks a word up). A hyphenated word is right when each part is; in a
/// language with `compounds` a word that is not listed is also right when it is two to four listed words written together.
fn word_ok(known: &dyn Fn(&str) -> bool, compounds: bool, word: &str) -> bool {
    if known(word) {
        return true;
    }
    if word.contains('-') {
        return word
            .split('-')
            .filter(|p| !p.is_empty())
            .all(|p| p.chars().count() < 2 || word_ok(known, compounds, p));
    }
    compounds && compound_ok(known, word)
}

fn compound_ok(known: &dyn Fn(&str) -> bool, word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    if chars.len() < 2 * MIN_PART || chars.len() > MAX_COMPOUND_CHARS {
        return false;
    }
    split_ok(known, &chars, 0, 1)
}

/// Whether `chars[start..]` is a compound: a first part that is a word (or a word with a linking `s` or `e`), and a rest
/// that is a word or again a compound. `parts` counts the parts before this one.
fn split_ok(known: &dyn Fn(&str) -> bool, chars: &[char], start: usize, parts: usize) -> bool {
    let len = chars.len();
    if len - start < 2 * MIN_PART {
        return false;
    }
    let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
    for i in (start + MIN_PART)..=(len - MIN_PART) {
        let left = text(start, i);
        let left_ok = known(&left)
            || (matches!(chars[i - 1], 's' | 'e')
                && i - start > MIN_PART
                && known(&text(start, i - 1)));
        if !left_ok {
            continue;
        }
        let right = text(i, len);
        if known(&right) || (parts + 1 < MAX_PARTS && split_ok(known, chars, i, parts + 1)) {
            return true;
        }
    }
    false
}

/// For a compound with one wrong part (`barnehagelærerutdaningen`): the word with that part corrected. The word is cut
/// at the places where one side is a word (or a compound) and the other is not; for the few cuts that leave the shortest
/// wrong side, the wrong side gets single-edit corrections, which are cheap, and is put together with the side that is right.
fn compound_suggestions(
    dict: &Dictionary,
    known: &dyn Fn(&str) -> bool,
    word: &str,
    out: &mut Vec<String>,
) {
    let chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    if !(2 * MIN_PART + 1..=MAX_COMPOUND_CHARS).contains(&n) || known(word) {
        return;
    }
    let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
    // (length of the wrong side, cut place, whether the left side is the wrong one)
    let mut cuts: Vec<(usize, usize, bool)> = Vec::new();
    for i in MIN_PART..=n - MIN_PART {
        let (left, right) = (text(0, i), text(i, n));
        // A first part may end in the linking s or e of a compound.
        let left_ok = word_ok(known, true, &left)
            || (matches!(chars[i - 1], 's' | 'e')
                && i > MIN_PART
                && word_ok(known, true, &text(0, i - 1)));
        // The part that is right must be a real part of the word, not a short piece that happens to be one.
        match (left_ok, word_ok(known, true, &right)) {
            (true, false) if i >= KEPT_MIN => cuts.push((n - i, i, false)),
            (false, true) if n - i >= KEPT_MIN => cuts.push((i, i, true)),
            _ => {}
        }
    }
    cuts.sort();
    for (_, i, left_wrong) in cuts.into_iter().take(3) {
        let (wrong, kept) = if left_wrong {
            (text(0, i), text(i, n))
        } else {
            (text(i, n), text(0, i))
        };
        let mut fixes = Vec::new();
        dict.suggester()
            .with_ngram_suggestions(false)
            .suggest(&wrong, &mut fixes);
        for f in fixes
            .into_iter()
            .filter(|f| f.chars().count() >= MIN_PART)
            .take(2)
        {
            let whole = if left_wrong {
                format!("{f}{kept}")
            } else {
                format!("{kept}{f}")
            };
            if word_ok(known, true, &whole) {
                out.push(whole);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<&str> {
        tokenize(text).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn plain_words_are_tokens_with_their_places() {
        let t = tokenize("Hello, wörld!");
        assert_eq!(
            t.iter().map(|t| t.text).collect::<Vec<_>>(),
            ["Hello", "wörld"]
        );
        assert_eq!((t[0].start, t[0].end), (0, 5));
        assert_eq!((t[1].start, t[1].end), (7, 12));
    }

    #[test]
    fn places_count_utf16_units() {
        // The emoji is two UTF-16 units; the accented letters one each.
        let t = tokenize("😀 café teh");
        assert_eq!(t[0].text, "café");
        assert_eq!((t[0].start, t[0].end), (3, 7));
        assert_eq!((t[1].start, t[1].end), (8, 11));
    }

    #[test]
    fn apostrophes_inside_words_stay_and_at_the_ends_go() {
        assert_eq!(
            words("don't 'quoted' rock’n’roll"),
            ["don't", "quoted", "rock’n’roll"]
        );
    }

    #[test]
    fn hyphenated_words_are_one_token_and_dashes_at_the_ends_go() {
        assert_eq!(
            words("well-known -dash dash- state-of-the-art"),
            ["well-known", "dash", "dash", "state-of-the-art"]
        );
    }

    #[test]
    fn web_addresses_email_and_paths_are_skipped() {
        assert_eq!(
            words("see https://example.com/some/path now"),
            ["see", "now"]
        );
        assert_eq!(
            words("[link text](https://example.com/x) after"),
            ["link", "text", "after"]
        );
        assert_eq!(
            words("www.example.com and mailto:me@example.org ok"),
            ["and", "ok"]
        );
        assert_eq!(words("mail jane.doe@example.com today"), ["mail", "today"]);
        assert_eq!(
            words("open /usr/local/bin and ./run and C:\\Users\\me and ~/notes"),
            ["open", "and", "and", "and"]
        );
        assert_eq!(words("src/lib/mod here"), ["here"]);
        // One slash is two words.
        assert_eq!(words("and/or"), ["and", "or"]);
    }

    #[test]
    fn names_from_code_are_skipped() {
        assert_eq!(
            words("camelCase PascalCase snake_case kebab-case CONSTANT_NAME iPhone"),
            ["kebab-case"]
        );
        assert!(words("v2 x86 0xFF 3rd deadbeef42 a1b2").is_empty());
        assert_eq!(words("HTTP NASA API word"), ["word"]);
    }

    #[test]
    fn marks_and_escapes_are_skipped() {
        assert_eq!(words("@user #tag $var &amp; <div> text"), ["text"]);
        // A backslash escape in a string: the n of \n and the t of \t are not words.
        assert_eq!(words(r"line\nbreak and \tab"), ["line", "and"]);
    }

    #[test]
    fn words_joined_by_a_dot_are_skipped() {
        assert_eq!(
            words("file.txt Node.js example.com end. Next"),
            ["end", "Next"]
        );
        assert_eq!(words("e.g. this"), ["this"]);
    }

    #[test]
    fn single_letters_long_runs_and_other_scripts_are_skipped() {
        assert_eq!(words("a I b word"), ["word"]);
        let long = "x".repeat(MAX_WORD_CHARS + 1);
        assert_eq!(words(&format!("{long} ok")), ["ok"]);
        assert_eq!(words("日本語 Привет καλημέρα word"), ["word"]);
    }

    #[test]
    fn decomposed_letters_stay_in_one_word() {
        let t = tokenize("cafe\u{301} ok");
        assert_eq!(t[0].text, "cafe\u{301}");
        assert_eq!((t[0].start, t[0].end), (0, 5));
    }

    #[test]
    fn the_tokeniser_survives_any_text_and_its_places_always_match_the_text() {
        // A small generator (no extra crates): strings made of the awkward characters, many thousands of them.
        let alphabet: Vec<char> =
            "ab Zé\u{301}\u{1F600}日\u{410}-_'’./\\:@#$&<>()[]\"`\n\t\u{a0}\u{200b}0x9"
                .chars()
                .collect();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..4000 {
            let mut s = String::new();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let len = (seed % 40) as usize;
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                s.push(alphabet[(seed % alphabet.len() as u64) as usize]);
            }
            let units: Vec<u16> = s.encode_utf16().collect();
            let mut last_end = 0;
            for t in tokenize(&s) {
                assert!(t.start < t.end && t.end <= units.len(), "{s:?}: {t:?}");
                assert!(
                    t.start >= last_end,
                    "{s:?}: tokens overlap or are out of order"
                );
                assert_eq!(
                    String::from_utf16(&units[t.start..t.end]).unwrap(),
                    t.text,
                    "{s:?}"
                );
                last_end = t.end;
            }
        }
    }

    #[test]
    fn empty_and_blank_text_has_no_tokens() {
        assert!(tokenize("").is_empty());
        assert!(tokenize("  \n\t ").is_empty());
        assert!(tokenize("123 456 -- ...").is_empty());
    }

    // ---- the checker (needs the real word lists, so these are the slow tests) ------------------------------------------

    fn checker() -> (SpellChecker, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (SpellChecker::new(dir.path().join("spelling")), dir)
    }

    /// The text of each misspelling, found by its place (UTF-16 units) in the text that was checked.
    fn missed(text: &str, r: &Report) -> Vec<String> {
        let u: Vec<u16> = text.encode_utf16().collect();
        r.misses
            .iter()
            .map(|m| String::from_utf16(&u[m.start..m.end]).unwrap())
            .collect()
    }

    #[test]
    fn english_finds_misspellings_and_reports_their_places() {
        let (c, _d) = checker();
        let text = "The quick brown fox jumpd over teh lazy dog. Colour is not color.";
        let r = c.check("en-US", text).unwrap();
        assert_eq!(missed(text, &r), ["jumpd", "teh", "Colour"]);
        let r = c.check("en-GB", text).unwrap();
        assert_eq!(missed(text, &r), ["jumpd", "teh", "color"]);
        assert!(!r.truncated);
    }

    #[test]
    fn english_accepts_inflections_and_names_from_code_are_not_flagged() {
        let (c, _d) = checker();
        let text =
            "Running quickly, they've decided: myVariable, snake_case, https://x.test/a, HTTP, v2.";
        assert!(c.check("en-US", text).unwrap().misses.is_empty());
    }

    #[test]
    fn hyphenated_words_are_right_when_their_parts_are() {
        let (c, _d) = checker();
        assert!(c.check_word("en-US", "well-known").unwrap());
        assert!(!c.check_word("en-US", "well-knwon").unwrap());
    }

    #[test]
    fn suggestions_come_first_with_the_likely_word() {
        let (c, _d) = checker();
        let s = c.suggest("en-US", "teh").unwrap();
        assert!(s.contains(&"the".to_owned()), "{s:?}");
        assert!(s.len() <= MAX_SUGGESTIONS);
        assert!(!s.contains(&"teh".to_owned()));
        // Nothing for a word that is far too long.
        assert!(c
            .suggest("en-US", &"a".repeat(MAX_WORD_CHARS + 1))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn norwegian_checks_words_and_compounds() {
        let (c, _d) = checker();
        for ok in [
            "hus",
            "barnehage",
            "arbeidsliv",
            "Oslo",
            "barnehagelærer",
            "bilhus",
            "sommerferiehus",
            "dagligvarebutikken",
        ] {
            assert!(c.check_word("nb", ok).unwrap(), "{ok}");
        }
        for bad in ["barnehgae", "ikkke", "xyzqwe", "barnehagxyzqwe"] {
            assert!(!c.check_word("nb", bad).unwrap(), "{bad}");
        }
        let text = "Vi gikk til barnehagen i går.";
        assert!(c.check("nb", text).unwrap().misses.is_empty());
        let s = c.suggest("nb", "ikkke").unwrap();
        assert!(s.contains(&"ikke".to_owned()), "{s:?}");
    }

    #[test]
    fn long_words_get_their_corrections_quickly_and_a_compound_is_mended_at_its_wrong_part() {
        use std::time::{Duration, Instant};
        let (c, _d) = checker();
        c.warm_up("nb").unwrap();
        // 47 letters with a wrong last part, 24 and 31 letters, and 64 letters of nonsense.
        let cases = [
            (
                "kommunestyrerepresentantenesreiseregningsskjemma",
                "kommunestyrerepresentantenesreiseregningsskjema",
            ),
            ("barnehagelærerutdaningen", "barnehagelærerutdanningen"),
            (
                "sommerferiehusetsutleiekontrakkt",
                "sommerferiehusetsutleiekontrakt",
            ),
        ];
        for (wrong, right) in cases {
            let t = Instant::now();
            let s = c.suggest("nb", wrong).unwrap();
            let took = t.elapsed();
            assert!(took < Duration::from_millis(1500), "{wrong}: {took:?}");
            assert!(s.contains(&right.to_owned()), "{wrong}: {s:?} in {took:?}");
        }
        let t = Instant::now();
        let _ = c.suggest("nb", &"qxz".repeat(21)).unwrap();
        assert!(
            t.elapsed() < Duration::from_millis(1500),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn a_question_that_a_newer_one_overtook_is_dropped_and_only_one_runs_at_a_time() {
        use std::sync::atomic::Ordering::SeqCst;
        let (c, _d) = checker();
        c.warm_up("en-US").unwrap();
        // Hold the turn, as a long question would, and ask twice.
        let turn = c.suggest_gate.lock().unwrap();
        std::thread::scope(|s| {
            let first = s.spawn(|| c.suggest("en-US", "teh"));
            while c.suggest_gen.load(SeqCst) < 1 {
                std::thread::yield_now();
            }
            let second = s.spawn(|| c.suggest("en-US", "teh"));
            while c.suggest_gen.load(SeqCst) < 2 {
                std::thread::yield_now();
            }
            drop(turn);
            assert!(first.join().unwrap().unwrap().is_empty());
            assert!(second.join().unwrap().unwrap().contains(&"the".to_owned()));
        });
    }

    #[test]
    fn adding_a_word_does_not_wait_for_a_long_question() {
        let (c, _d) = checker();
        c.warm_up("nb").unwrap();
        std::thread::scope(|s| {
            let slow = s.spawn(|| c.suggest("nb", "skjemmaet"));
            std::thread::sleep(std::time::Duration::from_millis(30));
            let t = std::time::Instant::now();
            c.add_word("nb", "Zorbulon").unwrap();
            assert!(
                t.elapsed() < std::time::Duration::from_millis(200),
                "{:?}",
                t.elapsed()
            );
            assert!(c.check_word("nb", "Zorbulon").unwrap());
            slow.join().unwrap().unwrap();
        });
    }

    #[test]
    fn an_ignored_word_stays_accepted_when_the_user_file_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spelling");
        let c = SpellChecker::new(&path);
        c.ignore_word("en-US", "Zorbulon").unwrap();
        c.add_word("en-US", "Flurbo").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::write(path.join("en-US.txt"), "Plonk\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path.join("en-US.txt"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(c.check_word("en-US", "Plonk").unwrap());
        assert!(!c.check_word("en-US", "Flurbo").unwrap());
        assert!(c.check_word("en-US", "Zorbulon").unwrap());
    }

    #[test]
    fn an_unknown_language_is_an_error() {
        let (c, _d) = checker();
        assert!(c.check("xx", "text").is_err());
        assert!(c.suggest("../etc", "x").is_err());
        assert!(c.add_word("xx", "word").is_err());
    }

    #[test]
    fn added_words_are_right_from_then_on_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spelling");
        let c = SpellChecker::new(&path);
        assert!(!c.check_word("en-US", "Zorbulon").unwrap());
        assert!(c.add_word("en-US", "Zorbulon").unwrap());
        assert!(!c.add_word("en-US", "Zorbulon").unwrap());
        assert!(c.check_word("en-US", "Zorbulon").unwrap());
        // The other language has not got it.
        assert!(!c.check_word("en-GB", "Zorbulon").unwrap());
        assert_eq!(
            std::fs::read_to_string(path.join("en-US.txt")).unwrap(),
            "Zorbulon\n"
        );
        drop(c);
        let again = SpellChecker::new(&path);
        assert!(again.check_word("en-US", "Zorbulon").unwrap());
    }

    #[test]
    fn a_word_that_cannot_be_in_a_dictionary_file_is_refused() {
        let (c, _d) = checker();
        for w in [
            "",
            "two words",
            "a/b",
            "word/XYZ",
            "123",
            "line\nbreak",
            &"x".repeat(MAX_WORD_CHARS + 1),
        ] {
            assert!(c.add_word("en-US", w).is_err(), "{w:?}");
            assert!(c.ignore_word("en-US", w).is_err(), "{w:?}");
        }
    }

    #[test]
    fn editing_the_user_file_takes_effect_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spelling");
        let c = SpellChecker::new(&path);
        assert!(c.add_word("en-US", "Zorbulon").unwrap());
        assert!(c.check_word("en-US", "Zorbulon").unwrap());
        // The user removes the word and adds another by hand.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(path.join("en-US.txt"), "Flurbo\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let f = std::fs::File::options()
            .write(true)
            .open(path.join("en-US.txt"))
            .unwrap();
        f.set_modified(later).unwrap();
        assert!(!c.check_word("en-US", "Zorbulon").unwrap());
        assert!(c.check_word("en-US", "Flurbo").unwrap());
    }

    #[test]
    fn ignoring_a_word_does_not_write_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spelling");
        let c = SpellChecker::new(&path);
        c.ignore_word("en-US", "Zorbulon").unwrap();
        assert!(c.check_word("en-US", "Zorbulon").unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn the_user_dictionary_file_is_created_empty_for_opening() {
        let dir = tempfile::tempdir().unwrap();
        let c = SpellChecker::new(dir.path().join("spelling"));
        let p = c.user_dictionary_path("nb").unwrap();
        assert!(p.ends_with("nb.txt"));
        assert_eq!(std::fs::read(&p).unwrap(), b"");
        assert!(c.user_dictionary_path("../x").is_err());
    }

    #[test]
    fn a_hostile_user_file_is_tamed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spelling");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("en-US.txt"),
            "good\nbad/FLAGS\ntwo words\n\u{0}nul\nZorbulon  \n",
        )
        .unwrap();
        let c = SpellChecker::new(&path);
        assert!(c.check_word("en-US", "Zorbulon").unwrap());
        assert!(!c.check_word("en-US", "nul").unwrap());
        assert!(!c.check_word("en-US", "qzxv").unwrap());
    }

    #[test]
    fn long_texts_are_cut_and_many_misses_are_capped() {
        let (c, _d) = checker();
        let text = "teh ".repeat(MAX_TEXT_CHARS / 2);
        let r = c.check("en-US", &text).unwrap();
        assert!(r.truncated);
        assert_eq!(r.misses.len(), MAX_MISSES);
        assert!(r.misses.iter().all(|m| m.end <= MAX_TEXT_CHARS));
    }

    #[test]
    fn the_same_misspelling_twice_is_reported_twice() {
        let (c, _d) = checker();
        let r = c.check("en-US", "teh cat and teh dog").unwrap();
        assert_eq!(
            r.misses,
            [Miss { start: 0, end: 3 }, Miss { start: 12, end: 15 }]
        );
    }

    /// Numbers for docs/spellcheck.md. Run on its own, with optimisations:
    /// `cargo test -p nimble-core --release spell::tests::perf -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn perf() {
        use std::time::Instant;
        let rss = || {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("VmRSS"))
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        };
        println!("start: {}", rss());
        let dir = tempfile::tempdir().unwrap();
        let c = SpellChecker::new(dir.path().join("spelling"));
        for l in LANGUAGES {
            let t = Instant::now();
            c.warm_up(l.id).unwrap();
            println!("load {}: {:?}, {}", l.id, t.elapsed(), rss());
        }
        // A big Markdown-like text: English prose with a few misspellings, 8 MB.
        let para = concat!(
            "The quick brown fox jumps over the lazy dog while the committee reviews the quarterly report. ",
            "Nobody recieved the notice, and teh meeting was moved to a differant room; see https://example.com/a/b for more. ",
            "Use myVariable and snake_case_names, or call foo() with 0xFF. Colour and color are both fine in some places.\n\n"
        );
        let big = para.repeat(8_000_000 / para.len());
        let t = Instant::now();
        let n = tokenize(&big).len();
        println!(
            "tokenize {} MB: {:?} ({n} words)",
            big.len() / 1_000_000,
            t.elapsed()
        );
        let t = Instant::now();
        let r = c.check("en-US", &big).unwrap();
        println!(
            "check first {} chars: {:?} ({} misses, truncated {})",
            MAX_TEXT_CHARS,
            t.elapsed(),
            r.misses.len(),
            r.truncated
        );
        let view: String = big.chars().take(60_000).collect();
        let t = Instant::now();
        let r = c.check("en-US", &view).unwrap();
        println!(
            "check one screen pass (60000 chars): {:?} ({} misses)",
            t.elapsed(),
            r.misses.len()
        );
        let t = Instant::now();
        for _ in 0..20 {
            let _ = c.check("en-US", &view).unwrap();
        }
        println!("check 60000 chars, mean of 20: {:?}", t.elapsed() / 20);
        // Norwegian, with compounds.
        let nb = "Vi gikk til barnehagen sammen med sommerferiehuset og dagligvarebutikken, men ingen leverte inn skjemaet i tide. Det ble en lang og kald vinter.\n".repeat(400);
        let t = Instant::now();
        let r = c.check("nb", &nb).unwrap();
        println!(
            "check nb {} chars: {:?} ({} misses)",
            nb.len(),
            t.elapsed(),
            r.misses.len()
        );
        let t = Instant::now();
        let r = c
            .check("nb", "barnehgae sommerferihus ikkke skjemmaet")
            .unwrap();
        println!(
            "check nb with 4 misses: {:?} ({} misses)",
            t.elapsed(),
            r.misses.len()
        );
        for (lang, w) in [
            ("en-US", "recieve"),
            ("en-US", "differant"),
            ("nb", "barnehgae"),
            ("nb", "sommerferihus"),
            ("nb", "skjemmaet"),
            ("nb", "barnehagelærerutdaningen"),
            ("nb", "kommunestyrerepresentantenesreiseregningsskjemma"),
            (
                "nb",
                "qxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxzqxz",
            ),
        ] {
            let t = Instant::now();
            let s = c.suggest(lang, w).unwrap();
            println!("suggest {lang} {w}: {:?} {s:?}", t.elapsed());
        }
        println!("end: {}", rss());
    }

    #[test]
    fn every_language_loads() {
        let (c, _d) = checker();
        for l in LANGUAGES {
            c.warm_up(l.id).unwrap();
        }
        assert_eq!(languages().len(), LANGUAGES.len());
    }
}
