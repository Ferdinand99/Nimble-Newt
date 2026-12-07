//! The edits are checked against a naive model: the file split into lines (bytes and terminator) in a vector, edited
//! with the same rules, and written out by concatenation. Random files in every encoding go through the real code with
//! small index chunks and checkpoints, so pieces, chunk edges and checkpoints all get crossed.

use super::*;
use crate::largefile::{self, decode_bytes, Unit};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

static NO: AtomicBool = AtomicBool::new(false);

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() % n.max(1)
    }
}

fn opts(chunk: usize, cp: u64) -> IndexOptions {
    IndexOptions {
        checkpoint_lines: cp,
        chunk_bytes: chunk,
    }
}

fn open(p: &Path, o: IndexOptions, enc: Option<TextEncoding>) -> LargeDoc {
    let (d, _) = LargeDoc::open(p, o, enc).unwrap();
    d.file().index_all(&NO).unwrap();
    d
}

fn q(pattern: &str, regex: bool) -> LargeQuery {
    LargeQuery {
        pattern: pattern.into(),
        regex,
        case_sensitive: false,
        whole_word: false,
    }
}

// ---- the model -------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Model {
    enc: TextEncoding,
    unit: Unit,
    bom: Vec<u8>,
    /// Content (without terminator) and terminator of every line.
    lines: Vec<(Vec<u8>, Term)>,
    dominant: Term,
}

impl Model {
    fn parse(raw: &[u8], enc: TextEncoding, dominant: Term) -> Model {
        let unit = Unit::of(enc);
        let w = unit.width();
        let bom = largefile::bom_len_for(enc, raw) as usize;
        let mut lines = Vec::new();
        let mut st = bom;
        while st < raw.len() {
            let rest = &raw[st..];
            let (content, term, used) = match unit.find_nl(rest) {
                Some(i) => {
                    let c = &rest[..i];
                    if unit.ends_with_cr(c) {
                        (&c[..c.len() - w], Term::CrLf, i + w)
                    } else {
                        (c, Term::Lf, i + w)
                    }
                }
                None => {
                    if unit.ends_with_cr(rest) {
                        (&rest[..rest.len() - w], Term::Cr, rest.len())
                    } else {
                        (rest, Term::None, rest.len())
                    }
                }
            };
            lines.push((content.to_vec(), term));
            st += used;
        }
        Model {
            enc,
            unit,
            bom: raw[..bom].to_vec(),
            lines,
            dominant,
        }
    }

    fn text(&self, i: usize) -> String {
        decode_bytes(self.enc, &self.lines[i].0, false).into_owned()
    }

    fn texts(&self) -> Vec<String> {
        (0..self.lines.len()).map(|i| self.text(i)).collect()
    }

    fn editable(&self, i: usize) -> bool {
        let t = self.text(i);
        !t.contains('\r')
            && self.lines[i].0.len() <= MAX_EDIT_LINE_BYTES
            && encode_line(&t, self.enc).as_deref() == Some(&self.lines[i].0[..])
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = self.bom.clone();
        let n = self.lines.len();
        for (i, (c, t)) in self.lines.iter().enumerate() {
            out.extend_from_slice(c);
            let t = match (t, i + 1 == n) {
                (Term::None, false) => self.dominant,
                (Term::Cr, false) => Term::CrLf,
                (t, _) => *t,
            };
            out.extend_from_slice(&term_bytes(self.unit, t));
        }
        out
    }

    /// What `LargeDoc::edit` does. `Ok(true)` when something changed.
    fn edit(
        &mut self,
        first: usize,
        count: usize,
        texts: &[String],
    ) -> std::result::Result<bool, ()> {
        let total = self.lines.len();
        if first > total || count > total - first {
            return Err(());
        }
        if !texts.is_empty() {
            if (first..first + count).any(|i| !self.editable(i)) {
                return Err(());
            }
            if count == texts.len() && (0..count).all(|k| self.text(first + k) == texts[k]) {
                return Ok(false);
            }
        } else if count == 0 {
            return Ok(false);
        }
        let t_first = (count > 0).then(|| self.lines[first].1);
        let t_last = if count > 0 {
            Some(self.lines[first + count - 1].1)
        } else if first == total && total > 0 {
            Some(self.lines[total - 1].1)
        } else {
            None
        };
        let fill = match t_first {
            Some(t @ (Term::Lf | Term::CrLf)) => t,
            _ => self.dominant,
        };
        let mut new = Vec::new();
        for (i, t) in texts.iter().enumerate() {
            let bytes = encode_line(t, self.enc).ok_or(())?;
            let term = if i + 1 == texts.len() {
                t_last.unwrap_or(fill)
            } else {
                fill
            };
            new.push((bytes, term));
        }
        self.lines.splice(first..first + count, new);
        Ok(true)
    }

    /// Non-empty matches as (line, UTF-16 column, length).
    fn matches(&self, re: &Regex) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        for (i, t) in self.texts().iter().enumerate() {
            for m in re.find_iter(t).filter(|m| !m.is_empty()) {
                out.push((i as u64, utf16_len(&t[..m.start()]), utf16_len(m.as_str())));
            }
        }
        out
    }

    fn search(
        &self,
        re: &Regex,
        from: SearchPos,
        dir: Direction,
    ) -> Option<(u64, usize, usize, bool)> {
        let all = self.matches(re);
        let key = |m: &(u64, usize, usize)| (m.0, m.1);
        let at = (from.line, from.column);
        match dir {
            Direction::Forward => all
                .iter()
                .find(|m| key(m) >= at)
                .map(|m| (m.0, m.1, m.2, false))
                .or_else(|| all.first().map(|m| (m.0, m.1, m.2, true))),
            Direction::Backward => all
                .iter()
                .rev()
                .find(|m| key(m) < at)
                .map(|m| (m.0, m.1, m.2, false))
                .or_else(|| {
                    all.last()
                        .map(|m| (m.0, m.1, m.2, (from.line as usize) < self.lines.len()))
                }),
        }
    }

    /// What `LargeDoc::replace_all` does (plain text patterns only). `Ok(true)` when something changed.
    fn replace_all(&mut self, re: &Regex, rep: &str) -> bool {
        let mut changed = false;
        for i in 0..self.lines.len() {
            let t = self.text(i);
            if !re.find_iter(&t).any(|m| !m.is_empty()) || !self.editable(i) {
                continue;
            }
            let mut out = String::new();
            let mut last = 0;
            for m in re.find_iter(&t).filter(|m| !m.is_empty()) {
                out.push_str(&t[last..m.start()]);
                out.push_str(rep);
                last = m.end();
            }
            out.push_str(&t[last..]);
            if out == t {
                continue;
            }
            if let Some(b) = encode_line(&out, self.enc) {
                self.lines[i].0 = b;
                changed = true;
            }
        }
        changed
    }
}

fn dominant_of(d: &LargeDoc) -> Term {
    d.dominant()
}

fn doc_texts(d: &LargeDoc) -> Vec<String> {
    d.read_lines(0, 1 << 20, 100_000)
        .unwrap()
        .lines
        .into_iter()
        .map(|l| l.text)
        .collect()
}

// ---- random files ------------------------------------------------------------------------------------------

const WORDS: &[&str] = &[
    "foo",
    "Bar",
    "foobar",
    "æøå",
    "日本語",
    "😀",
    "x",
    " ",
    "",
    "foo bar",
    "FOO",
    "a.b",
    "\t",
    "bar",
];

