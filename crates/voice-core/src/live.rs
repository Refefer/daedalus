//! Live programs, the parts that don't run anything: the program the assistant drafts and the
//! owner approves, its validation, the JavaScript the device puts in front of every program
//! (`PRELUDE`), and the guide the assistant reads while writing one (`AUTHORING_GUIDE`).
//!
//! A program is a script with a `render(ctx, state)` function that returns a scene (the same JSON
//! as `ui_show`), run on a schedule. It reaches outside only through the prelude's functions,
//! each answered by the device under the program's grants: `page`/`json` only for its listed
//! hosts, `tool` only for tools the owner allowed it, `ask` within an hourly budget, and `agent`
//! (a model with tools inside the run) only for unrestricted programs.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcp::Access;
use crate::settings::{HostList, Invalid};

pub const MAX_SCRIPT: usize = 16 * 1024;
/// Most bytes of state a program keeps between runs.
pub const MAX_STATE: usize = 2048;
pub const MAX_GRANTS: usize = 16;

/// What the assistant sends for a test round (`live_preview`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub name: Name,
    pub purpose: Purpose,
    pub every_minutes: Every,
    #[serde(default)]
    pub level: Level,
    #[serde(default)]
    pub fetch_hosts: HostList<8>,
    #[serde(default)]
    pub llm_per_hour: LlmBudget,
    pub script: Script,
}

impl Draft {
    /// Reads the assistant's draft, naming the failing field: `every_minutes: …`.
    pub fn parse(json: &Value) -> Result<Draft, String> {
        serde_path_to_error::deserialize(json.clone()).map_err(|e| {
            let path = e.path().to_string();
            let message = e.inner().to_string();
            if path == "." { message } else { format!("{path}: {message}") }
        })
    }
}

/// An approved program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub id: ProgramId,
    pub name: Name,
    pub purpose: Purpose,
    pub placement: Placement,
    pub every_minutes: Every,
    pub level: Level,
    pub grants: Grants,
    pub fetch_hosts: HostList<8>,
    pub llm_per_hour: LlmBudget,
    pub script: Script,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl Program {
    pub fn new(id: ProgramId, draft: Draft, grants: Grants, placement: Placement) -> Program {
        Program {
            id,
            name: draft.name,
            purpose: draft.purpose,
            placement,
            every_minutes: draft.every_minutes,
            level: draft.level,
            grants,
            fetch_hosts: draft.fetch_hosts,
            llm_per_hour: draft.llm_per_hour,
            script: draft.script,
            enabled: true,
        }
    }

    /// The program as a draft, for changing it: `live_preview` with the same name replaces it.
    pub fn draft(&self) -> Draft {
        Draft {
            name: self.name.clone(),
            purpose: self.purpose.clone(),
            every_minutes: self.every_minutes,
            level: self.level,
            fetch_hosts: self.fetch_hosts.clone(),
            llm_per_hour: self.llm_per_hour,
            script: self.script.clone(),
        }
    }

    /// May the program fetch from `host`?
    pub fn may_fetch(&self, host: &str) -> bool {
        self.fetch_hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
    }
}

/// Where a program's scene goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// It is the home screen while it runs.
    Home,
    /// Its cards go in the free slots around the home screen's own.
    #[default]
    Card,
}

/// What the canvas shows: the agent's scene; else a live program shown as home; else home with
/// the live programs' cards in the free slots around its own (beside a half-width clock when
/// home is the default one, so they don't go below it).
pub fn on_screen(overlay: Option<&crate::scene::Scene>, home: &crate::scene::Scene, live: &[(Placement, &crate::scene::Scene)]) -> crate::scene::Scene {
    use crate::scene::Scene;
    if let Some(overlay) = overlay {
        return overlay.clone();
    }
    if let Some((_, scene)) = live.iter().find(|(p, _)| *p == Placement::Home) {
        return (*scene).clone();
    }
    let cards: Vec<_> = live.iter().filter(|(p, _)| *p == Placement::Card).flat_map(|(_, s)| s.cards().to_vec()).collect();
    if cards.is_empty() {
        home.clone()
    } else if *home == Scene::default_home() {
        Scene::default_home_beside().compose(&cards).0
    } else {
        home.compose(&cards).0
    }
}

