//! Scenes: what the agent (or the pinned home screen) puts on the canvas.
//!
//! The agent describes structure, not pixels: a scene is a list of cards on a grid of slots, 4
//! columns × 6 rows a screen ([`layout`]), each card covering `span` × `rows` slots and holding a
//! short list of widgets from a fixed vocabulary. Depth is fixed (scene → card → widget) because the
//! UI toolkit has no recursive components, and that is enough for dashboards, lists and panels.
//!
//! [`Scene::parse`] is the only way to build a scene from JSON. Errors name the offending path
//! (`cards[1].widgets[0].value: ...`) so the model can correct itself.

use serde::{Deserialize, Serialize};

mod chart;
pub mod guide;
pub mod layout;
mod parts;
mod style;
mod table;

pub use chart::{Chart, ChartHeight, ChartStyle, Geometry, MAX_SERIES, Series, number_text, small_text_width, text_width};
pub use parts::{Chip, Event, EventState, MAX_CHIPS, MAX_EVENTS, MAX_TILES, MIN_TILES, Tile};
pub use style::{Align, Color, Resolved, Tone};
pub use table::{Cell, Column, MAX_COLUMNS, Table, TableLayout, is_numeric};

pub const COLUMNS: u8 = 4;
pub const MAX_CARDS: usize = 8;
pub const MAX_WIDGETS: usize = 40;
/// Total bytes of text across a scene.
pub const MAX_TEXT_BYTES: usize = 4096;
pub const MAX_LIST_ITEMS: usize = 20;
pub const MAX_TABLE_ROWS: usize = 12;
pub const MAX_CHART_POINTS: usize = 64;
pub const MAX_COUNTDOWN_SECONDS: u32 = 7 * 24 * 3600;
/// A stat's trend line.
pub const MAX_SPARK_POINTS: usize = 32;

/// How long a scene stays up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Until the user closes it (✕), or the assistant replaces or clears it. (Scenes once kept only
    /// for a turn or a session load as this.)
    #[default]
    #[serde(alias = "turn", alias = "session")]
    Shown,
    /// Pinned as the idle (home) screen.
    Home,
}

/// Columns a card spans, 1–[`COLUMNS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Span(u8);

impl Span {
    pub const FULL: Span = Span(COLUMNS);

    pub fn get(self) -> u8 {
        self.0
    }
}

impl Default for Span {
    fn default() -> Self {
        Self::FULL
    }
}

impl TryFrom<u8> for Span {
    type Error = String;
    fn try_from(value: u8) -> Result<Self, String> {
        if (1..=COLUMNS).contains(&value) {
            Ok(Self(value))
        } else {
            Err(format!("span must be 1–{COLUMNS}"))
        }
    }
}

impl From<Span> for u8 {
    fn from(value: Span) -> u8 {
        value.0
    }
}

/// A card's place and size on the grid, as slots counted from 1: `$name(1..=$max)`.
macro_rules! slot_number {
    ($(#[$doc:meta])* $name:ident, $max:expr, $what:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "u8", into = "u8")]
        pub struct $name(u8);

        impl $name {
            pub fn get(self) -> u8 {
                self.0
            }
        }

        impl TryFrom<u8> for $name {
            type Error = String;
            fn try_from(value: u8) -> Result<Self, String> {
                if (1..=$max).contains(&value) {
                    Ok(Self(value))
                } else {
                    Err(format!(concat!($what, " must be 1–{}"), $max))
                }
            }
        }

        impl From<$name> for u8 {
            fn from(value: $name) -> u8 {
                value.0
            }
        }
    };
}

slot_number!(
    /// Rows of the grid a card covers.
    Rows, layout::MAX_ROWS, "rows"
);
slot_number!(
    /// The column a card's left edge is in.
    Col, COLUMNS, "col"
);
slot_number!(
    /// The grid row a card's top is in.
    Row, layout::MAX_ROWS, "row"
);

/// A widget id for later updates: 1–32 of `a-z 0-9 _ -`, unique within a scene.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WidgetId(String);

impl TryFrom<String> for WidgetId {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        if (1..=32).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            Ok(Self(s))
        } else {
            Err("id must be 1–32 characters of a-z, 0-9, _ and -".into())
        }
    }
}

impl From<WidgetId> for String {
    fn from(value: WidgetId) -> String {
        value.0
    }
}

impl WidgetId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    Small,
    #[default]
    Body,
    Large,
    Huge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trend {
    Up,
    Down,
    Flat,
}

/// Built-in icons (the firmware embeds one image per name).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconName {
    Sun,
    Moon,
    Cloud,
    Rain,
    Snow,
    Storm,
    Wind,
    Thermometer,
    Droplet,
    Home,
    Lightbulb,
    Power,
    Music,
    Calendar,
    Alarm,
    Timer,
    Check,
    Warning,
    Info,
    Star,
    Cart,
    Mail,
    Car,
    Map,
    News,
}

impl IconName {
    pub const ALL: [IconName; 25] = [
        Self::Sun,
        Self::Moon,
        Self::Cloud,
        Self::Rain,
        Self::Snow,
        Self::Storm,
        Self::Wind,
        Self::Thermometer,
        Self::Droplet,
        Self::Home,
        Self::Lightbulb,
        Self::Power,
        Self::Music,
        Self::Calendar,
        Self::Alarm,
        Self::Timer,
        Self::Check,
        Self::Warning,
        Self::Info,
        Self::Star,
        Self::Cart,
        Self::Mail,
        Self::Car,
        Self::Map,
        Self::News,
    ];
}

/// Text the model says on the user's behalf when a widget is tapped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SayAction {
    pub say: String,
}

/// A tool the device calls directly when a widget is used (no model round trip).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolAction {
    pub tool: String,
    #[serde(default)]
    pub args: serde_json::Map<String, serde_json::Value>,
    /// For toggles and sliders: the argument that receives the widget's new value.
    #[serde(default)]
    pub value_arg: Option<String>,
}

/// Most bytes of JSON an event's `args` may be.
pub const MAX_EVENT_ARGS: usize = 512;

/// A tap handed back to the live program that drew the widget: it runs again with the event in
/// `ctx.event`. Only a live program's scene can use it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventAction {
    pub event: EventName,
    #[serde(default)]
    pub args: serde_json::Map<String, serde_json::Value>,
}

/// An event's name: 1–32 of letters, digits, `_` and `-`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EventName(String);

impl EventName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for EventName {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let ok = (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok { Ok(Self(s)) } else { Err("an event name is 1–32 of letters, digits, _ and -".into()) }
    }
}

