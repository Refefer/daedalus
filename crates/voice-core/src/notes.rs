//! The note taker's notes, grouped by topic and built up over the whole conversation.
//!
//! The model is never asked to rewrite the notes: each update it reports only what the newest
//! transcript lines add (new points, decisions, actions and questions per topic, and questions now
//! answered), and [`Notes::merge`] adds that to what's there. So nothing noted earlier can be lost
//! to a model that only remembers the latest part of the meeting. Only the overall summary is
//! rewritten each time.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chat::{Message, Role};
use crate::settings::Corrections;

const MAX_SUMMARY: usize = 2000;
const MAX_TOPICS: usize = 60;
const MAX_PER_LIST: usize = 100;
const MAX_ITEM: usize = 300;
const MAX_TOPIC_NAME: usize = 80;
/// Topics whose latest points are shown to the model each update (the rest by name only).
const CONTEXT_TOPICS: usize = 10;
const CONTEXT_POINTS: usize = 4;
/// Where topics go once there are too many to start another.
const OVERFLOW_TOPIC: &str = "Other";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionItem {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    #[serde(default)]
    pub answered: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub title: String,
    /// Where in the conversation it came up first (ms from the start), when the model said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    #[serde(default)]
    pub points: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub actions: Vec<ActionItem>,
    #[serde(default)]
    pub questions: Vec<Question>,
    /// The update that last added to it (recent topics are shown to the model in full).
    #[serde(default)]
    pub touched: u32,
}

/// Notes on a conversation (`notes.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notes {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub topics: Vec<Topic>,
    /// Updates merged so far.
    #[serde(default)]
    pub updates: u32,
}

const SYSTEM: &str = r#"You keep notes on a conversation (often a meeting) that a microphone is transcribing. The notes are grouped by topic. You get the summary so far, the topics so far (recent ones with their latest points) and the newest transcript lines. Reply with only a JSON object:
{"summary": "...", "topics": [{"topic": "...", "at": "hh:mm:ss", "points": ["..."], "decisions": ["..."], "actions": [{"text": "...", "owner": "..."}], "questions": ["..."], "answered": ["..."]}]}
- summary: a few sentences on the whole conversation so far, not just the newest lines; keep what the summary so far says unless it changed.
- topics: only what the newest lines add. To add to a topic that exists, use its exact name; a new name starts a new topic, with "at" set to the time of the line where it starts. Leave out topics the newest lines don't touch, and empty lists.
- points are short facts, proposals or arguments; decisions; actions (with an owner if someone took it on); questions raised and still open; answered lists open questions (their exact text) that the newest lines answer.
- Don't repeat what the notes already say. Don't invent names, numbers or decisions. Speech-to-text makes mistakes; read through them. Speakers aren't labelled."#;

fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// What two phrasings have in common for matching: lower-case words.
fn key(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else { return Vec::new() };
    items
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => ["text", "point", "decision", "question"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        })
        .map(|s| clip(&s, MAX_ITEM))
        .filter(|s| !s.is_empty())
        .collect()
}

fn actions(value: Option<&Value>) -> Vec<ActionItem> {
    let Some(Value::Array(items)) = value else { return Vec::new() };
    items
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
        .collect()
}

/// `hh:mm:ss` or `mm:ss` to milliseconds.
fn parse_at(at: &str) -> Option<u64> {
    let parts: Vec<u64> = at.trim().trim_matches(['[', ']']).split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let seconds = match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        _ => return None,
    };
    Some(seconds * 1000)
}

/// What one update adds, as read from the model's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub summary: Option<String>,
    pub topics: Vec<Topic>,
    /// Open questions the new lines answer (as the model quoted them).
    pub answered: Vec<String>,
}

