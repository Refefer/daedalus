//! The note taker's notes: what the model is asked for, how its answer is read (leniently: it is
//! a model, not a parser), and how the notes are shown and saved.

use serde_json::{Value, json};

use crate::chat::{Message, Role};
use crate::scene::{Keep, Scene};

const MAX_SUMMARY: usize = 2000;
const MAX_ITEMS: usize = 20;
const MAX_ITEM: usize = 300;
/// On screen: the canvas holds 4 KB of text in all.
const SCREEN_SUMMARY: usize = 500;
const SCREEN_ITEMS: usize = 6;
const SCREEN_ITEM: usize = 100;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionItem {
    pub text: String,
    pub owner: Option<String>,
}

/// Notes on a conversation, kept up to date as it goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notes {
    pub summary: String,
    pub topics: Vec<String>,
    pub decisions: Vec<String>,
    pub actions: Vec<ActionItem>,
    pub questions: Vec<String>,
}

const SYSTEM: &str = "You keep notes on a conversation (often a meeting) that a microphone is \
transcribing. You get the notes so far as JSON and the newest transcript lines. Reply with only \
the complete, updated notes as one JSON object with these keys: \"summary\" (a few sentences on \
what the conversation is about and where it stands), \"topics\" (short phrases), \"decisions\", \
\"actions\" (objects with \"text\" and, if someone took it on, \"owner\") and \"questions\" (open \
questions). Keep everything short. Keep what is still true, revise what changed, and add only what \
the transcript supports: don't invent names, numbers or decisions. Speech-to-text makes mistakes; \
read through them. Speakers aren't labelled.";

fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else { return Vec::new() };
    items
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => ["text", "title", "topic", "decision", "question"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        })
        .map(|s| clip(&s, MAX_ITEM))
        .filter(|s| !s.is_empty())
        .take(MAX_ITEMS)
        .collect()
}

impl Notes {
    /// Reads the model's answer: the first `{` to the last `}` (so code fences and chatter around
    /// the object don't matter), missing keys empty, list items as strings or objects.
    pub fn parse_lenient(answer: &str) -> Result<Notes, String> {
        let (Some(start), Some(end)) = (answer.find('{'), answer.rfind('}')) else {
            return Err("the answer has no JSON object".into());
        };
        if end < start {
            return Err("the answer has no JSON object".into());
        }
        let value: Value = serde_json::from_str(&answer[start..=end]).map_err(|e| format!("not JSON: {e}"))?;
        let get = |k: &str| value.get(k);
        let actions = match get("actions").or_else(|| get("action_items")) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(ActionItem { text: clip(s, MAX_ITEM), owner: None }),
                    Value::Object(o) => {
                        let text = ["text", "task", "action"].iter().find_map(|k| o.get(*k).and_then(Value::as_str))?;
                        let owner = ["owner", "who", "assignee"]
                            .iter()
                            .find_map(|k| o.get(*k).and_then(Value::as_str))
                            .map(|s| clip(s, 60))
                            .filter(|s| !s.is_empty());
                        Some(ActionItem { text: clip(text, MAX_ITEM), owner })
                    }
                    _ => None,
                })
                .filter(|a| !a.text.is_empty())
                .take(MAX_ITEMS)
                .collect(),
            _ => Vec::new(),
        };
        Ok(Notes {
            summary: clip(get("summary").and_then(Value::as_str).unwrap_or(""), MAX_SUMMARY),
            topics: strings(get("topics")),
            decisions: strings(get("decisions")),
            actions,
            questions: strings(get("questions").or_else(|| get("open_questions"))),
        })
    }

    pub fn is_empty(&self) -> bool {
        self == &Notes::default()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "summary": self.summary,
            "topics": self.topics,
            "decisions": self.decisions,
            "actions": self.actions.iter().map(|a| match &a.owner {
                Some(owner) => json!({ "text": a.text, "owner": owner }),
                None => json!({ "text": a.text }),
            }).collect::<Vec<_>>(),
            "questions": self.questions,
        })
    }

    /// The request for an update: the notes so far and the new lines. Only these are sent, so the
    /// prompt stays the same size however long the conversation runs.
    pub fn update_messages(&self, new_lines: &[String], finished: bool) -> Vec<Message> {
        let mut user = format!("Notes so far:\n{}\n\nNew transcript:\n{}", self.to_json(), new_lines.join("\n"));
        if finished {
            user.push_str("\n\nThe conversation has ended: make these the final notes.");
        }
        vec![Message::new(Role::System, SYSTEM), Message::new(Role::User, user)]
    }

    /// The notes as Markdown (saved as `notes.md`).
    pub fn to_markdown(&self, title: &str, started: Option<&str>) -> String {
        let mut out = format!("# {title}\n\n");
        if let Some(started) = started {
            out.push_str(&format!("_{started}_\n\n"));
        }
        if !self.summary.is_empty() {
            out.push_str(&format!("## Summary\n\n{}\n\n", self.summary));
        }
        let mut section = |name: &str, items: Vec<String>| {
            if !items.is_empty() {
                out.push_str(&format!("## {name}\n\n"));
                for item in items {
                    out.push_str(&format!("- {item}\n"));
                }
                out.push('\n');
            }
        };
        section("Topics", self.topics.clone());
        section("Decisions", self.decisions.clone());
        section(
            "Action items",
            self.actions
                .iter()
                .map(|a| match &a.owner {
                    Some(owner) => format!("[ ] {} ({owner})", a.text),
                    None => format!("[ ] {}", a.text),
                })
                .collect(),
        );
        section("Open questions", self.questions.clone());
        out
    }

    /// The notes on the canvas: the summary across the top, then the lists in pairs.
    pub fn to_scene(&self, title: &str, status: &str, keep: Keep) -> Scene {
        let list = |items: Vec<String>| -> Vec<String> {
            let mut shown: Vec<String> = items.iter().take(SCREEN_ITEMS).map(|i| clip(i, SCREEN_ITEM)).collect();
            if items.len() > SCREEN_ITEMS {
                shown.push(format!("… {} more", items.len() - SCREEN_ITEMS));
            }
            shown
        };
        let summary = if self.summary.is_empty() { "Listening; notes appear as the conversation goes on." } else { &self.summary };
        let mut cards = vec![json!({
            "span": 4,
            "title": clip(title, 60),
            "widgets": [
                { "type": "text", "text": clip(summary, SCREEN_SUMMARY) },
                { "type": "text", "size": "small", "text": status },
            ],
        })];
        let actions: Vec<String> = self
            .actions
            .iter()
            .map(|a| match &a.owner {
                Some(owner) => format!("{} ({owner})", a.text),
                None => a.text.clone(),
            })
            .collect();
        for (name, items, checkable) in [
            ("Action items", actions, true),
            ("Decisions", self.decisions.clone(), false),
            ("Topics", self.topics.clone(), false),
            ("Open questions", self.questions.clone(), false),
        ] {
            if !items.is_empty() {
                cards.push(json!({
                    "span": 2,
                    "title": name,
                    "widgets": [{ "type": "list", "items": list(items), "checkable": checkable }],
                }));
            }
        }
        let keep = serde_json::to_value(keep).unwrap_or_default();
        let scene = json!({ "title": "Notes", "keep": keep, "cards": cards });
        Scene::parse(&scene.to_string()).unwrap_or_else(|e| {
            // Can't happen with the clipping above; show something rather than nothing.
            Scene::parse(&json!({ "cards": [{ "widgets": [{ "type": "text", "text": e }] }] }).to_string())
                .expect("a one-line scene")
        })
    }
}

