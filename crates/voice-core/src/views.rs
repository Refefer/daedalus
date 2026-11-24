//! Saved views: something the assistant showed, kept as it was to look at again. Each is one
//! file on the card ([`SavedView`]); [`Views`] is the index the device keeps in memory.

use serde::{Deserialize, Serialize};

use crate::chat::{Message, Role};
use crate::reminders::LocalDateTime;
use crate::scene::Scene;

pub const MAX_VIEWS: usize = 40;
/// Characters in a view's name.
pub const MAX_NAME: usize = 40;
/// Bytes of a view's texts sent to the model to name it.
const MAX_NAMING_BYTES: usize = 1500;

/// A saved view's name: 1 to [`MAX_NAME`] characters, no line breaks or runs of spaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ViewName(String);

impl ViewName {
    /// `text` tidied; longer names are cut.
    pub fn new(text: &str) -> Result<ViewName, String> {
        let text: String = text.chars().filter(|c| !c.is_control() || c.is_whitespace()).collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("a view needs a name".to_owned());
        }
        Ok(ViewName(text.chars().take(MAX_NAME).collect::<String>().trim_end().to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ViewName {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        ViewName::new(&text)
    }
}

impl From<ViewName> for String {
    fn from(name: ViewName) -> String {
        name.0
    }
}

impl std::fmt::Display for ViewName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A view on the card.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedView {
    pub name: ViewName,
    /// When it was saved; `None` if the clock wasn't set.
    pub saved: Option<LocalDateTime>,
    pub scene: Scene,
}

#[derive(Deserialize)]
struct SavedViewFile {
    name: ViewName,
    #[serde(default)]
    saved: Option<LocalDateTime>,
    scene: serde_json::Value,
}

impl SavedView {
    pub fn to_json(&self) -> String {
        serde_json::json!({ "name": self.name, "saved": self.saved, "scene": self.scene }).to_string()
    }

    /// Reads a file; the scene is validated as the assistant's are.
    pub fn parse(json: &str) -> Result<SavedView, String> {
        let file: SavedViewFile = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let scene = Scene::parse(&file.scene.to_string())?;
        Ok(SavedView { name: file.name, saved: file.saved, scene })
    }

    pub fn row(&self, id: u32) -> ViewRow {
        ViewRow { id, name: self.name.clone(), saved: self.saved, cards: self.scene.cards().len() }
    }
}

/// What is listed of a saved view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    /// Names its file.
    pub id: u32,
    pub name: ViewName,
    pub saved: Option<LocalDateTime>,
    pub cards: usize,
}

/// The saved views, newest first. Names are unique (ignoring case).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Views {
    rows: Vec<ViewRow>,
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Lower-case words, without the ones said around a name ("the kitchen plan view").
fn words(name: &str) -> Vec<String> {
    let all: Vec<String> =
        name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    let named: Vec<String> =
        all.iter().filter(|w| !matches!(w.as_str(), "the" | "my" | "a" | "saved" | "view" | "views")).cloned().collect();
    if named.is_empty() { all } else { named }
}

impl Views {
    /// From what's on the card. A second view with a name already seen is left out (`Err` names
    /// its id), as is anything over [`MAX_VIEWS`].
    pub fn from_rows(mut rows: Vec<ViewRow>) -> (Views, Vec<u32>) {
        rows.sort_by(|a, b| (b.saved, b.id).cmp(&(a.saved, a.id)));
        let mut views = Views::default();
        let mut left_out = Vec::new();
        for row in rows {
            if views.rows.len() >= MAX_VIEWS || views.taken(row.name.as_str(), None) {
                left_out.push(row.id);
            } else {
                views.rows.push(row);
            }
        }
        (views, left_out)
    }

    pub fn rows(&self) -> &[ViewRow] {
        &self.rows
    }

    pub fn get(&self, id: u32) -> Option<&ViewRow> {
        self.rows.iter().find(|r| r.id == id)
    }

    fn taken(&self, name: &str, but: Option<u32>) -> bool {
        self.rows.iter().any(|r| Some(r.id) != but && same(r.name.as_str(), name))
    }

