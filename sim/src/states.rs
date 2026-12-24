//! Named UI states for the simulator and its screenshots.

use std::rc::Rc;

use anyhow::{Result, bail};
use voice_core::lists::{FromNotes, NewItem};
use voice_core::notes::{FinalNotes, Noted, Notes, Tracking, Update};
use voice_core::reminders::LocalDate;
use voice_core::scene::Scene;
use voice_core::health::{Health, Part, Problem};
use voice_core::settings::{Settings, Theme, WifiNetwork};
use w7c_ui::slint::{ComponentHandle, Model, ModelRc, VecModel};
use w7c_ui::{
    App, AssistantState, BatteryLevel, Question, SettingsModel, SetupStatus, Speaker, Status, TimerChip, UiEvent,
    CaptureKind, CaptureStatus, KeyboardModel, ListsModel, NoteSessionRow, NotesModel, NotesShown, NotesState, ReminderRow, SessionPage, WebStatus,
    WifiStatus,
};

pub const SCREENSHOT_TIME: w7c_ui::LocalTime =
    w7c_ui::LocalTime { year: 2026, month: 10, day: 29, weekday: 4, hour: 14, minute: 32 };

pub const ALL: &[(&str, &str)] = &[
    ("home", "idle home screen (dark)"),
    ("home-light", "idle home screen (light theme)"),
    ("home-pinned", "a home scene the agent pinned: clock, weather, timers"),
    ("timer-ringing", "a timer ran out: the alarm card with Dismiss, over the home screen"),
    ("timers-ringing", "two timers ran out at once"),
    ("live-card", "a live program's card after the home screen's clock"),
    ("live-actions", "a live program's card whose widgets call back into it, and its notice"),
    ("live-pages", "two live programs as home screens: the second page, after a swipe (dots in the top bar)"),
    ("live-narrow", "a live home screen of four narrow cards: values shrink to fit"),
    ("listening", "after the wake word"),
    ("holding", "the microphone held: listening until it's let go"),
    ("working", "thinking, with the tool that's running in the top bar"),
    ("speaking", "an answer with a scene"),
    ("transcript", "the transcript sheet, swiped up"),
    ("demo", "every widget kind"),
    ("demo-light", "every widget kind (light theme)"),
    ("widgets-charts", "charts: bars with labels and values, two named series, an area with a set range"),
    ("widgets-charts-light", "the charts in the light theme"),
    ("widgets-charts-five", "five lines in default colours: the legend wraps in the half-width card"),
    ("widgets-tables", "tables: columns with a header, striped; key/value; centred titles"),
    ("widgets-table-wrap", "a table whose long cells wrap, each row as tall as its tallest cell"),
    ("grid-weather", "the grid: small cards across the top, tiles below (the guide's first scene)"),
    ("grid-side", "the grid: two charts side by side, each half the width and a screen tall"),
    ("grid-stacked", "the grid: two charts stacked full width on one screen"),
    ("grid-beside", "the grid: a tall agenda beside two stacked cards"),
    ("grid-scroll", "the grid: a scene past row 6, so the table below scrolls"),
    ("grid-strip", "the grid: one-row cards (a line each) above a chart"),
    ("widgets-tiles", "a week of tiles and an agenda"),
    ("widgets-gauges", "gauges, chips, a divider and a stat with a trend line"),
    ("widgets-list-tap", "a list whose items can be tapped (chevrons) beside a checklist"),
    ("widgets-buttons", "rows of buttons: two under a list, two in a narrow card, four across"),
    ("widgets-controls", "steppers, coloured table cells, quiet and coloured buttons, six in a row"),
    ("widgets-pads", "tiles that can be tapped, and rows of buttons as a keypad"),
    ("widgets-hex", "custom colours allowed (the same scene off shows tones)"),
    ("offline", "no network, low battery"),
    ("settings-display", "settings: display"),
    ("settings-night", "settings: display, night mode on: the screen turns off when idle at night"),
    ("settings-sound", "settings: sound, the wake word off"),
    ("settings-time", "settings: time"),
    ("settings-wifi", "settings: Wi-Fi"),
    ("settings-assistant", "settings: assistant"),
    ("settings-problems", "settings: assistant, two models not working"),
    ("settings-web", "settings: web page, access code shown"),
    ("settings-web-scrolled", "settings: web page, dragged up to the buttons"),
    ("recording", "a recording running, a timer, and the stop dialog"),
    ("notes", "the note taker's live notes: the summary"),
    ("notes-problem", "taking notes while speech to text doesn't work"),
    ("notes-over-scene", "note taking started while the assistant's scene was up: the notes come to the front"),
    ("lists-over-scene", "the browse button tapped while a view was up: the browse screen comes to the front"),
    ("view-unsaved", "a view from the assistant: an outline bookmark, the close button, and Home"),
    ("view-saved", "the view after its bookmark was tapped: saved, with the notice"),
    ("view-behind-home", "Home tapped on a view: the home screen, the button now leading back to the view"),
    ("test-round", "a live program's test round: no bookmark, the close button declines it"),
    ("notes-then-home", "Home from the notes with the assistant's scene behind them: the home screen"),
    ("notes-closed-over-scene", "the notes closed with the assistant's scene behind them: the scene"),
    ("ask-over-scene", "a confirmation over the assistant's scene"),
    ("ask-over-settings", "a confirmation while settings is open"),
    ("stop-over-settings", "the stop dialog while settings is open"),
    ("ringing-over-ask", "a timer rings while a confirmation waits: the timer first"),
    ("notes-topic", "the notes screen: one topic"),
    ("notes-finishing", "the notes screen after Stop: writing the final notes"),
    ("notes-final", "final notes: the summary"),
    ("notes-todos", "final notes: every to-do, ticked while on the To-do list, one taken off"),
    ("notes-decisions", "final notes: every decision"),
    ("notes-final-topic", "final notes: one topic of the outline, with its to-dos"),
    ("notes-context", "final notes: a decision tapped: what was said around it, and the topic's notes"),
    ("notes-all", "the notes screen: the newest page of saved sessions, with Older"),
    ("notes-all-older", "all notes: a page further back, with Newer and Older"),
    ("notes-all-last", "all notes: the oldest page, with Newer only"),
    ("notes-menu", "the notes button's choice"),
    ("notes-delete", "all notes, the first one's bin tapped (Delete to confirm)"),
    ("lists", "the lists screen: a list with items done and to do"),
    ("lists-due", "the lists screen: to-dos with due dates, one overdue; those from notes grouped by meeting"),
    ("lists-by-owner", "the To-do list grouped by who was named for each to-do"),
    ("lists-by-due", "the To-do list grouped by due date"),
    ("lists-context", "a to-do from notes tapped on the lists screen: what was said around it"),
    ("lists-reminders", "the lists screen: the reminders"),
    ("lists-live", "the lists screen: the live programs, one failing"),
    ("browse-views", "the browse screen: the saved views"),
    ("browse-views-empty", "the browse screen: no saved views yet"),
    ("browse-views-delete", "the saved views, the first one's bin tapped (Delete to confirm)"),
    ("keyboard", "the on-screen keyboard, adding an item"),
    ("setup", "Wi-Fi setup hotspot"),
    ("setup-failed", "Wi-Fi setup after a wrong password"),
];

