//! The notes screen's contents: on the left, tabs (the summary, every to-do, every decision) over
//! the outline (each topic in order); on the right, the lines of the page picked.

use voice_core::display_text::sanitize;
use voice_core::notes::{ActionItem, Notes, Topic, Tracking, timestamp};
use voice_core::reminders::LocalDate;

use crate::events::{NoteContext, NoteSessionRow, NotesState, SessionPage};
use crate::{ContextLine, NoteLine, NoteSection, NoteSession};

const HEADING: i32 = 0;
const PARAGRAPH: i32 = 1;
const POINT: i32 = 2;
const DECISION: i32 = 3;
const ACTION: i32 = 4;
const QUESTION: i32 = 5;
const ANSWERED: i32 = 6;
const HINT: i32 = 7;

/// Where "All notes" is, paging back from the newest: the start of each page on the way (the
/// newest page starts at `None`; each older one after the last session of the page before), and
/// where the page after the one shown starts, if there is one. Each request returns the start to
/// ask the card for (`older_than`), or `None` when there is nothing to ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPages {
    starts: Vec<Option<String>>,
    older: Option<String>,
}

impl Default for SessionPages {
    fn default() -> Self {
        SessionPages { starts: vec![None], older: None }
    }
}

impl SessionPages {
    /// Back to the newest page.
    pub fn first(&mut self) -> Option<String> {
        *self = SessionPages::default();
        None
    }

    /// The page shown, again (a session deleted, or a title changed).
    pub fn current(&self) -> Option<String> {
        self.starts.last().cloned().flatten()
    }

    /// The next older page, if the page shown said there is one. Taken once: a second tap before
    /// it arrives asks nothing.
    pub fn older(&mut self) -> Option<Option<String>> {
        let start = self.older.take()?;
        self.starts.push(Some(start.clone()));
        Some(Some(start))
    }

    /// The page before (newer), if this isn't the newest.
    pub fn newer(&mut self) -> Option<Option<String>> {
        if self.starts.len() <= 1 {
            return None;
        }
        self.starts.pop();
        self.older = None;
        Some(self.current())
    }

    pub fn has_older(&self) -> bool {
        self.older.is_some()
    }

    pub fn has_newer(&self) -> bool {
        self.starts.len() > 1
    }

    /// A page arrived. One that isn't the page shown (an answer overtaken by another tap) is
    /// dropped; an empty one that isn't the newest (its sessions were deleted meanwhile) isn't
    /// shown either: the page before is asked for instead.
    pub fn arrived(&mut self, page: &SessionPage) -> Arrival {
        if page.from != self.current() {
            return Arrival::Stale;
        }
        if page.rows.is_empty() && self.has_newer() {
            return self.newer().map_or(Arrival::Stale, Arrival::Ask);
        }
        self.older = page.older.clone();
        Arrival::Show
    }
}

/// What to do with a page of "All notes" that arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    Show,
    /// Not the page shown any more: dropped.
    Stale,
    /// Ask for this page (its `older_than`) instead.
    Ask(Option<String>),
}

/// A page of the notes screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NotesPage {
    /// The summary, the participants and the open questions.
    #[default]
    Summary,
    /// Every to-do, across topics.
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
        decision: -1,
        tracking: 0,
    }
}

/// The notes' to-dos with their positions in `todo_items` (what a tap refers to).
fn todos(notes: &Notes) -> Vec<(usize, Option<&str>, &ActionItem)> {
    notes.todo_items().into_iter().enumerate().map(|(i, (topic, a))| (i, topic, a)).collect()
}

fn in_topic(topic: Option<&str>, t: &Topic) -> bool {
    topic.is_some_and(|name| name.eq_ignore_ascii_case(&t.title))
}

/// `due Fri Nov 6`, relative to `today` once the clock is set.
pub fn due_text(due: LocalDate, today: Option<LocalDate>) -> String {
    match today {
        Some(today) => format!("due {}", due.describe(today)),
        None => format!("due {due}"),
    }
}

/// A to-do at `index` in `todo_items`: its text, and below it who, when, (`topic`, where every
/// to-do is listed) the topic, and in the final notes whether it was taken off the To-do list.
fn todo_line(index: usize, topic: Option<&str>, a: &ActionItem, state: NotesState, today: Option<LocalDate>) -> NoteLine {
    let mut detail: Vec<String> = Vec::new();
    match (state, a.tracking) {
        (NotesState::Done, Tracking::Dismissed) => detail.push("Taken off your To-do list".into()),
        (NotesState::Done, Tracking::Untracked) => detail.push("Not on your To-do list".into()),
        _ => {}
    }
    detail.extend(a.owner.clone());
    detail.extend(a.due.map(|due| due_text(due, today)));
    detail.extend(topic.map(str::to_owned));
    let tracking = match a.tracking {
        Tracking::Untracked => 0,
        Tracking::Listed => 1,
        Tracking::Dismissed => 2,
    };
    NoteLine { todo: index as i32, tracking, ..line(ACTION, &a.text, &detail.join(" · ")) }
}

