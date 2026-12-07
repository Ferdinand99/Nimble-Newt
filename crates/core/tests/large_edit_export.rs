//! The edits of a large file exported as a patch, applied with the real GNU `patch -e` and `ed`, against what a save
//! writes; the text export; every write path with a stale generation; a detached document; the modes of a new file.
//! Needs `patch` and `ed` (CI installs them and sets `NN_REQUIRE_ED=1`; elsewhere the tests that run them are skipped
//! when they are missing).
#![cfg(unix)]

use nimble_core::encoding::TextEncoding;
use nimble_core::largeedit::LargeDoc;
use nimble_core::largefile::{IndexOptions, LargeQuery};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

static NO: AtomicBool = AtomicBool::new(false);

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Typed lines that look like ed commands or its end of text, and one that would run a shell command in ed.
const NASTY: &[&str] = &[
    ".",
    "..",
    "...",
    ". ",
    " .",
    "2a",
    "1,3d",
    "0a",
    "w",
    "q",
    "s/.//",
    "!echo PWNED > /tmp/nn-pwned",
    "a",
    "c",
    "d",
    "",
    "x",
    "æøå",
    "line",
    "\t.",
];

fn tools() -> bool {
    let have = |t: &str| Command::new(t).arg("--version").output().is_ok();
    let ok = have("patch") && have("ed");
    if !ok && std::env::var("NN_REQUIRE_ED").is_ok() {
        panic!("patch and ed are needed (NN_REQUIRE_ED is set)");
    }
    if !ok {
        eprintln!("patch or ed is missing; skipped");
    }
    ok
}

fn open(p: &Path) -> LargeDoc {
    let (d, _) = LargeDoc::open(p, IndexOptions::default(), Some(TextEncoding::Utf8)).unwrap();
    d.file().index_all(&NO).unwrap();
    d
}

fn patch_e(copy: &Path, script: &Path) -> (bool, String) {
    let o = Command::new("patch")
        .arg("-e")
        .arg(copy)
        .arg(script)
        .output()
        .unwrap();
    (
        o.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
    )
}

fn ed(copy: &Path, script: &[u8]) -> bool {
    use std::io::Write;
    let mut s = script.to_vec();
    s.extend_from_slice(b"w\nq\n");
    let mut c = Command::new("ed")
        .arg("-s")
        .arg(copy)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(&s).unwrap();
    c.wait().unwrap().success()
}

fn q(p: &str) -> LargeQuery {
    LargeQuery {
        pattern: p.into(),
        regex: false,
        case_sensitive: true,
        whole_word: false,
    }
}

/// What applying the script must give, compared with what Save As writes: ed always ends the file with a line break, and
/// a last line of the file that had none gets a plain LF from ed when lines go after it (Save gives it the file's own
/// ending). Both are documented; nothing else may differ.
fn same_but_for_ed(got: &[u8], want: &[u8], crlf_without_final_newline: bool) -> bool {
    let mut w = want.to_vec();
    if !w.ends_with(b"\n") {
        w.push(b'\n');
    }
    if got == w {
        return true;
    }
    crlf_without_final_newline && {
        let strip = |b: &[u8]| {
            b.iter()
                .copied()
                .filter(|c| *c != b'\r')
                .collect::<Vec<u8>>()
        };
        // Only the CR of that one line may be missing: one CR fewer, and otherwise the same bytes.
        let crs = |b: &[u8]| b.iter().filter(|c| **c == b'\r').count();
        strip(got) == strip(&w) && crs(got) + 1 == crs(&w)
    }
}

