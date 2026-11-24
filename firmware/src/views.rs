//! Saved views: something the assistant showed, kept to look at again. Each is a file,
//! `/sdcard/w7c/views/<id>.json`; the index (names, dates) is read at boot and kept in memory.
//! Saved from the top bar's bookmark or by the agent's `view_save`; a view saved without a name
//! takes its title, else a date until the model has named it (in the background).

use std::path::PathBuf;
use std::sync::Mutex;

use esp_idf_svc::hal::cpu::Core;
use voice_core::chat::build_request_once;
use voice_core::scene::Scene;
use voice_core::views::{self, SavedView, ViewName, Views};
use w7c_ui::{UiEvent, UiHandle};

use crate::agent::api::Api;
use crate::agent::{self, Request};
use crate::board::sdcard;

const DIR: &str = "views";
const NO_CARD: &str = "saved views need the memory card";

/// `None` until loaded (a card is needed).
static VIEWS: Mutex<Option<Views>> = Mutex::new(None);

fn file(id: u32) -> Result<PathBuf, String> {
    let dir = sdcard::data_file(DIR).map_err(|_| NO_CARD.to_owned())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("making the views folder failed: {e}"))?;
    Ok(dir.join(format!("{id}.json")))
}

fn read(id: u32) -> Result<SavedView, String> {
    let bytes = sdcard::read_replaced(&file(id)?).map_err(|e| format!("reading the view failed: {e}"))?;
    SavedView::parse(&String::from_utf8_lossy(&bytes))
}

fn write(id: u32, view: &SavedView) -> Result<(), String> {
    sdcard::write_replacing(&file(id)?, view.to_json().as_bytes()).map_err(|e| format!("saving the view failed: {e}"))
}

/// Keeps a file that can't be listed out of the way (its id is free again).
fn set_aside(id: u32) {
    if let Ok(path) = file(id) {
        std::fs::rename(&path, path.with_extension("bad")).ok();
    }
}

/// Loads the index (at boot, after the card is mounted).
pub fn load() {
    let Ok(dir) = sdcard::data_file(DIR) else {
        log::warn!("saved views unavailable: no memory card");
        return;
    };
    let mut ids: Vec<u32> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                // `.new`: a save that was cut short after the old file went (`read_replaced`).
                let ours = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("new"));
                ours.then(|| path.file_stem()?.to_str()?.parse().ok()).flatten()
            })
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            log::warn!("saved views unavailable: {e}");
            return;
        }
    };
    ids.sort_unstable();
    ids.dedup();
    let rows = ids
        .into_iter()
        .filter_map(|id| match read(id) {
            Ok(view) => Some(view.row(id)),
            Err(e) => {
                log::warn!("saved view {id} didn't read ({e}); keeping it aside");
                set_aside(id);
                None
            }
        })
        .collect();
    let (loaded, left_out) = Views::from_rows(rows);
    for id in left_out {
        log::warn!("saved view {id} has another's name or is one too many; keeping it aside");
        set_aside(id);
    }
    log::info!("{} saved views", loaded.rows().len());
    *VIEWS.lock().expect("views") = Some(loaded);
}

/// Sends the index to the screen (when the browse screen opens).
pub fn refresh() {
    if let Some(views) = VIEWS.lock().expect("views").as_ref() {
        UiHandle.send(UiEvent::Views(views.rows().to_vec()));
    }
}

/// Reads the index.
pub fn index<R>(f: impl FnOnce(&Views) -> R) -> Result<R, String> {
    VIEWS.lock().expect("views").as_ref().map(f).ok_or_else(|| NO_CARD.to_owned())
}

/// The name of saved view `id`, if it's there still.
pub fn name(id: u32) -> Option<ViewName> {
    index(|views| views.get(id).map(|row| row.name.clone())).ok().flatten()
}

/// Saves `scene` as `name` (with a number after it if that's taken), else under its title, else
/// under a date until the model has named it. The screen is told; the agent isn't.
pub fn save(scene: &Scene, name: Option<&str>) -> Result<(u32, ViewName), String> {
    let saved = crate::reminders::now();
    let mut guard = VIEWS.lock().expect("views");
    let views = guard.as_mut().ok_or(NO_CARD)?;
    let (name, provisional) = match name.map(str::to_owned).or_else(|| views::name_from(scene).map(String::from)) {
        Some(name) => (views.free_name(&name)?, false),
        None => (views.free_name(&views::provisional_name(saved))?, true),
    };
    let id = views.add(name.clone(), saved, scene.cards().len())?;
    if let Err(e) = write(id, &SavedView { name: name.clone(), saved, scene: scene.clone() }) {
        views.remove(id);
        return Err(e);
    }
    let rows = views.rows().to_vec();
    drop(guard);
    log::info!("view {id} saved as {:?}", name.as_str());
    UiHandle.send(UiEvent::Views(rows));
    UiHandle.send(UiEvent::ViewSaved { id, name: name.to_string(), scene: Box::new(scene.clone()) });
    if provisional {
        name_later(id, scene.clone(), name.clone());
    }
    Ok((id, name))
}

