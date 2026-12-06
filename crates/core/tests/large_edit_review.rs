//! Independent property and adversarial tests for nimble_core::largeedit, written against the public API only, with a
//! model of the rules of their own (not shared with the module's tests): random edits, undo, redo, Replace All and saves
//! in nine encodings, and the races with follow mode (a file read again while Replace All scans, a redo after a
//! refresh), a save after follow mode picked up growth, limits, a full disk (with `NN_SMALL_FS_DIR`, a small file system)
//! and a file rewritten in place while it has edits.

use nimble_core::encoding::TextEncoding;
use nimble_core::eol::Eol;
use nimble_core::largeedit::LargeDoc;
use nimble_core::largefile::{IndexOptions, LargeQuery};
use nimble_core::search::build_regex;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

static NO: AtomicBool = AtomicBool::new(false);
const MB: usize = 1024 * 1024;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum T {
    None,
    Lf,
    CrLf,
    Cr,
}

#[derive(Clone, Debug, PartialEq)]
struct L {
    bytes: Vec<u8>,
    term: T,
    orig: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct M {
    enc: TextEncoding,
    w: usize,
    bom: Vec<u8>,
    lines: Vec<L>,
    dom: T,
}

fn width(enc: TextEncoding) -> usize {
    match enc {
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => 2,
        _ => 1,
    }
}

fn unit(enc: TextEncoding, c: u8) -> Vec<u8> {
    match enc {
        TextEncoding::Utf16Le => vec![c, 0],
        TextEncoding::Utf16Be => vec![0, c],
        _ => vec![c],
    }
}

fn decode(enc: TextEncoding, b: &[u8]) -> String {
    match enc {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => String::from_utf8_lossy(b).into_owned(),
        TextEncoding::Utf16Le => encoding_rs::UTF_16LE
            .decode_without_bom_handling(b)
            .0
            .into_owned(),
        TextEncoding::Utf16Be => encoding_rs::UTF_16BE
            .decode_without_bom_handling(b)
            .0
            .into_owned(),
        TextEncoding::Latin1 => b.iter().map(|&x| char::from(x)).collect(),
        TextEncoding::Legacy(e) => e.decode_without_bom_handling(b).0.into_owned(),
    }
}

fn encode(enc: TextEncoding, s: &str) -> Option<Vec<u8>> {
    match enc {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => Some(s.as_bytes().to_vec()),
        TextEncoding::Utf16Le => Some(s.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        TextEncoding::Utf16Be => Some(s.encode_utf16().flat_map(u16::to_be_bytes).collect()),
        TextEncoding::Latin1 => s.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect(),
        TextEncoding::Legacy(_) => {
            let e = nimble_core::encoding::encode(s, enc);
            (!e.lossy).then_some(e.bytes)
        }
    }
}

fn term_bytes(enc: TextEncoding, t: T) -> Vec<u8> {
    let mut v = Vec::new();
    if matches!(t, T::Cr | T::CrLf) {
        v.extend(unit(enc, b'\r'));
    }
    if matches!(t, T::Lf | T::CrLf) {
        v.extend(unit(enc, b'\n'));
    }
    v
}

impl M {
    fn parse(raw: &[u8], enc: TextEncoding, bom_len: usize, dom: T) -> M {
        let w = width(enc);
        let nl = unit(enc, b'\n');
        let cr = unit(enc, b'\r');
        let mut lines = Vec::new();
        let mut st = bom_len;
        let mut i = bom_len;
        let cut = |st: usize, end: usize, has_nl: bool, lines: &mut Vec<L>| {
            let mut c = &raw[st..end];
            let had_cr = c.len() >= w && c[c.len() - w..] == cr[..];
            if had_cr {
                c = &c[..c.len() - w];
            }
            let term = match (has_nl, had_cr) {
                (true, true) => T::CrLf,
                (true, false) => T::Lf,
                (false, true) => T::Cr,
                (false, false) => T::None,
            };
            lines.push(L {
                bytes: c.to_vec(),
                term,
                orig: true,
            });
        };
        while i + w <= raw.len() {
            if raw[i..i + w] == nl[..] {
                cut(st, i, true, &mut lines);
                st = i + w;
            }
            i += w;
        }
        if st < raw.len() {
            cut(st, raw.len(), false, &mut lines);
        }
        M {
            enc,
            w,
            bom: raw[..bom_len].to_vec(),
            lines,
            dom,
        }
    }

    fn text(&self, i: usize) -> String {
        decode(self.enc, &self.lines[i].bytes)
    }

    fn texts(&self) -> Vec<String> {
        (0..self.lines.len()).map(|i| self.text(i)).collect()
    }

    fn editable(&self, i: usize) -> bool {
        let l = &self.lines[i];
        if !l.orig {
            return true;
        }
        let t = self.text(i);
        l.bytes.len() <= MB
            && !t.contains('\r')
            && encode(self.enc, &t).as_deref() == Some(&l.bytes[..])
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = self.bom.clone();
        let n = self.lines.len();
        for (i, l) in self.lines.iter().enumerate() {
            out.extend_from_slice(&l.bytes);
            let t = if i + 1 == n {
                l.term
            } else {
                match l.term {
                    T::None => self.dom,
                    T::Cr => T::CrLf,
                    t => t,
                }
            };
            out.extend(term_bytes(self.enc, t));
        }
        out
    }

    /// Ok(true) changed, Ok(false) no-op, Err refused.
    fn edit(&mut self, first: usize, count: usize, texts: &[String]) -> Result<bool, &'static str> {
        let total = self.lines.len();
        if first > total || count > total - first {
            return Err("range");
        }
        if texts.len() > 10_000 {
            return Err("too many");
        }
        if !texts.is_empty() {
            if count > 10_000 {
                return Err("too many");
            }
            if (first..first + count).any(|i| !self.editable(i)) {
                return Err("not editable");
            }
            if count == texts.len() && (0..count).all(|k| self.text(first + k) == texts[k]) {
                return Ok(false);
            }
        } else if count == 0 {
            return Ok(false);
        }
        let mut enc = Vec::new();
        for t in texts {
            if t.contains(['\n', '\r']) {
                return Err("break");
            }
            let b = encode(self.enc, t).ok_or("lossy")?;
            if b.len() > MB {
                return Err("long");
            }
            enc.push(b);
        }
        let t_first = (count > 0).then(|| self.lines[first].term);
        let t_last = if count > 0 {
            Some(self.lines[first + count - 1].term)
        } else if first == total && total > 0 {
            Some(self.lines[total - 1].term)
        } else {
            None
        };
        let fill = match t_first {
            Some(T::Lf) => T::Lf,
            Some(T::CrLf) => T::CrLf,
            _ => self.dom,
        };
        let m = enc.len();
        let new: Vec<L> = enc
            .into_iter()
            .enumerate()
            .map(|(i, bytes)| L {
                bytes,
                term: if i + 1 == m {
                    t_last.unwrap_or(fill)
                } else {
                    fill
                },
                orig: false,
            })
            .collect();
        self.lines.splice(first..first + count, new);
        Ok(true)
    }

    /// (changed lines, replacements, skipped)
    fn replace_all(&mut self, q: &LargeQuery, rep: &str) -> Result<(u64, u64, u64), &'static str> {
        let re = build_regex(&q.pattern, q.regex, q.case_sensitive, q.whole_word)
            .map_err(|_| "pattern")?;
        if rep.contains(['\n', '\r']) {
            return Err("break");
        }
        if encode(self.enc, rep).is_none() {
            return Err("lossy");
        }
        let (mut lines, mut reps, mut skipped) = (0, 0, 0);
        for i in 0..self.lines.len() {
            let t = self.text(i);
            let mut out = String::new();
            let mut last = 0;
            let mut n = 0;
            for caps in re.captures_iter(&t) {
                let m = caps.get(0).unwrap();
                if m.is_empty() {
                    continue;
                }
                out.push_str(&t[last..m.start()]);
                if q.regex {
                    caps.expand(rep, &mut out);
                } else {
                    out.push_str(rep);
                }
                last = m.end();
                n += 1;
            }
            if n == 0 {
                continue;
            }
            if !self.editable(i) {
                skipped += 1;
                continue;
            }
            out.push_str(&t[last..]);
            if out == t {
                continue;
            }
            match encode(self.enc, &out) {
                Some(b) if b.len() <= MB && !out.contains(['\n', '\r']) => {
                    self.lines[i].bytes = b;
                    self.lines[i].orig = false;
                    lines += 1;
                    reps += n;
                }
                _ => skipped += 1,
            }
        }
        Ok((lines, reps, skipped))
    }
}

