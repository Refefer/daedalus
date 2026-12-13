//! A stand-in for the device: prints what the UI asks for, and plays a scripted conversation
//! when the microphone button is pressed.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use voice_core::scene::{Scene, Widget};
use voice_core::settings::{Percent, Settings};
use w7c_ui::slint::{Timer, TimerMode};
use w7c_ui::{
    App, AssistantState, Backend, CaptureKind, CaptureStatus, Change, Dictation, ListAction, LocalTime, ScreenPower, SetupStatus, Speaker, Talk,
    UiEvent, ViewAction, WidgetInput,
};

pub struct FakeBackend {
    /// Fixed time for reproducible screenshots; `None` reads the system clock.
    fixed_time: Option<LocalTime>,
    app: RefCell<Weak<App>>,
    script: RefCell<Vec<Timer>>,
}

impl FakeBackend {
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    pub fn live() -> Self {
        Self { fixed_time: None, app: RefCell::default(), script: RefCell::default() }
    }

    pub fn fixed(time: LocalTime) -> Self {
        Self { fixed_time: Some(time), app: RefCell::default(), script: RefCell::default() }
    }

    pub fn attach(&self, app: &Rc<App>) {
        *self.app.borrow_mut() = Rc::downgrade(app);
    }

    /// Sends `event` to the app after `delay`.
    fn later(&self, delay: Duration, event: impl FnOnce() -> UiEvent + 'static) {
        let app = self.app.borrow().clone();
        let mut event = Some(event);
        let timer = Timer::default();
        timer.start(TimerMode::SingleShot, delay, move || {
            if let (Some(app), Some(event)) = (app.upgrade(), event.take()) {
                app.handle(event());
            }
        });
        self.script.borrow_mut().push(timer);
    }
}

impl Backend for FakeBackend {
    fn local_time(&self) -> Option<LocalTime> {
        self.fixed_time.or_else(system_local_time)
    }

    fn preview_brightness(&self, brightness: Percent) {
        println!("brightness preview {}%", brightness.get());
    }

    fn settings_changed(&self, settings: &Settings, change: Change) {
        println!("setting changed: {change:?}; stored: {}", settings.to_json());
    }

    fn start_setup(&self) {
        println!("start Wi-Fi setup");
        self.later(Duration::ZERO, || {
            UiEvent::Setup(SetupStatus::Started {
                ssid: "W7C-59EC".into(),
                password: "k7m-p2x-9qr".into(),
                url: "http://192.168.4.1/".into(),
                closes_in_s: 600,
            })
        });
    }

    fn start_capture(&self, kind: CaptureKind) {
        println!("start {kind:?}");
        self.later(Duration::ZERO, move || UiEvent::Capture(Some(CaptureStatus { kind, elapsed_s: 0 })));
    }

    fn list_notes(&self, older_than: Option<String>) {
        println!("list notes older than {older_than:?}");
        self.later(Duration::ZERO, move || UiEvent::NoteSessions(crate::states::sample_sessions(older_than.as_deref())));
    }

    fn open_notes(&self, id: &str) {
        println!("open notes {id}");
        self.later(Duration::ZERO, || UiEvent::Notes(Box::new(crate::states::sample_notes())));
    }

    fn stop_capture(&self) {
        println!("stop recording");
        self.later(Duration::ZERO, || UiEvent::Capture(None));
    }

    fn dismiss_timers(&self) {
        println!("dismiss timers");
    }

    fn notes_action(&self, action: w7c_ui::NotesAction) {
        println!("notes: {action:?}");
        if let w7c_ui::NotesAction::Context { id, noted } = action {
            self.later(Duration::ZERO, move || UiEvent::NoteContext(Box::new(crate::states::sample_context(&id, noted))));
        }
    }

    fn refresh_lists(&self) {
        self.later(Duration::ZERO, || UiEvent::Lists(Box::new(crate::states::sample_lists())));
        self.later(Duration::ZERO, || UiEvent::Reminders(crate::states::sample_reminders()));
        self.later(Duration::ZERO, || UiEvent::LivePrograms(crate::states::sample_live()));
    }

    fn list_action(&self, action: ListAction) {
        println!("list action {action:?}");
    }

    fn dictate(&self, dictation: Dictation) {
        println!("dictate {dictation:?}");
    }

    fn live_action(&self, action: w7c_ui::LiveAction) {
        println!("live action: {action:?}");
    }

    fn scene_dismissed(&self) {
        println!("scene dismissed");
    }

