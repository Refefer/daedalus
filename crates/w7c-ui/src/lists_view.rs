//! The browse screen's contents: the lists (then "Reminders", "Live programs", "Saved views" and
//! "Notes") on the left, and the items of the list picked, the reminders, the live programs or
//! the saved views. "Notes" isn't shown here: it opens All notes.
//!
//! A list holding to-dos taken from notes is shown in groups ([`Grouping`]): the list itself is
//! flat, the groups are only a way to look at it.

use voice_core::display_text::sanitize;
use voice_core::lists::{Item, List, Lists};
use voice_core::reminders::LocalDate;
use voice_core::settings::WakeWord;
use voice_core::views::ViewRow;

use crate::events::{LiveRow, ReminderRow};
use crate::notes_view::{due_text, session_label};
use crate::{ListRow, ListSection, LiveEntry, ReminderEntry, ViewEntry};

/// Which section the screen shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Section {
    /// The first list (or the reminders when there are none).
    #[default]
    First,
    List(String),
    Reminders,
    Live,
    Views,
}

impl Section {
    /// The kind the screen draws: 0 a list, 1 the reminders, 2 the live programs, 3 the saved
    /// views.
    fn kind(&self) -> i32 {
        match self {
            Section::First | Section::List(_) => 0,
            Section::Reminders => 1,
            Section::Live => 2,
            Section::Views => 3,
        }
    }
}

/// What a row on the left opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Section(Section),
    /// All notes, which is its own screen.
    Notes,
}

/// How a list holding to-dos from notes is grouped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Grouping {
    /// By the session they came from; the ones put there by hand first.
    #[default]
    Meeting,
    Topic,
    /// By who was named for it in the conversation.
    Owner,
    Due,
    /// As the list has them.
    Flat,
}

impl Grouping {
    pub fn next(self) -> Grouping {
        match self {
            Grouping::Meeting => Grouping::Topic,
            Grouping::Topic => Grouping::Owner,
            Grouping::Owner => Grouping::Due,
            Grouping::Due => Grouping::Flat,
            Grouping::Flat => Grouping::Meeting,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Grouping::Meeting => "By meeting",
            Grouping::Topic => "By topic",
            Grouping::Owner => "By owner",
            Grouping::Due => "By due date",
            Grouping::Flat => "Not grouped",
        }
    }
}

/// The group an item is under: its place among the groups, then its heading. Groups with the
/// same place are told apart by the heading and keep the order they first appear in.
fn group_of(it: &Item, grouping: Grouping, today: Option<LocalDate>) -> (i64, String) {
    const YOURS: (i64, &str) = (i64::MIN, "Added by you");
    let own = |(place, heading): (i64, &str)| (place, heading.to_owned());
    match (grouping, &it.from) {
        (Grouping::Flat, _) => (0, String::new()),
        (Grouping::Due, _) => own(match (it.due, today) {
            _ if it.done => (5, "Done"),
            (None, _) => (4, "No due date"),
            (Some(_), None) => (0, "With a due date"),
            (Some(due), Some(today)) if due < today => (0, "Overdue"),
            (Some(due), Some(today)) if due == today => (1, "Today"),
            (Some(due), Some(today)) if due.days_from(today) <= 7 => (2, "In the next 7 days"),
            (Some(_), Some(_)) => (3, "Later"),
        }),
        (_, None) => own(YOURS),
        // The latest session first.
        (Grouping::Meeting, Some(from)) => {
            let days = from.date.zip(LocalDate::new(2000, 1, 1)).map_or(0, |(date, since)| date.days_from(since));
            (-days, session_label(&from.title, from.date, today))
        }
        (Grouping::Topic, Some(from)) => from.topic.clone().map_or(own((1, "No topic")), |topic| (0, topic)),
        (Grouping::Owner, Some(from)) => from.owner.clone().map_or(own((1, "No owner")), |owner| (0, owner)),
    }
}

/// Where a to-do from notes came from, less what its group's heading already says.
fn source(it: &Item, grouping: Grouping, today: Option<LocalDate>) -> String {
    let Some(from) = &it.from else { return String::new() };
    let mut parts: Vec<String> = Vec::new();
    if grouping != Grouping::Owner {
        parts.extend(from.owner.clone());
    }
    if grouping != Grouping::Topic {
        parts.extend(from.topic.clone());
    }
    if grouping != Grouping::Meeting {
        parts.push(session_label(&from.title, from.date, today));
    }
    parts.join(" · ")
}