fn gen_text(rng: &mut Lcg, lines: usize, eol: usize, trailing: bool) -> String {
    let mut text = String::new();
    for i in 0..lines {
        for _ in 0..rng.below(5) {
            text.push_str(WORDS[rng.below(WORDS.len())]);
        }
        if i + 1 < lines || trailing {
            match eol {
                0 => text.push('\n'),
                1 => text.push_str("\r\n"),
                2 => text.push_str(if rng.below(2) == 0 { "\n" } else { "\r\n" }),
                // lone `\r` inside lines, and a `\r` at the very end
                _ => text.push_str(["\n", "\r\n", "\r\n\r", "\r"][rng.below(4)]),
            }
        }
    }
    text
}

/// (encoding, with BOM)
fn encodings() -> Vec<(TextEncoding, bool)> {
    vec![
        (TextEncoding::Utf8, false),
        (TextEncoding::Utf8Bom, true),
        (TextEncoding::Windows1252, false),
        (TextEncoding::Latin1, false),
        (TextEncoding::Legacy(encoding_rs::SHIFT_JIS), false),
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Be, true),
        (TextEncoding::Utf16Le, false),
        (TextEncoding::Utf16Be, false),
    ]
}

fn encode_file(text: &str, enc: TextEncoding, bom: bool) -> Vec<u8> {
    let mut b = encoding::encode(text, enc).bytes;
    if !bom && matches!(enc, TextEncoding::Utf16Le | TextEncoding::Utf16Be) {
        b.drain(..2);
    }
    b
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn temp_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".nimble-tmp"))
        .collect()
}

// ---- the property test ---------------------------------------------------------------------------------------

fn random_texts(rng: &mut Lcg, n: usize) -> Vec<String> {
    (0..n)
        .map(|_| {
            (0..rng.below(4))
                .map(|_| WORDS[rng.below(WORDS.len())])
                .collect::<String>()
        })
        .collect()
}

fn check_same(d: &LargeDoc, m: &Model, ctx: &str) {
    assert_eq!(doc_texts(d), m.texts(), "{ctx}");
    let st = d.edit_state();
    assert_eq!(st.lines, Some(m.lines.len() as u64), "{ctx}");
    assert_eq!(d.status().total_lines, Some(m.lines.len() as u64), "{ctx}");
}

fn check_search(d: &LargeDoc, m: &Model, rng: &mut Lcg, ctx: &str) {
    let queries = [
        q("foo", false),
        q("ø", false),
        q("[a-z]+", true),
        q("😀", false),
    ];
    let qu = &queries[rng.below(queries.len())];
    let re = qu.build().unwrap();
    let total = m.lines.len() as u64;
    for _ in 0..3 {
        let from = SearchPos {
            line: rng.below(total as usize + 2) as u64,
            column: rng.below(6),
        };
        for dir in [Direction::Forward, Direction::Backward] {
            let got = d
                .search(qu, from, dir, &NO)
                .unwrap()
                .map(|h| (h.line, h.column, h.length, h.wrapped));
            assert_eq!(
                got,
                m.search(&re, from, dir),
                "{ctx} {qu:?} {from:?} {dir:?}"
            );
        }
    }
    assert_eq!(
        d.count_matches(qu, &NO, &mut |_| {}).unwrap(),
        m.matches(&re).len() as u64,
        "{ctx} count {qu:?}"
    );
}

#[test]
fn random_edits_match_the_model() {
    let mut rng = Lcg(42);
    let rounds = if cfg!(debug_assertions) { 6 } else { 30 };
    for round in 0..rounds {
        for (enc, bom) in encodings() {
            let dir = tempfile::tempdir().unwrap();
            let lines = rng.below(30);
            let (eol, trailing) = (rng.below(4), rng.below(2) == 0);
            let text = gen_text(&mut rng, lines, eol, trailing);
            let raw = encode_file(&text, enc, bom);
            let path = write(dir.path(), "f.txt", &raw);
            let o = opts([1, 7, 13, 64][rng.below(4)], [1, 2, 5][rng.below(3)] as u64);
            let d = open(&path, o, Some(enc));
            let mut m = Model::parse(&raw, enc, dominant_of(&d));
            let mut base = m.clone();
            assert_eq!(m.serialize(), raw, "model round trip {enc:?}");
            check_same(&d, &m, "fresh");
            let mut undo: Vec<Model> = Vec::new();
            let mut redo: Vec<Model> = Vec::new();
            let mut saves = 0;
            for step in 0..40 {
                let ctx = format!("round {round} {enc:?} bom {bom} step {step}");
                let total = m.lines.len();
                match rng.below(12) {
                    0..=4 => {
                        let first = rng.below(total + 1);
                        let count = rng.below((total - first).min(3) + 1);
                        let n = rng.below(4);
                        let texts = random_texts(&mut rng, n);
                        let before = m.clone();
                        let want = m.edit(first, count, &texts);
                        let got = d.edit(first as u64, count as u64, texts.clone());
                        match want {
                            Err(()) => {
                                assert!(got.is_err(), "{ctx}: edit should fail");
                                m = before;
                            }
                            Ok(changed) => {
                                got.unwrap_or_else(|e| panic!("{ctx}: {e}"));
                                if changed {
                                    undo.push(before);
                                    redo.clear();
                                }
                            }
                        }
                    }
                    5 => {
                        let got = d.undo().unwrap();
                        match undo.pop() {
                            Some(prev) => {
                                assert!(got.is_some(), "{ctx}");
                                redo.push(std::mem::replace(&mut m, prev));
                            }
                            None => assert!(got.is_none(), "{ctx}"),
                        }
                    }
                    6 => {
                        let got = d.redo().unwrap();
                        match redo.pop() {
                            Some(next) => {
                                assert!(got.is_some(), "{ctx}");
                                undo.push(std::mem::replace(&mut m, next));
                            }
                            None => assert!(got.is_none(), "{ctx}"),
                        }
                    }
                    7 => {
                        let (pat, rep) =
                            [("foo", "Q"), ("ø", "oe"), ("bar", ""), ("x", "😀")][rng.below(4)];
                        let qu = q(pat, false);
                        let before = m.clone();
                        let changed = m.replace_all(&qu.build().unwrap(), rep);
                        let r = d.replace_all(&qu, rep, &NO);
                        if encode_line(rep, enc).is_none() {
                            assert!(r.is_err(), "{ctx}");
                            m = before;
                        } else {
                            r.unwrap_or_else(|e| panic!("{ctx}: {e}"));
                            if changed {
                                undo.push(before);
                                redo.clear();
                            }
                        }
                    }
                    8 => {
                        // Replace one real match.
                        let qu = q("foo", false);
                        let re = qu.build().unwrap();
                        let all = m.matches(&re);
                        if all.is_empty() {
                            continue;
                        }
                        let (line, col, len) = all[rng.below(all.len())];
                        let r = d.replace_one(&qu, line, col, "zz");
                        if !m.editable(line as usize) {
                            assert!(r.is_err(), "{ctx}");
                            continue;
                        }
                        let r = r.unwrap_or_else(|e| panic!("{ctx}: {e}"));
                        assert_eq!((r.line, r.column), (line, col + 2), "{ctx}");
                        let t = m.text(line as usize);
                        let units: Vec<u16> = t.encode_utf16().collect();
                        let mut new: Vec<u16> = units[..col].to_vec();
                        new.extend("zz".encode_utf16());
                        new.extend_from_slice(&units[col + len..]);
                        let new = String::from_utf16(&new).unwrap();
                        let before = m.clone();
                        assert_eq!(m.edit(line as usize, 1, &[new]), Ok(true), "{ctx}");
                        undo.push(before);
                        redo.clear();
                    }
                    9 => check_search(&d, &m, &mut rng, &ctx),
                    _ => {
                        // Save, under another name or in place, and compare the bytes.
                        saves += 1;
                        let to = (saves % 2 == 0).then(|| dir.path().join(format!("s{saves}.txt")));
                        let saved = d
                            .save(to.as_deref(), false, &NO)
                            .unwrap_or_else(|e| panic!("{ctx}: {e}"));
                        let target = to.unwrap_or_else(|| d.file().path());
                        let bytes = std::fs::read(&target).unwrap();
                        assert_eq!(bytes, m.serialize(), "{ctx}: saved bytes");
                        assert_eq!(saved.info.size, bytes.len() as u64, "{ctx}");
                        assert!(
                            saved.status.done,
                            "{ctx}: the index of the new file is built while saving"
                        );
                        assert!(!saved.edit.dirty && !saved.edit.can_undo, "{ctx}");
                        assert!(
                            saved.edit.editable && !saved.edit.saving,
                            "{ctx}: {:?}",
                            saved.edit
                        );
                        assert!(temp_files(dir.path()).is_empty(), "{ctx}");
                        // The index built while writing equals one built from the file.
                        let fresh = open(&target, o, Some(enc));
                        assert_eq!(fresh.file().indexed(), d.file().indexed(), "{ctx}: index");
                        for l in 0..m.lines.len() as u64 {
                            assert_eq!(
                                fresh.file().line_offset(l).unwrap(),
                                d.file().line_offset(l).unwrap(),
                                "{ctx}: line {l}"
                            );
                        }
                        // The file is read back the way it was written (a file that ended without a line break may
                        // have gained one).
                        m = Model::parse(&bytes, enc, m.dominant);
                        base = m.clone();
                        undo.clear();
                        redo.clear();
                    }
                }
                check_same(&d, &m, &ctx);
            }
            check_search(&d, &m, &mut rng, "end");
            // The edits exported as a patch turn the last saved version into the edited text.
            if d.edit_state().dirty && Unit::of(enc) == Unit::Byte {
                let patch = dir.path().join("edits.ed");
                d.export_patch(&patch).unwrap();
                let script = std::fs::read(&patch).unwrap();
                // Line endings are compared with what a save writes by the test with the real tools
                // (tests/large_edit_export.rs); here the text of every line.
                let strip = |v: Vec<Vec<u8>>| -> Vec<Vec<u8>> {
                    v.into_iter()
                        .map(|mut l| {
                            if l.last() == Some(&13) {
                                l.pop();
                            }
                            l
                        })
                        .collect()
                };
                assert_eq!(
                    strip(apply_ed(base.ed_lines(), &script)),
                    strip(m.ed_lines()),
                    "round {round} {enc:?}: patch {}",
                    String::from_utf8_lossy(&script)
                );
            }
            d.save(None, false, &NO).unwrap();
            assert_eq!(std::fs::read(d.file().path()).unwrap(), m.serialize());
        }
    }
}

