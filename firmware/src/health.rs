//! Watches whether the servers and models in the settings work (`voice_core::health`) and says so
//! on the screen: every request reports how it went ([`asked`]), and a thread asks the servers for
//! their models at start, when the settings for them change, and while something is wrong.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use voice_core::health::{Health, Part, Problem};
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::agent::api::Target;
use crate::task::{Stack, spawn};

/// How often the settings are looked at for changes.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How often a server is asked again while something is wrong.
const RETRY_EVERY: Duration = Duration::from_secs(60);

static HEALTH: Mutex<Option<Health>> = Mutex::new(None);

pub fn start() -> Result<()> {
    spawn(c"health", Core::Core1, 2, Stack::Psram(24 * 1024), || {
        crate::alloc::prefer_psram();
        watch();
    })?;
    Ok(())
}

fn watch() -> ! {
    let mut known: [Option<Target>; 4] = Default::default();
    let mut generation = None;
    let mut looked_at = Instant::now();
    loop {
        std::thread::sleep(LOOK_EVERY);
        crate::capture::unfinished::poll();
        // Without Wi-Fi nothing answers, and the top bar shows that already.
        if crate::net::own_address().is_none() {
            continue;
        }
        let now = crate::settings::generation();
        let retry = looked_at.elapsed() >= RETRY_EVERY && with(|h| h.any());
        if generation == Some(now) && !retry {
            continue;
        }
        let first = generation.is_none();
        generation = Some(now);
        let targets = Target::all(&crate::settings::current());
        for ((part, target), known) in Part::ALL.into_iter().zip(targets).zip(&mut known) {
            let changed = first || *known != target;
            if changed && !first {
                change(|h| h.forget(part));
            }
            if changed || (retry && problem(part).is_some()) {
                let outcome = match &target {
                    Some(target) => target.look(),
                    // Silence may be wanted.
                    None if part == Part::TextToSpeech => Ok(()),
                    None => Err(Problem::NotSet),
                };
                change(|h| h.looked(part, outcome));
            }
            *known = target;
        }
        looked_at = Instant::now();
    }
}

fn with<R>(f: impl FnOnce(&mut Health) -> R) -> R {
    f(HEALTH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}

/// How a real request for `part` went.
pub fn asked(part: Part, outcome: Result<(), Problem>) {
    if outcome.is_err() && crate::net::own_address().is_none() {
        return;
    }
    change(|h| h.asked(part, outcome));
}

/// What's wrong with `part`, if anything.
pub fn problem(part: Part) -> Option<Problem> {
    with(|h| h.problem(part).cloned())
}

/// The problems: what's wrong, and what that breaks.
pub fn lines() -> Vec<(String, String)> {
    with(|h| h.lines())
}

/// Changes what's known; if the problems changed, shows them, and says any new ones.
fn change(f: impl FnOnce(&mut Health) -> bool) {
    let (before, lines) = {
        let mut health = HEALTH.lock().unwrap_or_else(|e| e.into_inner());
        let health = health.get_or_insert_default();
        let before = health.lines();
        if !f(health) {
            return;
        }
        (before, health.lines())
    };
    for (what, effect) in lines.iter().filter(|line| !before.contains(line)) {
        log::warn!("{what}. {effect}");
        // Someone is relying on it right now.
        if crate::capture::active_id().is_some() {
            UiHandle.send(UiEvent::Wake);
        }
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("{what}. {effect}") });
    }
    if lines.is_empty() {
        log::info!("the models work again");
    }
    UiHandle.send(UiEvent::Problems(lines));
}

/// Development console (`/fail chat`, `/fail speech`, `/fail none`): makes a part's requests fail
/// as if its server were down, to try what happens then.
#[cfg(feature = "dev-console")]
pub mod pretend {
    use std::sync::Mutex;

    use voice_core::health::Part;

    static BROKEN: Mutex<Option<Part>> = Mutex::new(None);

    pub fn broken(part: Part) -> bool {
        *BROKEN.lock().unwrap_or_else(|e| e.into_inner()) == Some(part)
    }

    pub fn set(which: &str) {
        let part = match which.trim() {
            "chat" => Some(Part::Chat),
            "speech" => Some(Part::SpeechToText),
            _ => None,
        };
        *BROKEN.lock().unwrap_or_else(|e| e.into_inner()) = part;
        println!("fail: {part:?}");
    }
}
