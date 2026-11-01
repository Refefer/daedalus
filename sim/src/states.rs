//! Named UI states for the simulator and its screenshots.

use std::rc::Rc;

use anyhow::{Result, bail};
use voice_core::notes::{Notes, Update};
use voice_core::scene::Scene;
use voice_core::settings::{Settings, Theme, WifiNetwork};
use w7c_ui::slint::{ComponentHandle, ModelRc, VecModel};
use w7c_ui::{
    App, AssistantState, BatteryLevel, Screen, SettingsModel, SetupStatus, Speaker, Status, TimerChip, UiEvent,
    CaptureKind, CaptureStatus, KeyboardModel, ListsModel, NoteSessionRow, NotesModel, NotesShown, ReminderRow, WebStatus,
    WifiStatus,
};

pub const SCREENSHOT_TIME: w7c_ui::LocalTime =
    w7c_ui::LocalTime { year: 2026, month: 10, day: 29, weekday: 4, hour: 14, minute: 32 };

pub const ALL: &[(&str, &str)] = &[
    ("home", "idle home screen (dark)"),
    ("home-light", "idle home screen (light theme)"),
    ("home-pinned", "a home scene the agent pinned: clock, weather, timers"),
    ("live-card", "a live program's card after the home screen's clock"),
    ("live-narrow", "a live home screen of four narrow cards: values shrink to fit"),
    ("listening", "after the wake word"),
    ("working", "thinking, with the tool that's running in the top bar"),
    ("speaking", "an answer with a scene"),
    ("transcript", "the transcript sheet, swiped up"),
    ("demo", "every widget kind"),
    ("demo-light", "every widget kind (light theme)"),
    ("widgets-charts", "charts: bars with labels and values, two named series, an area with a set range"),
    ("widgets-charts-light", "the charts in the light theme"),
    ("widgets-tables", "tables: columns with a header, striped; key/value; centred titles"),
    ("widgets-tiles", "a week of tiles and an agenda"),
    ("widgets-gauges", "gauges, chips, a divider and a stat with a trend line"),
    ("widgets-hex", "custom colours allowed (the same scene off shows tones)"),
    ("offline", "no network, low battery"),
    ("settings-display", "settings: display"),
    ("settings-time", "settings: time"),
    ("settings-wifi", "settings: Wi-Fi"),
    ("settings-assistant", "settings: assistant"),
    ("settings-web", "settings: web page, access code shown"),
    ("recording", "a recording running, a timer, and the stop dialog"),
    ("notes", "the note taker's live notes: the overview"),
    ("notes-topic", "the notes screen: one topic"),
    ("notes-all", "the notes screen: every saved session"),
    ("notes-menu", "the notes button's choice"),
    ("lists", "the lists screen: a list with items done and to do"),
    ("lists-reminders", "the lists screen: the reminders"),
    ("lists-live", "the lists screen: the live programs, one failing"),
    ("keyboard", "the on-screen keyboard, adding an item"),
    ("setup", "Wi-Fi setup hotspot"),
    ("setup-failed", "Wi-Fi setup after a wrong password"),
];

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

const WIDGETS_TABLES: &str = r#"{"title":"Tables","cards":[
  {"span":3,"title":"Forecast","title_align":"center","widgets":[{"type":"table","columns":[{"label":"Day"},{"label":"Sky"},{"label":"High"},{"label":"Low"},{"label":"Rain"}],
    "rows":[["Sunday","Overcast","62°","46°","1%"],["Monday","Overcast","65°","45°","3%"],["Tuesday","Fog","71°","46°","0%"],["Wednesday","Showers","75°","56°","60%"]],"striped":true}]},
  {"span":1,"title":"Sun","title_align":"end","widgets":[{"type":"table","rows":[["Rise","6:58"],["Set","5:12"],["Day","10h 14m"]]}]},
  {"span":4,"widgets":[{"type":"text","text":"Centred text, in the warn tone.","align":"center","color":"warn"}]}]}"#;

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

