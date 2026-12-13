//! Lists (to-dos, groceries, …) kept on the memory card and edited by the agent and on the
//! screen.
//!
//! Lists are found by name loosely ("todo", "to-do list" and "To-dos" are the same list), items
//! by id or by their text (exactly, else the one item containing the words); an ambiguous name
//! is an error that lists the candidates, so the agent can ask.
//!
//! An item may have a due date; the firmware keeps a reminder for it (at 9:00 that day) in step
//! with the lists through [`Lists::settle_reminders`].
//!
//! A to-do taken from a session's notes says where it came from ([`FromNotes`]): the screen
//! groups by it and shows what was said, and taking one off the list while it's still to do is
//! remembered in those notes ([`Lists::dismissed`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::prompt::WEEKDAYS;
use crate::reminders::LocalDate;

pub const MAX_LISTS: usize = 20;
pub const MAX_ITEMS: usize = 100;
const MAX_NAME: usize = 40;
const MAX_TEXT: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: u32,
    pub text: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<LocalDate>,
    /// The reminder kept for the due date (its id in the reminders).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<u32>,
    /// The notes it was taken from, if it wasn't put here by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<FromNotes>,
}

/// Where a to-do taken from a session's notes came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromNotes {
    /// The session (its recording's id).
    pub session: String,
    /// Which of its to-dos (the position in [`crate::notes::Notes::todo_items`]).
    pub todo: usize,
    /// The session's title and day, as they were then.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<LocalDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Whose it is, as named in the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl FromNotes {
    fn is(&self, session: &str, todo: usize) -> bool {
        self.session == session && self.todo == todo
    }
}

/// An item to add: its text, when it's due, and the notes it's from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewItem {
    pub text: String,
    pub due: Option<LocalDate>,
    pub from: Option<FromNotes>,
}

impl NewItem {
    /// One put there by hand.
    pub fn new(text: impl Into<String>, due: Option<LocalDate>) -> NewItem {
        NewItem { text: text.into(), due, from: None }
    }
}

/// What a change to the lists means for the due-date reminders (see [`Lists::settle_reminders`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReminderChanges {
    /// Reminders no item needs any more.
    pub cancel: Vec<u32>,
    /// Items that need one: list position, item id, the item's text, the due date.
    pub wanted: Vec<(usize, u32, String, LocalDate)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct List {
    pub name: String,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    next_id: u32,
}

impl List {
    fn new(name: String) -> List {
        List { name, items: Vec::new(), next_id: 0 }
    }

    pub fn open_items(&self) -> usize {
        self.items.iter().filter(|i| !i.done).count()
    }

    /// The item `query` names: an id ("3" or "#3"), else the exact text, else the one item
    /// containing it.
    pub fn find(&self, query: &str) -> Result<usize, String> {
        let q = query.trim();
        if let Ok(id) = q.trim_start_matches('#').parse::<u32>()
            && let Some(i) = self.items.iter().position(|it| it.id == id)
        {
            return Ok(i);
        }
        let wanted = q.to_lowercase();
        if let Some(i) = self.items.iter().position(|it| it.text.to_lowercase() == wanted) {
            return Ok(i);
        }
        let partial: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].text.to_lowercase().contains(&wanted)).collect();
        match partial.as_slice() {
            [i] => Ok(*i),
            [] => Err(format!("\"{}\" has no item \"{q}\"", self.name)),
            many => Err(format!(
                "\"{q}\" matches several items in \"{}\": {}",
                self.name,
                many.iter().map(|&i| format!("#{} {}", self.items[i].id, self.items[i].text)).collect::<Vec<_>>().join("; ")
            )),
        }
    }

    /// `Groceries (2 of 3 to do): #1 [ ] milk; #2 [x] eggs; …`.
    pub fn to_text(&self) -> String {
        let mut out = format!("\"{}\" ({} of {} to do)", self.name, self.open_items(), self.items.len());
        if self.items.is_empty() {
            out.push_str(": empty");
        }
        for item in &self.items {
            out.push_str(&format!("\n#{} [{}] {}", item.id, if item.done { "x" } else { " " }, item.text));
            if let Some(owner) = item.from.as_ref().and_then(|f| f.owner.as_deref()) {
                out.push_str(&format!(" ({owner})"));
            }
            if let Some(due) = item.due {
                out.push_str(&format!(" (due {} {due})", WEEKDAYS[usize::from(due.weekday())]));
            }
        }
        out
    }
}

