//! The 7C's user interface: the Slint components (`ui/*.slint`) and the controller that fills
//! them ([`App`]). The firmware and the desktop simulator both run this crate; they differ only
//! in the Slint platform and in the [`Backend`] that carries out what the UI asks for.
//!
//! Other threads talk to the UI through [`UiHandle::send`] with a [`UiEvent`]; everything else
//! happens on the UI thread.

mod app;
mod chart;
mod events;
mod lists_view;
mod notes_view;
mod qr;
mod scene_view;
mod view;

pub use app::{App, Backend, CanvasView, Change, LocalTime, ScreenPower, WidgetInput};
pub use events::{
    BatteryLevel, CaptureKind, CaptureStatus, Dictation, ListAction, LiveAction, LiveRow, NoteContext, NoteSessionRow, NotesAction, NotesShown, NotesState, Question, ReminderRow, SessionPage, SetupStatus, Talk, Toward, UiEvent, UiHandle, ViewAction, WebStatus,
    WifiStatus,
};
pub use scene_view::probe_data;
pub use view::Front;
pub use slint;

slint::include_modules!();
