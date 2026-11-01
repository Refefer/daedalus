//! The UI controller: owns the window, turns [`UiEvent`]s and settings into Slint state, and
//! hands user actions to the [`Backend`].

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use voice_core::display_text::sanitize;
use voice_core::live::Placement;
use voice_core::scene::{Keep, Scene, Widget};
use voice_core::settings::{Percent, SleepAfter, Settings, Ssid, TIME_ZONES, Theme as ThemeChoice, TzString};

use crate::events::{CaptureKind, Dictation, ListAction, LiveAction, LiveRow, NotesShown, ReminderRow, SetupStatus, UiEvent, WebStatus, WifiStatus};
use crate::lists_view::Section;
use crate::lists_view;
use crate::notes_view;
use crate::scene_view::{self, Shown};
use crate::{
    AppWindow, AssistantState, CanvasActions, Clock, ItemData, KeyboardModel, ListsModel, NetworkRow, NotesModel, Screen, SettingsModel, Setup, Speaker,
    Status, Theme, TimerChip, TranscriptEntry,
};

/// Wall-clock time in the configured zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    /// 1–12.
    pub month: u8,
    pub day: u8,
    /// 0 = Sunday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
}

/// A setting the user changed on the device. The new value is in the settings passed along.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Brightness,
    Volume,
    Theme,
    SleepAfter,
    TimeZone,
    HourFormat,
    ForgetNetwork(Ssid),
    WebEnabled,
    NightMode,
}

/// The backlight: on, dimmed when idle (the pinned home scene stays readable), or off (the
/// agent's `screen_off`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenPower {
    On,
    Dim,
    Off,
}

/// What happened to a widget the agent put on screen.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetInput {
    Pressed,
    Toggled(bool),
    Slid(f32),
    ItemToggled { item: usize, checked: bool },
}

/// The device side of the UI. Called on the UI thread; implementations hand slow work to their
/// own threads.
pub trait Backend {
    /// Local time, or `None` until the clock has been set.
    fn local_time(&self) -> Option<LocalTime>;
    /// Brightness while a slider is being dragged (not saved).
    fn preview_brightness(&self, brightness: Percent);
    /// Applies a changed setting to the hardware and stores the settings.
    fn settings_changed(&self, settings: &Settings, change: Change);
    fn start_setup(&self);
    fn cancel_setup(&self);
    /// Replaces the web page's access code (signing out every browser).
    fn new_web_token(&self);
    /// Starts a recording or note taking (the top bar's notes button).
    fn start_capture(&self, kind: CaptureKind);
    /// Lists the sessions with notes on the card (answered with `UiEvent::NoteSessions`).
    fn list_notes(&self);
    /// Opens a session's notes from the card (answered with `UiEvent::Notes`).
    fn open_notes(&self, id: &str);
    /// Stops the recording or note taking (the top bar's chip).
    fn stop_capture(&self);
    /// Sends the lists and reminders (`UiEvent::Lists`, `UiEvent::Reminders`): the lists screen
    /// opened.
    fn refresh_lists(&self);
    fn list_action(&self, action: ListAction);
    /// Listens for one phrase and adds it as an item or a list.
    fn dictate(&self, dictation: Dictation);
    fn cancel_reminder(&self, id: u32);
    /// Runs, pauses, resumes or deletes a live program (the lists screen's Live programs).
    fn live_action(&self, action: LiveAction);
    /// The user tapped Home over the assistant's scene: it's gone.
    fn scene_dismissed(&self);
    /// The microphone button: start listening.
    fn talk(&self);
    /// Stop speaking or listening.
    fn interrupt(&self);
    /// Turns the backlight on or off (screen sleep).
    fn screen_power(&self, power: ScreenPower);
    /// Settings changed elsewhere (the agent, Wi-Fi setup): apply what affects the hardware.
    fn settings_applied(&self, settings: &Settings);
    fn widget_input(&self, widget: &Widget, input: WidgetInput);
}

/// Most transcript entries kept for display (the agent keeps its own history).
const TRANSCRIPT_MAX: usize = 50;

/// The hint on the conversation line when nothing has been said.
const IDLE_HINT: &str = "Say \"Computer\" or tap the microphone";

pub struct App {
    window: AppWindow,
    backend: Rc<dyn Backend>,
    settings: RefCell<Settings>,
    home: RefCell<Scene>,
    /// A scene shown over the home scene.
    overlay: RefCell<Option<Scene>>,
    /// Live programs' scenes, by program id, in the order they arrived.
    live: RefCell<Vec<(String, Placement, Scene)>>,
    /// What the canvas shows: the agent's scene, a live program's home, or home with live cards.
    canvas: RefCell<Scene>,
    /// The notes on the notes screen, and whether the screen is open.
    notes: RefCell<Option<NotesShown>>,
    notes_open: Cell<bool>,
    lists: RefCell<voice_core::lists::Lists>,
    reminders: RefCell<Vec<ReminderRow>>,
    live_rows: RefCell<Vec<LiveRow>>,
    /// The lists screen is open, and the section it shows.
    lists_open: Cell<bool>,
    lists_section: RefCell<Section>,
    /// Lists arrived from the card at least once.
    lists_loaded: Cell<bool>,
    /// The section shown: `None` for the overview, else a topic's title (kept as notes grow).
    notes_section: RefCell<Option<String>>,
    shown: RefCell<Vec<Shown>>,
    transcript: Rc<VecModel<TranscriptEntry>>,
    wifi: RefCell<WifiStatus>,
    time_synced: Cell<bool>,
    started: Instant,
    /// The minute last shown on the clock (with the hour format), to skip redundant updates.
    shown_minute: Cell<Option<(LocalTime, bool)>>,
    last_activity: Cell<Instant>,
    asleep: Cell<bool>,
    /// The backlight now: on, dimmed, or off (night mode, or the agent's `screen_off`).
    power: Cell<ScreenPower>,
    /// The agent turned the screen off: it stays off until touched, night or not.
    off_by_agent: Cell<bool>,
    ticker: slint::Timer,
    /// Bumped whenever the controller changes what the canvas shows (see [`CanvasView`]).
    canvas_generation: Cell<u32>,
    /// The (dark theme, custom colours) the scene was last drawn with.
    drawn_style: Cell<Option<(bool, bool)>>,
}