impl Update {
    /// Reads the model's answer leniently: the first `{` to the last `}` (code fences and chatter
    /// around it don't matter), missing keys empty, items as strings or objects.
    pub fn parse(answer: &str) -> Result<Update, String> {
        let (Some(start), Some(end)) = (answer.find('{'), answer.rfind('}')) else {
            return Err("the answer has no JSON object".into());
        };
        if end < start {
            return Err("the answer has no JSON object".into());
        }
        let value: Value = serde_json::from_str(&answer[start..=end]).map_err(|e| format!("not JSON: {e}"))?;
        let mut update = Update {
            summary: value.get("summary").and_then(Value::as_str).map(|s| clip(s, MAX_SUMMARY)).filter(|s| !s.is_empty()),
            ..Update::default()
        };
        if let Some(Value::Array(topics)) = value.get("topics") {
            for t in topics {
                let title = ["topic", "title", "name"].iter().find_map(|k| t.get(*k).and_then(Value::as_str)).unwrap_or("");
                let title = clip(title, MAX_TOPIC_NAME);
                if title.is_empty() {
                    continue;
                }
                update.answered.extend(strings(t.get("answered")));
                update.topics.push(Topic {
                    title,
                    at_ms: t.get("at").and_then(Value::as_str).and_then(parse_at),
                    points: strings(t.get("points")),
                    decisions: strings(t.get("decisions")),
                    actions: actions(t.get("actions").or_else(|| t.get("action_items"))),
                    questions: strings(t.get("questions")).into_iter().map(|text| Question { text, answered: false }).collect(),
                    touched: 0,
                });
            }
        }
        update.answered.extend(strings(value.get("answered")));
        Ok(update)
    }
}

fn add<T>(list: &mut Vec<T>, items: Vec<T>, text: impl Fn(&T) -> &str) {
    for item in items {
        if list.len() >= MAX_PER_LIST {
            break;
        }
        let k = key(text(&item));
        if !k.is_empty() && !list.iter().any(|existing| key(text(existing)) == k) {
            list.push(item);
        }
    }
}

impl Notes {
    pub fn is_empty(&self) -> bool {
        self.summary.is_empty() && self.topics.is_empty()
    }

    /// Adds an update: new topics after the others, new items after a topic's items, nothing
    /// repeated, nothing removed (answered questions are marked, not dropped).
    pub fn merge(&mut self, update: Update) {
        self.updates += 1;
        if let Some(summary) = update.summary {
            self.summary = summary;
        }
        for incoming in update.topics {
            let k = key(&incoming.title);
            let index = match self.topics.iter().position(|t| key(&t.title) == k) {
                Some(i) => i,
                None if self.topics.len() < MAX_TOPICS => {
                    self.topics.push(Topic { title: incoming.title.clone(), at_ms: incoming.at_ms, ..Topic::default() });
                    self.topics.len() - 1
                }
                None => match self.topics.iter().position(|t| t.title == OVERFLOW_TOPIC) {
                    Some(i) => i,
                    None => {
                        let other = Topic { title: OVERFLOW_TOPIC.into(), ..Topic::default() };
                        // The last slot becomes "Other"; what was there moves into it.
                        let last = self.topics.pop().expect("at the limit, so not empty");
                        self.topics.push(other);
                        let index = self.topics.len() - 1;
                        let topic = &mut self.topics[index];
                        add(&mut topic.points, last.points, |s| s.as_str());
                        add(&mut topic.decisions, last.decisions, |s| s.as_str());
                        add(&mut topic.actions, last.actions, |a| a.text.as_str());
                        add(&mut topic.questions, last.questions, |q| q.text.as_str());
                        index
                    }
                },
            };
            let topic = &mut self.topics[index];
            let before = topic.points.len() + topic.decisions.len() + topic.actions.len() + topic.questions.len();
            add(&mut topic.points, incoming.points, |s| s.as_str());
            add(&mut topic.decisions, incoming.decisions, |s| s.as_str());
            add(&mut topic.actions, incoming.actions, |a| a.text.as_str());
            add(&mut topic.questions, incoming.questions, |q| q.text.as_str());
            if topic.points.len() + topic.decisions.len() + topic.actions.len() + topic.questions.len() > before {
                topic.touched = self.updates;
            }
        }
        for answered in update.answered {
            let k = key(&answered);
            for q in self.topics.iter_mut().flat_map(|t| t.questions.iter_mut()) {
                if key(&q.text) == k {
                    q.answered = true;
                }
            }
        }
    }

