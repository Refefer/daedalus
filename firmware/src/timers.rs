//! Countdown timers set by the agent: a shared list and a thread that sleeps until the next one
//! is due. A timer that runs out rings: the alarm sounds every few seconds and a card with
//! Dismiss covers the screen, until it's dismissed (or cancelled by voice) or the alarm setting's
//! minutes are up. Timers don't survive a reboot.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use esp_idf_svc::hal::cpu::Core;
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::audio::{Player, clips};
use crate::board::codec::SAMPLE_RATE;
use crate::task::{Stack, spawn};

/// Most timers at once.
const MAX: usize = 8;
/// Longest timer.
pub const MAX_SECONDS: u32 = 24 * 3600;
/// Quiet between one alarm and the next while a timer rings.
const GAP: Duration = Duration::from_secs(4);
/// How soon to try again when the alarm can't sound yet (a conversation, or other audio).
const RETRY: Duration = Duration::from_millis(500);

struct Timer {
    label: String,
    due: Instant,
}

/// A timer that ran out at `since` and hasn't been dismissed.
struct Ringing {
    label: String,
    since: Instant,
}

struct State {
    timers: Vec<Timer>,
    ringing: Vec<Ringing>,
    /// When the alarm next sounds, while something rings; `None`: as soon as it can.
    next_alarm: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { timers: Vec::new(), ringing: Vec::new(), next_alarm: None });
static CHANGED: Condvar = Condvar::new();
static PLAYER: OnceLock<Player> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().expect("timers")
}

/// Starts the timer thread.
pub fn start(player: Player) -> Result<()> {
    PLAYER.set(player).ok();
    spawn(c"timers", Core::Core0, 3, Stack::Psram(4 * 1024), run)?;
    Ok(())
}

/// Sets (or, for an existing label, resets) a timer. One ringing under that label stops.
pub fn set(label: &str, seconds: u32) -> Result<()> {
    let label = label.trim();
    if label.is_empty() || label.len() > 40 {
        bail!("label must be 1-40 characters");
    }
    if seconds == 0 || seconds > MAX_SECONDS {
        bail!("seconds must be 1-{MAX_SECONDS}");
    }
    let mut state = state();
    state.timers.retain(|t| !t.label.eq_ignore_ascii_case(label));
    if state.timers.len() >= MAX {
        bail!("at most {MAX} timers can run at once");
    }
    state.timers.push(Timer { label: label.to_owned(), due: Instant::now() + Duration::from_secs(u64::from(seconds)) });
    let silenced = silence(&mut state, label);
    drop(state);
    changed(silenced);
    Ok(())
}

/// Cancels the timer named `label`, running or ringing; returns whether there was one.
pub fn cancel(label: &str) -> bool {
    let label = label.trim();
    let mut state = state();
    let before = state.timers.len();
    state.timers.retain(|t| !t.label.eq_ignore_ascii_case(label));
    let removed = state.timers.len() != before;
    let silenced = silence(&mut state, label);
    drop(state);
    if removed || silenced {
        changed(silenced);
    }
    removed || silenced
}

/// Stops every timer that's ringing (the alarm card's Dismiss).
pub fn dismiss() {
    let mut state = state();
    let labels: Vec<String> = state.ringing.drain(..).map(|r| r.label).collect();
    drop(state);
    if !labels.is_empty() {
        log::info!("timers {labels:?} dismissed");
        changed(true);
    }
}

/// Removes `label` from the ringing timers; returns whether it was ringing.
fn silence(state: &mut State, label: &str) -> bool {
    let before = state.ringing.len();
    state.ringing.retain(|r| !r.label.eq_ignore_ascii_case(label));
    state.ringing.len() != before
}

/// Running timers: label and seconds left, soonest first.
pub fn list() -> Vec<(String, u32)> {
    let now = Instant::now();
    let mut timers: Vec<(String, u32)> = state()
        .timers
        .iter()
        .map(|t| (t.label.clone(), t.due.saturating_duration_since(now).as_secs() as u32))
        .collect();
    timers.sort_by_key(|(_, left)| *left);
    timers
}

