//! What other threads tell the UI.

use voice_core::notes::Notes;
use voice_core::scene::Scene;
use voice_core::settings::Settings;

use crate::{AssistantState, Speaker};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiStatus {
    /// No saved networks, or Wi-Fi is off.
    Off,
    Connecting { ssid: String },
    Connected { ssid: String, rssi: i8, ip: String },
    /// Saved networks exist but none is reachable; the next attempt is due.
    Offline { retry_in_s: u32 },
}

impl WifiStatus {
    /// Signal bars (0–4) when connected.
    pub fn bars(&self) -> Option<u8> {
        match self {
            Self::Connected { rssi, .. } => Some(match rssi {
                -55.. => 4,
                -65..=-56 => 3,
                -75..=-66 => 2,
                -85..=-76 => 1,
                _ => 0,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryLevel {
    pub percent: u8,
    pub charging: bool,
}

/// The first-run (or "add a network") Wi-Fi setup hotspot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupStatus {
    /// The hotspot is up: show how to join it.
    Started { ssid: String, password: String, url: String, closes_in_s: u32 },
    /// Something is happening (e.g. "Trying HomeNet…").
    Progress(String),
    /// The last attempt failed; the hotspot stays up.
    Failed(String),
    /// Connected or cancelled: close the setup screen.
    Closed,
}

/// Where a session's notes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesState {
    /// Being taken (it can be stopped).
    Taking,
    /// Stopped: the last part is being transcribed and the final notes written.
    Finishing,
    /// Final (its to-dos can be added to the To-do list).
    Done,
}

/// One session's notes, for the notes screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotesShown {
    /// The recording's id.
    pub id: String,
    pub title: String,
    /// `Taking notes · 12 min` or when it was.
    pub status: String,
    pub state: NotesState,
    pub notes: Notes,
}

/// Something done to a session's notes on the notes screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotesAction {
    /// Adds these to-dos (positions in `Notes::todo_items`) to the To-do list.
    AddTodos { id: String, picked: Vec<usize> },
    /// Deletes a saved session from the card: its audio, transcript and notes.
    Delete { id: String },
}

/// A saved session in "All notes".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteSessionRow {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// Still being taken or recorded (it can't be deleted).
    pub active: bool,
}

/// What a capture session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    /// Audio to the memory card.
    Recording,
    /// Transcribing and keeping notes (and recording, unless turned off).
    Notes,
}

/// A running capture session, for the top bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureStatus {
    pub kind: CaptureKind,
    /// How long it has run.
    pub elapsed_s: u32,
}

/// The device's web page (settings, recordings, questions).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WebStatus {
    /// Turned off in settings.
    #[default]
    Disabled,
    /// On, waiting for Wi-Fi.
    Offline,
    Serving {
        /// `https://w7c-xxxx.local`
        url: String,
        /// `https://192.168.1.23`
        ip_url: String,
        /// The access token, grouped for reading (`ABCD-EFGH-…`).
        token: String,
        /// The certificate's SHA-256 fingerprint, colon-separated hex.
        fingerprint: String,
    },
}

/// A change made on the lists screen (lists are named, items are by id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListAction {
    Toggle { list: String, id: u32, done: bool },
    Remove { list: String, id: u32 },
    Edit { list: String, id: u32, text: String },
    Add { list: String, text: String },
    NewList { name: String },
}

/// The microphone button, as the controller reads it (`App`'s press handling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Talk {
    /// Pressed and held (or, while the assistant was active, held past a tap): listen until it's
    /// let go, pauses and all.
    Hold,
    /// A quick tap while idle: listen until a pause, as for the wake word.
    Tapped,
    /// Let go after holding: what was said is the question.
    Send,
}

/// Something the assistant may not do without a tap: what, and the details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Names the question in the answer ([`crate::Backend::answer`]).
    pub id: u32,
    pub title: String,
    pub detail: String,
}

/// What a dictated phrase becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dictation {
    /// An item on this list.
    Item(String),
    /// A new list's name.
    NewList,
}

