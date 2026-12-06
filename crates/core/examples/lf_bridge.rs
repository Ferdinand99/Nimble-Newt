//! The large-file commands of the app (`lf_*` in src-tauri) over standard input and output, for the end-to-end check of
//! editing in the large-file viewer (e2e/largeEdit.spec.ts): the real front end runs in a browser, and its calls for a
//! large file reach the real `nimble_core::largeedit` through this program.
//!
//! One request per line: `{"seq": 1, "cmd": "lf_open", "args": {...}}`. One answer per line: `{"seq": 1, "ok": ...}` or
//! `{"seq": 1, "err": ...}`, where `err` has the shape the app's command gives (a string, or `{kind, message}` for an edit
//! or a save). Requests run at the same time, as Tauri commands do.

use nimble_core::encoding::TextEncoding;
use nimble_core::largeedit::LargeDoc;
use nimble_core::largefile::{
    self, CancelRegistry, Direction, IndexOptions, LargeQuery, SearchPos,
};
use nimble_core::Error;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Handle {
    doc: Arc<LargeDoc>,
    ops: CancelRegistry,
    closed: Arc<AtomicBool>,
}

type Files = Mutex<HashMap<u64, Arc<Handle>>>;

fn plain(e: Error) -> Value {
    if largefile::is_cancelled(&e) {
        json!(largefile::CANCELLED)
    } else {
        json!(e.to_string())
    }
}

/// The `{kind, message}` failure of an edit or a save, as the app's `LargeFailure`.
fn failure(e: Error) -> Value {
    let kind = match &e {
        Error::Conflict(_) => "conflict",
        Error::NoSpace(..) => "space",
        Error::Limit(_) => "limit",
        Error::Lossy(_) => "lossy",
        e if largefile::is_cancelled(e) => "cancelled",
        _ => "other",
    };
    json!({ "kind": kind, "message": e.to_string() })
}

fn arg<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<T, Value> {
    serde_json::from_value(a.get(k).cloned().unwrap_or(Value::Null))
        .map_err(|e| json!(format!("bad argument {k}: {e}")))
}

fn ok<T: serde::Serialize>(v: T) -> Result<Value, Value> {
    serde_json::to_value(v).map_err(|e| json!(e.to_string()))
}

