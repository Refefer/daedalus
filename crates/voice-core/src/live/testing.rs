//! Tests of a draft live program (`live_test`), the parts that don't run anything: the steps the
//! assistant writes (a run at a stated time, for a stated reason, with the outside's answers
//! stubbed, and what must follow), the check of what a run did against that, and the report.
//!
//! A test runs the draft several times in a row on one state, as the days would: nothing is
//! shown and nothing sounds, `tool()` and `agent()` only answer from stubs, and `notify()`
//! answers as it would once approved, so the script's own logic carries on.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Attention, MAX_STATE, TimeOfDay, Trigger, round_notes};
use crate::reminders::LocalDateTime;
use crate::scene::{Action, EventName, Scene};

pub const MAX_STEPS: usize = 8;
/// The most days a step can skip.
pub const MAX_DAYS_LATER: u8 = 60;
/// How much of the screen's text a step's report quotes.
const SCREEN_TEXT: usize = 320;

/// What `live_test` is, for the assistant.
pub const TOOL_DESCRIPTION: &str = "Test the draft you last ran with live_preview: runs it several times in a row on one state \
    (starting empty), each run at a time and for a reason you give, with the outside's answers stubbed, and checks what each \
    run must do. Nothing is shown and nothing sounds. Use it for what one test round can't show: that it notifies once and \
    not again, what a tap changes, the next day, a value crossing a threshold.";

/// The JSON Schema of `live_test`'s arguments.
pub fn tool_parameters() -> Value {
    let stubs = |what: &str| {
        json!({
            "type": "object",
            "description": what,
            "properties": {
                "json": { "type": "object", "description": "For json(url): part of the URL → the value it returns" },
                "page": { "type": "object", "description": "For page(url): part of the URL → the page's text" },
                "tool": { "type": "object", "description": "For tool(name): the tool's name → its text, or {ok, text}. A test calls no real tools" },
                "ask": { "description": "What every ask() returns" },
                "agent": { "description": "What every agent() returns" },
            },
        })
    };
    json!({
        "type": "object",
        "properties": {
            "stubs": stubs("Answers for every step, unless the step has its own"),
            "steps": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_STEPS,
                "items": {
                    "type": "object",
                    "properties": {
                        "time": { "type": "string", "description": "\"HH:MM\" it runs at (ctx.hour, ctx.minute, ctx.now); earlier than the step before means the next day. Left out: the same time as the step before" },
                        "days_later": { "type": "integer", "minimum": 0, "maximum": MAX_DAYS_LATER, "description": "Run it this many days after the step before, at \"time\"" },
                        "trigger": { "type": "string", "enum": ["schedule", "start", "wake", "again"], "description": "ctx.trigger; schedule unless given. start: the first run after approval or a restart" },
                        "event": {
                            "type": "object",
                            "description": "Makes the step a tap: ctx.event. It must be one the screen of the step before offers: that widget's event name and args, and a value it can send",
                            "properties": { "name": { "type": "string" }, "args": { "type": "object" }, "value": {} },
                            "required": ["name"],
                        },
                        "stubs": stubs("Answers for this step, before the test's"),
                        "expect": {
                            "type": "object",
                            "description": "What must be true after the run; only what you give is checked",
                            "properties": {
                                "shows": { "type": "array", "items": { "type": "string" }, "description": "Texts on the screen (parts, any case)" },
                                "hides": { "type": "array", "items": { "type": "string" }, "description": "Texts not on the screen" },
                                "notify": { "type": "string", "enum": ["none", "notice", "chime", "speak"], "description": "The most the run did with notify()" },
                                "again": { "type": "integer", "minimum": 0, "maximum": 1440, "description": "The minutes it passed to again(); 0: it didn't call it" },
                            },
                        },
                    },
                },
            },
        },
        "required": ["steps"],
    })
}

/// What the outside answers during a test. A step's stubs are looked in before the test's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stubs {
    /// `json(url)`: part of the URL → the value it returns.
    #[serde(default)]
    json: Map<String, Value>,
    /// `page(url)`: part of the URL → the page's text, or `{title, text, links}`.
    #[serde(default)]
    page: Map<String, Value>,
    /// `tool(name, args)`: the tool's name → its text, or `{ok, text}`.
    #[serde(default)]
    tool: Map<String, Value>,
    /// What every `ask()` returns.
    #[serde(default)]
    ask: Option<Value>,
    /// What every `agent()` returns.
    #[serde(default)]
    agent: Option<Value>,
}

