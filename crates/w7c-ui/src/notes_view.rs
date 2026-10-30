//! The notes screen's contents: the list on the left (an overview, then each topic) and the lines
//! of the section picked.

use voice_core::display_text::sanitize;
use voice_core::notes::{Notes, Topic, action_text, timestamp};

use crate::events::NoteSessionRow;
use crate::{NoteLine, NoteSection, NoteSession};

const HEADING: i32 = 0;
const PARAGRAPH: i32 = 1;
const POINT: i32 = 2;
const DECISION: i32 = 3;
const ACTION: i32 = 4;
const QUESTION: i32 = 5;
const ANSWERED: i32 = 6;

fn line(kind: i32, text: &str, detail: &str) -> NoteLine {
    NoteLine { kind, text: sanitize(text, false).as_ref().into(), detail: sanitize(detail, false).as_ref().into() }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn topic_detail(t: &Topic) -> String {
    let mut parts = Vec::new();
    if let Some(ms) = t.at_ms {
        parts.push(timestamp(ms));
    }
    parts.push(plural(t.points.len(), "point", "points"));
    if !t.decisions.is_empty() {
        parts.push(plural(t.decisions.len(), "decision", "decisions"));
    }
    if !t.actions.is_empty() {
        parts.push(plural(t.actions.len(), "to do", "to do"));
    }
    parts.join(" · ")
}

/// The title of section `index` (0 is the overview).
pub fn section_title(notes: &Notes, index: i32) -> Option<String> {
    usize::try_from(index - 1).ok().and_then(|i| notes.topics.get(i)).map(|t| t.title.clone())
}

/// The sections, the selected one's index and its lines. `section` is the topic shown (`None`:
/// the overview); a topic that no longer exists falls back to the overview.
pub fn render(notes: &Notes, section: &mut Option<String>) -> (Vec<NoteSection>, i32, Vec<NoteLine>) {
    let mut sections = vec![NoteSection {
        title: "Overview".into(),
        detail: format!(
            "{} · {}",
            plural(notes.topics.len(), "topic", "topics"),
            plural(notes.decisions().count(), "decision", "decisions")
        )
        .into(),
    }];
    sections.extend(notes.topics.iter().map(|t| NoteSection {
        title: sanitize(&t.title, false).as_ref().into(),
        detail: topic_detail(t).into(),
    }));
    let topic = section.as_ref().and_then(|title| notes.topics.iter().position(|t| &t.title == title));
    if topic.is_none() {
        *section = None;
    }
    let lines = match topic {
        None => overview(notes),
        Some(i) => topic_lines(&notes.topics[i]),
    };
    (sections, topic.map_or(0, |i| i as i32 + 1), lines)
}

fn overview(notes: &Notes) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if !notes.summary.is_empty() {
        lines.push(line(HEADING, "Summary", ""));
        lines.push(line(PARAGRAPH, &notes.summary, ""));
    }
    let decisions: Vec<_> = notes.decisions().collect();
    if !decisions.is_empty() {
        lines.push(line(HEADING, "Decisions", ""));
        lines.extend(decisions.into_iter().map(|(t, d)| line(DECISION, d, &t.title)));
    }
    let actions: Vec<_> = notes.actions().collect();
    if !actions.is_empty() {
        lines.push(line(HEADING, "To do", ""));
        lines.extend(actions.into_iter().map(|(t, a)| line(ACTION, &action_text(a), &t.title)));
    }
    let questions: Vec<_> = notes.open_questions().collect();
    if !questions.is_empty() {
        lines.push(line(HEADING, "Open questions", ""));
        lines.extend(questions.into_iter().map(|(t, q)| line(QUESTION, &q.text, &t.title)));
    }
    lines
}

fn topic_lines(t: &Topic) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if let Some(ms) = t.at_ms {
        lines.push(line(HEADING, &format!("From {}", timestamp(ms)), ""));
    }
    lines.extend(t.points.iter().map(|p| line(POINT, p, "")));
    lines.extend(t.decisions.iter().map(|d| line(DECISION, d, "")));
    lines.extend(t.actions.iter().map(|a| line(ACTION, &action_text(a), "")));
    lines.extend(t.questions.iter().map(|q| line(if q.answered { ANSWERED } else { QUESTION }, &q.text, "")));
    lines
}

pub fn session_rows(rows: Vec<NoteSessionRow>) -> Vec<NoteSession> {
    rows.into_iter()
        .map(|r| NoteSession {
            id: r.id.into(),
            title: sanitize(&r.title, false).as_ref().into(),
            detail: sanitize(&r.detail, false).as_ref().into(),
        })
        .collect()
}