// ---- byte for byte -----------------------------------------------------------------------------------------

#[test]
fn saving_without_changes_or_after_undoing_them_keeps_every_byte() {
    let mut rng = Lcg(9);
    for (enc, bom) in encodings() {
        for eol in 0..4 {
            let dir = tempfile::tempdir().unwrap();
            let raw = encode_file(&gen_text(&mut rng, 25, eol, eol % 2 == 1), enc, bom);
            // Bytes that are not valid in the encoding must survive too.
            let mut raw = raw;
            if matches!(enc, TextEncoding::Utf8) {
                raw.extend_from_slice(b"\xFF\xFEbad\n");
            }
            let path = write(dir.path(), "f.txt", &raw);
            let d = open(&path, opts(5, 2), Some(enc));
            let copy = dir.path().join("copy.txt");
            d.save(Some(&copy), false, &NO).unwrap();
            assert_eq!(std::fs::read(&copy).unwrap(), raw, "{enc:?} {eol} save as");
            let total = d.edit_state().lines.unwrap();
            if total > 2 {
                d.edit(1, 1, vec!["changed".into()]).ok();
                d.edit(0, 0, vec!["new".into()]).unwrap();
                d.edit(total, 0, vec!["end".into()]).unwrap();
                assert!(d.edit_state().dirty);
                while d.undo().unwrap().is_some() {}
                assert!(!d.edit_state().dirty, "{enc:?} {eol}");
            }
            d.save(None, false, &NO).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), raw, "{enc:?} {eol} in place");
        }
    }
}

#[test]
fn untouched_lines_keep_their_bytes_and_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"one\r\ntwo\nthr\xFFee\r\nfour";
    let path = write(dir.path(), "f.txt", raw);
    let d = open(&path, opts(4, 1), Some(TextEncoding::Utf8));
    // Line 2 has a byte that is not UTF-8: it cannot be edited, but it is kept.
    assert!(!d.line_for_edit(2).unwrap().editable);
    assert_eq!(d.line_for_edit(2).unwrap().reason, Some("invalid"));
    assert!(d.edit(2, 1, vec!["x".into()]).is_err());
    d.edit(1, 1, vec!["TWO".into(), "2b".into()]).unwrap();
    d.edit(4, 1, vec!["FOUR".into()]).unwrap();
    d.save(None, false, &NO).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"one\r\nTWO\n2b\nthr\xFFee\r\nFOUR"
    );
    // Deleting a line that cannot be edited is fine.
    d.edit(3, 1, vec![]).unwrap();
    d.edit(3, 0, vec!["tail".into()]).unwrap();
    d.save(None, false, &NO).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"one\r\nTWO\n2b\ntail\r\nFOUR"
    );
}

// ---- UTF-16 ------------------------------------------------------------------------------------------------

#[test]
fn utf16_lines_are_code_units_and_the_bom_stays() {
    for (enc, bom) in [
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Be, true),
        (TextEncoding::Utf16Le, false),
        (TextEncoding::Utf16Be, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        // U+0A0A has the byte 0x0A in both halves; U+010A in one: neither is a line break.
        let text = "a\u{0A0A}b\r\n\u{010A}😀\nlast";
        let raw = encode_file(text, enc, bom);
        let path = write(dir.path(), "f.txt", &raw);
        let d = if bom {
            let (d, info) = LargeDoc::open(&path, opts(3, 1), None).unwrap();
            assert_eq!(info.encoding, enc);
            assert_eq!(info.bom_len, 2);
            d.file().index_all(&NO).unwrap();
            d
        } else {
            open(&path, opts(3, 1), Some(enc))
        };
        assert_eq!(
            doc_texts(&d),
            ["a\u{0A0A}b", "\u{010A}😀", "last"],
            "{enc:?}"
        );
        let hit = d
            .search(
                &q("😀", false),
                SearchPos { line: 0, column: 0 },
                Direction::Forward,
                &NO,
            )
            .unwrap()
            .unwrap();
        assert_eq!((hit.line, hit.column, hit.length), (1, 1, 2));
        // Line 1 starts after five code units (and the BOM); the emoji after one more.
        assert_eq!(hit.byte_offset, if bom { 2 } else { 0 } + 12);
        d.edit(1, 1, vec!["𝄞 two".into(), "three".into()]).unwrap();
        d.edit(4, 0, vec!["end".into()]).unwrap();
        d.save(None, false, &NO).unwrap();
        // "last" had no line break; it gets the file's own (CRLF: one of each, and CRLF came first).
        assert_eq!(dominant_of(&d), Term::CrLf);
        let want = encode_file("a\u{0A0A}b\r\n𝄞 two\nthree\nlast\r\nend", enc, bom);
        assert_eq!(std::fs::read(&path).unwrap(), want, "{enc:?} {bom}");
        let again = open(&path, opts(3, 1), Some(enc));
        assert_eq!(
            doc_texts(&again),
            ["a\u{0A0A}b", "𝄞 two", "three", "last", "end"]
        );
    }
}