fn problems() -> Vec<(String, String)> {
    let mut health = Health::default();
    for (part, status, model) in [(Part::Checks, 404, "a-model-that-is-gone"), (Part::SpeechToText, 503, "parakeet")] {
        health.asked(part, Err(Problem::from_status(status, "home-server", model).unwrap()));
    }
    health.lines()
}

pub fn settings() -> Settings {
    let mut settings = Settings::default();
    for (ssid, password) in [("Cabin", "correct horse battery"), ("HomeNet", "staple-1234")] {
        settings.wifi.add(WifiNetwork { ssid: ssid.try_into().unwrap(), password: password.try_into().unwrap() });
    }
    settings.providers = serde_json::from_str(r#"[{"name":"lan","base_url":"http://192.168.1.20/v1"}]"#).unwrap();
    settings.language_models = serde_json::from_str(r#"[{"name":"chat","provider":"lan","model":"my-chat-model"}]"#).unwrap();
    settings.assistant.chat = Some("chat".try_into().unwrap());
    settings
}

pub fn home() -> Scene {
    Scene::default_home()
}

fn scene(json: &str) -> Box<Scene> {
    Box::new(Scene::parse(json).unwrap_or_else(|e| panic!("bad demo scene: {e}")))
}

const DEMO: &str = r#"{"title":"Demo","cards":[
  {"span":1,"title":"Outside","widgets":[{"type":"stat","label":"Temperature","value":"21","unit":"°C","trend":"up"},
     {"type":"icon","name":"sun","label":"Sunny"}]},
  {"span":1,"title":"Today","widgets":[{"type":"chart","label":"°C by hour","points":[12,13,15,18,20,21,21,19,17]},
     {"type":"chart","style":"bars","label":"Rain mm","points":[0,0,1,3,2,0,0,0]}]},
  {"span":2,"title":"Shopping","widgets":[{"type":"list","id":"shopping","checkable":true,
     "items":["Milk",{"text":"Eggs","checked":true},{"text":"Coffee","detail":"the dark roast"},"Bread"]}]},
  {"span":1,"widgets":[{"type":"progress","label":"Download","value":0.62},
     {"type":"countdown","label":"Pasta","seconds":540}]},
  {"span":1,"widgets":[{"type":"toggle","id":"lamp","label":"Desk lamp","on":true,"action":{"tool":"home__light","value_arg":"on"}},
     {"type":"slider","id":"dim","label":"Dimmer","value":40,"action":{"tool":"home__dim","value_arg":"level"}}]},
  {"span":1,"title":"Network","widgets":[{"type":"table","rows":[["IP","192.168.1.57"],["Signal","-58 dBm"],["Uptime","3 h 12 min"]]}]},
  {"span":1,"widgets":[{"type":"qr","payload":"https://example.com/recipe","label":"Recipe on your phone"},
     {"type":"button","label":"Read it out","action":{"say":"read the recipe"}}]}]}"#;

const PINNED: &str = r#"{"keep":"home","cards":[
  {"span":3,"widgets":[{"type":"clock"}]},
  {"span":1,"widgets":[{"type":"icon","name":"cloud","label":"17 °C"},{"type":"text","size":"small","text":"Cloudy, rain after 6 pm."}]},
  {"span":2,"title":"Next up","widgets":[{"type":"list","items":[{"text":"Dentist","detail":"Tomorrow 9:30"},{"text":"Bins out","detail":"Friday"}]}]},
  {"span":2,"title":"Timers","widgets":[{"type":"countdown","label":"Bread","seconds":1260}]}]}"#;

/// What a weather program drew (2026-10-31): four narrow cards, then a chart below.
const LIVE_NARROW: &str = r#"{"title":"Washington DC","cards":[{"span":1,"title":"Today","widgets":[{"type":"icon","name":"cloud","label":"Overcast"},{"type":"stat","label":"High / Low","value":"63° / 46°"},{"type":"stat","label":"Rain","value":"1","unit":"%"}]},{"span":1,"title":"11/01/2026","widgets":[{"type":"icon","name":"cloud","label":"Overcast"},{"type":"stat","label":"High / Low","value":"64° / 46°"},{"type":"stat","label":"Rain","value":"3","unit":"%"}]},{"span":1,"title":"11/02/2026","widgets":[{"type":"icon","name":"cloud","label":"Overcast"},{"type":"stat","label":"High / Low","value":"63° / 47°"},{"type":"stat","label":"Rain","value":"2","unit":"%"}]},{"span":1,"title":"11/03/2026","widgets":[{"type":"icon","name":"cloud","label":"Overcast"},{"type":"stat","label":"High / Low","value":"71° / 52°"},{"type":"stat","label":"Rain","value":"0","unit":"%"}]},{"title":"7-day outlook","widgets":[{"type":"chart","label":"Highs °F","points":[63,64,63,71,68,60,58]}]}]}"#;

const WIDGETS_CHARTS: &str = r#"{"title":"Charts","cards":[
  {"span":2,"title":"Highs this week","widgets":[{"type":"chart","style":"bars","points":[63,65,71,75,74],"labels":["Sun","Mon","Tue","Wed","Thu"],"y_min":40,"unit":"°","values":true}]},
  {"span":2,"title":"Temperature","title_align":"center","widgets":[{"type":"chart","series":[{"name":"High","points":[63,65,71,75,74]},{"name":"Low","points":[46,45,46,56,62],"color":"info"}],"labels":["Sun","Mon","Tue","Wed","Thu"],"unit":"°"}]},
  {"span":4,"widgets":[{"type":"chart","label":"Energy today (kWh)","style":"area","height":"small","points":[0.2,0.1,0.1,0.3,0.9,1.4,1.1,0.8,0.7,1.6,2.1,1.2],"labels":["0","2","4","6","8","10","12","14","16","18","20","22"],"y_min":0,"y_max":2.5,"color":"warn"}]}]}"#;

/// Five series, no colours given: the default colours, and a legend that wraps when narrow.
const WIDGETS_CHARTS_FIVE: &str = r#"{"title":"Rooms","cards":[
  {"span":2,"rows":6,"title":"Temperature","widgets":[{"type":"chart","series":[{"name":"Living room","points":[20,21,21,22,21,20]},{"name":"Kitchen","points":[19,22,23,21,20,19]},{"name":"Bedroom","points":[18,18,19,19,18,17]},{"name":"Office","points":[17,20,21,21,19,17]},{"name":"Outside","points":[8,11,14,15,12,9]}],"labels":["8a","10a","12p","2p","4p","6p"],"unit":"°"}]},
  {"span":2,"rows":6,"title":"Rainfall","widgets":[{"type":"chart","style":"bars","series":[{"name":"Mon","points":[2,4,1]},{"name":"Tue","points":[3,1,0]},{"name":"Wed","points":[0,2,5]},{"name":"Thu","points":[1,1,2]},{"name":"Fri","points":[4,3,1]}],"labels":["Week 1","Week 2","Week 3"],"unit":" mm"}]}]}"#;