impl From<EventName> for String {
    fn from(name: EventName) -> String {
        name.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Action {
    Say(SayAction),
    Tool(ToolAction),
    Event(EventAction),
}

/// By the field that names the form, so a mistake inside one is reported as that mistake (and
/// not as "did not match any variant").
impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        const FORMS: &str = r#"an action is {"say": text}, {"tool": name, "args": {...}} or {"event": name, "args": {...}}"#;
        let mut value = serde_json::Value::deserialize(d)?;
        // Models held to a schema that lists every form's fields fill the others with null.
        if let Some(fields) = value.as_object_mut() {
            fields.retain(|_, v| !v.is_null());
        }
        let has = |key: &str| value.get(key).is_some();
        let wrong = |e: serde_json::Error, form: &str| D::Error::custom(format!("{e} ({form})"));
        if has("event") {
            serde_json::from_value(value)
                .map(Action::Event)
                .map_err(|e| wrong(e, r#"an event action is {"event": name, "args": {...}}; what the widget is set to arrives by itself, as ctx.event.value"#))
        } else if has("tool") {
            serde_json::from_value(value).map(Action::Tool).map_err(|e| wrong(e, r#"a tool action is {"tool": name, "args": {...}, "value_arg": name}"#))
        } else if has("say") {
            serde_json::from_value(value).map(Action::Say).map_err(|e| wrong(e, r#"a say action is {"say": text}"#))
        } else {
            Err(D::Error::custom(FORMS))
        }
    }
}

/// A list entry: a plain string, or an object with details.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ListItem {
    Plain(String),
    Detailed {
        text: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        checked: bool,
        /// What a tap on it hands the list's action (an id, a key), instead of its position.
        #[serde(default)]
        value: Option<ItemValue>,
    },
}

/// What a list item stands for to the program that drew it: a short text or a number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ItemValue {
    Text(String),
    Number(serde_json::Number),
}

/// The longest text an item's `value` can be.
pub const MAX_ITEM_VALUE: usize = 64;

impl ListItem {
    /// What tapping it hands the list's action: its `value`, or its position (`index`, from 0).
    pub fn tap_value(&self, index: usize) -> serde_json::Value {
        match self {
            Self::Detailed { value: Some(ItemValue::Text(text)), .. } => text.clone().into(),
            Self::Detailed { value: Some(ItemValue::Number(n)), .. } => n.clone().into(),
            _ => index.into(),
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Plain(text) | Self::Detailed { text, .. } => text,
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Plain(_) => None,
            Self::Detailed { detail, .. } => detail.as_deref(),
        }
    }

    pub fn checked(&self) -> bool {
        matches!(self, Self::Detailed { checked: true, .. })
    }
}

fn one_hundred() -> f32 {
    100.0
}

fn one() -> f32 {
    1.0
}

fn yes() -> bool {
    true
}

/// The most buttons in one row.
pub const MAX_BAR_BUTTONS: usize = 6;

/// One button of a row of buttons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarButton {
    pub label: String,
    /// Unset: the accent. `neutral` draws it quiet: an option not chosen, an empty square.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    pub action: Action,
}

/// How the owner used a widget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Used {
    /// A button.
    Pressed,
    /// A toggle, to this.
    Toggled(bool),
    /// A slider or stepper, to this value.
    Set(f32),
    /// The button of a row, item of a list or tile at this position.
    Item(usize),
}

/// What goes with a widget's action when it's used.
#[derive(Clone, Debug, PartialEq)]
pub enum Sends {
    Nothing,
    /// A toggle's new state.
    Bool,
    /// A slider's or stepper's new value.
    Number { min: f32, max: f32 },
    /// One of these: each item's value, or its position.
    OneOf(Vec<serde_json::Value>),
}

impl Sends {
    /// Whether `value` is something the widget could send.
    pub fn fits(&self, value: Option<&serde_json::Value>) -> bool {
        use serde_json::Value;
        match (self, value) {
            (Sends::Nothing, None | Some(Value::Null)) | (Sends::Bool, Some(Value::Bool(_))) => true,
            (Sends::Number { min, max }, Some(Value::Number(n))) => n.as_f64().is_some_and(|n| (f64::from(*min)..=f64::from(*max)).contains(&n)),
            (Sends::OneOf(values), Some(value)) => values.iter().any(|v| match (v.as_f64(), value.as_f64()) {
                (Some(a), Some(b)) => a == b,
                _ => v == value,
            }),
            _ => false,
        }
    }

    /// For a message: "no value", "true or false", "a number 0–10", "one of "a", "b"".
    pub fn describe(&self) -> String {
        match self {
            Sends::Nothing => "no value".into(),
            Sends::Bool => "true or false".into(),
            Sends::Number { min, max } => format!("a number {min}–{max}"),
            Sends::OneOf(values) => {
                let some: Vec<String> = values.iter().take(6).map(serde_json::Value::to_string).collect();
                format!("one of {}{}", some.join(", "), if values.len() > some.len() { ", …" } else { "" })
            }
        }
    }
}

/// Something on a widget that can be tapped: the action it runs and what goes with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer<'a> {
    pub action: &'a Action,
    pub sends: Sends,
}

/// Fields a widget kind doesn't use are ignored: models whose tool arguments are constrained
/// to the schema (which lists every kind's fields) tend to fill in extra ones.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Widget {
    /// The current time (and date).
    Clock {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default = "yes")]
        date: bool,
    },
    Text {
        #[serde(default)]
        id: Option<WidgetId>,
        text: String,
        #[serde(default)]
        size: TextSize,
        #[serde(default)]
        align: Align,
        #[serde(default)]
        color: Option<Color>,
    },
    /// A headline number.
    Stat {
        #[serde(default)]
        id: Option<WidgetId>,
        label: String,
        #[serde(deserialize_with = "string_or_number")]
        value: String,
        #[serde(default)]
        unit: Option<String>,
        #[serde(default)]
        trend: Option<Trend>,
        #[serde(default)]
        align: Align,
        /// Colours the value.
        #[serde(default)]
        color: Option<Color>,
        /// A small trend line under the value.
        #[serde(default)]
        points: Option<Vec<f32>>,
    },
    List {
        #[serde(default)]
        id: Option<WidgetId>,
        items: Vec<ListItem>,
        #[serde(default)]
        checkable: bool,
        /// What tapping an item does; the item's value (or position) goes with it.
        #[serde(default)]
        action: Option<Action>,
    },
    Table(Table),
    Progress {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
        value: f32,
        #[serde(default = "one")]
        max: f32,
        #[serde(default)]
        color: Option<Color>,
    },
    Chart(Chart),
    /// Counts down on the device from when the scene is shown.
    Countdown {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
        seconds: u32,
    },
    Icon {
        #[serde(default)]
        id: Option<WidgetId>,
        name: IconName,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        align: Align,
        #[serde(default)]
        color: Option<Color>,
    },
    Qr {
        #[serde(default)]
        id: Option<WidgetId>,
        payload: String,
        #[serde(default)]
        label: Option<String>,
    },
    Button {
        #[serde(default)]
        id: Option<WidgetId>,
        label: String,
        /// Unset: the accent.
        #[serde(default)]
        color: Option<Color>,
        action: Action,
    },
    /// Buttons side by side, sharing the card's width.
    Buttons {
        #[serde(default)]
        id: Option<WidgetId>,
        buttons: Vec<BarButton>,
    },
    Toggle {
        #[serde(default)]
        id: Option<WidgetId>,
        label: String,
        on: bool,
        #[serde(default)]
        action: Option<Action>,
    },
    Slider {
        #[serde(default)]
        id: Option<WidgetId>,
        label: String,
        value: f32,
        #[serde(default)]
        min: f32,
        #[serde(default = "one_hundred")]
        max: f32,
        #[serde(default)]
        action: Option<Action>,
    },
    /// A number with − and + beside it: a score, a count, a setting changed a step at a time.
    Stepper {
        #[serde(default)]
        id: Option<WidgetId>,
        label: String,
        value: f32,
        #[serde(default)]
        min: f32,
        #[serde(default = "one_hundred")]
        max: f32,
        /// How much a tap adds or takes away.
        #[serde(default = "one")]
        step: f32,
        #[serde(default)]
        unit: Option<String>,
        /// Runs on each tap, with the new value.
        #[serde(default)]
        action: Option<Action>,
    },
    /// Equal columns side by side: a week of weather, rooms, scores.
    Tiles {
        #[serde(default)]
        id: Option<WidgetId>,
        tiles: Vec<Tile>,
        /// What tapping a tile does; the tile's position (from 0) goes with it.
        #[serde(default)]
        action: Option<Action>,
    },
    /// Events in time order: a day's calendar.
    Agenda {
        #[serde(default)]
        id: Option<WidgetId>,
        events: Vec<Event>,
    },
    /// A ring filled from min to max.
    Gauge {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
        value: f32,
        #[serde(default)]
        min: f32,
        #[serde(default = "one_hundred")]
        max: f32,
        #[serde(default)]
        unit: Option<String>,
        #[serde(default)]
        color: Option<Color>,
    },
    /// Tags in a row, wrapping.
    Chips {
        #[serde(default)]
        id: Option<WidgetId>,
        chips: Vec<Chip>,
    },
    /// A line between widgets, with an optional caption.
    Divider {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
    },
}

impl Widget {
    pub fn id(&self) -> Option<&WidgetId> {
        match self {
            Self::Clock { id, .. }
            | Self::Text { id, .. }
            | Self::Stat { id, .. }
            | Self::List { id, .. }
            | Self::Table(Table { id, .. })
            | Self::Progress { id, .. }
            | Self::Chart(Chart { id, .. })
            | Self::Countdown { id, .. }
            | Self::Icon { id, .. }
            | Self::Qr { id, .. }
            | Self::Button { id, .. }
            | Self::Buttons { id, .. }
            | Self::Toggle { id, .. }
            | Self::Slider { id, .. }
            | Self::Stepper { id, .. }
            | Self::Tiles { id, .. }
            | Self::Agenda { id, .. }
            | Self::Gauge { id, .. }
            | Self::Chips { id, .. }
            | Self::Divider { id, .. } => id.as_ref(),
        }
    }

    /// What using it does, for the widgets that do something (one for each button of a row).
    pub fn actions(&self) -> Vec<&Action> {
        match self {
            Self::Button { action, .. } => vec![action],
            Self::Buttons { buttons, .. } => buttons.iter().map(|b| &b.action).collect(),
            Self::Toggle { action, .. }
            | Self::Slider { action, .. }
            | Self::Stepper { action, .. }
            | Self::List { action, .. }
            | Self::Tiles { action, .. } => action.iter().collect(),
            _ => Vec::new(),
        }
    }

    fn actions_mut(&mut self) -> Vec<&mut Action> {
        match self {
            Self::Button { action, .. } => vec![action],
            Self::Buttons { buttons, .. } => buttons.iter_mut().map(|b| &mut b.action).collect(),
            Self::Toggle { action, .. }
            | Self::Slider { action, .. }
            | Self::Stepper { action, .. }
            | Self::List { action, .. }
            | Self::Tiles { action, .. } => action.iter_mut().collect(),
            _ => Vec::new(),
        }
    }

    /// The action that using it this way runs, and the value that goes with it. `None`: nothing
    /// to run (no action, or the widget can't be used that way).
    pub fn used(&self, how: Used) -> Option<(&Action, Option<serde_json::Value>)> {
        // Three decimals: what a step of 0.1 adds up to, without the float's tail.
        let number = |v: f32| serde_json::Number::from_f64((f64::from(v) * 1000.0).round() / 1000.0).map(serde_json::Value::Number);
        match (self, how) {
            (Self::Button { action, .. }, Used::Pressed) => Some((action, None)),
            (Self::Buttons { buttons, .. }, Used::Item(i)) => buttons.get(i).map(|b| (&b.action, None)),
            (Self::Toggle { action: Some(action), .. }, Used::Toggled(on)) => Some((action, Some(on.into()))),
            (Self::Slider { action: Some(action), min, max, .. }, Used::Set(v)) => Some((action, number(v.clamp(*min, *max).round()))),
            (Self::Stepper { action: Some(action), min, max, .. }, Used::Set(v)) => Some((action, number(v.clamp(*min, *max)))),
            (Self::List { items, action: Some(action), .. }, Used::Item(i)) => items.get(i).map(|item| (action, Some(item.tap_value(i)))),
            (Self::Tiles { tiles, action: Some(action), .. }, Used::Item(i)) if i < tiles.len() => Some((action, Some(i.into()))),
            _ => None,
        }
    }