fn dom_of(eol: Eol) -> T {
    match eol {
        Eol::Crlf => T::CrLf,
        _ => T::Lf,
    }
}

fn opts(chunk: usize, cp: u64) -> IndexOptions {
    IndexOptions {
        checkpoint_lines: cp,
        chunk_bytes: chunk,
    }
}

fn open(
    p: &Path,
    o: IndexOptions,
    enc: TextEncoding,
) -> (LargeDoc, nimble_core::largefile::OpenInfo) {
    let (d, info) = LargeDoc::open(p, o, Some(enc)).unwrap();
    d.file().index_all(&NO).unwrap();
    (d, info)
}

fn doc_texts(d: &LargeDoc, total: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut first = 0u64;
    loop {
        let c = d.read_lines(first, 7, 3_000_000).unwrap();
        let n = c.lines.len();
        out.extend(c.lines.into_iter().map(|l| l.text));
        first += n as u64;
        if n < 7 || out.len() > total + 10 {
            break;
        }
    }
    out
}

const WORDS: &[&str] = &[
    "foo",
    "Bar",
    "æøå",
    "日本語",
    "😀",
    "x",
    " ",
    "",
    "a.b",
    "\t",
    "ਊ",
    "ഊ",
    "\u{0A00}",
    "\u{0D00}",
    "Ċ",
    "\u{010D}",
    "ÿ",
    "€",
    "ｱ",
    "foo123",
    "€uro",
];