/// Lower case, letters and digits only, a plural `s`/`ies` and a trailing "list" dropped: what
/// two spellings of a list's name share.
fn name_key(name: &str) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut key: String = match words.as_slice() {
        [rest @ .., last] if last == "list" && !rest.is_empty() => rest.concat(),
        all => all.concat(),
    };
    if let Some(stem) = key.strip_suffix("ies") {
        key = format!("{stem}y");
    } else if key.ends_with('s') && !key.ends_with("ss") {
        key.pop();
    }
    key
}

/// Whitespace collapsed; `None` if empty, cut at `max` characters.
fn clean(text: &str, max: usize) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then(|| text.chars().take(max).collect())
}

/// Every list, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lists {
    #[serde(default)]
    lists: Vec<List>,
}

impl Lists {
    pub fn iter(&self) -> impl Iterator<Item = &List> {
        self.lists.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }

    /// The list called `name` (loosely).
    pub fn find(&self, name: &str) -> Result<usize, String> {
        let key = name_key(name);
        self.lists.iter().position(|l| name_key(&l.name) == key).ok_or_else(|| {
            let names: Vec<&str> = self.lists.iter().map(|l| l.name.as_str()).collect();
            if names.is_empty() {
                format!("there's no list \"{}\" (there are no lists yet)", name.trim())
            } else {
                format!("there's no list \"{}\"; the lists are: {}", name.trim(), names.join(", "))
            }
        })
    }

    pub fn get(&self, name: &str) -> Result<&List, String> {
        self.find(name).map(|i| &self.lists[i])
    }

    pub fn list_at(&self, index: usize) -> Option<&List> {
        self.lists.get(index)
    }

    /// Makes a list (or finds the one with that name); returns its index.
    pub fn create(&mut self, name: &str) -> Result<usize, String> {
        if let Ok(i) = self.find(name) {
            return Ok(i);
        }
        let name = clean(name, MAX_NAME).ok_or("a list needs a name")?;
        if self.lists.len() >= MAX_LISTS {
            return Err(format!("at most {MAX_LISTS} lists; delete one first"));
        }
        self.lists.push(List::new(name));
        Ok(self.lists.len() - 1)
    }

    /// Adds items to the list (made if needed), skipping ones already on it and not done.
    /// Returns the list's name and how many were added.
    pub fn add_items(&mut self, name: &str, texts: &[String]) -> Result<(String, usize), String> {
        let items: Vec<NewItem> = texts.iter().map(|text| NewItem::new(text.as_str(), None)).collect();
        self.add_entries(name, &items)
    }

    /// As [`add_items`](Self::add_items), with due dates. A to-do from notes is skipped when
    /// that to-do is already on a list (whatever its text now is), and only then.
    pub fn add_entries(&mut self, name: &str, items: &[NewItem]) -> Result<(String, usize), String> {
        let index = self.create(name)?;
        let elsewhere: Vec<(String, usize)> =
            self.lists.iter().enumerate().filter(|(l, _)| *l != index).flat_map(|(_, l)| &l.items).filter_map(|it| it.from.as_ref()).map(|f| (f.session.clone(), f.todo)).collect();
        let list = &mut self.lists[index];
        let (had, next_id) = (list.items.len(), list.next_id);
        let mut added = 0;
        for item in items {
            let Some(text) = clean(&item.text, MAX_TEXT) else { continue };
            let there = match &item.from {
                Some(from) => {
                    list.items.iter().filter_map(|it| it.from.as_ref()).any(|f| f.is(&from.session, from.todo))
                        || elsewhere.iter().any(|(session, todo)| from.is(session, *todo))
                }
                None => list.items.iter().any(|it| !it.done && it.text.eq_ignore_ascii_case(&text)),
            };
            if there {
                continue;
            }
            if list.items.len() >= MAX_ITEMS {
                // All or none: the caller is told one thing, and it's what was saved.
                list.items.truncate(had);
                list.next_id = next_id;
                return Err(format!("\"{}\" has room for {} more (it holds {MAX_ITEMS}); none were added", list.name, MAX_ITEMS - had));
            }
            list.next_id += 1;
            list.items.push(Item { id: list.next_id, text, done: false, due: item.due, reminder: None, from: item.from.clone() });
            added += 1;
        }
        Ok((list.name.clone(), added))
    }

