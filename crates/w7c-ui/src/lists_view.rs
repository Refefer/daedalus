//! The lists screen's contents: the lists (then "Reminders" and "Live programs") on the left,
//! and the items of the list picked, the reminders, or the live programs.

use voice_core::display_text::sanitize;
use voice_core::lists::{Item, Lists};
use voice_core::reminders::LocalDate;
use voice_core::settings::WakeWord;

use crate::events::{LiveRow, ReminderRow};
use crate::{ListRow, ListSection, LiveEntry, ReminderEntry};

/// Which section the screen shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Section {
    /// The first list (or the reminders when there are none).
    #[default]
    First,
    List(String),
    Reminders,
    Live,
}

impl Section {
    /// The kind the screen draws: 0 a list, 1 the reminders, 2 the live programs.
    fn kind(&self) -> i32 {
        match self {
            Section::First | Section::List(_) => 0,
            Section::Reminders => 1,
            Section::Live => 2,
        }
    }
}

fn text(s: &str) -> slint::SharedString {
    sanitize(s, false).as_ref().into()
}

/// What the screen shows.
pub struct Rendered {
    pub sections: Vec<ListSection>,
    pub selected: i32,
    /// 0 a list, 1 the reminders, 2 the live programs.
    pub kind: i32,
    pub items: Vec<ListRow>,
    pub reminders: Vec<ReminderEntry>,
    pub live: Vec<LiveEntry>,
    pub message: String,
}

/// `shown` is the section shown; a list that no longer exists falls back to the first.
/// `available`: a memory card is in.
/// An item as the screen shows it: with "due Fri Nov 6" (relative to `today`, once the clock is
/// set), marked overdue when it's past and not done.
fn item_row(it: &Item, today: Option<LocalDate>) -> ListRow {
    let (due, overdue) = match (it.due, today) {
        (Some(due), Some(today)) => (format!("due {}", due.describe(today)), !it.done && due < today),
        (Some(due), None) => (format!("due {due}"), false),
        (None, _) => (String::new(), false),
    };
    ListRow { id: it.id as i32, text: text(&it.text), done: it.done, due: due.into(), overdue }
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
    shown: &mut Section,
    available: bool,
    today: Option<LocalDate>,
    wake: WakeWord,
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
    let items: Vec<ListRow> = index
        .and_then(|i| lists.list_at(i))
        .map(|l| l.items.iter().map(|it| item_row(it, today)).collect())
        .unwrap_or_default();
    let rows: Vec<ReminderEntry> =
        reminders.iter().map(|r| ReminderEntry { id: r.id as i32, label: text(&r.label), when: text(&r.when) }).collect();
    let programs: Vec<LiveEntry> = live
        .iter()
        .map(|p| LiveEntry { id: p.id.as_str().into(), name: text(&p.name), detail: text(&p.detail), enabled: p.enabled, failing: p.failing, place: p.place as i32 })
        .collect();
    let message = match &*shown {
        _ if !available => "Lists, reminders and live programs are kept on the memory card, and there isn't one.".to_owned(),
        Section::Reminders if rows.is_empty() => format!("No reminders. {}.", ask_first(wake, "remind me Monday at 9 to call Jessie")),
        Section::Live if programs.is_empty() => {
            format!("No live programs. {}.", ask_first(wake, "keep today's calendar on the screen"))
        }
        Section::Reminders | Section::Live => String::new(),
        _ if lists.is_empty() => format!("No lists yet. Tap New list, or {}.", ask(wake, "add milk to my groceries list")),
        _ if items.is_empty() => "This list is empty. Tap Add item to say one, or hold it to type.".to_owned(),
        _ => String::new(),
    };
    let selected = match &*shown {
        Section::Reminders => lists.iter().count() as i32,
        Section::Live => lists.iter().count() as i32 + 1,
        _ => index.map_or(0, |i| i as i32),
    };
    Rendered { selected, kind: shown.kind(), sections, items, reminders: rows, live: programs, message }
}

