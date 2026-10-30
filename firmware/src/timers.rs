//! Countdown timers set by the agent: a shared list and a thread that sleeps until the next one
//! is due, then sounds an alarm and says so on screen. Timers don't survive a reboot.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use esp_idf_svc::hal::cpu::Core;
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::audio::{Player, clips};
use crate::task::{Stack, spawn};

/// Most timers at once.
const MAX: usize = 8;
/// Longest timer.
pub const MAX_SECONDS: u32 = 24 * 3600;

struct Timer {
    label: String,
    due: Instant,
}

static TIMERS: Mutex<Vec<Timer>> = Mutex::new(Vec::new());
static CHANGED: Condvar = Condvar::new();
static PLAYER: OnceLock<Player> = OnceLock::new();

/// Starts the timer thread.
pub fn start(player: Player) -> Result<()> {
    PLAYER.set(player).ok();
    spawn(c"timers", Core::Core0, 3, Stack::Psram(4 * 1024), run)?;
    Ok(())
}

/// Sets (or, for an existing label, resets) a timer.
pub fn set(label: &str, seconds: u32) -> Result<()> {
    let label = label.trim();
    if label.is_empty() || label.len() > 40 {
        bail!("label must be 1-40 characters");
    }
    if seconds == 0 || seconds > MAX_SECONDS {
        bail!("seconds must be 1-{MAX_SECONDS}");
    }
    let mut timers = TIMERS.lock().expect("timers");
    timers.retain(|t| !t.label.eq_ignore_ascii_case(label));
    if timers.len() >= MAX {
        bail!("at most {MAX} timers can run at once");
    }
    timers.push(Timer { label: label.to_owned(), due: Instant::now() + Duration::from_secs(u64::from(seconds)) });
    drop(timers);
    changed();
    Ok(())
}

/// Cancels the timer named `label`; returns whether there was one.
pub fn cancel(label: &str) -> bool {
    let mut timers = TIMERS.lock().expect("timers");
    let before = timers.len();
    timers.retain(|t| !t.label.eq_ignore_ascii_case(label.trim()));
    let removed = timers.len() != before;
    drop(timers);
    if removed {
        changed();
    }
    removed
}

/// Running timers: label and seconds left, soonest first.
pub fn list() -> Vec<(String, u32)> {
    let now = Instant::now();
    let mut timers: Vec<(String, u32)> = TIMERS
        .lock()
        .expect("timers")
        .iter()
        .map(|t| (t.label.clone(), t.due.saturating_duration_since(now).as_secs() as u32))
        .collect();
    timers.sort_by_key(|(_, left)| *left);
    timers
}

fn changed() {
    UiHandle.send(UiEvent::Timers(list()));
    CHANGED.notify_all();
}

fn run() {
    crate::alloc::prefer_psram();
    let mut timers = TIMERS.lock().expect("timers");
    loop {
        let now = Instant::now();
        let (due, waiting): (Vec<Timer>, Vec<Timer>) = std::mem::take(&mut *timers).into_iter().partition(|t| t.due <= now);
        *timers = waiting;
        if !due.is_empty() {
            drop(timers);
            for timer in due {
                log::info!("timer {:?} done", timer.label);
                if let Some(player) = PLAYER.get() {
                    player.play(clips::alarm());
                }
                UiHandle.send(UiEvent::Wake);
                UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("Timer \"{}\" is done.", timer.label) });
            }
            UiHandle.send(UiEvent::Timers(list()));
            timers = TIMERS.lock().expect("timers");
            continue;
        }
        let wait = timers.iter().map(|t| t.due.saturating_duration_since(now)).min().unwrap_or(Duration::from_secs(3600));
        timers = CHANGED.wait_timeout(timers, wait).expect("timers").0;
    }
}