    /// Changes the item `item` names in list `name`; returns the item as it ended up.
    fn change(&mut self, name: &str, item: &str, f: impl FnOnce(&mut Item)) -> Result<Item, String> {
        let l = self.find(name)?;
        let i = self.lists[l].find(item)?;
        let it = &mut self.lists[l].items[i];
        f(it);
        Ok(it.clone())
    }

    pub fn set_done(&mut self, name: &str, item: &str, done: bool) -> Result<Item, String> {
        self.change(name, item, |it| it.done = done)
    }

    /// Sets or clears the item's due date (its reminder then goes; see `settle_reminders`).
    pub fn set_due(&mut self, name: &str, item: &str, due: Option<LocalDate>) -> Result<Item, String> {
        self.change(name, item, |it| {
            if it.due != due {
                it.due = due;
                it.reminder = None;
            }
        })
    }

    pub fn edit(&mut self, name: &str, item: &str, text: &str) -> Result<Item, String> {
        let text = clean(text, MAX_TEXT).ok_or("the new text is empty")?;
        self.change(name, item, |it| it.text = text)
    }

    pub fn remove(&mut self, name: &str, item: &str) -> Result<Item, String> {
        let l = self.find(name)?;
        let i = self.lists[l].find(item)?;
        Ok(self.lists[l].items.remove(i))
    }

    /// Removes the done items; returns how many.
    pub fn clear_done(&mut self, name: &str) -> Result<usize, String> {
        let l = self.find(name)?;
        let before = self.lists[l].items.len();
        self.lists[l].items.retain(|it| !it.done);
        Ok(before - self.lists[l].items.len())
    }

    pub fn delete_list(&mut self, name: &str) -> Result<List, String> {
        let l = self.find(name)?;
        Ok(self.lists.remove(l))
    }

    pub fn rename_list(&mut self, name: &str, new_name: &str) -> Result<String, String> {
        let l = self.find(name)?;
        let new_name = clean(new_name, MAX_NAME).ok_or("a list needs a name")?;
        if let Ok(other) = self.find(&new_name)
            && other != l
        {
            return Err(format!("there's already a list \"{}\"", self.lists[other].name));
        }
        self.lists[l].name = new_name.clone();
        Ok(new_name)
    }

    /// The screen's own edits: by list position and item id.
    pub fn set_done_at(&mut self, list: usize, id: u32, done: bool) -> bool {
        self.item_at(list, id).map(|it| it.done = done).is_some()
    }

    pub fn edit_at(&mut self, list: usize, id: u32, text: &str) -> bool {
        let Some(text) = clean(text, MAX_TEXT) else { return false };
        self.item_at(list, id).map(|it| it.text = text).is_some()
    }

    pub fn remove_at(&mut self, list: usize, id: u32) -> bool {
        let Some(l) = self.lists.get_mut(list) else { return false };
        let before = l.items.len();
        l.items.retain(|it| it.id != id);
        l.items.len() != before
    }

    /// Takes a session's to-do off whichever list it's on; whether it was on one.
    pub fn remove_from_notes(&mut self, session: &str, todo: usize) -> bool {
        let before = self.items().count();
        for list in &mut self.lists {
            list.items.retain(|it| !it.from.as_ref().is_some_and(|f| f.is(session, todo)));
        }
        self.items().count() != before
    }