    /// Everything on it that can be tapped.
    pub fn offers(&self) -> Vec<Offer<'_>> {
        fn one(action: &Option<Action>, sends: Sends) -> Vec<Offer<'_>> {
            action.iter().map(|action| Offer { action, sends: sends.clone() }).collect()
        }
        match self {
            Self::Button { action, .. } => vec![Offer { action, sends: Sends::Nothing }],
            Self::Buttons { buttons, .. } => buttons.iter().map(|b| Offer { action: &b.action, sends: Sends::Nothing }).collect(),
            Self::Toggle { action, .. } => one(action, Sends::Bool),
            Self::Slider { action, min, max, .. } | Self::Stepper { action, min, max, .. } => one(action, Sends::Number { min: *min, max: *max }),
            Self::List { items, action, .. } => one(action, Sends::OneOf(items.iter().enumerate().map(|(i, item)| item.tap_value(i)).collect())),
            Self::Tiles { tiles, action, .. } => one(action, Sends::OneOf((0..tiles.len()).map(Into::into).collect())),
            _ => Vec::new(),
        }
    }

    /// Every text it shows, for [`Scene::notes`].
    fn shown_texts(&self) -> Vec<&str> {
        fn opt(s: &Option<String>) -> Option<&str> {
            s.as_deref()
        }
        match self {
            Self::Clock { .. } | Self::Chart(_) | Self::Qr { .. } => Vec::new(),
            Self::Text { text, .. } => vec![text],
            Self::Stat { label, value, unit, .. } => [Some(label.as_str()), Some(value.as_str()), opt(unit)].into_iter().flatten().collect(),
            Self::List { items, .. } => items.iter().flat_map(|i| [Some(i.text()), i.detail()]).flatten().collect(),
            Self::Table(table) => {
                let (columns, rows) = table.grid();
                columns.into_iter().map(|(label, _)| label).chain(rows.into_iter().flatten()).collect()
            }
            Self::Progress { label, .. } | Self::Countdown { label, .. } | Self::Icon { label, .. } | Self::Divider { label, .. } => {
                opt(label).into_iter().collect()
            }
            Self::Gauge { label, unit, .. } => [opt(label), opt(unit)].into_iter().flatten().collect(),
            Self::Tiles { tiles, .. } => tiles.iter().flat_map(|t| [Some(t.label.as_str()), opt(&t.value), opt(&t.detail)]).flatten().collect(),
            Self::Agenda { events, .. } => {
                events.iter().flat_map(|e| [Some(e.time.as_str()), opt(&e.end), Some(e.title.as_str()), opt(&e.detail)]).flatten().collect()
            }
            Self::Chips { chips, .. } => chips.iter().map(|c| c.text.as_str()).collect(),
            Self::Buttons { buttons, .. } => buttons.iter().map(|b| b.label.as_str()).collect(),
            Self::Stepper { label, unit, .. } => [Some(label.as_str()), opt(unit)].into_iter().flatten().collect(),
            Self::Button { label, .. } | Self::Toggle { label, .. } | Self::Slider { label, .. } => vec![label],
        }
    }

    /// The colours it uses.
    fn colors(&self) -> Vec<Color> {
        match self {
            Self::Text { color, .. }
            | Self::Stat { color, .. }
            | Self::Progress { color, .. }
            | Self::Icon { color, .. }
            | Self::Button { color, .. }
            | Self::Gauge { color, .. } => color.iter().copied().collect(),
            Self::Buttons { buttons, .. } => buttons.iter().filter_map(|b| b.color).collect(),
            Self::Table(table) => table.colors(),
            Self::Chart(chart) => chart.series.iter().filter_map(|s| s.color).collect(),
            Self::Tiles { tiles, .. } => tiles.iter().filter_map(|t| t.color).collect(),
            Self::Agenda { events, .. } => events.iter().filter_map(|e| e.color).collect(),
            Self::Chips { chips, .. } => chips.iter().filter_map(|c| c.color).collect(),
            _ => Vec::new(),
        }
    }

    /// Checks what serde can't; returns the field and the problem.
    fn check(&self) -> Result<(), (&'static str, String)> {
        let finite = |name: &'static str, v: f32| {
            if v.is_finite() {
                Ok(())
            } else {
                Err((name, "must be a number".into()))
            }
        };
        for action in self.actions() {
            if let Action::Event(event) = action
                && serde_json::Value::Object(event.args.clone()).to_string().len() > MAX_EVENT_ARGS
            {
                return Err(("action.args", format!("must be at most {MAX_EVENT_ARGS} bytes")));
            }
        }
        match self {
            Self::List { items, .. } if items.is_empty() || items.len() > MAX_LIST_ITEMS => {
                Err(("items", format!("must have 1–{MAX_LIST_ITEMS} entries")))
            }
            Self::List { items, .. }
                if items.iter().any(|i| matches!(i, ListItem::Detailed { value: Some(ItemValue::Text(v)), .. } if v.len() > MAX_ITEM_VALUE)) =>
            {
                Err(("items", format!("an item's value must be at most {MAX_ITEM_VALUE} characters")))
            }
            Self::Stat { points: Some(points), .. } => {
                if !(2..=MAX_SPARK_POINTS).contains(&points.len()) {
                    Err(("points", format!("must have 2–{MAX_SPARK_POINTS} values")))
                } else if points.iter().any(|p| !p.is_finite()) {
                    Err(("points", "must all be numbers".into()))
                } else {
                    Ok(())
                }
            }
            Self::Progress { value, max, .. } => {
                finite("value", *value)?;
                finite("max", *max)?;
                if *max <= 0.0 {
                    Err(("max", "must be above 0".into()))
                } else if !(0.0..=*max).contains(value) {
                    Err(("value", format!("must be between 0 and max ({max})")))
                } else {
                    Ok(())
                }
            }
            Self::Countdown { seconds, .. }
                if *seconds == 0 || *seconds > MAX_COUNTDOWN_SECONDS =>
            {
                Err(("seconds", format!("must be 1–{MAX_COUNTDOWN_SECONDS}")))
            }
            Self::Qr { payload, .. } if payload.is_empty() || payload.len() > 256 => {
                Err(("payload", "must be 1–256 bytes".into()))
            }
            Self::Slider {
                value, min, max, ..
            } => {
                finite("value", *value)?;
                finite("min", *min)?;
                finite("max", *max)?;
                if min >= max {
                    Err(("max", "must be above min".into()))
                } else if !(*min..=*max).contains(value) {
                    Err(("value", "must be between min and max".into()))
                } else {
                    Ok(())
                }
            }
            Self::Stepper { value, min, max, step, .. } => {
                finite("value", *value)?;
                finite("min", *min)?;
                finite("max", *max)?;
                finite("step", *step)?;
                if min >= max {
                    Err(("max", "must be above min".into()))
                } else if !(*min..=*max).contains(value) {
                    Err(("value", "must be between min and max".into()))
                } else if *step <= 0.0 {
                    Err(("step", "must be above 0".into()))
                } else {
                    Ok(())
                }
            }
            Self::Tiles { tiles, .. } if !(MIN_TILES..=MAX_TILES).contains(&tiles.len()) => {
                Err(("tiles", format!("must have {MIN_TILES}–{MAX_TILES} tiles")))
            }
            Self::Agenda { events, .. } if events.is_empty() || events.len() > MAX_EVENTS => {
                Err(("events", format!("must have 1–{MAX_EVENTS} events (show the next ones)")))
            }
            Self::Chips { chips, .. } if chips.is_empty() || chips.len() > MAX_CHIPS => {
                Err(("chips", format!("must have 1–{MAX_CHIPS} chips")))
            }
            Self::Gauge { value, min, max, .. } => {
                finite("value", *value)?;
                finite("min", *min)?;
                finite("max", *max)?;
                if min >= max { Err(("max", "must be above min".into())) } else { Ok(()) }
            }
            Self::Buttons { buttons, .. } if buttons.is_empty() || buttons.len() > MAX_BAR_BUTTONS => {
                Err(("buttons", format!("must have 1–{MAX_BAR_BUTTONS} buttons (more go in a second row)")))
            }
            Self::Buttons { buttons, .. } if buttons.iter().any(|b| b.label.trim().is_empty()) => Err(("buttons", "every button needs a label".into())),
            Self::Buttons { buttons, .. } if buttons.iter().any(|b| matches!(&b.action, Action::Tool(t) if t.value_arg.is_some())) => {
                Err(("buttons", "a button passes no value".into()))
            }
            Self::Button {
                action: Action::Tool(t),
                ..
            } if t.value_arg.is_some() => Err((
                "action.value_arg",
                "a button passes no value".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Bytes of text, for the scene-wide cap.
    fn text_len(&self) -> usize {
        let opt = |s: &Option<String>| s.as_ref().map_or(0, String::len);
        match self {
            Self::Clock { .. } => 0,
            Self::Text { text, .. } => text.len(),
            Self::Stat {
                label, value, unit, ..
            } => label.len() + value.len() + opt(unit),
            Self::List { items, .. } => items
                .iter()
                .map(|i| i.text().len() + i.detail().map_or(0, str::len))
                .sum(),
            Self::Table(table) => table.text_len(),
            Self::Chart(chart) => chart.text_len(),
            Self::Progress { label, .. }
            | Self::Countdown { label, .. }
            | Self::Icon { label, .. }
            | Self::Divider { label, .. } => opt(label),
            Self::Gauge { label, unit, .. } => opt(label) + opt(unit),
            Self::Tiles { tiles, .. } => tiles.iter().map(Tile::text_len).sum(),
            Self::Agenda { events, .. } => events.iter().map(Event::text_len).sum(),
            Self::Chips { chips, .. } => chips.iter().map(|c| c.text.len()).sum(),
            Self::Qr { payload, label, .. } => payload.len() + opt(label),
            Self::Buttons { buttons, .. } => buttons.iter().map(|b| b.label.len()).sum(),
            Self::Stepper { label, unit, .. } => label.len() + opt(unit),
            Self::Button { label, .. }
            | Self::Toggle { label, .. }
            | Self::Slider { label, .. } => label.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    #[serde(default)]
    pub span: Span,
    /// Unset: as many as its widgets need.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<Rows>,
    /// Unset: the first free spot that fits (in this column or row, if one is given).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<Col>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<Row>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_align: Align,
    pub widgets: Vec<Widget>,
}

/// The JSON shape the agent sends; [`Scene::parse`] validates it into a [`Scene`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneSpec {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    keep: Keep,
    cards: Vec<Card>,
}

/// A validated scene: within all caps, ids unique, numbers in range.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Scene {
    title: Option<String>,
    keep: Keep,
    cards: Vec<Card>,
    #[serde(skip)]
    layout: layout::Layout,
}

/// `card` with its widgets' ids removed.
fn without_ids(card: &Card) -> Option<Card> {
    let mut value = serde_json::to_value(card).ok()?;
    for widget in value.get_mut("widgets")?.as_array_mut()? {
        if let Some(object) = widget.as_object_mut() {
            object.remove("id");
        }
    }
    serde_json::from_value(value).ok()
}

impl Scene {
    /// Parses and validates the agent's JSON (a string or an already-parsed value).
    pub fn parse(json: &str) -> Result<Scene, String> {
        let deserializer = &mut serde_json::Deserializer::from_str(json);
        let spec: SceneSpec = serde_path_to_error::deserialize(deserializer).map_err(|e| {
            let path = e.path().to_string();
            // The path says where; serde_json's line/column only adds noise for the model.
            let message = e.inner().to_string();
            let message = message
                .rsplit_once(" at line ")
                .map_or(message.as_str(), |(m, _)| m);
            if path == "." {
                message.to_owned()
            } else {
                format!("{path}: {message}")
            }
        })?;
        Self::new(spec.title, spec.keep, spec.cards)
    }

    pub fn new(title: Option<String>, keep: Keep, cards: Vec<Card>) -> Result<Scene, String> {
        if cards.is_empty() || cards.len() > MAX_CARDS {
            return Err(format!("cards: must have 1–{MAX_CARDS} cards"));
        }
        let widgets: usize = cards.iter().map(|c| c.widgets.len()).sum();
        if widgets > MAX_WIDGETS {
            return Err(format!(
                "cards: at most {MAX_WIDGETS} widgets in total, got {widgets}"
            ));
        }
        let mut text = title.as_ref().map_or(0, String::len);
        let mut ids: Vec<&WidgetId> = Vec::new();
        for (c, card) in cards.iter().enumerate() {
            if card.widgets.is_empty() {
                return Err(format!("cards[{c}].widgets: must have at least one widget"));
            }
            text += card.title.as_ref().map_or(0, String::len);
            for (w, widget) in card.widgets.iter().enumerate() {
                widget.check().map_err(|(field, problem)| {
                    format!("cards[{c}].widgets[{w}].{field}: {problem}")
                })?;
                text += widget.text_len();
                if let Some(id) = widget.id() {
                    if ids.contains(&id) {
                        return Err(format!(
                            "cards[{c}].widgets[{w}].id: {:?} is used twice",
                            id.as_str()
                        ));
                    }
                    ids.push(id);
                }
            }
        }
        if text > MAX_TEXT_BYTES {
            return Err(format!(
                "too much text: {text} bytes, at most {MAX_TEXT_BYTES}"
            ));
        }
        let layout = layout::lay_out(&cards)?;
        Ok(Scene { title, keep, cards, layout })
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Every text on it, in order: its title, then each card's title and its widgets' texts.
    /// Everything on the scene that can be tapped.
    pub fn offers(&self) -> Vec<Offer<'_>> {
        self.cards.iter().flat_map(|c| c.widgets.iter().flat_map(Widget::offers)).collect()
    }

    pub fn texts(&self) -> Vec<&str> {
        let cards = self.cards.iter().flat_map(|c| c.title.as_deref().into_iter().chain(c.widgets.iter().flat_map(Widget::shown_texts)));
        self.title.as_deref().into_iter().chain(cards).filter(|t| !t.trim().is_empty()).collect()
    }

    pub fn keep(&self) -> Keep {
        self.keep
    }

    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// What each widget that does something does.
    pub fn actions(&self) -> impl Iterator<Item = &Action> {
        self.cards.iter().flat_map(|c| &c.widgets).flat_map(Widget::actions)
    }

    /// Whether a widget hands its taps to a live program (`{"event": …}`): only a live program's
    /// scene may.
    pub fn has_events(&self) -> bool {
        self.actions().any(|a| matches!(a, Action::Event(_)))
    }

    /// The scene with every action replaced by `change`'s (the layout doesn't depend on them).
    pub fn map_actions(mut self, change: impl Fn(Action) -> Action) -> Scene {
        for action in self.cards.iter_mut().flat_map(|c| &mut c.widgets).flat_map(Widget::actions_mut) {
            *action = change(action.clone());
        }
        self
    }

    /// Where each card is on the grid and how tall its widgets are, in card order.
    pub fn layout(&self) -> &layout::Layout {
        &self.layout
    }

    /// The grid as text for the agent ([`layout::map`]).
    pub fn layout_map(&self) -> String {
        layout::map(&self.cards, &self.layout)
    }

    /// Changes the widget with `id`: the fields in `patch` replace its own (its `type` and `id`
    /// can't change), and the result is validated like a new scene.
    pub fn update(&mut self, id: &str, patch: &serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
        if patch.contains_key("type") || patch.contains_key("id") {
            return Err("fields: a widget's type and id can't be changed".into());
        }
        let (c, w) = self
            .cards
            .iter()
            .enumerate()
            .find_map(|(c, card)| card.widgets.iter().position(|w| w.id().is_some_and(|i| i.as_str() == id)).map(|w| (c, w)))
            .ok_or_else(|| format!("id: no widget with id {id:?} on screen"))?;
        let mut value = serde_json::to_value(&self.cards[c].widgets[w]).map_err(|e| e.to_string())?;
        let object = value.as_object_mut().expect("widgets serialise as objects");
        for (key, field) in patch {
            object.insert(key.clone(), field.clone());
        }
        let widget: Widget = serde_path_to_error::deserialize(value).map_err(|e| {
            let message = e.inner().to_string();
            let message = message.rsplit_once(" at line ").map_or(message.as_str(), |(m, _)| m).to_owned();
            // serde loses the field path inside a tagged enum; the message names the field.
            let path = e.path().to_string();
            if path == "." { format!("fields: {message}") } else { format!("fields.{path}: {message}") }
        })?;
        let mut cards = self.cards.clone();
        cards[c].widgets[w] = widget;
        *self = Scene::new(self.title.clone(), self.keep, cards)?;
        Ok(())
    }

    /// JSON for storage; [`Scene::parse`] reads it back.
    /// This scene (the home scene) with `extra` cards after its own, as many as fit within the
    /// caps; their widget ids are dropped, so cards from different sources can't clash. Also how
    /// many were left out.
    pub fn compose(&self, extra: &[Card]) -> (Scene, usize) {
        let mut cards = self.cards.clone();
        let mut left_out = 0;
        for card in extra {
            let Some(mut card) = without_ids(card) else {
                left_out += 1;
                continue;
            };
            // Placed in the free slots around this scene's own cards.
            (card.col, card.row) = (None, None);
            let mut trial = cards.clone();
            trial.push(card);
            match Scene::new(self.title.clone(), self.keep, trial) {
                Ok(scene) => cards = scene.cards,
                Err(_) => left_out += 1,
            }
        }
        let scene = Scene::new(self.title.clone(), self.keep, cards).expect("every card was checked as it was added");
        (scene, left_out)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("scenes serialise")
    }

    /// The scene as `ui_show` arguments for the model to read, without unset fields.
    pub fn to_compact_json(&self) -> String {
        fn strip(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Object(map) => {
                    map.retain(|_, v| !v.is_null());
                    map.values_mut().for_each(strip);
                }
                serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(self).expect("scenes serialise");
        strip(&mut value);
        value.to_string()
    }

    /// The default idle screen: a large clock.
    pub fn default_home() -> Scene {
        Self::home_clock(Span::FULL)
    }

    /// The default home's clock, `span` columns wide and a screen tall.
    fn home_clock(span: Span) -> Scene {
        let card = Card {
            span,
            rows: Some(Rows(layout::SCREEN_ROWS)),
            col: Some(Col(1)),
            row: Some(Row(1)),
            title: None,
            title_align: Align::default(),
            widgets: vec![Widget::Clock { id: None, date: true }],
        };
        Scene::new(None, Keep::Home, vec![card]).expect("the default home fits")
    }

    /// What the agent should know about how this scene is drawn: custom colours shown as tones,
    /// chart points cut off by the y range, labels or tiles too crowded for their card.
    pub fn notes(&self, custom_colors: bool) -> Vec<String> {
        let mut notes = Vec::new();
        if !custom_colors {
            let mut shown: Vec<String> = Vec::new();
            for color in self.cards.iter().flat_map(|c| &c.widgets).flat_map(Widget::colors) {
                if let Color::Rgb(_) = color
                    && let Resolved::Tone(tone) = color.resolve(false)
                {
                    let line = format!("{} as {}", String::from(color), tone.name());
                    if !shown.contains(&line) {
                        shown.push(line);
                    }
                }
            }
            if !shown.is_empty() {
                notes.push(format!(
                    "custom colours are off in the device's settings, so theme tones were used ({}); use accent, good, warn, danger, info or neutral",
                    shown.join(", ")
                ));
            }
        }
        for grown in &self.layout.grown {
            let card = &self.cards[grown.card];
            notes.push(format!(
                "{} was given rows: {} but its widgets need {} ({}), so it was made taller, with the cards beside it, and what's below moved down",
                layout::card_name(&self.cards, grown.card),
                grown.given,
                grown.needs,
                layout::needs_text(card, card.span.get())
            ));
        }
        if !self.layout.grown.is_empty() && self.layout.rows > layout::SCREEN_ROWS {
            notes.push(format!(
                "the scene is now {} rows deep, more than the {} of a screen, so it scrolls; if it should fit one screen, show it again with \
                 less in those cards (fewer items, no title) or fewer rows for the others",
                self.layout.rows,
                layout::SCREEN_ROWS
            ));
        }
        for placed in &self.layout.cards {
            let card = &self.cards[placed.card];
            let width = content_width(placed.span);
            let grows = placed.widgets.iter().any(|w| w.plot.is_some()) || card.widgets.iter().any(|w| matches!(w, Widget::Clock { .. }));
            let spare = layout::content_height(placed.rows, card.title.as_deref().is_some_and(|t| !t.is_empty())) - placed.used;
            if !grows && card.rows.is_some_and(|given| given.get() == placed.rows) && spare >= 2 * (layout::ROW_HEIGHT + layout::GAP) {
                let fits = placed.rows - (spare / (layout::ROW_HEIGHT + layout::GAP)) as u8;
                notes.push(format!(
                    "cards[{}] has {} empty rows at the bottom; rows: {fits} would hold it",
                    placed.card,
                    placed.rows - fits
                ));
            }
            for (w, widget) in card.widgets.iter().enumerate() {
                let at = format!("cards[{}].widgets[{w}]", placed.card);
                // What a script that read something missing leaves on the screen.
                if let Some(slip) = widget.shown_texts().into_iter().find_map(slip) {
                    notes.push(format!(
                        "{at} ({}) shows \"{slip}\": a value that wasn't there was put on the screen; check the field names it was read from",
                        layout::describe(widget)
                    ));
                }
                if let Widget::List { items, .. } = widget {
                    if items.iter().any(|i| i.text().trim().is_empty()) {
                        notes.push(format!("{at}: some list items have no text; check the field their text is read from"));
                    } else if items.len() > 1 && items.iter().all(|i| (i.text(), i.detail()) == (items[0].text(), items[0].detail())) {
                        notes.push(format!("{at}: all {} list items read the same (\"{}\"); check what each is made from", items.len(), items[0].text()));
                    }
                }
                match widget {
                    Widget::Chart(chart) => {
                        let outside = chart.points_outside();
                        if outside > 0 {
                            notes.push(format!("{at}: {outside} points are outside y_min..y_max and are cut off at the edge"));
                        }
                        let geometry = chart.geometry(width);
                        if geometry.label_stride > 1 {
                            notes.push(format!(
                                "{at}: the labels don't all fit, so every {} is shown; use shorter labels or a wider card",
                                ordinal(geometry.label_stride)
                            ));
                        }
                    }
                    Widget::Buttons { buttons, .. } if buttons.iter().any(|b| !layout::bar_label_fits(&b.label, buttons.len(), width)) => {
                        notes.push(format!(
                            "{at}: the labels of {} buttons don't fit side by side in a {}-column card, so they are cut short; use a wider span, shorter labels or fewer buttons",
                            buttons.len(),
                            placed.span
                        ));
                    }
                    Widget::Tiles { tiles, .. } if width / tiles.len() as u32 <= MIN_TILE_WIDTH => {
                        notes.push(format!(
                            "{at}: {} tiles are cramped in a {}-column card; use a wider span or fewer tiles",
                            tiles.len(),
                            placed.span
                        ));
                    }
                    Widget::Gauge { value, min, max, .. } if value < min || value > max => {
                        notes.push(format!("{at}: value {value} is outside {min}..{max}; the ring shows it at the end"));
                    }
                    _ => {}
                }
            }
        }
        notes
    }

    /// The default home with its clock at half width, leaving room beside it for live cards.
    pub fn default_home_beside() -> Scene {
        Self::home_clock(Span(2))
    }
}

/// The word in `text` that a script's slip leaves behind (a missing field, arithmetic on one, an
/// object written as text), if there is one.
fn slip(text: &str) -> Option<&'static str> {
    if text.contains("[object Object]") {
        return Some("[object Object]");
    }
    let words = || text.split(|c: char| !c.is_alphanumeric());
    ["undefined", "NaN"].into_iter().find(|slip| words().any(|w| w == *slip)).or_else(|| (text.trim() == "null").then_some("null"))
}

/// Narrower tiles can't show a figure legibly.
const MIN_TILE_WIDTH: u32 = 56;

pub use layout::content_width;

fn ordinal(n: usize) -> String {
    match n {
        2 => "second".into(),
        3 => "third".into(),
        n => format!("{n}th"),
    }
}

/// JSON Schema for one widget: every field any widget kind takes, so servers that constrain
/// tool arguments to the schema still let the model write them. `custom_colors`: whether
/// `#rrggbb` colours are drawn (otherwise only tones are offered).
fn widget_schema(custom_colors: bool) -> serde_json::Value {
    use serde_json::json;
    let icons: Vec<serde_json::Value> = IconName::ALL.iter().map(|n| serde_json::to_value(n).expect("icon names")).collect();
    let tones: Vec<&str> = Tone::ALL.iter().map(|t| t.name()).collect();
    let color = if custom_colors {
        json!({ "type": "string", "description": format!("A theme tone ({}) or #rrggbb.", tones.join(", ")) })
    } else {
        json!({ "type": "string", "enum": tones, "description": "A theme tone; reads well in light and dark themes." })
    };
    let align = json!({ "type": "string", "enum": ["start", "center", "end"] });
    let action = json!({
        "type": "object",
        "description": "{\"say\": text} acts as if the user said it; {\"tool\": name, \"args\": {...}, \"value_arg\": name} calls a tool, passing a toggle, slider or stepper value, the tapped list item's value or the tapped tile's position as value_arg.",
        "properties": {
            "say": { "type": "string" },
            "tool": { "type": "string" },
            "args": { "type": "object" },
            "value_arg": { "type": "string" }
        }
    });
    let points = json!({
        "type": "array",
        "items": { "type": "number" },
        "minItems": 2,
        "maxItems": MAX_CHART_POINTS,
        "description": "chart: the numbers to plot, e.g. [3, 5, 2]; stat: a small trend line under the figure."
    });
    let tiles = json!({
        "type": "array",
        "minItems": MIN_TILES,
        "maxItems": MAX_TILES,
        "items": {
            "type": "object",
            "properties": {
                "label": { "type": "string" },
                "icon": { "type": "string", "enum": icons },
                "value": { "type": ["string", "number"] },
                "detail": { "type": "string" },
                "color": color
            },
            "required": ["label"]
        }
    });
    let events = json!({
        "type": "array",
        "maxItems": MAX_EVENTS,
        "items": {
            "type": "object",
            "properties": {
                "time": { "type": "string", "description": "As it should read: \"9:30\", \"All day\"." },
                "end": { "type": "string" },
                "title": { "type": "string" },
                "detail": { "type": "string" },
                "state": { "type": "string", "enum": ["past", "now", "next"], "description": "past is dimmed; now is highlighted." },
                "color": color
            },
            "required": ["time", "title"]
        }
    });
    let chips = json!({
        "type": "array",
        "maxItems": MAX_CHIPS,
        "items": {
            "anyOf": [
                { "type": "string" },
                { "type": "object", "properties": { "text": { "type": "string" }, "color": color }, "required": ["text"] }
            ]
        },
        "description": "chips: short tags, each a string or {text, color}."
    });
    let series = json!({
        "type": "array",
        "maxItems": MAX_SERIES,
        "items": { "type": "object", "properties": { "name": { "type": "string" }, "points": points, "color": color }, "required": ["points"] },
        "description": "chart: up to 3 series of the same length instead of points; named series get a legend."
    });
    let rows = json!({
        "type": "array",
        "maxItems": MAX_TABLE_ROWS,
        "items": {
            "type": "array",
            "items": {
                "anyOf": [
                    { "type": ["string", "number"] },
                    { "type": "object", "properties": { "text": { "type": ["string", "number"] }, "color": color }, "required": ["text"] }
                ]
            },
            "minItems": 1,
            "maxItems": MAX_COLUMNS
        },
        "description": "table: [[cell, ...], ...], each cell text or {text, color} for one that stands out. Without columns, two cells a row read as key/value."
    });
    let columns = json!({
        "type": "array",
        "maxItems": MAX_COLUMNS,
        "items": { "type": "object", "properties": { "label": { "type": "string" }, "align": align } },
        "description": "table: header labels; numbers align to the end unless align says otherwise."
    });
    let items = json!({
        "type": "array",
        "maxItems": MAX_LIST_ITEMS,
        "items": {
            "anyOf": [
                { "type": "string" },
                {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "detail": { "type": "string" },
                        "checked": { "type": "boolean" },
                        "value": { "type": ["string", "number"], "description": "What a tap on this item passes to the list's action, instead of its position." }
                    },
                    "required": ["text"]
                }
            ]
        },
        "description": "list: the entries, each a string or {text, detail, checked, value}, e.g. [\"milk\", \"eggs\"]."
    });
    let buttons = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": MAX_BAR_BUTTONS,
        "items": {
            "type": "object",
            "properties": { "label": { "type": "string" }, "color": color, "action": action.clone() },
            "required": ["label", "action"]
        },
        "description": "buttons: the buttons of the row, left to right, each {label, action, color?}."
    });
    json!({
        "type": "object",
        "description": "Fields by type: clock {date?}; text {text, size?, align?, color?}; \
            stat {label, value, unit?, trend?, align?, color?, points? (a small trend line)}; \
            list {items, checkable?, action? (a tap on an item)}; table {rows, columns?, striped?} (a cell: text or {text, color}); progress {label?, value, max?, color?}; \
            chart {label?, style?, points | series, labels?, y_min?, y_max?, y_step?, unit?, grid?, values?, height?}; \
            countdown {label?, seconds}; icon {name, label?, align?, color?}; qr {payload, label?}; \
            button {label, action, color?}; buttons {buttons} (2–6 side by side, each {label, action, color?}); toggle {label, on, action?}; \
            slider {label, value, min?, max?, action?}; stepper {label, value, min?, max?, step?, unit?, action?} (a number with − and +); \
            tiles {tiles, action? (a tap on a tile)} (equal columns, e.g. a week's forecast); agenda {events} (a day's calendar); \
            gauge {value, min?, max?, label?, unit?, color?}; chips {chips} (tags); divider {label?}.",
        // In the order a model writes them: servers that hold tool arguments to the schema keep its
        // property order, so a field listed before one already written can no longer be added.
        "properties": {
            "type": {
                "type": "string",
                "enum": ["clock", "text", "stat", "list", "table", "progress", "chart", "countdown", "icon", "qr", "button", "buttons", "toggle", "slider", "stepper", "tiles", "agenda", "gauge", "chips", "divider"]
            },
            "id": { "type": "string", "description": "a-z, 0-9, _ and -; lets ui_update change this widget later." },
            "name": { "type": "string", "enum": icons },
            "payload": { "type": "string", "description": "QR code content, e.g. a URL." },
            "label": { "type": "string", "description": "The caption (chart, progress, gauge, icon, ...)." },
            "text": { "type": "string" },
            "size": { "type": "string", "enum": ["small", "body", "large", "huge"] },
            "value": { "type": ["number", "string"], "description": "stat: the figure; progress: 0..max; slider, stepper and gauge: min..max." },
            "unit": { "type": "string", "description": "stat and gauge: after the figure; chart: after the axis numbers (\"°\", \"%\")." },
            "min": { "type": "number" },
            "max": { "type": "number" },
            "step": { "type": "number", "description": "stepper: what a tap on − or + changes the value by (default 1)." },
            "trend": { "type": "string", "enum": ["up", "down", "flat"] },
            "style": { "type": "string", "enum": ["line", "area", "bars"] },
            "points": points,
            "series": series,
            "labels": {
                "type": "array",
                "items": { "type": "string" },
                "description": "chart: one x label per point, drawn under it (e.g. [\"Mon\", \"Tue\"])."
            },
            "y_min": { "type": "number", "description": "chart: bottom of the axis (default: rounded from the data; bars start at 0)." },
            "y_max": { "type": "number", "description": "chart: top of the axis." },
            "y_step": { "type": "number", "description": "chart: the step between the axis's ticks (default: finer the taller the plot); widened when the labels wouldn't fit." },
            "grid": { "type": "boolean", "description": "chart: horizontal grid lines (default true)." },
            "values": { "type": "boolean", "description": "chart: true writes each number at its point or bar (a switch; the numbers go in points)." },
            "items": items,
            "checkable": { "type": "boolean" },
            "columns": columns,
            "rows": rows,
            "striped": { "type": "boolean" },
            "tiles": tiles,
            "events": events,
            "chips": chips,
            "buttons": buttons,
            "seconds": { "type": "integer", "minimum": 1, "maximum": MAX_COUNTDOWN_SECONDS },
            "on": { "type": "boolean" },
            "date": { "type": "boolean" },
            "align": align,
            "color": color,
            "height": { "type": "string", "enum": ["small", "medium", "large"] },
            "action": action
        },
        "required": ["type"]
    })
}