/// A decision, `index` in `Notes::decisions`.
fn decision_line(index: usize, text: &str, detail: &str) -> NoteLine {
    NoteLine { decision: index as i32, ..line(DECISION, text, detail) }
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
/// (a topic gone, no to-dos or decisions left) falls back to the summary.
pub fn render(notes: &Notes, page: &mut NotesPage, state: NotesState, today: Option<LocalDate>) -> Rendered {
    let todos = todos(notes);
    let decisions = notes.decisions().count();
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
            if state == NotesState::Done {
                lines.push(line(HINT, "Tick the ones you want on your To-do list, due dates and all. Tap one to see what was said.", ""));
            }
            lines.extend(todos.iter().map(|&(i, topic, a)| todo_line(i, topic, a, state, today)));
            lines
        }
        NotesPage::Decisions => notes.decisions().enumerate().map(|(i, (t, d))| decision_line(i, d, &t.title)).collect(),
        NotesPage::Topic(title) => {
            let at = notes.topics.iter().position(|t| &t.title == title).expect("checked above");
            let before: usize = notes.topics[..at].iter().map(|t| t.decisions.len()).sum();
            topic_lines(&notes.topics[at], before, &todos, state, today)
        }
    };
    Rendered { tabs, topics, pages, selected, lines }
}

fn summary(notes: &Notes) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if !notes.summary.is_empty() {
        lines.push(line(PARAGRAPH, &notes.summary, ""));
    }
    if !notes.participants.is_empty() {
        lines.push(line(HEADING, "Participants", ""));
        lines.push(line(PARAGRAPH, &notes.participants.join(", "), ""));
    }
    let questions: Vec<_> = notes.open_questions().collect();
    if !questions.is_empty() {
        lines.push(line(HEADING, "Open questions", ""));
        lines.extend(questions.into_iter().map(|(t, q)| line(QUESTION, &q.text, &t.title)));
    }
    lines
}

/// A topic's page: what was said, then its decisions (the first is `first_decision` in
/// `Notes::decisions`), to-dos (as on the To-dos page) and questions.
fn topic_lines(t: &Topic, first_decision: usize, todos: &[(usize, Option<&str>, &ActionItem)], state: NotesState, today: Option<LocalDate>) -> Vec<NoteLine> {
    let mut lines = Vec::new();
    if let Some(ms) = t.at_ms {
        lines.push(line(HEADING, &format!("From {}", timestamp(ms)), ""));
    }
    lines.extend(t.points.iter().map(|p| line(POINT, p, "")));
    lines.extend(t.decisions.iter().enumerate().map(|(i, d)| decision_line(first_decision + i, d, "")));
    lines.extend(todos.iter().filter(|(_, topic, _)| in_topic(*topic, t)).map(|&(i, _, a)| todo_line(i, None, a, state, today)));
    lines.extend(t.questions.iter().map(|q| line(if q.answered { ANSWERED } else { QUESTION }, &q.text, "")));
    lines
}

/// "Weekly sync · Fri Nov 6": a session by its title and day.
pub fn session_label(title: &str, date: Option<LocalDate>, today: Option<LocalDate>) -> String {
    match (date, today) {
        (Some(date), Some(today)) => format!("{title} · {}", date.describe(today)),
        (Some(date), None) => format!("{title} · {date}"),
        (None, _) => title.to_owned(),
    }
}

const CONTEXT_HEADING: i32 = 0;
const CONTEXT_POINT: i32 = 1;
const CONTEXT_SAID: i32 = 2;

/// The context sheet for a to-do or a decision.
pub struct ContextShown {
    /// Who, when, the topic, the session.
    pub detail: String,
    /// Shown when there are no lines: why.
    pub message: String,
    /// What was said around it (the line it was said in marked), then what the notes say under
    /// its topic.
    pub lines: Vec<ContextLine>,
}

