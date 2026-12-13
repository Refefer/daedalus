//! What the UI asks of the device.

use std::cell::{Cell, RefCell};

use voice_core::scene::{Action, Used, Widget};
use voice_core::settings::{Percent, Settings};
use voice_core::capture::SessionKind;
use voice_core::web::RecordingId;
use esp_idf_svc::hal::cpu::Core;
use w7c_ui::{
    Backend, CaptureKind, Change, Dictation, Front, ListAction, LocalTime, NotesAction, ScreenPower, Speaker, Talk, UiEvent, UiHandle, ViewAction, WidgetInput,
};

use crate::agent::{self, Request};
use crate::audio::Audio;
use crate::board::expander::Expander;

pub struct FirmwareBackend {
    expander: RefCell<Expander>,
    audio: Option<Audio>,
    /// The saved brightness, restored when the screen wakes.
    brightness: Cell<Percent>,
    /// What `settings_applied` last applied, to act only on changes.
    volume: Cell<Percent>,
    tz: RefCell<String>,
}

impl FirmwareBackend {
    pub fn new(expander: Expander, audio: Option<Audio>, settings: &Settings) -> Self {
        let backend = Self {
            expander: RefCell::new(expander),
            audio,
            brightness: Cell::new(settings.display.brightness),
            volume: Cell::new(settings.audio.volume),
            tz: RefCell::new(settings.time.tz.as_str().to_owned()),
        };
        backend.set_backlight(settings.display.brightness);
        backend
    }

    fn set_backlight(&self, brightness: Percent) {
        if let Err(e) = self.expander.borrow().set_backlight(brightness.get()) {
            log::warn!("setting the backlight: {e:#}");
        }
    }
}

impl Backend for FirmwareBackend {
    fn local_time(&self) -> Option<LocalTime> {
        crate::clock::local_time()
    }

    fn preview_brightness(&self, brightness: Percent) {
        self.set_backlight(brightness);
    }

    fn settings_changed(&self, settings: &Settings, change: Change) {
        log::info!("setting changed: {change:?}");
        match change {
            Change::Brightness => {
                self.brightness.set(settings.display.brightness);
                self.set_backlight(settings.display.brightness);
            }
            Change::Volume => {
                self.volume.set(settings.audio.volume);
                if let Some(audio) = &self.audio {
                    audio.set_volume(settings.audio.volume);
                }
            }
            Change::TimeZone => {
                *self.tz.borrow_mut() = settings.time.tz.as_str().to_owned();
                crate::clock::set_time_zone(&settings.time.tz);
            }
            Change::Theme
            | Change::SleepAfter
            | Change::TurnPages
            | Change::NightMode
            | Change::NightScreen
            | Change::WakeWord
            | Change::AfterAnswer
            | Change::HourFormat
            | Change::ForgetNetwork(_)
            | Change::WebEnabled
            | Change::WebMcp => {}
        }
        // Apply just this change to the shared settings: another thread (Wi-Fi setup) may have
        // changed something else since the UI's copy was made.
        crate::settings::update(|stored| match &change {
            Change::Brightness => stored.display.brightness = settings.display.brightness,
            Change::Volume => stored.audio.volume = settings.audio.volume,
            Change::Theme => stored.display.theme = settings.display.theme,
            Change::SleepAfter => stored.display.sleep_after = settings.display.sleep_after,
            Change::TurnPages => stored.display.turn_pages = settings.display.turn_pages,
            Change::NightMode => stored.display.night.enabled = settings.display.night.enabled,
            Change::NightScreen => stored.display.night.screen = settings.display.night.screen,
            Change::WakeWord => stored.assistant.wake_word = settings.assistant.wake_word,
            Change::AfterAnswer => stored.assistant.after_answer = settings.assistant.after_answer,
            Change::TimeZone => stored.time.tz = settings.time.tz.clone(),
            Change::HourFormat => stored.time.clock_24h = settings.time.clock_24h,
            Change::ForgetNetwork(ssid) => {
                stored.wifi.remove(ssid);
            }
            Change::WebEnabled => stored.web.enabled = settings.web.enabled,
            Change::WebMcp => stored.web.mcp = settings.web.mcp,
        });
        match change {
            Change::ForgetNetwork(_) => crate::net::networks_changed(),
            Change::WebEnabled => crate::net::web_changed(),
            Change::WebMcp => crate::web::report(),
            _ => {}
        }
    }

    fn start_setup(&self) {
        crate::net::start_setup();
    }

