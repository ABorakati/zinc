//! JSON-lines bridge for differential fuzzing against Zotero's note editor
//! (`gpui-ui/scripts/fuzz/fuzz-notes.ts` in Zinc). One process serves a whole run.
//!
//! ```text
//! cargo run --release --features fuzz --example pm_bridge
//! {"op":"roundtrip","doc":<pm json>}                  -> {"doc": to_pm(from_pm(doc))}
//! {"op":"edit","doc":<pm json>,"seed":n,"steps":k}    -> {"doc": <after k random edits>, "trace": [step names]}
//! anything that fails                                 -> {"error": "..."}
//! ```

use zn_richtext::fuzz;
use zn_richtext::pm::{from_pm, to_pm};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn handle(line: &str) -> Result<Value, String> {
    let req: Value = serde_json::from_str(line).map_err(|e| format!("bad request: {e}"))?;
    let doc = req.get("doc").ok_or("no doc")?;
    match req["op"].as_str() {
        Some("roundtrip") => Ok(json!({ "doc": to_pm(&from_pm(doc).map_err(|e| e.to_string())?) })),
        Some("edit") => {
            let seed = req["seed"].as_u64().ok_or("no seed")?;
            let steps = req["steps"].as_u64().ok_or("no steps")? as usize;
            let (doc, trace) = fuzz::edit(doc, seed, steps)?;
            Ok(json!({ "doc": doc, "trace": trace }))
        }
        other => Err(format!("unknown op {other:?}")),
    }
}

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        // A panic in the editor must not kill the run: report it as an error line.
        let reply = std::panic::catch_unwind(|| handle(&line)).unwrap_or_else(|p| {
            Err(format!(
                "panic: {}",
                p.downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default()
            ))
        });
        let v = reply.unwrap_or_else(|e| json!({ "error": e }));
        writeln!(out, "{v}").unwrap();
        out.flush().unwrap();
    }
}
