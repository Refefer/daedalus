//! Lists (to-dos, groceries, …) in `/sdcard/w7c/lists.json`: edited by the agent's tools, the
//! lists screen, dictation and the notes screen (meeting to-dos), each change saved whole and
//! shown at once. An open item with a due date has a reminder at 9:00 that day, kept in step
//! here: every change goes through [`change`], which cancels and makes them as needed, and tells
//! the notes when one of their to-dos is taken off while still to do.

use std::sync::Mutex;

use voice_core::lists::{Lists, ReminderChanges};
use w7c_ui::{UiEvent, UiHandle};

use crate::board::sdcard;

const FILE: &str = "lists.json";

/// `None` until loaded (a card is needed).
static LISTS: Mutex<Option<Lists>> = Mutex::new(None);

/// Loads the lists (at boot, after the card is mounted).
pub fn load() {
    let loaded = match sdcard::data_file(FILE).and_then(|p| sdcard::read_replaced(&p)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("lists.json didn't read ({e}); keeping it aside and starting empty");
            if let Ok(path) = sdcard::data_file(FILE) {
                std::fs::rename(&path, path.with_extension("bad")).ok();
            }
            Lists::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Lists::default(),
        Err(e) => {
            log::warn!("lists unavailable: {e}");
            return;
        }
    };
    log::info!("{} lists", loaded.iter().count());
    *LISTS.lock().expect("lists") = Some(loaded);
}

/// Sends the lists to the screen (when it opens).
pub fn refresh() {
    if let Some(lists) = LISTS.lock().expect("lists").as_ref() {
        UiHandle.send(UiEvent::Lists(Box::new(lists.clone())));
    }
}

/// Reads the lists.
pub fn read<R>(f: impl FnOnce(&Lists) -> R) -> Result<R, String> {
    LISTS.lock().expect("lists").as_ref().map(f).ok_or_else(|| "lists need the memory card".to_owned())
}

/// Changes the lists; if `f` succeeds they're saved and the screen updates, and if it fails
/// they're as they were (whatever it changed before failing). To-dos from notes that come off
/// while still to do are remembered in their notes as taken off.
pub fn change<R>(f: impl FnOnce(&mut Lists) -> Result<R, String>) -> Result<R, String> {
    change_telling(true, f)
}

/// [`change`] made by the notes themselves (written again, their to-dos moved or gone): what
/// comes off isn't something the user took off, so the notes aren't told.
#[cfg(feature = "dev-console")]
pub fn change_for_notes<R>(f: impl FnOnce(&mut Lists) -> Result<R, String>) -> Result<R, String> {
    change_telling(false, f)
}

fn change_telling<R>(tell_notes: bool, f: impl FnOnce(&mut Lists) -> Result<R, String>) -> Result<R, String> {
    let mut guard = LISTS.lock().expect("lists");
    let lists = guard.as_mut().ok_or("lists need the memory card")?;
    let before = lists.clone();
    let result = match f(lists) {
        Ok(result) => result,
        Err(e) => {
            *lists = before;
            return Err(e);
        }
    };
    if *lists != before {
        let reminders = lists.settle_reminders(&before);
        if let Err(e) = save(lists) {
            *lists = before;
            return Err(e);
        }
        let gone = if tell_notes { lists.dismissed(&before) } else { Vec::new() };
        drop(guard);
        settle(reminders);
        crate::capture::notes::dismissed(gone);
    }
    Ok(result)
}

/// Saves the lists and shows them.
fn save(lists: &Lists) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(lists).unwrap_or_default();
    sdcard::data_file(FILE)
        .and_then(|p| sdcard::write_replacing(&p, &bytes))
        .map_err(|e| format!("saving the lists failed: {e}"))?;
    UiHandle.send(UiEvent::Lists(Box::new(lists.clone())));
    Ok(())
}

/// Cancels the reminders no item needs and makes the ones items need (outside the lists lock:
/// the reminders have their own), then records the new ones on their items.
fn settle(changes: ReminderChanges) {
    for id in changes.cancel {
        crate::reminders::cancel_id(id);
    }
    let mut made = Vec::new();
    for (list, id, text, due) in changes.wanted {
        match crate::reminders::set_due(&text, due) {
            Ok(Some(reminder)) => made.push((list, id, text, reminder)),
            Ok(None) => {}
            Err(e) => log::info!("no reminder for \"{text}\" (due {due}): {e}"),
        }
    }
    if made.is_empty() {
        return;
    }
    let mut guard = LISTS.lock().expect("lists");
    let Some(lists) = guard.as_mut() else { return };
    for (list, id, text, reminder) in made {
        // The same item still (another change may have come in between).
        let same = lists.list_at(list).and_then(|l| l.items.iter().find(|it| it.id == id)).is_some_and(|it| it.text == text);
        if same {
            lists.set_reminder(list, id, Some(reminder));
        } else {
            crate::reminders::cancel_id(reminder);
        }
    }
    if let Err(e) = save(lists) {
        log::warn!("{e}");
    }
}