#[test]
fn the_patch_gives_what_a_save_writes_with_the_real_patch_and_ed() {
    if !tools() {
        return;
    }
    let _ = std::fs::remove_file("/tmp/nn-pwned");
    let dir = tempfile::tempdir().unwrap();
    let cases: usize = if cfg!(debug_assertions) { 150 } else { 400 };
    let mut applied = 0;
    for seed in 1..=cases as u64 {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let crlf = r.below(3) == 0;
        let last_nl = r.below(4) != 0;
        let n = r.below(30);
        let mut orig = Vec::new();
        for i in 0..n {
            let t = if r.below(5) == 0 {
                NASTY[r.below(NASTY.len())].to_string()
            } else {
                format!("orig {i}")
            };
            orig.extend_from_slice(t.as_bytes());
            if i + 1 < n || last_nl {
                orig.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
            }
        }
        let p = dir.path().join(format!("c{seed}.txt"));
        std::fs::write(&p, &orig).unwrap();
        let d = open(&p);
        for _ in 0..1 + r.below(8) {
            let total = d.edit_state().lines.unwrap_or(0);
            let first = r.below(total as usize + 1) as u64;
            let room = total - first;
            let count = if room == 0 {
                0
            } else {
                r.below(room.min(4) as usize + 1) as u64
            };
            let lines: Vec<String> = (0..r.below(4))
                .map(|_| match r.below(6) {
                    0 | 1 => NASTY[r.below(NASTY.len())].to_string(),
                    2 => "L".repeat(r.below(3) * 50_000 + 1),
                    _ => format!("t{}", r.next() % 1000),
                })
                .collect();
            if count == 0 && lines.is_empty() {
                continue;
            }
            let _ = d.edit(first, count, lines);
            if r.below(6) == 0 {
                let _ = d.undo();
            }
        }
        if !d.edit_state().dirty {
            continue;
        }
        applied += 1;
        let script = dir.path().join(format!("c{seed}.ed"));
        d.export_patch(&script).unwrap();
        let out = dir.path().join(format!("c{seed}.out"));
        d.save(Some(&out), false, &NO).unwrap();
        let want = std::fs::read(&out).unwrap();
        let sbytes = std::fs::read(&script).unwrap();
        let tolerated = crlf && !last_nl;
        let copy = dir.path().join(format!("c{seed}.copy"));
        std::fs::write(&copy, &orig).unwrap();
        let (ok, msg) = patch_e(&copy, &script);
        let got = std::fs::read(&copy).unwrap();
        assert!(
            ok && same_but_for_ed(&got, &want, tolerated),
            "patch -e, case {seed}: {msg}\nscript {:?}\nwant {:?}\ngot  {:?}",
            String::from_utf8_lossy(&sbytes),
            String::from_utf8_lossy(&want),
            String::from_utf8_lossy(&got)
        );
        let copy2 = dir.path().join(format!("c{seed}.copy2"));
        std::fs::write(&copy2, &orig).unwrap();
        assert!(ed(&copy2, &sbytes), "ed failed, case {seed}");
        let got2 = std::fs::read(&copy2).unwrap();
        assert!(
            same_but_for_ed(&got2, &want, tolerated),
            "ed, case {seed}: script {:?}\nwant {:?}\ngot  {:?}",
            String::from_utf8_lossy(&sbytes),
            String::from_utf8_lossy(&want),
            String::from_utf8_lossy(&got2)
        );
    }
    assert!(applied > cases / 2, "only {applied} cases had edits");
    assert!(
        !Path::new("/tmp/nn-pwned").exists(),
        "ed ran a shell command from typed text"
    );
}

#[test]
fn a_typed_lone_dot_survives_patch_and_ed() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("dot.txt");
    std::fs::write(&p, b"a\nb\nc\n").unwrap();
    let d = open(&p);
    d.edit(1, 1, vec![".".into(), "x".into(), ".".into()])
        .unwrap();
    d.edit(0, 0, vec!["first".into(), ".".into()]).unwrap();
    let s = dir.path().join("dot.ed");
    d.export_patch(&s).unwrap();
    let script = std::fs::read(&s).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&script),
        "2c\n..\n.\ns/.//\na\nx\n..\n.\ns/.//\n0a\nfirst\n..\n.\ns/.//\n"
    );
    let want = b"first\n.\na\n.\nx\n.\nc\n";
    let c = dir.path().join("dot.copy");
    std::fs::write(&c, b"a\nb\nc\n").unwrap();
    let (ok, msg) = patch_e(&c, &s);
    assert!(ok, "{msg}");
    assert_eq!(std::fs::read(&c).unwrap(), want);
    let c2 = dir.path().join("dot.copy2");
    std::fs::write(&c2, b"a\nb\nc\n").unwrap();
    assert!(ed(&c2, &script));
    assert_eq!(std::fs::read(&c2).unwrap(), want);
}

