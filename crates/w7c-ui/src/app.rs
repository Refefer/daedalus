//! The UI controller: owns the window, turns [`UiEvent`]s and settings into Slint state, and
//! hands user actions to the [`Backend`].

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use voice_core::display_text::sanitize;
use voice_core::live::{Place, Placement};
use voice_core::notes::Noted;
use voice_core::reminders::LocalDate;
use voice_core::scene::{Keep, Scene, Widget};
use voice_core::settings::{AfterAnswer, NightScreen, Percent, SleepAfter, Settings, Ssid, TIME_ZONES, Theme as ThemeChoice, TurnPages, TzString, WakeWord};

use crate::events::{
    CaptureKind, Dictation, ListAction, LiveAction, LiveRow, NotesAction, NotesShown, NotesState, Question, ReminderRow, SetupStatus, Talk, Toward,
    UiEvent, ViewAction, WebStatus, WifiStatus,
};
use crate::lists_view::{Grouping, Picked, Section};
use crate::lists_view;
use crate::notes_view::{self, NotesPage};
use crate::scene_view::{self, Shown};
use crate::view::{self, Base, Cover, Front, Go, NotesShowing, View};
use crate::{
    AppWindow, AssistantState, CanvasActions, Clock, ContextLine, ContextModel, ItemData, KeyboardModel, ListsModel, NetworkRow, NotesModel, NotesPhase, SettingsModel, Setup, Speaker,
    Status, Theme, TimerChip, TranscriptEntry, ViewKind,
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
    TurnPages,
    TimeZone,
    HourFormat,
    ForgetNetwork(Ssid),
    WebEnabled,
    WebMcp,
    NightMode,
    NightScreen,
    WakeWord,
    AfterAnswer,
}

/// The backlight: on, dimmed (night mode; the pinned home scene stays readable), or off (night
/// mode, or the agent's `screen_off`).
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
    /// A tap on an item of a list that has an action.
    ItemTapped { item: usize },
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
    /// Replaces the MCP server's access code (every agent needs the new one).
    fn new_mcp_token(&self);
    /// Starts a recording or note taking (the top bar's notes button).
    fn start_capture(&self, kind: CaptureKind);
    /// Lists a page of the sessions with notes on the card: the newest, or the ones after the
    /// session `older_than` (answered with `UiEvent::NoteSessions`).
    fn list_notes(&self, older_than: Option<String>);
    /// Opens a session's notes from the card (answered with `UiEvent::Notes`).
    fn open_notes(&self, id: &str);
    /// Stops the recording or note taking (the top bar's chip, the notes screen's Stop).
    fn stop_capture(&self);
    /// Silences every timer that's ringing (the alarm's Dismiss).
    fn dismiss_timers(&self);
    /// Something done to a session's notes on the notes screen (answered with `UiEvent::Notes`).
    fn notes_action(&self, action: NotesAction);
    /// Sends the lists, reminders and saved views (`UiEvent::Lists`, `UiEvent::Reminders`,
    /// `UiEvent::Views`): the browse screen opened.
    fn refresh_lists(&self);
    fn list_action(&self, action: ListAction);
    /// Listens for one phrase and adds it as an item or a list.
    fn dictate(&self, dictation: Dictation);
    fn cancel_reminder(&self, id: u32);
    /// Runs, pauses, resumes or deletes a live program (the lists screen's Live programs).
    fn live_action(&self, action: LiveAction);
    /// Saves the open view, or opens, renames or deletes a saved one.
    fn view_action(&self, action: ViewAction);
    /// The user closed the open view (the top bar's ✕): it's gone.
    fn scene_dismissed(&self);
    /// The tap on a question asked with [`UiEvent::Ask`].
    fn answer(&self, id: u32, ok: bool);
    /// What the user is looking at changed.
    fn front_changed(&self, front: Front);
    /// The microphone button: held, tapped, or let go (see [`Talk`]).
    fn talk(&self, talk: Talk);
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
fn idle_hint(wake: WakeWord) -> &'static str {
    match wake {
        WakeWord::On => "Say \"Computer\" or hold the microphone",
        WakeWord::Off => "Hold the microphone and speak",
    }
}

/// Charts' plots are drawn this long after their scene: the frame drawn meanwhile drops the
/// previous scene's plots, so the two are never held at once (each can be half a megabyte).
const PLOT_AFTER: Duration = Duration::from_millis(50);

/// Charts' plots are freed once the canvas has been out of sight this long (settings open, the
/// screen off), and drawn again when it's back.
const PLOTS_KEPT_HIDDEN: Duration = Duration::from_secs(30);

/// A press shorter than this is a tap.
const TAP_MAX: Duration = Duration::from_millis(400);

/// The microphone button's press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TalkPress {
    Up,
    /// Pressed while the assistant was active: let go before `TAP_MAX` it stops, held on it talks.
    Pending { since: Instant },
    /// Listening while held (`since`: when the hold began, to tell a tap from a hold).
    Holding { since: Instant },
}

/// What a press or release asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressStep {
    Talk(Talk),
    /// Stop the assistant (a tap while it was active).
    Stop,
    Nothing,
}

/// The button went down (`active`: the assistant is listening, thinking or speaking).
fn talk_down(active: bool, now: Instant) -> (TalkPress, PressStep) {
    if active { (TalkPress::Pending { since: now }, PressStep::Nothing) } else { (TalkPress::Holding { since: now }, PressStep::Talk(Talk::Hold)) }
}

/// A pending press is still down after `TAP_MAX`: it's a hold, so it talks.
fn talk_held_on(press: TalkPress) -> (TalkPress, PressStep) {
    match press {
        TalkPress::Pending { since } => (TalkPress::Holding { since }, PressStep::Talk(Talk::Hold)),
        press => (press, PressStep::Nothing),
    }
}

/// The button came up at `now`.
fn talk_up(press: TalkPress, now: Instant) -> PressStep {
    match press {
        TalkPress::Up => PressStep::Nothing,
        TalkPress::Pending { .. } => PressStep::Stop,
        TalkPress::Holding { since } if now - since < TAP_MAX => PressStep::Talk(Talk::Tapped),
        TalkPress::Holding { .. } => PressStep::Talk(Talk::Send),
    }
}

/// Where the open view came from: what the top bar offers for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// Shown by the assistant (or the web page) and not saved.
    Unsaved,
    /// The bookmark was tapped; the backend hasn't answered.
    Saving,
    /// On the card.
    Saved { id: u32 },
    /// A live program's test round: not to be saved, and closing it declines.
    TestRound,
}

/// The view that's open: one scene, shown in place of the home screen's pages until it's
/// closed or another takes its place.
struct OpenView {
    scene: Scene,
    origin: Origin,
}

