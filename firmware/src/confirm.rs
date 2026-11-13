//! On-screen confirmation for what the assistant may not do on its own (an MCP tool that may
//! change or delete something): a dialog with Approve and Cancel over whatever is on screen, and
//! nothing happens without a tap.
//!
//! The asking thread (the agent, mid-turn) waits, so the tap can't go through the agent's queue:
//! the dialog is the UI's own ([`UiEvent::Ask`]), and the UI backend hands its answer straight
//! here ([`answer`]). A scene the model writes can't reach the waiting call: the dialog isn't a
//! scene, and no widget answers it.

use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use w7c_ui::{Question, UiEvent, UiHandle};

/// How long a confirmation waits for a tap.
pub const WAIT: Duration = Duration::from_secs(45);

static PENDING: Mutex<Option<(u32, Sender<bool>)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Approved,
    Declined,
    /// No tap in time, or the wait was cancelled.
    NoAnswer,
}

/// Shows `question` and `detail` with Approve and Cancel, and waits for a tap (or `cancelled`).
pub fn ask(question: &str, detail: &str, cancelled: fn() -> bool) -> Answer {
    // SAFETY: hardware RNG.
    let id = unsafe { sys::esp_random() };
    let (tx, rx) = mpsc::channel();
    *PENDING.lock().expect("confirm lock") = Some((id, tx));
    UiHandle.send(UiEvent::Wake);
    UiHandle.send(UiEvent::Ask(Question { id, title: question.to_owned(), detail: detail.to_owned() }));
    let started = Instant::now();
    let answer = loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(true) => break Answer::Approved,
            Ok(false) => break Answer::Declined,
            Err(RecvTimeoutError::Timeout) if !cancelled() && started.elapsed() < WAIT => {}
            Err(_) => break Answer::NoAnswer,
        }
    };
    PENDING.lock().expect("confirm lock").take();
    UiHandle.send(UiEvent::AskDone { id });
    log::info!("confirmation {question:?}: {answer:?}");
    answer
}

/// Takes the dialog's tap for confirmation `id` (one no longer waited for is ignored).
pub fn answer(id: u32, ok: bool) {
    if let Some((pending, tx)) = PENDING.lock().expect("confirm lock").as_ref()
        && *pending == id
    {
        tx.send(ok).ok();
    }
}

/// Answers the confirmation on screen, if any (the dev console's `/confirm` answers it without
/// a finger on the screen).
#[cfg(feature = "dev-console")]
pub fn answer_pending(ok: bool) -> bool {
    match PENDING.lock().expect("confirm lock").as_ref() {
        Some((_, tx)) => tx.send(ok).is_ok(),
        None => false,
    }
}
