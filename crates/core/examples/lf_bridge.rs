//! The large-file commands of the app (`lf_*`) over standard input and output, for the end-to-end check of editing in
//! the large-file viewer (e2e/largeEdit.spec.ts): the real front end runs in a browser, and its calls for a large file
//! reach the same `nimble_core::largeedit::registry::Registry` functions that the app's Tauri commands run.
//!
//! What is not the app's: the Tauri layer itself (argument decoding by Tauri, the blocking thread, registering a Save As
//! path with the Markdown view), and `file_meta`, which here says every file is large.
//!
//! One request per line: `{"seq": 1, "cmd": "lf_open", "args": {...}}`. One answer per line: `{"seq": 1, "ok": ...}` or
//! `{"seq": 1, "err": ...}`, where `err` has the shape the app's command gives (a string, or `{kind, message}` for an edit
//! or a save). Requests run at the same time, as Tauri commands do.

use nimble_core::encoding::TextEncoding;
use nimble_core::largeedit::registry::Registry;
use nimble_core::largefile::{Direction, LargeQuery, SearchPos};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

fn arg<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<T, Value> {
    serde_json::from_value(a.get(k).cloned().unwrap_or(Value::Null))
        .map_err(|e| json!(format!("bad argument {k}: {e}")))
}

/// The answer of a command: its value, or its error as the app's command would give it.
fn answer<T: serde::Serialize, E: serde::Serialize>(r: Result<T, E>) -> Result<Value, Value> {
    match r {
        Ok(v) => serde_json::to_value(v).map_err(|e| json!(e.to_string())),
        Err(e) => Err(serde_json::to_value(e).unwrap_or(Value::Null)),
    }
}

fn run(reg: &Registry, cmd: &str, a: &Value) -> Result<Value, Value> {
    let id = || arg::<u64>(a, "id");
    match cmd {
        "file_meta" => {
            let path: String = arg(a, "path")?;
            let size = std::fs::metadata(&path)
                .map_err(|e| json!(e.to_string()))?
                .len();
            // Every file of this check goes to the large-file viewer, whatever its size.
            Ok(json!({ "size": size, "large": true }))
        }
        "lf_open" => {
            let enc: Option<TextEncoding> = arg(a, "encoding")?;
            answer(reg.open(&arg::<String>(a, "path")?, enc))
        }
        "lf_status" => answer(reg.status(id()?)),
        "lf_read" => answer(reg.read(
            id()?,
            arg(a, "first")?,
            arg(a, "count")?,
            arg(a, "maxChars")?,
        )),
        "lf_search" => {
            let q: LargeQuery = arg(a, "query")?;
            let from: SearchPos = arg(a, "from")?;
            let dir: Direction = arg(a, "direction")?;
            answer(reg.search(id()?, &q, from, dir, arg(a, "op")?))
        }
        "lf_count" => {
            let q: LargeQuery = arg(a, "query")?;
            answer(reg.count(id()?, &q, arg(a, "op")?))
        }
        "lf_cancel" => {
            reg.cancel(id()?, arg(a, "op")?);
            Ok(Value::Null)
        }
        "lf_refresh" => answer(reg.refresh(id()?)),
        "lf_close" => {
            reg.close(id()?);
            Ok(Value::Null)
        }
        "lf_edit_state" => answer(reg.edit_state(id()?)),
        "lf_line" => answer(reg.line(id()?, arg(a, "line")?)),
        "lf_edit" => answer(reg.edit(
            id()?,
            arg(a, "generation")?,
            arg(a, "first")?,
            arg(a, "count")?,
            arg(a, "lines")?,
        )),
        "lf_undo" => answer(reg.undo(id()?, arg(a, "generation")?, arg(a, "redo")?)),
        "lf_replace" => {
            let q: LargeQuery = arg(a, "query")?;
            let rep: String = arg(a, "replacement")?;
            answer(reg.replace(
                id()?,
                arg(a, "generation")?,
                &q,
                arg(a, "line")?,
                arg(a, "column")?,
                &rep,
            ))
        }
        "lf_replace_all" => {
            let q: LargeQuery = arg(a, "query")?;
            let rep: String = arg(a, "replacement")?;
            answer(reg.replace_all(id()?, arg(a, "generation")?, &q, &rep, arg(a, "op")?))
        }
        "lf_save" => {
            let path: Option<String> = arg(a, "path")?;
            answer(reg.save(
                id()?,
                arg(a, "generation")?,
                path.as_deref(),
                arg(a, "force")?,
                arg(a, "op")?,
            ))
        }
        "lf_save_progress" => answer(reg.save_progress(id()?)),
        "lf_check" => answer(reg.check(id()?)),
        "lf_export_patch" => answer(reg.export_patch(
            id()?,
            &arg::<String>(a, "path")?,
            arg::<Option<bool>>(a, "replaceNote")?.unwrap_or(false),
        )),
        "lf_export_text" => answer(reg.export_text(id()?, &arg::<String>(a, "path")?)),
        _ => Err(json!(format!("unknown command {cmd}"))),
    }
}

fn main() {
    let reg: Arc<Registry> = Arc::default();
    let out = Arc::new(Mutex::new(std::io::stdout()));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (reg, out) = (reg.clone(), out.clone());
        std::thread::spawn(move || {
            let seq = req.get("seq").cloned().unwrap_or(Value::Null);
            let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
            let args = req.get("args").cloned().unwrap_or(Value::Null);
            let answer = match run(&reg, cmd, &args) {
                Ok(v) => json!({ "seq": seq, "ok": v }),
                Err(e) => json!({ "seq": seq, "err": e }),
            };
            let mut o = out.lock().unwrap();
            let _ = writeln!(o, "{answer}");
            let _ = o.flush();
        });
    }
}