pub struct App {
    window: AppWindow,
    backend: Rc<dyn Backend>,
    settings: RefCell<Settings>,
    home: RefCell<Scene>,
    /// The screen in front ([`App::go`] changes it).
    view: Cell<View>,
    /// The view the backend was last told about.
    front_sent: Cell<Front>,
    /// The open view, shown in place of the home screen's pages when it's in front.
    overlay: RefCell<Option<OpenView>>,
    /// The confirmation asked for ([`UiEvent::Ask`]), and whether stopping the recording is.
    ask: RefCell<Option<Question>>,
    stop_asked: Cell<bool>,
    /// Live programs' scenes, by program id, in the order they arrived.
    live: RefCell<Vec<(String, Placement, Scene)>>,
    /// When each live program last ran well ([`UiEvent::LiveRefreshed`]).
    live_refreshed: RefCell<BTreeMap<String, LocalTime>>,
    /// A live program to turn to when its scene comes ([`UiEvent::ShowLive`]).
    turn_to: RefCell<Option<String>>,
    /// What the canvas shows: the agent's scene, a live program's home, or home with live cards.
    canvas: RefCell<Scene>,
    /// When the countdowns on the canvas end (kept across redraws).
    countdowns: RefCell<Vec<scene_view::CountdownEnd>>,
    /// The notes on the notes screen.
    notes: RefCell<Option<NotesShown>>,
    lists: RefCell<voice_core::lists::Lists>,
    reminders: RefCell<Vec<ReminderRow>>,
    live_rows: RefCell<Vec<LiveRow>>,
    /// The saved views ([`UiEvent::Views`]).
    saved_views: RefCell<Vec<voice_core::views::ViewRow>>,
    /// The section the lists screen shows.
    lists_section: RefCell<Section>,
    /// Lists arrived from the card at least once.
    lists_loaded: Cell<bool>,
    /// The page of the notes shown, and the page each row on the left opens.
    notes_page: RefCell<NotesPage>,
    notes_pages: RefCell<Vec<NotesPage>>,
    /// Where "All notes" is, paging back from the newest.
    session_pages: RefCell<notes_view::SessionPages>,
    /// How the lists screen groups a list holding to-dos from notes.
    lists_grouping: Cell<Grouping>,
    /// The to-do or decision the context sheet is open on: its session and which.
    context: RefCell<Option<(String, Noted)>>,
    shown: RefCell<Vec<Shown>>,
    transcript: Rc<VecModel<TranscriptEntry>>,
    wifi: RefCell<WifiStatus>,
    time_synced: Cell<bool>,
    started: Instant,
    /// The minute last shown on the clock (with the hour format), to skip redundant updates.
    shown_minute: Cell<Option<(LocalTime, bool)>>,
    last_activity: Cell<Instant>,
    /// When the home screen's page last changed.
    page_since: Cell<Instant>,
    asleep: Cell<bool>,
    /// The backlight now: on, dimmed, or off (night mode, or the agent's `screen_off`).
    power: Cell<ScreenPower>,
    /// The agent turned the screen off: it stays off until touched, night or not.
    off_by_agent: Cell<bool>,
    ticker: slint::Timer,
    talk_press: Cell<TalkPress>,
    /// Draws the charts' plots once the scene's cards are on screen (see [`PLOT_AFTER`]).
    plot_timer: slint::Timer,
    /// A chart's plot isn't drawn: there was no memory for it, or it was freed while the canvas
    /// couldn't be seen. The tick draws it once it can be seen.
    plots_missing: Cell<bool>,
    /// Since when the canvas can't be seen (see [`App::canvas_seen`]).
    hidden_since: Cell<Option<Instant>>,
    /// Turns a pending press (while the assistant was active) into a hold.
    talk_timer: slint::Timer,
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
            view: Cell::new(View::START),
            front_sent: Cell::new(View::START.front()),
            overlay: RefCell::new(None),
            ask: RefCell::new(None),
            stop_asked: Cell::new(false),
            live: RefCell::new(Vec::new()),
            live_refreshed: RefCell::default(),
            turn_to: RefCell::new(None),
            canvas: RefCell::new(Scene::default_home()),
            countdowns: RefCell::default(),
            notes: RefCell::new(None),
            lists: RefCell::default(),
            reminders: RefCell::default(),
            live_rows: RefCell::default(),
            saved_views: RefCell::default(),
            lists_section: RefCell::new(Section::First),
            lists_loaded: Cell::new(false),
            notes_page: RefCell::new(NotesPage::Summary),
            notes_pages: RefCell::new(Vec::new()),
            session_pages: RefCell::default(),
            lists_grouping: Cell::new(Grouping::default()),
            context: RefCell::new(None),
            shown: RefCell::new(Vec::new()),
            transcript,
            wifi: RefCell::new(WifiStatus::Off),
            time_synced: Cell::new(false),
            started: Instant::now(),
            shown_minute: Cell::new(None),
            last_activity: Cell::new(Instant::now()),
            page_since: Cell::new(Instant::now()),
            asleep: Cell::new(false),
            power: Cell::new(ScreenPower::On),
            off_by_agent: Cell::new(false),
            ticker: slint::Timer::default(),
            talk_press: Cell::new(TalkPress::Up),
            plot_timer: slint::Timer::default(),
            plots_missing: Cell::new(false),
            hidden_since: Cell::new(None),
            talk_timer: slint::Timer::default(),
            canvas_generation: Cell::new(0),
            drawn_style: Cell::new(None),
        });
        APP.with(|a| *a.borrow_mut() = Rc::downgrade(&app));
        app.connect();
        app.apply_settings();
        app.render_scene();
        app.set_line(Speaker::Notice, app.idle_hint());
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
                } else if state == AssistantState::Thinking && status.get_line_speaker() == Speaker::Notice {
                    // It has stopped listening: what was heard is on its way to being answered.
                    self.set_line(Speaker::Notice, "Thinking…");
                } else if state == AssistantState::Idle && status.get_line_speaker() == Speaker::Notice {
                    self.set_line(Speaker::Notice, self.idle_hint());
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
                if self.order_live() {
                    self.render_scene();
                }
                self.render_lists();
            }
            UiEvent::Ringing(labels) => {
                if !labels.is_empty() {
                    self.last_activity.set(Instant::now());
                    self.wake();
                }
                let labels: Vec<SharedString> = labels.iter().map(|l| sanitize(l, false).as_ref().into()).collect();
                status.set_ringing(ModelRc::new(VecModel::from(labels)));
                self.show_prompt();
            }
            UiEvent::Ask(question) => {
                self.last_activity.set(Instant::now());
                self.wake();
                status.set_ask_title(sanitize(&question.title, false).as_ref().into());
                status.set_ask_detail(sanitize(&question.detail, false).as_ref().into());
                *self.ask.borrow_mut() = Some(question);
                self.show_prompt();
            }
            UiEvent::AskDone { id } => {
                let mut ask = self.ask.borrow_mut();
                if ask.as_ref().is_some_and(|q| q.id == id) {
                    *ask = None;
                    drop(ask);
                    self.show_prompt();
                }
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
                // The wake word may have been turned on or off (from the web page).
                self.show_idle_hint();
                self.render_lists();
                self.tick();
            }
            UiEvent::Setup(setup) => self.apply_setup(setup),
            UiEvent::Scene(scene) => {
                if scene.keep() == Keep::Home {
                    scene_view::restart_countdowns(&scene, &mut self.countdowns.borrow_mut());
                    *self.home.borrow_mut() = *scene;
                    *self.overlay.borrow_mut() = None;
                    self.render_scene();
                } else {
                    self.open_view(*scene, Origin::Unsaved);
                }
            }
            UiEvent::ClearScene => {
                if self.overlay.borrow_mut().take().is_some() {
                    self.render_scene();
                }
            }
            UiEvent::TestRound(scene) => self.open_view(*scene, Origin::TestRound),
            UiEvent::EndTestRound => {
                let mut overlay = self.overlay.borrow_mut();
                if overlay.as_ref().is_some_and(|v| v.origin == Origin::TestRound) {
                    *overlay = None;
                    drop(overlay);
                    self.render_scene();
                }
            }
            UiEvent::SavedView { id, scene } => self.open_view(*scene, Origin::Saved { id }),
            UiEvent::ViewSaved { id, name, scene } => {
                if let Some(open) = self.overlay.borrow_mut().as_mut()
                    && matches!(open.origin, Origin::Unsaved | Origin::Saving)
                    && open.scene == *scene
                {
                    open.origin = Origin::Saved { id };
                }
                self.show_open_view();
                self.set_line(Speaker::Notice, &format!("Saved as \"{name}\". It's under Saved views."));
            }
            UiEvent::ViewNotSaved(why) => {
                if let Some(open) = self.overlay.borrow_mut().as_mut()
                    && open.origin == Origin::Saving
                {
                    open.origin = Origin::Unsaved;
                }
                self.show_open_view();
                self.set_line(Speaker::Notice, &format!("Couldn't save the view: {why}."));
            }
            UiEvent::ViewDeleted { id } => {
                if let Some(open) = self.overlay.borrow_mut().as_mut()
                    && open.origin == (Origin::Saved { id })
                {
                    open.origin = Origin::Unsaved;
                }
                self.show_open_view();
            }
            UiEvent::Views(rows) => {
                *self.saved_views.borrow_mut() = rows;
                self.render_lists();
            }
            UiEvent::LiveScene { id, placement, scene } => {
                scene_view::restart_countdowns(&scene, &mut self.countdowns.borrow_mut());
                {
                    let mut live = self.live.borrow_mut();
                    match live.iter_mut().find(|(i, _, _)| *i == id) {
                        Some(entry) => *entry = (id, placement, *scene),
                        None => live.push((id, placement, *scene)),
                    }
                }
                self.order_live();
                self.turn_to_live();
                self.render_scene();
            }
            UiEvent::ShowLive { id } => self.show_live(id),
            UiEvent::LiveRefreshed { id, at } => {
                self.live_refreshed.borrow_mut().insert(id, at);
                self.show_refreshed();
            }
            UiEvent::ClearLive { id } => {
                self.live_refreshed.borrow_mut().remove(&id);
                let before = self.live.borrow().len();
                self.live.borrow_mut().retain(|(i, _, _)| *i != id);
                if self.live.borrow().len() != before {
                    self.render_scene();
                }
            }
            UiEvent::Notes(shown) => {
                let opens = shown.state == NotesState::Taking && self.notes.borrow().as_ref().is_none_or(|n| n.id != shown.id);
                let replaced = self.notes.borrow().as_ref().is_none_or(|n| n.id != shown.id);
                if replaced {
                    *self.notes_page.borrow_mut() = NotesPage::Summary;
                    self.close_context();
                }
                *self.notes.borrow_mut() = Some(*shown);
                if opens {
                    self.go(Go::Notes(NotesShowing::Session { from_all: false }));
                }
                self.render_notes();
            }
            UiEvent::NotesUpdated(shown) => {
                if self.notes.borrow().as_ref().is_some_and(|n| n.id == shown.id) {
                    *self.notes.borrow_mut() = Some(*shown);
                    self.render_notes();
                }
            }
            UiEvent::NoteContext(found) => {
                // Still the one asked about.
                if self.context.borrow().as_ref().is_some_and(|(id, noted)| *id == found.id && *noted == found.noted) {
                    let shown = notes_view::context(&found, self.today());
                    let model = self.window.global::<ContextModel>();
                    if let Some(context) = &found.context {
                        model.set_text(sanitize(&context.text, false).as_ref().into());
                    }
                    model.set_detail(shown.detail.into());
                    model.set_message(shown.message.into());
                    model.set_lines(ModelRc::new(VecModel::from(shown.lines)));
                }
            }
            UiEvent::NoteSessions(page) => {
                let arrival = self.session_pages.borrow_mut().arrived(&page);
                match arrival {
                    notes_view::Arrival::Show => {}
                    notes_view::Arrival::Stale => return,
                    notes_view::Arrival::Ask(start) => {
                        self.backend.list_notes(start);
                        return;
                    }
                }
                let model = self.window.global::<NotesModel>();
                let pages = self.session_pages.borrow();
                model.set_has_older(pages.has_older());
                model.set_has_newer(pages.has_newer());
                drop(pages);
                model.set_sessions(ModelRc::new(VecModel::from(notes_view::session_rows(page.rows))));
                self.go(Go::Notes(NotesShowing::All));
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
                        self.stop_asked.set(false);
                        self.show_prompt();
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
            UiEvent::Problems(problems) => {
                let short = match problems.as_slice() {
                    [] => String::new(),
                    [(what, _)] => what.split(':').next().unwrap_or(what).to_owned(),
                    more => format!("{} problems", more.len()),
                };
                status.set_problem(short.into());
                let lines: Vec<String> = problems.iter().map(|(what, effect)| format!("{what}. {effect}")).collect();
                self.window.global::<SettingsModel>().set_problems(sanitize(&lines.join("\n"), true).as_ref().into());
            }
            UiEvent::Usage(rows) => {
                let rows: Vec<ItemData> = rows
                    .into_iter()
                    .map(|(k, v)| ItemData { text: k.into(), detail: v.into(), checked: false })
                    .collect();
                self.window.global::<SettingsModel>().set_usage(ModelRc::new(VecModel::from(rows)));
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
        if self.canvas_seen() {
            self.hidden_since.set(None);
            if self.plots_missing.get() {
                self.plot_charts();
            }
        } else {
            let since = self.hidden_since.get().unwrap_or_else(Instant::now);
            self.hidden_since.set(Some(since));
            if since.elapsed() >= PLOTS_KEPT_HIDDEN && scene_view::drop_plots(&self.shown.borrow()) {
                self.plots_missing.set(true);
            }
        }
        let asleep = self.asleep.get();
        self.window.global::<Clock>().set_now_s(self.now_s());
        let clock_24h = self.settings.borrow().time.clock_24h;
        let now = self.backend.local_time();
        let key = now.map(|t| (t, clock_24h));
        if key != self.shown_minute.get() {
            self.shown_minute.set(key);
            self.canvas_changed();
            self.show_refreshed();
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
        let (night, sleep_after) = {
            let settings = self.settings.borrow();
            let night = &settings.display.night;
            let night = now.is_some_and(|t| night.covers(t.hour, t.minute)).then_some(night.screen);
            (night, settings.display.sleep_after)
        };
        let screen = if asleep {
            ScreenState::Asleep { by_agent: self.off_by_agent.get() }
        } else {
            let status = self.window.global::<Status>();
            // Taking notes keeps the screen bright: the notes are on it.
            let busy = status.get_assistant() != AssistantState::Idle
                || status.get_capture_kind() == 2
                || self.view.get().cover() != Cover::None;
            ScreenState::Awake { idle_for: if busy { Duration::ZERO } else { self.last_activity.get().elapsed() } }
        };
        match sleep_step(screen, night, sleep_after) {
            SleepStep::Stay => {}
            SleepStep::Power(power) => self.set_power(power),
            SleepStep::Sleep(power) => {
                self.asleep.set(true);
                self.window.set_transcript_open(false);
                self.set_power(power);
            }
            SleepStep::Wake => self.wake(),
        }
        self.turn_when_idle();
    }

    /// Turns the home screen to its next page (round to the first) when that is set and nobody
    /// is using the device: a page in front with nothing over it, the assistant idle, no notes
    /// being taken, and no touch or turn for a while.
    fn turn_when_idle(&self) {
        let Front::Home { page } = self.view.get().front() else { return };
        let pages = self.page_count();
        let status = self.window.global::<Status>();
        let quiet = pages > 1
            && !self.asleep.get()
            && status.get_assistant() == AssistantState::Idle
            && status.get_capture_kind() != 2
            && status.get_prompt() == crate::Prompt::None
            && !status.get_capture_menu()
            && !self.window.get_transcript_open();
        let quiet_for = if quiet { self.last_activity.get().elapsed() } else { Duration::ZERO };
        if turns_page(self.settings.borrow().display.turn_pages, quiet_for, self.page_since.get().elapsed()) && self.go(Go::Page((page + 1) % pages)) {
            self.render_scene();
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

    /// The home screen's pages now.
    fn page_count(&self) -> usize {
        let live = self.live.borrow();
        let live: Vec<(Placement, &Scene)> = live.iter().map(|(_, p, s)| (*p, s)).collect();
        voice_core::live::pages(&self.home.borrow(), &live).len()
    }

    /// Changes the screen in front ([`view::go`]); whether the canvas now shows something else
    /// (the caller redraws it with [`App::render_scene`]).
    fn go(&self, go: Go) -> bool {
        let before = self.view.get();
        let after = view::go(before, go, self.overlay.borrow().is_some(), self.page_count());
        self.show_open_view();
        if after == before {
            return false;
        }
        self.view.set(after);
        let status = self.window.global::<Status>();
        self.window.set_view(match after.front() {
            Front::Scene | Front::Home { .. } => ViewKind::Home,
            Front::Notes => ViewKind::Notes,
            Front::Lists => ViewKind::Lists,
            Front::Settings => ViewKind::Settings,
            Front::Setup => ViewKind::Setup,
        });
        self.window.global::<NotesModel>().set_browsing(after.base() == Base::Notes(NotesShowing::All));
        status.set_scene_shown(after.on_scene());
        status.set_view_front(after.front() == Front::Scene);
        status.set_on_home(matches!(after.front(), Front::Home { .. }));
        status.set_page(after.page() as i32);
        // What belonged to the view left goes with it.
        status.set_capture_menu(false);
        if after.base() != before.base() {
            self.close_context();
        }
        if after.base() != Base::Lists {
            self.window.global::<KeyboardModel>().set_open(false);
        }
        if after.cover() != Cover::None {
            self.window.set_transcript_open(false);
        }
        if self.front_sent.replace(after.front()) != after.front() {
            self.backend.front_changed(after.front());
        }
        self.show_refreshed();
        if after.front() != before.front() {
            self.page_since.set(Instant::now());
        }
        (after.page(), after.on_scene()) != (before.page(), before.on_scene())
    }

    /// The top bar's "Updated 14:32" for the home screen's page in front: when its live program
    /// last ran well (the longest ago, for a page of several programs' cards).
    fn show_refreshed(&self) {
        let at = match self.view.get().front() {
            Front::Home { page } => {
                let live = self.live.borrow();
                let times = self.live_refreshed.borrow();
                let mut pages = live.iter().filter(|(_, p, _)| *p == Placement::Home);
                match pages.nth(page) {
                    Some((id, _, _)) => times.get(id).copied(),
                    None => live.iter().filter(|(_, p, _)| *p == Placement::Card).filter_map(|(id, _, _)| times.get(id).copied()).min_by_key(sortable),
                }
            }
            Front::Scene | Front::Notes | Front::Lists | Front::Settings | Front::Setup => None,
        };
        let text = at.map(|at| format_refreshed(&at, self.backend.local_time().as_ref(), self.settings.borrow().time.clock_24h)).unwrap_or_default();
        self.window.global::<Status>().set_refreshed(text.into());
    }

    /// The question in front, if any ([`view::prompt`]).
    fn show_prompt(&self) {
        let status = self.window.global::<Status>();
        status.set_prompt(view::prompt(status.get_ringing().row_count() > 0, self.ask.borrow().is_some(), self.stop_asked.get()));
    }

    /// The top bar's buttons for the open view: whether there is one, and what it is.
    fn show_open_view(&self) {
        let origin = self.overlay.borrow().as_ref().map(|v| v.origin);
        let status = self.window.global::<Status>();
        status.set_view_open(origin.is_some());
        status.set_view_saved(matches!(origin, Some(Origin::Saving | Origin::Saved { .. })));
        status.set_view_test(origin == Some(Origin::TestRound));
    }

    /// Makes `scene` the open view, in front, in place of the one before.
    fn open_view(&self, scene: Scene, origin: Origin) {
        scene_view::restart_countdowns(&scene, &mut self.countdowns.borrow_mut());
        *self.overlay.borrow_mut() = Some(OpenView { scene, origin });
        self.go(Go::Scene);
        self.render_scene();
    }

    /// The top bar's bookmark: keeps the open view, if it isn't kept yet.
    fn save_view(&self) {
        let scene = match self.overlay.borrow_mut().as_mut() {
            Some(open) if open.origin == Origin::Unsaved => {
                open.origin = Origin::Saving;
                open.scene.clone()
            }
            _ => return,
        };
        self.show_open_view();
        self.backend.view_action(ViewAction::Save(Box::new(scene)));
    }

    /// The top bar's ✕: closes the open view, leaving the page behind it.
    fn close_view(&self) {
        self.dismiss_scene();
        self.render_scene();
    }

    /// What the canvas shows ([`voice_core::live::on_screen`]): the open view when it's in
    /// front, else the home screen's page.
    fn compose_canvas(&self) -> Scene {
        // The scene or a page may be gone.
        self.go(Go::Settle);
        let view = self.view.get();
        self.window.global::<Status>().set_pages(self.page_count() as i32);
        let live = self.live.borrow();
        let live: Vec<(Placement, &Scene)> = live.iter().map(|(_, p, s)| (*p, s)).collect();
        let overlay = self.overlay.borrow();
        voice_core::live::on_screen(overlay.as_ref().filter(|_| view.on_scene()).map(|v| &v.scene), &self.home.borrow(), &live, view.page())
    }

    /// Closes the open view (the caller redraws the canvas); the backend is told.
    fn dismiss_scene(&self) {
        if self.overlay.borrow_mut().take().is_some() {
            self.backend.scene_dismissed();
        }
    }

    /// Turns to the page of the live program asked for, once it has a scene; whether it did.
    fn turn_to_live(&self) -> bool {
        let live = self.live.borrow();
        let mut turn_to = self.turn_to.borrow_mut();
        let Some(index) = turn_to.as_ref().and_then(|id| live.iter().position(|(i, _, _)| i == id)) else { return false };
        *turn_to = None;
        // Its own page, or the one after the programs' pages, where the cards are.
        let before = if live[index].1 == Placement::Home { &live[..index] } else { &live[..] };
        let page = before.iter().filter(|(_, p, _)| *p == Placement::Home).count();
        drop(live);
        self.go(Go::Page(page));
        true
    }

    /// Puts the programs' scenes in the order the programs are listed in (which is the order
    /// of their pages); whether that changed it.
    fn order_live(&self) -> bool {
        let rows = self.live_rows.borrow();
        let mut live = self.live.borrow_mut();
        let at = |id: &String| rows.iter().position(|r| r.id == *id).unwrap_or(usize::MAX);
        if live.is_sorted_by_key(|(id, _, _)| at(id)) {
            return false;
        }
        live.sort_by_key(|(id, _, _)| at(id));
        true
    }

    /// The browse screen (the top bar's button), on the section it last showed.
    fn show_lists(&self) {
        self.go(Go::Lists);
        self.backend.refresh_lists();
        self.render_lists();
    }

    /// The home screen, turned to a live program: its page once its scene is there, and the
    /// page last shown until then. The open view stays open, behind it.
    fn show_live(&self, id: String) {
        *self.turn_to.borrow_mut() = Some(id);
        if !self.turn_to_live() {
            self.go(Go::Page(self.view.get().page()));
        }
        self.render_scene();
    }

    /// The Home button ([`Go::HomeButton`]): between the open view and the page behind it.
    fn go_home(&self) {
        if self.go(Go::HomeButton) {
            self.render_scene();
        }
    }

    /// A swipe across the home screen: the page after (1) or before (-1), if there is one.
    fn turn_page(&self, by: i32) {
        if self.go(Go::Turn(by)) {
            self.render_scene();
        }
    }

    fn render_scene(&self) {
        self.canvas_changed();
        *self.canvas.borrow_mut() = self.compose_canvas();
        let style = self.scene_style();
        self.drawn_style.set(Some((self.window.global::<Theme>().get_dark(), style.custom_colors)));
        let now_s = self.now_s();
        let (cards, height) = self.with_scene(|scene| scene_view::cards(scene, now_s, &mut self.shown.borrow_mut(), &style));
        self.with_scene(|scene| scene_view::anchor_countdowns(scene, &self.shown.borrow(), now_s, &mut self.countdowns.borrow_mut()));
        self.window.set_cards(cards);
        self.window.set_cards_height(height);
        self.show_refreshed();
        // Restarted by each new scene: only the latest one's charts are drawn.
        self.plot_timer.start(slint::TimerMode::SingleShot, PLOT_AFTER, || with_app(App::plot_charts));
    }

    fn plot_charts(&self) {
        if !self.canvas_seen() {
            self.plots_missing.set(true);
            return;
        }
        let style = self.scene_style();
        let all = self.with_scene(|scene| scene_view::plot_charts(scene, &self.shown.borrow(), &style));
        self.plots_missing.set(!all);
    }

    /// Whether the canvas can be seen: the screen is on (dimmed counts) and no other screen
    /// covers it. Charts' plots are only kept while it can.
    fn canvas_seen(&self) -> bool {
        self.power.get() != ScreenPower::Off && matches!(self.view.get().front(), Front::Scene | Front::Home { .. })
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
                surface: rgb(theme.get_surface()),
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

    /// Today's date, once the clock is set.
    fn today(&self) -> Option<LocalDate> {
        let t = self.backend.local_time()?;
        LocalDate::new(u16::try_from(t.year).ok()?, t.month, t.day)
    }

    /// Fills the notes screen from the current notes and section.
    fn render_notes(&self) {
        let model = self.window.global::<NotesModel>();
        let status = self.window.global::<Status>();
        let notes = self.notes.borrow();
        status.set_notes_available(notes.is_some());
        if let Some(shown) = notes.as_ref() {
            let mut page = self.notes_page.borrow_mut();
            let r = notes_view::render(&shown.notes, &mut page, shown.state, self.today());
            *self.notes_pages.borrow_mut() = r.pages;
            model.set_title(sanitize(&shown.title, false).as_ref().into());
            model.set_status(sanitize(&shown.status, false).as_ref().into());
            model.set_phase(match shown.state {
                NotesState::Taking => NotesPhase::Taking,
                NotesState::Finishing => NotesPhase::Finishing,
                NotesState::Done => NotesPhase::Done,
            });
            model.set_tabs(ModelRc::new(VecModel::from(r.tabs)));
            model.set_sections(ModelRc::new(VecModel::from(r.topics)));
            model.set_selected(r.selected);
            model.set_lines(ModelRc::new(VecModel::from(r.lines)));
        }
    }

    /// Opens the context sheet on a session's to-do or decision and asks the device what was
    /// said around it (`UiEvent::NoteContext` fills it in).
    fn show_context(&self, id: String, noted: Noted, text: &str) {
        let model = self.window.global::<ContextModel>();
        model.set_kind(match noted {
            Noted::Todo(_) => "To-do".into(),
            Noted::Decision(_) => "Decision".into(),
        });
        model.set_text(sanitize(text, false).as_ref().into());
        model.set_detail("".into());
        model.set_message("Looking for what was said…".into());
        model.set_lines(ModelRc::new(VecModel::from(Vec::<ContextLine>::new())));
        model.set_open(true);
        *self.context.borrow_mut() = Some((id.clone(), noted));
        self.backend.notes_action(NotesAction::Context { id, noted });
    }

    fn close_context(&self) {
        self.context.borrow_mut().take();
        self.window.global::<ContextModel>().set_open(false);
    }

    fn render_lists(&self) {
        if self.view.get().base() == Base::Lists {
            let model = self.window.global::<ListsModel>();
            let r = lists_view::render(
                &self.lists.borrow(),
                &self.reminders.borrow(),
                &self.live_rows.borrow(),
                &self.saved_views.borrow(),
                &mut self.lists_section.borrow_mut(),
                self.lists_loaded.get(),
                self.today(),
                self.settings.borrow().assistant.wake_word,
                self.lists_grouping.get(),
            );
            model.set_sections(ModelRc::new(VecModel::from(r.sections)));
            model.set_selected(r.selected);
            model.set_section_kind(r.kind);
            model.set_items(ModelRc::new(VecModel::from(r.items)));
            model.set_groupable(r.groupable);
            model.set_grouping(self.lists_grouping.get().label().into());
            model.set_reminders(ModelRc::new(VecModel::from(r.reminders)));
            model.set_live(ModelRc::new(VecModel::from(r.live)));
            // Left alone when nothing changed: a row keeps its armed Delete through a refresh.
            if !model.get_views().iter().eq(r.views.iter().cloned()) {
                model.set_views(ModelRc::new(VecModel::from(r.views)));
            }
            model.set_message(r.message.into());
            model.set_available(self.lists_loaded.get());
        }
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
        status.on_ask_stop_capture(on(|app| {
            app.stop_asked.set(true);
            app.show_prompt();
        }));
        status.on_keep_capture(on(|app| {
            app.stop_asked.set(false);
            app.show_prompt();
        }));
        status.on_stop_capture(on(|app| {
            app.stop_asked.set(false);
            app.show_prompt();
            app.backend.stop_capture();
        }));
        let weak = Rc::downgrade(self);
        status.on_answer(move |ok| {
            if let Some(app) = weak.upgrade() {
                let asked = app.ask.borrow_mut().take();
                app.show_prompt();
                if let Some(question) = asked {
                    app.backend.answer(question.id, ok);
                }
            }
        });
        status.on_dismiss_timers(on(|app| {
            app.window.global::<Status>().set_ringing(ModelRc::default());
            app.show_prompt();
            app.backend.dismiss_timers();
        }));
        status.on_show_notes(on(|app| {
            app.go(Go::Notes(NotesShowing::Session { from_all: false }));
            app.render_notes();
        }));
        status.on_go_home(on(|app| app.go_home()));
        status.on_save_view(on(|app| app.save_view()));
        status.on_close_view(on(|app| app.close_view()));
        status.on_show_lists(on(|app| app.show_lists()));
        let lists_model = self.window.global::<ListsModel>();
        lists_model.on_close(on(|app| {
            app.go(Go::CloseLists);
        }));
        let weak = Rc::downgrade(self);
        lists_model.on_select(move |i| {
            if let Some(app) = weak.upgrade() {
                let picked = lists_view::picked(&app.lists.borrow(), i as usize);
                match picked {
                    Picked::Section(shown) => *app.lists_section.borrow_mut() = shown,
                    Picked::Notes => app.backend.list_notes(app.session_pages.borrow_mut().first()),
                }
                app.render_lists();
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_open_view(move |id| {
            if let Some(app) = weak.upgrade() {
                app.backend.view_action(ViewAction::Open(id as u32));
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_delete_view(move |id| {
            if let Some(app) = weak.upgrade() {
                app.backend.view_action(ViewAction::Delete(id as u32));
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
        lists_model.on_show_context(move |id| {
            let Some(app) = weak.upgrade() else { return };
            let item = app.shown_list().and_then(|name| {
                let lists = app.lists.borrow();
                let item = lists.get(&name).ok()?.items.iter().find(|it| it.id as i32 == id)?;
                Some((item.from.clone()?, item.text.clone()))
            });
            if let Some((from, text)) = item {
                app.show_context(from.session, Noted::Todo(from.todo), &text);
            }
        });
        lists_model.on_group_next(on(|app| {
            app.lists_grouping.set(app.lists_grouping.get().next());
            app.render_lists();
        }));
        self.window.global::<ContextModel>().on_close(on(|app| app.close_context()));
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
        lists_model.on_live_show(move |id| {
            if let Some(app) = weak.upgrade() {
                app.show_live(id.to_string());
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_turn_pages_next(move || {
            if let Some(app) = weak.upgrade() {
                app.change(Change::TurnPages, |s| s.display.turn_pages = s.display.turn_pages.next_choice());
                app.apply_settings();
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_live_place(move |id, place| {
            if let Some(app) = weak.upgrade() {
                let place = match place {
                    0 => Place::Card,
                    1 => Place::Page,
                    _ => Place::FirstPage,
                };
                app.backend.live_action(LiveAction::Place(id.to_string(), place));
            }
        });
        let weak = Rc::downgrade(self);
        lists_model.on_live_move(move |id, earlier| {
            if let Some(app) = weak.upgrade() {
                let toward = if earlier { Toward::Earlier } else { Toward::Later };
                app.backend.live_action(LiveAction::Move(id.to_string(), toward));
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
                (3, _) => app.backend.view_action(ViewAction::Rename { id: keyboard.get_item_id() as u32, name: text }),
                _ => {}
            }
        });
        let notes_model = self.window.global::<NotesModel>();
        notes_model.on_browse(on(|app| app.backend.list_notes(app.session_pages.borrow_mut().first())));
        notes_model.on_older_sessions(on(|app| {
            let start = app.session_pages.borrow_mut().older();
            if let Some(start) = start {
                app.backend.list_notes(start);
            }
        }));
        notes_model.on_newer_sessions(on(|app| {
            let start = app.session_pages.borrow_mut().newer();
            if let Some(start) = start {
                app.backend.list_notes(start);
            }
        }));
        notes_model.on_stop(on(|app| app.backend.stop_capture()));
        let weak = Rc::downgrade(self);
        notes_model.on_track_todo(move |i, on| {
            if let Some(app) = weak.upgrade()
                && let Ok(todo) = usize::try_from(i)
                && let Some(id) = app.notes.borrow().as_ref().map(|n| n.id.clone())
            {
                app.backend.notes_action(NotesAction::Track { id, todo, on });
            }
        });
        let weak = Rc::downgrade(self);
        notes_model.on_show_todo(move |i| {
            let Some(app) = weak.upgrade() else { return };
            let found = app.notes.borrow().as_ref().and_then(|n| {
                let todo = usize::try_from(i).ok()?;
                Some((n.id.clone(), Noted::Todo(todo), n.notes.todo_items().get(todo)?.1.text.clone()))
            });
            if let Some((id, noted, text)) = found {
                app.show_context(id, noted, &text);
            }
        });
        let weak = Rc::downgrade(self);
        notes_model.on_show_decision(move |i| {
            let Some(app) = weak.upgrade() else { return };
            let found = app.notes.borrow().as_ref().and_then(|n| {
                let decision = usize::try_from(i).ok()?;
                Some((n.id.clone(), Noted::Decision(decision), n.notes.decisions().nth(decision)?.1.clone()))
            });
            if let Some((id, noted, text)) = found {
                app.show_context(id, noted, &text);
            }
        });
        let weak = Rc::downgrade(self);
        notes_model.on_delete_session(move |id| {
            if let Some(app) = weak.upgrade() {
                // Notes kept for "back to them" are gone with the session.
                let shown = app.notes.borrow().as_ref().is_some_and(|n| n.id == id.as_str());
                if shown {
                    *app.notes.borrow_mut() = None;
                }
                let page = app.session_pages.borrow().current();
                app.backend.notes_action(NotesAction::Delete { id: id.to_string(), page });
            }
        });
        notes_model.on_close(on(|app| {
            let from_all = app.view.get().base() == Base::Notes(NotesShowing::Session { from_all: true });
            app.go(Go::CloseNotes);
            if from_all {
                // Back to the same page of All notes (asked again: a title may have changed).
                let start = app.session_pages.borrow().current();
                app.backend.list_notes(start);
            }
            app.render_notes();
        }));
        let weak = Rc::downgrade(self);
        notes_model.on_select(move |i| {
            if let Some(app) = weak.upgrade() {
                let page = usize::try_from(i).ok().and_then(|i| app.notes_pages.borrow().get(i).cloned());
                if let Some(page) = page {
                    *app.notes_page.borrow_mut() = page;
                    app.render_notes();
                }
            }
        });
        let weak = Rc::downgrade(self);
        notes_model.on_open_session(move |id| {
            if let Some(app) = weak.upgrade() {
                app.go(Go::Notes(NotesShowing::Session { from_all: true }));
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
            app.go(Go::Settings);
        }));
        status.on_show_problems(on(|app| {
            app.go(Go::Settings);
            app.window.global::<SettingsModel>().set_section(4);
        }));
        let weak = Rc::downgrade(self);
        status.on_talk_down(move |active| {
            if let Some(app) = weak.upgrade() {
                app.talk_down(active);
            }
        });
        status.on_talk_up(on(|app| app.talk_up()));
        status.on_interrupt(on(|app| app.backend.interrupt()));

        let actions = self.window.global::<CanvasActions>();
        let weak = Rc::downgrade(self);
        actions.on_page_swiped(move |by| {
            if let Some(app) = weak.upgrade() {
                app.turn_page(by);
            }
        });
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
        let weak = Rc::downgrade(self);
        actions.on_item_tapped(move |index, item| {
            if let Some(app) = weak.upgrade() {
                app.current_widget(index, |w, _| app.backend.widget_input(w, WidgetInput::ItemTapped { item: item as usize }));
            }
        });

        let model = self.window.global::<SettingsModel>();
        model.on_close(on(|app| {
            app.go(Go::CloseSettings);
        }));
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
            if let Some(app) = weak.upgrade()
                && let Some(&minutes) = SleepAfter::CHOICES.get(i as usize)
            {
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
        model.on_web_new_mcp_token(on(|app| app.backend.new_mcp_token()));
        let weak = Rc::downgrade(self);
        model.on_web_mcp_changed(move |enabled| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::WebMcp, |s| s.web.mcp = enabled);
            }
        });
        let weak = Rc::downgrade(self);
        model.on_night_changed(move |enabled| {
            if let Some(app) = weak.upgrade() {
                app.change(Change::NightMode, |s| s.display.night.enabled = enabled);
            }
        });
        let weak = Rc::downgrade(self);
        model.on_night_screen_chosen(move |i| {
            if let Some(app) = weak.upgrade() {
                let screen = if i == 1 { NightScreen::Off } else { NightScreen::Dim };
                app.change(Change::NightScreen, |s| s.display.night.screen = screen);
            }
        });
        let weak = Rc::downgrade(self);
        model.on_wake_word_changed(move |on| {
            if let Some(app) = weak.upgrade() {
                let wake = if on { WakeWord::On } else { WakeWord::Off };
                app.change(Change::WakeWord, |s| s.assistant.wake_word = wake);
                app.show_idle_hint();
                app.render_lists();
            }
        });
        let weak = Rc::downgrade(self);
        model.on_after_answer_chosen(move |i| {
            if let Some(app) = weak.upgrade() {
                let after = match i {
                    1 => AfterAnswer::Question,
                    2 => AfterAnswer::Wait,
                    _ => AfterAnswer::Listen,
                };
                app.change(Change::AfterAnswer, |s| s.assistant.after_answer = after);
            }
        });
        self.window.global::<Setup>().on_cancel(on(|app| app.backend.cancel_setup()));
    }

    fn idle_hint(&self) -> &'static str {
        idle_hint(self.settings.borrow().assistant.wake_word)
    }

    /// Puts the idle hint (for the wake word setting) where it shows.
    fn show_idle_hint(&self) {
        let status = self.window.global::<Status>();
        status.set_idle_hint(self.idle_hint().into());
        if status.get_assistant() == AssistantState::Idle && status.get_line_speaker() == Speaker::Notice {
            self.set_line(Speaker::Notice, self.idle_hint());
        }
    }

    /// The microphone went down: a hold listens at once, unless the assistant is active, when it
    /// waits to see whether this is a tap (stop) or a hold (talk).
    fn talk_down(self: &Rc<Self>, active: bool) {
        let (press, step) = talk_down(active, Instant::now());
        self.talk_press.set(press);
        self.press_step(step);
        if matches!(press, TalkPress::Pending { .. }) {
            let weak = Rc::downgrade(self);
            self.talk_timer.start(slint::TimerMode::SingleShot, TAP_MAX, move || {
                if let Some(app) = weak.upgrade() {
                    let (press, step) = talk_held_on(app.talk_press.get());
                    app.talk_press.set(press);
                    app.press_step(step);
                }
            });
        }
    }

    fn talk_up(&self) {
        self.talk_timer.stop();
        let step = talk_up(self.talk_press.replace(TalkPress::Up), Instant::now());
        self.window.global::<Status>().set_holding(false);
        self.press_step(step);
    }

    fn press_step(&self, step: PressStep) {
        match step {
            PressStep::Talk(talk) => {
                self.window.global::<Status>().set_holding(talk == Talk::Hold);
                self.backend.talk(talk);
            }
            PressStep::Stop => self.backend.interrupt(),
            PressStep::Nothing => {}
        }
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
        if let WebStatus::Serving { url, ip_url, token, mcp_token, fingerprint } = status {
            model.set_web_mcp_token(mcp_token.unwrap_or_default().into());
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
        self.window.global::<ListsModel>().set_turn_pages(settings.display.turn_pages.text().into());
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
        model.set_web_mcp(settings.web.mcp);
        model.set_night_enabled(settings.display.night.enabled);
        model.set_night_screen(i32::from(settings.display.night.screen == NightScreen::Off));
        model.set_wake_word(settings.assistant.wake_word == WakeWord::On);
        model.set_after_answer(match settings.assistant.after_answer {
            AfterAnswer::Listen => 0,
            AfterAnswer::Question => 1,
            AfterAnswer::Wait => 2,
        });
        self.window.global::<Status>().set_idle_hint(idle_hint(settings.assistant.wake_word).into());
        model.set_night_hours(format!("{} to {}", settings.display.night.from.as_str(), settings.display.night.to.as_str()).into());

        // Each role: its model, the id it asks for, and the provider it's on.
        fn role(name: &str, id: Option<&voice_core::settings::Identifier>, provider: &voice_core::settings::Provider) -> SharedString {
            format!("{name} ({} on {})", id.map_or("server default", |m| m.as_str()), provider.name.as_str()).into()
        }
        let unset = || SharedString::from("Not set");
        let chat = settings.chat();
        let rows = vec![
            ItemData { text: "Chat".into(), detail: chat.map_or_else(unset, |r| role(r.model.name.as_str(), r.model.model.as_ref(), r.provider)), checked: false },
            ItemData {
                text: "Quick checks".into(),
                detail: settings.checks().map_or_else(unset, |r| role(r.model.name.as_str(), r.model.model.as_ref(), r.provider)),
                checked: false,
            },
            ItemData {
                text: "Speech to text".into(),
                detail: settings.speech_to_text().map_or_else(unset, |r| role(r.model.name.as_str(), r.model.model.as_ref(), r.provider)),
                checked: false,
            },
            ItemData {
                text: "Text to speech".into(),
                detail: settings.text_to_speech().map_or_else(unset, |r| role(r.model.name.as_str(), r.model.model.as_ref(), r.provider)),
                checked: false,
            },
            ItemData {
                text: "Generation".into(),
                detail: chat.map_or_else(String::new, |r| generation(&r.model.options, r.provider.timeout_s.get(), settings.assistant.max_tool_rounds.get())).into(),
                checked: false,
            },
            ItemData { text: "Providers".into(), detail: settings.providers.len().to_string().into(), checked: false },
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
                self.go(Go::Setup);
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
                self.go(Go::CloseSetup);
            }
        }
    }
}

/// The chat options in one line, e.g. "temperature 0.7, max 300 tokens, timeout 60 s".
fn generation(options: &voice_core::settings::RequestOptions, timeout_s: u16, tool_rounds: u8) -> String {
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
    if !options.stop.get().is_empty() {
        parts.push(format!("{} stop sequences", options.stop.get().len()));
    }
    if options.chat_template_kwargs.is_some() || options.extra_params.is_some() {
        parts.push("extra parameters".into());
    }
    parts.push(format!("timeout {timeout_s} s"));
    parts.push(match tool_rounds {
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

/// "Updated 14:32", with the day when it wasn't today ("Updated 12 Nov 14:32").
fn format_refreshed(at: &LocalTime, now: Option<&LocalTime>, clock_24h: bool) -> String {
    let time = format_time(at, clock_24h);
    if now.is_none_or(|now| (now.year, now.month, now.day) == (at.year, at.month, at.day)) {
        format!("Updated {time}")
    } else {
        let month = MONTHS.get(usize::from(at.month.saturating_sub(1))).copied().unwrap_or("");
        format!("Updated {} {month} {time}", at.day)
    }
}

/// A time as something to order by.
fn sortable(t: &LocalTime) -> (i32, u8, u8, u8, u8) {
    (t.year, t.month, t.day, t.hour, t.minute)
}

fn format_date(t: &LocalTime) -> String {
    let weekday = WEEKDAYS.get(usize::from(t.weekday)).copied().unwrap_or("");
    let month = MONTHS.get(usize::from(t.month.saturating_sub(1))).copied().unwrap_or("");
    format!("{weekday} {} {month}", t.day)
}

/// How long after a touch or a turn with the assistant the pages start turning again.
const TURN_QUIET: Duration = Duration::from_secs(60);

/// Whether the home screen turns to its next page now: the device has been left alone for
/// `quiet_for` and has shown this page for `shown_for`.
fn turns_page(every: TurnPages, quiet_for: Duration, shown_for: Duration) -> bool {
    every.seconds().is_some_and(|s| {
        let every = Duration::from_secs(u64::from(s));
        quiet_for >= every.max(TURN_QUIET) && shown_for >= every
    })
}

/// The screen as screen sleep sees it.
#[derive(Clone, Copy, Debug)]
enum ScreenState {
    /// Asleep: dimmed or off, by night mode or by the agent (`screen_off`, until a touch).
    Asleep { by_agent: bool },
    /// Awake, with nothing happening for `idle_for` (zero while busy).
    Awake { idle_for: Duration },
}

/// What screen sleep does this second.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SleepStep {
    Stay,
    /// Still asleep: the backlight as the night setting says now (it may have changed).
    Power(ScreenPower),
    /// Fall asleep at this backlight.
    Sleep(ScreenPower),
    Wake,
}

/// Screen sleep: the screen stays bright all day; during night mode's hours (`night`, with what
/// an idle screen does then) it sleeps after `sleep_after` idle, and the morning wakes it.
fn sleep_step(screen: ScreenState, night: Option<NightScreen>, sleep_after: SleepAfter) -> SleepStep {
    let power = |screen: NightScreen| match screen {
        NightScreen::Dim => ScreenPower::Dim,
        NightScreen::Off => ScreenPower::Off,
    };
    match (screen, night) {
        (ScreenState::Asleep { by_agent: true }, _) => SleepStep::Stay,
        (ScreenState::Asleep { by_agent: false }, Some(screen)) => SleepStep::Power(power(screen)),
        (ScreenState::Asleep { by_agent: false }, None) => SleepStep::Wake,
        (ScreenState::Awake { .. }, None) => SleepStep::Stay,
        (ScreenState::Awake { idle_for }, Some(screen)) => match sleep_after.minutes() {
            Some(minutes) if idle_for >= Duration::from_secs(u64::from(minutes) * 60) => SleepStep::Sleep(power(screen)),
            _ => SleepStep::Stay,
        },
    }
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
        assert_eq!(format_refreshed(&LocalTime { hour: 14, ..T }, Some(&LocalTime { hour: 16, ..T }), true), "Updated 14:05");
        assert_eq!(format_refreshed(&LocalTime { hour: 14, ..T }, Some(&LocalTime { day: 30, ..T }), true), "Updated 29 Oct 14:05");
        assert_eq!(format_refreshed(&LocalTime { hour: 14, ..T }, None, false), "Updated 2:05 PM");
        assert_eq!(format_date(&T), "Thu 29 Oct");
    }

    #[test]
    fn the_talk_button_taps_and_holds() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        // Idle: listening starts at the press; a quick release is a tap, a long one sends.
        let (press, step) = talk_down(false, t0);
        assert_eq!(step, PressStep::Talk(Talk::Hold));
        assert_eq!(talk_up(press, ms(100)), PressStep::Talk(Talk::Tapped));
        assert_eq!(talk_up(press, ms(2000)), PressStep::Talk(Talk::Send));
        // Active: nothing until it's known; a tap stops.
        let (press, step) = talk_down(true, t0);
        assert_eq!(step, PressStep::Nothing);
        assert_eq!(talk_up(press, ms(150)), PressStep::Stop);
        // Held past a tap: it talks, and letting go soon after still sends (the hold began at the press).
        let (held, step) = talk_held_on(press);
        assert_eq!(step, PressStep::Talk(Talk::Hold));
        assert_eq!(talk_up(held, ms(450)), PressStep::Talk(Talk::Send));
        // The timer after a release, or a stray release, does nothing.
        assert_eq!(talk_held_on(TalkPress::Up), (TalkPress::Up, PressStep::Nothing));
        assert_eq!(talk_up(TalkPress::Up, ms(10)), PressStep::Nothing);
    }

    #[test]
    fn the_screen_only_sleeps_at_night() {
        let ten = SleepAfter::try_from(10).unwrap();
        let idle = |minutes: u64| ScreenState::Awake { idle_for: Duration::from_secs(minutes * 60) };
        // By day it stays bright however long it's idle.
        assert_eq!(sleep_step(idle(600), None, ten), SleepStep::Stay);
        // At night, after the sleep time, as the night setting says.
        assert_eq!(sleep_step(idle(9), Some(NightScreen::Dim), ten), SleepStep::Stay);
        assert_eq!(sleep_step(idle(10), Some(NightScreen::Dim), ten), SleepStep::Sleep(ScreenPower::Dim));
        assert_eq!(sleep_step(idle(10), Some(NightScreen::Off), ten), SleepStep::Sleep(ScreenPower::Off));
        assert_eq!(sleep_step(idle(600), Some(NightScreen::Off), SleepAfter::Never), SleepStep::Stay);
        // Asleep: a changed setting applies, and the morning wakes it.
        let asleep = ScreenState::Asleep { by_agent: false };
        assert_eq!(sleep_step(asleep, Some(NightScreen::Off), ten), SleepStep::Power(ScreenPower::Off));
        assert_eq!(sleep_step(asleep, None, ten), SleepStep::Wake);
        // The agent's screen_off lasts until a touch, day or night.
        let by_agent = ScreenState::Asleep { by_agent: true };
        assert_eq!(sleep_step(by_agent, None, ten), SleepStep::Stay);
        assert_eq!(sleep_step(by_agent, Some(NightScreen::Dim), ten), SleepStep::Stay);
    }

    #[test]
    fn pages_turn_when_the_device_is_left_alone() {
        let secs = Duration::from_secs;
        let every = |s: u16| TurnPages::try_from(s).unwrap();
        assert!(!turns_page(TurnPages::Off, secs(900), secs(900)));
        // Not within a minute of a touch, however often they turn.
        assert!(!turns_page(every(15), secs(59), secs(59)));
        assert!(turns_page(every(15), secs(60), secs(60)));
        // Then each page gets its time.
        assert!(!turns_page(every(15), secs(74), secs(14)));
        assert!(turns_page(every(15), secs(75), secs(15)));
        assert!(!turns_page(every(300), secs(299), secs(299)));
        assert!(turns_page(every(300), secs(300), secs(300)));
    }
}