pub fn context(found: &NoteContext, today: Option<LocalDate>) -> ContextShown {
    let row = |kind: i32, time: String, text: &str, focus: bool| ContextLine { kind, time: time.into(), text: sanitize(text, false).as_ref().into(), focus };
    let Some(context) = &found.context else {
        return ContextShown { detail: String::new(), message: "The notes this came from aren't on the memory card any more.".into(), lines: Vec::new() };
    };
    let mut detail: Vec<String> = context.owner.iter().cloned().collect();
    detail.extend(context.due.map(|due| due_text(due, today)));
    detail.extend(context.topic.clone());
    detail.push(session_label(&found.session, found.date, today));
    let mut lines = Vec::new();
    if !context.said.is_empty() {
        lines.push(row(CONTEXT_HEADING, String::new(), "What was said", false));
        lines.extend(context.said.iter().map(|l| row(CONTEXT_SAID, short_time(l.at_ms), &l.text, l.focus)));
    }
    if !context.points.is_empty() {
        let heading = context.topic.as_deref().map_or("In the notes".to_owned(), |t| format!("In the notes: {t}"));
        lines.push(row(CONTEXT_HEADING, String::new(), &heading, false));
        lines.extend(context.points.iter().map(|p| row(CONTEXT_POINT, String::new(), p, false)));
    }
    let message = if lines.is_empty() { "The transcript doesn't show where this was said.".to_owned() } else { String::new() };
    ContextShown { detail: sanitize(&detail.join(" · "), false).into_owned(), message, lines }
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
        let mut notes = Notes::from_final(vec![FinalNotes::parse(answer, "[00:01:00] Sam sends it by Friday").unwrap()]);
        notes.set_tracking(0, Tracking::Listed);
        notes.set_tracking(1, Tracking::Dismissed);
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
        let r = render(&notes, &mut page, NotesState::Done, today);
        assert_eq!(titles(&r.tabs), [("Summary", "2 topics"), ("To-dos", "2"), ("Decisions", "1")]);
        assert_eq!(titles(&r.topics), [("Dates", "01:00"), ("Room", "05:00")]);
        assert_eq!(r.pages[TABS + 1], NotesPage::Topic("Room".into()), "the topics' pages follow the tabs'");

        let mut page = NotesPage::Decisions;
        let r = render(&notes, &mut page, NotesState::Done, today);
        assert_eq!((r.selected, r.lines[0].text.as_str(), r.lines[0].detail.as_str(), r.lines[0].decision), (2, "Ship on the 19th", "Dates", 0));
    }

    #[test]
    fn topics_start_at_short_times_and_empty_tabs_are_disabled() {
        assert_eq!((short_time(27_000), short_time(3_723_000)), ("00:27".into(), "1:02:03".into()));
        let mut notes = final_notes();
        notes.topics.iter_mut().for_each(|t| t.decisions.clear());
        let mut page = NotesPage::Decisions;
        let r = render(&notes, &mut page, NotesState::Done, None);
        assert!(!r.tabs[2].enabled && r.tabs[1].enabled);
        assert_eq!((page, r.selected), (NotesPage::Summary, 0), "an empty tab's page isn't shown");
    }

    #[test]
    fn final_todos_show_whether_they_are_on_the_list() {
        let notes = final_notes();
        let today = LocalDate::parse("2026-11-02");
        let mut page = NotesPage::Todos;
        let r = render(&notes, &mut page, NotesState::Done, today);
        assert_eq!(r.lines[0].kind, HINT);
        let todos: Vec<&NoteLine> = r.lines.iter().filter(|l| l.todo >= 0).collect();
        assert_eq!((todos[0].text.as_str(), todos[0].detail.as_str(), todos[0].tracking), ("Send the deck", "Sam · due Fri Nov 6 · Dates", 1));
        assert_eq!((todos[1].detail.as_str(), todos[1].tracking), ("Taken off your To-do list · Room", 2));

        // The same to-do on its topic's page: the same position, so a tap there is the same.
        // The topic's decision is the one the Decisions tab has.
        let mut page = NotesPage::Topic("Dates".into());
        let r = render(&notes, &mut page, NotesState::Done, today);
        let todo = r.lines.iter().find(|l| l.todo >= 0).unwrap();
        assert_eq!((todo.todo, todo.tracking, todo.detail.as_str()), (0, 1, "Sam · due Fri Nov 6"));
        assert_eq!(r.lines.iter().find(|l| l.kind == DECISION).map(|l| l.decision), Some(0));

        // While notes are being taken or finished nothing is on the list yet, and nothing says so.
        let mut live = final_notes();
        live.set_tracking(0, Tracking::Untracked);
        let mut page = NotesPage::Todos;
        let r = render(&live, &mut page, NotesState::Finishing, today);
        assert!(r.lines.iter().all(|l| l.kind != HINT));
        assert_eq!(r.lines[0].detail.as_str(), "Sam · due Fri Nov 6 · Dates");
    }

    #[test]
    fn context_shows_what_was_said_then_the_notes() {
        use voice_core::notes::{Context, Noted, SaidLine};
        let said = vec![SaidLine { at_ms: 125_000, text: "Ana, can you let sales know?".into(), focus: true }];
        let context = Context { text: "Tell sales".into(), owner: Some("Ana".into()), due: LocalDate::parse("2026-11-06"), topic: Some("Launch".into()), points: vec!["QA wants a week".into()], said };
        let mut found = NoteContext { id: "rec".into(), noted: Noted::Todo(0), session: "Weekly sync".into(), date: LocalDate::parse("2026-11-02"), context: Some(context) };
        let shown = context_shown(&found);
        assert_eq!(shown.detail, "Ana · due Fri Nov 6 · Launch · Weekly sync · today");
        let lines: Vec<(i32, &str, &str, bool)> = shown.lines.iter().map(|l| (l.kind, l.time.as_str(), l.text.as_str(), l.focus)).collect();
        assert_eq!(lines, [(0, "", "What was said", false), (2, "02:05", "Ana, can you let sales know?", true), (0, "", "In the notes: Launch", false), (1, "", "QA wants a week", false)]);
        found.context.as_mut().unwrap().said.clear();
        found.context.as_mut().unwrap().points.clear();
        assert!(context_shown(&found).message.contains("transcript"));
        found.context = None;
        assert!(context_shown(&found).message.contains("memory card"));
    }

    fn context_shown(found: &NoteContext) -> ContextShown {
        context(found, LocalDate::parse("2026-11-02"))
    }

    #[test]
    fn a_page_that_is_gone_falls_back_to_the_summary() {
        let mut page = NotesPage::Topic("Gone".into());
        let r = render(&final_notes(), &mut page, NotesState::Done, None);
        assert_eq!((page, r.selected), (NotesPage::Summary, 0));
        let mut page = NotesPage::Todos;
        render(&Notes::default(), &mut page, NotesState::Taking, None);
        assert_eq!(page, NotesPage::Summary);
    }

    fn page(from: Option<&str>, rows: usize, older: Option<&str>) -> SessionPage {
        let row = |i: usize| NoteSessionRow { id: format!("s{i}"), title: String::new(), detail: String::new(), active: false };
        SessionPage { from: from.map(str::to_owned), rows: (0..rows).map(row).collect(), older: older.map(str::to_owned) }
    }

    #[test]
    fn all_notes_pages_back_and_forth() {
        let mut pages = SessionPages::default();
        assert_eq!(pages.first(), None);
        assert_eq!(pages.older(), None, "nothing older until a page says so");
        assert_eq!(pages.arrived(&page(None, 20, Some("a"))), Arrival::Show);
        assert!(pages.has_older() && !pages.has_newer());
        assert_eq!(pages.older(), Some(Some("a".into())));
        assert_eq!(pages.older(), None, "a second tap before the page arrives asks nothing");
        assert_eq!(pages.arrived(&page(Some("a"), 20, Some("b"))), Arrival::Show);
        assert_eq!(pages.older(), Some(Some("b".into())));
        // An answer that comes late, for a page no longer shown, is dropped.
        assert_eq!(pages.arrived(&page(Some("a"), 20, Some("b"))), Arrival::Stale);
        assert_eq!(pages.arrived(&page(Some("b"), 5, None)), Arrival::Show);
        assert!(!pages.has_older() && pages.has_newer());
        // Deleting re-asks the page shown; back to the newer one, and to the newest.
        assert_eq!(pages.current(), Some("b".into()));
        assert_eq!(pages.newer(), Some(Some("a".into())));
        assert_eq!(pages.newer(), Some(None));
        assert_eq!(pages.newer(), None, "the newest has none newer");
        assert_eq!(pages.current(), None);
    }

    #[test]
    fn an_emptied_page_goes_back_one() {
        let mut pages = SessionPages::default();
        pages.arrived(&page(None, 20, Some("a")));
        pages.older();
        // Its only sessions were deleted: the newer page is asked for instead.
        assert_eq!(pages.arrived(&page(Some("a"), 0, None)), Arrival::Ask(None));
        assert!(!pages.has_newer());
        // The newest page empty is shown as it is (no notes at all).
        assert_eq!(pages.arrived(&page(None, 0, None)), Arrival::Show);
        // Entering All notes starts again from the newest.
        pages.arrived(&page(None, 20, Some("a")));
        pages.older();
        assert_eq!(pages.first(), None);
        assert!(!pages.has_newer() && !pages.has_older());
    }
}