    /// Session `session`'s notes were written again: its to-dos on the lists follow them to
    /// their new positions (`now`: where each old position is, see
    /// [`crate::notes::Notes::carry_tracking`]), and those the notes no longer have come off.
    /// Returns how many came off.
    pub fn renumber_from_notes(&mut self, session: &str, now: &[(usize, Option<usize>)]) -> usize {
        let before = self.items().count();
        for list in &mut self.lists {
            list.items.retain_mut(|item| {
                let Some(from) = item.from.as_mut().filter(|f| f.session == session) else { return true };
                match now.iter().find(|(old, _)| *old == from.todo) {
                    Some((_, Some(new))) => {
                        from.todo = *new;
                        true
                    }
                    Some((_, None)) => false,
                    // Not a to-do those notes had: left alone.
                    None => true,
                }
            });
        }
        before - self.items().count()
    }

    /// After a change from `before`: the to-dos from notes that were taken off while still to
    /// do (session, to-do). One that was done and then cleared isn't among them.
    pub fn dismissed(&self, before: &Lists) -> Vec<(String, usize)> {
        let open = before.items().filter(|it| !it.done).filter_map(|it| it.from.as_ref());
        open.filter(|f| !self.items().filter_map(|it| it.from.as_ref()).any(|now| now.is(&f.session, f.todo))).map(|f| (f.session.clone(), f.todo)).collect()
    }

    fn item_at(&mut self, list: usize, id: u32) -> Option<&mut Item> {
        self.lists.get_mut(list)?.items.iter_mut().find(|it| it.id == id)
    }

    /// After a change from `before`: the reminders to cancel (any held before that no open item
    /// with a due date still holds; their ids are cleared from the items) and the open items with
    /// a due date that need one (give them theirs with [`set_reminder`](Self::set_reminder)).
    pub fn settle_reminders(&mut self, before: &Lists) -> ReminderChanges {
        let held = |it: &Item| !it.done && it.due.is_some();
        let kept: BTreeSet<u32> = self.items().filter(|it| held(it)).filter_map(|it| it.reminder).collect();
        let mut cancel: BTreeSet<u32> =
            before.items().filter_map(|it| it.reminder).filter(|r| !kept.contains(r)).collect();
        let mut wanted = Vec::new();
        for (l, list) in self.lists.iter_mut().enumerate() {
            for it in &mut list.items {
                if !held(it) {
                    cancel.extend(it.reminder.take());
                } else if it.reminder.is_none() {
                    wanted.push((l, it.id, it.text.clone(), it.due.expect("held")));
                }
            }
        }
        ReminderChanges { cancel: cancel.into_iter().collect(), wanted }
    }

    /// Records the reminder made for an item.
    pub fn set_reminder(&mut self, list: usize, id: u32, reminder: Option<u32>) {
        if let Some(it) = self.item_at(list, id) {
            it.reminder = reminder;
        }
    }

    fn items(&self) -> impl Iterator<Item = &Item> {
        self.lists.iter().flat_map(|l| l.items.iter())
    }