#[test]
fn utf16_with_an_odd_number_of_bytes_is_read_but_not_edited() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = encode_file("one\ntwo\n", TextEncoding::Utf16Le, true);
    raw.push(b'x');
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(4, 1), None);
    assert_eq!(doc_texts(&d)[..2], ["one", "two"]);
    let st = d.edit_state();
    assert!(!st.editable);
    assert_eq!(st.reason, Some("oddLength"));
    assert!(d.edit(0, 1, vec!["x".into()]).is_err());
}

// ---- limits and state ----------------------------------------------------------------------------------------

#[test]
fn editing_waits_for_the_index_and_reports_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\nc\n");
    let (d, _) = LargeDoc::open(&path, opts(2, 1), None).unwrap();
    let st = d.edit_state();
    assert!(!st.editable);
    assert_eq!(st.reason, Some("indexing"));
    assert!(d.edit(0, 1, vec!["x".into()]).is_err());
    d.file().index_all(&NO).unwrap();
    let st = d.edit(0, 1, vec!["x".into()]).unwrap();
    assert!(st.editable && st.dirty && st.can_undo && !st.can_redo);
    assert_eq!(st.lines, Some(3));
    let json = serde_json::to_value(&st).unwrap();
    assert_eq!(json["canUndo"], true);
    assert_eq!(json["limitBytes"], MAX_OVERLAY_BYTES);
    let r = d.read_lines(0, 3, 100).unwrap();
    assert!(r.lines[0].edited && !r.lines[1].edited);
    assert!(d.refresh().is_err(), "no follow mode while there are edits");
}

#[test]
fn every_edit_undo_and_redo_gets_a_new_revision_that_never_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\nc\n");
    let d = open(&path, opts(4, 1), None);
    assert_eq!(d.edit_state().revision, 0, "no edits, no revision");
    let mut seen = vec![d.edit(0, 1, vec!["x".into()]).unwrap()];
    // Undo, then a different edit of the same size: the counts (one step, the same bytes) are as before, the revision is not.
    seen.push(d.undo().unwrap().unwrap().state);
    seen.push(d.edit(0, 1, vec!["y".into()]).unwrap());
    assert_eq!(seen[0].changes, seen[2].changes);
    assert_eq!(seen[0].used_bytes, seen[2].used_bytes);
    assert_eq!(seen[0].can_undo, seen[2].can_undo);
    assert_eq!(seen[0].can_redo, seen[2].can_redo);
    // Undo and redo move it too, and the state read without a change says the same.
    seen.push(d.undo().unwrap().unwrap().state);
    seen.push(d.redo().unwrap().unwrap().state);
    assert_eq!(d.edit_state().revision, seen[4].revision);
    let mut revisions: Vec<u64> = seen.iter().map(|s| s.revision).collect();
    revisions.sort_unstable();
    revisions.dedup();
    assert_eq!(revisions.len(), seen.len(), "{seen:?}");
    assert!(seen.iter().all(|s| s.revision > 0));
    // It is in what the viewer is sent.
    assert_eq!(
        serde_json::to_value(&seen[0]).unwrap()["revision"],
        seen[0].revision
    );
}

#[test]
fn typed_text_must_fit_the_encoding_and_hold_no_line_break() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"caf\xE9\nb\n");
    let d = open(&path, opts(4, 1), Some(TextEncoding::Latin1));
    assert!(matches!(
        d.edit(0, 1, vec!["😀".into()]),
        Err(Error::Lossy(_))
    ));
    assert!(d.edit(0, 1, vec!["a\nb".into()]).is_err());
    assert!(d.edit(0, 1, vec!["a\rb".into()]).is_err());
    assert!(!d.edit_state().dirty);
    d.edit(0, 1, vec!["naïve".into()]).unwrap();
    d.save(None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"na\xEFve\nb\n");
    let cr = write(dir.path(), "cr.txt", b"a\rb\nc\n");
    let d = open(&cr, opts(4, 1), None);
    assert_eq!(d.line_for_edit(0).unwrap().reason, Some("cr"));
}

#[test]
fn memory_limit_drops_old_undo_steps_and_then_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = Vec::new();
    for i in 0..200 {
        raw.extend_from_slice(format!("line {i}\n").as_bytes());
    }
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(64, 4), None);
    let big = |i: u64| format!("{i:08}{}", "x".repeat(MAX_EDIT_LINE_BYTES - 16));
    let per = big(0).len() as u64 + LINE_COST;
    let fit = MAX_OVERLAY_BYTES / per;
    // The same line again and again: every step keeps the text it replaced, for undo.
    for i in 0..fit + 5 {
        d.edit(0, 1, vec![big(i)]).unwrap();
        assert!(d.edit_state().used_bytes <= MAX_OVERLAY_BYTES);
    }
    // The oldest steps went to make room; the newest can still be undone.
    let st = d.edit_state();
    assert!(st.changes < fit + 5 && st.changes > fit - 5, "{st:?}");
    assert!(d.undo().unwrap().is_some());
    assert_eq!(d.line_for_edit(0).unwrap().text, big(fit + 3));
    // An edit bigger than everything that can be dropped is refused and changes nothing.
    let lines: Vec<String> = (0..70).map(big).collect();
    let before = doc_texts(&d);
    assert!(matches!(d.edit(150, 0, lines), Err(Error::Limit(_))));
    assert_eq!(doc_texts(&d), before);
}

#[test]
fn replace_all_is_one_step_and_skips_lines_it_cannot_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(
        dir.path(),
        "f.txt",
        b"foo 1\nbar\nfoo\rfoo\nfoo \xFF\nfoo foo\n",
    );
    let d = open(&path, opts(3, 1), Some(TextEncoding::Utf8));
    let r = d.replace_all(&q("foo", false), "baz", &NO).unwrap();
    assert_eq!((r.lines, r.replacements, r.skipped), (2, 3, 2));
    assert_eq!(doc_texts(&d)[0], "baz 1");
    assert_eq!(doc_texts(&d)[4], "baz baz");
    assert!(d.undo().unwrap().is_some());
    assert!(!d.edit_state().dirty);
    // Groups in a regular expression.
    let r = d.replace_all(&q("(f)(o+)", true), "$2$1", &NO).unwrap();
    assert_eq!(r.lines, 2);
    assert_eq!(doc_texts(&d)[0], "oof 1");
    assert!(d.replace_all(&q("bar", false), "a\nb", &NO).is_err());
    d.save(None, false, &NO).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"oof 1\nbar\nfoo\rfoo\nfoo \xFF\noof oof\n"
    );
}

// ---- outside changes -----------------------------------------------------------------------------------------

fn wait_for_new_mtime() {
    // Some file systems keep modification times in whole seconds.
    std::thread::sleep(Duration::from_millis(1100));
}