/// JSON Schema for the scene the agent passes to its `ui_show` tool.
pub fn schema(custom_colors: bool, placing: layout::Placing) -> serde_json::Value {
    let mut card = serde_json::json!({
        "span": { "type": "integer", "minimum": 1, "maximum": COLUMNS, "description": "Columns, default 4." },
        "rows": { "type": "integer", "minimum": 1, "maximum": layout::MAX_ROWS, "description": "Rows of the grid it covers (6 a screen); made taller if its widgets need more. Leave out to fit the widgets." },
        "col": { "type": "integer", "minimum": 1, "maximum": COLUMNS, "description": "Column of its left edge, from 1." },
        "row": { "type": "integer", "minimum": 1, "maximum": layout::MAX_ROWS, "description": "Row of its top, from 1." },
        "title": { "type": "string" },
        "title_align": { "type": "string", "enum": ["start", "center", "end"], "description": "Default start." },
        "widgets": { "type": "array", "minItems": 1, "items": widget_schema(custom_colors) }
    });
    if placing == layout::Placing::Automatic {
        let card = card.as_object_mut().expect("an object");
        card.remove("col");
        card.remove("row");
    }
    serde_json::json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "description": "Short name, shown in the transcript." },
            "keep": {
                "type": "string",
                "enum": ["shown", "home"],
                "description": "shown (default): stays open until the user closes it or you replace or clear it; home: pin as the idle screen."
            },
            "cards": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_CARDS,
                "description": "Cards fill rows of 4 columns, in order.",
                "items": {
                    "type": "object",
                    "properties": card,
                    "required": ["widgets"]
                }
            }
        },
        "required": ["cards"]
    })
}