fn run(files: &Files, next: &AtomicU64, cmd: &str, a: &Value) -> Result<Value, Value> {
    let get = || -> Result<Arc<Handle>, Value> {
        let id: u64 = arg(a, "id")?;
        files
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or_else(|| json!("the file is no longer open"))
    };
    match cmd {
        "file_meta" => {
            let path: String = arg(a, "path")?;
            let size = std::fs::metadata(&path)
                .map_err(|e| json!(e.to_string()))?
                .len();
            // Every file of this check goes to the large-file viewer, whatever its size.
            ok(json!({ "size": size, "large": true }))
        }
        "lf_open" => {
            let path: String = arg(a, "path")?;
            let enc: Option<TextEncoding> = arg(a, "encoding")?;
            let (doc, info) =
                LargeDoc::open(Path::new(&path), IndexOptions::default(), enc).map_err(plain)?;
            let h = Arc::new(Handle {
                doc: Arc::new(doc),
                ops: CancelRegistry::default(),
                closed: Arc::default(),
            });
            let id = next.fetch_add(1, Ordering::Relaxed);
            files.lock().unwrap().insert(id, h.clone());
            let _ = h.doc.file().spawn_indexer(h.closed.clone());
            ok(
                json!({ "id": id, "info": info, "status": h.doc.status(), "edit": h.doc.edit_state() }),
            )
        }
        "lf_status" => ok(get()?.doc.status()),
        "lf_read" => {
            let h = get()?;
            let first: u64 = arg(a, "first")?;
            let count: usize = arg(a, "count")?;
            let max: usize = arg(a, "maxChars")?;
            ok(h.doc
                .read_lines(first, count.min(500), max.clamp(80, 20_000))
                .map_err(plain)?)
        }
        "lf_search" | "lf_count" => {
            let h = get()?;
            let q: LargeQuery = arg(a, "query")?;
            let op: u64 = arg(a, "op")?;
            let cancel = h.ops.begin(op);
            let r = if cmd == "lf_search" {
                let from: SearchPos = arg(a, "from")?;
                let dir: Direction = arg(a, "direction")?;
                h.doc.search(&q, from, dir, &cancel).map(|v| json!(v))
            } else {
                h.doc
                    .count_matches(&q, &cancel, &mut |_| {})
                    .map(|v| json!(v))
            };
            h.ops.end(op);
            r.map_err(plain)
        }
        "lf_cancel" => {
            if let Ok(h) = get() {
                match arg::<Option<u64>>(a, "op")? {
                    Some(op) => h.ops.cancel(op),
                    None => h.ops.cancel_all(),
                }
            }
            ok(Value::Null)
        }
        "lf_refresh" => ok(get()?.doc.refresh().map_err(plain)?),
        "lf_close" => {
            let id: u64 = arg(a, "id")?;
            if let Some(h) = files.lock().unwrap().remove(&id) {
                h.closed.store(true, Ordering::Relaxed);
                h.ops.cancel_all();
            }
            ok(Value::Null)
        }
        "lf_edit_state" => ok(get()?.doc.edit_state()),
        "lf_line" => ok(get()?.doc.line_for_edit(arg(a, "line")?).map_err(failure)?),
        "lf_edit" => {
            let h = get()?;
            ok(h.doc
                .edit(arg(a, "first")?, arg(a, "count")?, arg(a, "lines")?)
                .map_err(failure)?)
        }
        "lf_undo" => {
            let h = get()?;
            let redo: bool = arg(a, "redo")?;
            ok(if redo { h.doc.redo() } else { h.doc.undo() }.map_err(failure)?)
        }
        "lf_replace" => {
            let h = get()?;
            let q: LargeQuery = arg(a, "query")?;
            let rep: String = arg(a, "replacement")?;
            ok(h.doc
                .replace_one(&q, arg(a, "line")?, arg(a, "column")?, &rep)
                .map_err(failure)?)
        }
        "lf_replace_all" | "lf_save" => {
            let h = get()?;
            let op: u64 = arg(a, "op")?;
            let cancel = h.ops.begin(op);
            let r = if cmd == "lf_replace_all" {
                let q: LargeQuery = arg(a, "query")?;
                let rep: String = arg(a, "replacement")?;
                h.doc.replace_all(&q, &rep, &cancel).map(|v| json!(v))
            } else {
                let path: Option<String> = arg(a, "path")?;
                let force: bool = arg(a, "force")?;
                h.doc
                    .save(path.as_deref().map(Path::new), force, &cancel)
                    .map(|s| {
                        if !s.status.done {
                            let _ = h.doc.file().spawn_indexer(h.closed.clone());
                        }
                        json!(s)
                    })
            };
            h.ops.end(op);
            r.map_err(failure)
        }
        "lf_save_progress" => ok(get()?.doc.save_progress()),
        "lf_check" => ok(get()?.doc.check_disk().map_err(plain)?),
        _ => Err(json!(format!("unknown command {cmd}"))),
    }
}

fn main() {
    let files: Arc<Files> = Arc::default();
    let next = Arc::new(AtomicU64::new(1));
    let out = Arc::new(Mutex::new(std::io::stdout()));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (files, next, out) = (files.clone(), next.clone(), out.clone());
        std::thread::spawn(move || {
            let seq = req.get("seq").cloned().unwrap_or(Value::Null);
            let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
            let args = req.get("args").cloned().unwrap_or(Value::Null);
            let answer = match run(&files, &next, cmd, &args) {
                Ok(v) => json!({ "seq": seq, "ok": v }),
                Err(e) => json!({ "seq": seq, "err": e }),
            };
            let mut o = out.lock().unwrap();
            let _ = writeln!(o, "{answer}");
            let _ = o.flush();
        });
    }
}
