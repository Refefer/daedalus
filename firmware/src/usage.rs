//! The tokens the language models used, by day and model (`voice_core::usage`), kept on the
//! memory card (`usage.json`) and shown in Settings → Assistant and on the web page's Status tab.
//!
//! What a live program's own runs use is counted under the program as well (`usage-live.json`):
//! the thread running it says so with [`during`], and every answer counted on that thread
//! meanwhile (its `ask()` and `agent()`, and the checks made for it) is the program's. The lists
//! screen and the web page's Tools tab show it with the program.

use std::cell::RefCell;
use std::sync::Mutex;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use voice_core::usage::{ByProgram, Ledger, Spent, Summary, Totals, Used};
use w7c_ui::{UiEvent, UiHandle};

use crate::board::sdcard;

const FILE: &str = "usage.json";
const LIVE_FILE: &str = "usage-live.json";

static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);
static BY_PROGRAM: Mutex<Option<ByProgram>> = Mutex::new(None);

thread_local! {
    /// The live program this thread is running, and whether it has used a model since.
    static RUNNING: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
}

/// A file that doesn't read starts anew.
fn read<T: DeserializeOwned + Default>(file: &str) -> T {
    sdcard::data_file(file)
        .and_then(|path| sdcard::read_replaced(&path))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| log::warn!("{file}: {e}; starting anew")).ok())
        .unwrap_or_default()
}

fn write<T: Serialize>(file: &str, counts: &T) {
    let saved = serde_json::to_vec(counts)
        .map_err(std::io::Error::other)
        .and_then(|bytes| sdcard::write_replacing(&sdcard::data_file(file)?, &bytes));
    if let Err(e) = saved {
        log::warn!("saving {file}: {e}");
    }
}

/// Loads the counts (at boot, after the card is mounted).
pub fn load() {
    *LEDGER.lock().expect("usage lock") = Some(read(FILE));
    *BY_PROGRAM.lock().expect("usage lock") = Some(read(LIVE_FILE));
    UiHandle.send(UiEvent::Usage(rows()));
}

/// While it lives, the answers counted on this thread are also the live program's (its id).
pub struct Running(());

/// This thread runs the live program `program` until the result is dropped.
pub fn during(program: &str) -> Running {
    RUNNING.set(Some((program.to_owned(), false)));
    Running(())
}

impl Drop for Running {
    fn drop(&mut self) {
        // Its row on the lists screen shows the tokens.
        if RUNNING.take().is_some_and(|(_, used)| used) {
            crate::live::refresh();
        }
    }
}

fn today() -> Option<String> {
    crate::clock::local_time().map(|t| format!("{:04}-{:02}-{:02}", t.year, t.month, t.day))
}

/// Adds one answer's tokens to today's count for `model` (its name in the settings).
pub fn record(model: &str, used: Used) {
    // Without the date there is no day to count it under (the clock is set soon after Wi-Fi).
    let Some(day) = today() else { return };
    {
        let mut guard = LEDGER.lock().expect("usage lock");
        let ledger = guard.get_or_insert_with(Ledger::default);
        ledger.add(&day, model, used);
        write(FILE, ledger);
    }
    RUNNING.with_borrow_mut(|running| {
        if let Some((program, counted)) = running {
            let mut guard = BY_PROGRAM.lock().expect("usage lock");
            let programs = guard.get_or_insert_with(ByProgram::default);
            programs.add(program, &day, model, used);
            write(LIVE_FILE, programs);
            *counted = true;
        }
    });
    UiHandle.send(UiEvent::Usage(rows()));
}

/// What a live program's runs used, today and over the days kept; `None` when nothing was
/// counted for it.
pub fn of_program(id: &str) -> Option<Totals> {
    let settings = crate::settings::current();
    let today = today().unwrap_or_default();
    let guard = BY_PROGRAM.lock().expect("usage lock");
    let ledger = guard.as_ref()?.of(id)?;
    Some(ledger.totals(&today, |model| settings.language_models.iter().find(|m| m.name.as_str() == model).and_then(|m| m.price())))
}

/// A deleted program's counts go with it.
pub fn forget_program(id: &str) {
    let mut guard = BY_PROGRAM.lock().expect("usage lock");
    if let Some(programs) = guard.as_mut()
        && programs.forget(id)
    {
        write(LIVE_FILE, programs);
    }
}

/// For the web page: the numbers, and `text` as the page shows them.
pub fn spent_json(spent: &Spent) -> Value {
    let t = &spent.tokens;
    json!({ "input": t.input, "output": t.output, "requests": t.requests, "estimated": t.estimated, "cost": spent.cost, "text": spent.describe() })
}

/// Each model's tokens with its price, and the first day kept.
fn summary() -> (Vec<(Summary, Option<(f64, f64)>)>, Option<String>) {
    let settings = crate::settings::current();
    let today = today().unwrap_or_default();
    let guard = LEDGER.lock().expect("usage lock");
    let Some(ledger) = guard.as_ref() else { return (Vec::new(), None) };
    let priced = ledger
        .summary(&today)
        .into_iter()
        .map(|s| {
            let price = settings.language_models.iter().find(|m| m.name.as_str() == s.model).and_then(|m| m.price());
            (s, price)
        })
        .collect();
    (priced, ledger.since().map(str::to_owned))
}

/// Rows for Settings → Assistant, tokens and (cost) today and over the days kept: the screen has room for the three models used most (the
/// web page's Status tab has them all, in full).
fn rows() -> Vec<(String, String)> {
    let (mut models, _) = summary();
    if models.is_empty() {
        return vec![("Tokens used".into(), "None counted yet".into())];
    }
    models.sort_by_key(|(s, _)| std::cmp::Reverse(s.kept.input + s.kept.output));
    models.truncate(3);
    models.into_iter().map(|(s, price)| (s.model, format!("today {} · month {}", s.today.brief(price), s.kept.brief(price)))).collect()
}

/// For `/api/status`.
pub fn status() -> Value {
    let (models, since) = summary();
    json!({
        "since": since,
        "models": models.iter().map(|(s, price)| json!({ "model": s.model, "today": spent_json(&s.today.at(*price)), "kept": spent_json(&s.kept.at(*price)) })).collect::<Vec<_>>(),
    })
}