const WIDGETS_TABLES: &str = r#"{"title":"Tables","cards":[
  {"span":3,"title":"Forecast","title_align":"center","widgets":[{"type":"table","columns":[{"label":"Day"},{"label":"Sky"},{"label":"High"},{"label":"Low"},{"label":"Rain"}],
    "rows":[["Sunday","Overcast","62°","46°","1%"],["Monday","Overcast","65°","45°","3%"],["Tuesday","Fog","71°","46°","0%"],["Wednesday","Showers","75°","56°","60%"]],"striped":true}]},
  {"span":1,"title":"Sun","title_align":"end","widgets":[{"type":"table","rows":[["Rise","6:58"],["Set","5:12"],["Day","10h 14m"]]}]},
  {"span":4,"widgets":[{"type":"text","text":"Centred text, in the warn tone.","align":"center","color":"warn"}]}]}"#;

/// One-row cards: a line each.
const GRID_STRIP: &str = r#"{"title":"Status","cards":[
  {"span":1,"rows":1,"widgets":[{"type":"text","text":"Wi-Fi: good"}]},
  {"span":1,"rows":1,"widgets":[{"type":"text","text":"Battery: 84%"}]},
  {"span":2,"rows":1,"widgets":[{"type":"chips","chips":["Online",{"text":"Charging","color":"good"},{"text":"Muted","color":"warn"}]}]},
  {"span":4,"rows":1,"widgets":[{"type":"divider","label":"Today"}]},
  {"span":4,"rows":4,"title":"Temperature","widgets":[{"type":"chart","points":[12,13,15,18,20,21,21,19],"labels":["6a","8a","10a","12p","2p","4p","6p","8p"],"unit":"°"}]}]}"#;

/// A table whose cells don't fit on one line (2026-11-04): they wrap.
const WIDGETS_TABLE_WRAP: &str = r#"{"title":"Trials","cards":[
  {"span":4,"title":"Where the levers are","widgets":[{"type":"table","columns":[{"label":"Trial"},{"label":"Region — Landmark"},{"label":"Boss inside"}],
    "rows":[["Trial of Fervor","Skydrowned Pulpit, Pandora — near the north cliffs, past the broken bridge","Hag of Fervor"],["Trial of Supremacy","Gradient of Dawn, Pandora — sealed arena under the old dam","Sera of Supremacy"],["Trial of Survival","Gradient of Dawn, Pandora — second door east of the camp","Skag of Survival"]],"striped":true}]},
  {"span":4,"widgets":[{"type":"text","size":"small","text":"Pull the lever by the sealed door, clear every wave, then open the chest."}]}]}"#;

const WIDGETS_TILES: &str = r#"{"title":"Week","cards":[
  {"span":4,"title":"This week","title_align":"center","widgets":[{"type":"tiles","tiles":[
    {"label":"Sun","icon":"cloud","value":"62°","detail":"46°"},{"label":"Mon","icon":"cloud","value":"65°","detail":"45°"},
    {"label":"Tue","icon":"wind","value":"71°","detail":"46°"},{"label":"Wed","icon":"rain","value":"75°","detail":"56°","color":"info"},
    {"label":"Thu","icon":"sun","value":"74°","detail":"62°","color":"warn"},{"label":"Fri","icon":"storm","value":"68°","detail":"55°","color":"danger"},
    {"label":"Sat","icon":"sun","value":"70°","detail":"52°","color":"warn"}]}]},
  {"span":2,"title":"Today","widgets":[{"type":"agenda","events":[
    {"time":"8:00","title":"Gym","state":"past"},{"time":"9:30","end":"10:00","title":"Standup","detail":"Room 2","state":"now"},
    {"time":"13:00","title":"Lunch with Sam","state":"next","color":"good"}]}]},
  {"span":2,"title":"Rooms","widgets":[{"type":"tiles","tiles":[{"label":"Kitchen","value":"21°"},{"label":"Office","value":"19°","color":"info"},{"label":"Garage","value":"8°","color":"danger"}]}]}]}"#;

const WIDGETS_GAUGES: &str = r#"{"title":"Gauges","cards":[
  {"span":1,"title":"CPU","title_align":"center","widgets":[{"type":"gauge","value":42,"unit":"%"}]},
  {"span":1,"title":"Humidity","title_align":"center","widgets":[{"type":"gauge","value":71,"unit":"%","color":"info","label":"Indoor"}]},
  {"span":2,"title":"Server","widgets":[{"type":"stat","label":"Requests / min","value":"1,284","trend":"up","color":"good","points":[3,4,4,6,5,7,9,8,11,12]},
    {"type":"divider","label":"Tags"},{"type":"chips","chips":["home",{"text":"urgent","color":"danger"},{"text":"waiting","color":"warn"},{"text":"done","color":"good"},"later","groceries"]}]}]}"#;

const WIDGETS_HEX: &str = r##"{"title":"Colours","cards":[
  {"span":2,"title":"Custom","widgets":[{"type":"stat","label":"Orange","value":"42","color":"#ff8000"},{"type":"progress","label":"Purple","value":0.6,"color":"#9b59b6"}]},
  {"span":2,"title":"Chart","widgets":[{"type":"chart","style":"bars","series":[{"name":"Pink","points":[3,5,4],"color":"#ff4f9a"},{"name":"Teal","points":[2,4,6],"color":"#00a39b"}],"labels":["A","B","C"]}]}]}"##;

const LIVE_CALENDAR: &str = r#"{"title":"Today","cards":[
  {"span":2,"title":"Today","widgets":[{"type":"list","items":[{"text":"Standup","detail":"09:00"},{"text":"Dentist","detail":"15:30"},{"text":"Dinner with Sam","detail":"19:00"}]}]}]}"#;

const LIVE_ACTIONS: &str = r#"{"title":"Laundry","cards":[
  {"span":2,"title":"Laundry","widgets":[{"type":"stat","label":"Loads this week","value":"3"},
    {"type":"button","label":"Start a load","action":{"event":"start","args":{"minutes":45}}},
    {"type":"toggle","label":"Tell me when it's done","on":true,"action":{"event":"tell"}},
    {"type":"slider","label":"Minutes","value":45,"min":15,"max":90,"action":{"tool":"timer_start","args":{"label":"Laundry"},"value_arg":"minutes"}}]}]}"#;

const WIDGETS_LIST_TAP: &str = r#"{"title":"Laundry","cards":[
  {"span":2,"title":"Programme","widgets":[{"type":"list","items":[{"text":"Cottons","detail":"60°, 2 h 10","value":"cottons"},
    {"text":"Quick wash","detail":"30°, 30 min","value":"quick"},{"text":"Wool","detail":"cold, 45 min","value":"wool"}],"action":{"say":"Start that programme"}}]},
  {"span":2,"title":"To fold","widgets":[{"type":"list","items":["Towels",{"text":"Sheets","checked":true}],"checkable":true}]}]}"#;