/// A list's rows: its items, under headings when it holds to-dos from notes and is grouped.
fn rows(list: &List, grouping: Grouping, today: Option<LocalDate>) -> Vec<ListRow> {
    let grouping = if list.items.iter().any(|it| it.from.is_some()) { grouping } else { Grouping::Flat };
    let mut groups: Vec<((i64, String), Vec<&Item>)> = Vec::new();
    for it in &list.items {
        let group = group_of(it, grouping, today);
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, items)) => items.push(it),
            None => groups.push((group, vec![it])),
        }
    }
    groups.sort_by_key(|((place, _), _)| *place);
    let mut rows = Vec::new();
    for ((_, heading), items) in groups {
        if grouping != Grouping::Flat {
            rows.push(ListRow { header: true, text: text(&heading), ..ListRow::default() });
        }
        rows.extend(items.into_iter().map(|it| item_row(it, grouping, today)));
    }
    rows
}

fn text(s: &str) -> slint::SharedString {
    sanitize(s, false).as_ref().into()
}

/// What the screen shows.
pub struct Rendered {
    pub sections: Vec<ListSection>,
    pub selected: i32,
    /// 0 a list, 1 the reminders, 2 the live programs, 3 the saved views.
    pub kind: i32,
    pub items: Vec<ListRow>,
    /// The list shown holds to-dos from notes: how it's grouped can be changed.
    pub groupable: bool,
    pub reminders: Vec<ReminderEntry>,
    pub live: Vec<LiveEntry>,
    pub views: Vec<ViewEntry>,
    pub message: String,
}

/// "Saved Fri Nov 6 · 3 cards".
fn view_detail(view: &ViewRow, today: Option<LocalDate>) -> String {
    let cards = if view.cards == 1 { "1 card".to_owned() } else { format!("{} cards", view.cards) };
    match (view.saved.map(|saved| saved.date()), today) {
        (Some(date), Some(today)) => format!("Saved {} · {cards}", date.describe(today)),
        (Some(date), None) => format!("Saved {date} · {cards}"),
        (None, _) => cards,
    }
}

/// `shown` is the section shown; a list that no longer exists falls back to the first.
/// `available`: a memory card is in.
/// An item as the screen shows it: with "due Fri Nov 6" (relative to `today`, once the clock is
/// set), marked overdue when it's past and not done; one from notes with where it came from.
fn item_row(it: &Item, grouping: Grouping, today: Option<LocalDate>) -> ListRow {
    let due = it.due.map(|due| due_text(due, today)).unwrap_or_default();
    let overdue = !it.done && it.due.zip(today).is_some_and(|(due, today)| due < today);
    ListRow {
        id: it.id as i32,
        text: text(&it.text),
        done: it.done,
        due: due.into(),
        overdue,
        header: false,
        noted: it.from.is_some(),
        source: text(&source(it, grouping, today)),
    }
}

/// How to ask the assistant for `request`, mid-sentence: by the wake word, or with the button.
fn ask(wake: WakeWord, request: &str) -> String {
    match wake {
        WakeWord::On => format!("say \"Computer, {request}\""),
        WakeWord::Off => format!("hold the microphone and say \"{request}\""),
    }
}