/// Whether a model may call tools inside a run (`agent()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Code, plus structured answers (`ask`) with no tools.
    #[default]
    Restricted,
    /// Also `agent()`: a model calling the program's granted tools within a run.
    Unrestricted,
}

/// A tool the owner allowed the program to use, and whether it may change things with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub tool: String,
    pub access: Access,
}

/// At most [`MAX_GRANTS`], one per tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Grant>", into = "Vec<Grant>")]
pub struct Grants(Vec<Grant>);

impl Grants {
    pub fn get(&self, tool: &str) -> Option<Access> {
        self.0.iter().find(|g| g.tool == tool).map(|g| g.access)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Grant> {
        self.0.iter()
    }

    /// Allows `tool` (replacing an earlier grant for it).
    pub fn allow(&mut self, tool: &str, access: Access) -> Result<(), String> {
        if let Some(g) = self.0.iter_mut().find(|g| g.tool == tool) {
            g.access = access;
            return Ok(());
        }
        if self.0.len() >= MAX_GRANTS {
            return Err(format!("a program can use at most {MAX_GRANTS} tools"));
        }
        self.0.push(Grant { tool: tool.to_owned(), access });
        Ok(())
    }
}

impl TryFrom<Vec<Grant>> for Grants {
    type Error = Invalid;
    fn try_from(grants: Vec<Grant>) -> Result<Self, Invalid> {
        if grants.len() > MAX_GRANTS {
            return Err(Invalid(format!("at most {MAX_GRANTS} tools")));
        }
        for (i, g) in grants.iter().enumerate() {
            if grants[..i].iter().any(|h| h.tool == g.tool) {
                return Err(Invalid(format!("{} is granted twice", g.tool)));
            }
        }
        Ok(Self(grants))
    }
}

impl From<Grants> for Vec<Grant> {
    fn from(grants: Grants) -> Self {
        grants.0
    }
}

macro_rules! text {
    ($(#[$meta:meta])* $name:ident, $min:literal..=$max:expr, $what:literal, $code:literal) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = Invalid;
            fn try_from(s: String) -> Result<Self, Invalid> {
                // Code is kept as written and measured in bytes; text is trimmed, in characters.
                let s = if $code { s } else { s.trim().to_owned() };
                let n = if $code { s.len() } else { s.chars().count() };
                if ($min..=$max).contains(&n) {
                    Ok(Self(s))
                } else {
                    Err(Invalid(format!(concat!($what, " must be {}–{} long"), $min, $max)))
                }
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }
    };
}

text!(
    /// A program's name, as the owner hears and sees it (1–40 characters).
    Name, 1..=40, "a name", false
);
text!(
    /// What the program is for, in a sentence (1–200 characters): it decides which actions it may
    /// take on its own.
    Purpose, 1..=200, "a purpose", false
);
text!(
    /// The JavaScript (at most 16 KB).
    Script, 1..=MAX_SCRIPT, "a script", true
);

/// A program's file name: lowercase letters, digits and `-`, 1–32 long.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProgramId(String);

impl ProgramId {
    /// An id made from a name: "Today's calendar" → `todays-calendar`.
    pub fn from_name(name: &str) -> ProgramId {
        let mut id = String::new();
        for c in name.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                id.push(c);
            } else if (c.is_whitespace() || c == '-' || c == '_') && !id.is_empty() && !id.ends_with('-') {
                id.push('-');
            }
        }
        let id: String = id.trim_end_matches('-').chars().take(32).collect();
        ProgramId(if id.is_empty() { "program".into() } else { id.trim_end_matches('-').to_owned() })
    }

