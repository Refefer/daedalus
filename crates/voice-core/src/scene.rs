//! Scenes: what the agent (or the pinned home screen) puts on the canvas.
//!
//! The agent describes structure, not pixels: a scene is a list of cards, each spanning 1–4 of
//! the canvas's columns and holding a short list of widgets from a fixed vocabulary. The device
//! packs cards into rows ([`Scene::rows`]). Depth is fixed (scene → card → widget) because the
//! UI toolkit has no recursive components, and that is enough for dashboards, lists and panels.
//!
//! [`Scene::parse`] is the only way to build a scene from JSON. Errors name the offending path
//! (`cards[1].widgets[0].value: ...`) so the model can correct itself.

use serde::{Deserialize, Serialize};

pub const COLUMNS: u8 = 4;
pub const MAX_CARDS: usize = 8;
pub const MAX_WIDGETS: usize = 40;
/// Total bytes of text across a scene.
pub const MAX_TEXT_BYTES: usize = 4096;
pub const MAX_LIST_ITEMS: usize = 20;
pub const MAX_TABLE_ROWS: usize = 12;
pub const MAX_CHART_POINTS: usize = 64;
pub const MAX_COUNTDOWN_SECONDS: u32 = 7 * 24 * 3600;

/// How long a scene stays up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Until the next question.
    #[default]
    Turn,
    /// Until the conversation ends.
    Session,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartStyle {
    #[default]
    Line,
    Bars,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Action {
    Say(SayAction),
    Tool(ToolAction),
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
    },
}

impl ListItem {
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
    },
    List {
        #[serde(default)]
        id: Option<WidgetId>,
        items: Vec<ListItem>,
        #[serde(default)]
        checkable: bool,
    },
    /// Key/value rows.
    Table {
        #[serde(default)]
        id: Option<WidgetId>,
        rows: Vec<[String; 2]>,
    },
    Progress {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
        value: f32,
        #[serde(default = "one")]
        max: f32,
    },
    Chart {
        #[serde(default)]
        id: Option<WidgetId>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        style: ChartStyle,
        points: Vec<f32>,
    },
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
        action: Action,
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
}