    /// The view called `name`: exactly (ignoring case), else the one whose name has all its words.
    pub fn find(&self, name: &str) -> Result<u32, String> {
        let asked = name.trim();
        if let Some(row) = self.rows.iter().find(|r| same(r.name.as_str(), asked)) {
            return Ok(row.id);
        }
        let wanted = words(asked);
        let matches: Vec<&ViewRow> = if wanted.is_empty() {
            Vec::new()
        } else {
            self.rows
                .iter()
                .filter(|r| {
                    let has = words(r.name.as_str());
                    wanted.iter().all(|w| has.contains(w))
                })
                .collect()
        };
        let names = |rows: &mut dyn Iterator<Item = &ViewRow>| rows.map(|r| format!("\"{}\"", r.name)).collect::<Vec<_>>().join(", ");
        match matches.as_slice() {
            [one] => Ok(one.id),
            [] if self.rows.is_empty() => Err(format!("there's no saved view \"{asked}\" (none are saved yet)")),
            [] => Err(format!("there's no saved view \"{asked}\"; the saved views are: {}", names(&mut self.rows.iter()))),
            several => Err(format!("\"{asked}\" could be any of: {}", names(&mut several.iter().copied()))),
        }
    }

    /// `wanted`, or with the first number after it that makes a name not in use.
    pub fn free_name(&self, wanted: &str) -> Result<ViewName, String> {
        let name = ViewName::new(wanted)?;
        if !self.taken(name.as_str(), None) {
            return Ok(name);
        }
        (2..)
            .map(|n| {
                let suffix = format!(" {n}");
                let stem: String = name.as_str().chars().take(MAX_NAME - suffix.len()).collect();
                format!("{}{suffix}", stem.trim_end())
            })
            .find(|candidate| !self.taken(candidate, None))
            .map(ViewName)
            .ok_or_else(|| "no name is free".to_owned())
    }

    /// Adds a view; its id.
    pub fn add(&mut self, name: ViewName, saved: Option<LocalDateTime>, cards: usize) -> Result<u32, String> {
        if self.rows.len() >= MAX_VIEWS {
            return Err(format!("you have {MAX_VIEWS} saved views; delete one first"));
        }
        if self.taken(name.as_str(), None) {
            return Err(format!("there's already a saved view \"{name}\""));
        }
        let id = self.rows.iter().map(|r| r.id).max().map_or(1, |max| max + 1);
        self.rows.insert(0, ViewRow { id, name, saved, cards });
        Ok(id)
    }

    pub fn rename(&mut self, id: u32, name: &str) -> Result<ViewName, String> {
        let name = ViewName::new(name)?;
        if self.taken(name.as_str(), Some(id)) {
            return Err(format!("there's already a saved view \"{name}\""));
        }
        let row = self.rows.iter_mut().find(|r| r.id == id).ok_or("that view is gone")?;
        row.name = name.clone();
        Ok(name)
    }

    pub fn remove(&mut self, id: u32) -> Option<ViewRow> {
        let at = self.rows.iter().position(|r| r.id == id)?;
        Some(self.rows.remove(at))
    }