const WIDGETS_BUTTONS: &str = r#"{"title":"Stories","cards":[
  {"span":3,"title":"Page 2 of 5","widgets":[{"type":"list","items":["Show HN: a tiny Forth for the ESP32","Why the sky is dark at night","The last mile of every network"]},
    {"type":"buttons","buttons":[{"label":"Previous","action":{"say":"previous page"}},{"label":"Next","action":{"say":"next page"}}]}]},
  {"span":1,"title":"Volume","widgets":[{"type":"stat","label":"Now","value":"40","unit":"%"},
    {"type":"buttons","buttons":[{"label":"−","action":{"say":"quieter"}},{"label":"+","action":{"say":"louder"}}]}]},
  {"span":4,"widgets":[{"type":"buttons","buttons":[{"label":"Today","action":{"say":"today"}},{"label":"Week","action":{"say":"this week"}},
    {"label":"Month","action":{"say":"this month"}},{"label":"Year","action":{"say":"this year"}}]}]}]}"#;

const WIDGETS_CONTROLS: &str = r#"{"title":"Recipe","cards":[
  {"span":2,"rows":4,"title":"Pancakes","widgets":[
    {"type":"stepper","label":"Servings","value":4,"min":1,"max":12,"action":{"say":"servings"}},
    {"type":"stepper","label":"Oven","value":180,"min":100,"max":250,"step":10,"unit":"°C"},
    {"type":"table","rows":[["Flour",{"text":"250 g","color":"good"}],["Milk",{"text":"none left","color":"danger"}],["Eggs",2]]}]},
  {"span":2,"rows":4,"title":"Question 3 of 10","widgets":[
    {"type":"text","text":"Which planet is the largest?"},
    {"type":"buttons","buttons":[{"label":"Mars","color":"neutral","action":{"say":"Mars"}},{"label":"Jupiter","color":"neutral","action":{"say":"Jupiter"}},
      {"label":"Venus","color":"neutral","action":{"say":"Venus"}}]},
    {"type":"buttons","buttons":[{"label":"1","action":{"say":"1"}},{"label":"2","color":"good","action":{"say":"2"}},{"label":"3","color":"warn","action":{"say":"3"}},
      {"label":"4","color":"danger","action":{"say":"4"}},{"label":"5","color":"info","action":{"say":"5"}},{"label":"6","color":"neutral","action":{"say":"6"}}]},
    {"type":"button","label":"Skip","color":"neutral","action":{"say":"skip"}}]}]}"#;

const WIDGETS_PADS: &str = r#"{"title":"Home","cards":[
  {"span":4,"rows":2,"title":"Rooms","widgets":[{"type":"tiles","action":{"say":"room"},"tiles":[
    {"label":"Kitchen","icon":"lightbulb","value":"2 on","color":"warn"},{"label":"Hall","value":"Off","detail":"since 9:00"},
    {"label":"Office","icon":"thermometer","value":"21°"},{"label":"Garage","value":"Open","color":"danger"}]}]},
  {"span":2,"rows":4,"title":"Code","widgets":[
    {"type":"buttons","buttons":[{"label":"1","color":"neutral","action":{"say":"1"}},{"label":"2","color":"neutral","action":{"say":"2"}},{"label":"3","color":"neutral","action":{"say":"3"}}]},
    {"type":"buttons","buttons":[{"label":"4","color":"neutral","action":{"say":"4"}},{"label":"5","color":"neutral","action":{"say":"5"}},{"label":"6","color":"neutral","action":{"say":"6"}}]},
    {"type":"buttons","buttons":[{"label":"7","color":"neutral","action":{"say":"7"}},{"label":"8","color":"neutral","action":{"say":"8"}},{"label":"9","color":"neutral","action":{"say":"9"}}]}]},
  {"span":2,"rows":4,"title":"Week","widgets":[{"type":"tiles","tiles":[{"label":"Mon","value":"12°"},{"label":"Tue","value":"14°"},{"label":"Wed","value":"9°"}]}]}]}"#;

const WEATHER: &str = r#"{"title":"Weather","cards":[
  {"span":2,"widgets":[{"type":"icon","name":"rain","label":"Showers from 3 pm"},{"type":"stat","label":"High","value":"16","unit":"°C","trend":"down"}]},
  {"span":2,"title":"Chance of rain","widgets":[{"type":"chart","style":"bars","points":[5,10,20,60,80,70,40,20]}]}]}"#;

fn connected() -> UiEvent {
    UiEvent::Wifi(WifiStatus::Connected { ssid: "HomeNet".into(), rssi: -58, ip: "192.168.1.57".into() })
}

fn say(app: &App, speaker: Speaker, text: &str) {
    app.handle(UiEvent::Said { speaker, text: text.into() });
}

fn light(app: &App) {
    let mut s = settings();
    s.display.theme = Theme::Light;
    app.handle(UiEvent::Settings(Box::new(s)));
}

fn sample_question() -> Question {
    Question {
        id: 7,
        title: "Delete the event \"Dentist\" from your calendar?".into(),
        detail: "calendar.delete_event on the server \"home\", asked for by the assistant. It can't be undone.".into(),
    }
}

fn settings_section(app: &App, section: i32) {
    app.window().global::<SettingsModel>().set_section(section);
    app.window().global::<Status>().invoke_open_settings();
}

fn setup(app: &App) {
    app.handle(UiEvent::Setup(SetupStatus::Started {
        ssid: "W7C-59EC".into(),
        password: "k7m-p2x-9qr".into(),
        url: "http://192.168.4.1/".into(),
        closes_in_s: 600,
    }));
}