/// Where the canvas is on the screen and how far its content is scrolled: a platform that
/// scrolls by copying lines of the previous frame needs both (see [`App::canvas_view`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasView {
    /// The canvas's first line on the screen, and its height in lines.
    pub top: usize,
    pub height: usize,
    /// How far the content is scrolled, in pixels (fractional while a fling slows down).
    pub scroll: f32,
    /// Changes whenever the controller changes what the canvas shows (a scene, the clock), so
    /// lines are never copied across such a change.
    pub generation: u32,
}

thread_local! {
    static APP: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

/// Runs `f` with the UI thread's app, if there is one.
pub(crate) fn with_app(f: impl FnOnce(&App)) {
    if let Some(app) = APP.with(|a| a.borrow().upgrade()) {
        f(&app);
    }
}

impl App {
    /// Creates the window (not yet shown) on the current thread, which becomes the UI thread.
    pub fn new(backend: Rc<dyn Backend>, settings: Settings, home: Scene) -> Result<Rc<App>, slint::PlatformError> {
        let window = AppWindow::new()?;
        let transcript = Rc::new(VecModel::default());
        window.set_transcript(ModelRc::from(transcript.clone()));
        let app = Rc::new(App {
            window,
            backend,
            settings: RefCell::new(settings),
            home: RefCell::new(home),
            overlay: RefCell::new(None),
            live: RefCell::new(Vec::new()),
            canvas: RefCell::new(Scene::default_home()),
            notes: RefCell::new(None),
            notes_open: Cell::new(false),
            lists: RefCell::default(),
            reminders: RefCell::default(),
            live_rows: RefCell::default(),
            lists_open: Cell::new(false),
            lists_section: RefCell::new(Section::First),
            lists_loaded: Cell::new(false),
            notes_section: RefCell::new(None),
            shown: RefCell::new(Vec::new()),
            transcript,
            wifi: RefCell::new(WifiStatus::Off),
            time_synced: Cell::new(false),
            started: Instant::now(),
            shown_minute: Cell::new(None),
            last_activity: Cell::new(Instant::now()),
            asleep: Cell::new(false),
            power: Cell::new(ScreenPower::On),
            off_by_agent: Cell::new(false),
            ticker: slint::Timer::default(),
            canvas_generation: Cell::new(0),
            drawn_style: Cell::new(None),
        });
        APP.with(|a| *a.borrow_mut() = Rc::downgrade(&app));
        app.connect();
        app.apply_settings();
        app.render_scene();
        app.set_line(Speaker::Notice, IDLE_HINT);
        app.tick();
        let weak = Rc::downgrade(&app);
        app.ticker.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(app) = weak.upgrade() {
                app.tick();
            }
        });
        Ok(app)
    }

    pub fn window(&self) -> &AppWindow {
        &self.window
    }

    /// Call when a touch starts, before dispatching it. Returns `false` if the touch only woke
    /// the screen and should not reach the UI.
    pub fn touch(&self) -> bool {
        self.last_activity.set(Instant::now());
        if self.asleep.get() {
            self.wake();
            return false;
        }
        true
    }

    pub fn is_asleep(&self) -> bool {
        self.asleep.get()
    }

    pub fn handle(&self, event: UiEvent) {
        let status = self.window.global::<Status>();
        match event {
            UiEvent::Working(what) => {
                status.set_working(what.map(|w| sanitize(&w, false).as_ref().into()).unwrap_or_default());
            }
            UiEvent::Assistant(state) => {
                status.set_assistant(state);
                if state != AssistantState::Thinking {
                    status.set_working(SharedString::default());
                }
                if state != AssistantState::Idle {
                    self.last_activity.set(Instant::now());
                    self.wake();
                }
                if state == AssistantState::Listening {
                    self.set_line(Speaker::Notice, "Listening…");
                } else if state == AssistantState::Idle && status.get_line_speaker() == Speaker::Notice {
                    self.set_line(Speaker::Notice, IDLE_HINT);
                }
            }
            UiEvent::MicLevel(level) => status.set_mic_level(level.clamp(0.0, 1.0)),
            UiEvent::Line { speaker, text } => self.set_line(speaker, &text),
            UiEvent::Said { speaker, text } => {
                self.set_line(speaker, &text);
                self.add_to_transcript(speaker, &text);
            }
            UiEvent::Transcript { speaker, text } => self.add_to_transcript(speaker, &text),
            UiEvent::Timers(timers) => {
                let now = self.now_s();
                let chips: Vec<TimerChip> = timers
                    .iter()
                    .map(|(label, left)| TimerChip {
                        label: sanitize(label, false).as_ref().into(),
                        end_s: now.saturating_add(*left as i32),
                    })
                    .collect();
                status.set_timers(ModelRc::new(VecModel::from(chips)));
            }
            UiEvent::Lists(lists) => {
                // A list that just appeared is the one to show.
                let made: Vec<String> = lists
                    .iter()
                    .filter(|l| self.lists.borrow().find(&l.name).is_err())
                    .map(|l| l.name.clone())
                    .collect();
                if self.lists_loaded.get()
                    && let [name] = made.as_slice()
                {
                    *self.lists_section.borrow_mut() = Section::List(name.clone());
                }
                *self.lists.borrow_mut() = *lists;
                self.lists_loaded.set(true);
                self.render_lists();
            }
            UiEvent::Reminders(rows) => {
                *self.reminders.borrow_mut() = rows;
                self.render_lists();
            }
            UiEvent::LivePrograms(rows) => {
                *self.live_rows.borrow_mut() = rows;
                self.render_lists();
            }
            UiEvent::Wake => {
                self.last_activity.set(Instant::now());
                self.wake();
            }
            UiEvent::ScreenOff => {
                self.asleep.set(true);
                self.off_by_agent.set(true);
                self.window.set_transcript_open(false);
                self.set_power(ScreenPower::Off);
            }
            UiEvent::Wifi(wifi) => {
                status.set_wifi_bars(wifi.bars().map_or(-1, i32::from));
                *self.wifi.borrow_mut() = wifi;
                self.apply_wifi_settings();
            }
            UiEvent::Battery(level) => {
                status.set_battery(level.map_or(-1, |l| i32::from(l.percent)));
                status.set_charging(level.is_some_and(|l| l.charging));
            }
            UiEvent::TimeSynced => {
                self.time_synced.set(true);
                self.apply_time_status();
                self.tick();
            }
            UiEvent::Settings(settings) => {
                self.backend.settings_applied(&settings);
                *self.settings.borrow_mut() = *settings;
                self.shown_minute.set(None);
                self.apply_settings();
                self.restyle();
                self.tick();
            }
            UiEvent::Setup(setup) => self.apply_setup(setup),
            UiEvent::Scene(scene) => {
                if scene.keep() == Keep::Home {
                    *self.home.borrow_mut() = *scene;
                    *self.overlay.borrow_mut() = None;
                } else {
                    *self.overlay.borrow_mut() = Some(*scene);
                }
                self.render_scene();
            }
            UiEvent::ClearScene => {
                if self.overlay.borrow_mut().take().is_some() {
                    self.render_scene();
                }
            }
            UiEvent::LiveScene { id, placement, scene } => {
                {
                    let mut live = self.live.borrow_mut();
                    match live.iter_mut().find(|(i, _, _)| *i == id) {
                        Some(entry) => *entry = (id, placement, *scene),
                        None => live.push((id, placement, *scene)),
                    }
                }
                self.render_scene();
            }
            UiEvent::ClearLive { id } => {
                let before = self.live.borrow().len();
                self.live.borrow_mut().retain(|(i, _, _)| *i != id);
                if self.live.borrow().len() != before {
                    self.render_scene();
                }
            }
            UiEvent::Notes(shown) => {
                let opens = shown.live && self.notes.borrow().as_ref().is_none_or(|n| n.id != shown.id);
                let replaced = self.notes.borrow().as_ref().is_none_or(|n| n.id != shown.id);
                if replaced {
                    *self.notes_section.borrow_mut() = None;
                }
                *self.notes.borrow_mut() = Some(*shown);
                if opens {
                    self.notes_open.set(true);
                    self.lists_open.set(false);
                    self.window.global::<NotesModel>().set_browsing(false);
                }
                self.render_notes();
            }
            UiEvent::NoteSessions(rows) => {
                let model = self.window.global::<NotesModel>();
                model.set_sessions(ModelRc::new(VecModel::from(notes_view::session_rows(rows))));
                model.set_browsing(true);
                self.notes_open.set(true);
                self.lists_open.set(false);
                self.render_notes();
            }
            UiEvent::Web(status) => self.apply_web(status),
            UiEvent::Capture(capture) => {
                match capture {
                    Some(c) => {
                        if c.kind == CaptureKind::Notes && status.get_capture_kind() != 2 {
                            // Notes keep the screen awake (see `tick`).
                            self.last_activity.set(Instant::now());
                            self.wake();
                        }
                        status.set_capture_kind(match c.kind {
                            CaptureKind::Recording => 1,
                            CaptureKind::Notes => 2,
                        });
                        status.set_capture_start_s(self.now_s().saturating_sub(c.elapsed_s as i32));
                    }
                    None => {
                        status.set_capture_kind(0);
                        status.set_capture_confirm(false);
                    }
                }
            }
            UiEvent::About(rows) => {
                let rows: Vec<ItemData> = rows
                    .into_iter()
                    .map(|(k, v)| ItemData { text: k.into(), detail: v.into(), checked: false })
                    .collect();
                self.window.global::<SettingsModel>().set_about(ModelRc::new(VecModel::from(rows)));
            }
        }
    }

    fn now_s(&self) -> i32 {
        self.started.elapsed().as_secs() as i32
    }

    fn add_to_transcript(&self, speaker: Speaker, text: &str) {
        if self.transcript.row_count() == TRANSCRIPT_MAX {
            self.transcript.remove(0);
        }
        self.transcript.push(TranscriptEntry { speaker, text: sanitize(text, false).as_ref().into() });
    }

    fn set_line(&self, speaker: Speaker, text: &str) {
        let status = self.window.global::<Status>();
        status.set_line_speaker(speaker);
        status.set_line(sanitize(text, false).as_ref().into());
    }

    fn wake(&self) {
        if self.asleep.replace(false) {
            self.off_by_agent.set(false);
            self.set_power(ScreenPower::On);
            self.shown_minute.set(None);
            self.tick();
        }
    }

    /// Once a second: the clocks, and screen sleep. The clocks keep going while the screen is
    /// dimmed (it's still readable) or off.
    fn tick(&self) {
        let asleep = self.asleep.get();
        self.window.global::<Clock>().set_now_s(self.now_s());
        let clock_24h = self.settings.borrow().time.clock_24h;
        let now = self.backend.local_time();
        let key = now.map(|t| (t, clock_24h));
        if key != self.shown_minute.get() {
            self.shown_minute.set(key);
            self.canvas_changed();
            let clock = self.window.global::<Clock>();
            match now {
                Some(t) => {
                    clock.set_time(format_time(&t, clock_24h).into());
                    clock.set_date(format_date(&t).into());
                }
                None => {
                    clock.set_time("--:--".into());
                    clock.set_date(SharedString::default());
                }
            }
        }
        let night = now.is_some_and(|t| self.settings.borrow().display.night.covers(t.hour, t.minute));
        if asleep {
            // Night falls or ends while the screen sleeps.
            if !self.off_by_agent.get() {
                self.set_power(if night { ScreenPower::Off } else { ScreenPower::Dim });
            }
            return;
        }
        // At night an idle screen goes off after the sleep time, or after a minute if it never
        // dims otherwise.
        let sleep_after = match self.settings.borrow().display.sleep_after.minutes() {
            None if night => Some(1),
            minutes => minutes,
        };
        let status = self.window.global::<Status>();
        let idle = status.get_assistant() == AssistantState::Idle;
        // Taking notes keeps the screen bright: the notes are on it.
        let taking_notes = status.get_capture_kind() == 2;
        if let Some(minutes) = sleep_after
            && idle
            && !taking_notes
            && self.window.get_screen() == Screen::Home
            && self.last_activity.get().elapsed() >= Duration::from_secs(u64::from(minutes) * 60)
        {
            self.asleep.set(true);
            self.window.set_transcript_open(false);
            self.set_power(if night { ScreenPower::Off } else { ScreenPower::Dim });
        }
    }

    /// Sets the backlight, if it changes.
    fn set_power(&self, power: ScreenPower) {
        if self.power.replace(power) != power {
            self.backend.screen_power(power);
        }
    }

    /// Calls `f` with the scene on the canvas.
    fn with_scene<R>(&self, f: impl FnOnce(&Scene) -> R) -> R {
        f(&self.canvas.borrow())
    }

    /// The agent's scene; else a live program shown as home; else home with live programs'
    /// cards after its own.
    fn compose_canvas(&self) -> Scene {
        if let Some(overlay) = self.overlay.borrow().as_ref() {
            return overlay.clone();
        }
        let live = self.live.borrow();
        if let Some((_, _, scene)) = live.iter().find(|(_, p, _)| *p == Placement::Home) {
            return scene.clone();
        }
        let cards: Vec<_> = live.iter().filter(|(_, p, _)| *p == Placement::Card).flat_map(|(_, _, s)| s.cards().to_vec()).collect();
        let home = self.home.borrow();
        if cards.is_empty() {
            home.clone()
        } else if *home == Scene::default_home() {
            // The full-width clock would push the cards off the screen.
            Scene::default_home_beside().compose(&cards).0
        } else {
            home.compose(&cards).0
        }
    }

    fn render_scene(&self) {
        self.canvas_changed();
        self.window.global::<Status>().set_scene_shown(self.overlay.borrow().is_some());
        *self.canvas.borrow_mut() = self.compose_canvas();
        let style = self.scene_style();
        self.drawn_style.set(Some((self.window.global::<Theme>().get_dark(), style.custom_colors)));
        let rows = self.with_scene(|scene| scene_view::rows(scene, self.now_s(), &mut self.shown.borrow_mut(), &style));
        self.window.set_rows(rows);
        self.show_screens();
    }

    /// Colours for the scene: the setting, and the theme's colours for images.
    fn scene_style(&self) -> scene_view::Style {
        let theme = self.window.global::<Theme>();
        let rgb = |c: slint::Color| [c.red(), c.green(), c.blue()];
        scene_view::Style {
            custom_colors: self.settings.borrow().display.custom_colors,
            palette: crate::chart::Palette {
                tones: [
                    rgb(theme.get_accent()),
                    rgb(theme.get_good()),
                    rgb(theme.get_warn()),
                    rgb(theme.get_danger()),
                    rgb(theme.get_info()),
                    rgb(theme.get_text_dim()),
                ],
                line: rgb(theme.get_line()),
                track: rgb(theme.get_surface_high()),
            },
        }
    }

    /// Redraws the scene when the theme or the colour setting changed since it was drawn
    /// (charts and gauges are images in the theme's colours).
    fn restyle(&self) {
        let now = (self.window.global::<Theme>().get_dark(), self.settings.borrow().display.custom_colors);
        if self.drawn_style.get().is_some_and(|drawn| drawn != now) {
            self.render_scene();
        }
    }

    fn canvas_changed(&self) {
        self.canvas_generation.set(self.canvas_generation.get().wrapping_add(1));
    }

    /// The canvas, when nothing else is drawn over it.
    pub fn canvas_view(&self) -> Option<CanvasView> {
        let w = &self.window;
        w.get_canvas_alone().then(|| CanvasView {
            top: w.get_canvas_top().max(0.0) as usize,
            height: w.get_canvas_height().max(0.0) as usize,
            scroll: w.get_canvas_scroll(),
            generation: self.canvas_generation.get(),
        })
    }

    /// Fills the notes screen from the current notes and section.
    fn render_notes(&self) {
        let model = self.window.global::<NotesModel>();
        let status = self.window.global::<Status>();
        let notes = self.notes.borrow();
        status.set_notes_available(notes.is_some());
        if let Some(shown) = notes.as_ref() {
            let mut section = self.notes_section.borrow_mut();
            let (sections, selected, lines) = notes_view::render(&shown.notes, &mut section);
            model.set_title(sanitize(&shown.title, false).as_ref().into());
            model.set_status(sanitize(&shown.status, false).as_ref().into());
            model.set_live(shown.live);
            model.set_sections(ModelRc::new(VecModel::from(sections)));
            model.set_selected(selected);
            model.set_lines(ModelRc::new(VecModel::from(lines)));
        }
        self.show_screens();
    }

    /// The notes or lists screen over the canvas; the agent's own scenes go over both.
    fn show_screens(&self) {
        let free = self.overlay.borrow().is_none();
        self.window.set_notes_visible(self.notes_open.get() && free);
        self.window.set_lists_visible(self.lists_open.get() && free);
    }

    fn render_lists(&self) {
        if self.lists_open.get() {
            let model = self.window.global::<ListsModel>();
            let r = lists_view::render(
                &self.lists.borrow(),
                &self.reminders.borrow(),
                &self.live_rows.borrow(),
                &mut self.lists_section.borrow_mut(),
                self.lists_loaded.get(),
            );
            model.set_sections(ModelRc::new(VecModel::from(r.sections)));
            model.set_selected(r.selected);
            model.set_section_kind(r.kind);
            model.set_items(ModelRc::new(VecModel::from(r.items)));
            model.set_reminders(ModelRc::new(VecModel::from(r.reminders)));
            model.set_live(ModelRc::new(VecModel::from(r.live)));
            model.set_message(r.message.into());
            model.set_available(self.lists_loaded.get());
        }
        self.show_screens();
    }

    /// The list the lists screen shows, if it shows one.
    fn shown_list(&self) -> Option<String> {
        match &*self.lists_section.borrow() {
            Section::List(name) => Some(name.clone()),
            _ => None,
        }
    }

    fn current_widget(&self, index: i32, f: impl FnOnce(&Widget, &Shown)) {
        self.with_scene(|scene| {
            let shown = self.shown.borrow();
            if let Some(s) = usize::try_from(index).ok().and_then(|i| shown.get(i)) {
                f(&scene.cards()[s.card].widgets[s.widget], s);
            }
        });
    }

    fn connect(self: &Rc<Self>) {
        let status = self.window.global::<Status>();
        let weak = Rc::downgrade(self);
        let on = move |f: fn(&App)| {
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.upgrade() {
                    f(&app);
                }
            }
        };
        status.on_stop_capture(on(|app| app.backend.stop_capture()));
        status.on_show_notes(on(|app| {
            app.notes_open.set(true);
            app.lists_open.set(false);
            app.window.global::<NotesModel>().set_browsing(false);
            app.render_notes();
        }));
        status.on_go_home(on(|app| {
            app.lists_open.set(false);
            app.notes_open.set(false);
            if app.overlay.borrow_mut().take().is_some() {
                app.render_scene();
                app.backend.scene_dismissed();
            }
            app.show_screens();
        }));
        status.on_show_lists(on(|app| {
            app.lists_open.set(true);
            app.notes_open.set(false);
            app.backend.refresh_lists();
            app.render_lists();
            app.render_notes();
        }));
        let lists_model = self.window.global::<ListsModel>();
        lists_model.on_close(on(|app| {
            app.lists_open.set(false);
            app.render_lists();
        }));
        let weak = Rc::downgrade(self);
        lists_model.on_select(move |i| {
            if let Some(app) = weak.upgrade() {
                let shown = lists_view::section_at(&app.lists.borrow(), i as usize);
                *app.lists_section.borrow_mut() = shown;
                app.render_lists();
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_toggle(move |id, done| {
            if let Some(app) = weak.upgrade()
                && let Some(list) = app.shown_list()
            {
                app.backend.list_action(ListAction::Toggle { list, id: id as u32, done });
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_remove(move |id| {
            if let Some(app) = weak.upgrade()
                && let Some(list) = app.shown_list()
            {
                app.backend.list_action(ListAction::Remove { list, id: id as u32 });
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_dictate_item(move || {
            if let Some(app) = weak.upgrade()
                && let Some(list) = app.shown_list()
            {
                app.backend.dictate(Dictation::Item(list));
            }
        });
        lists_model.on_dictate_list(on(|app| app.backend.dictate(Dictation::NewList)));
        let weak = Rc::downgrade(self);
        lists_model.on_cancel_reminder(move |id| {
            if let Some(app) = weak.upgrade() {
                app.backend.cancel_reminder(id as u32);
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_live_run(move |id| {
            if let Some(app) = weak.upgrade() {
                app.backend.live_action(LiveAction::Run(id.to_string()));
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_live_toggle(move |id, run| {
            if let Some(app) = weak.upgrade() {
                let id = id.to_string();
                app.backend.live_action(if run { LiveAction::Resume(id) } else { LiveAction::Pause(id) });
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_live_delete(move |id| {
            if let Some(app) = weak.upgrade() {
                app.backend.live_action(LiveAction::Delete(id.to_string()));
            }
        });
        let keyboard = self.window.global::<KeyboardModel>();
        keyboard.on_drop_last(|text| {
            let mut text = text.to_string();
            text.pop();
            text.into()
        });
        let weak = Rc::downgrade(self);
        keyboard.on_done(move |text| {
            let Some(app) = weak.upgrade() else { return };
            let text = text.trim().to_owned();
            if text.is_empty() {
                return;
            }
            let keyboard = app.window.global::<KeyboardModel>();
            match (keyboard.get_purpose(), app.shown_list()) {
                (0, Some(list)) => app.backend.list_action(ListAction::Add { list, text }),
                (1, Some(list)) => app.backend.list_action(ListAction::Edit { list, id: keyboard.get_item_id() as u32, text }),
                (2, _) => {
                    *app.lists_section.borrow_mut() = Section::List(text.clone());
                    app.backend.list_action(ListAction::NewList { name: text });
                }
                _ => {}
            }
        });
        let notes_model = self.window.global::<NotesModel>();
        notes_model.on_browse(on(|app| app.backend.list_notes()));
        notes_model.on_close(on(|app| {
            app.notes_open.set(false);
            app.window.global::<NotesModel>().set_browsing(false);
            app.render_notes();
        }));
        let weak = Rc::downgrade(self);
        notes_model.on_select(move |i| {
            if let Some(app) = weak.upgrade() {
                let title = app.notes.borrow().as_ref().and_then(|n| notes_view::section_title(&n.notes, i));
                *app.notes_section.borrow_mut() = title;
                app.render_notes();
            }
        });
        let weak = Rc::downgrade(self);
        notes_model.on_open_session(move |id| {
            if let Some(app) = weak.upgrade() {
                app.window.global::<NotesModel>().set_browsing(false);
                app.backend.open_notes(id.as_str());
            }
        });
        let weak = Rc::downgrade(self);
        status.on_start_capture(move |kind| {
            if let Some(app) = weak.upgrade() {
                app.backend.start_capture(if kind == 2 { CaptureKind::Notes } else { CaptureKind::Recording });
            }
        });
        status.on_open_settings(on(|app| {
            app.window.set_transcript_open(false);
            app.window.set_screen(Screen::Settings);
        }));
        status.on_talk(on(|app| app.backend.talk()));
        status.on_interrupt(on(|app| app.backend.interrupt()));

        let actions = self.window.global::<CanvasActions>();
        let weak = Rc::downgrade(self);
        actions.on_activated(move |index| {
            if let Some(app) = weak.upgrade() {
                app.current_widget(index, |w, _| app.backend.widget_input(w, WidgetInput::Pressed));
            }
        });
        let weak = Rc::downgrade(self);
        actions.on_toggled(move |index, on| {
            if let Some(app) = weak.upgrade() {
                app.current_widget(index, |w, _| app.backend.widget_input(w, WidgetInput::Toggled(on)));
            }
        });
        let weak = Rc::downgrade(self);
        actions.on_slid(move |index, value| {
            if let Some(app) = weak.upgrade() {
                app.current_widget(index, |w, _| app.backend.widget_input(w, WidgetInput::Slid(value)));
            }
        });
        let weak = Rc::downgrade(self);
        actions.on_item_toggled(move |index, item, checked| {
            if let Some(app) = weak.upgrade() {
                app.current_widget(index, |w, shown| {
                    // Tick the box at once; the agent hears about it through the backend.
                    if let Some(data) = shown.model.row_data(shown.widget)
                        && let Some(mut entry) = data.items.row_data(item as usize)
                    {
                        entry.checked = checked;
                        data.items.set_row_data(item as usize, entry);
                        app.canvas_changed();
                    }
                    app.backend.widget_input(w, WidgetInput::ItemToggled { item: item as usize, checked });
                });
            }
        });

        let model = self.window.global::<SettingsModel>();
        model.on_close(on(|app| app.window.set_screen(Screen::Home)));
        let weak = Rc::downgrade(self);
        model.on_brightness_changed(move |v| {
            if let Some(app) = weak.upgrade() {
                app.backend.preview_brightness(Percent::saturating(v.round() as i32));
            }
        });
        let weak = Rc::downgrade(self);
        model.on_brightness_done(move |v| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::Brightness, |s| s.display.brightness = Percent::saturating(v.round() as i32));
            }
        });
        let weak = Rc::downgrade(self);
        model.on_volume_done(move |v| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::Volume, |s| s.audio.volume = Percent::saturating(v.round() as i32));
            }
        });
        let weak = Rc::downgrade(self);
        model.on_theme_chosen(move |i| {
            if let Some(app) = weak.upgrade() {
                let theme = if i == 1 { ThemeChoice::Light } else { ThemeChoice::Dark };
                app.change(Change::Theme, |s| s.display.theme = theme);
                app.window.global::<Theme>().set_dark(theme == ThemeChoice::Dark);
                app.restyle();
            }
        });
        let weak = Rc::downgrade(self);
        model.on_sleep_chosen(move |i| {
            if let Some(app) = weak.upgrade() {
                let minutes = SleepAfter::CHOICES.get(i as usize).copied().unwrap_or(0);
                if let Ok(sleep) = SleepAfter::try_from(minutes) {
                    app.change(Change::SleepAfter, |s| s.display.sleep_after = sleep);
                }
            }
        });
        let weak = Rc::downgrade(self);
        model.on_zone_chosen(move |i| {
            if let Some(app) = weak.upgrade()
                && let Some((_, tz)) = TIME_ZONES.get(i as usize)
                && let Ok(tz) = TzString::try_from(*tz)
            {
                app.change(Change::TimeZone, |s| s.time.tz = tz);
                app.shown_minute.set(None);
                app.tick();
            }
        });
        let weak = Rc::downgrade(self);
        model.on_hour_format_chosen(move |i| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::HourFormat, |s| s.time.clock_24h = i == 0);
                app.tick();
            }
        });
        let weak = Rc::downgrade(self);
        model.on_forget_network(move |ssid| {
            if let Some(app) = weak.upgrade()
                && let Ok(ssid) = Ssid::try_from(ssid.as_str())
            {
                let forgotten = ssid.clone();
                app.change(Change::ForgetNetwork(ssid), |s| {
                    s.wifi.remove(&forgotten);
                });
                app.apply_wifi_settings();
            }
        });
        model.on_add_network(on(|app| app.backend.start_setup()));
        let weak = Rc::downgrade(self);
        model.on_web_enabled_changed(move |enabled| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::WebEnabled, |s| s.web.enabled = enabled);
            }
        });
        model.on_web_new_token(on(|app| app.backend.new_web_token()));
        let weak = Rc::downgrade(self);
        model.on_night_changed(move |enabled| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::NightMode, |s| s.display.night.enabled = enabled);
            }
        });
        self.window.global::<Setup>().on_cancel(on(|app| app.backend.cancel_setup()));
    }

    fn apply_web(&self, status: WebStatus) {
        let model = self.window.global::<SettingsModel>();
        let (serving, text) = match &status {
            WebStatus::Disabled => (false, "Off. Settings, recordings and questions from a browser are unavailable."),
            WebStatus::Offline => (false, "Waiting for Wi-Fi."),
            WebStatus::Serving { .. } => (true, "Open the address in a browser on the same network."),
        };
        model.set_web_serving(serving);
        model.set_web_status(text.into());
        if let WebStatus::Serving { url, ip_url, token, fingerprint } = status {
            let plain_token: String = token.chars().filter(|c| *c != '-').collect();
            model.set_web_qr(crate::qr::image(&format!("{url}/#token={plain_token}"), 180));
            model.set_web_url(url.into());
            model.set_web_ip_url(ip_url.into());
            model.set_web_token(token.into());
            // Browsers show the whole fingerprint; its start is enough to compare.
            let short: String = fingerprint.split(':').take(8).collect::<Vec<_>>().join(":");
            model.set_web_fingerprint(format!("{short}…").into());
        } else {
            model.set_web_revealed(false);
        }
    }

    fn change(&self, change: Change, edit: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings.borrow_mut();
        edit(&mut settings);
        self.backend.settings_changed(&settings, change);
    }

    /// Fills the settings screen (and theme) from the current settings.
    fn apply_settings(&self) {
        let settings = self.settings.borrow();
        self.window.global::<Theme>().set_dark(settings.display.theme == ThemeChoice::Dark);
        let model = self.window.global::<SettingsModel>();
        model.set_brightness(f32::from(settings.display.brightness.get()));
        model.set_volume(f32::from(settings.audio.volume.get()));
        model.set_theme(i32::from(settings.display.theme == ThemeChoice::Light));
        let sleep_options: Vec<SharedString> = SleepAfter::CHOICES
            .iter()
            .map(|&m| match m {
                0 => "Never".into(),
                60 => "1 h".into(),
                m => format!("{m} min").into(),
            })
            .collect();
        model.set_sleep_options(ModelRc::new(VecModel::from(sleep_options)));
        let current = u16::from(settings.display.sleep_after);
        model.set_sleep_choice(SleepAfter::CHOICES.iter().position(|&m| m == current).map_or(-1, |i| i as i32));
        let zones: Vec<SharedString> = TIME_ZONES.iter().map(|(name, _)| SharedString::from(*name)).collect();
        model.set_zones(ModelRc::new(VecModel::from(zones)));
        let zone = TIME_ZONES.iter().position(|(_, tz)| *tz == settings.time.tz.as_str());
        model.set_zone(zone.map_or(-1, |i| i as i32));
        model.set_zone_custom(settings.time.tz.as_str().into());
        model.set_hour_format(i32::from(!settings.time.clock_24h));
        model.set_web_enabled(settings.web.enabled);
        model.set_night_enabled(settings.display.night.enabled);
        model.set_night_hours(format!("{} to {}", settings.display.night.from.as_str(), settings.display.night.to.as_str()).into());

        let a = &settings.assistant;
        let or_unset = |v: Option<&str>| SharedString::from(v.unwrap_or("Not set"));
        let rows = vec![
            ItemData { text: "Endpoint".into(), detail: or_unset(a.base_url.as_ref().map(|u| u.as_str())), checked: false },
            ItemData { text: "Chat model".into(), detail: or_unset(a.chat_model.as_ref().map(|m| m.as_str())), checked: false },
            ItemData { text: "Speech to text".into(), detail: speech_service(a.stt_model.as_ref(), &a.speech_to_text), checked: false },
            ItemData { text: "Text to speech".into(), detail: speech_service(a.tts_model.as_ref(), &a.text_to_speech), checked: false },
            ItemData { text: "Voice".into(), detail: or_unset(a.voice.as_ref().map(|m| m.as_str())), checked: false },
            ItemData {
                text: "API key".into(),
                detail: if a.api_key.is_some() { "Set" } else { "Not set" }.into(),
                checked: false,
            },
            ItemData { text: "Generation".into(), detail: generation(&a.chat).into(), checked: false },
            ItemData { text: "MCP servers".into(), detail: settings.mcp.iter().count().to_string().into(), checked: false },
        ];
        model.set_assistant(ModelRc::new(VecModel::from(rows)));
        drop(settings);
        self.apply_wifi_settings();
        self.apply_time_status();
    }

    fn apply_time_status(&self) {
        let text = if self.time_synced.get() { "Time is set from the network." } else { "Waiting for network time…" };
        self.window.global::<SettingsModel>().set_time_status(text.into());
    }

    fn apply_wifi_settings(&self) {
        let wifi = self.wifi.borrow();
        let connected_ssid = match &*wifi {
            WifiStatus::Connected { ssid, .. } => Some(ssid.as_str()),
            _ => None,
        };
        let status = match &*wifi {
            WifiStatus::Off => "Not connected.".to_string(),
            WifiStatus::Connecting { ssid } => format!("Connecting to {ssid}…"),
            WifiStatus::Connected { ssid, rssi, ip } => format!("Connected to {ssid} ({rssi} dBm), address {ip}."),
            WifiStatus::Offline { retry_in_s } => format!("No saved network is reachable. Trying again in {retry_in_s} s."),
        };
        let networks: Vec<NetworkRow> = self
            .settings
            .borrow()
            .wifi
            .iter()
            .map(|n| NetworkRow { ssid: n.ssid.as_str().into(), connected: Some(n.ssid.as_str()) == connected_ssid })
            .collect();
        let model = self.window.global::<SettingsModel>();
        model.set_wifi_status(sanitize(&status, false).as_ref().into());
        model.set_networks(ModelRc::new(VecModel::from(networks)));
    }

    fn apply_setup(&self, setup: SetupStatus) {
        let model = self.window.global::<Setup>();
        match setup {
            SetupStatus::Started { ssid, password, url, closes_in_s } => {
                model.set_join_qr(crate::qr::image(&voice_core::portal::wifi_qr_payload(&ssid, &password), 200));
                model.set_page_qr(crate::qr::image(&url, 200));
                model.set_ssid(ssid.into());
                model.set_password(password.into());
                model.set_url(url.into());
                model.set_ends_s(self.now_s().saturating_add(closes_in_s as i32));
                model.set_status("Waiting for a phone or computer to join…".into());
                model.set_failed(false);
                self.window.set_transcript_open(false);
                self.window.set_screen(Screen::Setup);
                self.wake();
            }
            SetupStatus::Progress(text) => {
                model.set_status(sanitize(&text, false).as_ref().into());
                model.set_failed(false);
            }
            SetupStatus::Failed(text) => {
                model.set_status(sanitize(&text, false).as_ref().into());
                model.set_failed(true);
            }
            SetupStatus::Closed => {
                if self.window.get_screen() == Screen::Setup {
                    self.window.set_screen(Screen::Home);
                }
            }
        }
    }
}

/// A speech service's model, and its server when it has its own: "whisper-1 at https://…".
fn speech_service(model: Option<&voice_core::settings::Identifier>, server: &voice_core::settings::SpeechServer) -> SharedString {
    let model = model.map_or("Server default", |m| m.as_str());
    match server.own() {
        Some(e) => format!("{model} at {}", e.base_url.as_str()).into(),
        None => model.into(),
    }
}

/// The chat options in one line, e.g. "temperature 0.7, max 300 tokens, thinking off, timeout 60 s".
fn generation(options: &voice_core::settings::ChatOptions) -> String {
    use voice_core::settings::{ReasoningEffort, Thinking};
    let mut parts = Vec::new();
    if let Some(t) = options.temperature {
        parts.push(format!("temperature {}", t.get()));
    }
    if let Some(p) = options.top_p {
        parts.push(format!("top-p {}", p.get()));
    }
    if let Some(n) = options.max_tokens {
        parts.push(format!("max {n} tokens"));
    }
    match options.thinking {
        Thinking::On => parts.push("thinking on".into()),
        Thinking::Off => parts.push("thinking off".into()),
        Thinking::Default => {}
    }
    if let Some(effort) = options.reasoning_effort {
        parts.push(
            match effort {
                ReasoningEffort::Low => "low effort",
                ReasoningEffort::Medium => "medium effort",
                ReasoningEffort::High => "high effort",
                ReasoningEffort::Xhigh => "extra-high effort",
            }
            .into(),
        );
    }
    if !options.stop.get().is_empty() {
        parts.push(format!("{} stop sequences", options.stop.get().len()));
    }
    if options.chat_template_kwargs.is_some() || options.extra_params.is_some() {
        parts.push("extra parameters".into());
    }
    parts.push(format!("timeout {} s", options.timeout_s.get()));
    parts.push(match options.max_tool_rounds.get() {
        0 => "no tools".into(),
        1 => "1 tool round".into(),
        n => format!("{n} tool rounds"),
    });
    parts.join(", ")
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn format_time(t: &LocalTime, clock_24h: bool) -> String {
    if clock_24h {
        format!("{:02}:{:02}", t.hour, t.minute)
    } else {
        let hour = match t.hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{hour}:{:02} {}", t.minute, if t.hour < 12 { "AM" } else { "PM" })
    }
}

fn format_date(t: &LocalTime) -> String {
    let weekday = WEEKDAYS.get(usize::from(t.weekday)).copied().unwrap_or("");
    let month = MONTHS.get(usize::from(t.month.saturating_sub(1))).copied().unwrap_or("");
    format!("{weekday} {} {month}", t.day)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: LocalTime = LocalTime { year: 2026, month: 10, day: 29, weekday: 4, hour: 0, minute: 5 };

    #[test]
    fn formats_clock() {
        assert_eq!(format_time(&T, true), "00:05");
        assert_eq!(format_time(&T, false), "12:05 AM");
        assert_eq!(format_time(&LocalTime { hour: 14, ..T }, false), "2:05 PM");
        assert_eq!(format_date(&T), "Thu 29 Oct");
    }
}