/// A reminder as the lists screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderRow {
    pub id: u32,
    pub label: String,
    /// "Monday, November 2 at 9:00, every weekday".
    pub when: String,
}

/// A live program as the lists screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRow {
    pub id: String,
    pub name: String,
    /// "Every 15 min · as a card · last run ok".
    pub detail: String,
    pub enabled: bool,
    /// The last run failed, or it needs a permission.
    pub failing: bool,
    pub place: voice_core::live::Place,
}

/// What the owner did to a live program on the lists screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveAction {
    Run(String),
    Pause(String),
    Resume(String),
    Delete(String),
    Place(String, voice_core::live::Place),
}

#[derive(Debug)]
pub enum UiEvent {
    Assistant(AssistantState),
    /// What the assistant is doing while it thinks ("Searching for …"), shown where "Thinking"
    /// is; `None`: back to thinking. Cleared when the assistant stops thinking.
    Working(Option<String>),
    /// Microphone level 0..1 while listening.
    MicLevel(f32),
    /// Shows `text` on the conversation line without adding it to the transcript.
    Line { speaker: Speaker, text: String },
    /// Something said: shown on the line and added to the transcript.
    Said { speaker: Speaker, text: String },
    /// Added to the transcript only (e.g. a whole reply whose sentences were shown one by one).
    Transcript { speaker: Speaker, text: String },
    /// Running timers: label and seconds left.
    Timers(Vec<(String, u32)>),
    /// Timers that ran out and are sounding (their labels); empty: none, the alarm is closed.
    Ringing(Vec<String>),
    /// Turn the screen off now (the agent's `screen_off` tool).
    ScreenOff,
    /// Turn the screen on (an alarm or reminder went off).
    Wake,
    /// The lists, after any change.
    Lists(Box<voice_core::lists::Lists>),
    /// The reminders, soonest first.
    Reminders(Vec<ReminderRow>),
    /// The live programs, after any change.
    LivePrograms(Vec<LiveRow>),
    Wifi(WifiStatus),
    Battery(Option<BatteryLevel>),
    TimeSynced,
    /// The stored settings changed elsewhere (setup portal, LAN page).
    Settings(Box<Settings>),
    Setup(SetupStatus),
    /// Asks for a tap before the assistant does something (over whatever is on screen), until
    /// it's answered ([`crate::Backend::answer`]) or taken down.
    Ask(Question),
    /// Takes that question down: answered elsewhere, or nobody tapped in time.
    AskDone { id: u32 },
    /// A scene from the agent; `Keep::Home` replaces the idle screen.
    Scene(Box<Scene>),
    /// Back to the home scene.
    ClearScene,
    /// A live program's scene: the home screen while it runs (`Placement::Home`), or cards after
    /// the home screen's own. Never stored.
    LiveScene { id: String, placement: voice_core::live::Placement, scene: Box<Scene> },
    /// Turn the home screen to a live program (its page, or the page its cards are on), now or
    /// when its first scene comes.
    ShowLive { id: String },
    /// A live program stopped or was removed.
    ClearLive { id: String },
    /// Notes to show: the note taker's as they grow (opening the notes screen when a session
    /// starts), or a session opened from the memory card.
    Notes(Box<NotesShown>),
    /// The sessions with notes on the memory card ("All notes").
    NoteSessions(Vec<NoteSessionRow>),
    /// Rows for Settings → About.
    About(Vec<(String, String)>),
    Web(WebStatus),
    /// A recording or note taking started (or stopped: `None`).
    Capture(Option<CaptureStatus>),
}

/// Sends [`UiEvent`]s to the UI thread from any thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiHandle;

impl UiHandle {
    pub fn send(&self, event: UiEvent) {
        let sent = slint::invoke_from_event_loop(move || crate::app::with_app(|app| app.handle(event)));
        if let Err(e) = sent {
            log::warn!("UI event dropped: {e}");
        }
    }
}