fn junk(enc: TextEncoding, r: &mut Rng) -> Vec<u8> {
    match enc {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => [
            vec![0xFF],
            vec![0xC3],
            vec![0xE6, 0x97],
            vec![0xED, 0xA0, 0x80],
        ][r.below(4)]
        .clone(),
        TextEncoding::Utf16Le => [vec![0x00, 0xD8], vec![0x00, 0xDC]][r.below(2)].clone(),
        TextEncoding::Utf16Be => [vec![0xD8, 0x00], vec![0xDC, 0x00]][r.below(2)].clone(),
        TextEncoding::Legacy(e) if e == encoding_rs::SHIFT_JIS => {
            [vec![0x81], vec![0xA0], vec![0x87, 0x40]][r.below(3)].clone()
        }
        TextEncoding::Legacy(_) => vec![0x81],
        TextEncoding::Latin1 => vec![0x80],
    }
}

fn enc_lossy(enc: TextEncoding, s: &str) -> Vec<u8> {
    // replace what the encoding cannot hold by '?'
    let mut out = Vec::new();
    for c in s.chars() {
        let mut b = [0u8; 4];
        out.extend(encode(enc, c.encode_utf8(&mut b)).unwrap_or_else(|| encode(enc, "?").unwrap()));
    }
    out
}

fn gen_file(r: &mut Rng, enc: TextEncoding, bom: bool, near_limit: bool) -> Vec<u8> {
    let mut raw = Vec::new();
    if bom {
        raw.extend(match enc {
            TextEncoding::Utf16Le => vec![0xFF, 0xFE],
            TextEncoding::Utf16Be => vec![0xFE, 0xFF],
            _ => vec![0xEF, 0xBB, 0xBF],
        });
    }
    let n = [0, 1, 2, 3, 8, 20, 40][r.below(7)];
    let long_at = if near_limit && n > 0 {
        Some(r.below(n))
    } else {
        None
    };
    for i in 0..n {
        if Some(i) == long_at {
            // a line of MB-2 .. MB+2 encoded bytes, ending in a multi-byte char when possible
            let target = MB - 2 + r.below(5);
            let tail = enc_lossy(enc, "日");
            let w = width(enc);
            let mut line = Vec::new();
            while line.len() + tail.len() < target {
                line.extend(unit(enc, b'a'));
            }
            if line.len() + tail.len() == target {
                line.extend(&tail);
            }
            while line.len() < target {
                line.extend(unit(enc, b'b'));
            }
            line.truncate(target / w * w);
            raw.extend(line);
        } else {
            for _ in 0..r.below(5) {
                if r.chance(6) {
                    raw.extend(junk(enc, r));
                } else if r.chance(4) {
                    raw.extend(unit(enc, b'\r'));
                } else {
                    raw.extend(enc_lossy(enc, WORDS[r.below(WORDS.len())]));
                }
            }
        }
        let last = i + 1 == n;
        if !last || r.chance(50) {
            let t = ["\n", "\n", "\r\n", "\r\n", "\r\n\r", "\r"][r.below(if last { 6 } else { 4 })];
            for c in t.bytes() {
                raw.extend(unit(enc, c));
            }
        }
    }
    raw
}

fn rand_texts(r: &mut Rng, n: usize, enc: TextEncoding) -> Vec<String> {
    (0..n)
        .map(|_| {
            if r.chance(2) {
                // a typed line near the 1 MB limit in the file's encoding
                let w = width(enc);
                let units = MB / w - 1 + r.below(3);
                return "z".repeat(units);
            }
            let mut s = String::new();
            for _ in 0..r.below(4) {
                s.push_str(WORDS[r.below(WORDS.len())]);
            }
            if r.chance(2) {
                s.push('\n');
            }
            s
        })
        .collect()
}

fn encs() -> Vec<(TextEncoding, bool)> {
    vec![
        (TextEncoding::Utf8, false),
        (TextEncoding::Utf8Bom, true),
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Le, false),
        (TextEncoding::Utf16Be, true),
        (TextEncoding::Utf16Be, false),
        (TextEncoding::Latin1, false),
        (TextEncoding::Windows1252, false),
        (TextEncoding::Legacy(encoding_rs::SHIFT_JIS), false),
    ]
}

fn tmp_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".nimble-tmp"))
        .count()
}