    fn view_action(&self, action: ViewAction) {
        println!("view action: {action:?}");
        match action {
            ViewAction::Save(scene) => {
                let name = voice_core::views::name_from(&scene).map_or_else(|| "Saved view".to_owned(), |name| name.to_string());
                self.later(Duration::from_millis(300), move || UiEvent::ViewSaved { id: 9, name, scene });
            }
            ViewAction::Open(id) => self.later(Duration::ZERO, move || UiEvent::SavedView {
                id,
                scene: Box::new(Scene::parse(crate::states::SAVED_VIEW).expect("valid scene")),
            }),
            ViewAction::Rename { .. } => {}
            ViewAction::Delete(id) => {
                self.later(Duration::ZERO, move || UiEvent::ViewDeleted { id });
                self.later(Duration::ZERO, move || {
                    UiEvent::Views(crate::states::sample_views().into_iter().filter(|view| view.id != id).collect())
                });
            }
        }
    }

    fn answer(&self, id: u32, ok: bool) {
        println!("question {id} answered: {ok}");
    }

    fn front_changed(&self, front: w7c_ui::Front) {
        println!("in front: {front:?}");
    }

    fn cancel_reminder(&self, id: u32) {
        println!("cancel reminder {id}");
    }

    fn new_web_token(&self) {
        println!("new web access code");
    }

    fn new_mcp_token(&self) {
        println!("new MCP access code");
    }

    fn cancel_setup(&self) {
        println!("cancel Wi-Fi setup");
        self.later(Duration::ZERO, || UiEvent::Setup(SetupStatus::Closed));
    }

    fn talk(&self, talk: Talk) {
        println!("talk: {talk:?}");
        self.script.borrow_mut().clear();
        if talk == Talk::Hold {
            // Listening until let go; the demo answer plays on release.
            self.later(Duration::ZERO, || UiEvent::Assistant(AssistantState::Listening));
            self.later(Duration::ZERO, || UiEvent::Line { speaker: Speaker::Notice, text: "Listening… let go to send".into() });
            return;
        }
        let ms = Duration::from_millis;
        self.later(ms(0), || UiEvent::Assistant(AssistantState::Listening));
        for (i, level) in [0.2, 0.7, 0.9, 0.5, 0.8, 0.3, 0.1].into_iter().enumerate() {
            self.later(ms(150 + 250 * i as u64), move || UiEvent::MicLevel(level));
        }
        self.later(ms(2000), || UiEvent::Assistant(AssistantState::Thinking));
        self.later(ms(2000), || UiEvent::Said {
            speaker: Speaker::User,
            text: "Put a five minute tea timer on the screen.".into(),
        });
        self.later(ms(3000), || {
            let scene = Scene::parse(
                r#"{"title":"Tea","cards":[{"span":2,"widgets":[{"type":"countdown","label":"Tea","seconds":300}]},
                    {"span":2,"widgets":[{"type":"icon","name":"timer","label":"Green tea, 80 °C"},
                    {"type":"button","label":"Cancel timer","action":{"say":"cancel the tea timer"}}]}]}"#,
            )
            .expect("valid scene");
            UiEvent::Scene(Box::new(scene))
        });
        self.later(ms(3000), || UiEvent::Assistant(AssistantState::Speaking));
        self.later(ms(3000), || UiEvent::Said {
            speaker: Speaker::Assistant,
            text: "Done — a five-minute tea timer is running.".into(),
        });
        self.later(ms(5500), || UiEvent::Said {
            speaker: Speaker::Assistant,
            text: "I'll chime when it's ready.".into(),
        });
        self.later(ms(7500), || UiEvent::Assistant(AssistantState::Idle));
    }

    fn interrupt(&self) {
        println!("interrupt");
        self.script.borrow_mut().clear();
        self.later(Duration::ZERO, || UiEvent::Assistant(AssistantState::Idle));
    }

    fn screen_power(&self, power: ScreenPower) {
        println!("screen {power:?}");
    }

    fn settings_applied(&self, settings: &Settings) {
        println!("settings applied: brightness {}%", settings.display.brightness.get());
    }

    fn widget_input(&self, widget: &Widget, input: WidgetInput) {
        println!("widget {:?}: {input:?}", widget.id().map(|id| id.as_str()));
    }
}

/// The system's local time, through libc (as on the device).
fn system_local_time() -> Option<LocalTime> {
    // SAFETY: `time` and `localtime_r` only write the provided out-parameters.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        Some(LocalTime {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u8,
            day: tm.tm_mday as u8,
            weekday: tm.tm_wday as u8,
            hour: tm.tm_hour as u8,
            minute: tm.tm_min as u8,
        })
    }
}