#[test]
fn a_file_changed_on_disk_is_not_overwritten_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"one\ntwo\nthree\n".repeat(50);
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(16, 2), None);
    assert_eq!(
        d.check_disk().unwrap(),
        DiskState {
            changed: false,
            missing: false
        }
    );
    d.edit(0, 1, vec!["ONE".into()]).unwrap();

    // Another program appends a line.
    wait_for_new_mtime();
    let mut grown = raw.clone();
    grown.extend_from_slice(b"appended\n");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"appended\n")
        .unwrap();
    assert!(d.check_disk().unwrap().changed);
    assert!(matches!(d.save(None, false, &NO), Err(Error::Conflict(_))));
    assert_eq!(std::fs::read(&path).unwrap(), grown, "untouched");
    assert!(temp_files(dir.path()).is_empty());
    assert!(d.edit_state().dirty, "the edits are kept");
    // Saving under another name works: the part that was indexed is intact.
    let other = dir.path().join("other.txt");
    d.save(Some(&other), false, &NO).unwrap();
    let mut want = raw.clone();
    want.splice(0..3, b"ONE".iter().copied());
    assert_eq!(std::fs::read(&other).unwrap(), want);
}

#[test]
fn a_file_changed_in_place_is_never_mixed_into_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"aaaa\nbbbb\ncccc\ndddd\n".repeat(100);
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(16, 2), None);
    d.edit(0, 1, vec!["AAAA".into()]).unwrap();
    // Same size, one byte in the middle changed, and the modification time put back: only the full CRC sees it.
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut changed = raw.clone();
    changed[1003] = b'X';
    {
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        largefile_write_at(&f, &changed[1003..1004], 1003);
        f.set_modified(mtime).unwrap();
    }
    // Overwriting without asking is refused only when the sample or the time shows the change; with `force` the CRC
    // check refuses it in any case.
    let e = d.save(None, true, &NO).unwrap_err();
    assert!(matches!(e, Error::Detached(_)), "{e}");
    assert!(
        e.to_string()
            .contains("changed in place by another program"),
        "{e}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), changed, "untouched");
    assert!(temp_files(dir.path()).is_empty());
    assert!(d.edit_state().dirty);
}

fn largefile_write_at(f: &File, b: &[u8], off: u64) {
    #[cfg(unix)]
    std::os::unix::fs::FileExt::write_all_at(f, b, off).unwrap();
    #[cfg(windows)]
    {
        let n = std::os::windows::fs::FileExt::seek_write(f, b, off).unwrap();
        assert_eq!(n, b.len());
    }
}

#[test]
fn overwrite_after_a_conflict_saves_the_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"one\ntwo\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(1, 1, vec!["TWO".into()]).unwrap();
    wait_for_new_mtime();
    // Touched: same bytes, new time.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    assert!(matches!(d.save(None, false, &NO), Err(Error::Conflict(_))));
    d.save(None, true, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"one\nTWO\n");
    assert!(!d.check_disk().unwrap().changed);
    // A deleted file is a conflict too; overwriting writes it again.
    d.edit(0, 1, vec!["ONE".into()]).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(d.check_disk().unwrap().missing);
    assert!(matches!(d.save(None, false, &NO), Err(Error::Conflict(_))));
    d.save(None, true, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"ONE\nTWO\n");
}

// ---- failures while saving -----------------------------------------------------------------------------------

#[test]
fn a_failed_write_leaves_the_original_and_the_edits() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"0123456789\n".repeat(5000);
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(1000, 10), None);
    d.edit(10, 2, vec!["x".into()]).unwrap();
    for at in [0, 1, 4096, 30_000, raw.len() as u64 - 30] {
        d.fail_after.store(at, Ordering::Relaxed);
        let e = d.save(None, false, &NO).unwrap_err();
        assert!(e.to_string().contains("injected"), "{e}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            raw,
            "untouched after failing at {at}"
        );
        assert!(temp_files(dir.path()).is_empty(), "temporary file removed");
        assert!(d.edit_state().dirty);
        assert!(!d.edit_state().saving);
    }
    d.fail_after.store(u64::MAX, Ordering::Relaxed);
    d.save(None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap().len(), raw.len() - 20);
}

#[test]
fn a_cancelled_save_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"abc\n".repeat(1000);
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(64, 4), None);
    d.edit(0, 1, vec!["x".into()]).unwrap();
    let yes = AtomicBool::new(true);
    assert!(largefile::is_cancelled(
        &d.save(None, false, &yes).unwrap_err()
    ));
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    assert!(temp_files(dir.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn a_folder_without_write_access_is_refused_and_never_written_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("ro");
    std::fs::create_dir(&sub).unwrap();
    let path = write(&sub, "f.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = d.save(None, false, &NO);
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Root may write anyway; then the save simply worked.
    if let Err(e) = r {
        assert!(e.to_string().contains("temporary file"), "{e}");
        assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
    }
}

#[test]
fn saving_keeps_a_symbolic_link_and_the_file_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let d = open(&link, opts(4, 1), None);
        d.edit(0, 1, vec!["A".into()]).unwrap();
        d.save(None, false, &NO).unwrap();
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&path).unwrap(), b"A\nb\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        assert_eq!(d.file().path(), link);
    }
    #[cfg(not(unix))]
    {
        let d = open(&path, opts(4, 1), None);
        d.edit(0, 1, vec!["A".into()]).unwrap();
        d.save(None, false, &NO).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"A\nb\n");
    }
}

/// The original is open in the viewer while the save replaces it (on Windows that needs the POSIX rename).
#[test]
fn the_open_original_is_replaced_and_read_again_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"line\n".repeat(10_000);
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(4096, 100), None);
    d.edit(5000, 1, vec!["middle".into()]).unwrap();
    // A reader holds the old handle across the save, like a search would.
    let old = d.file().handle();
    d.save(None, false, &NO).unwrap();
    drop(old);
    assert_eq!(doc_texts(&d)[5000], "middle");
    assert_eq!(d.read_lines(9999, 2, 100).unwrap().lines.len(), 1);
    d.edit(0, 1, vec!["first".into()]).unwrap();
    d.save(None, false, &NO).unwrap();
    let got = std::fs::read(&path).unwrap();
    assert!(got.starts_with(b"first\nline\n"));
}

// ---- killed in the middle of a save ------------------------------------------------------------------------

const KILL_ENV: &str = "NN_LARGE_KILL_CHILD";

/// The edits both the child and the parent make.
fn kill_edits(d: &LargeDoc) {
    let total = d.edit_state().lines.unwrap();
    for i in 0..40u64 {
        let at = i * (total / 41) + 7;
        d.edit(at, 1, vec![format!("edited line {i} ✓")]).unwrap();
    }
    d.edit(3, 2, vec![]).unwrap();
    d.edit(0, 0, vec!["inserted at the top".into()]).unwrap();
}