/// Puts `app` into the named state.
pub fn apply(app: &Rc<App>, name: &str) -> Result<()> {
    if name != "offline" {
        app.handle(connected());
        app.handle(UiEvent::TimeSynced);
    }
    app.handle(UiEvent::About(vec![
        ("Firmware".into(), "0.1.0 (simulator)".into()),
        ("Address".into(), "192.168.1.57".into()),
        ("Memory".into(), "73 KB internal, 10.4 MB PSRAM free".into()),
    ]));
    match name {
        "home" => {}
        "home-light" => light(app),
        "home-pinned" => {
            app.handle(UiEvent::Scene(scene(PINNED)));
            let chips = vec![TimerChip { label: "Bread".into(), end_s: 1260 }];
            app.window().global::<Status>().set_timers(ModelRc::new(VecModel::from(chips)));
        }
        "live-card" => app.handle(UiEvent::LiveScene {
            id: "todays-calendar".into(),
            placement: voice_core::live::Placement::Card,
            scene: scene(LIVE_CALENDAR),
        }),
        "widgets-charts" => app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS))),
        "widgets-charts-light" => {
            light(app);
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
        }
        "widgets-tables" => app.handle(UiEvent::Scene(scene(WIDGETS_TABLES))),
        "widgets-table-wrap" => app.handle(UiEvent::Scene(scene(WIDGETS_TABLE_WRAP))),
        "grid-weather" => app.handle(UiEvent::Scene(scene(voice_core::scene::guide::SCENES[0].1))),
        "widgets-charts-five" => app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS_FIVE))),
        "grid-side" => app.handle(UiEvent::Scene(scene(voice_core::scene::guide::SCENES[1].1))),
        "grid-stacked" => app.handle(UiEvent::Scene(scene(voice_core::scene::guide::SCENES[2].1))),
        "grid-beside" => app.handle(UiEvent::Scene(scene(voice_core::scene::guide::SCENES[3].1))),
        "grid-scroll" => app.handle(UiEvent::Scene(scene(voice_core::scene::guide::SCENES[4].1))),
        "grid-strip" => app.handle(UiEvent::Scene(scene(GRID_STRIP))),
        "widgets-tiles" => app.handle(UiEvent::Scene(scene(WIDGETS_TILES))),
        "widgets-gauges" => app.handle(UiEvent::Scene(scene(WIDGETS_GAUGES))),
        "widgets-list-tap" => app.handle(UiEvent::Scene(scene(WIDGETS_LIST_TAP))),
        "widgets-buttons" => app.handle(UiEvent::Scene(scene(WIDGETS_BUTTONS))),
        "widgets-controls" => app.handle(UiEvent::Scene(scene(WIDGETS_CONTROLS))),
        "widgets-pads" => app.handle(UiEvent::Scene(scene(WIDGETS_PADS))),
        "widgets-hex" => {
            let mut s = settings();
            s.display.custom_colors = true;
            app.handle(UiEvent::Settings(Box::new(s)));
            app.handle(UiEvent::Scene(scene(WIDGETS_HEX)));
        }
        "live-actions" => {
            // As the firmware sends it: every action bound to the program.
            let id = voice_core::live::ProgramId::from_name("Laundry");
            let scene = Box::new(voice_core::live::bind(*scene(LIVE_ACTIONS), Some(&id)));
            app.handle(UiEvent::LiveScene { id: "laundry".into(), placement: voice_core::live::Placement::Card, scene });
            say(app, Speaker::Notice, "Laundry: The washer is done");
        }
        "live-pages" => {
            app.handle(UiEvent::LiveScene { id: "weekly-weather".into(), placement: voice_core::live::Placement::Home, scene: scene(LIVE_NARROW) });
            app.handle(UiEvent::LiveScene { id: "todays-calendar".into(), placement: voice_core::live::Placement::Home, scene: scene(LIVE_CALENDAR) });
            app.handle(UiEvent::LiveRefreshed { id: "weekly-weather".into(), at: w7c_ui::LocalTime { hour: 6, minute: 0, ..SCREENSHOT_TIME } });
            app.handle(UiEvent::LiveRefreshed { id: "todays-calendar".into(), at: w7c_ui::LocalTime { hour: 14, minute: 17, ..SCREENSHOT_TIME } });
            app.handle(UiEvent::ShowLive { id: "todays-calendar".into() });
        }
        "live-narrow" => app.handle(UiEvent::LiveScene {
            id: "weekly-weather".into(),
            placement: voice_core::live::Placement::Home,
            scene: scene(LIVE_NARROW),
        }),
        "working" => {
            app.handle(UiEvent::Assistant(AssistantState::Thinking));
            app.handle(UiEvent::Working(Some("Searching for \u{201c}tides in Annapolis this weekend\u{201d}".into())));
        }
        "listening" => {
            app.handle(UiEvent::Assistant(AssistantState::Listening));
            app.handle(UiEvent::MicLevel(0.7));
        }
        "holding" => {
            app.handle(UiEvent::Assistant(AssistantState::Listening));
            app.handle(UiEvent::Line { speaker: Speaker::Notice, text: "Listening… let go to send".into() });
            app.handle(UiEvent::MicLevel(0.7));
            app.window().global::<Status>().set_holding(true);
        }
        "speaking" => {
            say(app, Speaker::User, "What's the weather this afternoon?");
            app.handle(UiEvent::Scene(scene(WEATHER)));
            app.handle(UiEvent::Assistant(AssistantState::Speaking));
            say(
                app,
                Speaker::Assistant,
                "Showers are likely from about three o'clock, with a high of sixteen degrees — take an umbrella.",
            );
        }
        "transcript" => {
            say(app, Speaker::User, "What's the weather this afternoon?");
            say(app, Speaker::Assistant, "Showers are likely from about three o'clock, with a high of sixteen degrees.");
            app.handle(UiEvent::Said { speaker: Speaker::Notice, text: "Showed: Weather".into() });
            say(app, Speaker::User, "And tomorrow?");
            say(app, Speaker::Assistant, "Tomorrow looks dry and sunny, around nineteen degrees — a good day for the bins to go out.");
            say(app, Speaker::User, "Thanks!");
            say(app, Speaker::Assistant, "You're welcome. 👋");
            app.window().set_transcript_open(true);
        }
        "demo" => app.handle(UiEvent::Scene(scene(DEMO))),
        "demo-light" => {
            light(app);
            app.handle(UiEvent::Scene(scene(DEMO)));
        }
        "offline" => {
            app.handle(UiEvent::Wifi(WifiStatus::Offline { retry_in_s: 30 }));
            app.handle(UiEvent::Battery(Some(BatteryLevel { percent: 12, charging: false })));
            app.handle(UiEvent::Assistant(AssistantState::Error));
            app.handle(UiEvent::Line { speaker: Speaker::Notice, text: "Can't reach the assistant: no network.".into() });
        }
        "settings-display" => settings_section(app, 0),
        "settings-night" => {
            let model = app.window().global::<SettingsModel>();
            model.set_night_enabled(true);
            model.set_night_screen(1);
            settings_section(app, 0);
        }
        "settings-sound" => {
            app.window().global::<SettingsModel>().set_wake_word(false);
            settings_section(app, 1);
        }
        "settings-time" => settings_section(app, 2),
        "settings-wifi" => settings_section(app, 3),
        "settings-assistant" => {
            app.handle(UiEvent::Usage(vec![
                ("chat".into(), "today 13.5k (0.04) · month 1.35M (4.09)".into()),
                ("quick".into(), "today ~3.4k · month ~93.4k".into()),
                ("a-model-with-a-long-name".into(), "today 0 (0.00) · month 12.20M (112.40)".into()),
            ]));
            settings_section(app, 4);
        }
        "settings-problems" => {
            app.handle(UiEvent::Problems(problems()));
            settings_section(app, 4);
        }
        "timer-ringing" => {
            app.handle(UiEvent::Timers(vec![("Eggs".into(), 185)]));
            app.handle(UiEvent::Ringing(vec!["Pasta".into()]));
        }
        "timers-ringing" => app.handle(UiEvent::Ringing(vec!["Pasta".into(), "Garlic bread".into()])),
        "recording" => {
            app.handle(UiEvent::Timers(vec![("Tea".into(), 185)]));
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 754 })));
            app.window().global::<Status>().invoke_ask_stop_capture();
        }
        "notes" => {
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 754 })));
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
        }
        "notes-problem" => {
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 754 })));
            let mut notes = sample_notes();
            notes.status = "Not transcribing · retrying".into();
            app.handle(UiEvent::Notes(Box::new(notes)));
            app.handle(UiEvent::Problems(vec![problems().remove(1)]));
            let (what, effect) = problems().remove(1);
            app.handle(UiEvent::Said { speaker: Speaker::Notice, text: format!("{what}. {effect}") });
        }
        "notes-over-scene" => {
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 3 })));
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
        }
        "notes-then-home" => {
            // Home from the notes takes the scene down too: the first page of the home screen.
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
            app.window().global::<Status>().invoke_go_home();
        }
        "notes-closed-over-scene" => {
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
            app.window().global::<NotesModel>().invoke_close();
        }
        "ask-over-scene" => {
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
            app.handle(UiEvent::Ask(sample_question()));
        }
        "ask-over-settings" => {
            settings_section(app, 0);
            app.handle(UiEvent::Ask(sample_question()));
        }
        "stop-over-settings" => {
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Recording, elapsed_s: 61 })));
            app.window().global::<Status>().invoke_ask_stop_capture();
            settings_section(app, 0);
        }
        "ringing-over-ask" => {
            app.handle(UiEvent::Ask(sample_question()));
            app.handle(UiEvent::Ringing(vec!["Pasta".into()]));
        }
        "lists-over-scene" => {
            app.handle(UiEvent::Scene(scene(WIDGETS_CHARTS)));
            app.handle(UiEvent::Lists(Box::new(sample_lists())));
            app.window().global::<Status>().invoke_show_lists();
        }
        "view-unsaved" => app.handle(UiEvent::Scene(scene(SAVED_VIEW))),
        "view-saved" => {
            app.handle(UiEvent::Scene(scene(SAVED_VIEW)));
            app.window().global::<Status>().invoke_save_view();
            app.handle(UiEvent::ViewSaved { id: 9, name: "Kitchen plan".into(), scene: scene(SAVED_VIEW) });
        }
        "view-behind-home" => {
            app.handle(UiEvent::Scene(scene(SAVED_VIEW)));
            app.window().global::<Status>().invoke_go_home();
        }
        "test-round" => app.handle(UiEvent::TestRound(scene(LIVE_CALENDAR))),
        "browse-views" | "browse-views-empty" | "browse-views-delete" => {
            app.handle(UiEvent::Lists(Box::new(sample_lists())));
            app.handle(UiEvent::Reminders(sample_reminders()));
            app.handle(UiEvent::LivePrograms(sample_live()));
            if name != "browse-views-empty" {
                app.handle(UiEvent::Views(sample_views()));
            }
            app.window().global::<Status>().invoke_show_lists();
            app.window().global::<ListsModel>().invoke_select(sample_lists().iter().count() as i32 + 2);
            if name == "browse-views-delete" {
                // The first view's bin.
                let at = w7c_ui::slint::LogicalPosition::new(760.0, 128.0);
                let window = app.window().window();
                window.dispatch_event(w7c_ui::slint::platform::WindowEvent::PointerPressed { position: at, button: w7c_ui::slint::platform::PointerEventButton::Left });
                window.dispatch_event(w7c_ui::slint::platform::WindowEvent::PointerReleased { position: at, button: w7c_ui::slint::platform::PointerEventButton::Left });
            }
        }
        "notes-topic" => {
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
            select_notes_page(app, "Launch date");
        }
        "notes-finishing" => {
            let mut shown = sample_notes();
            shown.state = NotesState::Finishing;
            shown.status = "Stopped · writing the final notes…".into();
            app.handle(UiEvent::Notes(Box::new(shown)));
            app.window().global::<Status>().invoke_show_notes();
        }
        "notes-final" | "notes-todos" | "notes-decisions" | "notes-final-topic" | "notes-context" => {
            app.handle(UiEvent::Notes(Box::new(final_notes())));
            app.window().global::<Status>().invoke_show_notes();
            match name {
                "notes-todos" => select_notes_page(app, "To-dos"),
                "notes-decisions" => select_notes_page(app, "Decisions"),
                "notes-context" => {
                    select_notes_page(app, "Decisions");
                    app.window().global::<NotesModel>().invoke_show_decision(0);
                    app.handle(UiEvent::NoteContext(Box::new(sample_context(FINAL_ID, Noted::Decision(0)))));
                }
                "notes-final-topic" => select_notes_page(app, "Launch date"),
                _ => {}
            }
        }
        "notes-all" => app.handle(UiEvent::NoteSessions(sample_sessions(None))),
        "notes-all-older" | "notes-all-last" => {
            // As if Older were tapped (once, or until the oldest), each page as the card sends it.
            let mut page = sample_sessions(None);
            app.handle(UiEvent::NoteSessions(page.clone()));
            let times = if name == "notes-all-older" { 1 } else { usize::MAX };
            for _ in 0..times {
                let Some(older) = page.older.clone() else { break };
                app.window().global::<NotesModel>().invoke_older_sessions();
                page = sample_sessions(Some(&older));
                app.handle(UiEvent::NoteSessions(page.clone()));
            }
        }
        "notes-delete" => {
            app.handle(UiEvent::NoteSessions(sample_sessions(None)));
            // The first session's bin.
            let at = w7c_ui::slint::LogicalPosition::new(760.0, 128.0);
            let window = app.window().window();
            window.dispatch_event(w7c_ui::slint::platform::WindowEvent::PointerPressed { position: at, button: w7c_ui::slint::platform::PointerEventButton::Left });
            window.dispatch_event(w7c_ui::slint::platform::WindowEvent::PointerReleased { position: at, button: w7c_ui::slint::platform::PointerEventButton::Left });
        }
        "lists" | "lists-due" | "lists-by-owner" | "lists-by-due" | "lists-context" | "lists-reminders" | "lists-live" | "keyboard" => {
            app.handle(UiEvent::Lists(Box::new(sample_lists())));
            app.handle(UiEvent::Reminders(sample_reminders()));
            app.handle(UiEvent::LivePrograms(sample_live()));
            app.window().global::<Status>().invoke_show_lists();
            let lists = app.window().global::<ListsModel>();
            if name.starts_with("lists-") && !matches!(name, "lists-reminders" | "lists-live") {
                lists.invoke_select(1);
            }
            // By meeting, topic, owner, due date.
            for _ in 0..match name {
                "lists-by-owner" => 2,
                "lists-by-due" => 3,
                _ => 0,
            } {
                lists.invoke_group_next();
            }
            if name == "lists-context" {
                // The first to-do from the final notes: #4 on the list.
                lists.invoke_show_context(4);
                app.handle(UiEvent::NoteContext(Box::new(sample_context(FINAL_ID, Noted::Todo(0)))));
            }
            if name == "lists-reminders" {
                app.window().global::<ListsModel>().invoke_select(sample_lists().iter().count() as i32);
            }
            if name == "lists-live" {
                app.window().global::<ListsModel>().invoke_select(sample_lists().iter().count() as i32 + 1);
            }
            if name == "keyboard" {
                let keyboard = app.window().global::<KeyboardModel>();
                keyboard.set_title("Add".into());
                keyboard.set_text("Oat milk".into());
                keyboard.set_open(true);
            }
        }
        "notes-menu" => app.window().global::<Status>().set_capture_menu(true),
        "settings-web" | "settings-web-scrolled" => {
            app.handle(UiEvent::Web(WebStatus::Serving {
                url: "https://w7c-59ec.local".into(),
                ip_url: "https://192.168.1.57".into(),
                token: "K7MP-2X9Q-RABC-DEFG-HJKL".into(),
                mcp_token: Some("T4WN-6YBD-MNPQ-RSTU-VWXY".into()),
                fingerprint: "3F:A2:9C:01:5E:77:D4:B8:00:11:22:33".into(),
            }));
            settings_section(app, 5);
            app.window().global::<SettingsModel>().set_web_revealed(true);
            app.window().global::<SettingsModel>().set_web_mcp(true);
            if name == "settings-web-scrolled" {
                use w7c_ui::slint::platform::{PointerEventButton, WindowEvent};
                let window = app.window().window();
                let at = |y: f32| w7c_ui::slint::LogicalPosition::new(500.0, y);
                window.dispatch_event(WindowEvent::PointerPressed { position: at(420.0), button: PointerEventButton::Left });
                for y in [380.0, 300.0, 220.0, 140.0] {
                    window.dispatch_event(WindowEvent::PointerMoved { position: at(y) });
                }
                window.dispatch_event(WindowEvent::PointerReleased { position: at(140.0), button: PointerEventButton::Left });
            }
        }
        "setup" => setup(app),
        "setup-failed" => {
            setup(app);
            app.handle(UiEvent::Setup(SetupStatus::Failed(
                "HomeNet rejected the password. Check it and try again.".into(),
            )));
        }
        other => bail!("unknown state {other:?} (try --list)"),
    }
    Ok(())
}