    fn start_capture(&self, kind: CaptureKind) {
        let kind = match kind {
            CaptureKind::Recording => SessionKind::Recording,
            CaptureKind::Notes => SessionKind::Notes,
        };
        if let Err(e) = crate::capture::start(kind, None, true) {
            log::warn!("starting {} from the screen: {e:#}", crate::capture::describe_kind(kind));
            UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("Can't start: {e}.") });
        }
    }

    fn list_notes(&self, older_than: Option<String>) {
        // A page of sessions read from the card: off the UI thread, so the screen never waits.
        let spawned = crate::task::spawn(c"notes-list", Core::Core1, 3, crate::task::Stack::Psram(12 * 1024), move || {
            crate::alloc::prefer_psram();
            UiHandle.send(UiEvent::NoteSessions(crate::capture::notes::sessions(older_than.as_deref())));
            // SAFETY: plain query of the running task, which is about to end.
            crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
        });
        if let Err(e) = spawned {
            log::warn!("listing notes: {e:#}");
        }
    }

    fn open_notes(&self, id: &str) {
        match crate::capture::notes::load(id) {
            Some(shown) => UiHandle.send(UiEvent::Notes(Box::new(shown))),
            None => UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: "Those notes can't be read.".into() }),
        }
    }

    fn stop_capture(&self) {
        crate::capture::request_stop();
    }

    fn dismiss_timers(&self) {
        crate::timers::dismiss();
    }

    fn notes_action(&self, action: NotesAction) {
        // Reading and saving notes and the lists, deleting from the card: off the UI thread's
        // small stack.
        let spawned = crate::task::spawn(c"notes-act", Core::Core1, 3, crate::task::Stack::Psram(16 * 1024), move || {
            crate::alloc::prefer_psram();
            let line = match action {
                // The tick on the notes screen says it; only a failure needs words.
                NotesAction::Track { id, todo, on } => {
                    crate::capture::notes::track(&id, todo, on).err().map(|e| format!("Couldn't change your To-do list: {e}."))
                }
                NotesAction::Context { id, noted } => {
                    UiHandle.send(UiEvent::NoteContext(Box::new(crate::capture::notes::context(&id, noted))));
                    None
                }
                NotesAction::Delete { id, page } => {
                    let deleted = RecordingId::parse(&id).ok_or_else(|| anyhow::anyhow!("no such notes")).and_then(|id| crate::capture::delete(&id));
                    // The page again, without it (or with it, if it couldn't go).
                    UiHandle.send(UiEvent::NoteSessions(crate::capture::notes::sessions(page.as_deref())));
                    match deleted {
                        Ok(()) => Some("Deleted those notes, with their audio and transcript.".to_owned()),
                        Err(e) => Some(format!("Couldn't delete those notes: {e:#}.")),
                    }
                }
            };
            if let Some(line) = line {
                UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line });
            }
            // SAFETY: plain query of the running task, which is about to end.
            crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
        });
        if let Err(e) = spawned {
            log::warn!("notes action: {e:#}");
        }
    }

    fn refresh_lists(&self) {
        crate::views::refresh();
        crate::lists::refresh();
        crate::reminders::refresh();
        crate::live::refresh();
    }

    fn list_action(&self, action: ListAction) {
        let result = crate::lists::change(|lists| {
            let at = |list: &str| lists.find(list);
            let gone = || "that item is no longer there".to_owned();
            match &action {
                ListAction::Toggle { list, id, done } => {
                    let i = at(list)?;
                    lists.set_done_at(i, *id, *done).then_some(()).ok_or_else(gone)
                }
                ListAction::Remove { list, id } => {
                    let i = at(list)?;
                    lists.remove_at(i, *id).then_some(()).ok_or_else(gone)
                }
                ListAction::Edit { list, id, text } => {
                    let i = at(list)?;
                    lists.edit_at(i, *id, text).then_some(()).ok_or_else(gone)
                }
                ListAction::Add { list, text } => lists.add_items(list, std::slice::from_ref(text)).map(|_| ()),
                ListAction::NewList { name } => lists.create(name).map(|_| ()),
            }
        });
        if let Err(e) = result {
            log::warn!("list action {action:?}: {e}");
            UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("Couldn't change the list: {e}.") });
        }
    }

    fn dictate(&self, dictation: Dictation) {
        agent::send(Request::Dictate(dictation));
    }

    fn live_action(&self, action: w7c_ui::LiveAction) {
        use w7c_ui::LiveAction;
        let result = match &action {
            LiveAction::Run(id) => crate::live::run_now(id),
            LiveAction::Pause(id) => crate::live::set_enabled(id, false),
            LiveAction::Resume(id) => crate::live::set_enabled(id, true),
            LiveAction::Delete(id) => crate::live::delete(id),
            LiveAction::Place(id, place) => crate::live::place(id, *place).map(|(name, _)| name),
            LiveAction::Move(id, toward) => crate::live::move_one(id, *toward),
        };
        match result {
            Ok(name) => log::info!("live {name}: {action:?} on the screen"),
            Err(e) => log::warn!("live {action:?}: {e:#}"),
        }
    }

    fn cancel_reminder(&self, id: u32) {
        crate::reminders::cancel_id(id);
    }

    fn new_web_token(&self) {
        crate::web::new_token();
    }

    fn new_mcp_token(&self) {
        crate::web::new_mcp_token();
    }

    fn cancel_setup(&self) {
        crate::net::cancel_setup();
    }

    fn talk(&self, talk: Talk) {
        agent::send(Request::Talk(talk));
    }

    fn interrupt(&self) {
        agent::send(Request::Stop);
    }

    fn answer(&self, id: u32, ok: bool) {
        crate::confirm::answer(id, ok);
    }

    fn front_changed(&self, front: Front) {
        // Not every page the home screen turns to.
        if !matches!((super::front(), front), (Front::Home { .. }, Front::Home { .. })) {
            log::info!("in front: {front:?}");
        }
        super::set_front(front);
    }

    fn view_action(&self, action: ViewAction) {
        // Reading and writing the card: off the UI thread's small stack.
        let spawned = crate::task::spawn(c"view-act", Core::Core1, 3, crate::task::Stack::Psram(16 * 1024), move || {
            crate::alloc::prefer_psram();
            let line = match action {
                ViewAction::Save(scene) => {
                    // Says so itself, for the bookmark to go back.
                    crate::views::save_shown(*scene);
                    None
                }
                ViewAction::Open(id) => match crate::views::open(id) {
                    Ok(view) => {
                        agent::send(Request::ViewOpened { id, scene: Box::new(view.scene) });
                        None
                    }
                    Err(e) => Some(format!("Couldn't open that view: {e}.")),
                },
                ViewAction::Rename { id, name } => crate::views::rename(id, &name).err().map(|e| format!("Couldn't rename that view: {e}.")),
                ViewAction::Delete(id) => match crate::views::delete(id) {
                    Ok(name) => {
                        agent::send(Request::ViewDeleted(id));
                        Some(format!("Deleted the saved view \"{name}\"."))
                    }
                    Err(e) => Some(format!("Couldn't delete that view: {e}.")),
                },
            };
            if let Some(text) = line {
                UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text });
            }
            // SAFETY: plain query of the running task, which is about to end.
            crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
        });
        if let Err(e) = spawned {
            log::warn!("view action: {e:#}");
        }
    }

    fn scene_dismissed(&self) {
        // A test round on screen counts as declined.
        crate::live::dismiss_preview();
        agent::send(Request::SceneDismissed);
    }

    fn screen_power(&self, power: ScreenPower) {
        log::info!("screen {power:?}");
        // PWM 0 leaves the panel faintly lit (dimmed, still readable); off also switches the
        // backlight itself.
        let enabled = power != ScreenPower::Off;
        if enabled && let Err(e) = self.expander.borrow_mut().set_backlight_enabled(true) {
            log::warn!("switching the backlight on: {e:#}");
        }
        self.set_backlight(if power == ScreenPower::On { self.brightness.get() } else { Percent::saturating(0) });
        if !enabled && let Err(e) = self.expander.borrow_mut().set_backlight_enabled(false) {
            log::warn!("switching the backlight off: {e:#}");
        }
        if power == ScreenPower::On {
            crate::live::woke();
        }
    }

    /// Applies settings changed elsewhere (agent tools, the web page).
    fn settings_applied(&self, settings: &Settings) {
        if settings.display.brightness != self.brightness.get() {
            self.brightness.set(settings.display.brightness);
            self.set_backlight(settings.display.brightness);
        }
        if settings.audio.volume != self.volume.get() {
            self.volume.set(settings.audio.volume);
            if let Some(audio) = &self.audio {
                audio.set_volume(settings.audio.volume);
            }
        }
        if *self.tz.borrow() != settings.time.tz.as_str() {
            *self.tz.borrow_mut() = settings.time.tz.as_str().to_owned();
            crate::clock::set_time_zone(&settings.time.tz);
        }
    }

    fn widget_input(&self, widget: &Widget, input: WidgetInput) {
        log::info!("widget {:?}: {input:?}", widget.id().map(|id| id.as_str()));
        let how = match (widget, &input) {
            (_, WidgetInput::Pressed) => Used::Pressed,
            (_, WidgetInput::Toggled(on)) => Used::Toggled(*on),
            (_, WidgetInput::Slid(value)) => Used::Set(*value),
            (_, WidgetInput::ItemTapped { item }) => Used::Item(*item),
            // A list with an action hears of the tick through the tap that follows it.
            (Widget::List { action: Some(_), .. }, WidgetInput::ItemToggled { .. }) => return,
            (Widget::List { items, .. }, WidgetInput::ItemToggled { item, checked }) => {
                if let Some(entry) = items.get(*item) {
                    let what = if *checked { "checked" } else { "unchecked" };
                    agent::send(Request::Note(format!("The user {what} \"{}\".", entry.text())));
                }
                return;
            }
            (_, WidgetInput::ItemToggled { .. }) => return,
        };
        let (action, value) = widget.used(how).map_or((None, None), |(action, value)| (Some(action), value));
        match action {
            Some(Action::Say(say)) => agent::send(Request::Text(say.say.clone())),
            Some(Action::Tool(tool)) if crate::live::answer(tool, value.clone()) => {}
            Some(Action::Tool(tool)) => agent::send(Request::WidgetTool(tool.clone(), value)),
            // Only a live program's scene has these, and there they're bound to the program
            // (a tool action) before they reach the screen.
            Some(Action::Event(event)) => log::warn!("event {:?} outside a live program", event.event.as_str()),
            None => {}
        }
    }
}