fn kill_file() -> Vec<u8> {
    let mut raw = Vec::with_capacity(48 << 20);
    let mut i = 0u64;
    while raw.len() < 48 << 20 {
        raw.extend_from_slice(
            format!("{i:010} the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
        i += 1;
    }
    raw
}

/// Run by `kill_during_save_never_leaves_a_truncated_file` in a child process: saves `f.txt` in the folder named by the
/// environment and says how far it got. Does nothing when run on its own.
#[test]
#[ignore = "child process of kill_during_save_never_leaves_a_truncated_file"]
fn kill_child() {
    let Ok(dir) = std::env::var(KILL_ENV) else {
        return;
    };
    let path = Path::new(&dir).join("f.txt");
    let d = Arc::new(open(&path, IndexOptions::default(), None));
    kill_edits(&d);
    let watcher = {
        let d = d.clone();
        std::thread::spawn(move || {
            let mut said = false;
            loop {
                let (w, t) = d.save_progress();
                if !said && t > 0 && w >= t / 2 {
                    println!("NNKILL half");
                    said = true;
                }
                if said || !d.edit_state().saving && w > 0 {
                    return;
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        })
    };
    println!("NNKILL ready");
    d.save(None, false, &NO).unwrap();
    println!("NNKILL saved");
    let _ = watcher.join();
}

#[test]
fn kill_during_save_never_leaves_a_truncated_file() {
    let work = tempfile::tempdir().unwrap();
    let raw = kill_file();
    // What a complete save writes: the same edits, saved under another name in this process.
    let expected = {
        let p = write(work.path(), "model.txt", &raw);
        let d = open(&p, IndexOptions::default(), None);
        kill_edits(&d);
        let out = work.path().join("expected.txt");
        d.save(Some(&out), false, &NO).unwrap();
        std::fs::read(&out).unwrap()
    };
    assert_ne!(expected, raw);
    let exe = std::env::current_exe().unwrap();
    let run = |delay: Option<Duration>, at_half: bool| -> (&'static str, Duration) {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "f.txt", &raw);
        let mut child = Command::new(&exe)
            .args([
                "largeedit::tests::kill_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(KILL_ENV, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert!(out.read_line(&mut line).unwrap() > 0, "child ended early");
            if line.contains("NNKILL ready") {
                break;
            }
        }
        let start = Instant::now();
        if at_half {
            loop {
                line.clear();
                if out.read_line(&mut line).unwrap() == 0 || line.contains("NNKILL half") {
                    break;
                }
            }
        }
        if let Some(d) = delay {
            std::thread::sleep(d);
        }
        if delay.is_some() || at_half {
            let _ = child.kill();
        }
        let _ = child.wait();
        let took = start.elapsed();
        let got = std::fs::read(&path).unwrap_or_default();
        let what = if got == raw {
            "original"
        } else if got == expected {
            "complete"
        } else {
            panic!(
                "after a kill the file is neither the original nor the complete new file ({} bytes; original {}, new {})",
                got.len(),
                raw.len(),
                expected.len()
            );
        };
        // A temporary file may be left behind by a kill, never anything else.
        for e in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            assert!(
                n == "f.txt" || n.ends_with(".nimble-tmp"),
                "unexpected file {n}"
            );
            // A temporary file left behind holds the whole text: readable by the current user only, or (killed right
            // after its final permissions were set) by no one the file itself does not let read it.
            #[cfg(unix)]
            if n.ends_with(".nimble-tmp") {
                use std::os::unix::fs::PermissionsExt;
                let mode = e.metadata().unwrap().permissions().mode() & 0o777;
                let own = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert!(
                    mode == 0o600 || mode & !own == 0,
                    "temporary file left with mode {mode:o} (the file has {own:o})"
                );
            }
        }
        (what, took)
    };
    // How long a save takes here, with no kill.
    let (what, full) = run(None, false);
    assert_eq!(what, "complete");
    let mut seen = std::collections::BTreeMap::new();
    // Killed while half of the new file is written: the original must be there.
    for _ in 0..3 {
        let (what, _) = run(None, true);
        assert_eq!(what, "original", "killed in the middle of writing");
        *seen.entry("half: original").or_insert(0) += 1;
    }
    // Killed at random moments over the whole save (and a little after).
    let seed = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(1, |d| d.subsec_nanos() as u64);
    let mut rng = Lcg(seed);
    let runs = 24;
    for i in 0..runs {
        let frac = (i as f64 + rng.below(1000) as f64 / 1000.0) / runs as f64 * 1.2;
        let delay = full.mul_f64(frac);
        let (what, _) = run(Some(delay), false);
        *seen.entry(what).or_insert(0) += 1;
    }
    eprintln!("kill during save: a save takes {full:?}; outcomes {seen:?}");
}

// ---- a big file, end to end ---------------------------------------------------------------------------------

/// Writes a generated file of `mb` MiB, edits lines spread over it, saves, and checks every line of the result against
/// what was put in, reading it back in a stream. CI runs a small one; the big one runs by hand:
/// `NN_BIG_MB=3072 cargo test -p nimble-core --release -- --ignored --nocapture big_file`.
fn big_file_round_trip(mb: u64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.log");
    let line_of = |i: u64| {
        format!(
            "{i:012} INFO request served in {} ms by worker {}",
            i % 997,
            i % 13
        )
    };
    let mut lines = 0u64;
    {
        let mut w = io::BufWriter::with_capacity(1 << 20, File::create(&path).unwrap());
        let mut size = 0u64;
        while size < mb << 20 {
            let l = line_of(lines);
            w.write_all(l.as_bytes()).unwrap();
            w.write_all(b"\n").unwrap();
            size += l.len() as u64 + 1;
            lines += 1;
        }
        w.flush().unwrap();
    }
    let t = Instant::now();
    let d = open(&path, IndexOptions::default(), None);
    let indexed = t.elapsed();
    assert_eq!(d.edit_state().lines, Some(lines));
    // Edits: 2000 lines spread over the file replaced, then a replace over the whole file that changes one line in 1000
    // (or 13 for a small file), and one that would change every line, which is refused when that is too many to keep.
    let step = lines / 2000;
    let mut edited = std::collections::BTreeMap::new();
    for k in 0..2000u64 {
        let at = k * step + 1;
        d.edit(at, 1, vec![format!("EDITED {k}")]).unwrap();
        edited.insert(at, format!("EDITED {k}"));
    }
    let t = Instant::now();
    let rare = if lines > 1_000_000 {
        r"^\d{9}999 "
    } else {
        "worker 12$"
    };
    let rewrite = |o: String| -> String {
        let hit = if lines > 1_000_000 {
            o.as_bytes()[9..12] == *b"999"
        } else {
            o.ends_with("worker 12")
        };
        if !hit {
            o
        } else if lines > 1_000_000 {
            o.replacen(" INFO", " NOTE INFO", 1)
        } else {
            o.replace("worker 12", "worker twelve")
        }
    };
    let rep = if lines > 1_000_000 {
        "${0}NOTE "
    } else {
        "worker twelve"
    };
    let r = d.replace_all(&q(rare, true), rep, &NO).unwrap();
    let replaced = t.elapsed();
    assert!(r.lines > 0);
    if lines > 2 * MAX_PIECES as u64 {
        let before = d.edit_state();
        assert!(matches!(
            d.replace_all(&q("INFO", false), "info", &NO),
            Err(Error::Limit(_))
        ));
        assert_eq!(d.edit_state(), before, "a refused replace changes nothing");
    }
    assert!(d.edit_state().used_bytes < MAX_OVERLAY_BYTES);
    let t = Instant::now();
    d.save(None, false, &NO).unwrap();
    let saved = t.elapsed();
    // Read the result back in a stream and compare.
    let f = BufReader::with_capacity(1 << 20, File::open(&path).unwrap());
    let mut n = 0u64;
    for l in f.lines() {
        let l = l.unwrap();
        let want = match edited.get(&n) {
            Some(e) => e.clone(),
            None => rewrite(line_of(n)),
        };
        assert_eq!(l, want, "line {n}");
        n += 1;
    }
    assert_eq!(n, lines);
    // The most memory the process had at any time (Linux), to show that it does not grow with the file.
    let peak = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM"))
                .map(str::to_owned)
        })
        .unwrap_or_default();
    eprintln!(
        "big file: {mb} MiB, {lines} lines; index {indexed:?}, replace all {replaced:?} ({} lines), save {saved:?}; {peak}",
        r.lines
    );
}

#[test]
fn big_file_round_trip_small() {
    big_file_round_trip(if cfg!(debug_assertions) { 8 } else { 64 });
}

#[test]
#[ignore = "writes a file of NN_BIG_MB MiB (default 1024); run by hand"]
fn big_file_round_trip_large() {
    let mb = std::env::var("NN_BIG_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1024);
    big_file_round_trip(mb);
}

// ---- the way out: edits as a patch ---------------------------------------------------------------------------

impl Model {
    /// The lines as `ed` sees them: split at `\n` only, so a CR LF line keeps its CR.
    fn ed_lines(&self) -> Vec<Vec<u8>> {
        self.lines
            .iter()
            .map(|(c, t)| {
                let mut l = c.clone();
                if matches!(t, Term::CrLf | Term::Cr) {
                    l.push(b'\r');
                }
                l
            })
            .collect()
    }
}

/// Applies an `ed` script to `lines` the strict way GNU `patch -e` takes one: only `N`/`N,M` with `a`, `c` or `d`, and the
/// exact `s/.//` that `diff -e` writes (on the current line: the last one put in). Anything else fails the test, so a
/// script that passes here is one the real tools accept (CI also runs the real `patch -e` and `ed`).
fn apply_ed(mut lines: Vec<Vec<u8>>, script: &[u8]) -> Vec<Vec<u8>> {
    let mut it = script.split(|b| *b == b'\n').peekable();
    let num = |s: &str| -> usize {
        s.parse()
            .unwrap_or_else(|_| panic!("not a line number: {s:?}"))
    };
    // 1-based number of the current line (0: before the first).
    let mut cur = 0usize;
    while let Some(cmd) = it.next() {
        if cmd.is_empty() && it.peek().is_none() {
            break;
        }
        let c = std::str::from_utf8(cmd).unwrap();
        if c == "s/.//" {
            let l = &mut lines[cur - 1];
            assert!(!l.is_empty(), "s/.// on an empty line");
            l.remove(0);
            continue;
        }
        let (range, op) = c.split_at(c.len().saturating_sub(1));
        // `a` with no address appends after the current line (as `diff -e` continues a block after `s/.//`).
        let (a, b) = if range.is_empty() && op == "a" {
            (cur, cur)
        } else {
            assert!(
                !range.is_empty() && range.bytes().all(|b| b.is_ascii_digit() || b == b','),
                "not a command patch -e accepts: {c:?}"
            );
            match range.split_once(',') {
                Some((a, b)) => (num(a), num(b)),
                None => (num(range), num(range)),
            }
        };
        let mut text = Vec::new();
        if op != "d" {
            for l in it.by_ref() {
                if l == b"." {
                    break;
                }
                text.push(l.to_vec());
            }
        }
        let n = text.len();
        match op {
            "a" => {
                lines.splice(a..a, text);
                cur = a + n;
            }
            "c" => {
                lines.splice(a - 1..b, text);
                cur = a - 1 + n;
            }
            "d" => {
                lines.drain(a - 1..b);
                cur = a.min(lines.len());
            }
            _ => panic!("not a command patch -e accepts: {c:?}"),
        }
    }
    lines
}

#[test]
fn the_patch_handles_lines_that_look_like_ed_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"one\r\ntwo\nthree\nfour\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(1, 1, vec![".".into(), "..".into(), "2a".into()])
        .unwrap();
    d.edit(0, 0, vec!["top".into()]).unwrap();
    d.edit(5, 1, vec![]).unwrap();
    d.edit(5, 0, vec!["end".into()]).unwrap();
    let base = Model::parse(b"one\r\ntwo\nthree\nfour\n", TextEncoding::Utf8, Term::Lf);
    let patch = dir.path().join("p.ed");
    assert_eq!(d.export_patch(&patch).unwrap(), 2);
    let script = std::fs::read(&patch).unwrap();
    let got = apply_ed(base.ed_lines(), &script);
    let want: Vec<Vec<u8>> = ["top", "one\r", ".", "..", "2a", "end", "four"]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    assert_eq!(got, want, "{}", String::from_utf8_lossy(&script));
    // Nothing to export without edits.
    let clean = open(&path, opts(4, 1), None);
    assert!(clean.export_patch(&dir.path().join("q.ed")).is_err());
}

#[test]
fn a_file_changed_in_place_detaches_the_edits_and_they_can_be_exported() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"one\ntwo\nthree\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(1, 1, vec!["TWO".into()]).unwrap();
    // Rewritten in place (same file, truncated), as a shell redirect does.
    std::fs::write(&path, b"ONE\nxyz\nthree\nfour\n").unwrap();
    assert!(matches!(d.save(None, false, &NO), Err(Error::Conflict(_))));
    assert!(matches!(d.save(None, true, &NO), Err(Error::Detached(_))));
    let st = d.edit_state();
    assert!(!st.editable && st.dirty);
    assert_eq!(st.reason, Some("detached"));
    let other = dir.path().join("other.txt");
    assert!(matches!(
        d.save(Some(&other), true, &NO),
        Err(Error::Detached(_))
    ));
    assert!(matches!(
        d.edit(0, 1, vec!["x".into()]),
        Err(Error::Detached(_))
    ));
    assert!(matches!(d.undo(), Err(Error::Detached(_))));
    assert!(!other.exists());
    assert_eq!(std::fs::read(&path).unwrap(), b"ONE\nxyz\nthree\nfour\n");
    assert!(temp_files(dir.path()).is_empty());
    let patch = dir.path().join("edits.ed");
    d.export_patch(&patch).unwrap();
    assert_eq!(std::fs::read_to_string(&patch).unwrap(), "2c\nTWO\n.\n");
}

// ---- follow mode: the file read again under the edits ---------------------------------------------------------

fn append(path: &Path, b: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b)
        .unwrap();
}