fn settings_section(app: &App, section: i32) {
    app.window().global::<SettingsModel>().set_section(section);
    app.window().set_screen(Screen::Settings);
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
        "widgets-tiles" => app.handle(UiEvent::Scene(scene(WIDGETS_TILES))),
        "widgets-gauges" => app.handle(UiEvent::Scene(scene(WIDGETS_GAUGES))),
        "widgets-hex" => {
            let mut s = settings();
            s.display.custom_colors = true;
            app.handle(UiEvent::Settings(Box::new(s)));
            app.handle(UiEvent::Scene(scene(WIDGETS_HEX)));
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
        "settings-time" => settings_section(app, 2),
        "settings-wifi" => settings_section(app, 3),
        "settings-assistant" => settings_section(app, 4),
        "recording" => {
            app.handle(UiEvent::Timers(vec![("Tea".into(), 185)]));
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 754 })));
            app.window().global::<Status>().set_capture_confirm(true);
        }
        "notes" => {
            app.handle(UiEvent::Capture(Some(CaptureStatus { kind: CaptureKind::Notes, elapsed_s: 754 })));
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
        }
        "notes-topic" => {
            app.handle(UiEvent::Notes(Box::new(sample_notes())));
            app.window().global::<NotesModel>().invoke_select(1);
        }
        "notes-all" => app.handle(UiEvent::NoteSessions(sample_sessions())),
        "lists" | "lists-reminders" | "lists-live" | "keyboard" => {
            app.handle(UiEvent::Lists(Box::new(sample_lists())));
            app.handle(UiEvent::Reminders(sample_reminders()));
            app.handle(UiEvent::LivePrograms(sample_live()));
            app.window().global::<Status>().invoke_show_lists();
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
        "settings-web" => {
            app.handle(UiEvent::Web(WebStatus::Serving {
                url: "https://w7c-59ec.local".into(),
                ip_url: "https://192.168.1.57".into(),
                token: "K7MP-2X9Q-RABC-DEFG-HJKL".into(),
                fingerprint: "3F:A2:9C:01:5E:77:D4:B8:00:11:22:33".into(),
            }));
            settings_section(app, 5);
            app.window().global::<SettingsModel>().set_web_revealed(true);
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
    notes.merge(update(r#"{"summary": "Planning the app launch. The payment bug is fixed, but older phones need another week of testing, so the launch moves from November 12th to the 19th. Marketing needs final screenshots; a press release is undecided.",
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
        live: true,
        notes,
    }
}

fn sample_sessions() -> Vec<NoteSessionRow> {
    [
        ("20261030-124225", "Launch planning", "Today 12:42 · 12 min"),
        ("20261029-160010", "Kitchen remodel", "Yesterday 16:00 · 48 min"),
        ("20261027-091500", "Weekly sync", "Mon 27 Oct 09:15 · 31 min"),
    ]
    .into_iter()
    .map(|(id, title, detail)| NoteSessionRow { id: id.into(), title: title.into(), detail: detail.into() })
    .collect()
}

pub fn sample_lists() -> voice_core::lists::Lists {
    let mut lists = voice_core::lists::Lists::default();
    let items = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    lists.add_items("Groceries", &items(&["Oat milk", "Eggs", "Sourdough bread", "Coffee beans (the dark roast from the market, not the supermarket one)", "Tomatoes"])).unwrap();
    lists.set_done("groceries", "eggs", true).unwrap();
    lists.set_done("groceries", "tomatoes", true).unwrap();
    lists.add_items("To-do", &items(&["Call Jessie about the launch", "Send the deck to Sam", "Book the dentist"])).unwrap();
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
            detail: "Every 15 min · a card · last run ok in 820 ms".into(),
            enabled: true,
            failing: false,
        },
        w7c_ui::LiveRow {
            id: "recipe-of-the-hour".into(),
            name: "Recipe of the hour".into(),
            detail: "Every 60 min · the home screen · failed: the site is busy (429)".into(),
            enabled: true,
            failing: true,
        },
        w7c_ui::LiveRow {
            id: "hn-top".into(),
            name: "Top of Hacker News".into(),
            detail: "Every 30 min · a card · paused".into(),
            enabled: false,
            failing: false,
        },
    ]
}

pub fn sample_reminders() -> Vec<ReminderRow> {
    vec![
        ReminderRow { id: 1, label: "Call Jessie".into(), when: "Monday, November 2 at 9:00".into() },
        ReminderRow { id: 2, label: "Standup".into(), when: "Monday, November 2 at 9:30, every weekday".into() },
        ReminderRow { id: 3, label: "Take out the bins".into(), when: "Thursday, November 5 at 19:00, every week".into() },
    ]
}
