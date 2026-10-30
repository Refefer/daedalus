//! Lists (to-dos, groceries, …) in `/sdcard/w7c/lists.json`: edited by the agent's tools, the
//! lists screen and dictation, each change saved whole and shown at once.

use std::sync::Mutex;

use voice_core::lists::Lists;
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

/// Changes the lists; if `f` succeeds they're saved and the screen updates.
pub fn change<R>(f: impl FnOnce(&mut Lists) -> Result<R, String>) -> Result<R, String> {
    let mut guard = LISTS.lock().expect("lists");
    let lists = guard.as_mut().ok_or("lists need the memory card")?;
    let before = lists.clone();
    let result = f(lists)?;
    if *lists != before {
        let bytes = serde_json::to_vec_pretty(&*lists).unwrap_or_default();
        if let Err(e) = sdcard::data_file(FILE).and_then(|p| sdcard::write_replacing(&p, &bytes)) {
            *lists = before;
            return Err(format!("saving the lists failed: {e}"));
        }
        UiHandle.send(UiEvent::Lists(Box::new(lists.clone())));
    }
    Ok(result)
}