    /// Applies transcription corrections everywhere ("Desi" → "Jessie"); topics whose names
    /// become the same are merged. Returns how many pieces of text changed.
    pub fn correct(&mut self, corrections: &Corrections) -> usize {
        if corrections.is_empty() {
            return 0;
        }
        let mut changed = 0;
        let mut fix = |text: &mut String| {
            if let std::borrow::Cow::Owned(fixed) = corrections.apply(text) {
                *text = fixed;
                changed += 1;
            }
        };
        fix(&mut self.summary);
        for t in &mut self.topics {
            fix(&mut t.title);
            t.points.iter_mut().for_each(&mut fix);
            t.decisions.iter_mut().for_each(&mut fix);
            for a in &mut t.actions {
                fix(&mut a.text);
                if let Some(owner) = a.owner.as_mut() {
                    fix(owner);
                }
            }
            t.questions.iter_mut().for_each(|q| fix(&mut q.text));
        }
        // Topics that now share a name become one, the first keeping its place.
        let mut i = 0;
        while i < self.topics.len() {
            let k = key(&self.topics[i].title);
            if let Some(first) = self.topics[..i].iter().position(|t| key(&t.title) == k) {
                let dup = self.topics.remove(i);
                let topic = &mut self.topics[first];
                add(&mut topic.points, dup.points, |s| s.as_str());
                add(&mut topic.decisions, dup.decisions, |s| s.as_str());
                add(&mut topic.actions, dup.actions, |a| a.text.as_str());
                add(&mut topic.questions, dup.questions, |q| q.text.as_str());
                topic.touched = topic.touched.max(dup.touched);
                topic.at_ms = match (topic.at_ms, dup.at_ms) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            } else {
                i += 1;
            }
        }
        changed
    }

    /// Every decision, with its topic.
    pub fn decisions(&self) -> impl Iterator<Item = (&Topic, &String)> {
        self.topics.iter().flat_map(|t| t.decisions.iter().map(move |d| (t, d)))
    }

    pub fn actions(&self) -> impl Iterator<Item = (&Topic, &ActionItem)> {
        self.topics.iter().flat_map(|t| t.actions.iter().map(move |a| (t, a)))
    }

    pub fn open_questions(&self) -> impl Iterator<Item = (&Topic, &Question)> {
        self.topics.iter().flat_map(|t| t.questions.iter().filter(|q| !q.answered).map(move |q| (t, q)))
    }