impl Stubs {
    /// These, and `rest` wherever these say nothing.
    pub fn over(&self, rest: &Stubs) -> Stubs {
        let merged = |first: &Map<String, Value>, rest: &Map<String, Value>| {
            let mut all = rest.clone();
            all.extend(first.clone());
            all
        };
        Stubs {
            json: merged(&self.json, &rest.json),
            page: merged(&self.page, &rest.page),
            tool: merged(&self.tool, &rest.tool),
            ask: self.ask.clone().or_else(|| rest.ask.clone()),
            agent: self.agent.clone().or_else(|| rest.agent.clone()),
        }
    }

    /// The stub whose key is part of `url`; the longest such key, so one item's wins over its
    /// site's.
    fn for_url<'a>(stubs: &'a Map<String, Value>, url: &str) -> Option<&'a Value> {
        stubs.iter().filter(|(key, _)| !key.is_empty() && url.contains(key.as_str())).max_by_key(|(key, _)| key.len()).map(|(_, v)| v)
    }

    pub fn json(&self, url: &str) -> Option<&Value> {
        Self::for_url(&self.json, url)
    }

    /// What `page(url)` returns, in its shape.
    pub fn page(&self, url: &str) -> Option<Value> {
        let stub = Self::for_url(&self.page, url)?;
        let field = |key: &str| stub.get(key).cloned();
        Some(match stub {
            Value::String(text) => json!({ "url": url, "title": "", "text": text, "links": [], "structured": [] }),
            _ => json!({
                "url": url,
                "title": field("title").unwrap_or_else(|| json!("")),
                "text": field("text").unwrap_or_else(|| json!("")),
                "links": field("links").unwrap_or_else(|| json!([])),
                "structured": field("structured").unwrap_or_else(|| json!([])),
            }),
        })
    }

    /// A tool's text and whether it failed.
    pub fn tool(&self, name: &str) -> Option<(String, bool)> {
        let stub = self.tool.get(name)?;
        Some(match stub {
            Value::String(text) => (text.clone(), false),
            Value::Object(o) if o.contains_key("text") || o.contains_key("ok") => {
                let text = o.get("text").map(|t| t.as_str().map_or_else(|| t.to_string(), str::to_owned)).unwrap_or_default();
                (text, o.get("ok").and_then(Value::as_bool) == Some(false))
            }
            // Anything else is what the tool answers, as JSON.
            other => (other.to_string(), false),
        })
    }

    pub fn ask(&self) -> Option<&Value> {
        self.ask.as_ref()
    }

    pub fn agent(&self) -> Option<&Value> {
        self.agent.as_ref()
    }
}

/// A tap, as `ctx.event`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TapEvent {
    pub name: EventName,
    #[serde(default)]
    pub args: Map<String, Value>,
    #[serde(default)]
    pub value: Option<Value>,
}

/// Why a step's run happens.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    Start,
    Schedule,
    Wake,
    Again,
    Tap(TapEvent),
}

impl Why {
    pub fn trigger(&self) -> Trigger {
        match self {
            Why::Start => Trigger::Start,
            Why::Schedule => Trigger::Schedule,
            Why::Wake => Trigger::Wake,
            Why::Again => Trigger::Again,
            Why::Tap(_) => Trigger::Tap,
        }
    }