    /// One line per list: name and what's left to do.
    pub fn summary(&self) -> String {
        if self.lists.is_empty() {
            return "There are no lists.".into();
        }
        self.lists
            .iter()
            .map(|l| format!("\"{}\": {} of {} to do", l.name, l.open_items(), l.items.len()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn lists_are_found_by_loose_names() {
        assert_eq!(name_key("To-dos"), name_key("todo list"));
        assert_eq!(name_key("Groceries"), name_key("grocery"));
        assert_ne!(name_key("Glass"), name_key("Gla"));
        let mut lists = Lists::default();
        assert_eq!(lists.add_items("Groceries", &texts(&["milk", "eggs", " oat  milk "])).unwrap(), ("Groceries".into(), 3));
        assert_eq!(lists.add_items("grocery list", &texts(&["Milk", "bread"])).unwrap().1, 1, "milk is already on it");
        assert_eq!(lists.iter().count(), 1);
        assert_eq!(lists.add_items("groceries", &texts(&["  "])).unwrap().1, 0, "blank items are skipped");
        assert!(lists.get("hardware").unwrap_err().contains("the lists are: Groceries"));
    }

    #[test]
    fn items_are_found_by_id_text_or_words() {
        let mut lists = Lists::default();
        lists.add_items("todo", &texts(&["Call Jessie", "Email Sam", "Call the bank"])).unwrap();
        assert_eq!(lists.set_done("todo", "email", true).unwrap().text, "Email Sam");
        assert!(lists.set_done("todo", "call", true).unwrap_err().contains("#1 Call Jessie; #3 Call the bank"));
        assert_eq!(lists.set_done("todo", "#3", true).unwrap().text, "Call the bank");
        assert_eq!(lists.edit("todo", "call jessie", "Call Jessie about the launch").unwrap().id, 1);
        assert_eq!(lists.clear_done("todo").unwrap(), 2);
        assert_eq!(lists.get("todo").unwrap().to_text(), "\"todo\" (1 of 1 to do)\n#1 [ ] Call Jessie about the launch");
        assert_eq!(lists.remove("todo", "1").unwrap().text, "Call Jessie about the launch");
        lists.add_items("todo", &texts(&["new"])).unwrap();
        assert_eq!(lists.get("todo").unwrap().items[0].id, 4, "ids aren't reused");
        assert!(lists.set_done_at(0, 4, true) && !lists.set_done_at(0, 99, true) && !lists.set_done_at(5, 4, true));
        assert!(lists.edit_at(0, 4, "renamed") && !lists.edit_at(0, 4, "   "));
        assert!(lists.remove_at(0, 4) && !lists.remove_at(0, 4));
    }

    #[test]
    fn to_dos_from_notes_know_where_they_came_from() {
        let from = |todo: usize, owner: Option<&str>| FromNotes { session: "rec-7".into(), todo, title: "Weekly sync".into(), date: None, topic: None, owner: owner.map(str::to_owned) };
        let todo = |text: &str, n: usize, owner: Option<&str>| NewItem { text: text.into(), due: None, from: Some(from(n, owner)) };
        let mut lists = Lists::default();
        lists.add_items("To-do", &texts(&["Book the room"])).unwrap();
        // One with the text of a hand-entered item is still added: it's another to-do.
        let noted = [todo("Tell sales", 0, Some("Ana")), todo("Book the room", 1, None), todo("Order cake", 2, None)];
        assert_eq!(lists.add_entries("To-do", &noted).unwrap().1, 3);
        assert_eq!(lists.add_entries("To-do", &noted).unwrap().1, 0, "each to-do once");
        assert_eq!(lists.add_entries("Other", &noted).unwrap().1, 0, "wherever it is");
        assert!(lists.get("todo").unwrap().to_text().contains("#2 [ ] Tell sales (Ana)"));
        // Edited, it's the same to-do.
        lists.edit("todo", "#2", "Tell sales and support").unwrap();
        assert_eq!(lists.add_entries("To-do", &noted[..1]).unwrap().1, 0);
        // The notes written again: their to-dos follow to where they are now, or come off.
        let mut renumbered = lists.clone();
        assert_eq!(renumbered.renumber_from_notes("rec-7", &[(0, Some(1)), (1, Some(0)), (2, None)]), 1);
        let places: Vec<(String, usize)> =
            renumbered.items().filter_map(|it| it.from.as_ref().map(|f| (it.text.clone(), f.todo))).collect();
        assert_eq!(places, vec![("Tell sales and support".to_owned(), 1), ("Book the room".to_owned(), 0)]);
        assert_eq!(renumbered.renumber_from_notes("rec-8", &[(0, None)]), 0, "another session's are left alone");
        // Taken off while to do: dismissed. Done and cleared: not.
        let before = lists.clone();
        lists.set_done("todo", "#3", true).unwrap();
        assert!(lists.dismissed(&before).is_empty());
        let before = lists.clone();
        lists.clear_done("todo").unwrap();
        assert!(lists.remove_at(0, 2) && lists.remove_at(0, 1));
        assert_eq!(lists.dismissed(&before), vec![("rec-7".to_owned(), 0)]);
        let before = lists.clone();
        assert!(lists.remove_from_notes("rec-7", 2) && !lists.remove_from_notes("rec-7", 2));
        assert_eq!(lists.dismissed(&before), vec![("rec-7".to_owned(), 2)]);
        // Lists saved before this read as hand-entered.
        let old: Item = serde_json::from_str(r#"{"id": 1, "text": "a"}"#).unwrap();
        assert_eq!(old.from, None);
    }

    #[test]
    fn due_dates_and_their_reminders() {
        let day = |text: &str| LocalDate::parse(text);
        let mut lists = Lists::default();
        let items = [
            NewItem::new("Send the deck (Sam)", day("2026-11-06")),
            NewItem::new("Book the room", None),
        ];
        assert_eq!(lists.add_entries("To-do", &items).unwrap(), ("To-do".into(), 2));
        assert_eq!(
            lists.get("todo").unwrap().to_text(),
            "\"To-do\" (2 of 2 to do)\n#1 [ ] Send the deck (Sam) (due Friday 2026-11-06)\n#2 [ ] Book the room"
        );
        // A new due date wants a reminder; give it one.
        let before = Lists::default();
        let changes = lists.settle_reminders(&before);
        assert_eq!(changes, ReminderChanges { cancel: vec![], wanted: vec![(0, 1, "Send the deck (Sam)".into(), day("2026-11-06").unwrap())] });
        lists.set_reminder(0, 1, Some(7));
        // Nothing changed: nothing to do.
        let before = lists.clone();
        assert_eq!(lists.settle_reminders(&before), ReminderChanges::default());
        // Done: the reminder goes, and the item lets go of it.
        let before = lists.clone();
        lists.set_done("todo", "deck", true).unwrap();
        assert_eq!(lists.settle_reminders(&before).cancel, vec![7]);
        assert_eq!(lists.get("todo").unwrap().items[0].reminder, None);
        // Open again: it wants a new one.
        let before = lists.clone();
        lists.set_done("todo", "deck", false).unwrap();
        assert_eq!(lists.settle_reminders(&before).wanted.len(), 1);
        lists.set_reminder(0, 1, Some(8));
        // A new date: the old reminder goes and a new one is wanted.
        let before = lists.clone();
        lists.set_due("todo", "deck", day("2026-11-09")).unwrap();
        let changes = lists.settle_reminders(&before);
        assert_eq!((changes.cancel, changes.wanted.len()), (vec![8], 1));
        lists.set_reminder(0, 1, Some(9));
        // Removed (or its list deleted): the reminder goes.
        let before = lists.clone();
        lists.remove("todo", "deck").unwrap();
        assert_eq!(lists.settle_reminders(&before), ReminderChanges { cancel: vec![9], wanted: vec![] });
        // Lists from before due dates still load.
        let old: Lists = serde_json::from_str(r#"{"lists":[{"name":"todo","items":[{"id":1,"text":"a"}],"next_id":1}]}"#).unwrap();
        assert_eq!(old.get("todo").unwrap().items[0].due, None);
    }

    #[test]
    fn lists_have_limits_and_round_trip() {
        let mut lists = Lists::default();
        for i in 0..MAX_LISTS {
            lists.create(&format!("list {i}")).unwrap();
        }
        assert!(lists.create("one more").is_err());
        // More than fit: none are added, so what was said to be saved is what was saved.
        let many: Vec<String> = (0..MAX_ITEMS + 5).map(|i| format!("item {i}")).collect();
        assert!(lists.add_items("list 0", &many).unwrap_err().contains("none were added"));
        assert!(lists.get("list 0").unwrap().items.is_empty());
        lists.add_items("list 0", &many[..MAX_ITEMS]).unwrap();
        assert!(lists.add_items("list 0", &many[MAX_ITEMS..]).is_err());
        assert_eq!(lists.get("list 0").unwrap().items.len(), MAX_ITEMS);
        assert!(lists.rename_list("list 1", "List 2").is_err(), "a name that's taken");
        assert_eq!(lists.rename_list("list 1", "Errands").unwrap(), "Errands");
        let json = serde_json::to_string(&lists).unwrap();
        assert_eq!(serde_json::from_str::<Lists>(&json).unwrap(), lists);
        assert_eq!(lists.delete_list("errands").unwrap().name, "Errands");
    }
}