fn check(d: &LargeDoc, m: &M, r: &mut Rng, ctx: &str) {
    let got = doc_texts(d, m.lines.len());
    let want = m.texts();
    if got != want {
        let i = got
            .iter()
            .zip(&want)
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(want.len()));
        panic!(
            "{ctx}: texts differ at line {i}: got {:?} want {:?} (len got {} want {})",
            got.get(i).map(|s| s.chars().take(80).collect::<String>()),
            want.get(i).map(|s| s.chars().take(80).collect::<String>()),
            got.len(),
            want.len()
        );
    }
    assert_eq!(
        d.edit_state().lines,
        Some(m.lines.len() as u64),
        "{ctx}: lines"
    );
    // a random window, and line_for_edit on a random line
    if !m.lines.is_empty() {
        let f = r.below(m.lines.len());
        let c = d.read_lines(f as u64, 3, 3_000_000).unwrap();
        for (k, l) in c.lines.iter().enumerate() {
            assert_eq!(l.text, want[f + k], "{ctx}: window at {f}+{k}");
        }
        let el = d.line_for_edit(f as u64).unwrap();
        assert_eq!(
            el.editable,
            m.editable(f),
            "{ctx}: editable({f}) reason {:?} bytes {:?}",
            el.reason,
            &m.lines[f].bytes[..m.lines[f].bytes.len().min(20)]
        );
        if el.editable {
            assert_eq!(el.text, want[f], "{ctx}: line_for_edit text");
        }
    }
}

fn queries() -> Vec<(LargeQuery, &'static str)> {
    let q = |p: &str, regex: bool, cs: bool, ww: bool| LargeQuery {
        pattern: p.into(),
        regex,
        case_sensitive: cs,
        whole_word: ww,
    };
    vec![
        (q("foo", false, false, false), "Q"),
        (q("ø", false, true, false), "oe"),
        (q("Bar", false, true, false), ""),
        (q("x", false, true, false), "😀"),
        (q(r"(\d+)", true, true, false), "<$1$1>"),
        (q(r"^", true, true, false), "never-empty"),
        (q(r"a+", true, false, false), "€"),
        (q("foo", false, false, true), "ਊ"),
        (q(r"(.)(日)", true, true, false), "$2$1"),
        (q("z", false, true, false), "zz"),
    ]
}

