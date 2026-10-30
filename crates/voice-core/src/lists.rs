//! Lists (to-dos, groceries, …) kept on the memory card and edited by the agent and on the
//! screen.
//!
//! Lists are found by name loosely ("todo", "to-do list" and "To-dos" are the same list), items
//! by id or by their text (exactly, else the one item containing the words); an ambiguous name
//! is an error that lists the candidates, so the agent can ask.

use serde::{Deserialize, Serialize};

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
        let index = self.create(name)?;
        let list = &mut self.lists[index];
        let mut added = 0;
        for text in texts {
            let Some(text) = clean(text, MAX_TEXT) else { continue };
            if list.items.iter().any(|it| !it.done && it.text.eq_ignore_ascii_case(&text)) {
                continue;
            }
            if list.items.len() >= MAX_ITEMS {
                return Err(format!("\"{}\" is full ({MAX_ITEMS} items); {added} added", list.name));
            }
            list.next_id += 1;
            list.items.push(Item { id: list.next_id, text, done: false });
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

    fn item_at(&mut self, list: usize, id: u32) -> Option<&mut Item> {
        self.lists.get_mut(list)?.items.iter_mut().find(|it| it.id == id)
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
    fn lists_have_limits_and_round_trip() {
        let mut lists = Lists::default();
        for i in 0..MAX_LISTS {
            lists.create(&format!("list {i}")).unwrap();
        }
        assert!(lists.create("one more").is_err());
        let many: Vec<String> = (0..MAX_ITEMS + 5).map(|i| format!("item {i}")).collect();
        assert!(lists.add_items("list 0", &many).unwrap_err().contains("is full"));
        assert_eq!(lists.get("list 0").unwrap().items.len(), MAX_ITEMS);
        assert!(lists.rename_list("list 1", "List 2").is_err(), "a name that's taken");
        assert_eq!(lists.rename_list("list 1", "Errands").unwrap(), "Errands");
        let json = serde_json::to_string(&lists).unwrap();
        assert_eq!(serde_json::from_str::<Lists>(&json).unwrap(), lists);
        assert_eq!(lists.delete_list("errands").unwrap().name, "Errands");
    }
}