#[test]
fn an_edit_for_lines_of_a_version_that_was_read_again_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "log.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    let seen = d.edit_state().generation;
    append(&path, b"c\n");
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    assert_ne!(d.edit_state().generation, seen);
    assert!(matches!(
        d.edit_at(Some(seen), 0, 1, vec!["A".into()]),
        Err(Error::Stale(_))
    ));
    assert!(matches!(
        d.replace_one_at(Some(seen), &q("a", false), 0, 0, "A"),
        Err(Error::Stale(_))
    ));
    assert!(matches!(
        d.replace_all_at(Some(seen), &q("a", false), "A", &NO),
        Err(Error::Stale(_))
    ));
    assert!(!d.edit_state().dirty);
    let now = d.edit_state().generation;
    d.edit_at(Some(now), 0, 1, vec!["A".into()]).unwrap();
    assert!(matches!(
        d.save_at(Some(seen), None, false, &NO),
        Err(Error::Stale(_))
    ));
    d.save_at(Some(now), None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"A\nb\nc\n");
}

/// Follow mode reads the file again while Replace All scans: what the scan found belongs to the old version and is
/// refused, whether the file grew or was replaced by another one (a rotated log).
#[test]
fn replace_all_is_refused_when_the_file_was_read_again_while_it_scanned() {
    for rotate in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut raw = Vec::new();
        for i in 0..2000 {
            raw.extend_from_slice(format!("line {i:05} foo\n").as_bytes());
        }
        let path = write(dir.path(), "log.txt", &raw);
        let d = Arc::new(open(&path, opts(256, 8), None));
        let (p, d2) = (path.clone(), Arc::downgrade(&d));
        *lock(&d.scan_hook) = Some(Box::new(move || {
            if rotate {
                let mut other = Vec::new();
                for i in 0..2000 {
                    other.extend_from_slice(format!("ROTATED {i:03} bar\n").as_bytes());
                }
                let tmp = p.with_extension("new");
                std::fs::write(&tmp, &other).unwrap();
                std::fs::rename(&tmp, &p).unwrap();
            } else {
                append(&p, b"appended foo\n");
            }
            let d = d2.upgrade().unwrap();
            d.refresh().unwrap();
            d.file().index_all(&NO).unwrap();
        }));
        let r = d.replace_all(&q("foo", false), "QQQ", &NO);
        assert!(matches!(r, Err(Error::Stale(_))), "rotate {rotate}: {r:?}");
        *lock(&d.scan_hook) = None;
        assert!(!d.edit_state().dirty, "nothing changed");
        assert!(doc_texts(&d).iter().all(|t| !t.contains("QQQ")));
        // Run again on the version that is there now, it works.
        let r = d.replace_all(&q("foo", false), "QQQ", &NO).unwrap();
        assert_eq!(r.lines, if rotate { 0 } else { 2001 });
        if !rotate {
            d.save(None, false, &NO).unwrap();
            let saved = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
            assert!(saved.ends_with("line 01999 QQQ\nappended QQQ\n"));
            assert!(!saved.contains("foo"));
        }
    }
}