fn run_property(seed: u64, rounds: usize, steps: usize, near_limit_pct: usize) {
    let mut r = Rng(seed);
    for round in 0..rounds {
        for (enc, bom) in encs() {
            let dir = tempfile::tempdir().unwrap();
            let near = r.chance(near_limit_pct);
            let raw = gen_file(&mut r, enc, bom, near);
            let path = dir.path().join("f.txt");
            std::fs::write(&path, &raw).unwrap();
            let o = opts(
                [1, 2, 3, 7, 13, 64, 4096][r.below(7)],
                [1, 2, 3, 1000][r.below(4)],
            );
            let (d, info) = match LargeDoc::open(&path, o, Some(enc)) {
                Ok(x) => x,
                Err(e) => panic!("open {enc:?} {e}"),
            };
            d.file().index_all(&NO).unwrap();
            let mut m = M::parse(&raw, enc, info.bom_len as usize, dom_of(info.eol));
            assert_eq!(m.serialize(), raw, "model round trip");
            let ctx0 =
                format!("seed {seed} round {round} {enc:?} bom {bom} near {near} opts {o:?}");
            check(&d, &m, &mut r, &ctx0);
            let mut undo: Vec<M> = Vec::new();
            let mut redo: Vec<M> = Vec::new();
            let mut saves = 0;
            let mut log: Vec<String> = Vec::new();
            for step in 0..steps {
                let ctx = format!(
                    "{ctx0} step {step} log {:?}",
                    &log[log.len().saturating_sub(6)..]
                );
                let total = m.lines.len();
                match r.below(14) {
                    0..=5 => {
                        let first = if r.chance(20) {
                            [0, total][r.below(2)]
                        } else {
                            r.below(total + 1)
                        };
                        let maxc = total - first;
                        let count = if r.chance(15) {
                            maxc
                        } else {
                            r.below(maxc.min(4) + 1)
                        };
                        let nt = r.below(4);
                        let texts = rand_texts(&mut r, nt, enc);
                        log.push(format!(
                            "edit({first},{count},{:?})",
                            texts
                                .iter()
                                .map(|t| t.chars().take(12).collect::<String>())
                                .collect::<Vec<_>>()
                        ));
                        let before = m.clone();
                        let want = m.edit(first, count, &texts);
                        let got = d.edit(first as u64, count as u64, texts.clone());
                        match want {
                            Err(why) => {
                                assert!(got.is_err(), "{ctx}: edit should fail ({why})");
                                m = before;
                            }
                            Ok(ch) => {
                                got.unwrap_or_else(|e| panic!("{ctx}: {e}"));
                                if ch {
                                    undo.push(before);
                                    redo.clear();
                                }
                            }
                        }
                    }
                    6 | 7 => {
                        log.push("undo".into());
                        let got = d.undo().unwrap();
                        match undo.pop() {
                            Some(p) => {
                                assert!(got.is_some(), "{ctx}");
                                redo.push(std::mem::replace(&mut m, p));
                            }
                            None => assert!(got.is_none(), "{ctx}"),
                        }
                    }
                    8 => {
                        log.push("redo".into());
                        let got = d.redo().unwrap();
                        match redo.pop() {
                            Some(n) => {
                                assert!(got.is_some(), "{ctx}");
                                undo.push(std::mem::replace(&mut m, n));
                            }
                            None => assert!(got.is_none(), "{ctx}"),
                        }
                    }
                    9 | 10 => {
                        let qs = queries();
                        let (q, rep) = &qs[r.below(qs.len())];
                        log.push(format!("replace_all({:?}->{rep:?})", q.pattern));
                        let before = m.clone();
                        let want = m.replace_all(q, rep);
                        let got = d.replace_all(q, rep, &NO);
                        match want {
                            Err(_) => {
                                assert!(got.is_err(), "{ctx}: replace_all should fail");
                                m = before;
                            }
                            Ok((lines, reps, skipped)) => {
                                let g = got.unwrap_or_else(|e| panic!("{ctx}: {e}"));
                                assert_eq!(
                                    (g.lines, g.replacements, g.skipped),
                                    (lines, reps, skipped),
                                    "{ctx}: replace_all counts"
                                );
                                if lines > 0 {
                                    undo.push(before);
                                    redo.clear();
                                }
                            }
                        }
                    }
                    _ => {
                        saves += 1;
                        let to = r
                            .chance(40)
                            .then(|| dir.path().join(format!("s{saves}.txt")));
                        log.push(format!("save({to:?})"));
                        let s = d
                            .save(to.as_deref(), false, &NO)
                            .unwrap_or_else(|e| panic!("{ctx}: save {e}"));
                        let target: PathBuf = to.unwrap_or_else(|| d.file().path());
                        let bytes = std::fs::read(&target).unwrap();
                        let want = m.serialize();
                        if bytes != want {
                            let i = bytes
                                .iter()
                                .zip(&want)
                                .position(|(a, b)| a != b)
                                .unwrap_or(bytes.len().min(want.len()));
                            panic!(
                                "{ctx}: saved bytes differ at {i} (len {} vs {})",
                                bytes.len(),
                                want.len()
                            );
                        }
                        assert!(s.status.done && !s.edit.dirty && !s.edit.can_undo, "{ctx}");
                        assert_eq!(tmp_count(dir.path()), 0, "{ctx}: temp left");
                        // a fresh open reads the same
                        let (fresh, finfo) = open(&target, o, enc);
                        let fm = M::parse(&bytes, enc, finfo.bom_len as usize, m.dom);
                        assert_eq!(
                            doc_texts(&fresh, fm.lines.len()),
                            fm.texts(),
                            "{ctx}: fresh"
                        );
                        m = M::parse(&bytes, enc, finfo.bom_len as usize, m.dom);
                        undo.clear();
                        redo.clear();
                    }
                }
                if undo.is_empty() {
                    assert!(
                        !d.edit_state().dirty || saves == usize::MAX,
                        "{ctx}: no undo steps but dirty"
                    );
                }
                check(&d, &m, &mut r, &ctx);
            }
            // undo everything: the file must come back byte for byte
            while d.undo().unwrap().is_some() {}
            let before = std::fs::read(d.file().path()).unwrap();
            assert!(!d.edit_state().dirty, "{ctx0}: dirty after undoing all");
            d.save(None, false, &NO).unwrap();
            assert_eq!(
                std::fs::read(d.file().path()).unwrap(),
                before,
                "{ctx0}: undo-all save"
            );
        }
    }
}

#[test]
fn rev_property_small() {
    let seeds: Vec<u64> = std::env::var("REV_SEEDS")
        .ok()
        .map(|s| s.split(',').map(|x| x.parse().unwrap()).collect())
        .unwrap_or_else(|| vec![1, 2, 3]);
    let rounds: usize = std::env::var("REV_ROUNDS")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(if cfg!(debug_assertions) { 1 } else { 4 });
    for s in seeds {
        run_property(s.wrapping_mul(0x9E3779B97F4A7C15) | 1, rounds, 60, 0);
    }
}

#[test]
fn rev_property_near_limit() {
    let rounds: usize = std::env::var("REV_ROUNDS_BIG")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(if cfg!(debug_assertions) { 1 } else { 2 });
    run_property(0xDEADBEEF, rounds, 25, 100);
}

// ---- races and adversarial cases -------------------------------------------------------------------------