    /// `self` with `-2`, `-3`… so it differs from `taken`.
    pub fn unique(self, taken: &[&ProgramId]) -> ProgramId {
        if !taken.contains(&&self) {
            return self;
        }
        (2..)
            .map(|n| {
                let suffix = format!("-{n}");
                let base: String = self.0.chars().take(32 - suffix.len()).collect();
                ProgramId(format!("{}{suffix}", base.trim_end_matches('-')))
            })
            .find(|id| !taken.contains(&id))
            .expect("some suffix is free")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProgramId {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Invalid> {
        let ok = (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok { Ok(Self(s)) } else { Err(Invalid("a program id is 1–32 of a-z, 0-9 and -".into())) }
    }
}

impl From<ProgramId> for String {
    fn from(id: ProgramId) -> String {
        id.0
    }
}

macro_rules! bounded {
    ($(#[$meta:meta])* $name:ident($int:ty), $min:literal..=$max:literal, default $default:literal, $message:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "u64", into = "u64")]
        pub struct $name($int);

        impl $name {
            pub fn get(self) -> $int {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self($default)
            }
        }

        impl TryFrom<u64> for $name {
            type Error = Invalid;
            fn try_from(v: u64) -> Result<Self, Invalid> {
                match <$int>::try_from(v) {
                    Ok(v) if ($min..=$max).contains(&v) => Ok(Self(v)),
                    _ => Err(Invalid($message.into())),
                }
            }
        }

        impl From<$name> for u64 {
            fn from(v: $name) -> u64 {
                v.0.into()
            }
        }
    };
}

bounded!(
    /// How often a program runs, in minutes.
    Every(u16), 1..=1440, default 15, "every_minutes must be 1–1440"
);
/// "every 15 min", "every hour", "every 4 hours", "every day": how often a program runs, for people.
pub fn every_text(minutes: u16) -> String {
    match minutes {
        1440 => "every day".to_owned(),
        60 => "every hour".to_owned(),
        m if m % 60 == 0 => format!("every {} hours", m / 60),
        m => format!("every {m} min"),
    }
}

bounded!(
    /// Structured answers (`ask`, `agent` steps) a program may use per hour.
    LlmBudget(u8), 0..=12, default 2, "llm_per_hour must be 0–12"
);

/// The functions every program sees, ahead of its own script. Each calls into the device.
pub const PRELUDE: &str = r#""use strict";
const page = (url) => __host("page", { url });
const json = (url) => __host("json", { url });
const tool = (name, args) => __host("tool", { name, args: args || {} });
const ask = (instruction, input, shape) =>
  __host("ask", { instruction, input: typeof input === "string" ? input : JSON.stringify(input), shape });
const agent = (goal, options) =>
  __host("agent", { goal, tools: (options && options.tools) || [], max_steps: (options && options.max_steps) || 4 });
const grounded = (items, source) =>
  __host("grounded", { items, source: typeof source === "string" ? source : JSON.stringify(source) });
const log = (...parts) => { __host("log", { message: parts.map((p) => (typeof p === "string" ? p : JSON.stringify(p))).join(" ") }); };
const save = (state) => { __host("save", { state }); };
"#;

/// What the assistant reads while writing a program (added to its instructions in authoring
/// mode).
pub const AUTHORING_GUIDE: &str = r#"You are writing a live program with the user: a small JavaScript program that keeps part of the device's screen up to date, run on a schedule without you. Work in a test round: draft it, call live_preview (it runs once, shows the result on the screen and reports back), fix what the report says (if you have screen_look, look at the screen after each preview: text cut off, cards crowded or too small to read count as errors; the screen is a grid of 4 columns × 6 rows of slots, laid out as for ui_show: a home program has the whole grid, so it should fit 6 rows; a card program's cards go in the free slots beside or below the home screen's own (the default clock leaves columns 3–4 free), so give them span and rows but not col or row), and ask the user to tap Approve on the screen when it looks right. Keep the spoken replies short.

The program defines function render(ctx, state) and returns a scene, the same JSON as ui_show ({"title": ..., "cards": [...]}), or null to keep what is on screen. It must not be async; every call below returns its result directly (no await, no promises, no setTimeout). Standard JavaScript (JSON, Date, Math, string and array methods) is there; nothing else (no fetch, require or files).
- ctx: {now: "2026-10-31T14:05", today: "2026-10-31", weekday: "Saturday", hour, minute, clock_24h, first_run}. state: what the program saved last time ({} at first).
- page(url) -> {url, title, text, links: [{text, url}], structured: [JSON-LD objects]}: a web page's main text. Only hosts listed in fetch_hosts.
- json(url) -> the parsed JSON of an API. Only hosts in fetch_hosts.
- tool(name, args) -> {ok, text, json}: an MCP tool by the name you know it by (server__tool); json is the parsed result when it is JSON. The first use asks the user's permission on screen.
- ask(instruction, input, shape) -> an object in the shape, from a model reading input (no tools). Shapes are compact: {"title": "string:120", "items": [["string", 10]], "count?": "integer", "kind": "enum:a|b"}. Counts against llm_per_hour.
- grounded(items, source) -> [true/false]: whether each item appears in the source (catches invented items).
- agent(goal, {tools: [names], max_steps}) -> {answer, steps}: a model that calls the given tools to reach the goal; only when level is "unrestricted". Use it only when code can't know in advance what to call.
- log(...) for the report; save(state) keeps a small object (2 KB) for the next run.
Throw an Error with a short message when something is wrong; the screen then keeps the last good result.

Pick widgets that fit the data, and let the device do the layout:
- A week or a few places side by side: one "tiles" widget ({label, icon, value, detail, color} per tile, up to 7) in a span-4 card, not one card per day.
- Numbers over time: "chart" with "labels" (one per point, drawn under it), a sensible "y_min"/"y_max" and "unit" ("°", "%"); "style" line, area or bars; up to 5 named "series" for highs and lows; "values": true writes each value.
- A day's events: "agenda" ({time, end, title, detail, state: past|now|next}); compute state from ctx.
- Rows with several values: "table" with "columns" ([{label, align}]) and rows of cells; figures align right by themselves.
- One reading against a range: "gauge"; tags: "chips"; a separator: "divider"; a stat can carry "points" for a small trend line.
- Cards take "title_align" (start, center, end); text, stat, icon and tiles take "align". Colours are theme tones: accent, good, warn, danger, info, neutral (custom #rrggbb only if the report doesn't say they're off).
The report's "Note:" lines say what the device had to change (labels thinned, colours replaced, points cut off): fix those.

live_preview takes {name, purpose (one sentence: what it shows and does), every_minutes, level ("restricted" unless agent() is needed), fetch_hosts: [hosts], llm_per_hour, script}. Prefer an API (json) over a page, and plain code over ask().

Example, a calendar card:
function render(ctx) {
  const r = tool("gcal__list_events", { date: ctx.today });
  const events = (r.json && r.json.events) || [];
  const now = ctx.now.slice(11, 16);
  let nextMarked = false;
  const rows = events.slice(0, 12).map((e) => {
    const start = (e.start || "").slice(11, 16), end = (e.end || "").slice(11, 16);
    let state;
    if (end && end <= now) state = "past";
    else if (start && start <= now) state = "now";
    else if (!nextMarked) { state = "next"; nextMarked = true; }
    return { time: start || "All day", end, title: e.summary, detail: e.location, state };
  });
  const widgets = rows.length ? [{ type: "agenda", events: rows }] : [{ type: "text", text: "Nothing today", align: "center" }];
  return { title: "Today", cards: [{ span: 2, title: "Today", widgets }] };
}

Example, a recipe every hour from an API, remembering what was shown:
function render(ctx, state) {
  const meal = json("https://www.themealdb.com/api/json/v1/1/random.php").meals[0];
  const ingredients = [];
  for (let i = 1; i <= 20; i++) {
    const name = meal["strIngredient" + i];
    if (name && name.trim()) ingredients.push((meal["strMeasure" + i] || "").trim() + " " + name.trim());
  }
  save({ last: meal.strMeal });
  return { title: meal.strMeal, cards: [
    { span: 2, title: "Ingredients", widgets: [{ type: "list", items: ingredients.slice(0, 20) }] },
    { span: 2, title: "Directions", widgets: [{ type: "text", text: meal.strInstructions.slice(0, 900) }] },
  ] };
}"#;

/// The state a program saved, checked: a JSON object of at most [`MAX_STATE`] bytes.
pub fn check_state(state: &Value) -> Result<String, String> {
    if !state.is_object() {
        return Err("save() takes an object".into());
    }
    let text = state.to_string();
    if text.len() > MAX_STATE { Err(format!("the saved state is {} bytes, at most {MAX_STATE}", text.len())) } else { Ok(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_read_naturally() {
        let texts: Vec<String> = [1, 15, 60, 90, 240, 1440].into_iter().map(every_text).collect();
        assert_eq!(texts, ["every 1 min", "every 15 min", "every hour", "every 90 min", "every 4 hours", "every day"]);
    }
    use serde_json::json;

    fn draft() -> Value {
        json!({
            "name": "Today's calendar",
            "purpose": "Show today's events on the home screen.",
            "every_minutes": 15,
            "fetch_hosts": ["www.themealdb.com"],
            "script": "function render(ctx) { return null }",
        })
    }

    #[test]
    fn drafts_validate_with_paths() {
        let d = Draft::parse(&draft()).unwrap();
        assert_eq!((d.level, d.llm_per_hour.get(), d.every_minutes.get()), (Level::Restricted, 2, 15));
        let mut bad = draft();
        bad["every_minutes"] = json!(0);
        assert!(Draft::parse(&bad).unwrap_err().starts_with("every_minutes: "));
        let mut bad = draft();
        bad["script"] = json!("x".repeat(MAX_SCRIPT + 1));
        assert!(Draft::parse(&bad).unwrap_err().starts_with("script: "));
        let mut bad = draft();
        bad["level"] = json!("god");
        assert!(Draft::parse(&bad).unwrap_err().starts_with("level: "));
        let mut bad = draft();
        bad["extra"] = json!(1);
        assert!(Draft::parse(&bad).is_err());
    }

    #[test]
    fn a_program_becomes_the_draft_it_came_from() {
        let d = Draft::parse(&draft()).unwrap();
        let p = Program::new(ProgramId::from_name(d.name.as_str()), d.clone(), Grants::default(), Placement::Card);
        assert_eq!(p.draft(), d);
        // What the assistant gets back parses as a draft again.
        assert_eq!(Draft::parse(&serde_json::to_value(p.draft()).unwrap()).unwrap(), d);
    }

    #[test]
    fn programs_round_trip_and_check_hosts() {
        let d = Draft::parse(&draft()).unwrap();
        let mut grants = Grants::default();
        grants.allow("gcal__list_events", Access::Read).unwrap();
        grants.allow("gcal__list_events", Access::Write).unwrap();
        assert_eq!(grants.get("gcal__list_events"), Some(Access::Write));
        let p = Program::new(ProgramId::from_name(d.name.as_str()), d, grants, Placement::Home);
        assert_eq!(p.id.as_str(), "todays-calendar");
        assert!(p.may_fetch("WWW.themealdb.com") && !p.may_fetch("evil.example"));
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Program>(&json).unwrap(), p);
    }

    #[test]
    fn ids_are_slugs_and_made_unique() {
        assert_eq!(ProgramId::from_name("  Recipe of the Hour!! ").as_str(), "recipe-of-the-hour");
        assert_eq!(ProgramId::from_name("???").as_str(), "program");
        let a = ProgramId::from_name("News");
        let b = ProgramId::from_name("news-2");
        assert_eq!(ProgramId::from_name("News").unique(&[&a, &b]).as_str(), "news-3");
        assert!(ProgramId::try_from("Bad Id".to_owned()).is_err());
        let long = ProgramId::from_name(&"a".repeat(50));
        assert_eq!(long.clone().unique(&[&long]).as_str().len(), 32);
    }

    #[test]
    fn state_is_small_and_an_object() {
        assert_eq!(check_state(&json!({"last": "Pasta"})).unwrap(), r#"{"last":"Pasta"}"#);
        assert!(check_state(&json!([1])).is_err());
        assert!(check_state(&json!({"x": "y".repeat(MAX_STATE)})).is_err());
    }
}