    /// For the assistant: one view a line.
    pub fn summary(&self) -> String {
        if self.rows.is_empty() {
            return "No views are saved.".to_owned();
        }
        self.rows
            .iter()
            .map(|r| match r.saved {
                Some(saved) => format!("- {} (saved {saved})", r.name),
                None => format!("- {}", r.name),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The name a view gets when none was given: its title, else its first card's.
pub fn name_from(scene: &Scene) -> Option<ViewName> {
    scene
        .title()
        .into_iter()
        .chain(scene.cards().iter().filter_map(|c| c.title.as_deref()))
        .find_map(|title| ViewName::new(title).ok())
}

/// The name a view has until the model has named it.
pub fn provisional_name(saved: Option<LocalDateTime>) -> String {
    match saved {
        Some(saved) => format!("View {saved}"),
        None => "View".to_owned(),
    }
}

/// Asks the model to name a view from the words on it.
pub fn naming_messages(scene: &Scene) -> Vec<Message> {
    let mut shown = String::new();
    for text in scene.texts() {
        if shown.len() + text.len() + 1 > MAX_NAMING_BYTES {
            break;
        }
        shown.push_str(text);
        shown.push('\n');
    }
    let system = "You name screens. Reply with a name of at most five words for the screen whose text follows: \
                  what it is about, as a person would label it. The name only: no quotes, no full stop.";
    vec![Message::new(Role::System, system), Message::new(Role::User, shown)]
}

/// The name in the model's reply to [`naming_messages`].
pub fn name_in_reply(reply: &str) -> Option<ViewName> {
    let line = reply.lines().map(str::trim).find(|l| !l.is_empty())?;
    let name = line.trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '*' | '#' | ' ')).trim_end_matches('.');
    (name.split_whitespace().count() <= 8).then(|| ViewName::new(name).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(json: &str) -> Scene {
        Scene::parse(json).unwrap()
    }

    fn at(day: u8) -> Option<LocalDateTime> {
        LocalDateTime::new(2026, 11, day, 9, 30)
    }

    fn views(names: &[&str]) -> Views {
        let mut views = Views::default();
        for (i, name) in names.iter().enumerate() {
            views.add(ViewName::new(name).unwrap(), at(i as u8 + 1), 1).unwrap();
        }
        views
    }

    #[test]
    fn names_are_tidied() {
        assert_eq!(ViewName::new("  Kitchen \n plan ").unwrap().as_str(), "Kitchen plan");
        assert!(ViewName::new(" \n ").is_err());
        assert!(ViewName::new("\u{7}").is_err());
        assert_eq!(ViewName::new(&"é".repeat(60)).unwrap().as_str().chars().count(), MAX_NAME);
        // A cut that ends on a space doesn't keep it.
        let long = format!("{} tail", "a".repeat(MAX_NAME - 1));
        assert_eq!(ViewName::new(&long).unwrap().as_str(), "a".repeat(MAX_NAME - 1));
        assert!(serde_json::from_str::<ViewName>("\"\"").is_err());
    }

    #[test]
    fn a_view_is_found_by_name_or_its_words() {
        let views = views(&["Kitchen plan", "Garden plan", "Trip to Lisbon"]);
        let id = |name: &str| views.find(name).map(|id| views.get(id).unwrap().name.as_str().to_owned());
        assert_eq!(id("kitchen plan").unwrap(), "Kitchen plan");
        assert_eq!(id("the Kitchen Plan view").unwrap(), "Kitchen plan");
        assert_eq!(id("my saved lisbon view").unwrap(), "Trip to Lisbon");
        assert_eq!(id("kitchen").unwrap(), "Kitchen plan");
        assert_eq!(id("kitchen plan view").unwrap(), "Kitchen plan");
        assert_eq!(id("lisbon trip").unwrap(), "Trip to Lisbon");
        let several = id("plan").unwrap_err();
        assert!(several.contains("\"Kitchen plan\"") && several.contains("\"Garden plan\"") && !several.contains("Lisbon"), "{several}");
        let none = id("budget").unwrap_err();
        assert!(none.contains("Trip to Lisbon"), "{none}");
        assert!(Views::default().find("x").unwrap_err().contains("none are saved"));
        assert!(views.find("  ").is_err());
    }

    #[test]
    fn names_stay_unique() {
        let mut views = views(&["Plan", "Plan 2"]);
        assert_eq!(views.free_name("Budget").unwrap().as_str(), "Budget");
        assert_eq!(views.free_name("plan").unwrap().as_str(), "plan 3");
        let long = "x".repeat(MAX_NAME);
        views.add(ViewName::new(&long).unwrap(), None, 1).unwrap();
        let next = views.free_name(&long).unwrap();
        assert_eq!(next.as_str(), format!("{} 2", "x".repeat(MAX_NAME - 2)));
        assert!(views.add(ViewName::new("PLAN").unwrap(), None, 1).is_err());
        let id = views.find("Plan 2").unwrap();
        assert!(views.rename(id, "plan").unwrap_err().contains("already"));
        // Its own name in another case is fine.
        assert_eq!(views.rename(id, "PLAN 2").unwrap().as_str(), "PLAN 2");
        assert!(views.rename(99, "Other").is_err());
        assert!(views.rename(id, " ").is_err());
    }

    #[test]
    fn the_newest_is_first_and_ids_are_not_reused_while_listed() {
        let mut views = views(&["One", "Two"]);
        assert_eq!(views.rows().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Two", "One"]);
        let two = views.find("Two").unwrap();
        assert_eq!(views.remove(two).unwrap().name.as_str(), "Two");
        assert!(views.remove(two).is_none());
        let three = views.add(ViewName::new("Three").unwrap(), None, 2).unwrap();
        assert_ne!(three, views.find("One").unwrap());
        assert_eq!(views.summary(), "- Three\n- One (saved 2026-11-01 09:30)");
        assert_eq!(Views::default().summary(), "No views are saved.");
    }

    #[test]
    fn at_most_forty() {
        let mut views = Views::default();
        for i in 0..MAX_VIEWS {
            views.add(ViewName::new(&format!("View {i}")).unwrap(), None, 1).unwrap();
        }
        assert!(views.add(ViewName::new("One more").unwrap(), None, 1).unwrap_err().contains("delete one first"));
    }

    #[test]
    fn the_card_is_read_newest_first_without_doubles() {
        let row = |id, name: &str, day| ViewRow { id, name: ViewName::new(name).unwrap(), saved: at(day), cards: 1 };
        let (views, left_out) = Views::from_rows(vec![row(1, "Old", 1), row(2, "New", 9), row(3, "old", 5), row(4, "Undated", 0)]);
        assert_eq!(views.rows().iter().map(|r| r.id).collect::<Vec<_>>(), [2, 3, 4]);
        assert_eq!(left_out, [1]);
        let mut views = views;
        assert_eq!(views.add(ViewName::new("Next").unwrap(), None, 1).unwrap(), 5);
    }

    #[test]
    fn a_view_is_named_from_its_titles() {
        let titled = scene(r#"{"title":"Week ahead","cards":[{"title":"Monday","widgets":[{"type":"text","text":"Rain"}]}]}"#);
        assert_eq!(name_from(&titled).unwrap().as_str(), "Week ahead");
        let card = scene(r#"{"cards":[{"widgets":[{"type":"text","text":"a"}]},{"title":"Second card","widgets":[{"type":"text","text":"b"}]}]}"#);
        assert_eq!(name_from(&card).unwrap().as_str(), "Second card");
        let bare = scene(r#"{"cards":[{"widgets":[{"type":"text","text":"Just words"}]}]}"#);
        assert_eq!(name_from(&bare), None);
        let messages = naming_messages(&bare);
        assert_eq!(messages[1].content, "Just words\n");
        assert_eq!(provisional_name(at(3)), "View 2026-11-03 09:30");
        assert_eq!(provisional_name(None), "View");
    }

    #[test]
    fn the_texts_sent_for_a_name_are_capped() {
        let text = "word ".repeat(200);
        let big = scene(&serde_json::json!({ "cards": [{ "widgets": [
            { "type": "text", "text": text }, { "type": "text", "text": text }, { "type": "text", "text": "last" }
        ] }] }).to_string());
        let sent = &naming_messages(&big)[1].content;
        assert!(sent.len() <= MAX_NAMING_BYTES && sent.starts_with("word"), "{}", sent.len());
    }

    #[test]
    fn the_models_name_is_tidied() {
        assert_eq!(name_in_reply("\n \"Weekend hiking plan.\"\nBecause…").unwrap().as_str(), "Weekend hiking plan");
        assert_eq!(name_in_reply("**Tide times**").unwrap().as_str(), "Tide times");
        assert_eq!(name_in_reply("  \n"), None);
        assert_eq!(name_in_reply("I can't see a screen, but if I had to guess it would be about food"), None);
    }

    #[test]
    fn a_saved_view_goes_to_the_card_and_back() {
        let view = SavedView {
            name: ViewName::new("Week ahead").unwrap(),
            saved: at(15),
            scene: scene(r#"{"title":"Week","cards":[{"widgets":[{"type":"stat","label":"High","value":"12","unit":"°C"}]}]}"#),
        };
        let json = view.to_json();
        assert_eq!(SavedView::parse(&json).unwrap(), view);
        assert_eq!(view.row(7), ViewRow { id: 7, name: view.name.clone(), saved: at(15), cards: 1 });
        // No date, as when the clock wasn't set.
        let undated = SavedView { saved: None, ..view.clone() };
        assert_eq!(SavedView::parse(&undated.to_json()).unwrap(), undated);
        // A scene that wouldn't be shown isn't read.
        assert!(SavedView::parse(r#"{"name":"x","scene":{"cards":[]}}"#).is_err());
        assert!(SavedView::parse(r#"{"name":"","scene":{"cards":[{"widgets":[{"type":"text","text":"a"}]}]}}"#).is_err());
        assert!(SavedView::parse("{").is_err());
    }
}