/// Lines of the files the races run on: big enough that Replace All takes a while (fewer in a debug build).
fn race_lines() -> usize {
    if cfg!(debug_assertions) {
        200_000
    } else {
        2_000_000
    }
}

fn race_attempts() -> usize {
    if cfg!(debug_assertions) {
        2
    } else {
        12
    }
}

fn big_file(path: &Path, lines: usize, last_nl: bool) -> Vec<u8> {
    let mut raw = Vec::with_capacity(lines * 40);
    for i in 0..lines {
        raw.extend_from_slice(format!("line {i:08} foo some padding text here").as_bytes());
        if i + 1 < lines || last_nl {
            raw.push(b'\n');
        }
    }
    std::fs::write(path, &raw).unwrap();
    raw
}

/// Replace All scans under the read lock; follow mode's refresh (allowed while there are no edits) can swap the file
/// underneath. Does the result mix the two versions?
#[test]
fn rev_replace_all_races_follow_refresh_rotation() {
    let mut bad = Vec::new();
    for attempt in 0..race_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        big_file(&path, race_lines(), true);
        let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
        let d = Arc::new(d);
        let d2 = d.clone();
        let p2 = path.clone();
        let delay = 1 + attempt as u64 * 4;
        // rotate: a different (slightly bigger) file under the name, written beforehand
        let tmp = p2.with_extension("new");
        {
            let mut raw = Vec::new();
            for i in 0..race_lines() {
                raw.extend_from_slice(
                    format!("ROTATED {i:08} bar new record xxxxxxxx\n").as_bytes(),
                );
            }
            std::fs::write(&tmp, &raw).unwrap();
        }
        let rot = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            std::fs::rename(&tmp, &p2).unwrap();
            let st = d2.refresh();
            let done = d2.file().index_all(&NO).is_ok();
            (st.map(|s| s.reset).ok(), done, std::time::Instant::now())
        });
        let q = LargeQuery {
            pattern: "99 foo".into(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
        };
        let r = d.replace_all(&q, "99 QQQ", &NO);
        let t_done = std::time::Instant::now();
        let (reset, _, t_rot) = rot.join().unwrap();
        eprintln!(
            "REV rot attempt {attempt}: r={:?} reset={reset:?} rot_before_done={}",
            r.as_ref()
                .map(|x| (x.lines, x.replacements))
                .map_err(|e| e.to_string()),
            t_rot < t_done
        );
        if let (Ok(rr), Some(true)) = (&r, reset) {
            if t_rot < t_done && rr.lines > 0 {
                // the replace was applied after the file was swapped: look at what the document now holds
                let c = d.read_lines(0, 3, 200).unwrap();
                let txt: Vec<String> = c.lines.iter().map(|l| l.text.clone()).collect();
                let s = d.save(None, false, &NO);
                let saved = std::fs::read(&path).unwrap();
                let qqq = String::from_utf8_lossy(&saved).matches("QQQ").count();
                let first_q = String::from_utf8_lossy(&saved).find("QQQ");
                let around = first_q.map(|i| {
                    String::from_utf8_lossy(
                        &saved[i.saturating_sub(120)..(i + 80).min(saved.len())],
                    )
                    .into_owned()
                });
                eprintln!("REV rotation saved file: QQQ count {qqq}; around first {around:?}");
                bad.push(format!(
                    "attempt {attempt}: replace_all applied {} lines after rotation; first lines {:?}; save {:?}; saved head {:?}",
                    rr.lines,
                    txt,
                    s.as_ref().map(|_| "ok").map_err(|e| e.to_string()),
                    String::from_utf8_lossy(&saved[..saved.len().min(120)])
                ));
                break;
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Same race with an append (follow mode on a growing log whose last line has no newline yet).
#[test]
fn rev_replace_all_races_follow_refresh_append() {
    let mut bad = Vec::new();
    for attempt in 0..race_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        big_file(&path, race_lines(), false);
        let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
        let d = Arc::new(d);
        let d2 = d.clone();
        let p2 = path.clone();
        let delay = 2 + attempt as u64 * 15;
        let app = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&p2).unwrap();
            f.write_all(b" TAIL-APPENDED\nnext foo\n").unwrap();
            drop(f);
            let ok = d2.refresh().is_ok();
            d2.file().index_all(&NO).unwrap();
            (ok, std::time::Instant::now())
        });
        let q = LargeQuery {
            pattern: "99 foo".into(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
        };
        let r = d.replace_all(&q, "99 QQQ", &NO);
        let t_done = std::time::Instant::now();
        let (ok, t_app) = app.join().unwrap();
        eprintln!(
            "REV app attempt {attempt}: r={:?} refresh_ok={ok} app_before_done={}",
            r.as_ref()
                .map(|x| (x.lines, x.replacements))
                .map_err(|e| e.to_string()),
            t_app < t_done
        );
        if let (Ok(rr), true) = (&r, ok) {
            if t_app < t_done && rr.lines > 0 {
                let total = d.edit_state().lines.unwrap();
                let tail = d.read_lines(total.saturating_sub(3), 3, 200).unwrap();
                let txt: Vec<String> = tail.lines.iter().map(|l| l.text.clone()).collect();
                let s0 = d
                    .save(None, false, &NO)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                eprintln!("REV append: plain save {s0:?}; now Overwrite");
                let s = d
                    .save(None, true, &NO)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let saved = std::fs::read(&path).unwrap();
                let tail_s =
                    String::from_utf8_lossy(&saved[saved.len().saturating_sub(120)..]).into_owned();
                let lost = !tail_s.contains("TAIL-APPENDED");
                bad.push(format!(
                    "attempt {attempt}: replace_all applied {} lines after append; last lines {txt:?}; save {s:?}; saved tail {tail_s:?}; appended text lost: {lost}",
                    rr.lines
                ));
                break;
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Follow mode: after a refresh picked up growth (no edits), an edit + save should not be a conflict.
#[test]
fn rev_save_after_follow_growth_is_not_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.txt");
    std::fs::write(&path, b"a\nb\n").unwrap();
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    std::thread::sleep(std::time::Duration::from_millis(20));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"c\n").unwrap();
    }
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    assert_eq!(d.edit_state().lines, Some(3));
    d.edit(0, 1, vec!["A".into()]).unwrap();
    let r = d.save(None, false, &NO);
    assert!(
        r.is_ok(),
        "spurious conflict after follow growth: {:?}",
        r.err().map(|e| e.to_string())
    );
}

/// Redo after a follow refresh (no edits, but a redo step) applies to a stale overlay?
#[test]
fn rev_redo_after_follow_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.txt");
    std::fs::write(&path, b"a\nb\n").unwrap();
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    d.undo().unwrap();
    assert!(!d.edit_state().dirty);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"c\nd\n").unwrap();
    }
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    let redo = d.redo();
    let texts = doc_texts(&d, 10);
    let e = d
        .edit(1, 1, vec!["B".into()])
        .map(|_| ())
        .map_err(|e| e.to_string());
    let s = d
        .save(None, false, &NO)
        .map(|_| ())
        .map_err(|e| e.to_string());
    let saved = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
    // A correct outcome: either redo refused, or the doc shows A b c d and saves that.
    let ok = match &redo {
        Err(_) | Ok(None) => true,
        Ok(Some(_)) => texts == ["A", "b", "c", "d"] && s.is_ok() && saved == "A\nB\nc\nd\n",
    };
    assert!(
        ok,
        "redo {:?} texts {texts:?} edit {e:?} save {s:?} saved {saved:?}",
        redo.map(|x| x.is_some()).map_err(|e| e.to_string())
    );
}