/// Timers that ran out and are still ringing.
pub fn ringing() -> Vec<String> {
    state().ringing.iter().map(|r| r.label.clone()).collect()
}

/// Tells the UI and wakes the thread; `silenced`: the alarm stops now, not after its clip.
fn changed(silenced: bool) {
    UiHandle.send(UiEvent::Timers(list()));
    UiHandle.send(UiEvent::Ringing(ringing()));
    if silenced && state().ringing.is_empty() && !crate::agent::busy() {
        // Nothing else plays outside a conversation but alarms.
        if let Some(player) = PLAYER.get() {
            player.flush();
        }
    }
    CHANGED.notify_all();
}

fn run() {
    crate::alloc::prefer_psram();
    // The clip (about 80 KB) is made each time it sounds rather than kept: it rarely does.
    let alarm_length = Duration::from_millis(clips::alarm().len() as u64 * 1000 / u64::from(SAMPLE_RATE));
    let mut state = state();
    loop {
        let now = Instant::now();
        let ring_for = Duration::from_secs(60 * u64::from(crate::settings::current().audio.alarm_minutes.get()));

        // Timers that ran out start ringing, at once.
        let (due, waiting): (Vec<Timer>, Vec<Timer>) = std::mem::take(&mut state.timers).into_iter().partition(|t| t.due <= now);
        state.timers = waiting;
        if !due.is_empty() && state.ringing.is_empty() {
            state.next_alarm = None;
        }
        let started: Vec<String> = due.into_iter().map(|t| t.label).collect();
        state.ringing.extend(started.iter().map(|label| Ringing { label: label.clone(), since: now }));

        // Ones nobody dismissed stop after the alarm setting's minutes.
        let (expired, still): (Vec<Ringing>, Vec<Ringing>) =
            std::mem::take(&mut state.ringing).into_iter().partition(|r| now.duration_since(r.since) >= ring_for);
        state.ringing = still;

        // Sound the alarm when it's time, unless a conversation is running or something else
        // is playing: then try again shortly.
        let mut sound = false;
        if !state.ringing.is_empty() && state.next_alarm.is_none_or(|at| at <= now) {
            let player = PLAYER.get();
            if !crate::agent::busy() && player.is_some_and(Player::is_idle) {
                sound = true;
                state.next_alarm = Some(now + alarm_length + GAP);
            } else {
                state.next_alarm = Some(now + RETRY);
            }
        }

        if !started.is_empty() || !expired.is_empty() || sound {
            drop(state);
            for label in &started {
                log::info!("timer {label:?} done");
                UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("Timer \"{label}\" is done.") });
            }
            for r in &expired {
                log::info!("timer {:?} stopped ringing after {} min", r.label, ring_for.as_secs() / 60);
                UiHandle.send(UiEvent::Said {
                    speaker: Speaker::Notice,
                    text: format!("Timer \"{}\" rang for {} min; nobody dismissed it.", r.label, ring_for.as_secs() / 60),
                });
            }
            if !started.is_empty() || !expired.is_empty() {
                UiHandle.send(UiEvent::Timers(list()));
                UiHandle.send(UiEvent::Ringing(ringing()));
            }
            if sound && let Some(player) = PLAYER.get() {
                player.play(clips::alarm());
            }
            state = self::state();
            continue;
        }

        let next_due = state.timers.iter().map(|t| t.due).min();
        let next_ring = state.ringing.iter().map(|r| r.since + ring_for).min();
        let next_alarm = state.next_alarm.filter(|_| !state.ringing.is_empty());
        let wait = [next_due, next_ring, next_alarm]
            .into_iter()
            .flatten()
            .min()
            .map_or(Duration::from_secs(3600), |at| at.saturating_duration_since(now));
        state = CHANGED.wait_timeout(state, wait).expect("timers").0;
    }
}
