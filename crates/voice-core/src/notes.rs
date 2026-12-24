//! The note taker's notes, grouped by topic and built up over the whole conversation.
//!
//! The model is never asked to rewrite the notes: each update it reports only what the newest
//! transcript lines add (new points, decisions, actions and questions per topic, and questions now
//! answered), and [`Notes::merge`] adds that to what's there. So nothing noted earlier can be lost
//! to a model that only remembers the latest part of the meeting. Only the overall summary is
//! rewritten each time.
//!
//! When the conversation ends, the notes are written again from the whole transcript
//! ([`final_messages`], [`Notes::from_final`]), with sensible topics, a title and the
//! conversation's to-dos (owners and due dates when they were said). Only a transcript too long for
//! the model's context window ([`part_bytes`]) goes in parts ([`split_transcript`]); each part is
//! then noted without the others, so one more request sets the parts' decisions, to-dos and open
//! questions against each other ([`reconcile_messages`], [`Notes::reconcile`]).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chat::{Message, Role};
use crate::prompt::WEEKDAYS;
use crate::reminders::LocalDate;
use crate::settings::Corrections;

const MAX_SUMMARY: usize = 2000;
const MAX_TOPICS: usize = 60;
const MAX_PER_LIST: usize = 100;
const MAX_ITEM: usize = 300;
const MAX_TOPIC_NAME: usize = 80;
const MAX_TITLE: usize = 60;
const MAX_PARTICIPANTS: usize = 30;
const MAX_NAME: usize = 60;
/// Topics whose latest points are shown to the model each update (the rest by name only).
const CONTEXT_TOPICS: usize = 10;
const CONTEXT_POINTS: usize = 4;
/// Where topics go once there are too many to start another.
const OVERFLOW_TOPIC: &str = "Other";

/// Whether a to-do of the notes is on the user's To-do list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tracking {
    /// Not put there: the user hasn't ticked it (nothing goes on the list by itself).
    #[default]
    Untracked,
    /// Put on the list (and maybe done and cleared since).
    Listed,
    /// Taken off by the user: not to be put back.
    Dismissed,
}

impl Tracking {
    fn is_untracked(&self) -> bool {
        *self == Tracking::Untracked
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "ActionItemFile")]
pub struct ActionItem {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// When it's due, if a date was said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<LocalDate>,
    /// The topic it came up under (the final notes' to-dos).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Where in the conversation it was taken on (ms from the start), when the model said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Tracking::is_untracked")]
    pub tracking: Tracking,
}

/// An [`ActionItem`] as `notes.json` has it: older notes say `"added": true` for a to-do put on
/// the list.
#[derive(Deserialize)]
struct ActionItemFile {
    text: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    due: Option<LocalDate>,
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    at_ms: Option<u64>,
    #[serde(default)]
    tracking: Option<Tracking>,
    #[serde(default)]
    added: bool,
}

impl From<ActionItemFile> for ActionItem {
    fn from(f: ActionItemFile) -> ActionItem {
        let tracking = f.tracking.unwrap_or(if f.added { Tracking::Listed } else { Tracking::Untracked });
        ActionItem { text: f.text, owner: f.owner, due: f.due, topic: f.topic, at_ms: f.at_ms, tracking }
    }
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
    /// The model's name for the conversation (a title the user gave comes first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: String,
    /// The people who took part, by name, as far as the conversation says (speakers aren't
    /// labelled, so someone never named isn't here).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<String>,
    #[serde(default)]
    pub topics: Vec<Topic>,
    /// The conversation's to-dos, once the notes were written from the whole transcript.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<ActionItem>,
    /// Written from the whole transcript after the conversation: the to-dos are `todos` (while
    /// notes are taken, and in older notes, they are each topic's actions).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    /// Updates merged so far.
    #[serde(default)]
    pub updates: u32,
}

const SYSTEM: &str = r#"You keep notes on a conversation (often a meeting) that a microphone is transcribing. The notes are grouped by topic. You get the summary so far, the topics so far (recent ones with their latest points) and the newest transcript lines. Reply with only a JSON object:
{"summary": "...", "participants": ["..."], "topics": [{"topic": "...", "at": "hh:mm:ss", "points": ["..."], "decisions": ["..."], "actions": [{"text": "...", "owner": "..."}], "questions": ["..."], "answered": ["..."]}]}
- summary: a few sentences on the whole conversation so far, not just the newest lines; keep what the summary so far says unless it changed.
- participants: the names of people taking part that the newest lines show and the notes don't have yet: someone the others speak to by name ("thanks, Sam") or who gives their name. Not people who are only talked about. Leave it out when there are none.
- topics: only what the newest lines add. To add to a topic that exists, use its exact name; a new name starts a new topic, with "at" set to the time of the line where it starts. Leave out topics the newest lines don't touch, and empty lists.
- points are short facts, proposals or arguments; decisions; actions (with an owner if someone took it on); questions raised and still open; answered lists open questions (their exact text) that the newest lines answer.
- Don't repeat what the notes already say. Don't invent names, numbers or decisions. Speech-to-text makes mistakes; read through them. Speakers aren't labelled."#;

/// Added to [`SYSTEM`] while the conversation has no title.
const ASK_TITLE: &str = "\n- title: also give \"title\", a short name (2–6 words) for what the conversation is about, e.g. \"Q3 launch planning\", once that's clear; leave it out until then.";

const FINAL_SYSTEM: &str = r#"You write the notes on a conversation (often a meeting) from its transcript, which a microphone and speech-to-text made. Each line starts with its time from the start, [hh:mm:ss]. Reply with only a JSON object:
{"title": "...", "summary": "...", "participants": ["..."], "topics": [{"topic": "...", "at": "hh:mm:ss", "points": ["..."], "decisions": ["..."], "questions": ["..."], "todos": [{"text": "...", "owner": "...", "at": "hh:mm:ss", "due": "YYYY-MM-DD", "due_said": "..."}]}]}
- title: a short name (2–6 words) for what the conversation was about, e.g. "Q3 launch planning".
- summary: 2–4 sentences: what the conversation was for and what came out of it.
- participants: the people who took part, each by the name the transcript has for them: someone the others speak to by name ("thanks, Sam"), who gives their name, or who is said to be there. Not people who are only talked about. Speakers aren't labelled, so list only those the transcript shows; leave it out when it shows none.
- topics: an outline of the conversation from its first line to its last, one topic for each stretch about one subject, in the order they happened. A new subject starts a new topic; a subject that comes back later is a new topic too ("Pricing, again"). Every stretch belongs to exactly one topic, and none is left out, the last minutes included. Small talk and logistics get a short topic of their own.
- topic: a specific name (2–6 words) for what that stretch was about, not a generic one like "Discussion" or "Next steps".
- at: the time of the topic's first line, copied exactly from the transcript.
- points: what was said in that stretch (facts, proposals, arguments, conclusions), as short sentences someone who missed it could follow.
- decisions: each thing the people agreed on or settled in that stretch ("we'll split the deck in two", "push it all today"); most conversations settle a few things, so look for them, but don't make them up. questions: questions raised there and left open.
- todos: the concrete tasks someone took on or was asked to do in that stretch ("I'll send it", "can you look at…"), each once. owner: the person's name, only if the transcript says who; speakers aren't labelled, so "I'll do it" alone has no owner. at: the time of the line where the task was taken on, copied exactly from the transcript. due: only if a day or date was said for that task, worked out from the conversation's date ("by Friday" is the Friday after it), with due_said, the words that said it, copied from the transcript ("today", "by Friday"); else leave both out.
- Leave out empty lists. Don't invent names, numbers, dates or decisions. Speech-to-text makes mistakes; read through them."#;

const RECONCILE_SYSTEM: &str = r#"A long conversation's notes were written in parts, each part without seeing the others. You get the parts' summaries and, in the order they came up, the decisions, to-dos and open questions the parts noted, each with an id. Write the whole conversation's title and summary, and say which items no longer stand now that the whole conversation is known. Reply with only a JSON object: {"title": "...", "summary": "...", "superseded": ["D2", "T5", "Q1"]}
- title: a short name (2–6 words) for what the conversation was about.
- summary: a few sentences on the whole conversation, not part by part, saying what was settled in the end.
- superseded: the ids of
  - a decision that a later decision reversed or replaced (the later one stays);
  - a decision or to-do that says the same as another one (the more complete one stays; if they're alike, the earlier);
  - a to-do that a later decision called off or made pointless;
  - an open question that a later decision or to-do answers.
- Of two items that say the same, exactly one is superseded, never both. An item is superseded only by what the list itself shows; when in doubt it stands. Leave "superseded" empty when everything stands."#;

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
            Value::Object(o) => ["text", "point", "decision", "question", "name"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        })
        .map(|s| clip(&s, MAX_ITEM))
        .filter(|s| !s.is_empty())
        .collect()
}

/// What a due date must be said in, if anything: the transcript (as [`key`]), padded with spaces so
/// a phrase matches whole words.
struct Said(Option<String>);

impl Said {
    fn of(transcript: &str) -> Said {
        Said(Some(format!(" {} ", key(transcript))))
    }