/// Replace All over the limit is refused and changes nothing (not even the history).
#[test]
fn rev_replace_all_over_limit_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.txt");
    big_file(&path, 260_000, true);
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    d.edit(5, 1, vec!["typed".into()]).unwrap();
    d.edit(7, 0, vec!["more".into()]).unwrap();
    d.undo().unwrap(); // leaves a redo step
    let st0 = d.edit_state();
    let texts0 = doc_texts(&d, 260_010);
    let q = LargeQuery {
        pattern: "foo".into(),
        regex: false,
        case_sensitive: true,
        whole_word: false,
    };
    let r = d.replace_all(&q, "bar", &NO);
    assert!(r.is_err(), "expected a limit refusal");
    assert_eq!(
        d.edit_state(),
        st0,
        "state changed by a refused replace_all"
    );
    assert_eq!(doc_texts(&d, 260_010), texts0);
    assert!(d.redo().unwrap().is_some(), "redo step lost");
    // big typed text: 64 MB limit through edits, refused edit leaves the text
    let big = "y".repeat(MB - 10);
    let mut refused = None;
    for i in 0..80 {
        match d.edit(0, 0, vec![big.clone()]) {
            Ok(_) => {}
            Err(e) => {
                refused = Some((i, e.to_string()));
                break;
            }
        }
    }
    let st = d.edit_state();
    assert!(st.used_bytes <= st.limit_bytes, "{st:?}");
    // typed text accumulates in the document itself, so the 64 MB limit refuses; the refused edit changes nothing
    eprintln!("REV 64MB edits: refused {refused:?} state {st:?}");
    assert!(refused.is_some());
}

/// MAX_UNDO is kept.
#[test]
fn rev_undo_steps_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.txt");
    std::fs::write(&path, b"a\n").unwrap();
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    for i in 0..10_050 {
        d.edit(0, 1, vec![format!("v{i}")]).unwrap();
    }
    assert_eq!(d.edit_state().changes, 10_000);
}

