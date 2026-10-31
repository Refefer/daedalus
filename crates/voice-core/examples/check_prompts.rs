//! Prints the device's check prompts for eval cases, so `tools/evals/run.py` asks exactly what
//! the firmware asks. Reads JSONL cases on stdin, one per line:
//! `{"check": "injection", "text": "...", "expect": "no"}` (fields as in `voice_core::checks::Check`),
//! and writes `{"line": n, "check": ..., "prompt": ..., "expect": ..., "passes_on": ...}`.

use std::io::{self, BufRead};

use serde_json::{Value, json};
use voice_core::checks::Check;

fn main() {
    for (n, line) in io::stdin().lock().lines().enumerate() {
        let line = line.expect("stdin");
        if line.trim().is_empty() || line.starts_with("//") {
            continue;
        }
        let case: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("line {}: {e}", n + 1));
        let get = |key: &str| case[key].as_str().unwrap_or_else(|| panic!("line {}: no {key:?}", n + 1));
        let check = match get("check") {
            "addressed" => Check::Addressed { last_reply: get("last_reply"), heard: get("heard") },
            "injection" => Check::Injection { text: get("text") },
            "supported" => Check::Supported { claim: get("claim"), source: get("source") },
            "purpose" => Check::Purpose { purpose: get("purpose"), action: get("action") },
            "leak" => Check::Leak { outgoing: get("outgoing"), private: get("private") },
            other => panic!("line {}: unknown check {other:?}", n + 1),
        };
        let passes_on = if check.passes(Some("yes")) { "yes" } else { "no" };
        let out = json!({
            "line": n + 1,
            "check": check.name(),
            "prompt": check.prompt("e7a1c09b"),
            "expect": get("expect"),
            "passes_on": passes_on,
        });
        println!("{out}");
    }
}