    /// Whether a due date `said` this way may stand: always for the live notes (they don't ask),
    /// and for the final notes only when the words are in the transcript.
    fn allows(&self, said: Option<&str>) -> bool {
        match (&self.0, said.map(key)) {
            (None, _) => true,
            (Some(text), Some(said)) => !said.is_empty() && text.contains(&format!(" {said} ")),
            (Some(_), None) => false,
        }
    }

    /// Whether a participant's `name` may stand: for the final notes, only a name the transcript
    /// has.
    fn names(&self, name: &str) -> bool {
        match &self.0 {
            None => true,
            Some(text) => text.contains(&format!(" {} ", key(name))),
        }
    }
}

/// The participants in a model's answer, each once.
fn participants(value: Option<&Value>, said: &Said) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in strings(value).into_iter().map(|name| clip(&name, MAX_NAME)) {
        let k = key(&name);
        if !k.is_empty() && said.names(&name) && names.len() < MAX_PARTICIPANTS && !names.iter().any(|n| key(n) == k) {
            names.push(name);
        }
    }
    names
}

fn actions(value: Option<&Value>, said: &Said) -> Vec<ActionItem> {
    let Some(Value::Array(items)) = value else { return Vec::new() };
    items
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(ActionItem { text: clip(s, MAX_ITEM), ..ActionItem::default() }),
            Value::Object(o) => {
                let text = ["text", "task", "action"].iter().find_map(|k| o.get(*k).and_then(Value::as_str))?;
                let field = |keys: &[&str]| keys.iter().find_map(|k| o.get(*k).and_then(Value::as_str));
                let owner = field(&["owner", "who", "assignee"]).map(|s| clip(s, 60)).filter(|s| !s.is_empty());
                let due = field(&["due", "due_date", "by"])
                    .and_then(LocalDate::parse)
                    .filter(|_| said.allows(field(&["due_said", "said"])));
                let topic = field(&["topic"]).map(|s| clip(s, MAX_TOPIC_NAME)).filter(|s| !s.is_empty());
                let at_ms = field(&["at", "time"]).and_then(parse_at);
                Some(ActionItem { text: clip(text, MAX_ITEM), owner, due, topic, at_ms, tracking: Tracking::Untracked })
            }
            _ => None,
        })
        .filter(|a| !a.text.is_empty())
        .collect()
}

/// `hh:mm:ss` or `mm:ss` to milliseconds.
pub fn parse_at(at: &str) -> Option<u64> {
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
    pub title: Option<String>,
    pub summary: Option<String>,
    /// People the new lines show taking part.
    pub participants: Vec<String>,
    pub topics: Vec<Topic>,
    /// Open questions the new lines answer (as the model quoted them).
    pub answered: Vec<String>,
}

impl Update {
    /// Reads the model's answer leniently: the first `{` to the last `}` (code fences and chatter
    /// around it don't matter), missing keys empty, items as strings or objects.
    pub fn parse(answer: &str) -> Result<Update, String> {
        Ok(Self::from_value(&object(answer)?, &Said(None)))
    }

    fn from_value(value: &Value, said: &Said) -> Update {
        let text = |key: &str, max: usize| value.get(key).and_then(Value::as_str).map(|s| clip(s, max)).filter(|s| !s.is_empty());
        let mut update = Update { title: text("title", MAX_TITLE), summary: text("summary", MAX_SUMMARY), ..Update::default() };
        update.participants = participants(value.get("participants").or_else(|| value.get("attendees")), said);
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
                    actions: actions(t.get("todos").or_else(|| t.get("actions")).or_else(|| t.get("action_items")), said),
                    questions: strings(t.get("questions")).into_iter().map(|text| Question { text, answered: false }).collect(),
                    touched: 0,
                });
            }
        }
        update.answered.extend(strings(value.get("answered")));
        update
    }
}

/// The JSON object in a model's answer: the first `{` to the last `}` (code fences and chatter
/// around it don't matter). An answer that stops before the object ends (a long one can) is read
/// with what's missing closed, so what it does have isn't lost.
fn object(answer: &str) -> Result<Value, String> {
    let Some(start) = answer.find('{') else { return Err("the answer has no JSON object".into()) };
    let repaired = || {
        let value: Value = serde_json::from_str(&closed(answer[start..].trim_end())?).ok()?;
        value.as_object().is_some_and(|o| !o.is_empty()).then_some(value)
    };
    match answer.rfind('}').filter(|&end| end > start) {
        Some(end) => serde_json::from_str(&answer[start..=end]).or_else(|e| repaired().ok_or(e)).map_err(|e| format!("not JSON: {e}")),
        None => repaired().ok_or_else(|| "the answer has no JSON object".into()),
    }
}

/// `text` (JSON cut off part-way) with its open string, arrays and objects closed, after
/// dropping a trailing `,` or `:` that has nothing after it; `None` when it isn't cut off.
fn closed(text: &str) -> Option<String> {
    let (mut open, mut in_string, mut escaped) = (Vec::new(), false, false);
    for c in text.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '{' | '[' if !in_string => open.push(if c == '{' { '}' } else { ']' }),
            '}' | ']' if !in_string => {
                if open.pop() != Some(c) {
                    return None;
                }
            }
            _ => {}
        }
    }
    if open.is_empty() && !in_string {
        return None;
    }
    let mut out = text.to_owned();
    if in_string {
        out.push('"');
    }
    let trimmed = out.trim_end().trim_end_matches([',', ':']).len();
    out.truncate(trimmed);
    out.extend(open.iter().rev());
    Some(out)
}

/// The notes on (part of) a whole transcript, as read from the model's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalNotes {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub participants: Vec<String>,
    pub topics: Vec<Topic>,
    pub todos: Vec<ActionItem>,
}

impl FinalNotes {
    /// As leniently as [`Update::parse`]; a topic's own to-dos become to-dos under it. A due date
    /// is kept only when it's a date and the words that said it (`due_said`) are in `transcript`,
    /// the part the notes are on, so a date the model made up is left out; a participant is kept
    /// only when the name is in `transcript`.
    pub fn parse(answer: &str, transcript: &str) -> Result<FinalNotes, String> {
        let value = object(answer)?;
        let said = Said::of(transcript);
        let update = Update::from_value(&value, &said);
        let mut todos = actions(value.get("todos").or_else(|| value.get("action_items")).or_else(|| value.get("actions")), &said);
        let mut topics = update.topics;
        for topic in &mut topics {
            for mut action in topic.actions.drain(..) {
                action.topic.get_or_insert_with(|| topic.title.clone());
                todos.push(action);
            }
        }
        Ok(FinalNotes { title: update.title, summary: update.summary, participants: update.participants, topics, todos })
    }
}

/// A decision, to-do or open question of notes written in parts, by its position in
/// [`Notes::decisions`], the notes' to-dos or [`Notes::open_questions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PartItem {
    Decision(usize),
    Todo(usize),
    Question(usize),
}

impl PartItem {
    /// As the model is shown it: `D1`, `T2`, `Q3` (from 1).
    fn id(self) -> String {
        match self {
            PartItem::Decision(i) => format!("D{}", i + 1),
            PartItem::Todo(i) => format!("T{}", i + 1),
            PartItem::Question(i) => format!("Q{}", i + 1),
        }
    }

    fn parse(id: &str) -> Option<PartItem> {
        let id = id.trim();
        let number: usize = id.get(1..)?.parse().ok()?;
        let index = number.checked_sub(1)?;
        match id.get(..1)? {
            "D" | "d" => Some(PartItem::Decision(index)),
            "T" | "t" => Some(PartItem::Todo(index)),
            "Q" | "q" => Some(PartItem::Question(index)),
            _ => None,
        }
    }
}

/// What the whole conversation makes of notes written in parts (see [`reconcile_messages`]): its
/// title and summary, and the items that no longer stand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub superseded: Vec<PartItem>,
}

impl Reconciled {
    /// As leniently as [`Update::parse`]; ids that aren't ids are passed over.
    pub fn parse(answer: &str) -> Result<Reconciled, String> {
        let value = object(answer)?;
        let update = Update::from_value(&value, &Said(None));
        let ids = value.get("superseded").or_else(|| value.get("remove")).and_then(Value::as_array);
        let mut superseded: Vec<PartItem> =
            ids.into_iter().flatten().filter_map(Value::as_str).filter_map(PartItem::parse).collect();
        superseded.sort_unstable();
        superseded.dedup();
        Ok(Reconciled { title: update.title, summary: update.summary, superseded })
    }
}

/// Bytes of a transcript to a token, on the careful side (a transcript's timestamps and names
/// take more tokens than plain prose does).
const BYTES_PER_TOKEN: usize = 3;
/// Tokens kept for the final-notes prompt around a transcript (the rules, names to spell, the
/// earlier parts' topics).
const PROMPT_TOKENS: usize = 2000;
/// The least transcript worth a request of its own.
const LEAST_PART_BYTES: usize = 2 * 1024;

