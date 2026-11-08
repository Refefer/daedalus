//! The notes screen's contents: on the left, tabs (the summary, every to-do, every decision) over
//! the outline (each topic in order); on the right, the lines of the page picked.

use std::collections::BTreeSet;

use voice_core::display_text::sanitize;
use voice_core::notes::{ActionItem, Notes, Topic, timestamp};
use voice_core::reminders::LocalDate;

use crate::events::{NoteSessionRow, NotesState};
use crate::{NoteLine, NoteSection, NoteSession};

const HEADING: i32 = 0;
const PARAGRAPH: i32 = 1;
const POINT: i32 = 2;
const DECISION: i32 = 3;
const ACTION: i32 = 4;
const QUESTION: i32 = 5;
const ANSWERED: i32 = 6;
const HINT: i32 = 7;

/// A page of the notes screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NotesPage {
    /// The summary and the open questions.
    #[default]
    Summary,
    /// Every to-do, across topics (picked here or on their topic's page).
    Todos,
    /// Every decision, across topics.
    Decisions,
    /// One topic of the outline, by title (kept as notes grow).
    Topic(String),
}

fn line(kind: i32, text: &str, detail: &str) -> NoteLine {
    NoteLine {
        kind,
        text: sanitize(text, false).as_ref().into(),
        detail: sanitize(detail, false).as_ref().into(),
        todo: -1,
        selected: false,
        added: false,
    }
}

/// The notes' to-dos with their positions in `todo_items` (what picking refers to).
fn todos(notes: &Notes) -> Vec<(usize, Option<&str>, &ActionItem)> {
    notes.todo_items().into_iter().enumerate().map(|(i, (topic, a))| (i, topic, a)).collect()
}

fn in_topic(topic: Option<&str>, t: &Topic) -> bool {
    topic.is_some_and(|name| name.eq_ignore_ascii_case(&t.title))
}

/// A to-do at `index` in `todo_items`: its text, and below it whether it's on the To-do list
/// already, who, when, and (`topic`, where every to-do is listed) the topic.
fn todo_line(index: usize, topic: Option<&str>, a: &ActionItem, picked: &BTreeSet<usize>, today: Option<LocalDate>) -> NoteLine {
    let mut detail: Vec<String> = Vec::new();
    if a.added {
        detail.push("On your To-do list".into());
    }
    detail.extend(a.owner.clone());
    detail.extend(a.due.map(|due| match today {
        Some(today) => format!("due {}", due.describe(today)),
        None => format!("due {due}"),
    }));
    detail.extend(topic.map(str::to_owned));
    NoteLine { todo: index as i32, selected: picked.contains(&index), added: a.added, ..line(ACTION, &a.text, &detail.join(" · ")) }
}

/// The tabs over the outline: Summary, To-dos, Decisions.
pub const TABS: usize = 3;