impl Widget {
    pub fn id(&self) -> Option<&WidgetId> {
        match self {
            Self::Clock { id, .. }
            | Self::Text { id, .. }
            | Self::Stat { id, .. }
            | Self::List { id, .. }
            | Self::Table { id, .. }
            | Self::Progress { id, .. }
            | Self::Chart { id, .. }
            | Self::Countdown { id, .. }
            | Self::Icon { id, .. }
            | Self::Qr { id, .. }
            | Self::Button { id, .. }
            | Self::Toggle { id, .. }
            | Self::Slider { id, .. } => id.as_ref(),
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
        match self {
            Self::List { items, .. } if items.is_empty() || items.len() > MAX_LIST_ITEMS => {
                Err(("items", format!("must have 1–{MAX_LIST_ITEMS} entries")))
            }
            Self::Table { rows, .. } if rows.is_empty() || rows.len() > MAX_TABLE_ROWS => {
                Err(("rows", format!("must have 1–{MAX_TABLE_ROWS} rows")))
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
            Self::Chart { points, .. } => {
                if !(2..=MAX_CHART_POINTS).contains(&points.len()) {
                    Err(("points", format!("must have 2–{MAX_CHART_POINTS} values")))
                } else if points.iter().any(|p| !p.is_finite()) {
                    Err(("points", "must all be numbers".into()))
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
            Self::Button {
                action: Action::Tool(t),
                ..
            } if t.value_arg.is_some() => Err((
                "action.value_arg",
                "only toggles and sliders pass a value".into(),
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
            Self::Table { rows, .. } => rows.iter().map(|[k, v]| k.len() + v.len()).sum(),
            Self::Progress { label, .. }
            | Self::Chart { label, .. }
            | Self::Countdown { label, .. }
            | Self::Icon { label, .. } => opt(label),
            Self::Qr { payload, label, .. } => payload.len() + opt(label),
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
    #[serde(default)]
    pub title: Option<String>,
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

/// A card's place in the packed layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub card: usize,
    /// The span used, which can be wider than requested to fill out a row.
    pub span: u8,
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
        Ok(Scene { title, keep, cards })
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn keep(&self) -> Keep {
        self.keep
    }

    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// Packs the cards into rows of [`COLUMNS`] in order: a card that doesn't fit the current
    /// row starts the next, and the last card of a short row widens to fill it. Reading order
    /// is always the agent's order.
    pub fn rows(&self) -> Vec<Vec<Placement>> {
        let mut rows: Vec<Vec<Placement>> = Vec::new();
        let mut used = COLUMNS;
        for (card, c) in self.cards.iter().enumerate() {
            let span = c.span.get();
            if used + span > COLUMNS {
                rows.push(Vec::new());
                used = 0;
            }
            rows.last_mut()
                .expect("a row was pushed")
                .push(Placement { card, span });
            used += span;
        }
        for row in &mut rows {
            let total: u8 = row.iter().map(|p| p.span).sum();
            if let Some(last) = row.last_mut() {
                last.span += COLUMNS - total;
            }
        }
        rows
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
            let Some(card) = without_ids(card) else {
                left_out += 1;
                continue;
            };
            let mut trial = cards.clone();
            trial.push(card);
            match Scene::new(self.title.clone(), self.keep, trial) {
                Ok(scene) => cards = scene.cards,
                Err(_) => left_out += 1,
            }
        }
        (Scene { title: self.title.clone(), keep: self.keep, cards }, left_out)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("scenes serialise")
    }

    /// The default idle screen: a large clock.
    pub fn default_home() -> Scene {
        Scene {
            title: None,
            keep: Keep::Home,
            cards: vec![Card {
                span: Span::FULL,
                title: None,
                widgets: vec![Widget::Clock {
                    id: None,
                    date: true,
                }],
            }],
        }
    }

    /// The default home with its clock at half width, leaving room beside it for live cards.
    pub fn default_home_beside() -> Scene {
        let mut home = Scene::default_home();
        home.cards[0].span = Span::try_from(2).expect("2 is a valid span");
        home
    }
}

/// JSON Schema for one widget: every field any widget kind takes, so servers that constrain
/// tool arguments to the schema still let the model write them.
fn widget_schema() -> serde_json::Value {
    use serde_json::json;
    let icons: Vec<serde_json::Value> = IconName::ALL.iter().map(|n| serde_json::to_value(n).expect("icon names")).collect();
    let action = json!({
        "type": "object",
        "description": "{\"say\": text} acts as if the user said it; {\"tool\": name, \"args\": {...}, \"value_arg\": name} calls a tool, passing a toggle or slider value as value_arg.",
        "properties": {
            "say": { "type": "string" },
            "tool": { "type": "string" },
            "args": { "type": "object" },
            "value_arg": { "type": "string" }
        }
    });
    json!({
        "type": "object",
        "description": "Fields by type: clock {date?}; text {text, size?}; stat {label, value, unit?, trend?}; \
            list {items, checkable?}; table {rows}; progress {label?, value, max?}; chart {label?, style?, points}; \
            countdown {label?, seconds}; icon {name, label?}; qr {payload, label?}; button {label, action}; \
            toggle {label, on, action?}; slider {label, value, min?, max?, action?}.",
        "properties": {
            "type": {
                "type": "string",
                "enum": ["clock", "text", "stat", "list", "table", "progress", "chart", "countdown", "icon", "qr", "button", "toggle", "slider"]
            },
            "id": { "type": "string", "description": "a-z, 0-9, _ and -; lets ui_update change this widget later." },
            "text": { "type": "string" },
            "size": { "type": "string", "enum": ["small", "body", "large", "huge"] },
            "label": { "type": "string" },
            "value": { "type": ["number", "string"], "description": "stat: the figure; progress: 0..max; slider: min..max." },
            "unit": { "type": "string" },
            "trend": { "type": "string", "enum": ["up", "down", "flat"] },
            "items": {
                "type": "array",
                "maxItems": MAX_LIST_ITEMS,
                "items": { "type": "string" },
                "description": "list: the entries, e.g. [\"milk\", \"eggs\"]."
            },
            "checkable": { "type": "boolean" },
            "rows": {
                "type": "array",
                "maxItems": MAX_TABLE_ROWS,
                "items": { "type": "array", "items": { "type": "string" }, "minItems": 2, "maxItems": 2 },
                "description": "[[key, value], ...]"
            },
            "max": { "type": "number" },
            "min": { "type": "number" },
            "style": { "type": "string", "enum": ["line", "bars"] },
            "points": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": MAX_CHART_POINTS },
            "seconds": { "type": "integer", "minimum": 1, "maximum": MAX_COUNTDOWN_SECONDS },
            "name": { "type": "string", "enum": icons },
            "payload": { "type": "string", "description": "QR code content, e.g. a URL." },
            "on": { "type": "boolean" },
            "date": { "type": "boolean" },
            "action": action
        },
        "required": ["type"]
    })
}

/// Appended to `ui_show` errors so the model's next try has a pattern to follow.
pub const EXAMPLES: &str = r#"Examples: {"type":"list","id":"shopping","items":["milk","eggs"],"checkable":true}; {"type":"stat","label":"High","value":"16","unit":"°C"}; {"type":"text","text":"Rain after 6 pm."}; {"type":"countdown","label":"Tea","seconds":300}."#;

/// JSON Schema for the scene the agent passes to its `ui_show` tool.
pub fn schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "description": "Short name, shown in the transcript." },
            "keep": {
                "type": "string",
                "enum": ["turn", "session", "home"],
                "description": "turn (default): until the next question; session: until the conversation ends; home: pin as the idle screen."
            },
            "cards": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_CARDS,
                "description": "Cards fill rows of 4 columns, in order.",
                "items": {
                    "type": "object",
                    "properties": {
                        "span": { "type": "integer", "minimum": 1, "maximum": COLUMNS, "description": "Columns, default 4." },
                        "title": { "type": "string" },
                        "widgets": { "type": "array", "minItems": 1, "items": widget_schema() }
                    },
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
        assert_eq!(scene.keep(), Keep::Session);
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
        let props = schema()["properties"]["cards"]["items"]["properties"]["widgets"]["items"]["properties"].clone();
        for field in ["items", "rows", "points", "seconds", "payload", "action", "label", "value", "text"] {
            assert!(props.get(field).is_some(), "{field}");
        }
    }

    #[test]
    fn round_trips_through_json() {
        let scene = Scene::parse(SHOPPING).unwrap();
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene);
        assert_eq!(schema()["properties"]["cards"]["maxItems"], 8);
    }

    #[test]
    fn packs_rows_in_order() {
        let scene = Scene::parse(SHOPPING).unwrap();
        let spans = |rows: Vec<Vec<Placement>>| -> Vec<Vec<(usize, u8)>> {
            rows.into_iter()
                .map(|r| r.into_iter().map(|p| (p.card, p.span)).collect())
                .collect()
        };
        assert_eq!(spans(scene.rows()), vec![vec![(0, 2), (1, 1), (2, 1)]]);

        let widgets = r#"[{"type":"clock"}]"#;
        let json = format!(
            r#"{{"cards":[{{"span":3,"widgets":{widgets}}},{{"span":2,"widgets":{widgets}}},{{"span":1,"widgets":{widgets}}}]}}"#
        );
        // 3 | 2+1: the 2 doesn't fit beside the 3, so the 3 widens to 4.
        assert_eq!(
            spans(Scene::parse(&json).unwrap().rows()),
            vec![vec![(0, 4)], vec![(1, 2), (2, 2)]]
        );
        assert_eq!(spans(Scene::default_home().rows()), vec![vec![(0, 4)]]);
    }
}
