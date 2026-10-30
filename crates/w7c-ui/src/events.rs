//! What other threads tell the UI.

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

#[derive(Debug)]
pub enum UiEvent {
    Assistant(AssistantState),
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
    /// Turn the screen off now (the agent's `screen_off` tool).
    ScreenOff,
    Wifi(WifiStatus),
    Battery(Option<BatteryLevel>),
    TimeSynced,
    /// The stored settings changed elsewhere (setup portal, LAN page).
    Settings(Box<Settings>),
    Setup(SetupStatus),
    /// A scene from the agent; `Keep::Home` replaces the idle screen.
    Scene(Box<Scene>),
    /// Back to the home scene (or the standing one).
    ClearScene,
    /// Shown instead of the home scene until replaced or removed (`None`): the live notes.
    Standing(Option<Box<Scene>>),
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