/// The section at `index` on the left.
pub fn section_at(lists: &Lists, index: usize) -> Section {
    match lists.list_at(index) {
        Some(list) => Section::List(list.name.clone()),
        None if index == lists.iter().count() => Section::Reminders,
        None => Section::Live,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_hints_follow_the_wake_word() {
        let lists = Lists::default();
        let on = render(&lists, &[], &[], &mut Section::Reminders, true, None, WakeWord::On).message;
        assert_eq!(on, "No reminders. Say \"Computer, remind me Monday at 9 to call Jessie\".");
        let off = render(&lists, &[], &[], &mut Section::Reminders, true, None, WakeWord::Off).message;
        assert_eq!(off, "No reminders. Hold the microphone and say \"remind me Monday at 9 to call Jessie\".");
    }

    #[test]
    fn picks_a_list_the_reminders_or_the_live_programs() {
        let mut lists = Lists::default();
        let mut shown = Section::First;
        let r = render(&lists, &[], &[], &mut shown, true, None, WakeWord::On);
        assert_eq!((r.kind, &shown), (1, &Section::Reminders), "no lists: the reminders");
        assert_eq!(r.sections.len(), 2);
        assert!(r.message.starts_with("No reminders"));

        lists.add_items("Groceries", &["milk".into(), "eggs".into()]).unwrap();
        lists.add_items("To-do", &["call Jessie".into()]).unwrap();
        lists.set_done("groceries", "eggs", true).unwrap();
        let mut shown = Section::List("todo".into());
        let r = render(&lists, &[], &[], &mut shown, true, None, WakeWord::On);
        assert_eq!((r.selected, &shown), (1, &Section::List("To-do".into())));
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.sections[0].detail, "1 to do");
        lists.delete_list("to-do").unwrap();
        let r = render(&lists, &[], &[], &mut shown, true, None, WakeWord::On);
        assert_eq!((r.selected, &shown), (0, &Section::List("Groceries".into())), "gone: the first list");
        assert!(r.items[1].done);

        let row = ReminderRow { id: 7, label: "Call Jessie".into(), when: "Monday".into() };
        let mut shown = section_at(&lists, 1);
        let r = render(&lists, &[row], &[], &mut shown, true, None, WakeWord::On);
        assert_eq!((r.kind, r.selected, r.reminders[0].id), (1, 1, 7));
        assert!(r.message.is_empty());

        let live = LiveRow { id: "news".into(), name: "News".into(), detail: "Every 15 min".into(), enabled: true, failing: true, place: voice_core::live::Place::Card };
        let mut shown = section_at(&lists, 2);
        let r = render(&lists, &[], &[live], &mut shown, true, None, WakeWord::On);
        assert_eq!((r.kind, r.selected, r.live.len()), (2, 2, 1));
        assert_eq!(r.sections[2].detail, "1 need attention");
        let paused = LiveRow { id: "clock".into(), name: "Clock".into(), detail: "Every 1 min".into(), enabled: false, failing: false, place: voice_core::live::Place::Card };
        let fine = LiveRow { id: "news".into(), name: "News".into(), detail: "Every 15 min".into(), enabled: true, failing: false, place: voice_core::live::Place::Card };
        let r = render(&lists, &[], &[paused.clone()], &mut Section::Live, true, None, WakeWord::On);
        assert_eq!(r.sections[2].detail, "1 paused");
        let r = render(&lists, &[], &[paused, fine], &mut Section::Live, true, None, WakeWord::On);
        assert_eq!(r.sections[2].detail, "1 running, 1 paused");
        let r = render(&lists, &[], &[], &mut Section::Live, true, None, WakeWord::On);
        assert!(r.message.starts_with("No live programs"));
        assert!(render(&lists, &[], &[], &mut Section::First, false, None, WakeWord::On).message.contains("memory card"));
    }

    #[test]
    fn items_show_their_due_dates() {
        let day = |text: &str| LocalDate::parse(text);
        let mut lists = Lists::default();
        let items = [
            voice_core::lists::NewItem { text: "Send the deck".into(), due: day("2026-11-06") },
            voice_core::lists::NewItem { text: "File expenses".into(), due: day("2026-10-30") },
            voice_core::lists::NewItem { text: "Book the room".into(), due: None },
        ];
        lists.add_entries("To-do", &items).unwrap();
        let mut shown = Section::First;
        let r = render(&lists, &[], &[], &mut shown, true, day("2026-11-02"), WakeWord::On);
        let due: Vec<(String, bool)> = r.items.iter().map(|i| (i.due.to_string(), i.overdue)).collect();
        assert_eq!(due, vec![("due Fri Nov 6".into(), false), ("due Fri Oct 30".into(), true), (String::new(), false)]);
        let r = render(&lists, &[], &[], &mut shown, true, None, WakeWord::On);
        assert_eq!(r.items[0].due, "due 2026-11-06", "before the clock is set");
    }
}