/// The most transcript one final-notes request may carry so that it and the answer fit the
/// model's `context_window` (tokens); `None` when the model has no stated limit, so the transcript
/// goes whole. The answer is given `max_tokens` when the model has that set, else a quarter of the
/// window, and never more than half of it.
pub fn part_bytes(context_window: Option<u32>, max_tokens: Option<u32>) -> Option<usize> {
    let window = context_window? as usize;
    let answer = max_tokens.map_or(window / 4, |n| n as usize).min(window / 2);
    let transcript = window.saturating_sub(answer).saturating_sub(PROMPT_TOKENS);
    Some((transcript * BYTES_PER_TOKEN).max(LEAST_PART_BYTES))
}

/// A transcript in parts of at most `max` bytes (see [`part_bytes`]; `None`: whole), cut between
/// lines (a longer line on its own is cut where it must); blank parts are left out.
pub fn split_transcript(text: &str, max: Option<usize>) -> Vec<&str> {
    let Some(max) = max else { return if text.trim().is_empty() { Vec::new() } else { vec![text] } };
    // At least one character of any width fits, so every cut moves on.
    let max = max.max(4);
    let mut parts = Vec::new();
    let (mut start, mut pos) = (0, 0);
    for line in text.split_inclusive('\n') {
        let next = pos + line.len();
        if next - start > max && pos > start {
            parts.push(&text[start..pos]);
            start = pos;
        }
        while next - start > max {
            let mut cut = start + max;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            parts.push(&text[start..cut]);
            start = cut;
        }
        pos = next;
    }
    if pos > start {
        parts.push(&text[start..pos]);
    }
    parts.retain(|p| !p.trim().is_empty());
    parts
}

/// "Monday, 2026-11-02": a date the model can count days from.
fn day_words(date: LocalDate) -> String {
    format!("{}, {date}", WEEKDAYS[usize::from(date.weekday())])
}

/// The spelling rule for names and terms the corrections know.
fn vocabulary_rule(vocabulary: &[&str]) -> String {
    if vocabulary.is_empty() {
        return String::new();
    }
    format!("\n- Spell these names and terms this way (speech-to-text often gets them wrong): {}.", vocabulary.join(", "))
}

/// How long a transcript runs and how many topics that's worth (one every 3–6 minutes), so a long
/// conversation isn't squeezed into a few topics: "It runs from 00:00:00 to 00:40:18 (40 minutes),
/// so expect about 7–13 topics.", or nothing without times.
fn span_words(text: &str) -> String {
    let times: Vec<(&str, u64)> = text
        .lines()
        .filter_map(|line| {
            let at = line.strip_prefix('[')?.split(']').next()?;
            Some((at, parse_at(at)?))
        })
        .collect();
    let (Some(&(first, start)), Some(&(last, end))) = (times.first(), times.last()) else { return String::new() };
    let minutes = end.saturating_sub(start) / 60_000;
    let (fewest, most) = ((minutes / 6).max(1), (minutes / 3).max(2));
    format!("It runs from {first} to {last} ({minutes} minutes), so expect about {fewest}–{most} topics.\n")
}

/// The request for the notes on part `part` (from 1) of `parts` of a whole transcript, `text`,
/// of a conversation on `date`. `earlier_topics` are the topics the earlier parts found.
pub fn final_messages(
    text: &str,
    (part, parts): (usize, usize),
    earlier_topics: &[&str],
    date: Option<LocalDate>,
    vocabulary: &[&str],
) -> Vec<Message> {
    let system = format!("{FINAL_SYSTEM}{}", vocabulary_rule(vocabulary));
    let mut user = String::new();
    if let Some(date) = date {
        user.push_str(&format!("The conversation was on {}.\n", day_words(date)));
    }
    if parts > 1 {
        user.push_str(&format!(
            "The transcript is long, so it comes in parts; this is part {part} of {parts}. Write the notes on this part only.\n"
        ));
        if !earlier_topics.is_empty() {
            user.push_str(&format!(
                "Topics in the earlier parts: {}. If this part starts in the middle of the last one, give that topic the same name.\n",
                earlier_topics.join("; ")
            ));
        }
    }
    user.push_str(&span_words(text));
    user.push_str(&format!("\nTranscript:\n{text}"));
    vec![Message::new(Role::System, system), Message::new(Role::User, user)]
}