#[test]
fn the_base_note_and_the_text_export_name_the_version_they_apply_to() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bom.txt");
    std::fs::write(&p, b"\xEF\xBB\xBFone\r\ntwo\r\nthree\r\nfour\r\n").unwrap();
    let d = open(&p);
    d.edit(0, 1, vec!["ONE".into()]).unwrap();
    d.edit(2, 1, vec![]).unwrap();
    d.edit(3, 0, vec!["new a".into(), "new b".into()]).unwrap();
    let s = dir.path().join("e.ed");
    assert_eq!(d.export_patch(&s).unwrap(), 3);
    let base = std::fs::read_to_string(dir.path().join("e.ed.base.txt")).unwrap();
    for want in [
        "File: bom.txt",
        "26 bytes, 4 lines, CRC-32 ",
        "Encoding: UTF-8",
        "Byte order mark: yes (EF BB BF)",
        "Line ending: CR LF",
        "no context",
        "patch -e",
    ] {
        assert!(base.contains(want), "{want:?} not in {base}");
    }
    let t = dir.path().join("e.txt");
    assert_eq!(d.export_text(&t).unwrap(), 3);
    let text = std::fs::read_to_string(&t).unwrap();
    assert!(text.contains("Byte order mark: yes"));
    assert!(
        text.ends_with(
            "\nChange 1: replace line 1 with 1 line:\n> ONE\n\nChange 2: delete line 3.\n\nChange 3: after line 4, insert 2 lines:\n> new a\n> new b\n"
        ),
        "{text}"
    );
    // The decimal value is the one `cksum -a crc32b` prints.
    let crc = base
        .split("CRC-32 ")
        .nth(1)
        .and_then(|r| r.split_once(" in decimal"))
        .map(|(v, _)| v.to_string())
        .unwrap();
    let (hex, dec) = crc.split_once(" (").unwrap();
    assert_eq!(u32::from_str_radix(hex, 16).unwrap().to_string(), dec);
    // An existing note is not replaced without asking, and the file itself is never an export target.
    assert!(matches!(
        d.export_patch(&s),
        Err(nimble_core::Error::Conflict(_))
    ));
    assert_eq!(d.export_patch_with(&s, true).unwrap(), 3);
    assert!(d.export_patch(&p).is_err());
    assert!(d.export_text(&p).is_err());
    assert!(d.export_text(&dir.path().join("bom.txt.base.txt")).is_err());
    assert_eq!(
        std::fs::read(&p).unwrap(),
        b"\xEF\xBB\xBFone\r\ntwo\r\nthree\r\nfour\r\n"
    );
    // Nothing to export without edits.
    let clean = open(&p);
    assert!(clean.export_text(&dir.path().join("x.txt")).is_err());
    assert!(clean.export_patch(&dir.path().join("x.ed")).is_err());
}

#[test]
fn every_write_refuses_a_stale_generation() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("log.txt");
    std::fs::write(&p, b"a foo\nb foo\n").unwrap();
    let d = open(&p);
    let g0 = d.edit_state().generation;
    d.edit_at(Some(g0), 0, 1, vec!["A foo".into()]).unwrap();
    d.undo_at(Some(g0), false).unwrap();
    assert!(d.edit_state().can_redo);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .write_all(b"c foo\n")
        .unwrap();
    d.refresh().unwrap();
    d.file().index_all(&NO).unwrap();
    let g1 = d.edit_state().generation;
    assert_ne!(g0, g1);
    // The history of the old version went with the refresh.
    assert!(!d.edit_state().can_redo && !d.edit_state().can_undo);
    let out = dir.path().join("o.txt");
    let res = [
        d.edit_at(Some(g0), 0, 1, vec!["X".into()]).map(|_| ()),
        d.edit_at(Some(g0), 0, 1, vec![]).map(|_| ()),
        d.undo_at(Some(g0), true).map(|_| ()),
        d.replace_one_at(Some(g0), &q("foo"), 0, 2, "bar")
            .map(|_| ()),
        d.replace_all_at(Some(g0), &q("foo"), "bar", &NO)
            .map(|_| ()),
        d.save_at(Some(g0), Some(&out), false, &NO).map(|_| ()),
    ];
    assert!(res.iter().all(|r| r.is_err()), "{res:?}");
    assert!(!out.exists());
    assert_eq!(std::fs::read(&p).unwrap(), b"a foo\nb foo\nc foo\n");
    d.edit_at(Some(g1), 2, 1, vec!["C".into()]).unwrap();
    d.save_at(Some(d.edit_state().generation), None, false, &NO)
        .unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"a foo\nb foo\nC\n");
}