/// Notes as the note taker builds them, for the notes screen's states.
pub fn sample_notes() -> NotesShown {
    let mut notes = Notes::default();
    let update = |json: &str| Update::parse(json).expect("sample notes");
    notes.merge(update(r#"{"summary": "Planning the app launch. The payment bug is fixed, but older phones need another week of testing, so the launch moves from November 12th to the 19th. Marketing needs final screenshots; a press release is undecided.", "participants": ["Sam", "Ana"],
        "topics": [
          {"topic": "Launch date", "at": "00:00:25", "points": ["The 12th was the plan", "QA needs another week on older phones", "Support asked for two days' notice"],
           "decisions": ["Launch on November 19th instead of the 12th"], "questions": ["Does the app store review add delay?"]},
          {"topic": "Marketing screenshots", "at": "00:00:48", "points": ["Final screenshots needed by next Friday", "Dark mode shots too"],
           "actions": [{"text": "Send final screenshots to Ana", "owner": "Design team"}]},
          {"topic": "Payment bug", "at": "00:01:08", "points": ["Fixed in build 412", "Crash only on Android 9"],
           "actions": [{"text": "Write the testing plan", "owner": "Sam"}]},
          {"topic": "Press release", "at": "00:01:49", "questions": ["Do we need a press release?"],
           "actions": [{"text": "Ask the agency about a press release", "owner": "Ana"}]}
        ]}"#));
    NotesShown {
        id: "20261030-124225".into(),
        title: "Launch planning".into(),
        status: "Taking notes · 12 min · 4 topics".into(),
        state: NotesState::Taking,
        notes,
    }
}

/// Opens the page of the notes screen whose row on the left is titled `title`.
fn select_notes_page(app: &App, title: &str) {
    let model = app.window().global::<NotesModel>();
    let i = model.get_tabs().iter().chain(model.get_sections().iter()).position(|s| s.title == title).expect("a page with that title");
    model.set_selected(i as i32);
    model.invoke_select(i as i32);
}

/// The notes written from the whole transcript once the session ended, with its to-dos.
pub fn final_notes() -> NotesShown {
    let answer = r#"{"title": "App launch planning and marketing review", "summary": "The payment bug is fixed, but older phones need another week of testing, so the launch moves from November 12th to the 19th. Marketing needs final screenshots by next Friday; a press release is still undecided.", "participants": ["Sam", "Ana"],
        "topics": [
          {"topic": "Launch date", "at": "00:00:25", "points": ["The 12th was the plan", "QA needs another week on older phones"], "decisions": ["Launch on November 19th instead of the 12th"],
           "todos": [{"text": "Write the testing plan for older phones", "owner": "Sam", "at": "00:00:36", "due": "2026-10-30", "due_said": "by Thursday"}, {"text": "Tell support the new date"}]},
          {"topic": "Marketing", "at": "00:00:48", "points": ["Final screenshots needed, dark mode too"], "decisions": ["Dark mode screenshots too"], "questions": ["Do we need a press release?"],
           "todos": [{"text": "Send final screenshots to Ana", "owner": "Design team", "due": "2026-11-06", "due_said": "next Friday"}, {"text": "Ask the agency about a press release", "owner": "Ana"}]},
          {"topic": "Payment bug", "at": "00:01:08", "points": ["Fixed in build 412", "Crash only on Android 9"]},
          {"topic": "Beta feedback from the store reviewers", "at": "00:12:40", "points": ["Reviewers liked the new onboarding"]},
          {"topic": "Release notes and the support handover", "at": "00:31:05", "points": ["Support gets the notes a day early"]}
        ]}"#;
    let mut notes = Notes::from_final(vec![FinalNotes::parse(answer, &sample_transcript().join("\n")).expect("sample final notes")]);
    // All on the To-do list (see `sample_lists`) but one taken off.
    for todo in 0..notes.todo_items().len() {
        notes.set_tracking(todo, if todo == 1 { Tracking::Dismissed } else { Tracking::Listed });
    }
    NotesShown {
        id: FINAL_ID.into(),
        title: notes.title.clone().unwrap_or_default(),
        status: "Final notes · 2026-10-29 12:42".into(),
        state: NotesState::Done,
        notes,
    }
}