/// A stat's figure: models write numbers as often as strings.
fn string_or_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        other => Err(serde::de::Error::custom(format!("expected a string or number, got {other}"))),
    }
}

/// An optional figure, as [`string_or_number`].
fn opt_string_or_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    string_or_number(d).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composes_extra_cards_within_the_caps() {
        let home = Scene::parse(r#"{"keep":"home","cards":[{"span":4,"widgets":[{"type":"clock","id":"c"}]}]}"#).unwrap();
        let live = Scene::parse(r#"{"cards":[{"span":2,"title":"Today","widgets":[{"type":"list","id":"c","items":["Standup"]}]}]}"#).unwrap();
        let (scene, left_out) = home.compose(live.cards());
        assert_eq!((scene.cards().len(), left_out, scene.keep()), (2, 0, Keep::Home));
        let many: Vec<Card> = std::iter::repeat_n(live.cards()[0].clone(), 9).collect();
        let (scene, left_out) = home.compose(&many);
        assert_eq!((scene.cards().len(), left_out), (MAX_CARDS, 9 - (MAX_CARDS - 1)));
    }

    const SHOPPING: &str = r#"{"title":"Shopping","keep":"session","cards":[
        {"span":2,"title":"Groceries","widgets":[{"type":"list","id":"items","checkable":true,
            "items":["milk",{"text":"eggs","checked":true}]}]},
        {"span":1,"widgets":[{"type":"stat","label":"Total","value":"23.40","unit":"$"},
            {"type":"button","label":"Send list","action":{"say":"send the list to my phone"}}]},
        {"span":1,"widgets":[{"type":"toggle","label":"Kitchen light","on":false,
            "action":{"tool":"home__set_light","args":{"room":"kitchen"},"value_arg":"on"}}]}]}"#;

    #[test]
    fn parses_a_scene() {
        let scene = Scene::parse(SHOPPING).unwrap();
        assert_eq!(scene.title(), Some("Shopping"));
        assert_eq!(scene.keep(), Keep::Shown, "session loads as shown");
        assert_eq!(scene.cards().len(), 3);
        let Widget::List {
            items,
            checkable: true,
            ..
        } = &scene.cards()[0].widgets[0]
        else {
            panic!()
        };
        assert!(items[1].checked() && !items[0].checked());
        let Widget::Toggle {
            action: Some(Action::Tool(t)),
            ..
        } = &scene.cards()[2].widgets[0]
        else {
            panic!()
        };
        assert_eq!(t.value_arg.as_deref(), Some("on"));
    }

    #[test]
    fn an_event_action_is_its_own_kind() {
        let button = |action: &str| format!(r#"{{"cards":[{{"widgets":[{{"type":"button","label":"Go","action":{action}}}]}}]}}"#);
        let scene = Scene::parse(&button(r#"{"event":"next","args":{"step":1}}"#)).unwrap();
        assert!(scene.has_events());
        assert!(matches!(scene.actions().next(), Some(Action::Event(e)) if e.event.as_str() == "next" && e.args["step"] == 1));
        assert!(!Scene::parse(&button(r#"{"say":"go"}"#)).unwrap().has_events());
        for bad in [r#"{"event":"next","tool":"x"}"#, r#"{"event":"two words"}"#, r#"{"event":""}"#] {
            assert!(Scene::parse(&button(bad)).is_err(), "{bad}");
        }
        let big = format!(r#"{{"event":"next","args":{{"x":"{}"}}}}"#, "y".repeat(MAX_EVENT_ARGS));
        assert!(Scene::parse(&button(&big)).unwrap_err().contains("action.args"));
    }

    #[test]
    fn a_list_with_an_action_hands_over_the_tapped_item() {
        let list = |items: &str, action: &str| format!(r#"{{"cards":[{{"widgets":[{{"type":"list","items":{items}{action}}}]}}]}}"#);
        let items = r#"["Milk",{"text":"Eggs","value":"eggs"},{"text":"Bread","value":7},{"text":"Tea","detail":"green"}]"#;
        let scene = Scene::parse(&list(items, r#","action":{"event":"open"}"#)).unwrap();
        assert!(matches!(scene.actions().next(), Some(Action::Event(e)) if e.event.as_str() == "open"));
        let Widget::List { items: parsed, .. } = &scene.cards()[0].widgets[0] else { panic!() };
        // Its value, or where it stands in the list.
        let values: Vec<_> = parsed.iter().enumerate().map(|(i, item)| item.tap_value(i)).collect();
        assert_eq!(values, [serde_json::json!(0), serde_json::json!("eggs"), serde_json::json!(7), serde_json::json!(3)]);
        // A list without one has nothing to tap; one in an assistant's scene can't send events.
        assert_eq!(Scene::parse(&list(items, "")).unwrap().actions().count(), 0);
        assert!(scene.has_events());
        let long = format!(r#"[{{"text":"Eggs","value":"{}"}}]"#, "e".repeat(MAX_ITEM_VALUE + 1));
        assert!(Scene::parse(&list(&long, "")).unwrap_err().contains("value must be at most"));
        assert_eq!(serde_json::to_value(&scene).unwrap()["cards"][0]["widgets"][0]["items"][2]["value"], 7);
    }

    #[test]
    fn a_row_of_buttons_has_an_action_each() {
        let bar = |buttons: &str| format!(r#"{{"cards":[{{"span":2,"widgets":[{{"type":"buttons","buttons":[{buttons}]}}]}}]}}"#);
        let two = r#"{"label":"Previous","action":{"event":"prev"}},{"label":"Next","action":{"say":"next page"}}"#;
        let scene = Scene::parse(&bar(two)).unwrap();
        assert_eq!(scene.actions().count(), 2);
        assert!(scene.has_events());
        // One row of the grid high, like a button: the card takes two rows.
        assert_eq!(scene.layout().cards[0].rows, 2);
        assert!(scene.notes(false).is_empty(), "{:?}", scene.notes(false));
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene, "round trip");
        let one = r#"{"label":"Go","action":{"say":"go"}}"#;
        assert!(Scene::parse(&bar(&[one; 7].join(","))).unwrap_err().contains("must have 1–6 buttons"));
        assert!(Scene::parse(&bar("")).unwrap_err().contains("must have 1–6 buttons"));
        // Six one-letter squares fit a narrow card; each can have its own colour.
        let square = r#"{"label":"X","color":"neutral","action":{"event":"cell","args":{"i":0}}}"#;
        let board = Scene::parse(&bar(&[square; 6].join(","))).unwrap();
        assert!(board.notes(false).is_empty(), "{:?}", board.notes(false));
        let Widget::Buttons { buttons, .. } = &board.cards()[0].widgets[0] else { panic!() };
        assert_eq!(buttons[0].color, Some(Color::Tone(Tone::Neutral)));
        assert_eq!(Scene::parse(&board.to_json()).unwrap(), board, "round trip");
        // Four long labels in a narrow card are cut short, and the notes say so.
        let long = r#"{"label":"Previous page","action":{"say":"go"}}"#;
        let cramped = Scene::parse(&bar(&[long; 4].join(","))).unwrap();
        assert!(cramped.notes(false)[0].contains("don't fit side by side"), "{:?}", cramped.notes(false));
    }

    #[test]
    fn a_stepper_passes_its_new_value() {
        let card = |widget: &str| Scene::parse(&format!(r#"{{"cards":[{{"span":2,"widgets":[{widget}]}}]}}"#));
        let scene = card(r#"{"type":"stepper","label":"Home","value":3,"max":20,"unit":"pts","action":{"event":"score","args":{"team":"home"}}}"#).unwrap();
        let stepper = &scene.cards()[0].widgets[0];
        assert!(matches!(stepper, Widget::Stepper { min, step, .. } if *min == 0.0 && *step == 1.0));
        assert_eq!(scene.layout().cards[0].rows, 2);
        assert_eq!(scene.texts(), ["Home", "pts"]);
        let (action, value) = stepper.used(Used::Set(4.0)).unwrap();
        assert!(matches!(action, Action::Event(e) if e.event.as_str() == "score"));
        assert_eq!(value, Some(serde_json::json!(4.0)));
        // Never past its ends, and without a float's tail.
        assert_eq!(stepper.used(Used::Set(21.0)).unwrap().1, Some(serde_json::json!(20.0)));
        let tenths = card(r#"{"type":"stepper","label":"Dose","value":0.2,"max":1,"step":0.1,"action":{"event":"dose"}}"#).unwrap();
        assert_eq!(tenths.cards()[0].widgets[0].used(Used::Set(0.2 + 0.1)).unwrap().1, Some(serde_json::json!(0.3)));
        assert_eq!(stepper.used(Used::Pressed), None);
        assert_eq!(stepper.offers(), [Offer { action, sends: Sends::Number { min: 0.0, max: 20.0 } }]);
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene, "round trip");
        // Without an action it only shows the number.
        assert!(card(r#"{"type":"stepper","label":"Home","value":3}"#).unwrap().cards()[0].widgets[0].offers().is_empty());
        assert!(card(r#"{"type":"stepper","label":"Home","value":30,"max":20}"#).unwrap_err().contains("between min and max"));
        assert!(card(r#"{"type":"stepper","label":"Home","value":3,"step":0}"#).unwrap_err().contains("step: must be above 0"));
    }

    #[test]
    fn what_a_tap_runs_and_sends() {
        let card = |widgets: &str| Scene::parse(&format!(r#"{{"cards":[{{"span":4,"widgets":[{widgets}]}}]}}"#)).unwrap();
        let scene = card(
            r#"{"type":"tiles","tiles":[{"label":"Mon","value":"63°"},{"label":"Tue","value":"58°"}],"action":{"event":"day"}},
               {"type":"tiles","tiles":[{"label":"Mon"},{"label":"Tue"}]},
               {"type":"button","label":"Stop","color":"danger","action":{"event":"stop"}},
               {"type":"toggle","label":"Mute","on":false,"action":{"event":"mute"}},
               {"type":"toggle","label":"Shown only","on":true},
               {"type":"slider","label":"Level","value":40,"action":{"event":"level"}},
               {"type":"list","items":["a",{"text":"b","value":"bee"}],"action":{"event":"open"}}"#,
        );
        let widgets = &scene.cards()[0].widgets;
        let sent = |w: usize, how: Used| widgets[w].used(how).map(|(_, value)| value);
        assert_eq!(sent(0, Used::Item(1)), Some(Some(serde_json::json!(1))));
        assert_eq!(sent(0, Used::Item(2)), None, "no such tile");
        assert_eq!(sent(1, Used::Item(0)), None, "tiles without an action aren't tapped");
        assert_eq!(sent(2, Used::Pressed), Some(None));
        assert_eq!(sent(3, Used::Toggled(true)), Some(Some(serde_json::json!(true))));
        assert_eq!(sent(4, Used::Toggled(false)), None);
        assert_eq!(sent(5, Used::Set(40.4)), Some(Some(serde_json::json!(40.0))));
        assert_eq!(sent(6, Used::Item(1)), Some(Some(serde_json::json!("bee"))));
        // The same, as what could be tapped: a test checks a tap against these.
        let sends: Vec<Sends> = widgets.iter().flat_map(Widget::offers).map(|o| o.sends).collect();
        assert_eq!(sends.len(), 5);
        assert!(sends[0].fits(Some(&serde_json::json!(1))) && !sends[0].fits(Some(&serde_json::json!(2))) && !sends[0].fits(None));
        assert!(sends[1].fits(None) && !sends[1].fits(Some(&serde_json::json!(1))));
        assert!(sends[2].fits(Some(&serde_json::json!(false))) && !sends[2].fits(Some(&serde_json::json!("on"))));
        assert!(sends[3].fits(Some(&serde_json::json!(100))) && !sends[3].fits(Some(&serde_json::json!(101))));
        assert!(sends[4].fits(Some(&serde_json::json!("bee"))) && sends[4].fits(Some(&serde_json::json!(0.0))) && !sends[4].fits(Some(&serde_json::json!("b"))));
        assert_eq!(sends[4].describe(), r#"one of 0, "bee""#);
        // A tile that can be tapped is a pad, a little taller.
        let plain = card(r#"{"type":"tiles","tiles":[{"label":"Mon","value":"63°"},{"label":"Tue","value":"58°"}]}"#);
        assert_eq!(scene.layout().cards[0].widgets[0].height, plain.layout().cards[0].widgets[0].height + 2 * layout::TILE_PAD);
    }

    #[test]
    fn a_wrong_action_says_what_one_is() {
        let button = |action: &str| Scene::parse(&format!(r#"{{"cards":[{{"widgets":[{{"type":"button","label":"Go","action":{action}}}]}}]}}"#));
        let error = button(r#"{"event":"pick","value":3}"#).unwrap_err();
        assert!(error.contains("unknown field `value`") && error.contains("arrives by itself, as ctx.event.value"), "{error}");
        let error = button(r#"{"name":"pick"}"#).unwrap_err();
        assert!(error.contains(r#"an action is {"say": text}, {"tool": name, "args": {...}} or {"event": name, "args": {...}}"#), "{error}");
        assert!(button(r#"{"tool":"x","say":"y"}"#).unwrap_err().contains("a tool action is"));
        assert!(button(r#""go""#).unwrap_err().contains("an action is"));
        // The other forms' fields, left null by a model held to the schema, don't count.
        let scene = button(r#"{"say":null,"tool":"timer_set","args":{"seconds":60},"value_arg":null,"event":null}"#).unwrap();
        assert!(matches!(scene.actions().next(), Some(Action::Tool(t)) if t.tool == "timer_set" && t.value_arg.is_none()));
    }

    #[test]
    fn a_scripts_slips_on_the_screen_are_noted() {
        let scene = |widget: &str| Scene::parse(&format!(r#"{{"cards":[{{"widgets":[{widget}]}}]}}"#)).unwrap().notes(false);
        let notes = scene(r#"{"type":"stat","label":"Outside","value":"undefined°"}"#);
        assert!(notes[0].starts_with("cards[0].widgets[0] (stat \"Outside\") shows \"undefined\""), "{notes:?}");
        assert!(scene(r#"{"type":"text","text":"NaN minutes left"}"#)[0].contains("\"NaN\""));
        assert!(scene(r#"{"type":"list","items":["[object Object]","b"]}"#)[0].contains("[object Object]"));
        assert!(scene(r#"{"type":"list","items":[{"text":"Story","detail":"3 points"},{"text":"Story","detail":"3 points"}]}"#)[0].contains("read the same"));
        assert!(scene(r#"{"type":"list","items":["", "b"]}"#)[0].contains("no text"));
        // Ordinary words are left alone.
        assert!(scene(r#"{"type":"list","items":["Null island","Banana","Undefined behaviour in C"]}"#).is_empty());
        assert!(scene(r#"{"type":"list","items":["Milk","Milk (oat)"]}"#).is_empty());
    }

    #[test]
    fn errors_name_the_path() {
        let bad_span = r#"{"cards":[{"span":5,"widgets":[{"type":"clock"}]}]}"#;
        assert_eq!(
            Scene::parse(bad_span).unwrap_err(),
            "cards[0].span: span must be 1–4"
        );
        let unknown_type = r#"{"cards":[{"widgets":[{"type":"video"}]}]}"#;
        let e = Scene::parse(unknown_type).unwrap_err();
        assert!(
            e.starts_with("cards[0].widgets[0]") && e.contains("unknown variant"),
            "{e}"
        );
        let typo = r#"{"cards":[{"widgets":[{"type":"stat","lable":"x","value":"1"}]}]}"#;
        assert!(Scene::parse(typo).unwrap_err().contains("missing field `label`"));
        let extra = r#"{"cards":[{"widgets":[{"type":"list","items":["a"],"value":"junk"}]}]}"#;
        assert!(Scene::parse(extra).is_ok());
        let range =
            r#"{"cards":[{"widgets":[{"type":"text","text":"a"},{"type":"progress","value":2}]}]}"#;
        assert_eq!(
            Scene::parse(range).unwrap_err(),
            "cards[0].widgets[1].value: must be between 0 and max (1)"
        );
    }

    #[test]
    fn enforces_caps_and_unique_ids() {
        let card = r#"{"widgets":[{"type":"clock"}]}"#;
        let nine = format!(r#"{{"cards":[{}]}}"#, [card; 9].join(","));
        assert!(Scene::parse(&nine).unwrap_err().contains("1–8 cards"));
        assert!(Scene::parse(r#"{"cards":[]}"#).is_err());
        assert!(Scene::parse(r#"{"cards":[{"widgets":[]}]}"#).is_err());
        let dup =
            r#"{"cards":[{"widgets":[{"type":"clock","id":"a"},{"type":"clock","id":"a"}]}]}"#;
        assert!(Scene::parse(dup).unwrap_err().contains("used twice"));
        let long = format!(
            r#"{{"cards":[{{"widgets":[{{"type":"text","text":"{}"}}]}}]}}"#,
            "x".repeat(5000)
        );
        assert!(
            Scene::parse(&long)
                .unwrap_err()
                .starts_with("too much text")
        );
        let nan_chart = r#"{"cards":[{"widgets":[{"type":"chart","points":[1]}]}]}"#;
        assert!(Scene::parse(nan_chart).unwrap_err().contains("2–64"));
    }

    #[test]
    fn updates_a_widget_by_id() {
        let mut scene = Scene::parse(SHOPPING).unwrap();
        let patch = |v: serde_json::Value| v.as_object().unwrap().clone();
        scene.update("items", &patch(serde_json::json!({"items": ["milk", "bread"]}))).unwrap();
        let Widget::List { items, .. } = &scene.cards()[0].widgets[0] else { panic!() };
        assert_eq!(items.len(), 2);
        assert!(scene.update("nope", &patch(serde_json::json!({}))).unwrap_err().contains("no widget"));
        assert!(scene.update("items", &patch(serde_json::json!({"type": "text"}))).is_err());
        let e = scene.update("items", &patch(serde_json::json!({"items": []}))).unwrap_err();
        assert!(e.contains("1–20"), "{e}");
        let e = scene.update("items", &patch(serde_json::json!({"items": 5}))).unwrap_err();
        assert!(e.starts_with("fields") && e.contains("invalid type"), "{e}");
    }

    #[test]
    fn stat_values_may_be_numbers() {
        let scene = Scene::parse(r#"{"cards":[{"widgets":[{"type":"stat","label":"High","value":16.5}]}]}"#).unwrap();
        let Widget::Stat { value, .. } = &scene.cards()[0].widgets[0] else { panic!() };
        assert_eq!(value, "16.5");
    }

    #[test]
    fn the_schema_names_every_field_the_parser_reads() {
        let props = schema(false, layout::Placing::Positions)["properties"]["cards"]["items"]["properties"]["widgets"]["items"]["properties"].clone();
        for field in ["items", "rows", "points", "seconds", "payload", "action", "label", "value", "text"] {
            assert!(props.get(field).is_some(), "{field}");
        }
    }

    /// Every widget kind with every field set.
    const EVERYTHING: &str = r##"{"cards":[
        {"span":2,"title":"Week","title_align":"center","widgets":[
            {"type":"text","id":"t","text":"Hi","size":"large","align":"center","color":"warn"},
            {"type":"stat","label":"High","value":63,"unit":"°","trend":"up","align":"end","color":"#ff8000","points":[1,2,3]},
            {"type":"chart","label":"Highs","style":"bars","series":[{"name":"High","points":[63,65],"color":"accent"},{"name":"Low","points":[46,50],"color":"info"}],
             "labels":["Mon","Tue"],"y_min":30,"y_max":90,"unit":"°","grid":false,"values":true,"height":"large"},
            {"type":"table","columns":[{"label":"Day","align":"start"},{"label":"High"}],"rows":[["Mon","63"]],"striped":true},
            {"type":"progress","label":"Done","value":0.5,"max":1,"color":"good"},
            {"type":"icon","name":"sun","label":"Sunny","align":"center","color":"warn"}]},
        {"span":2,"widgets":[
            {"type":"tiles","tiles":[{"label":"Mon","icon":"sun","value":63,"detail":"46°","color":"warn"},{"label":"Tue","value":"58°"}]},
            {"type":"agenda","events":[{"time":"9:30","end":"10:00","title":"Standup","detail":"Room 2","state":"now","color":"info"}]},
            {"type":"gauge","label":"CPU","value":42,"min":0,"max":100,"unit":"%","color":"danger"},
            {"type":"chips","chips":["home",{"text":"urgent","color":"danger"}]},
            {"type":"divider","label":"Later"}]}]}"##;

    #[test]
    fn parses_every_widget_and_field() {
        let scene = Scene::parse(EVERYTHING).unwrap();
        assert_eq!(scene.cards()[0].title_align, Align::Center);
        let Widget::Chart(chart) = &scene.cards()[0].widgets[2] else { panic!() };
        assert_eq!((chart.series.len(), chart.height, chart.grid), (2, ChartHeight::Large, false));
        let Widget::Tiles { tiles, .. } = &scene.cards()[1].widgets[0] else { panic!() };
        assert_eq!(tiles[0].value.as_deref(), Some("63"));
        let Widget::Chips { chips, .. } = &scene.cards()[1].widgets[3] else { panic!() };
        assert_eq!((chips[0].text.as_str(), chips[1].color), ("home", Some(Color::Tone(Tone::Danger))));
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene, "round trip");
    }

    #[test]
    fn the_schema_describes_every_field_written() {
        let scene = Scene::parse(EVERYTHING).unwrap();
        let full = schema(true, layout::Placing::Positions);
        let card_props = &full["properties"]["cards"]["items"]["properties"];
        let props = &card_props["widgets"]["items"]["properties"];
        let kinds = props["type"]["enum"].as_array().unwrap();
        for card in scene.cards() {
            for key in serde_json::to_value(card).unwrap().as_object().unwrap().keys() {
                assert!(card_props.get(key).is_some(), "card.{key}");
            }
            for widget in &card.widgets {
                let value = serde_json::to_value(widget).unwrap();
                assert!(kinds.contains(&value["type"]), "{}", value["type"]);
                for key in value.as_object().unwrap().keys() {
                    assert!(props.get(key).is_some(), "{}.{key}", value["type"]);
                }
            }
        }
        assert_eq!(kinds.len(), 20, "every kind is in EVERYTHING or the clock/list/countdown/qr/button/buttons/toggle/slider/stepper tests");
        assert!(schema(false, layout::Placing::Positions).to_string().contains("\"enum\":[\"accent\""));
        assert!(!schema(false, layout::Placing::Positions).to_string().contains("#rrggbb"));
    }

    #[test]
    fn notes_explain_what_was_changed() {
        let scene = Scene::parse(EVERYTHING).unwrap();
        let notes = scene.notes(false);
        assert!(notes[0].contains("#ff8000 as warn"), "{notes:?}");
        assert!(scene.notes(true).iter().all(|n| !n.contains("custom colours")));
        let outside = Scene::parse(r#"{"cards":[{"span":1,"widgets":[{"type":"chart","points":[1,50,99],"y_max":60},
            {"type":"tiles","tiles":[{"label":"a"},{"label":"b"},{"label":"c"},{"label":"d"}]},
            {"type":"gauge","value":120}]},{"span":3,"widgets":[{"type":"text","text":"beside"}]}]}"#).unwrap();
        let notes = outside.notes(false);
        assert!(notes.iter().any(|n| n.starts_with("cards[0].widgets[0]: 1 points are outside")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("4 tiles are cramped")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("value 120 is outside")), "{notes:?}");
    }

    #[test]
    fn new_widgets_are_checked() {
        let one = |widget: &str| Scene::parse(&format!(r#"{{"cards":[{{"widgets":[{widget}]}}]}}"#));
        assert!(one(r#"{"type":"tiles","tiles":[{"label":"a"}]}"#).unwrap_err().contains("2–7 tiles"));
        assert!(one(r#"{"type":"agenda","events":[]}"#).unwrap_err().contains("1–12 events"));
        assert!(one(r#"{"type":"gauge","value":1,"min":5,"max":5}"#).unwrap_err().contains("above min"));
        assert!(one(r#"{"type":"stat","label":"a","value":1,"points":[1]}"#).unwrap_err().contains("2–32"));
        assert!(one(r#"{"type":"text","text":"a","color":"red"}"#).unwrap_err().contains("isn't a colour"));
        let big = r#"{"type":"chart","points":[1,2],"height":"large"}"#;
        assert!(Scene::parse(&format!(r#"{{"cards":[{{"widgets":[{big},{big},{big}]}}]}}"#)).unwrap_err().starts_with("charts: "));
        // Old shapes still load.
        assert!(one(r#"{"type":"table","rows":[["a","b"]]}"#).is_ok());
        assert!(one(r#"{"type":"chart","style":"bars","points":[1,2]}"#).is_ok());
    }

    #[test]
    fn round_trips_through_json() {
        let scene = Scene::parse(SHOPPING).unwrap();
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene);
        assert_eq!(schema(false, layout::Placing::Positions)["properties"]["cards"]["maxItems"], 8);
    }

    #[test]
    fn lays_cards_out_on_the_grid_in_order() {
        let slots = |scene: &Scene| -> Vec<(u8, u8, u8, u8)> {
            scene.layout().cards.iter().map(|b| (b.col, b.row, b.span, b.rows)).collect()
        };
        // Old scenes give only spans: each card is as tall as its widgets, in reading order.
        let scene = Scene::parse(SHOPPING).unwrap();
        assert_eq!(slots(&scene).iter().map(|s| (s.0, s.1)).collect::<Vec<_>>(), [(1, 1), (3, 1), (4, 1)]);
        // A span that doesn't fit beside the last card starts the next free row.
        let widgets = r#"[{"type":"text","text":"x"}]"#;
        let json = format!(
            r#"{{"cards":[{{"span":3,"widgets":{widgets}}},{{"span":2,"widgets":{widgets}}},{{"span":1,"widgets":{widgets}}}]}}"#
        );
        assert_eq!(slots(&Scene::parse(&json).unwrap()), [(1, 1, 3, 1), (1, 2, 2, 1), (4, 1, 1, 1)]);
        assert_eq!(slots(&Scene::default_home()), [(1, 1, 4, 6)]);
        // Rows, col and row round-trip in the schema's order.
        let placed = Scene::parse(r#"{"cards":[{"span":2,"rows":3,"col":3,"row":2,"widgets":[{"type":"text","text":"x"}]}]}"#).unwrap();
        assert_eq!(slots(&placed), [(3, 2, 2, 3)]);
        assert!(placed.to_json().contains(r#""span":2,"rows":3,"col":3,"row":2,"title""#), "{}", placed.to_json());
        assert_eq!(Scene::parse(r#"{"cards":[{"rows":25,"widgets":[{"type":"text","text":"x"}]}]}"#).unwrap_err(), "cards[0].rows: rows must be 1–24");
    }

}
