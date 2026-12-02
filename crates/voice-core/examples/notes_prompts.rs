//! The note taker's final-notes requests and how its answers are read, for `tools/evals/notes.py`,
//! so prompts can be tried off the device with exactly what the firmware sends.
//!
//! `notes_prompts request TRANSCRIPT [YYYY-MM-DD]`: one request body per part of the transcript,
//! one per line. The transcript goes whole unless `LLM_CONTEXT_WINDOW` (tokens) says what the
//! model takes, as on the device; then a later part lists the earlier parts' topics only when
//! given them, so try long transcripts part by part.
//! `notes_prompts parse TRANSCRIPT`: reads the model's answers, one JSON string per line (one per
//! part), and writes the notes they make (`voice_core::notes::Notes`) as JSON.

use std::io::{self, BufRead};

use serde_json::Value;
use voice_core::chat::build_request;
use voice_core::notes::{FinalNotes, Notes, final_messages, part_bytes, split_transcript};
use voice_core::reminders::LocalDate;
use voice_core::settings::RequestOptions;

/// The most transcript in one request: all of it, unless `LLM_CONTEXT_WINDOW` gives a limit.
fn part_limit() -> Option<usize> {
    let window = std::env::var("LLM_CONTEXT_WINDOW").ok().map(|v| v.trim().parse().expect("LLM_CONTEXT_WINDOW in tokens"));
    part_bytes(window, None)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("request") => {
            let path = args.get(1).expect("the transcript's path");
            let text = std::fs::read_to_string(path).expect("the transcript");
            let date = args.get(2).map(|d| LocalDate::parse(d).expect("a YYYY-MM-DD date"));
            let parts = split_transcript(&text, part_limit());
            for (i, part) in parts.iter().enumerate() {
                let messages = final_messages(part, (i + 1, parts.len()), &[], date, &[]);
                println!("{}", build_request("", &messages, &[], &RequestOptions::default()));
            }
        }
        Some("parse") => {
            let path = args.get(1).expect("the transcript's path");
            let text = std::fs::read_to_string(path).expect("the transcript");
            let parts = split_transcript(&text, part_limit());
            let mut written = Vec::new();
            for (line, part) in io::stdin().lock().lines().zip(parts) {
                let answer: Value = serde_json::from_str(&line.expect("stdin")).expect("a JSON string per line");
                written.push(FinalNotes::parse(answer.as_str().expect("a string"), part).expect("notes"));
            }
            println!("{}", serde_json::to_string(&Notes::from_final(written)).expect("notes JSON"));
        }
        _ => panic!("usage: notes_prompts request TRANSCRIPT [YYYY-MM-DD] | notes_prompts parse TRANSCRIPT"),
    }
}