#[test]
fn a_detached_document_refuses_every_write_and_a_clean_one_reads_the_file_again() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("f.txt");
    std::fs::write(&p, b"one foo\ntwo foo\nthree foo\n").unwrap();
    let d = open(&p);
    d.edit(1, 1, vec!["TWO typed".into()]).unwrap();
    d.edit(2, 1, vec!["THREE typed".into()]).unwrap();
    d.undo().unwrap();
    std::fs::write(&p, b"ONE foo\nxyz foo\nthree foo\nfour\n").unwrap();
    assert!(d.save(None, true, &NO).is_err());
    let g = d.edit_state().generation;
    let out = dir.path().join("o.txt");
    let res = [
        d.edit_at(Some(g), 0, 1, vec!["X".into()]).map(|_| ()),
        d.undo_at(Some(g), false).map(|_| ()),
        d.undo_at(Some(g), true).map(|_| ()),
        d.replace_one_at(Some(g), &q("foo"), 0, 4, "bar")
            .map(|_| ()),
        d.replace_all_at(Some(g), &q("foo"), "bar", &NO).map(|_| ()),
        d.save_at(Some(g), None, false, &NO).map(|_| ()),
        d.save_at(Some(g), None, true, &NO).map(|_| ()),
        d.save_at(Some(g), Some(&out), true, &NO).map(|_| ()),
        d.refresh().map(|_| ()),
    ];
    assert!(res.iter().all(|r| r.is_err()), "{res:?}");
    assert!(!out.exists());
    assert_eq!(
        std::fs::read(&p).unwrap(),
        b"ONE foo\nxyz foo\nthree foo\nfour\n"
    );
    let st = d.edit_state();
    assert!(st.dirty && st.can_redo && st.reason == Some("detached"));
    let s = dir.path().join("e.ed");
    d.export_patch(&s).unwrap();
    assert_eq!(std::fs::read_to_string(&s).unwrap(), "2c\nTWO typed\n.\n");

    // A document without edits is just the file: Save As reads it again instead of being stuck.
    let p2 = dir.path().join("g.txt");
    std::fs::write(&p2, b"aaa\nbbb\n").unwrap();
    let d2 = open(&p2);
    // A redo step of the old version, which the read of the new one must drop.
    d2.edit(0, 1, vec!["x".into()]).unwrap();
    d2.undo().unwrap();
    assert!(d2.edit_state().can_redo);
    std::fs::write(&p2, b"AAA\nBBB\n").unwrap();
    let copy = dir.path().join("g2.txt");
    assert!(d2.save(Some(&copy), false, &NO).is_err());
    assert!(!d2.edit_state().can_redo && !d2.edit_state().can_undo);
    d2.file().index_all(&NO).unwrap();
    let st = d2.edit_state();
    assert!(st.editable && !st.dirty, "{st:?}");
    d2.save(Some(&copy), false, &NO).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"AAA\nBBB\n");
    d2.edit(0, 1, vec!["x".into()]).unwrap();
}

#[test]
fn save_as_to_a_new_file_takes_the_mode_of_the_file_it_was_made_from() {
    for mode in [0o600u32, 0o644, 0o664, 0o755] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        std::fs::write(&p, b"a\nb\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        let d = open(&p);
        d.edit(0, 1, vec!["A".into()]).unwrap();
        let out = dir.path().join("new.txt");
        d.save(Some(&out), false, &NO).unwrap();
        let m = std::fs::metadata(&out).unwrap().permissions().mode() & 0o7777;
        assert_eq!(m, mode);
        d.edit(1, 1, vec!["B".into()]).unwrap();
        d.save(None, false, &NO).unwrap();
        let m2 = std::fs::metadata(&out).unwrap().permissions().mode() & 0o7777;
        assert_eq!(m2, mode);
    }
}