/// `[hh:mm:ss] text` for a transcript line at `ms` into the capture.
pub fn transcript_line(ms: u64, text: &str) -> String {
    let s = ms / 1000;
    format!("[{:02}:{:02}:{:02}] {}", s / 3600, s / 60 % 60, s % 60, text.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers_leniently() {
        let answer = "Here you go:\n```json\n{\"summary\":\"Planning the launch.\",\"topics\":[\"dates\",{\"topic\":\"budget\"}],\
                      \"action_items\":[\"book room\",{\"task\":\"send deck\",\"who\":\"Sam\"},{\"owner\":\"x\"}],\"extra\":1}\n```";
        let notes = Notes::parse_lenient(answer).unwrap();
        assert_eq!(notes.summary, "Planning the launch.");
        assert_eq!(notes.topics, vec!["dates", "budget"]);
        assert_eq!(notes.actions, vec![
            ActionItem { text: "book room".into(), owner: None },
            ActionItem { text: "send deck".into(), owner: Some("Sam".into()) },
        ]);
        assert!(notes.decisions.is_empty());
        assert!(Notes::parse_lenient("no notes").is_err());
        assert!(Notes::parse_lenient("} {").is_err());
    }

    #[test]
    fn caps_long_answers() {
        let many: Vec<String> = (0..50).map(|i| format!("item {i} {}", "x".repeat(400))).collect();
        let answer = json!({ "summary": "s".repeat(5000), "topics": many }).to_string();
        let notes = Notes::parse_lenient(&answer).unwrap();
        assert_eq!(notes.summary.chars().count(), MAX_SUMMARY);
        assert_eq!(notes.topics.len(), MAX_ITEMS);
        assert!(notes.topics.iter().all(|t| t.chars().count() <= MAX_ITEM));
        // Even capped notes fit the canvas.
        let full = Notes { decisions: notes.topics.clone(), questions: notes.topics.clone(),
            actions: notes.topics.iter().map(|t| ActionItem { text: t.clone(), owner: Some("o".repeat(80)) }).collect(), ..notes };
        let scene = full.to_scene("A very long title for a meeting that goes on and on and on", "Recording 1:02:03", Keep::Session);
        assert_eq!(scene.cards().len(), 5);
    }

    #[test]
    fn renders_markdown_and_prompts() {
        let notes = Notes {
            summary: "Launch moved.".into(),
            decisions: vec!["Ship on the 12th".into()],
            actions: vec![ActionItem { text: "Tell sales".into(), owner: Some("Ana".into()) }],
            ..Notes::default()
        };
        let md = notes.to_markdown("Launch sync", Some("2026-10-30 14:05"));
        assert!(md.starts_with("# Launch sync\n\n_2026-10-30 14:05_\n\n## Summary\n\nLaunch moved.\n\n## Decisions\n\n- Ship on the 12th\n"));
        assert!(md.contains("## Action items\n\n- [ ] Tell sales (Ana)\n"));
        assert!(!md.contains("## Topics"));
        let messages = notes.update_messages(&["[00:00:05] hello".into()], true);
        assert_eq!(messages.len(), 2);
        let user = crate::chat::build_request("m", &messages, &[], &Default::default());
        assert!(user.contains("hello") && user.contains("final notes"));
        assert_eq!(transcript_line(3_725_000, " hi "), "[01:02:05] hi");
        assert!(Notes::default().to_scene("Meeting", "Listening", Keep::Turn).cards().len() == 1);
    }
}
