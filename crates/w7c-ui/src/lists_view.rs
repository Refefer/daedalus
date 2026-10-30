//! The lists screen's contents: the lists (then "Reminders") on the left, and the items of the
//! list picked, or the reminders.

use voice_core::display_text::sanitize;
use voice_core::lists::Lists;

use crate::events::ReminderRow;
use crate::{ListRow, ListSection, ReminderEntry};

fn text(s: &str) -> slint::SharedString {
    sanitize(s, false).as_ref().into()
}

/// What the screen shows.
pub struct Rendered {
    pub sections: Vec<ListSection>,
    pub selected: i32,
    pub reminders_selected: bool,
    pub items: Vec<ListRow>,
    pub reminders: Vec<ReminderEntry>,
    pub message: String,
}

/// `selected` names the list shown (`None`: the first; `Some("")`: the reminders). A list that
/// no longer exists falls back to the first. `available`: a memory card is in.
pub fn render(lists: &Lists, reminders: &[ReminderRow], selected: &mut Option<String>, available: bool) -> Rendered {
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
    let detail = match reminders.len() {
        0 => "None set".to_owned(),
        1 => "1 set".to_owned(),
        n => format!("{n} set"),
    };
    sections.push(ListSection { title: "Reminders".into(), detail: detail.into() });

    let index = match selected.as_deref() {
        Some("") => None,
        Some(name) => lists.find(name).ok(),
        None => None,
    };
    let reminders_selected = selected.as_deref() == Some("") || (index.is_none() && lists.is_empty());
    let index = if reminders_selected { None } else { index.or(Some(0)).filter(|_| !lists.is_empty()) };
    *selected = match index {
        Some(i) => lists.list_at(i).map(|l| l.name.clone()),
        None => Some(String::new()),
    };

    let items: Vec<ListRow> = index
        .and_then(|i| lists.list_at(i))
        .map(|l| l.items.iter().map(|it| ListRow { id: it.id as i32, text: text(&it.text), done: it.done }).collect())
        .unwrap_or_default();
    let rows: Vec<ReminderEntry> =
        reminders.iter().map(|r| ReminderEntry { id: r.id as i32, label: text(&r.label), when: text(&r.when) }).collect();
    let message = if !available {
        "Lists and reminders are kept on the memory card, and there isn't one.".to_owned()
    } else if reminders_selected && rows.is_empty() {
        "No reminders. Say \"Computer, remind me Monday at 9 to call Jessie\".".to_owned()
    } else if reminders_selected {
        String::new()
    } else if lists.is_empty() {
        "No lists yet. Tap New list, or say \"Computer, add milk to my groceries list\".".to_owned()
    } else if items.is_empty() {
        "This list is empty. Tap Add item to say one, or hold it to type.".to_owned()
    } else {
        String::new()
    };
    Rendered {
        selected: index.map_or(sections.len() as i32 - 1, |i| i as i32),
        sections,
        reminders_selected,
        items,
        reminders: rows,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_a_list_or_the_reminders() {
        let mut lists = Lists::default();
        let mut selected = None;
        let r = render(&lists, &[], &mut selected, true);
        assert!(r.reminders_selected, "no lists: the reminders");
        assert_eq!(r.sections.len(), 1);
        assert!(r.message.starts_with("No reminders"));

        lists.add_items("Groceries", &["milk".into(), "eggs".into()]).unwrap();
        lists.add_items("To-do", &["call Jessie".into()]).unwrap();
        lists.set_done("groceries", "eggs", true).unwrap();
        let mut selected = Some("todo".into());
        let r = render(&lists, &[], &mut selected, true);
        assert_eq!((r.selected, selected.as_deref()), (1, Some("To-do")));
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.sections[0].detail, "1 to do");
        lists.delete_list("to-do").unwrap();
        let r = render(&lists, &[], &mut selected, true);
        assert_eq!((r.selected, selected.as_deref()), (0, Some("Groceries")), "gone: the first list");
        assert!(r.items[1].done);
        let row = ReminderRow { id: 7, label: "Call Jessie".into(), when: "Monday".into() };
        let mut selected = Some(String::new());
        let r = render(&lists, &[row], &mut selected, true);
        assert!(r.reminders_selected && r.message.is_empty());
        assert_eq!((r.selected, r.reminders[0].id), (1, 7));
        assert!(render(&lists, &[], &mut None, false).message.contains("memory card"));
    }
}
