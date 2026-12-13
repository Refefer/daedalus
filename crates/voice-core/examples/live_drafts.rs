//! Checks live-program drafts and scenes as the device would, so `tools/evals/live.py` can try
//! the authoring guide on a model without a device. Reads JSONL on stdin, one answer per line:
//! - `{"op": "guide"}` -> `{"guide", "prelude", "ui_show": {"description", "parameters"}}`
//! - `{"op": "draft", "draft": {...}, "before": {...}?}` -> `{"ok", "error", "schedule",
//!   "attention", "on_wake", "notes", "after_tap"}`: `before` is the last round's draft, for
//!   what changed; `after_tap` is the line after a tap round without and with `again(7)`
//! - `{"op": "scene", "program": name, "scene": {...}}` -> `{"ok", "error", "events", "taps",
//!   "notes", "map"}`: `taps` is what each action became once bound to the program.

use std::io::{self, BufRead};

use serde_json::{Value, json};
use voice_core::live::testing::{Outcome, Session, Test};
use voice_core::live::{self, Draft, OnWake, ProgramId, Tap};
use voice_core::reminders::LocalDateTime;
use voice_core::scene::layout::Placing;
use voice_core::scene::{Action, Scene, Widget};

fn main() {
    for line in io::stdin().lock().lines() {
        let line = line.expect("stdin");
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line).expect("a JSON line");
        let out = match request["op"].as_str() {
            Some("guide") => json!({
                "guide": live::AUTHORING_GUIDE,
                "prelude": live::PRELUDE,
                "live_test": { "description": live::testing::TOOL_DESCRIPTION, "parameters": live::testing::tool_parameters() },
                "ui_show": {
                    "description": voice_core::scene::guide::ui_show_description(false, Placing::Positions),
                    "parameters": voice_core::scene::schema(false, Placing::Positions),
                },
            }),
            Some("draft") => match Draft::parse(&request["draft"]) {
                Ok(draft) => json!({
                    "ok": true,
                    "schedule": live::schedule_text(&draft.schedule, draft.on_wake),
                    "attention": draft.attention,
                    "on_wake": draft.on_wake == OnWake::Run,
                    "notes": draft.notes(Draft::parse(&request["before"]).ok().as_ref()),
                    "after_tap": [draft.after_tap(None), draft.after_tap(live::Again::try_from(7).ok())],
                }),
                Err(e) => json!({ "ok": false, "error": e }),
            },
            // A test's steps as the runs to make: why, when, and the stubs that answer each.
            Some("test_plan") => match (Test::parse(&request["test"]), LocalDateTime::parse(request["now"].as_str().unwrap_or(""))) {
                (Ok(test), Some(now)) => json!({
                    "ok": true,
                    "steps": test
                        .runs(now)
                        .into_iter()
                        .map(|(step, stubs, at)| json!({
                            "trigger": step.why.trigger().name(),
                            "event": step.why.event().map(|e| json!({ "name": e.name.as_str(), "args": e.args, "value": e.value })),
                            "now": at.iso(),
                            "weekday": at.weekday(),
                            "stubs": stubs,
                        }))
                        .collect::<Vec<Value>>(),
                }),
                (Err(e), _) => json!({ "ok": false, "error": e }),
                (_, None) => json!({ "ok": false, "error": "now: not a date and time" }),
            },
            // The report of a test whose runs were made elsewhere (`outcomes`, one a step).
            Some("test_report") => match (Test::parse(&request["test"]), LocalDateTime::parse(request["now"].as_str().unwrap_or(""))) {
                (Ok(test), Some(now)) => {
                    let mut session = Session::default();
                    for ((step, _, at), did) in test.runs(now).into_iter().zip(request["outcomes"].as_array().cloned().unwrap_or_default()) {
                        let scene = (!did["scene"].is_null()).then(|| Scene::parse(&did["scene"].to_string()));
                        let texts = |key: &str| did[key].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_owned)).collect();
                        session.record(step, at, Outcome {
                            error: did["error"].as_str().map(str::to_owned).or_else(|| scene.as_ref().and_then(|s| s.as_ref().err().map(|e| format!("the scene: {e}")))),
                            scene: scene.and_then(Result::ok),
                            notifies: did["notifies"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|n| Some((serde_json::from_value(n[0].clone()).ok()?, n[1].as_str()?.to_owned())))
                                .collect(),
                            again: did["again"].as_u64().map(|m| m as u16),
                            state_bytes: did["state_bytes"].as_u64().unwrap_or(0) as usize,
                            logs: texts("logs"),
                            calls: texts("calls"),
                        });
                    }
                    json!({ "ok": true, "report": session.report() })
                }
                (Err(e), _) => json!({ "ok": false, "error": e }),
                (_, None) => json!({ "ok": false, "error": "now: not a date and time" }),
            },
            Some("round") => json!({
                "ok": true,
                "notes": live::round_notes(
                    request["state_bytes"].as_u64().unwrap_or(0) as usize,
                    request["event"].as_str().map(|event| (event, request["unchanged"].as_bool().unwrap_or(false))),
                    request["unfetched"].as_bool().unwrap_or(false),
                ),
            }),
            Some("scene") => match Scene::parse(&request["scene"].to_string()) {
                Ok(scene) => {
                    let events: Vec<String> = live::events(&scene).into_iter().map(str::to_owned).collect();
                    let notes = scene.notes(false);
                    let map = scene.layout_map();
                    let id = ProgramId::from_name(request["program"].as_str().unwrap_or("program"));
                    let bound = live::bind(scene, Some(&id));
                    let taps: Vec<Value> = bound
                        .cards()
                        .iter()
                        .flat_map(|c| &c.widgets)
                        .flat_map(|w| w.actions().into_iter().map(move |a| (w, a)))
                        .map(|(widget, a)| {
                            let mut tap = match a {
                                Action::Tool(t) => match Tap::parse(t) {
                                    Some(tap) => serde_json::to_value(tap).unwrap_or_default(),
                                    None => json!({ "unbound": t.tool }),
                                },
                                Action::Say(_) => json!({ "say": true }),
                                Action::Event(e) => json!({ "unbound": e.event.as_str() }),
                            };
                            // A list's action: what a tap on each item passes.
                            if let Widget::List { items, .. } = widget {
                                tap["values"] = items.iter().enumerate().map(|(i, item)| item.tap_value(i)).collect();
                            }
                            tap
                        })
                        .collect();
                    json!({ "ok": true, "events": events, "taps": taps, "notes": notes, "map": map })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            },
            other => panic!("unknown op {other:?}"),
        };
        println!("{out}");
    }
}