/// The session `final_notes` are of.
const FINAL_ID: &str = "20261029-124225";

fn sample_transcript() -> Vec<String> {
    [
        (12, "Okay, let's start with the launch."),
        (25, "The twelfth was the plan, but QA says older phones need another week."),
        (31, "Then let's launch on the nineteenth instead of the twelfth. Everyone fine with that?"),
        (36, "Sam, can you write the testing plan for the older phones by Thursday?"),
        (41, "Yes, I'll have it by Thursday."),
        (44, "And somebody should tell support about the new date."),
        (48, "Marketing: we need the final screenshots next Friday."),
        (55, "Dark mode ones too, we decided that last time."),
        (62, "Ana can ask the agency whether we need a press release at all."),
        (68, "The payment bug is fixed in build 412."),
    ]
    .into_iter()
    .map(|(s, text)| voice_core::notes::transcript_line(s * 1000, text))
    .collect()
}

/// What the device answers when a to-do or a decision is tapped.
pub fn sample_context(id: &str, noted: Noted) -> w7c_ui::NoteContext {
    let shown = final_notes();
    let context = (id == FINAL_ID).then(|| shown.notes.context_of(noted, sample_transcript())).flatten();
    w7c_ui::NoteContext { id: id.into(), noted, session: shown.title, date: LocalDate::parse("2026-10-29"), context }
}

