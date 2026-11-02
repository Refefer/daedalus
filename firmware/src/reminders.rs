//! Reminders at a local date and time (once or repeating), kept in `/sdcard/w7c/reminders.json`
//! so they survive restarts. A thread checks them every few seconds against the local clock; a
//! due one sounds the alarm, wakes the screen and says so. Ones missed while the device was off
//! fire once when it's back (repeating ones then move to their next time).

use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use voice_core::reminders::{LocalDate, LocalDateTime, Reminder, Reminders, Repeat};
use w7c_ui::{ReminderRow, Speaker, UiEvent, UiHandle};

use crate::audio::{Player, clips};
use crate::board::sdcard;
use crate::task::{Stack, spawn};

const FILE: &str = "reminders.json";
const CHECK_EVERY: Duration = Duration::from_secs(10);

/// `None` until loaded (a card is needed).
static REMINDERS: Mutex<Option<Reminders>> = Mutex::new(None);

/// Loads the reminders and starts the thread that fires them.
pub fn start(player: Option<Player>) -> Result<()> {
    let loaded = match sdcard::data_file(FILE).and_then(|p| sdcard::read_replaced(&p)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("reminders.json didn't read ({e}); starting empty");
            Reminders::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Reminders::default(),
        Err(e) => {
            log::warn!("reminders unavailable: {e}");
            return Ok(());
        }
    };
    log::info!("{} reminders", loaded.iter().count());
    *REMINDERS.lock().expect("reminders") = Some(loaded);
    spawn(c"reminders", Core::Core1, 3, Stack::Psram(6 * 1024), move || run(player))?;
    Ok(())
}

/// Now as a reminder time, once the clock is set.
pub fn now() -> Option<LocalDateTime> {
    let t = crate::clock::local_time()?;
    LocalDateTime::new(u16::try_from(t.year).ok()?, t.month, t.day, t.hour, t.minute)
}

fn clock_24h() -> bool {
    crate::settings::current().time.clock_24h
}

/// Runs `f` on the reminders and saves them if it says so.
fn with<R>(f: impl FnOnce(&mut Reminders) -> (R, bool)) -> Result<R, String> {
    let mut guard = REMINDERS.lock().expect("reminders");
    let reminders = guard.as_mut().ok_or("reminders need the memory card")?;
    let (result, changed) = f(reminders);
    if changed {
        notify(reminders);
        save(reminders)?;
    }
    Ok(result)
}

/// Shows the reminders on the lists screen.
fn notify(reminders: &Reminders) {
    let year = now().map_or(0, LocalDateTime::year);
    let rows = reminders
        .iter()
        .map(|r| {
            let mut when = r.at.describe(clock_24h(), year);
            if r.repeat != Repeat::Once {
                when.push_str(", ");
                when.push_str(r.repeat.words());
            }
            ReminderRow { id: r.id, label: r.label.as_str().to_owned(), when }
        })
        .collect();
    UiHandle.send(UiEvent::Reminders(rows));
}

/// Sends the reminders to the screen (when it opens).
pub fn refresh() {
    if let Some(reminders) = REMINDERS.lock().expect("reminders").as_ref() {
        notify(reminders);
    }
}

/// Cancels a reminder from the screen.
pub fn cancel_id(id: u32) {
    if let Err(e) = with(|r| {
        let gone = r.cancel_id(id).is_some();
        (gone, gone)
    }) {
        log::warn!("{e}");
    }
}

fn save(reminders: &Reminders) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(reminders).unwrap_or_default();
    sdcard::data_file(FILE)
        .and_then(|p| sdcard::write_replacing(&p, &bytes))
        .map_err(|e| format!("saving the reminders failed: {e}"))
}

/// Sets a reminder; returns how it reads back ("Call Jessie: Monday, November 2 at 9:00").
pub fn set(label: &str, at: &str, repeat: &str) -> Result<String, String> {
    let now = now().ok_or("the clock isn't set yet")?;
    let at = LocalDateTime::parse(at).ok_or_else(|| format!("{at:?} isn't a date and time like 2026-11-02 09:00"))?;
    let repeat = Repeat::parse(repeat).ok_or("repeat must be once, daily, weekdays or weekly")?;
    with(|r| match r.add(label, at, repeat, now) {
        Ok(added) => (Ok(added.describe(clock_24h(), now.year())), true),
        Err(e) => (Err(e), false),
    })?
}

/// When a list item's due-date reminder sounds.
const DUE_AT: (u8, u8) = (9, 0);

/// Sets the reminder for a list item due on `due` ("Due: <text>" at 9:00 that day); its id.
/// `Ok(None)` when 9:00 that day has already passed (the list shows it as due or overdue).
pub fn set_due(text: &str, due: LocalDate) -> Result<Option<u32>, String> {
    let now = now().ok_or("the clock isn't set yet")?;
    let at = due.at(DUE_AT.0, DUE_AT.1).ok_or("no such time")?;
    if at <= now {
        return Ok(None);
    }
    let label: String = format!("Due: {}", text.split_whitespace().collect::<Vec<_>>().join(" ")).chars().take(60).collect();
    with(|r| match r.add(&label, at, Repeat::Once, now) {
        Ok(added) => (Ok(Some(added.id)), true),
        Err(e) => (Err(e), false),
    })?
}

pub fn cancel(label: &str) -> Result<String, String> {
    with(|r| match r.cancel(label) {
        Ok(gone) => (Ok(gone.label.as_str().to_owned()), true),
        Err(e) => (Err(e), false),
    })?
}

/// One line per reminder, soonest first.
pub fn describe() -> Result<Vec<String>, String> {
    let year = now().map_or(0, LocalDateTime::year);
    with(|r| (r.iter().map(|x| x.describe(clock_24h(), year)).collect(), false))
}

/// The next reminder, for the device status.
pub fn next() -> Option<String> {
    let year = now().map_or(0, LocalDateTime::year);
    REMINDERS.lock().expect("reminders").as_ref()?.next().map(|r| r.describe(clock_24h(), year))
}

fn run(player: Option<Player>) {
    crate::alloc::prefer_psram();
    loop {
        if let Some(now) = now() {
            let fired = with(|r| {
                let fired = r.fire_due(now);
                let changed = !fired.is_empty();
                (fired, changed)
            });
            match fired {
                Ok(fired) => {
                    for reminder in fired {
                        announce(&reminder, now, player.as_ref());
                    }
                }
                Err(e) => log::warn!("{e}"),
            }
        }
        std::thread::sleep(CHECK_EVERY);
    }
}

fn announce(reminder: &Reminder, now: LocalDateTime, player: Option<&Player>) {
    log::info!("reminder {:?} due at {}", reminder.label.as_str(), reminder.at);
    if let Some(player) = player {
        player.play(clips::alarm());
    }
    UiHandle.send(UiEvent::Wake);
    // More than a couple of minutes late: it was missed while the device was off.
    let late = now.minutes_since(reminder.at) > 2;
    let text = if late {
        format!("Reminder: {} (missed, it was for {}).", reminder.label.as_str(), reminder.at.describe(clock_24h(), now.year()))
    } else {
        format!("Reminder: {}.", reminder.label.as_str())
    };
    UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text });
}