    pub fn event(&self) -> Option<&TapEvent> {
        match self {
            Why::Tap(event) => Some(event),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TriggerName {
    Start,
    Schedule,
    Wake,
    Again,
    Tap,
}

/// The most a run may have done to get the owner's attention, exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectNotify {
    None,
    Notice,
    Chime,
    Speak,
}

/// What must be true after a step's run. Unset fields aren't checked.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// Texts the screen shows (parts of them, any case).
    #[serde(default)]
    pub shows: Vec<String>,
    /// Texts the screen doesn't show.
    #[serde(default)]
    pub hides: Vec<String>,
    #[serde(default)]
    pub notify: Option<ExpectNotify>,
    /// The minutes passed to `again()`; 0: it wasn't called.
    #[serde(default)]
    pub again: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepWire {
    #[serde(default)]
    trigger: Option<TriggerName>,
    #[serde(default)]
    event: Option<TapEvent>,
    #[serde(default)]
    time: Option<TimeOfDay>,
    #[serde(default)]
    days_later: u8,
    #[serde(default)]
    stubs: Stubs,
    #[serde(default)]
    expect: Expect,
}

/// One run of the test.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "StepWire")]
pub struct Step {
    pub why: Why,
    /// The time of day it runs at; unset: when the step before did. A time earlier than the step
    /// before's is the next day.
    pub time: Option<TimeOfDay>,
    /// Whole days after the step before, at most [`MAX_DAYS_LATER`]. With a time, it runs at
    /// that time on that day.
    pub days_later: u8,
    pub stubs: Stubs,
    pub expect: Expect,
}

impl TryFrom<StepWire> for Step {
    type Error = String;

    fn try_from(wire: StepWire) -> Result<Step, String> {
        let why = match (wire.trigger, wire.event) {
            (None | Some(TriggerName::Tap), Some(event)) => Why::Tap(event),
            (Some(_), Some(_)) => return Err("a step with an event is a tap: leave trigger out".into()),
            (Some(TriggerName::Tap), None) => return Err("a tap step needs its event: {name, args, value}".into()),
            (None | Some(TriggerName::Schedule), None) => Why::Schedule,
            (Some(TriggerName::Start), None) => Why::Start,
            (Some(TriggerName::Wake), None) => Why::Wake,
            (Some(TriggerName::Again), None) => Why::Again,
        };
        if wire.days_later > MAX_DAYS_LATER {
            return Err(format!("days_later is at most {MAX_DAYS_LATER}"));
        }
        Ok(Step { why, time: wire.time, days_later: wire.days_later, stubs: wire.stubs, expect: wire.expect })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestWire {
    #[serde(default)]
    stubs: Stubs,
    steps: Vec<Step>,
}

/// A test: 1 to [`MAX_STEPS`] runs in a row, on one state that starts empty.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "TestWire")]
pub struct Test {
    stubs: Stubs,
    steps: Vec<Step>,
}

impl TryFrom<TestWire> for Test {
    type Error = String;

    fn try_from(wire: TestWire) -> Result<Test, String> {
        if wire.steps.is_empty() || wire.steps.len() > MAX_STEPS {
            return Err(format!("a test has 1–{MAX_STEPS} steps"));
        }
        Ok(Test { stubs: wire.stubs, steps: wire.steps })
    }
}

impl Test {
    pub fn parse(json: &Value) -> Result<Test, String> {
        serde_json::from_value(json.clone()).map_err(|e| e.to_string())
    }

    /// Each step with the stubs that answer it and when it runs, the first no earlier than `now`.
    pub fn runs(&self, now: LocalDateTime) -> Vec<(&Step, Stubs, LocalDateTime)> {
        let mut at = now;
        self.steps
            .iter()
            .map(|step| {
                at = match (step.time, step.days_later) {
                    (None, days) => at.plus_days(i64::from(days)),
                    (Some(time), 0) => {
                        let same_day = at.at(time);
                        if same_day.minutes_since(at) < 0 { same_day.plus_days(1) } else { same_day }
                    }
                    (Some(time), days) => at.at(time).plus_days(i64::from(days)),
                };
                (step, step.stubs.over(&self.stubs), at)
            })
            .collect()
    }
}

/// What a step's run did.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub error: Option<String>,
    /// What `render` returned; `None` keeps the screen as it was.
    pub scene: Option<Scene>,
    pub notifies: Vec<(Attention, String)>,
    pub again: Option<u16>,
    pub state_bytes: usize,
    pub logs: Vec<String>,
    pub calls: Vec<String>,
}

/// A test as it goes: the screen the steps leave, and the report.
#[derive(Default)]
pub struct Session {
    screen: Option<Scene>,
    lines: Vec<String>,
    notes: Vec<String>,
    steps: usize,
    failed: usize,
    /// An earlier step read the outside: a later one that isn't a tap and reads nothing drew old data.
    fetched: bool,
}

impl Session {
    /// Adds a step's run to the report, checked against what the step expects.
    pub fn record(&mut self, step: &Step, at: LocalDateTime, outcome: Outcome) {
        self.steps += 1;
        let before = self.screen.clone();
        if outcome.scene.is_some() {
            self.screen = outcome.scene.clone();
        }
        let texts = self.screen.as_ref().map(Scene::texts).unwrap_or_default();
        let mut wrong = wrong(&step.expect, &outcome, &texts);
        // A tap nothing on the screen could have sent tests a program the user can't have.
        if let (Some(screen), Some(event)) = (&before, step.why.event()) {
            wrong.extend(not_offered(screen, event));
        }
        if !wrong.is_empty() {
            self.failed += 1;
        }
        let what = match &step.why {
            Why::Tap(event) => format!("tap \"{}\"", event.name.as_str()),
            other => other.trigger().name().to_owned(),
        };
        self.lines.push(format!("Step {} ({what} at {}): {}", self.steps, at.iso().replace('T', " "), if wrong.is_empty() { "ok" } else { "FAILED" }));
        for line in wrong {
            self.lines.push(format!("  wrong: {line}"));
        }
        if outcome.error.is_none() {
            let screen: String = texts.join(" | ");
            self.lines.push(match (&outcome.scene, screen.chars().count()) {
                (_, 0) => "  screen: nothing".to_owned(),
                (None, _) => "  screen: as it was (render returned null)".to_owned(),
                (Some(_), n) if n > SCREEN_TEXT => format!("  screen: {}…", screen.chars().take(SCREEN_TEXT).collect::<String>()),
                (Some(_), _) => format!("  screen: {screen}"),
            });
            let notifies: Vec<String> = outcome.notifies.iter().map(|(how, text)| format!("{} \"{text}\"", how.name())).collect();
            let again = outcome.again.map_or_else(|| "no again()".to_owned(), |m| format!("again({m})"));
            self.lines.push(format!(
                "  notify: {}; {again}; state {} of {MAX_STATE} bytes",
                if notifies.is_empty() { "none".to_owned() } else { notifies.join(", ") },
                outcome.state_bytes
            ));
        }
        self.lines.extend(outcome.calls.iter().map(|call| format!("  call: {call}")));
        self.lines.extend(outcome.logs.iter().map(|log| format!("  log: {log}")));
        // What the run got wrong without an error, said once.
        let unchanged = outcome.error.is_none() && before.is_some() && before == outcome.scene;
        let fetched = super::fetched(&outcome.calls);
        let unfetched = self.fetched && !fetched && outcome.error.is_none();
        self.fetched |= fetched;
        let mut notes = round_notes(outcome.state_bytes, step.why.event().map(|e| (e.name.as_str(), unchanged)), unfetched);
        notes.extend(outcome.scene.as_ref().map(|s| s.notes(true)).unwrap_or_default());
        for note in notes {
            if !self.notes.contains(&note) {
                self.lines.push(format!("  note: {note}"));
                self.notes.push(note);
            }
        }
    }

    /// The report, for the assistant.
    pub fn report(self) -> String {
        let verdict = match self.failed {
            0 => format!("All {} steps did what the test expects.", self.steps),
            n => format!("{n} of {} steps FAILED. Fix the script, run live_preview with it, then this test again.", self.steps),
        };
        format!("{verdict}\n{}", self.lines.join("\n"))
    }
}

/// Why the screen can't have sent this tap; `None` when one of its widgets can.
fn not_offered(screen: &Scene, event: &TapEvent) -> Option<String> {
    // What a tool button's tap comes back as (`{name: "tool", args: {tool, ok}}`).
    if event.name.as_str() == "tool" {
        return None;
    }
    let offers = screen.offers();
    let events = || offers.iter().filter_map(|o| if let Action::Event(e) = o.action { Some((e, &o.sends)) } else { None });
    let named: Vec<_> = events().filter(|(e, _)| e.event == event.name).collect();
    if named.iter().any(|(e, sends)| e.args == event.args && sends.fits(event.value.as_ref())) {
        return None;
    }
    let said = |(e, sends): &(&crate::scene::EventAction, &crate::scene::Sends)| {
        let args = if e.args.is_empty() { String::new() } else { format!(" with args {}", Value::Object(e.args.clone())) };
        format!("\"{}\"{args} and {}", e.event.as_str(), sends.describe())
    };
    let name = event.name.as_str();
    Some(if named.is_empty() {
        let mut all: Vec<String> = events().map(|o| said(&o)).collect();
        all.dedup();
        match all.len() {
            0 => format!("nothing on the screen before this step sends an event, so \"{name}\" can't be tapped"),
            n => format!(
                "nothing on the screen before this step sends \"{name}\"; it sends {}{}",
                all.iter().take(6).cloned().collect::<Vec<_>>().join("; "),
                if n > 6 { "; …" } else { "" }
            ),
        }
    } else {
        let mut ways: Vec<String> = named.iter().map(said).collect();
        ways.dedup();
        format!("the screen before this step sends {}, not what this step gives", ways.iter().take(4).cloned().collect::<Vec<_>>().join(" or "))
    })
}

/// What a run did that the step doesn't expect.
fn wrong(expect: &Expect, outcome: &Outcome, texts: &[&str]) -> Vec<String> {
    if let Some(error) = &outcome.error {
        return vec![format!("the run failed: {error}")];
    }
    let mut wrong = Vec::new();
    let screen = texts.join(" | ").to_lowercase();
    for text in &expect.shows {
        if !screen.contains(&text.to_lowercase()) {
            wrong.push(format!("the screen doesn't show \"{text}\""));
        }
    }
    for text in &expect.hides {
        if screen.contains(&text.to_lowercase()) {
            wrong.push(format!("the screen shows \"{text}\""));
        }
    }
    let most = outcome.notifies.iter().map(|(how, _)| *how).max();
    let did = most.map_or("none", Attention::name);
    match (expect.notify, most) {
        (None, _)
        | (Some(ExpectNotify::None), None)
        | (Some(ExpectNotify::Notice), Some(Attention::Notice))
        | (Some(ExpectNotify::Chime), Some(Attention::Chime))
        | (Some(ExpectNotify::Speak), Some(Attention::Speak)) => {}
        (Some(want), _) => wrong.push(format!("notify: expected {}, the run did {did}", format!("{want:?}").to_lowercase())),
    }
    match (expect.again, outcome.again) {
        (None, _) | (Some(0), None) => {}
        (Some(want), Some(did)) if want == did => {}
        (Some(0), Some(did)) => wrong.push(format!("again: expected none, the run called again({did})")),
        (Some(want), did) => wrong.push(format!("again: expected again({want}), the run {}", did.map_or_else(|| "didn't call it".to_owned(), |m| format!("called again({m})")))),
    }
    wrong
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> LocalDateTime {
        LocalDateTime::new(2026, 11, 10, 14, 5).unwrap()
    }

    fn scene(text: &str) -> Scene {
        Scene::parse(&json!({ "cards": [{ "title": "Frost", "widgets": [{ "type": "stat", "label": "Outside", "value": text }] }] }).to_string()).unwrap()
    }

    #[test]
    fn steps_say_why_they_run_and_when() {
        let test = Test::parse(&json!({
            "stubs": { "json": { "weather.example": { "t": 8 } }, "ask": "fine" },
            "steps": [
                {},
                { "time": "23:50", "trigger": "wake", "stubs": { "json": { "weather.example": { "t": 3 } } } },
                { "time": "00:10", "event": { "name": "set", "value": 5 } },
                { "trigger": "again" },
                { "days_later": 2 },
                { "days_later": 1, "time": "00:05", "trigger": "start" },
                { "time": "00:01" },
            ],
        }))
        .unwrap();
        let runs = test.runs(now());
        let whens: Vec<String> = runs.iter().map(|(_, _, at)| at.iso()).collect();
        assert_eq!(
            whens,
            [
                "2026-11-10T14:05",
                "2026-11-10T23:50",
                "2026-11-11T00:10",
                "2026-11-11T00:10",
                "2026-11-13T00:10",
                "2026-11-14T00:05",
                "2026-11-15T00:01"
            ]
        );
        let whys: Vec<&str> = runs.iter().map(|(step, _, _)| step.why.trigger().name()).collect();
        assert_eq!(whys, ["schedule", "wake", "tap", "again", "schedule", "start", "schedule"]);
        // A step's stubs come before the test's, which answer the rest.
        assert_eq!(runs[0].1.json("https://api.weather.example/now?x=1"), Some(&json!({ "t": 8 })));
        assert_eq!(runs[1].1.json("https://api.weather.example/now?x=1"), Some(&json!({ "t": 3 })));
        assert_eq!(runs[1].1.ask(), Some(&json!("fine")));
        assert_eq!(runs[0].1.json("https://other.example/"), None);

        let bad = |steps: Value| Test::parse(&json!({ "steps": steps })).unwrap_err();
        assert!(bad(json!([])).contains("1–8 steps"));
        assert!(bad(json!([{ "trigger": "tap" }])).contains("needs its event"));
        assert!(bad(json!([{ "trigger": "wake", "event": { "name": "x" } }])).contains("leave trigger out"));
        assert!(bad(json!([{ "time": "25:00" }])).contains("isn't a time of day"), "{}", bad(json!([{ "time": "25:00" }])));
        assert!(bad(json!([{ "expects": {} }])).contains("unknown field"));
        assert!(bad(json!([{ "days_later": 61 }])).contains("at most 60"));
    }

    #[test]
    fn stubs_answer_in_the_shape_of_the_call() {
        let stubs: Stubs = serde_json::from_value(json!({
            "json": { "example.org/item": 1, "example.org/item/7": 2 },
            "page": { "news": "Rain all week", "shop": { "title": "Shop", "text": "Open" } },
            "tool": { "list_add": "added", "cal__events": { "ok": false, "text": "offline" }, "cal__today": [{ "title": "Dentist" }] },
        }))
        .unwrap();
        assert_eq!(stubs.json("https://example.org/item/7.json"), Some(&json!(2)), "the longest key");
        assert_eq!(stubs.page("https://news.example/").unwrap()["text"], "Rain all week");
        assert_eq!(stubs.page("https://shop.example/").unwrap()["title"], "Shop");
        assert_eq!(stubs.tool("list_add"), Some(("added".into(), false)));
        assert_eq!(stubs.tool("cal__events"), Some(("offline".into(), true)));
        assert_eq!(stubs.tool("cal__today"), Some((r#"[{"title":"Dentist"}]"#.into(), false)));
        assert_eq!(stubs.tool("other"), None);
    }

    #[test]
    fn a_step_is_checked_against_what_it_expects() {
        let step = |expect: Value| -> Step { serde_json::from_value(json!({ "expect": expect })).unwrap() };
        let mut session = Session::default();
        let warm = Outcome { scene: Some(scene("8°")), state_bytes: 12, ..Outcome::default() };
        session.record(&step(json!({ "shows": ["outside", "8°"], "hides": ["undefined"], "notify": "none", "again": 0 })), now(), warm);
        // The chime that should have come didn't, and the screen kept what it had.
        session.record(&step(json!({ "shows": ["3°"], "notify": "chime", "again": 10 })), now(), Outcome { state_bytes: 12, ..Outcome::default() });
        let cold = Outcome {
            scene: Some(scene("undefined°")),
            notifies: vec![(Attention::Chime, "Frost".into())],
            again: Some(10),
            ..Outcome::default()
        };
        session.record(&step(json!({ "notify": "chime", "again": 10 })), now(), cold);
        session.record(&step(json!({})), now(), Outcome { error: Some("ReferenceError: x is not defined".into()), ..Outcome::default() });
        let report = session.report();
        let expected = "2 of 4 steps FAILED. Fix the script, run live_preview with it, then this test again.\n\
            Step 1 (schedule at 2026-11-10 14:05): ok\n\
            \x20 screen: Frost | Outside | 8°\n\
            \x20 notify: none; no again(); state 12 of 16384 bytes\n\
            Step 2 (schedule at 2026-11-10 14:05): FAILED\n\
            \x20 wrong: the screen doesn't show \"3°\"\n\
            \x20 wrong: notify: expected chime, the run did none\n\
            \x20 wrong: again: expected again(10), the run didn't call it\n\
            \x20 screen: as it was (render returned null)\n\
            \x20 notify: none; no again(); state 12 of 16384 bytes\n\
            Step 3 (schedule at 2026-11-10 14:05): ok\n\
            \x20 screen: Frost | Outside | undefined°\n\
            \x20 notify: chime \"Frost\"; again(10); state 0 of 16384 bytes\n";
        assert!(report.starts_with(expected), "{report}");
        assert!(report.contains("  note: cards[0].widgets[0] (stat \"Outside\") shows \"undefined\""), "{report}");
        assert!(report.ends_with("Step 4 (schedule at 2026-11-10 14:05): FAILED\n  wrong: the run failed: ReferenceError: x is not defined"), "{report}");
    }

    fn controls() -> Scene {
        let widgets = json!([
            { "type": "button", "label": "Next", "action": { "event": "next" } },
            { "type": "buttons", "buttons": [
                { "label": "A", "action": { "event": "pick", "args": { "i": 0 } } },
                { "label": "B", "action": { "event": "pick", "args": { "i": 1 } } }] },
            { "type": "stepper", "label": "Servings", "value": 4, "min": 1, "max": 12, "action": { "event": "servings" } },
            { "type": "list", "items": [{ "text": "Kitchen", "value": "kitchen" }, { "text": "Hall" }], "action": { "event": "open" } },
            { "type": "button", "label": "Lights", "action": { "tool": "home__lights" } },
        ]);
        Scene::parse(&json!({ "cards": [{ "rows": 6, "widgets": widgets }] }).to_string()).unwrap()
    }

    #[test]
    fn a_tap_must_be_one_the_screen_offers() {
        let screen = controls();
        let tap = |event: Value| not_offered(&screen, &serde_json::from_value(event).unwrap());
        for fine in [
            json!({ "name": "next" }),
            json!({ "name": "pick", "args": { "i": 1 } }),
            json!({ "name": "servings", "value": 5 }),
            json!({ "name": "open", "value": "kitchen" }),
            json!({ "name": "open", "value": 1 }),
            json!({ "name": "tool", "args": { "tool": "home__lights", "ok": true } }),
        ] {
            assert_eq!(tap(fine.clone()), None, "{fine}");
        }
        let unknown = tap(json!({ "name": "prev" })).unwrap();
        assert!(unknown.starts_with("nothing on the screen before this step sends \"prev\"; it sends \"next\" and no value; "), "{unknown}");
        assert!(unknown.contains("\"pick\" with args {\"i\":0} and no value"), "{unknown}");
        assert_eq!(
            tap(json!({ "name": "pick", "value": 1 })).unwrap(),
            "the screen before this step sends \"pick\" with args {\"i\":0} and no value or \"pick\" with args {\"i\":1} and no value, not what this step gives"
        );
        assert!(tap(json!({ "name": "servings", "value": 40 })).unwrap().contains("\"servings\" and a number 1–12"));
        assert!(tap(json!({ "name": "open", "value": "attic" })).unwrap().contains("one of \"kitchen\", 1"));
        assert!(not_offered(&scene("1"), &serde_json::from_value(json!({ "name": "next" })).unwrap()).unwrap().contains("can't be tapped"));

        // In a test: the first step has no screen before it, so its tap is let through.
        let mut session = Session::default();
        let step = |event: Value| -> Step { serde_json::from_value(json!({ "event": event })).unwrap() };
        session.record(&step(json!({ "name": "anything" })), now(), Outcome { scene: Some(controls()), ..Outcome::default() });
        session.record(&step(json!({ "name": "prev" })), now(), Outcome { scene: Some(scene("2")), ..Outcome::default() });
        let report = session.report();
        assert!(report.starts_with("1 of 2 steps FAILED"), "{report}");
        assert!(report.contains("Step 2 (tap \"prev\" at 2026-11-10 14:05): FAILED\n  wrong: nothing on the screen before this step sends \"prev\""), "{report}");
    }

    #[test]
    fn a_tap_that_changes_nothing_is_noted() {
        let tap: Step = serde_json::from_value(json!({ "event": { "name": "next" } })).unwrap();
        let mut session = Session::default();
        let scene = |text: &str| {
            let widgets = json!([{ "type": "stat", "label": "Page", "value": text }, { "type": "button", "label": "Next", "action": { "event": "next" } }]);
            Scene::parse(&json!({ "cards": [{ "widgets": widgets }] }).to_string()).unwrap()
        };
        session.record(&serde_json::from_value(json!({})).unwrap(), now(), Outcome { scene: Some(scene("1")), ..Outcome::default() });
        session.record(&tap, now(), Outcome { scene: Some(scene("1")), ..Outcome::default() });
        let report = session.report();
        assert!(report.contains("Step 2 (tap \"next\" at") && report.contains("note: The tap left the screen exactly as it was"), "{report}");
    }
}