/// [`ask`] starting a sentence.
fn ask_first(wake: WakeWord, request: &str) -> String {
    let ask = ask(wake, request);
    let mut chars = ask.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

pub fn render(
    lists: &Lists,
    reminders: &[ReminderRow],
    live: &[LiveRow],
    views: &[ViewRow],
    shown: &mut Section,
    available: bool,
    today: Option<LocalDate>,
    wake: WakeWord,
    grouping: Grouping,
) -> Rendered {
    let mut sections: Vec<ListSection> = lists
        .iter()
        .map(|l| {
            let open = l.open_items();
            let detail = match (open, l.items.len()) {
                (_, 0) => "Empty".to_owned(),
                (0, _) => "All done".to_owned(),
                (n, _) => format!("{n} to do"),
            };
            ListSection { title: text(&l.name), detail: detail.into() }
        })
        .collect();
    let count = |n: usize, none: &str, one: &str, many: &str| match n {
        0 => none.to_owned(),
        1 => one.to_owned(),
        n => format!("{n} {many}"),
    };
    sections.push(ListSection { title: "Reminders".into(), detail: count(reminders.len(), "None set", "1 set", "set").into() });
    let failing = live.iter().filter(|p| p.failing).count();
    let running = live.iter().filter(|p| p.enabled).count();
    let live_detail = match (failing, running, live.len() - running) {
        (0, 0, 0) => "None yet".to_owned(),
        (0, n, 0) => format!("{n} running"),
        (0, 0, n) => format!("{n} paused"),
        (0, n, m) => format!("{n} running, {m} paused"),
        (n, _, _) => format!("{n} need attention"),
    };
    sections.push(ListSection { title: "Live programs".into(), detail: live_detail.into() });
    sections.push(ListSection { title: "Saved views".into(), detail: count(views.len(), "None saved", "1 saved", "saved").into() });
    sections.push(ListSection { title: "Notes".into(), detail: "Every session".into() });

    let index = match &*shown {
        Section::List(name) => lists.find(name).ok(),
        _ => None,
    };
    *shown = match (&*shown, index) {
        (Section::List(_) | Section::First, Some(i)) => Section::List(lists.list_at(i).map(|l| l.name.clone()).unwrap_or_default()),
        (Section::List(_) | Section::First, None) if !lists.is_empty() => Section::List(lists.list_at(0).map(|l| l.name.clone()).unwrap_or_default()),
        (Section::List(_) | Section::First, None) => Section::Reminders,
        (other, _) => other.clone(),
    };
    let index = match &*shown {
        Section::List(name) => lists.find(name).ok(),
        _ => None,
    };
    let list = index.and_then(|i| lists.list_at(i));
    let items: Vec<ListRow> = list.map(|l| rows(l, grouping, today)).unwrap_or_default();
    let groupable = list.is_some_and(|l| l.items.iter().any(|it| it.from.is_some()));
    let rows: Vec<ReminderEntry> =
        reminders.iter().map(|r| ReminderEntry { id: r.id as i32, label: text(&r.label), when: text(&r.when) }).collect();
    let programs: Vec<LiveEntry> = live
        .iter()
        .enumerate()
        .map(|(i, p)| LiveEntry {
            id: p.id.as_str().into(),
            name: text(&p.name),
            detail: text(&p.detail),
            enabled: p.enabled,
            failing: p.failing,
            place: p.place as i32,
            first: i == 0,
            last: i + 1 == live.len(),
        })
        .collect();
    let saved: Vec<ViewEntry> =
        views.iter().map(|v| ViewEntry { id: v.id as i32, name: text(v.name.as_str()), detail: view_detail(v, today).into() }).collect();
    let message = match &*shown {
        _ if !available => "Lists, reminders, live programs and saved views are kept on the memory card, and there isn't one.".to_owned(),
        Section::Reminders if rows.is_empty() => format!("No reminders. {}.", ask_first(wake, "remind me Monday at 9 to call Jessie")),
        Section::Live if programs.is_empty() => {
            format!("No live programs. {}.", ask_first(wake, "keep today's calendar on the screen"))
        }
        Section::Views if saved.is_empty() => {
            "No saved views. When the assistant shows something worth keeping, tap the bookmark at the top.".to_owned()
        }
        Section::Reminders | Section::Live | Section::Views => String::new(),
        _ if lists.is_empty() => format!("No lists yet. Tap New list, or {}.", ask(wake, "add milk to my groceries list")),
        _ if items.is_empty() => "This list is empty. Tap Add item to say one, or hold it to type.".to_owned(),
        _ => String::new(),
    };
    let selected = match &*shown {
        Section::Reminders => lists.iter().count() as i32,
        Section::Live => lists.iter().count() as i32 + 1,
        Section::Views => lists.iter().count() as i32 + 2,
        _ => index.map_or(0, |i| i as i32),
    };
    Rendered { selected, kind: shown.kind(), sections, items, groupable, reminders: rows, live: programs, views: saved, message }
}

/// What the row at `index` on the left opens.
pub fn picked(lists: &Lists, index: usize) -> Picked {
    match (lists.list_at(index), index - lists.iter().count().min(index)) {
        (Some(list), _) => Picked::Section(Section::List(list.name.clone())),
        (None, 0) => Picked::Section(Section::Reminders),
        (None, 1) => Picked::Section(Section::Live),
        (None, 2) => Picked::Section(Section::Views),
        (None, _) => Picked::Notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_hints_follow_the_wake_word() {
        let lists = Lists::default();
        let on = render(&lists, &[], &[], &[], &mut Section::Reminders, true, None, WakeWord::On, Grouping::default()).message;
        assert_eq!(on, "No reminders. Say \"Computer, remind me Monday at 9 to call Jessie\".");
        let off = render(&lists, &[], &[], &[], &mut Section::Reminders, true, None, WakeWord::Off, Grouping::default()).message;
        assert_eq!(off, "No reminders. Hold the microphone and say \"remind me Monday at 9 to call Jessie\".");
    }

    #[test]
    fn picks_a_list_the_reminders_or_the_live_programs() {
        let mut lists = Lists::default();
        let mut shown = Section::First;
        let r = render(&lists, &[], &[], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!((r.kind, &shown), (1, &Section::Reminders), "no lists: the reminders");
        assert_eq!(r.sections.len(), 4, "Reminders, Live programs, Saved views, Notes");
        assert!(r.message.starts_with("No reminders"));

        lists.add_items("Groceries", &["milk".into(), "eggs".into()]).unwrap();
        lists.add_items("To-do", &["call Jessie".into()]).unwrap();
        lists.set_done("groceries", "eggs", true).unwrap();
        let mut shown = Section::List("todo".into());
        let r = render(&lists, &[], &[], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!((r.selected, &shown), (1, &Section::List("To-do".into())));
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.sections[0].detail, "1 to do");
        lists.delete_list("to-do").unwrap();
        let r = render(&lists, &[], &[], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!((r.selected, &shown), (0, &Section::List("Groceries".into())), "gone: the first list");
        assert!(r.items[1].done);

        let row = ReminderRow { id: 7, label: "Call Jessie".into(), when: "Monday".into() };
        let Picked::Section(mut shown) = picked(&lists, 1) else { panic!() };
        let r = render(&lists, &[row], &[], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!((r.kind, r.selected, r.reminders[0].id), (1, 1, 7));
        assert!(r.message.is_empty());

        let live = LiveRow { id: "news".into(), name: "News".into(), detail: "Every 15 min".into(), enabled: true, failing: true, place: voice_core::live::Place::Card };
        let Picked::Section(mut shown) = picked(&lists, 2) else { panic!() };
        let r = render(&lists, &[], &[live], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!((r.kind, r.selected, r.live.len()), (2, 2, 1));
        assert_eq!(r.sections[2].detail, "1 need attention");
        let paused = LiveRow { id: "clock".into(), name: "Clock".into(), detail: "Every 1 min".into(), enabled: false, failing: false, place: voice_core::live::Place::Card };
        let fine = LiveRow { id: "news".into(), name: "News".into(), detail: "Every 15 min".into(), enabled: true, failing: false, place: voice_core::live::Place::Card };
        let r = render(&lists, &[], &[paused.clone()], &[], &mut Section::Live, true, None, WakeWord::On, Grouping::default());
        assert_eq!(r.sections[2].detail, "1 paused");
        let r = render(&lists, &[], &[paused, fine], &[], &mut Section::Live, true, None, WakeWord::On, Grouping::default());
        assert_eq!(r.sections[2].detail, "1 running, 1 paused");
        let r = render(&lists, &[], &[], &[], &mut Section::Live, true, None, WakeWord::On, Grouping::default());
        assert!(r.message.starts_with("No live programs"));
        assert!(render(&lists, &[], &[], &[], &mut Section::First, false, None, WakeWord::On, Grouping::default()).message.contains("memory card"));
    }

    #[test]
    fn saved_views_are_a_section_and_notes_a_way_out() {
        use voice_core::reminders::LocalDateTime;
        use voice_core::views::ViewName;
        let mut lists = Lists::default();
        lists.add_items("Groceries", &["milk".into()]).unwrap();
        assert_eq!(picked(&lists, 0), Picked::Section(Section::List("Groceries".into())));
        assert_eq!(picked(&lists, 1), Picked::Section(Section::Reminders));
        assert_eq!(picked(&lists, 2), Picked::Section(Section::Live));
        assert_eq!(picked(&lists, 3), Picked::Section(Section::Views));
        assert_eq!(picked(&lists, 4), Picked::Notes);

        let view = |id, name: &str, saved, cards| ViewRow { id, name: ViewName::new(name).unwrap(), saved, cards };
        let views = [view(4, "Week ahead", LocalDateTime::new(2026, 11, 13, 9, 0), 3), view(2, "Tides", None, 1)];
        let today = LocalDate::new(2026, 11, 15);
        let r = render(&lists, &[], &[], &views, &mut Section::Views, true, today, WakeWord::On, Grouping::default());
        assert_eq!((r.kind, r.selected), (3, 3));
        assert_eq!(r.sections.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Groceries", "Reminders", "Live programs", "Saved views", "Notes"]);
        assert_eq!(r.sections[3].detail, "2 saved");
        assert_eq!(r.views.iter().map(|v| (v.id, v.name.as_str(), v.detail.as_str())).collect::<Vec<_>>(), [
            (4, "Week ahead", format!("Saved {} · 3 cards", LocalDate::new(2026, 11, 13).unwrap().describe(today.unwrap())).as_str()),
            (2, "Tides", "1 card"),
        ]);
        assert!(r.message.is_empty());
        let r = render(&lists, &[], &[], &[], &mut Section::Views, true, None, WakeWord::On, Grouping::default());
        assert_eq!(r.sections[3].detail, "None saved");
        assert!(r.message.starts_with("No saved views"));
    }

    #[test]
    fn items_show_their_due_dates() {
        let day = |text: &str| LocalDate::parse(text);
        let mut lists = Lists::default();
        let items = [
            voice_core::lists::NewItem::new("Send the deck", day("2026-11-06")),
            voice_core::lists::NewItem::new("File expenses", day("2026-10-30")),
            voice_core::lists::NewItem::new("Book the room", None),
        ];
        lists.add_entries("To-do", &items).unwrap();
        let mut shown = Section::First;
        let r = render(&lists, &[], &[], &[], &mut shown, true, day("2026-11-02"), WakeWord::On, Grouping::default());
        let due: Vec<(String, bool)> = r.items.iter().map(|i| (i.due.to_string(), i.overdue)).collect();
        assert_eq!(due, vec![("due Fri Nov 6".into(), false), ("due Fri Oct 30".into(), true), (String::new(), false)]);
        let r = render(&lists, &[], &[], &[], &mut shown, true, None, WakeWord::On, Grouping::default());
        assert_eq!(r.items[0].due, "due 2026-11-06", "before the clock is set");
    }

    #[test]
    fn to_dos_from_notes_are_grouped_as_a_view() {
        use voice_core::lists::{FromNotes, NewItem};
        let day = |text: &str| LocalDate::parse(text);
        let from = |session: &str, todo: usize, date: &str, topic: Option<&str>, owner: Option<&str>| {
            Some(FromNotes { session: session.into(), todo, title: format!("{session} sync"), date: day(date), topic: topic.map(str::to_owned), owner: owner.map(str::to_owned) })
        };
        let mut lists = Lists::default();
        let items = [
            NewItem { text: "Tell sales".into(), due: day("2026-11-06"), from: from("Old", 0, "2026-10-26", Some("Launch"), Some("Ana")) },
            NewItem::new("Buy stamps", None),
            NewItem { text: "Book the room".into(), due: None, from: from("New", 0, "2026-11-02", Some("Launch"), None) },
            NewItem { text: "Fix the build".into(), due: day("2026-10-30"), from: from("New", 1, "2026-11-02", None, Some("Ana")) },
        ];
        lists.add_entries("To-do", &items).unwrap();
        let today = day("2026-11-02");
        let shown = |grouping: Grouping| -> Vec<String> {
            let r = render(&lists, &[], &[], &[], &mut Section::First, true, today, WakeWord::On, grouping);
            assert!(r.groupable);
            r.items.iter().map(|i| if i.header { format!("# {}", i.text) } else { format!("{} [{}]", i.text, i.source) }).collect()
        };
        assert_eq!(shown(Grouping::Meeting), [
            "# Added by you", "Buy stamps []",
            "# New sync · today", "Book the room [Launch]", "Fix the build [Ana]",
            "# Old sync · Mon Oct 26", "Tell sales [Ana · Launch]",
        ]);
        assert_eq!(shown(Grouping::Topic), [
            "# Added by you", "Buy stamps []",
            "# Launch", "Tell sales [Ana · Old sync · Mon Oct 26]", "Book the room [New sync · today]",
            "# No topic", "Fix the build [Ana · New sync · today]",
        ]);
        assert_eq!(shown(Grouping::Owner)[2..], ["# Ana", "Tell sales [Launch · Old sync · Mon Oct 26]", "Fix the build [New sync · today]", "# No owner", "Book the room [Launch · New sync · today]"]);
        assert_eq!(shown(Grouping::Due), [
            "# Overdue", "Fix the build [Ana · New sync · today]",
            "# In the next 7 days", "Tell sales [Ana · Launch · Old sync · Mon Oct 26]",
            "# No due date", "Buy stamps []", "Book the room [Launch · New sync · today]",
        ]);
        assert_eq!(shown(Grouping::Flat).len(), 4);
        // A list with nothing from notes has no groups, however the screen is set.
        lists.add_items("Groceries", &["milk".into()]).unwrap();
        let r = render(&lists, &[], &[], &[], &mut Section::List("Groceries".into()), true, today, WakeWord::On, Grouping::Owner);
        assert!(!r.groupable && !r.items[0].header && !r.items[0].noted);
        assert_eq!(Grouping::Flat.next(), Grouping::default());
    }
}