/// The notes screen's contents (see [`render`]).
pub struct Rendered {
    /// The tabs (always [`TABS`]; one with nothing in it is disabled) and the outline's topics.
    pub tabs: Vec<NoteSection>,
    pub topics: Vec<NoteSection>,
    /// The page each tab, then each topic, opens; `selected` is the one shown.
    pub pages: Vec<NotesPage>,
    pub selected: i32,
    pub lines: Vec<NoteLine>,
    /// To-dos that can be added to the To-do list (final notes only).
    pub pickable: usize,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn section(title: &str, detail: String, enabled: bool) -> NoteSection {
    NoteSection { title: sanitize(title, false).as_ref().into(), detail: detail.into(), enabled }
}

/// When a topic starts, short: "09:29", or "1:02:03" past the first hour.
fn short_time(ms: u64) -> String {
    let s = ms / 1000;
    match s / 3600 {
        0 => format!("{:02}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// The tabs and outline on the left, the page shown and its lines. A page that no longer exists
/// (a topic gone, no to-dos or decisions left) falls back to the summary. The final notes' to-dos
/// (`state` done) can be picked; `picked` are those picked.
pub fn render(notes: &Notes, page: &mut NotesPage, state: NotesState, picked: &BTreeSet<usize>, today: Option<LocalDate>) -> Rendered {
    let todos = todos(notes);
    let decisions = notes.decisions().count();
    let pickable = if state == NotesState::Done { todos.iter().filter(|(_, _, a)| !a.added).count() } else { 0 };
    let tabs = vec![
        section("Summary", plural(notes.topics.len(), "topic", "topics"), true),
        section("To-dos", todos.len().to_string(), !todos.is_empty()),
        section("Decisions", decisions.to_string(), decisions > 0),
    ];
    let mut pages = vec![NotesPage::Summary, NotesPage::Todos, NotesPage::Decisions];
    let topics = notes.topics.iter().map(|t| section(&t.title, t.at_ms.map(short_time).unwrap_or_default(), true)).collect();
    pages.extend(notes.topics.iter().map(|t| NotesPage::Topic(t.title.clone())));
    let open = |p: &NotesPage| pages.iter().position(|q| q == p).filter(|&i| i >= TABS || tabs[i].enabled);
    if open(page).is_none() {
        *page = NotesPage::Summary;
    }
    let selected = open(page).unwrap_or(0) as i32;
    let lines = match &*page {
        NotesPage::Summary => summary(notes),
        NotesPage::Todos => {
            let mut lines = Vec::new();
            if pickable > 0 {
                lines.push(line(HINT, "Tap the to-dos you want on your To-do list, then tap Add. Due dates come along, with a reminder that morning.", ""));
            }
            lines.extend(todos.iter().map(|&(i, topic, a)| todo_line(i, topic, a, picked, today)));
            lines
        }
        NotesPage::Decisions => notes.decisions().map(|(t, d)| line(DECISION, d, &t.title)).collect(),
        NotesPage::Topic(title) => {
            let t = notes.topics.iter().find(|t| &t.title == title).expect("checked above");
            topic_lines(t, &todos, picked, today)
        }
    };
    Rendered { tabs, topics, pages, selected, lines, pickable }
}

fn summary(notes: &Notes) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if !notes.summary.is_empty() {
        lines.push(line(PARAGRAPH, &notes.summary, ""));
    }
    let questions: Vec<_> = notes.open_questions().collect();
    if !questions.is_empty() {
        lines.push(line(HEADING, "Open questions", ""));
        lines.extend(questions.into_iter().map(|(t, q)| line(QUESTION, &q.text, &t.title)));
    }
    lines
}

/// A topic's page: what was said, then its decisions, to-dos (pickable as on the To-dos page)
/// and questions.
fn topic_lines(t: &Topic, todos: &[(usize, Option<&str>, &ActionItem)], picked: &BTreeSet<usize>, today: Option<LocalDate>) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if let Some(ms) = t.at_ms {
        lines.push(line(HEADING, &format!("From {}", timestamp(ms)), ""));
    }
    lines.extend(t.points.iter().map(|p| line(POINT, p, "")));
    lines.extend(t.decisions.iter().map(|d| line(DECISION, d, "")));
    lines.extend(todos.iter().filter(|(_, topic, _)| in_topic(*topic, t)).map(|&(i, _, a)| todo_line(i, None, a, picked, today)));
    lines.extend(t.questions.iter().map(|q| line(if q.answered { ANSWERED } else { QUESTION }, &q.text, "")));
    lines
}

pub fn session_rows(rows: Vec<NoteSessionRow>) -> Vec<NoteSession> {
    rows.into_iter()
        .map(|r| NoteSession {
            id: r.id.into(),
            title: sanitize(&r.title, false).as_ref().into(),
            detail: sanitize(&r.detail, false).as_ref().into(),
            active: r.active,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use voice_core::notes::FinalNotes;

    fn final_notes() -> Notes {
        let answer = r#"{"title": "Launch", "summary": "s", "topics": [
            {"topic": "Dates", "at": "00:01:00", "decisions": ["Ship on the 19th"],
             "todos": [{"text": "Send the deck", "owner": "Sam", "due": "2026-11-06", "due_said": "by Friday"}]},
            {"topic": "Room", "at": "00:05:00", "todos": ["Book the room"]}]}"#;
        let mut notes = Notes::from_final(vec![FinalNotes::parse(answer, "[00:01:00] Sam sends it by Friday").unwrap()], None);
        notes.mark_added(&[1]);
        notes
    }

    fn titles(sections: &[NoteSection]) -> Vec<(&str, &str)> {
        sections.iter().map(|s| (s.title.as_str(), s.detail.as_str())).collect()
    }

    #[test]
    fn to_dos_and_decisions_have_their_own_tabs_beside_the_outline() {
        let notes = final_notes();
        let today = LocalDate::parse("2026-11-02");
        let mut page = NotesPage::Summary;
        let r = render(&notes, &mut page, NotesState::Done, &BTreeSet::new(), today);
        assert_eq!(titles(&r.tabs), [("Summary", "2 topics"), ("To-dos", "2"), ("Decisions", "1")]);
        assert_eq!(titles(&r.topics), [("Dates", "01:00"), ("Room", "05:00")]);
        assert_eq!(r.pages[TABS + 1], NotesPage::Topic("Room".into()), "the topics' pages follow the tabs'");

        let mut page = NotesPage::Decisions;
        let r = render(&notes, &mut page, NotesState::Done, &BTreeSet::new(), today);
        assert_eq!((r.selected, r.lines[0].text.as_str(), r.lines[0].detail.as_str()), (2, "Ship on the 19th", "Dates"));
    }

    #[test]
    fn topics_start_at_short_times_and_empty_tabs_are_disabled() {
        assert_eq!((short_time(27_000), short_time(3_723_000)), ("00:27".into(), "1:02:03".into()));
        let mut notes = final_notes();
        notes.topics.iter_mut().for_each(|t| t.decisions.clear());
        let mut page = NotesPage::Decisions;
        let r = render(&notes, &mut page, NotesState::Done, &BTreeSet::new(), None);
        assert!(!r.tabs[2].enabled && r.tabs[1].enabled);
        assert_eq!((page, r.selected), (NotesPage::Summary, 0), "an empty tab's page isn't shown");
    }

    #[test]
    fn final_todos_can_be_picked_on_their_page_or_their_topics() {
        let notes = final_notes();
        let today = LocalDate::parse("2026-11-02");
        let picked = BTreeSet::from([0]);
        let mut page = NotesPage::Todos;
        let r = render(&notes, &mut page, NotesState::Done, &picked, today);
        assert_eq!(r.pickable, 1, "the added one can't be picked again");
        assert_eq!(r.lines[0].kind, HINT);
        let todos: Vec<&NoteLine> = r.lines.iter().filter(|l| l.todo >= 0).collect();
        assert_eq!((todos[0].text.as_str(), todos[0].detail.as_str()), ("Send the deck", "Sam · due Fri Nov 6 · Dates"));
        assert!(todos[0].selected && !todos[0].added);
        assert_eq!((todos[1].detail.as_str(), todos[1].added), ("On your To-do list · Room", true));

        // The same to-do on its topic's page: the same position, so picking it there is the same.
        let mut page = NotesPage::Topic("Dates".into());
        let r = render(&notes, &mut page, NotesState::Done, &picked, today);
        let todo = r.lines.iter().find(|l| l.todo >= 0).unwrap();
        assert_eq!((todo.todo, todo.selected, todo.detail.as_str()), (0, true, "Sam · due Fri Nov 6"));

        // Nothing to pick while notes are being taken or finished.
        let mut page = NotesPage::Todos;
        let r = render(&notes, &mut page, NotesState::Finishing, &picked, today);
        assert_eq!(r.pickable, 0);
        assert!(r.lines.iter().all(|l| l.kind != HINT));
    }

    #[test]
    fn a_page_that_is_gone_falls_back_to_the_summary() {
        let mut page = NotesPage::Topic("Gone".into());
        let r = render(&final_notes(), &mut page, NotesState::Done, &BTreeSet::new(), None);
        assert_eq!((page, r.selected), (NotesPage::Summary, 0));
        let mut page = NotesPage::Todos;
        render(&Notes::default(), &mut page, NotesState::Taking, &BTreeSet::new(), None);
        assert_eq!(page, NotesPage::Summary);
    }
}
