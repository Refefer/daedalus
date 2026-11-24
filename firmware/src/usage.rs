//! The tokens the language models used, by day and model (`voice_core::usage`), kept on the
//! memory card (`usage.json`) and shown in Settings → Assistant and on the web page's Status tab.

use std::sync::Mutex;

use serde_json::{Value, json};
use voice_core::usage::{Ledger, Summary, Tokens, Used};
use w7c_ui::{UiEvent, UiHandle};

use crate::board::sdcard;

const FILE: &str = "usage.json";

static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);

/// Loads the counts (at boot, after the card is mounted). A file that doesn't read starts anew.
pub fn load() {
    let ledger = sdcard::data_file(FILE)
        .and_then(|path| sdcard::read_replaced(&path))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| log::warn!("{FILE}: {e}; starting anew")).ok())
        .unwrap_or_default();
    *LEDGER.lock().expect("usage lock") = Some(ledger);
    UiHandle.send(UiEvent::Usage(rows()));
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
        let saved = serde_json::to_vec(ledger)
            .map_err(std::io::Error::other)
            .and_then(|bytes| sdcard::write_replacing(&sdcard::data_file(FILE)?, &bytes));
        if let Err(e) = saved {
            log::warn!("saving {FILE}: {e}");
        }
    }
    UiHandle.send(UiEvent::Usage(rows()));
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
    let tokens = |t: &Tokens, price: Option<(f64, f64)>| {
        json!({ "input": t.input, "output": t.output, "requests": t.requests, "estimated": t.estimated, "cost": price.map(|p| t.cost(p)), "text": t.describe(price) })
    };
    json!({
        "since": since,
        "models": models.iter().map(|(s, price)| json!({ "model": s.model, "today": tokens(&s.today, *price), "kept": tokens(&s.kept, *price) })).collect::<Vec<_>>(),
    })
}