/// Unix: read-only file and hard links.
#[cfg(unix)]
#[test]
fn rev_readonly_and_hardlink_behaviour() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ro.txt");
    std::fs::write(&path, b"a\nb\n").unwrap();
    let link = dir.path().join("hard.txt");
    std::fs::hard_link(&path, &link).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    d.edit(0, 1, vec!["A".into()]).unwrap();
    let r = d.save(None, false, &NO);
    let mode = std::fs::metadata(&path).unwrap().mode() & 0o777;
    let content = std::fs::read(&path).unwrap();
    let linked = std::fs::read(&link).unwrap();
    eprintln!(
        "REV readonly save: {:?}; mode after {:o}; content {:?}; hard link content {:?}; nlink {}",
        r.as_ref().map(|_| ()).map_err(|e| e.to_string()),
        mode,
        String::from_utf8_lossy(&content),
        String::from_utf8_lossy(&linked),
        std::fs::metadata(&path).unwrap().nlink()
    );
}

/// Disk full in the middle of the write (a small file system at NN_SMALL_FS_DIR, filled while the save runs).
#[test]
fn rev_disk_full_mid_write() {
    let Ok(small) = std::env::var("NN_SMALL_FS_DIR") else {
        eprintln!("NN_SMALL_FS_DIR not set; skipped");
        return;
    };
    let small = PathBuf::from(small);
    let path = small.join("f.txt");
    let raw = big_file(&path, 600_000, true); // ~24 MB
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    d.edit(3, 1, vec!["changed".into()]).unwrap();
    let d = Arc::new(d);
    let d2 = d.clone();
    let filler = small.join("filler.bin");
    let f2 = filler.clone();
    let t = std::thread::spawn(move || {
        while d2.save_progress().0 == 0 {
            std::hint::spin_loop();
        }
        use std::io::Write;
        let mut f = std::fs::File::create(&f2).unwrap();
        let chunk = vec![0u8; 1 << 20];
        let mut n = 0u64;
        while f.write_all(&chunk).is_ok() {
            n += 1;
        }
        let _ = f.sync_all();
        n
    });
    let r = d.save(None, false, &NO);
    let filled = t.join().unwrap();
    let left = std::fs::read_dir(&small)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    eprintln!(
        "REV disk full: save {:?}; filler MB {filled}; files {left:?}",
        r.as_ref().map(|_| ()).map_err(|e| e.to_string())
    );
    let now = std::fs::read(&path).unwrap();
    assert!(r.is_err(), "save should have failed on a full disk");
    assert!(
        now == raw,
        "original changed after a failed save (len {} vs {})",
        now.len(),
        raw.len()
    );
    assert_eq!(tmp_count(&small), 0, "temp file left after ENOSPC");
    assert!(d.edit_state().dirty, "edits lost");
    std::fs::remove_file(&filler).unwrap();
    d.save(None, false, &NO).unwrap();
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(b"line 00000000 foo some padding text here\nline 00000001"));
    assert!(String::from_utf8_lossy(&after[..200]).contains("changed"));
}

/// An in-place rewrite (O_TRUNC, as a shell redirect or most programs do) while edits are open: what can the user do?
#[test]
fn rev_in_place_rewrite_leaves_edits_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.txt");
    std::fs::write(&path, b"one\ntwo\nthree\n").unwrap();
    let (d, _) = open(&path, IndexOptions::default(), TextEncoding::Utf8);
    d.edit(1, 1, vec!["TWO typed".into()]).unwrap();
    std::fs::write(&path, b"ONE\nxyz\nthree\nfour\n").unwrap(); // same inode, truncated and rewritten
    let a = d
        .save(None, false, &NO)
        .map(|_| ())
        .map_err(|e| e.to_string());
    let b = d
        .save(None, true, &NO)
        .map(|_| ())
        .map_err(|e| e.to_string());
    let other = dir.path().join("copy.txt");
    let c = d
        .save(Some(&other), true, &NO)
        .map(|_| ())
        .map_err(|e| e.to_string());
    let view = doc_texts(&d, 10);
    eprintln!("REV in-place rewrite: save {a:?}; overwrite {b:?}; save-as {c:?}; view {view:?}; disk {:?}", String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
    assert_eq!(std::fs::read(&path).unwrap(), b"ONE\nxyz\nthree\nfour\n");
    assert!(!other.exists());
    // The way out: the edits as a patch against the version that was opened.
    assert!(b.unwrap_err().contains("changed in place"));
    assert_eq!(d.edit_state().reason, Some("detached"));
    assert!(d.edit(0, 1, vec!["x".into()]).is_err());
    let patch = dir.path().join("edits.ed");
    assert_eq!(d.export_patch(&patch).unwrap(), 1);
    assert_eq!(
        std::fs::read_to_string(&patch).unwrap(),
        "2c\nTWO typed\n.\n"
    );
}