    /// The notes as the model sees them: the summary, the recent topics with their latest
    /// points and open questions, and the others by name.
    fn context(&self) -> Value {
        let mut recent: Vec<&Topic> = self.topics.iter().collect();
        recent.sort_by_key(|t| std::cmp::Reverse(t.touched));
        let (shown, named) = recent.split_at(recent.len().min(CONTEXT_TOPICS));
        json!({
            "summary": self.summary,
            "topics": shown.iter().map(|t| json!({
                "topic": t.title,
                "latest_points": t.points.iter().rev().take(CONTEXT_POINTS).rev().collect::<Vec<_>>(),
                "decisions": t.decisions,
                "open_questions": t.questions.iter().filter(|q| !q.answered).map(|q| &q.text).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "other_topics": named.iter().map(|t| &t.title).collect::<Vec<_>>(),
        })
    }

    /// The request for an update: the notes so far (bounded) and the new lines. `vocabulary`
    /// holds names and terms as they should be spelled (from the corrections).
    pub fn update_messages(&self, new_lines: &[String], finished: bool, vocabulary: &[&str]) -> Vec<Message> {
        let mut system = SYSTEM.to_owned();
        if !vocabulary.is_empty() {
            system.push_str(&format!(
                "\n- Spell these names and terms this way (speech-to-text often gets them wrong): {}.",
                vocabulary.join(", ")
            ));
        }
        let mut user = format!("Notes so far:\n{}\n\nNewest transcript lines:\n{}", self.context(), new_lines.join("\n"));
        if finished {
            user.push_str("\n\nThe conversation has ended: also write the final summary of the whole conversation.");
        }
        vec![Message::new(Role::System, system), Message::new(Role::User, user)]
    }

    /// The notes as Markdown (`notes.md`): summary, every decision, action and open question,
    /// then each topic in full.
    pub fn to_markdown(&self, title: &str, started: Option<&str>) -> String {
        let mut out = format!("# {title}\n\n");
        if let Some(started) = started {
            out.push_str(&format!("_{started}_\n\n"));
        }
        if !self.summary.is_empty() {
            out.push_str(&format!("## Summary\n\n{}\n\n", self.summary));
        }
        let section = |out: &mut String, name: &str, items: Vec<String>| {
            if !items.is_empty() {
                out.push_str(&format!("## {name}\n\n"));
                for item in items {
                    out.push_str(&format!("- {item}\n"));
                }
                out.push('\n');
            }
        };
        section(&mut out, "Decisions", self.decisions().map(|(t, d)| format!("{d} _({})_", t.title)).collect());
        section(&mut out, "Action items", self.actions().map(|(_, a)| format!("[ ] {}", action_text(a))).collect());
        section(&mut out, "Open questions", self.open_questions().map(|(_, q)| q.text.clone()).collect());
        if !self.topics.is_empty() {
            out.push_str("## Topics\n\n");
        }
        for t in &self.topics {
            match t.at_ms {
                Some(ms) => out.push_str(&format!("### {} ({})\n\n", t.title, timestamp(ms))),
                None => out.push_str(&format!("### {}\n\n", t.title)),
            }
            for p in &t.points {
                out.push_str(&format!("- {p}\n"));
            }
            for d in &t.decisions {
                out.push_str(&format!("- **Decision:** {d}\n"));
            }
            for a in &t.actions {
                out.push_str(&format!("- **Action:** {}\n", action_text(a)));
            }
            for q in &t.questions {
                out.push_str(&format!("- **Question{}:** {}\n", if q.answered { " (answered)" } else { "" }, q.text));
            }
            out.push('\n');
        }
        out
    }
}

/// An action item with its owner: `Send the deck (Sam)`.
pub fn action_text(a: &ActionItem) -> String {
    match &a.owner {
        Some(owner) => format!("{} ({owner})", a.text),
        None => a.text.clone(),
    }
}

/// Words too common to search for.
const STOP_WORDS: &[&str] = &[
    "about", "and", "are", "did", "does", "for", "from", "had", "has", "have", "how", "the", "that", "this", "was",
    "were", "what", "when", "where", "which", "who", "why", "with", "you", "our", "can", "not", "any", "all",
];

/// A keyword search over saved notes and transcripts. Text matches by how many of the query's
/// words it contains, where a word also matches longer ones it starts ("launch" finds
/// "launching"); case and punctuation don't matter, and small or common words are dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    terms: Vec<String>,
}

impl Query {
    /// `None` when nothing in `query` is worth searching for.
    pub fn parse(query: &str) -> Option<Query> {
        let mut terms: Vec<String> = Vec::new();
        for word in words(query) {
            let digits = word.chars().all(|c| c.is_ascii_digit());
            if (word.chars().count() >= 3 || digits) && !STOP_WORDS.contains(&word.as_str()) && !terms.contains(&word) {
                terms.push(word);
            }
        }
        terms.truncate(8);
        (!terms.is_empty()).then_some(Query { terms })
    }

    /// How many of the query's words `text` contains.
    pub fn score(&self, text: &str) -> usize {
        let found: Vec<String> = words(text).collect();
        self.terms.iter().filter(|t| found.iter().any(|w| w.starts_with(t.as_str()))).count()
    }

    /// The fewest words a match needs: all of one or two, half of more.
    pub fn needed(&self) -> usize {
        if self.terms.len() <= 2 { self.terms.len() } else { self.terms.len().div_ceil(2) }
    }

    /// `score(text)` when it's enough to count as a match.
    pub fn matches(&self, text: &str) -> Option<usize> {
        Some(self.score(text)).filter(|&s| s >= self.needed())
    }
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// A piece of the notes that matched a [`Query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteHit {
    /// `None` for the summary.
    pub topic: Option<String>,
    /// "summary", "point", "decision", "action", "question" or "answered question".
    pub kind: &'static str,
    pub text: String,
    pub score: usize,
}

impl Notes {
    /// The summary sentences and topic items that match, best first. A topic's name counts
    /// toward its items' matches (so "launch date" finds the points under "Launch").
    pub fn search(&self, query: &Query) -> Vec<NoteHit> {
        let mut hits = Vec::new();
        for sentence in self.summary.split_inclusive(['.', '!', '?']).map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(score) = query.matches(sentence) {
                hits.push(NoteHit { topic: None, kind: "summary", text: sentence.to_owned(), score });
            }
        }
        for t in &self.topics {
            let items = t.points.iter().map(|p| ("point", p.clone()))
                .chain(t.decisions.iter().map(|d| ("decision", d.clone())))
                .chain(t.actions.iter().map(|a| ("action", action_text(a))))
                .chain(t.questions.iter().map(|q| (if q.answered { "answered question" } else { "question" }, q.text.clone())));
            for (kind, text) in items {
                if let Some(score) = query.matches(&format!("{} {text}", t.title)) {
                    hits.push(NoteHit { topic: Some(t.title.clone()), kind, text, score });
                }
            }
        }
        // Stable: equal scores keep the notes' order.
        hits.sort_by_key(|h| std::cmp::Reverse(h.score));
        hits
    }
}

/// `hh:mm:ss`.
pub fn timestamp(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `[hh:mm:ss] text` for a transcript line at `ms` into the capture.
pub fn transcript_line(ms: u64, text: &str) -> String {
    format!("[{}] {}", timestamp(ms), text.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(answer: Value) -> Update {
        Update::parse(&answer.to_string()).unwrap()
    }

    #[test]
    fn reads_answers_leniently() {
        let answer = "Here:\n```json\n{\"summary\":\"Planning the launch.\",\"topics\":[{\"topic\":\"Dates\",\"at\":\"00:01:05\",\
                      \"points\":[\"12th proposed\",{\"text\":\"QA needs a week\"}],\"action_items\":[\"book room\",\
                      {\"task\":\"send deck\",\"who\":\"Sam\"},{\"owner\":\"x\"}]},{\"points\":[\"no name\"]}]}\n```";
        let u = Update::parse(answer).unwrap();
        assert_eq!(u.summary.as_deref(), Some("Planning the launch."));
        assert_eq!(u.topics.len(), 1, "a topic without a name is skipped");
        let t = &u.topics[0];
        assert_eq!((t.title.as_str(), t.at_ms), ("Dates", Some(65_000)));
        assert_eq!(t.points, vec!["12th proposed", "QA needs a week"]);
        assert_eq!(t.actions[1], ActionItem { text: "send deck".into(), owner: Some("Sam".into()) });
        assert_eq!(t.actions.len(), 2);
        assert!(Update::parse("no notes").is_err());
        assert!(Update::parse("} {").is_err());
    }

    #[test]
    fn merging_keeps_everything_and_repeats_nothing() {
        let mut notes = Notes::default();
        notes.merge(update(json!({ "summary": "Launch planning.", "topics": [
            { "topic": "Launch date", "at": "00:00:10", "points": ["12th proposed"], "questions": ["Is QA done?"] },
            { "topic": "Marketing", "points": ["Screenshots needed"], "actions": [{ "text": "Send screenshots", "owner": "Design" }] },
        ]})));
        // The next update only talks about the launch date; Marketing must stay.
        notes.merge(update(json!({ "summary": "Launch moved.", "topics": [
            { "topic": "launch DATE", "points": ["12th proposed.", "QA needs another week"], "decisions": ["Ship on the 19th"],
              "answered": ["Is QA done?"] },
        ]})));
        assert_eq!(notes.summary, "Launch moved.");
        assert_eq!(notes.topics.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), vec!["Launch date", "Marketing"]);
        let date = &notes.topics[0];
        assert_eq!(date.points, vec!["12th proposed", "QA needs another week"], "no repeats, nothing lost");
        assert_eq!(date.at_ms, Some(10_000));
        assert!(date.questions[0].answered);
        assert_eq!((date.touched, notes.topics[1].touched), (2, 1));
        assert_eq!(notes.decisions().count(), 1);
        assert_eq!(notes.open_questions().count(), 0);
        // An update without a summary keeps the old one.
        notes.merge(update(json!({ "topics": [] })));
        assert_eq!(notes.summary, "Launch moved.");
    }

    #[test]
    fn many_topics_overflow_into_other_without_losing_points() {
        let mut notes = Notes::default();
        for i in 0..MAX_TOPICS + 5 {
            notes.merge(update(json!({ "topics": [{ "topic": format!("Topic {i}"), "points": [format!("point {i}")] }] })));
        }
        assert_eq!(notes.topics.len(), MAX_TOPICS);
        let other = notes.topics.last().unwrap();
        assert_eq!(other.title, OVERFLOW_TOPIC);
        let total: usize = notes.topics.iter().map(|t| t.points.len()).sum();
        assert_eq!(total, MAX_TOPICS + 5, "every point kept");
    }

    #[test]
    fn the_prompt_stays_bounded() {
        let mut notes = Notes::default();
        for i in 0..40 {
            notes.merge(update(json!({ "topics": [{ "topic": format!("Topic {i}"),
                "points": (0..30).map(|p| format!("point {p} of topic {i} with some words")).collect::<Vec<_>>() }] })));
        }
        let context = notes.context();
        assert_eq!(context["topics"].as_array().unwrap().len(), CONTEXT_TOPICS);
        assert_eq!(context["topics"][0]["topic"], "Topic 39", "most recent first");
        assert_eq!(context["topics"][0]["latest_points"].as_array().unwrap().len(), CONTEXT_POINTS);
        assert_eq!(context["other_topics"].as_array().unwrap().len(), 30);
        assert!(context.to_string().len() < 6000);
    }

    #[test]
    fn markdown_has_everything_and_json_round_trips() {
        let mut notes = Notes::default();
        notes.merge(update(json!({ "summary": "Launch moved.", "topics": [
            { "topic": "Launch date", "at": "00:00:10", "points": ["QA needs a week"], "decisions": ["Ship on the 19th"],
              "actions": [{ "text": "Tell sales", "owner": "Ana" }], "questions": ["Press release?"] },
        ]})));
        let md = notes.to_markdown("Launch sync", Some("2026-10-30 14:05"));
        assert!(md.starts_with("# Launch sync\n\n_2026-10-30 14:05_\n\n## Summary\n\nLaunch moved.\n\n## Decisions\n\n- Ship on the 19th _(Launch date)_\n"));
        assert!(md.contains("## Action items\n\n- [ ] Tell sales (Ana)\n"));
        assert!(md.contains("### Launch date (00:00:10)\n\n- QA needs a week\n- **Decision:** Ship on the 19th\n"));
        let back: Notes = serde_json::from_str(&serde_json::to_string(&notes).unwrap()).unwrap();
        assert_eq!(back, notes);
        let messages = notes.update_messages(&["[00:00:05] hello".into()], true, &["Jessie", "Qwen"]);
        let request = crate::chat::build_request("m", &messages, &[], &Default::default());
        assert!(request.contains("hello") && request.contains("final summary") && request.contains("Launch date"));
        assert!(request.contains("this way (speech-to-text often gets them wrong): Jessie, Qwen."));
        assert_eq!(transcript_line(3_725_000, " hi "), "[01:02:05] hi");
    }

    #[test]
    fn queries_drop_small_words_and_match_word_starts() {
        assert_eq!(Query::parse("What did we decide about the"), Some(Query { terms: vec!["decide".into()] }));
        assert_eq!(Query::parse("a to of"), None);
        let q = Query::parse("Launch on March 3?").unwrap();
        assert_eq!(q.terms, vec!["launch", "march", "3"]);
        assert_eq!(q.needed(), 2);
        assert_eq!(q.score("We're LAUNCHING in march."), 2);
        assert_eq!(q.matches("March 3rd"), Some(2));
        assert_eq!(q.matches("in March"), None, "one of three words isn't enough");
    }

    #[test]
    fn searching_notes_finds_items_by_topic_and_summary_sentences() {
        let mut notes = Notes::default();
        notes.merge(update(json!({ "summary": "The launch moved. Hiring is on hold.", "topics": [
            { "topic": "Launch", "points": ["Release on March 3rd", "Screenshots need redoing"],
              "decisions": ["Dry run on Feb 24"], "questions": ["Press release date?"] },
            { "topic": "Payments", "points": ["Two percent of charges fail"] },
        ]})));
        let hits = notes.search(&Query::parse("launch").unwrap());
        assert_eq!(hits[0], NoteHit { topic: None, kind: "summary", text: "The launch moved.".into(), score: 1 });
        assert_eq!(hits.len(), 5, "the summary sentence and every item under Launch");
        let hits = notes.search(&Query::parse("launch dry run").unwrap());
        assert_eq!((hits[0].kind, hits[0].text.as_str(), hits[0].score), ("decision", "Dry run on Feb 24", 3));
        assert!(notes.search(&Query::parse("budget").unwrap()).is_empty());
    }

    #[test]
    fn corrections_reach_every_part_and_merge_topics() {
        let mut notes = Notes::default();
        notes.merge(update(json!({ "summary": "Desi posts the results.", "topics": [
            { "topic": "Desi's model", "at": "00:01:00", "points": ["Quen moved to low thinking"], "questions": ["Will desi rerun it?"] },
            { "topic": "Jessie's model", "at": "00:00:30", "points": ["Converges faster"],
              "actions": [{ "text": "Post the ID for Desi", "owner": "desi" }] },
        ]})));
        let fixes: Corrections = serde_json::from_value(json!([
            { "heard": "Desi", "correct": "Jessie" }, { "heard": "Quen", "correct": "Qwen" }
        ])).unwrap();
        assert_eq!(notes.correct(&fixes), 6);
        assert_eq!(notes.summary, "Jessie posts the results.");
        assert_eq!(notes.topics.len(), 1, "the two topics are now one");
        let t = &notes.topics[0];
        assert_eq!((t.title.as_str(), t.at_ms), ("Jessie's model", Some(30_000)));
        assert_eq!(t.points, vec!["Qwen moved to low thinking", "Converges faster"]);
        assert_eq!(t.actions[0], ActionItem { text: "Post the ID for Jessie".into(), owner: Some("Jessie".into()) });
        assert_eq!(t.questions[0].text, "Will Jessie rerun it?");
        assert_eq!(notes.correct(&fixes), 0, "nothing left to fix");
    }
}