#[test]
fn undo_and_redo_are_refused_after_the_file_was_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "log.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    d.undo().unwrap();
    append(&path, b"c\nd\n");
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    // The refresh dropped the history of the old version: there is nothing to redo.
    assert!(matches!(d.redo(), Ok(None)));
    assert!(!d.edit_state().can_redo);
    assert_eq!(doc_texts(&d), ["a", "b", "c", "d"]);
    // The next edit starts over on the version that is there now.
    d.edit(1, 1, vec!["B".into()]).unwrap();
    assert!(!d.edit_state().can_redo);
    d.save(None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nB\nc\nd\n");
}

#[test]
fn growth_picked_up_by_follow_mode_is_not_a_conflict_but_growth_after_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "log.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    wait_for_new_mtime();
    append(&path, b"c\n");
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    d.edit(0, 1, vec!["A".into()]).unwrap();
    d.save(None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"A\nb\nc\n");
    // Appended after the last refresh: the save would drop it, so it asks.
    d.edit(1, 1, vec!["B".into()]).unwrap();
    append(&path, b"late\n");
    assert!(matches!(d.save(None, false, &NO), Err(Error::Conflict(_))));
}

#[test]
fn save_as_onto_the_file_itself_checks_for_outside_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    append(&path, b"c\n");
    assert!(matches!(
        d.save(Some(&path), false, &NO),
        Err(Error::Conflict(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\nc\n");
}

// ---- memory: Replace All keeps only the lines it changed -------------------------------------------------------

#[test]
fn replace_all_does_not_copy_typed_lines_it_did_not_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = Vec::new();
    for i in 0..100 {
        raw.extend_from_slice(format!("line {i}\n").as_bytes());
    }
    let path = write(dir.path(), "f.txt", &raw);
    let d = open(&path, opts(64, 4), None);
    // 40 MB of typed text between the first and the last line.
    let big: Vec<String> = (0..40)
        .map(|i| format!("{i:03}{}", "x".repeat(MAX_EDIT_LINE_BYTES - 64)))
        .collect();
    d.edit(50, 0, big).unwrap();
    let before = d.edit_state().used_bytes;
    let r = d
        .replace_all(&q("line (0|99)$", true), "edge", &NO)
        .unwrap();
    assert_eq!(r.lines, 2);
    let after = d.edit_state().used_bytes;
    assert!(after - before < 1024, "{before} -> {after}");
    assert_eq!(d.line_for_edit(0).unwrap().text, "edge");
    d.undo().unwrap();
    assert_eq!(d.line_for_edit(0).unwrap().text, "line 0");
    assert_eq!(d.edit_state().used_bytes, after);
    d.redo().unwrap();
    assert_eq!(d.line_for_edit(139).unwrap().text, "edge");
    // The undo of the typed lines is still there and still works.
    d.undo().unwrap();
    d.undo().unwrap();
    assert!(!d.edit_state().dirty);
    d.save(None, false, &NO).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), raw);
}

// ---- after the rename -------------------------------------------------------------------------------------------

#[test]
fn a_file_that_cannot_be_read_again_after_the_save_is_reported_as_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    d.fail_reopen.store(true, Ordering::Relaxed);
    let e = d.save(None, false, &NO).unwrap_err();
    assert!(matches!(e, Error::Reopen(_)), "{e}");
    assert!(e.to_string().contains("was saved"));
    assert_eq!(std::fs::read(&path).unwrap(), b"A\nb\n");
    // The edits are in the file now; nothing is left to save.
    assert!(!d.edit_state().dirty);
}

#[cfg(windows)]
#[test]
fn a_read_only_file_is_reported_as_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    let mut p = std::fs::metadata(&path).unwrap().permissions();
    p.set_readonly(true);
    std::fs::set_permissions(&path, p.clone()).unwrap();
    let e = d.save(None, false, &NO).unwrap_err();
    p.set_readonly(false);
    std::fs::set_permissions(&path, p).unwrap();
    assert!(e.to_string().contains("read-only"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
}

#[cfg(unix)]
#[test]
fn the_temporary_file_is_private_until_it_replaces_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let raw = b"0123456789\n".repeat(400_000);
    let path = write(dir.path(), "f.txt", &raw);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let d = Arc::new(open(&path, IndexOptions::default(), None));
    d.edit(0, 1, vec!["x".into()]).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (dir, seen, stop) = (dir.path().to_path_buf(), seen.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for e in std::fs::read_dir(&dir).unwrap().flatten() {
                    if e.file_name().to_string_lossy().ends_with(".nimble-tmp") {
                        if let Ok(m) = e.metadata() {
                            lock(&seen).push(m.permissions().mode() & 0o777);
                        }
                    }
                }
            }
        })
    };
    d.save(None, false, &NO).unwrap();
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    let seen = lock(&seen).clone();
    // Private while it is written; the file's own mode only at the very end, just before the rename.
    let first_open = seen
        .iter()
        .position(|m| m & 0o077 != 0)
        .unwrap_or(seen.len());
    assert!(
        seen[..first_open].iter().all(|m| *m == 0o600)
            && seen[first_open..].iter().all(|m| *m == 0o644),
        "{seen:?}"
    );
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "the file's own mode in the end");
    eprintln!("temporary file seen {} times while saving", seen.len());
}

#[test]
fn a_read_that_starts_the_file_over_is_reported_apart_from_growth() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "log.txt", b"a\nb\n");
    let d = open(&path, opts(4, 1), None);
    assert_eq!(d.edit_state().reset_generation, 0);
    append(&path, b"c\n");
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    let st = d.edit_state();
    assert_eq!(st.reset_generation, 0, "growth is not a reset");
    // Rotated: another file under the name.
    let tmp = dir.path().join("new.txt");
    std::fs::write(&tmp, b"other\n").unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    let st2 = d.edit_state();
    assert!(st2.generation > st.generation);
    assert_eq!(st2.reset_generation, st2.generation);
    assert_eq!(doc_texts(&d), ["other"]);
}