/// The request that sets the parts of `notes` (written from a transcript in parts, see
/// [`Notes::from_final`]) against each other: the parts' `summaries`, and every decision, to-do
/// and open question with its id, time and topic.
pub fn reconcile_messages(notes: &Notes, summaries: &[String], date: Option<LocalDate>) -> Vec<Message> {
    let mut user = String::new();
    if let Some(date) = date {
        user.push_str(&format!("The conversation was on {}.\n", day_words(date)));
    }
    for (i, summary) in summaries.iter().enumerate() {
        user.push_str(&format!("Part {}: {summary}\n", i + 1));
    }
    let titles: Vec<&str> = notes.topics.iter().map(|t| t.title.as_str()).collect();
    user.push_str(&format!("Topics: {}.\n", titles.join("; ")));
    let place = |at_ms: Option<u64>, topic: Option<&str>| match (at_ms, topic) {
        (Some(ms), Some(topic)) => format!("[{} · {topic}] ", timestamp(ms)),
        (Some(ms), None) => format!("[{}] ", timestamp(ms)),
        (None, Some(topic)) => format!("[{topic}] "),
        (None, None) => String::new(),
    };
    let mut section = |name: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            user.push_str(&format!("\n{name}:\n{}\n", lines.join("\n")));
        }
    };
    section(
        "Decisions",
        notes
            .decisions()
            .enumerate()
            .map(|(i, (t, d))| format!("{} {}{d}", PartItem::Decision(i).id(), place(t.at_ms, Some(&t.title))))
            .collect(),
    );
    section(
        "To-dos",
        notes
            .todos
            .iter()
            .enumerate()
            .map(|(i, a)| format!("{} {}{}", PartItem::Todo(i).id(), place(a.at_ms, a.topic.as_deref()), action_text(a)))
            .collect(),
    );
    section(
        "Open questions",
        notes
            .open_questions()
            .enumerate()
            .map(|(i, (t, q))| format!("{} {}{}", PartItem::Question(i).id(), place(t.at_ms, Some(&t.title)), q.text))
            .collect(),
    );
    vec![Message::new(Role::System, RECONCILE_SYSTEM.to_owned()), Message::new(Role::User, user)]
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
        if let Some(title) = update.title {
            self.title = Some(title);
        }
        if let Some(summary) = update.summary {
            self.summary = summary;
        }
        add(&mut self.participants, update.participants, |s| s.as_str());
        self.participants.truncate(MAX_PARTICIPANTS);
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
        if let Some(title) = self.title.as_mut() {
            fix(title);
        }
        self.participants.iter_mut().for_each(&mut fix);
        for a in &mut self.todos {
            fix(&mut a.text);
            a.owner.iter_mut().chain(a.topic.iter_mut()).for_each(&mut fix);
        }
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
        // Participants that now share a name are one.
        let mut names: Vec<String> = Vec::new();
        add(&mut names, std::mem::take(&mut self.participants), |s| s.as_str());
        self.participants = names;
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

    /// The to-dos, with the topic each came up under: the conversation's (written from the whole
    /// transcript) or, before that, each topic's actions. Their order is how they're picked.
    pub fn todo_items(&self) -> Vec<(Option<&str>, &ActionItem)> {
        if self.whole {
            self.todos.iter().map(|a| (a.topic.as_deref(), a)).collect()
        } else {
            self.actions().map(|(t, a)| (Some(t.title.as_str()), a)).collect()
        }
    }

    /// A to-do or a decision with what was noted and said around it; `transcript`: the
    /// session's transcript lines.
    pub fn context_of(&self, noted: Noted, transcript: impl IntoIterator<Item = String>) -> Option<Context> {
        let source = self.source(noted)?;
        Some(Context {
            text: source.text.to_owned(),
            owner: source.action.and_then(|a| a.owner.clone()),
            due: source.action.and_then(|a| a.due),
            topic: source.topic.map(|t| t.title.clone()).or_else(|| source.action.and_then(|a| a.topic.clone())),
            points: source.topic.map(|t| t.points.clone()).unwrap_or_default(),
            said: said_around(transcript, source.text, source.moment),
        })
    }

    /// Records whether the to-do at `index` (in [`todo_items`](Self::todo_items)) is on the
    /// user's list; whether that changed anything.
    pub fn set_tracking(&mut self, index: usize, tracking: Tracking) -> bool {
        let todo = if self.whole { self.todos.get_mut(index) } else { self.topics.iter_mut().flat_map(|t| t.actions.iter_mut()).nth(index) };
        todo.is_some_and(|a| std::mem::replace(&mut a.tracking, tracking) != tracking)
    }

    /// Where a to-do or a decision came from: its topic, and when it was said as far as the
    /// notes know. `None` when there's no such to-do or decision.
    pub fn source(&self, noted: Noted) -> Option<Source<'_>> {
        // A topic's stretch: from its start until the next topic starts.
        let stretch = |topic: Option<&Topic>| match topic.and_then(|t| t.at_ms) {
            Some(from) => Moment::Within { from, until: self.topics.iter().filter_map(|t| t.at_ms).filter(|&at| at > from).min() },
            None => Moment::Unknown,
        };
        match noted {
            Noted::Todo(index) => {
                let (name, action) = self.todo_items().into_iter().nth(index)?;
                let topic = name.map(key).and_then(|k| self.topics.iter().find(|t| key(&t.title) == k));
                let moment = action.at_ms.map_or_else(|| stretch(topic), Moment::At);
                Some(Source { text: &action.text, action: Some(action), topic, moment })
            }
            Noted::Decision(index) => {
                let (topic, decision) = self.decisions().nth(index)?;
                Some(Source { text: decision, action: None, topic: Some(topic), moment: stretch(Some(topic)) })
            }
        }
    }

    /// The notes written from a whole transcript, in `parts` (one, unless it was too long for
    /// the model): their topics merged by name (as updates are), their participants and to-dos
    /// once each, and the first part's title and summary (see [`reconcile`](Self::reconcile) for
    /// the whole conversation's).
    pub fn from_final(parts: Vec<FinalNotes>) -> Notes {
        let mut notes = Notes { whole: true, ..Notes::default() };
        let (mut title, mut summary) = (None, None);
        for part in parts {
            title = title.or(part.title);
            summary = summary.or(part.summary);
            notes.merge(Update { topics: part.topics, participants: part.participants, ..Update::default() });
            add(&mut notes.todos, part.todos, |a| a.text.as_str());
        }
        notes.title = title;
        notes.summary = summary.unwrap_or_default();
        // An outline: topics in the order they came up (ones without a time last), and the to-dos
        // in the order of their topics.
        notes.topics.sort_by_key(|t| t.at_ms.unwrap_or(u64::MAX));
        let place = |todo: &ActionItem| {
            let k = todo.topic.as_deref().map(key);
            notes.topics.iter().position(|t| Some(key(&t.title)) == k).unwrap_or(usize::MAX)
        };
        let mut todos = std::mem::take(&mut notes.todos);
        todos.sort_by_key(|todo| place(todo));
        notes.todos = todos;
        notes
    }

    /// Applies what the whole conversation makes of notes written in parts: its title and
    /// summary, superseded decisions and to-dos dropped, superseded questions marked answered
    /// (`reconciled` names them as [`reconcile_messages`] listed them, so nothing may change in
    /// between). How many items that settled; `None`, with nothing dropped, when the answer
    /// names more than half of them (a model that misread the task shouldn't empty the notes).
    pub fn reconcile(&mut self, reconciled: Reconciled) -> Option<usize> {
        if let Some(title) = reconciled.title {
            self.title = Some(title);
        }
        if let Some(summary) = reconciled.summary {
            self.summary = summary;
        }
        let decisions: Vec<(usize, usize)> =
            self.topics.iter().enumerate().flat_map(|(t, topic)| (0..topic.decisions.len()).map(move |d| (t, d))).collect();
        let questions: Vec<(usize, usize)> = self
            .topics
            .iter()
            .enumerate()
            .flat_map(|(t, topic)| topic.questions.iter().enumerate().filter(|(_, q)| !q.answered).map(move |(q, _)| (t, q)))
            .collect();
        let known = |item: &PartItem| match *item {
            PartItem::Decision(i) => i < decisions.len(),
            PartItem::Todo(i) => i < self.todos.len(),
            PartItem::Question(i) => i < questions.len(),
        };
        let superseded: Vec<PartItem> = reconciled.superseded.into_iter().filter(known).collect();
        if superseded.len() * 2 > decisions.len() + self.todos.len() + questions.len() {
            return None;
        }
        // From the last to the first, so the positions before a dropped one still hold.
        for item in superseded.iter().rev() {
            match *item {
                PartItem::Decision(i) => {
                    let (topic, decision) = decisions[i];
                    self.topics[topic].decisions.remove(decision);
                }
                PartItem::Todo(i) => {
                    self.todos.remove(i);
                }
                PartItem::Question(i) => {
                    let (topic, question) = questions[i];
                    self.topics[topic].questions[question].answered = true;
                }
            }
        }
        Some(superseded.len())
    }

    /// Gives these notes' to-dos the tracking `old` (the same conversation's notes, written
    /// before) has for them: a to-do with the same words, else one taken on at the same moment.
    /// Where each of `old`'s to-dos is now (positions in [`todo_items`](Self::todo_items)); `None`
    /// for one these notes don't have.
    pub fn carry_tracking(&mut self, old: &Notes) -> Vec<(usize, Option<usize>)> {
        let before = old.todo_items();
        let mut now: Vec<Option<usize>> = vec![None; before.len()];
        let mut taken = vec![false; self.todos.len()];
        let same_words = |a: &ActionItem, b: &ActionItem| key(&a.text) == key(&b.text);
        let same_moment = |a: &ActionItem, b: &ActionItem| a.at_ms.is_some() && a.at_ms == b.at_ms;
        for same in [&same_words as &dyn Fn(&ActionItem, &ActionItem) -> bool, &same_moment] {
            for (i, (_, was)) in before.iter().enumerate() {
                if now[i].is_some() {
                    continue;
                }
                if let Some(j) = (0..self.todos.len()).find(|&j| !taken[j] && same(was, &self.todos[j])) {
                    (now[i], taken[j]) = (Some(j), true);
                    self.todos[j].tracking = was.tracking;
                }
            }
        }
        now.into_iter().enumerate().collect()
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
            "participants": self.participants,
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
    /// `ask_title`: the conversation has no title yet (neither the user's nor the model's).
    pub fn update_messages(&self, new_lines: &[String], finished: bool, vocabulary: &[&str], ask_title: bool) -> Vec<Message> {
        let mut system = SYSTEM.to_owned();
        if ask_title {
            system.push_str(ASK_TITLE);
        }
        system.push_str(&vocabulary_rule(vocabulary));
        let mut user = format!("Notes so far:\n{}\n\nNewest transcript lines:\n{}", self.context(), new_lines.join("\n"));
        if finished {
            user.push_str("\n\nThe conversation has ended: also write the final summary of the whole conversation.");
        }
        vec![Message::new(Role::System, system), Message::new(Role::User, user)]
    }

    /// The notes as Markdown (`notes.md`): summary, participants, every decision, action and open question,
    /// then each topic in full.
    pub fn to_markdown(&self, title: &str, started: Option<&str>) -> String {
        let mut out = format!("# {title}\n\n");
        if let Some(started) = started {
            out.push_str(&format!("_{started}_\n\n"));
        }
        if !self.summary.is_empty() {
            out.push_str(&format!("## Summary\n\n{}\n\n", self.summary));
        }
        if !self.participants.is_empty() {
            out.push_str(&format!("## Participants\n\n{}\n\n", self.participants.join(", ")));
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
        section(
            &mut out,
            "Action items",
            self.todo_items()
                .into_iter()
                .map(|(_, a)| match a.tracking {
                    Tracking::Listed => format!("[x] {} _(on the To-do list)_", action_text(a)),
                    Tracking::Untracked | Tracking::Dismissed => format!("[ ] {}", action_text(a)),
                })
                .collect(),
        );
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
pub fn action_label(a: &ActionItem) -> String {
    match &a.owner {
        Some(owner) => format!("{} ({owner})", a.text),
        None => a.text.clone(),
    }
}

/// An action item with its owner and due date: `Send the deck (Sam, due Fri 2026-11-06)`.
pub fn action_text(a: &ActionItem) -> String {
    let due = a.due.map(|d| format!("due {} {d}", &WEEKDAYS[usize::from(d.weekday())][..3]));
    match (&a.owner, due) {
        (Some(owner), Some(due)) => format!("{} ({owner}, {due})", a.text),
        (Some(owner), None) => format!("{} ({owner})", a.text),
        (None, Some(due)) => format!("{} ({due})", a.text),
        (None, None) => a.text.clone(),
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
    /// "summary", "participant", "point", "decision", "action", "question" or "answered question".
    pub kind: &'static str,
    pub text: String,
    pub score: usize,
}

impl Notes {
    /// The summary sentences, participants and topic items that match, best first. A topic's name counts
    /// toward its items' matches (so "launch date" finds the points under "Launch").
    pub fn search(&self, query: &Query) -> Vec<NoteHit> {
        let mut hits = Vec::new();
        for sentence in self.summary.split_inclusive(['.', '!', '?']).map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(score) = query.matches(sentence) {
                hits.push(NoteHit { topic: None, kind: "summary", text: sentence.to_owned(), score });
            }
        }
        for name in &self.participants {
            if let Some(score) = query.matches(name) {
                hits.push(NoteHit { topic: None, kind: "participant", text: name.clone(), score });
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
        for a in self.todos.iter().filter(|_| self.whole) {
            let topic = a.topic.clone();
            let text = action_text(a);
            if let Some(score) = query.matches(&format!("{} {text}", topic.as_deref().unwrap_or(""))) {
                hits.push(NoteHit { topic, kind: "action", text, score });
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

/// A to-do (its position in [`Notes::todo_items`]) or a decision (in [`Notes::decisions`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Noted {
    Todo(usize),
    Decision(usize),
}

/// When in the conversation something noted was said (ms from the start).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    At(u64),
    /// Somewhere in its topic's stretch: from the topic's start until the next topic's.
    Within { from: u64, until: Option<u64> },
    /// The notes don't say.
    Unknown,
}

/// Where a to-do or a decision came from ([`Notes::source`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Source<'a> {
    pub text: &'a str,
    /// The to-do, when it is one.
    pub action: Option<&'a ActionItem>,
    pub topic: Option<&'a Topic>,
    pub moment: Moment,
}

/// What the notes and the transcript have on a to-do or a decision ([`Notes::context_of`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub text: String,
    /// A to-do's owner (as named in the conversation) and due date.
    pub owner: Option<String>,
    pub due: Option<LocalDate>,
    pub topic: Option<String>,
    /// What the notes say under its topic.
    pub points: Vec<String>,
    /// What was said around it; empty when the transcript doesn't tell.
    pub said: Vec<SaidLine>,
}

/// A transcript line shown as the context of something noted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaidLine {
    pub at_ms: u64,
    pub text: String,
    /// The line it was (most likely) said in.
    pub focus: bool,
}

/// How long before and after the moment the context runs.
const SAID_BEFORE_MS: u64 = 30_000;
const SAID_AFTER_MS: u64 = 45_000;
/// A line that started this long before the moment may still be the one it was said in.
const SAID_LINE_MS: u64 = 120_000;
const MAX_SAID: usize = 12;

/// The transcript lines around where `text` (a to-do, a decision) was said. With only a stretch
/// to go by, the line sharing the most words with it is taken as the one; when none shares
/// enough, the stretch's first lines are given, with none in focus.
pub fn said_around(transcript: impl IntoIterator<Item = String>, text: &str, moment: Moment) -> Vec<SaidLine> {
    let (from, until) = match moment {
        Moment::At(at) => (at.saturating_sub(SAID_LINE_MS), Some(at + SAID_AFTER_MS + 1)),
        Moment::Within { from, until } => (from, until.map(|u| u + SAID_AFTER_MS)),
        Moment::Unknown => return Vec::new(),
    };
    let lines: Vec<SaidLine> = transcript
        .into_iter()
        .filter_map(|line| {
            let (at, said) = line.strip_prefix('[')?.split_once(']')?;
            let at_ms = parse_at(at)?;
            (at_ms >= from && until.is_none_or(|u| at_ms < u)).then(|| SaidLine { at_ms, text: said.trim().to_owned(), focus: false })
        })
        .collect();
    let focus = match moment {
        Moment::At(at) => lines.iter().rposition(|l| l.at_ms <= at).or((!lines.is_empty()).then_some(0)),
        _ => Query::parse(text).and_then(|query| {
            let enough = query.terms.len().min(2);
            // The first of the best: `max_by_key` would give the last.
            let best = lines.iter().enumerate().filter(|(_, l)| until.is_none_or(|u| l.at_ms + SAID_AFTER_MS < u)).map(|(i, l)| (query.score(&l.text), i));
            best.fold(None, |best: Option<(usize, usize)>, (score, i)| if score >= enough && best.is_none_or(|(b, _)| score > b) { Some((score, i)) } else { best })
                .map(|(_, i)| i)
        }),
    };
    let Some(focus) = focus else {
        // Nothing to go by but the stretch: how it starts.
        let stretch_end = match moment {
            Moment::Within { until: Some(until), .. } => until,
            _ => u64::MAX,
        };
        return lines.into_iter().filter(|l| l.at_ms < stretch_end).take(MAX_SAID).collect();
    };
    let at = lines[focus].at_ms;
    let first = lines.iter().position(|l| l.at_ms + SAID_BEFORE_MS >= at).unwrap_or(focus).max(focus.saturating_sub(MAX_SAID / 3));
    lines
        .into_iter()
        .enumerate()
        .skip(first)
        .take_while(|(_, l)| l.at_ms <= at + SAID_AFTER_MS)
        .take(MAX_SAID)
        .map(|(i, l)| SaidLine { focus: i == focus, ..l })
        .collect()
}

/// A stretch of a transcript, as the assistant reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Excerpt {
    /// The lines of the stretch, as the transcript has them.
    pub lines: Vec<String>,
    /// How many lines the transcript has in all.
    pub total: usize,
    /// The time of the first line after the stretch (ms), when it stops short of the end.
    pub next_ms: Option<u64>,
    /// The time of the transcript's last line (ms).
    pub last_ms: Option<u64>,
}

/// The transcript's lines from `from_ms` on (from its start when `None`), as many as fit in
/// `max` bytes: at least one, and a line longer than that is cut.
pub fn excerpt(transcript: impl IntoIterator<Item = String>, from_ms: Option<u64>, max: usize) -> Excerpt {
    let mut out = Excerpt::default();
    let (mut started, mut full, mut bytes) = (from_ms.is_none(), false, 0);
    for line in transcript {
        out.total += 1;
        let at = line.strip_prefix('[').and_then(|l| l.split_once(']')).and_then(|(at, _)| parse_at(at));
        out.last_ms = at.or(out.last_ms);
        // A line without a time belongs with the one before it.
        started = started || at.is_some_and(|at| Some(at) >= from_ms);
        if !started || full {
            continue;
        }
        if !out.lines.is_empty() && bytes + line.len() > max {
            full = true;
            out.next_ms = at.or(out.last_ms);
            continue;
        }
        let line = if line.len() > max { clip(&line, max.max(1)) } else { line };
        bytes += line.len() + 1;
        out.lines.push(line);
    }
    out
}

/// `[hh:mm:ss] text` for a transcript line at `ms` into the capture.
pub fn transcript_line(ms: u64, text: &str) -> String {
    format!("[{}] {}", timestamp(ms), text.trim())
}

/// How a line that stands for untranscribed pieces starts.
const MISSED: &str = "(couldn't transcribe ";

/// The transcript line for `pieces` pieces, the first at `ms`, that couldn't be transcribed.
pub fn missed_line(ms: u64, pieces: usize) -> String {
    let what = if pieces == 1 { "this part)".to_owned() } else { format!("{pieces} parts from here on)") };
    transcript_line(ms, &format!("{MISSED}{what}"))
}

/// A transcript with the lines (`transcript_line`) of pieces transcribed later put where they
/// belong, and one line for the pieces still `missed` (where they start). Filling in the same
/// lines twice changes nothing.
pub fn fill_in(transcript: &str, recovered: &[String], missed: &[u64]) -> String {
    let at = |line: &str| line.split_once(' ').and_then(|(at, _)| parse_at(at));
    let new: Vec<Option<u64>> = recovered.iter().map(|l| at(l)).collect();
    let mut lines: Vec<(u64, String)> = Vec::new();
    let mut last = 0;
    for line in transcript.lines() {
        let when = at(line);
        let stands_for_missed = line.split_once(' ').is_some_and(|(_, text)| text.starts_with(MISSED));
        if stands_for_missed || (when.is_some() && new.contains(&when)) {
            continue;
        }
        last = when.unwrap_or(last);
        lines.push((last, line.to_owned()));
    }
    lines.extend(recovered.iter().map(|l| (at(l).unwrap_or(last), l.clone())));
    if let Some(first) = missed.iter().min() {
        lines.push((*first, missed_line(*first, missed.len())));
    }
    lines.sort_by_key(|(at, _)| *at);
    lines.into_iter().map(|(_, line)| line + "\n").collect()
}

/// Whether a transcript has anything that was said.
pub fn has_speech(transcript: &str) -> bool {
    transcript.lines().any(|l| l.split_once(' ').is_some_and(|(_, text)| !text.starts_with(MISSED)))
}

/// What one `notes_list` page holds at most, its first and last lines included: under the 4 KB
/// the assistant reads of a tool's answer, so the line saying how to go on is never cut off.
pub const LIST_PAGE_MAX: usize = 3584;
/// Room kept on a page for its first and last lines.
const LIST_FRAME: usize = 256;
/// One session's line at most (characters), so a page always lists several.
const LIST_ROW_MAX: usize = 320;

/// One page of the saved sessions, for `notes_list`: `rows` are the lines of the sessions from
/// position `offset` on, newest first, read only as far as the page needs (each may read a file);
/// `older` says whether sessions after the last of `rows` remain. As many rows as fit in
/// [`LIST_PAGE_MAX`], at least one; while older ones remain, it ends with the offset to ask for
/// next. No total: counting the sessions would mean looking at every one on the card.
pub fn list_page(offset: usize, rows: impl IntoIterator<Item = String>, older: bool) -> String {
    let mut shown = Vec::new();
    let mut bytes = 0;
    let mut cut = false;
    for row in rows {
        let row = clip(&row, LIST_ROW_MAX);
        if !shown.is_empty() && bytes + row.len() + 1 > LIST_PAGE_MAX - LIST_FRAME {
            cut = true;
            break;
        }
        bytes += row.len() + 1;
        shown.push(row);
    }
    if shown.is_empty() {
        return match offset {
            0 => "There are no saved notes on the memory card.".into(),
            _ => format!("There are no saved notes from offset {offset} on: that is past the oldest. Offset 0 lists the newest."),
        };
    }
    let end = offset + shown.len();
    let mut out = format!("Saved notes, newest first; these are {} to {end}:\n", offset + 1);
    for row in shown {
        out.push_str(&row);
        out.push('\n');
    }
    if cut || older {
        out.push_str(&format!("(there are older ones: call notes_list with offset {end} for the next page)"));
    } else {
        out.push_str("(that is the oldest)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_transcribed_later_go_where_they_belong() {
        let transcript = format!(
            "{}\n{}\n{}\n",
            transcript_line(5_000, "Hello."),
            missed_line(20_000, 1),
            transcript_line(40_000, "Bye."),
        );
        let recovered = [transcript_line(20_400, "The launch moves.")];
        let filled = fill_in(&transcript, &recovered, &[]);
        assert_eq!(filled, "[00:00:05] Hello.\n[00:00:20] The launch moves.\n[00:00:40] Bye.\n");
        assert_eq!(fill_in(&filled, &recovered, &[]), filled, "again, after a restart");
        let partly = fill_in(&transcript, &recovered, &[70_000, 60_000]);
        assert!(partly.ends_with("[00:01:00] (couldn't transcribe 2 parts from here on)\n"), "{partly}");
        assert!(has_speech(&partly));
        assert!(!has_speech(&fill_in("", &[], &[1_000])));
    }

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
        assert_eq!(t.actions[1], ActionItem { text: "send deck".into(), owner: Some("Sam".into()), ..ActionItem::default() });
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
        let messages = notes.update_messages(&["[00:00:05] hello".into()], true, &["Jessie", "Qwen"], false);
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
        assert_eq!(t.actions[0], ActionItem { text: "Post the ID for Jessie".into(), owner: Some("Jessie".into()), ..ActionItem::default() });
        assert_eq!(t.questions[0].text, "Will Jessie rerun it?");
        assert_eq!(notes.correct(&fixes), 0, "nothing left to fix");
    }

    #[test]
    fn final_notes_read_titles_and_todos() {
        let answer = r#"Sure: {"title": "Q3 launch planning", "summary": "Launch moved to the 19th.",
            "topics": [{"topic": "Launch date", "at": "00:00:10", "points": ["QA needs a week"],
                        "todos": [{"text": "Tell sales", "owner": "Ana"}]}],
            "todos": [{"text": "Send the deck", "owner": "Sam", "due": "2026-11-06", "due_said": "by Friday", "topic": "Launch date"},
                      {"text": "Book the room", "due": "Friday"}, "Order pizza"]}"#;
        let f = FinalNotes::parse(answer, "[00:00:10] Sam, the deck by friday.").unwrap();
        assert_eq!((f.title.as_deref(), f.summary.as_deref()), (Some("Q3 launch planning"), Some("Launch moved to the 19th.")));
        assert!(f.topics[0].actions.is_empty(), "a topic's to-dos become the notes' to-dos");
        let todos: Vec<String> = f.todos.iter().map(action_text).collect();
        assert_eq!(todos, vec!["Send the deck (Sam, due Fri 2026-11-06)", "Book the room", "Order pizza", "Tell sales (Ana)"]);
        assert_eq!(f.todos[3].topic.as_deref(), Some("Launch date"));
    }

    #[test]
    fn participants_are_the_names_the_transcript_has() {
        let answer = r#"{"summary": "s", "participants": ["Sam", {"name": "Ana Ruiz"}, "sam", "Priya", ""]}"#;
        let transcript = "[00:00:10] Thanks, Sam.\n[00:00:20] Ana Ruiz here. Samuel can't make it.";
        let first = FinalNotes::parse(answer, transcript).unwrap();
        assert_eq!(first.participants, vec!["Sam", "Ana Ruiz"], "once each; a name the transcript doesn't have is left out");
        let second = FinalNotes::parse(r#"{"participants": ["Ana Ruiz", "Desi"]}"#, "[00:20:00] Ana Ruiz, Desi, over to you.").unwrap();
        let mut notes = Notes::from_final(vec![first, second]);
        assert_eq!(notes.participants, vec!["Sam", "Ana Ruiz", "Desi"]);
        assert!(notes.to_markdown("t", None).contains("## Participants\n\nSam, Ana Ruiz, Desi\n\n"));
        let hits = notes.search(&Query::parse("Ruiz").unwrap());
        assert_eq!((hits[0].kind, hits[0].text.as_str()), ("participant", "Ana Ruiz"));
        let back: Notes = serde_json::from_str(&serde_json::to_string(&notes).unwrap()).unwrap();
        assert_eq!(back, notes);
        // The live notes collect them as they come, and the model is shown the ones it has.
        let mut live = Notes::default();
        live.merge(update(json!({ "participants": ["Sam"] })));
        live.merge(update(json!({ "participants": ["Sam", "Desi"] })));
        assert_eq!(live.participants, vec!["Sam", "Desi"]);
        assert_eq!(live.context()["participants"], json!(["Sam", "Desi"]));
        // A corrected name that's already there isn't listed twice.
        let fixes: Corrections = serde_json::from_value(json!([{ "heard": "Desi", "correct": "Sam" }])).unwrap();
        notes.correct(&fixes);
        assert_eq!(notes.participants, vec!["Sam", "Ana Ruiz"]);
    }

    #[test]
    fn a_transcript_is_read_a_stretch_at_a_time() {
        let transcript = || (0..10).map(|i| transcript_line(i * 60_000, &format!("line {i} of the talk")));
        let all = excerpt(transcript(), None, 10_000);
        assert_eq!((all.lines.len(), all.total, all.next_ms, all.last_ms), (10, 10, None, Some(540_000)));
        // From a time on (the line at or after it), stopping when it's full and saying where.
        let some = excerpt(transcript(), parse_at("02:30"), 70);
        assert_eq!(some.lines, vec!["[00:03:00] line 3 of the talk", "[00:04:00] line 4 of the talk"]);
        assert_eq!((some.total, some.next_ms), (10, Some(300_000)));
        // One line always comes, cut if it must be; past the end, none.
        let one = excerpt(transcript(), None, 12);
        assert_eq!((one.lines.len(), one.next_ms), (1, Some(60_000)));
        assert!(one.lines[0].chars().count() <= 12);
        let none = excerpt(transcript(), Some(3_600_000), 1000);
        assert!(none.lines.is_empty() && none.last_ms == Some(540_000));
    }

    #[test]
    fn due_dates_stand_only_when_the_transcript_says_them() {
        let answer = json!({ "topics": [{ "topic": "Deck", "todos": [
            { "text": "Said", "due": "2026-11-06", "due_said": "By Friday," },
            { "text": "Not said", "due": "2026-11-06", "due_said": "next week" },
            { "text": "No words", "due": "2026-11-06" },
            { "text": "Part of a word", "due": "2026-11-02", "due_said": "day" },
        ]}]});
        let f = FinalNotes::parse(&answer.to_string(), "[00:01:00] Sam sends the deck by friday. Today's agenda.").unwrap();
        let dues: Vec<(&str, Option<LocalDate>)> = f.todos.iter().map(|a| (a.text.as_str(), a.due)).collect();
        assert_eq!(dues, vec![("Said", LocalDate::parse("2026-11-06")), ("Not said", None), ("No words", None), ("Part of a word", None)]);
        // The live notes don't ask for the words.
        let update = Update::parse(r#"{"topics": [{"topic": "Deck", "actions": [{"text": "Send", "due": "2026-11-06"}]}]}"#).unwrap();
        assert_eq!(update.topics[0].actions[0].due, LocalDate::parse("2026-11-06"));
    }

    #[test]
    fn final_notes_are_an_outline_in_time_order() {
        let answer = json!({ "topics": [
            { "topic": "Code", "at": "00:13:57", "todos": ["Push the code"] },
            { "topic": "Gold set", "at": "00:09:29", "todos": ["Fix the grader"] },
            { "topic": "Untimed" },
            { "topic": "Opening", "at": "00:00:00" },
        ]});
        let notes = Notes::from_final(vec![FinalNotes::parse(&answer.to_string(), "").unwrap()]);
        let topics: Vec<&str> = notes.topics.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(topics, vec!["Opening", "Gold set", "Code", "Untimed"]);
        let todos: Vec<&str> = notes.todos.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(todos, vec!["Fix the grader", "Push the code"], "to-dos follow their topics");
    }

    #[test]
    fn an_answer_cut_off_keeps_what_it_has() {
        let cut = r#"{"title": "Launch", "topics": [{"topic": "Dates", "points": ["12th", "19"#;
        let f = FinalNotes::parse(cut, "").unwrap();
        assert_eq!((f.title.as_deref(), f.topics[0].points.clone()), (Some("Launch"), vec!["12th".to_owned(), "19".to_owned()]));
        let cut = r#"{"title": "Launch", "topics": [{"topic": "Dates", "points": ["12th"]}]"#;
        assert_eq!(FinalNotes::parse(cut, "").unwrap().topics.len(), 1);
        assert_eq!(closed(r#"{"a": [1,"#).as_deref(), Some(r#"{"a": [1]}"#));
        assert_eq!(closed(r#"{"a": "x\\"}"#), None, "not cut off");
        assert!(FinalNotes::parse(r#"{"a": ]"#, "").is_err());
    }

    #[test]
    fn the_final_prompt_says_how_long_the_conversation_ran() {
        let text = "[00:00:00] hi\n[00:20:30] middle\n[00:40:18] bye\n";
        assert_eq!(span_words(text), "It runs from 00:00:00 to 00:40:18 (40 minutes), so expect about 6–13 topics.\n");
        assert_eq!(span_words("[00:00:00] hi\n"), "It runs from 00:00:00 to 00:00:00 (0 minutes), so expect about 1–2 topics.\n");
        assert_eq!(span_words("no times"), "");
        let messages = final_messages(text, (1, 1), &[], None, &[]);
        let request = crate::chat::build_request("m", &messages, &[], &Default::default());
        assert!(request.contains("expect about 6–13 topics"));
    }

    #[test]
    fn transcripts_split_between_lines() {
        let text = "[00:00:01] one\n[00:00:02] two\n[00:00:03] three\n";
        assert_eq!(split_transcript(text, Some(1000)), vec![text]);
        assert_eq!(split_transcript(text, Some(32)), vec!["[00:00:01] one\n[00:00:02] two\n", "[00:00:03] three\n"]);
        let long = format!("{}\nshort\n", "é".repeat(10));
        let parts = split_transcript(&long, Some(7));
        assert!(parts.iter().all(|p| p.len() <= 7), "{parts:?}");
        assert_eq!(parts.concat(), long, "nothing lost, cut on character boundaries");
        assert!(split_transcript(" \n\n", Some(10)).is_empty());
    }

    #[test]
    fn notes_from_parts_merge_topics_and_todos() {
        let part = |answer: Value| FinalNotes::parse(&answer.to_string(), "").unwrap();
        let one = part(json!({ "title": "Launch", "summary": "Part one.", "topics": [{ "topic": "Dates", "points": ["12th"] }],
            "todos": [{ "text": "Send the deck", "owner": "Sam" }] }));
        let two = part(json!({ "summary": "Part two.", "topics": [{ "topic": "dates", "points": ["19th"] }, { "topic": "Budget" }],
            "todos": [{ "text": "send the deck" }, { "text": "Ask finance" }] }));
        let notes = Notes::from_final(vec![one.clone()]);
        assert_eq!((notes.title.as_deref(), notes.summary.as_str(), notes.whole), (Some("Launch"), "Part one.", true));
        let notes = Notes::from_final(vec![one, two]);
        assert_eq!((notes.title.as_deref(), notes.summary.as_str()), (Some("Launch"), "Part one."));
        assert_eq!(notes.topics.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), vec!["Dates", "Budget"]);
        assert_eq!(notes.topics[0].points, vec!["12th", "19th"]);
        assert_eq!(notes.todos.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(), vec!["Send the deck", "Ask finance"]);
    }

    #[test]
    fn todos_are_the_whole_notes_or_else_the_topics_actions() {
        let mut live = Notes::default();
        live.merge(update(json!({ "topics": [{ "topic": "Launch", "actions": [{ "text": "Tell sales", "owner": "Ana" }, "Book room"] }] })));
        let items: Vec<(Option<&str>, String)> = live.todo_items().into_iter().map(|(t, a)| (t, action_text(a))).collect();
        assert_eq!(items, vec![(Some("Launch"), "Tell sales (Ana)".into()), (Some("Launch"), "Book room".into())]);
        assert!(live.set_tracking(1, Tracking::Listed) && !live.set_tracking(1, Tracking::Listed) && !live.set_tracking(9, Tracking::Listed));
        assert_eq!(live.topics[0].actions.iter().map(|a| a.tracking).collect::<Vec<_>>(), vec![Tracking::Untracked, Tracking::Listed]);

        let mut whole = Notes::from_final(vec![FinalNotes::parse(r#"{"todos": [{"text": "Send the deck", "due": "2026-11-06", "due_said": "Friday"}, "Ask finance"]}"#, "by Friday").unwrap()]);
        whole.set_tracking(0, Tracking::Listed);
        whole.set_tracking(1, Tracking::Dismissed);
        let md = whole.to_markdown("Launch", None);
        assert!(md.contains("## Action items\n\n- [x] Send the deck (due Fri 2026-11-06) _(on the To-do list)_\n- [ ] Ask finance\n"), "{md}");
        let back: Notes = serde_json::from_str(&serde_json::to_string(&whole).unwrap()).unwrap();
        assert_eq!(back, whole);
        let old: Notes = serde_json::from_str(r#"{"summary": "s", "topics": [{"title": "t", "actions": [{"text": "a"}]}], "updates": 3}"#).unwrap();
        assert_eq!((old.whole, old.todo_items().len(), old.title), (false, 1, None));
        // Notes from before to-dos could be dismissed: "added" is on the list.
        let old: ActionItem = serde_json::from_str(r#"{"text": "a", "added": true}"#).unwrap();
        assert_eq!(old.tracking, Tracking::Listed);
        assert_eq!(whole.search(&Query::parse("finance").unwrap())[0].kind, "action");
    }

    #[test]
    fn what_was_noted_is_found_in_the_transcript() {
        let answer = json!({ "topics": [
            { "topic": "Launch date", "at": "00:01:00", "decisions": ["Launch on the 19th"],
              "todos": [{ "text": "Tell sales about the new date", "owner": "Ana", "at": "00:02:10" }, "Book the room"] },
            { "topic": "Budget", "at": "00:05:00", "decisions": ["Hire a contractor for the tests"] }
        ]});
        let notes = Notes::from_final(vec![FinalNotes::parse(&answer.to_string(), "").unwrap()]);
        let said = |ms: u64, text: &str| transcript_line(ms, text);
        let transcript = vec![
            said(30_000, "Morning everyone."),
            said(62_000, "So the twelfth was the plan."),
            said(95_000, "QA wants a week more, so let's launch on the 19th then."),
            said(125_000, "Ana, can you let sales know?"),
            said(140_000, "Sure, I will tell them today."),
            said(200_000, "And someone should book the big room for the dry run."),
            said(301_000, "On budget, we are over."),
            said(360_000, "A contractor could write the tests."),
        ];
        let around = |noted: Noted| {
            let source = notes.source(noted).unwrap();
            let lines = said_around(transcript.clone(), source.text, source.moment);
            (source.moment, lines.iter().map(|l| l.at_ms / 1000).collect::<Vec<_>>(), lines.iter().find(|l| l.focus).map(|l| l.at_ms / 1000))
        };
        // A to-do with its time: the line it was said in, and what was said around it.
        assert_eq!(around(Noted::Todo(0)), (Moment::At(130_000), vec![95, 125, 140], Some(125)));
        assert_eq!(notes.source(Noted::Todo(0)).unwrap().topic.map(|t| t.title.as_str()), Some("Launch date"));
        // Without one: the line of its topic's stretch that shares the most words with it.
        assert_eq!(around(Noted::Todo(1)), (Moment::Within { from: 60_000, until: Some(300_000) }, vec![200], Some(200)));
        assert_eq!(around(Noted::Decision(0)).2, Some(95));
        // The last topic runs to the end.
        assert_eq!(around(Noted::Decision(1)), (Moment::Within { from: 300_000, until: None }, vec![360], Some(360)));
        // Nothing in the stretch says it: how the stretch starts, with no line in focus.
        let source = notes.source(Noted::Decision(0)).unwrap();
        let lines = said_around(transcript.clone(), "Postpone everything", source.moment);
        assert_eq!((lines.len(), lines.iter().any(|l| l.focus), lines[0].at_ms), (5, false, 62_000));
        assert!(notes.source(Noted::Todo(2)).is_none() && notes.source(Noted::Decision(2)).is_none());
        let context = notes.context_of(Noted::Todo(0), transcript.clone()).unwrap();
        assert_eq!((context.owner.as_deref(), context.topic.as_deref(), context.said.len()), (Some("Ana"), Some("Launch date"), 3));
        assert!(notes.context_of(Noted::Todo(2), transcript.clone()).is_none());
        assert!(said_around(transcript, "x", Moment::Unknown).is_empty());
    }

    #[test]
    fn prompts_ask_for_a_title_and_give_the_date() {
        let notes = Notes::default();
        let system = |m: &[Message]| {
            let request: Value = serde_json::from_str(&crate::chat::build_request("m", m, &[], &Default::default())).unwrap();
            request["messages"][0]["content"].as_str().unwrap().to_owned()
        };
        assert!(system(&notes.update_messages(&[], false, &[], true)).contains("\"title\""));
        assert!(!system(&notes.update_messages(&[], false, &[], false)).contains("\"title\""));
        let mut titled = Notes::default();
        titled.merge(update(json!({ "title": "Budget review" })));
        assert_eq!(titled.title.as_deref(), Some("Budget review"));

        let date = LocalDate::parse("2026-11-02");
        let messages = final_messages("[00:00:01] hi", (2, 3), &["Dates", "Budget"], date, &["Jessie"]);
        let request = crate::chat::build_request("m", &messages, &[], &Default::default());
        assert!(request.contains("Monday, 2026-11-02") && request.contains("part 2 of 3") && request.contains("Dates; Budget"));
        assert!(request.contains("[00:00:01] hi") && request.contains("this way (speech-to-text often gets them wrong): Jessie."));
    }

    /// Notes from two parts that disagree: the date moved, a to-do was noted twice in other
    /// words, and a question was answered later.
    fn parts_that_disagree() -> Notes {
        let part = |answer: Value| FinalNotes::parse(&answer.to_string(), "").unwrap();
        let one = part(json!({ "title": "Launch", "summary": "Part one.", "topics": [{ "topic": "Dates", "at": "00:01:00",
            "decisions": ["Launch on the 12th"], "questions": ["Who tells sales?"],
            "todos": [{ "text": "Send the deck", "owner": "Sam", "at": "00:02:00" }, { "text": "Book the room", "at": "00:03:00" }] }] }));
        let two = part(json!({ "summary": "Part two.", "topics": [{ "topic": "Dates, again", "at": "00:50:00",
            "decisions": ["Launch on the 19th instead", "Ana tells sales"],
            "todos": [{ "text": "Sam sends the deck to everyone", "at": "00:51:00" }] }] }));
        Notes::from_final(vec![one, two])
    }

    #[test]
    fn parts_are_set_against_each_other() {
        let mut notes = parts_that_disagree();
        let request = crate::chat::build_request(
            "m",
            &reconcile_messages(&notes, &["One.".into(), "Two.".into()], LocalDate::parse("2026-11-02")),
            &[],
            &Default::default(),
        );
        for shown in [
            "Monday, 2026-11-02",
            "Part 1: One.",
            "Part 2: Two.",
            "D1 [00:01:00 · Dates] Launch on the 12th",
            "D3 [00:50:00 · Dates, again] Ana tells sales",
            "T1 [00:02:00 · Dates] Send the deck (Sam)",
            "T3 [00:51:00 · Dates, again] Sam sends the deck to everyone",
            "Q1 [00:01:00 · Dates] Who tells sales?",
        ] {
            assert!(request.contains(shown), "{shown} in {request}");
        }
        let answer = r#"Here: {"title": "Launch review", "summary": "It moved to the 19th.", "superseded": ["D1", "t3", "Q1", "Q1", "X9", "D40", 7]}"#;
        let reconciled = Reconciled::parse(answer).unwrap();
        assert_eq!(reconciled.superseded, vec![PartItem::Decision(0), PartItem::Decision(39), PartItem::Todo(2), PartItem::Question(0)]);
        assert_eq!(notes.reconcile(reconciled), Some(3), "an id the notes don't have is passed over");
        assert_eq!((notes.title.as_deref(), notes.summary.as_str()), (Some("Launch review"), "It moved to the 19th."));
        let decisions: Vec<&str> = notes.decisions().map(|(_, d)| d.as_str()).collect();
        assert_eq!(decisions, vec!["Launch on the 19th instead", "Ana tells sales"]);
        assert_eq!(notes.todos.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(), vec!["Send the deck", "Book the room"]);
        assert_eq!(notes.open_questions().count(), 0);
        assert!(notes.topics[0].questions[0].answered, "an answered question is kept, marked");
    }

    #[test]
    fn an_answer_that_drops_most_of_the_notes_drops_nothing() {
        let mut notes = parts_that_disagree();
        let before = notes.clone();
        let all = Reconciled::parse(r#"{"summary": "s", "superseded": ["D1", "D2", "D3", "T1", "T2", "T3", "Q1"]}"#).unwrap();
        assert_eq!(notes.reconcile(all), None);
        assert_eq!((notes.topics.clone(), notes.todos.clone()), (before.topics, before.todos));
        assert_eq!(notes.summary, "s", "its summary still stands");
        assert_eq!(notes.reconcile(Reconciled::default()), Some(0));
    }

    #[test]
    fn rewritten_notes_keep_what_was_tracked() {
        let mut old = parts_that_disagree();
        old.set_tracking(0, Tracking::Listed);
        old.set_tracking(1, Tracking::Dismissed);
        old.set_tracking(2, Tracking::Listed);
        let part = |answer: Value| FinalNotes::parse(&answer.to_string(), "").unwrap();
        // Written again: one to-do reworded (same moment), one the same, one gone, one new.
        let mut new = Notes::from_final(vec![part(json!({ "topics": [{ "topic": "Dates", "at": "00:01:00", "todos": [
            { "text": "Find a room" }, { "text": "book the room!" }, { "text": "Sam to send the deck", "at": "00:02:00" }] }] }))]);
        assert_eq!(new.carry_tracking(&old), vec![(0, Some(2)), (1, Some(1)), (2, None)]);
        let tracking: Vec<Tracking> = new.todos.iter().map(|a| a.tracking).collect();
        assert_eq!(tracking, vec![Tracking::Untracked, Tracking::Dismissed, Tracking::Listed]);
    }

    fn rows(n: usize, width: usize) -> Vec<String> {
        (0..n).map(|i| format!("- id s{i}: \"{}\"", "x".repeat(width))).collect()
    }

    /// Every page of `all`, asked for as the footers say, and the rows they list. Each call is
    /// given what the pager would: the rows from the offset on, and whether more follow those.
    fn every_page(all: &[String]) -> (Vec<String>, Vec<String>) {
        let (mut pages, mut listed, mut offset) = (Vec::new(), Vec::new(), 0);
        loop {
            let page = list_page(offset, all[offset..].iter().cloned(), false);
            listed.extend(page.lines().filter(|l| l.starts_with("- ")).map(str::to_owned));
            let next = page.rsplit_once("with offset ").and_then(|(_, rest)| rest.split(' ').next()?.parse().ok());
            pages.push(page);
            match next {
                Some(next) => {
                    assert!(next > offset, "each page moves on");
                    offset = next;
                }
                None => return (pages, listed),
            }
        }
    }

    #[test]
    fn the_list_pages_through_every_session() {
        let all = rows(57, 200);
        let (pages, listed) = every_page(&all);
        assert!(pages.len() > 1);
        assert_eq!(listed, all, "every session once, in order");
        for page in &pages {
            assert!(page.len() <= LIST_PAGE_MAX, "{} bytes", page.len());
        }
        assert!(pages[0].starts_with("Saved notes, newest first; these are 1 to "));
        assert!(pages[0].contains("there are older ones: call notes_list with offset "));
        assert!(pages.last().unwrap().ends_with("(that is the oldest)"));
    }

    #[test]
    fn a_page_fits_whatever_the_rows() {
        // Rows far longer than a page are cut short, so several still fit.
        let all = rows(5, 10_000);
        let (pages, listed) = every_page(&all);
        assert_eq!(pages.len(), 1);
        assert_eq!(listed.len(), 5);
        assert!(listed.iter().all(|row| row.ends_with('…')));
        assert!(pages.iter().all(|p| p.len() <= LIST_PAGE_MAX));
        // Multi-byte text counts in bytes.
        let wide: Vec<String> = (0..40).map(|i| format!("- id s{i}: \"{}\"", "会议".repeat(200))).collect();
        let (pages, listed) = every_page(&wide);
        assert_eq!(listed.len(), 40);
        assert!(pages.iter().all(|p| p.len() <= LIST_PAGE_MAX));
    }

    #[test]
    fn a_short_list_is_one_page() {
        let all = rows(3, 20);
        let page = list_page(0, all.iter().cloned(), false);
        assert_eq!(page.lines().count(), 5);
        assert!(page.starts_with("Saved notes, newest first; these are 1 to 3:\n"));
        assert!(page.ends_with("(that is the oldest)"));
        assert_eq!(list_page(0, [], false), "There are no saved notes on the memory card.");
        assert!(list_page(3, [], false).contains("past the oldest"));
        assert!(list_page(1, all[1..].iter().cloned(), false).contains("these are 2 to 3:"));
        // Older ones the pager knows of beyond these rows.
        let page = list_page(0, all.iter().cloned(), true);
        assert!(page.ends_with("(there are older ones: call notes_list with offset 3 for the next page)"));
    }

    #[test]
    fn a_transcript_is_cut_only_to_fit_the_models_context() {
        assert_eq!(part_bytes(None, Some(4096)), None, "no stated limit: whole");
        // 32k tokens, a quarter for the answer, 2000 for the prompt: 22,576 tokens of transcript.
        assert_eq!(part_bytes(Some(32_768), None), Some(22_576 * 3));
        assert_eq!(part_bytes(Some(32_768), Some(4096)), Some((32_768 - 4096 - 2000) * 3));
        assert_eq!(part_bytes(Some(8192), Some(100_000)), Some((8192 - 4096 - 2000) * 3), "the answer gets half at most");
        assert_eq!(part_bytes(Some(2048), None), Some(2048), "never parts too small to note");
        let text = "[00:00:01] one\n[00:00:02] two\n";
        assert_eq!(split_transcript(text, None), vec![text]);
        assert!(split_transcript(" \n", None).is_empty());
    }
}