/// A page of 45 sample sessions as the card would send it: the newest, or the ones after
/// `older_than` (paged by the same code as the device).
pub fn sample_sessions(older_than: Option<&str>) -> SessionPage {
    use voice_core::capture::{PageFrom, newest_first, page};
    use voice_core::web::RecordingId;
    const TITLES: [&str; 6] = ["Weekly sync", "Design review", "Pilot planning", "One-on-one", "Hiring loop", "Roadmap"];
    let named = [
        ("20261030-124225", "Launch planning", "Today 12:42 · 12 min"),
        ("20261029-160010", "Kitchen remodel", "Yesterday 16:00 · 48 min"),
        ("20261027-091500", "Weekly sync", "Mon 27 Oct 09:15 · 31 min"),
    ];
    let mut all: Vec<(RecordingId, String, String)> =
        named.iter().map(|(id, title, detail)| (RecordingId::parse(id).unwrap(), (*title).to_owned(), (*detail).to_owned())).collect();
    for i in 0..42u8 {
        let (month, day) = (10 - i / 28, 26 - i % 26);
        let id = RecordingId::from_time(2026, month, day, 9 + i % 8, 0, 0);
        all.push((id, TITLES[usize::from(i) % TITLES.len()].to_owned(), format!("2026-{month:02}-{day:02} {:02}:00 · {} min", 9 + i % 8, 20 + i)));
    }
    all.sort_by(|a, b| newest_first(&a.0, &b.0));
    all.dedup_by(|a, b| a.0 == b.0);
    let ids: Vec<RecordingId> = all.iter().map(|s| s.0.clone()).collect();
    let from = older_than.and_then(RecordingId::parse).map_or(PageFrom::Newest, PageFrom::OlderThan);
    let paged = page(&ids, &from, 20, |_| true);
    SessionPage {
        from: older_than.map(str::to_owned),
        rows: paged
            .indices
            .iter()
            .map(|&i| NoteSessionRow { id: all[i].0.as_str().into(), title: all[i].1.clone(), detail: all[i].2.clone(), active: false })
            .collect(),
        older: paged.older.map(|id| id.as_str().to_owned()),
    }
}

pub fn sample_lists() -> voice_core::lists::Lists {
    let mut lists = voice_core::lists::Lists::default();
    let items = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    lists.add_items("Groceries", &items(&["Oat milk", "Eggs", "Sourdough bread", "Coffee beans (the dark roast from the market, not the supermarket one)", "Tomatoes"])).unwrap();
    lists.set_done("groceries", "eggs", true).unwrap();
    lists.set_done("groceries", "tomatoes", true).unwrap();
    let due = |text: &str, due: &str| NewItem::new(text, LocalDate::parse(due));
    lists
        .add_entries(
            "To-do",
            &[due("Call Jessie about the launch", "2026-10-27"), due("Send the deck to Sam", "2026-10-30"), due("Book the dentist", "")],
        )
        .unwrap();
    // The final notes' to-dos (but the one taken off), and an earlier session's.
    let shown = final_notes();
    let mut noted: Vec<NewItem> = shown
        .notes
        .todo_items()
        .into_iter()
        .enumerate()
        .filter(|(_, (_, a))| a.tracking == Tracking::Listed)
        .map(|(todo, (topic, a))| NewItem {
            text: a.text.clone(),
            due: a.due,
            from: Some(FromNotes { session: FINAL_ID.into(), todo, title: shown.title.clone(), date: LocalDate::parse("2026-10-29"), topic: topic.map(str::to_owned), owner: a.owner.clone() }),
        })
        .collect();
    let earlier = |todo: usize, text: &str, topic: &str, owner: Option<&str>| NewItem {
        text: text.into(),
        due: None,
        from: Some(FromNotes { session: "20261027-091500".into(), todo, title: "Weekly sync".into(), date: LocalDate::parse("2026-10-27"), topic: Some(topic.into()), owner: owner.map(str::to_owned) }),
    };
    noted.push(earlier(0, "Renew the signing certificate", "Release", Some("Sam")));
    noted.push(earlier(1, "Order the demo phones", "Hardware", None));
    lists.add_entries("To-do", &noted).unwrap();
    lists.add_items("Packing", &items(&["Passport", "Chargers"])).unwrap();
    lists.set_done("packing", "passport", true).unwrap();
    lists.set_done("packing", "chargers", true).unwrap();
    lists
}

pub fn sample_live() -> Vec<w7c_ui::LiveRow> {
    vec![
        w7c_ui::LiveRow {
            id: "todays-calendar".into(),
            name: "Today's calendar".into(),
            detail: "Every 15 min · the first page · last run ok in 820 ms".into(),
            enabled: true,
            failing: false,
            place: voice_core::live::Place::FirstPage,
        },
        w7c_ui::LiveRow {
            id: "recipe-of-the-hour".into(),
            name: "Recipe of the hour".into(),
            detail: "Every 60 min · a card · failed: the site is busy (429)".into(),
            enabled: true,
            failing: true,
            place: voice_core::live::Place::Card,
        },
        w7c_ui::LiveRow {
            id: "hn-top".into(),
            name: "Top of Hacker News".into(),
            detail: "Every 30 min · a page · paused".into(),
            enabled: false,
            failing: false,
            place: voice_core::live::Place::Page,
        },
    ]
}

pub const SAVED_VIEW: &str = r#"{"title":"Kitchen plan","cards":[
    {"title":"Budget","span":2,"widgets":[{"type":"stat","label":"Spent so far","value":"$8,400","detail":"of $12,000"},
        {"type":"progress","label":"Budget used","value":0.7}]},
    {"title":"Next steps","span":2,"widgets":[{"type":"list","items":["Pick the worktop","Book the electrician","Order the tiles"]}]}]}"#;

pub fn sample_views() -> Vec<voice_core::views::ViewRow> {
    use voice_core::reminders::LocalDateTime;
    use voice_core::views::{ViewName, ViewRow};
    [(9, "Kitchen plan", 28, 2), (7, "Flights to Lisbon", 26, 4), (3, "Sourdough timings", 12, 1)]
        .into_iter()
        .map(|(id, name, day, cards)| ViewRow {
            id,
            name: ViewName::new(name).expect("a valid name"),
            saved: LocalDateTime::new(2026, 10, day, 9, 30),
            cards,
        })
        .collect()
}

pub fn sample_reminders() -> Vec<ReminderRow> {
    vec![
        ReminderRow { id: 1, label: "Call Jessie".into(), when: "Monday, November 2 at 9:00".into() },
        ReminderRow { id: 2, label: "Standup".into(), when: "Monday, November 2 at 9:30, every weekday".into() },
        ReminderRow { id: 3, label: "Take out the bins".into(), when: "Thursday, November 5 at 19:00, every week".into() },
    ]
}

