//! On-screen confirmation for what the assistant may not do on its own (an MCP tool that may
//! change or delete something): a card with Approve and Cancel, and nothing happens without a
//! tap.
//!
//! The asking thread (the agent, mid-turn) waits, so the tap can't go through the agent's queue:
//! the buttons name a reserved action carrying a random id, and the UI backend hands the answer
//! straight here ([`answer`]). A scene the model writes can't reach the waiting call: it can't
//! know the id, and it still needs the owner's tap.

use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use serde_json::json;
use voice_core::scene::{Scene, ToolAction};
use w7c_ui::{UiEvent, UiHandle};

/// The action the confirmation buttons carry (no tool has this name).
pub const ACTION: &str = "w7c_confirm";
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
    let button = |label: &str, ok: bool| {
        json!({ "type": "button", "label": label, "action": { "tool": ACTION, "args": { "id": id, "ok": ok } } })
    };
    let scene = json!({
        "title": "Allow this?",
        "keep": "turn",
        "cards": [
            { "span": 4, "title": question, "widgets": [{ "type": "text", "text": detail }] },
            { "span": 2, "widgets": [button("Approve", true)] },
            { "span": 2, "widgets": [button("Cancel", false)] },
        ],
    });
    let scene = match Scene::parse(&scene.to_string()) {
        Ok(scene) => scene,
        Err(e) => {
            log::error!("confirmation card: {e}");
            return Answer::NoAnswer;
        }
    };
    let (tx, rx) = mpsc::channel();
    *PENDING.lock().expect("confirm lock") = Some((id, tx));
    UiHandle.send(UiEvent::Wake);
    UiHandle.send(UiEvent::Scene(Box::new(scene)));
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
    UiHandle.send(UiEvent::ClearScene);
    log::info!("confirmation {question:?}: {answer:?}");
    answer
}

/// Takes a confirmation button's tap; true when `action` was one (handled or stale).
pub fn answer(action: &ToolAction) -> bool {
    if action.tool != ACTION {
        return false;
    }
    let id = action.args.get("id").and_then(serde_json::Value::as_u64);
    let ok = action.args.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
    if let Some((pending, tx)) = PENDING.lock().expect("confirm lock").as_ref()
        && Some(u64::from(*pending)) == id
    {
        tx.send(ok).ok();
    }
    true
}

/// Answers the confirmation on screen, if any (the dev console's `/confirm`, for testing without
/// a finger on the screen).
#[cfg(feature = "dev-console")]
pub fn answer_pending(ok: bool) -> bool {
    match PENDING.lock().expect("confirm lock").as_ref() {
        Some((_, tx)) => tx.send(ok).is_ok(),
        None => false,
    }
}