/// The bookmark on the screen: saves what it shows, and tells the agent, whose view it is.
pub fn save_shown(scene: Scene) {
    match save(&scene, None) {
        Ok((id, _)) => agent::send(Request::ViewSaved { id, scene: Box::new(scene) }),
        Err(e) => {
            log::warn!("saving the view: {e}");
            UiHandle.send(UiEvent::ViewNotSaved(e));
        }
    }
}

/// Background requests aren't stopped by the stop button.
fn never() -> bool {
    false
}

/// Asks the model to name view `id`, and renames it if it still has its `provisional` name.
/// Without an endpoint, or if the request fails, that name stays.
fn name_later(id: u32, scene: Scene, provisional: ViewName) {
    let spawned = crate::task::spawn(c"view-name", Core::Core1, 2, crate::task::Stack::Psram(24 * 1024), move || {
        crate::alloc::prefer_psram();
        match model_name(id, &scene, &provisional) {
            Ok(name) => UiHandle.send(UiEvent::ViewSaved { id, name: name.to_string(), scene: Box::new(scene) }),
            Err(e) => log::info!("view {id} keeps its date for a name: {e}"),
        }
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        log::warn!("naming view {id}: {e:#}");
    }
}

fn model_name(id: u32, scene: &Scene, provisional: &ViewName) -> Result<ViewName, String> {
    let api = Api::new(&crate::settings::current()).map(|api| api.with_cancel(never)).ok_or("no assistant endpoint is set")?;
    let request = build_request_once(api.model_id(), &views::naming_messages(scene), api.options());
    let reply = api.chat_once(&request).map_err(|e| format!("{e:#}"))?;
    let wanted = views::name_in_reply(&reply).ok_or("the model's answer wasn't a name")?;
    if name(id).as_ref() != Some(provisional) {
        return Err("it was renamed or deleted meanwhile".to_owned());
    }
    let free = index(|views| views.free_name(wanted.as_str()))??;
    rename(id, free.as_str())
}

/// Opens saved view `id` on the screen; a test round waiting there is declined. The agent isn't
/// told (the caller does, or is the agent).
pub fn open(id: u32) -> Result<SavedView, String> {
    index(|views| views.get(id).is_some())?.then_some(()).ok_or("that view is gone")?;
    let view = read(id)?;
    crate::live::dismiss_preview();
    UiHandle.send(UiEvent::SavedView { id, scene: Box::new(view.scene.clone()) });
    Ok(view)
}

/// Renames saved view `id`; its name now.
pub fn rename(id: u32, name: &str) -> Result<ViewName, String> {
    let mut guard = VIEWS.lock().expect("views");
    let views = guard.as_mut().ok_or(NO_CARD)?;
    let before = views.get(id).ok_or("that view is gone")?.name.clone();
    let name = views.rename(id, name)?;
    let written = read(id).and_then(|view| write(id, &SavedView { name: name.clone(), ..view }));
    if let Err(e) = written {
        views.rename(id, before.as_str()).ok();
        return Err(e);
    }
    let rows = views.rows().to_vec();
    drop(guard);
    UiHandle.send(UiEvent::Views(rows));
    Ok(name)
}

/// Deletes saved view `id`. If it's the one open, it stays on screen, no longer saved. The agent
/// isn't told (the caller does, or is the agent).
pub fn delete(id: u32) -> Result<ViewName, String> {
    let mut guard = VIEWS.lock().expect("views");
    let views = guard.as_mut().ok_or(NO_CARD)?;
    views.get(id).ok_or("that view is gone")?;
    let path = file(id)?;
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("deleting the view failed: {e}")),
        _ => {}
    }
    std::fs::remove_file(path.with_extension("new")).ok();
    let row = views.remove(id).expect("checked");
    let rows = views.rows().to_vec();
    drop(guard);
    log::info!("view {id} ({:?}) deleted", row.name.as_str());
    UiHandle.send(UiEvent::ViewDeleted { id });
    UiHandle.send(UiEvent::Views(rows));
    Ok(row.name)
}
