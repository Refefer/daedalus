//! The entries of the compound widgets: tiles, agenda events and chips.

use serde::{Deserialize, Serialize};

use super::IconName;
use super::style::Color;

pub const MIN_TILES: usize = 2;
pub const MAX_TILES: usize = 7;
pub const MAX_EVENTS: usize = 12;
pub const MAX_CHIPS: usize = 8;

/// One column of a tiles row (a day of a forecast, a room, a team).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tile {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconName>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::opt_string_or_number")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Colours the icon and value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
}

impl Tile {
    pub(super) fn text_len(&self) -> usize {
        self.label.len() + self.value.as_ref().map_or(0, String::len) + self.detail.as_ref().map_or(0, String::len)
    }
}

/// Where an event is relative to now (the agent knows the time; the device only shows it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventState {
    Past,
    Now,
    Next,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// As it should read: "9:30", "All day".
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<EventState>,
    /// The bar beside the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
}

impl Event {
    pub(super) fn text_len(&self) -> usize {
        self.time.len()
            + self.end.as_ref().map_or(0, String::len)
            + self.title.len()
            + self.detail.as_ref().map_or(0, String::len)
    }
}

/// A tag: `"text"` or `{"text": ..., "color": ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawChip")]
pub struct Chip {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawChip {
    Plain(String),
    Detailed {
        text: String,
        #[serde(default)]
        color: Option<Color>,
    },
}

impl From<RawChip> for Chip {
    fn from(raw: RawChip) -> Self {
        match raw {
            RawChip::Plain(text) => Chip { text, color: None },
            RawChip::Detailed { text, color } => Chip { text, color },
        }
    }
}
