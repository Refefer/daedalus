//! Live programs: small programs the assistant writes with the owner that keep part of the screen
//! up to date (see `docs/live-programs.md`, `voice_core::live` and [`run`]).
//!
//! Programs are kept on the memory card (`/sdcard/w7c/live-<id>.json`, with `.state.json` and a
//! `.log`), and run on the `live` thread: on their schedules (an interval, or times of day), when
//! the screen comes back on if they asked for that, when a run asked for another (`again`), and
//! when the owner uses one of their widgets. Never during a conversation turn; not at night
//! (night mode) unless it's one of the program's times of day or the owner is at the screen;
//! backing off when they fail. Their scenes go to the canvas's live slot, never to the stored
//! home scene, with every widget's action bound to the program (`voice_core::live::bind`): a tap
//! comes back here, and a tool it names runs under the program's grants, not the assistant's.
//! A program gets the owner's attention with `notify`, as far as the owner allowed ([`notify`]). A test round (`preview`) runs a draft the same way, then
//! shows its result with Approve buttons; only the owner's tap approves (the buttons carry a
//! reserved action with a random id, answered by the UI, as `crate::confirm` does).

pub mod js;
mod run;

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use serde_json::{Value, json};
use voice_core::checks::Check;
use voice_core::live::{
    Attention, Day, Draft, Grants, NOTIFY_PER_HOUR, OnWake, Place, Placement, Program, ProgramId, Stamp, TAP_ACTION, Tap, TimeOfDay, Trigger, Verdict, bind, events,
    next_timer, schedule_text,
};
use voice_core::live::store::{Changes, Kept, Nothing, Shelf, StoreKey};
use voice_core::live::testing::{self, Test};
use voice_core::scene::{Action, Scene, ToolAction};
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::audio::{Capture, Player, clips};
use crate::board::sdcard;
use crate::task::{Stack, spawn};
use run::{Budget, Report};

pub use run::Event;

/// A program that can't run (busy, no clock) tries again after this.
const RETRY: Duration = Duration::from_secs(30);
/// A run put off by night mode tries again after this.
const NIGHT_RETRY: Duration = Duration::from_secs(10 * 60);
/// The screen coming on doesn't run a program that ran this recently.
const WAKE_GAP: Duration = Duration::from_secs(5 * 60);
/// How often the clock is checked for programs that run at times of day.
const CLOCK_CHECK: Duration = Duration::from_secs(15);
/// Longest wait for a test round.
const PREVIEW_WAIT: Duration = Duration::from_secs(180);
const MAX_LOG: usize = 16 * 1024;
const MAX_PROGRAMS: usize = 12;
/// How long after a restart runs wait for Wi-Fi, and how often they look for it.
const WIFI_WAIT: Duration = Duration::from_secs(120);
const WIFI_RETRY: Duration = Duration::from_secs(3);

struct Entry {
    program: Program,
    /// The next run that isn't one of the program's times of day.
    next: Option<Next>,
    /// For a program with times of day: the minute up to which they've been seen.
    armed: Option<Stamp>,
    last_run: Option<Instant>,
    failures: u32,
    last: Option<String>,
    needs_permission: Option<String>,
    llm_uses: VecDeque<Instant>,
    notifies: VecDeque<Instant>,
    /// What it last put on screen, while it's shown (for the agent's map of the screen).
    scene: Option<Scene>,
    /// When it last ran without an error.
    refreshed: Option<w7c_ui::LocalTime>,
}

#[derive(Clone, Copy)]
struct Next {
    at: Instant,
    trigger: Trigger,
    /// Runs in night mode too: a time of day the owner approved, or the owner is at the screen.
    any_hour: bool,
}

impl Next {
    fn after(wait: Duration, trigger: Trigger, any_hour: bool) -> Option<Next> {
        Some(Next { at: Instant::now() + wait, trigger, any_hour })
    }
}

impl Entry {
    /// `program`, first run after `wait`.
    fn new(program: Program, wait: Duration) -> Entry {
        Entry {
            program,
            next: Next::after(wait, Trigger::Start, false),
            armed: None,
            last_run: None,
            failures: 0,
            last: None,
            needs_permission: None,
            llm_uses: VecDeque::new(),
            notifies: VecDeque::new(),
            scene: None,
            refreshed: None,
        }
    }
}

/// A test round's draft, waiting for the owner's tap.
struct Pending {
    id: u32,
    draft: Draft,
    grants: Grants,
    state: Option<String>,
    /// What the rounds would put in the program's store, written to the card on approval.
    store: Changes,
    /// What the round drew, to tell whether a tap tried next changes it.
    scene: Option<Scene>,
    /// What's on screen: the approval card and the test round's cards.
    shown: Option<Scene>,
}

enum Job {
    Preview { draft: Draft, event: Option<Event>, reply: Sender<String> },
    Test { test: Test, reply: Sender<Result<String, String>> },
    Approve { id: u32, verdict: Verdict },
    RunNow(ProgramId),
    /// The owner used a program's widget. `turn`: which tap this is (see [`LATEST_TAP`]).
    Tap { tap: Tap, value: Option<Value>, turn: u32 },
    /// The screen came back on.
    Woke,
    Changed,
}

/// The latest tap for each program: an older one still waiting is dropped when its turn comes.
static LATEST_TAP: Mutex<Vec<(ProgramId, u32)>> = Mutex::new(Vec::new());
static PLAYER: OnceLock<Player> = OnceLock::new();
static PROGRAMS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static JOBS: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
/// A test round was approved or dismissed since the agent last asked (authoring is over).
/// While a program is being written or changed (from its first test round until the owner
/// answers it): since when nothing has happened in it. The other programs are then off the
/// screen and don't run, so the work has the device's memory and network to itself.
static AUTHORING: Mutex<Option<Instant>> = Mutex::new(None);
/// How long an unanswered test round keeps the other programs set aside.
const AUTHORING_IDLE: Duration = Duration::from_secs(5 * 60);
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Whether a test round was approved or dismissed since the last call.
pub fn take_finished() -> bool {
    FINISHED.swap(false, Ordering::AcqRel)
}

fn authoring() -> bool {
    AUTHORING.lock().expect("authoring lock").is_some()
}

/// A test round is starting: sets the other programs aside (see [`AUTHORING`]). What they last
/// drew is kept, to put back by [`end_authoring`].
fn begin_authoring() {
    if AUTHORING.lock().expect("authoring lock").replace(Instant::now()).is_some() {
        return;
    }
    let programs = PROGRAMS.lock().expect("live lock");
    for entry in programs.iter().filter(|e| e.scene.is_some()) {
        UiHandle.send(UiEvent::ClearLive { id: entry.program.id.as_str().to_owned() });
    }
    log::info!("live: writing a program; the {} saved ones are set aside", programs.len());
}

/// The test round was answered (or left alone too long): the programs are back on the screen as
/// they were, and those that came due meanwhile run next.
fn end_authoring() {
    if AUTHORING.lock().expect("authoring lock").take().is_none() {
        return;
    }
    let programs = PROGRAMS.lock().expect("live lock");
    for entry in programs.iter().filter(|e| e.program.enabled) {
        if let Some(scene) = entry.scene.clone() {
            UiHandle.send(UiEvent::LiveScene { id: entry.program.id.as_str().to_owned(), placement: entry.program.placement, scene: Box::new(scene) });
        }
        if let Some(at) = entry.refreshed {
            UiHandle.send(UiEvent::LiveRefreshed { id: entry.program.id.as_str().to_owned(), at });
        }
    }
    log::info!("live: the programs are back");
}

fn file(id: &ProgramId, suffix: &str) -> std::io::Result<std::path::PathBuf> {
    sdcard::data_file(&format!("live-{}{suffix}", id.as_str()))
}

/// A program's store on the card: the folder `live-<id>.store`, a file `<key>.json` per value.
struct CardStore(ProgramId);

impl CardStore {
    fn value(&self, key: &StoreKey) -> std::io::Result<std::path::PathBuf> {
        Ok(file(&self.0, ".store")?.join(format!("{}.json", key.as_str())))
    }

    /// Writes what a run (or a draft's rounds) changed.
    fn apply(&self, changes: &Changes) -> std::io::Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(file(&self.0, ".store")?)?;
        for (key, change) in changes {
            let path = self.value(key)?;
            match change {
                Some(value) => sdcard::write_replacing(&path, value.as_bytes())?,
                None => {
                    for path in [path.with_extension("new"), path] {
                        match std::fs::remove_file(path) {
                            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Kept for CardStore {
    fn sizes(&self) -> BTreeMap<StoreKey, usize> {
        let Ok(dir) = file(&self.0, ".store").and_then(std::fs::read_dir) else { return BTreeMap::new() };
        dir.flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let key = StoreKey::parse(name.strip_suffix(".json")?).ok()?;
                Some((key, entry.metadata().ok()?.len() as usize))
            })
            .collect()
    }

    fn read(&self, key: &StoreKey) -> Option<String> {
        String::from_utf8(sdcard::read_replaced(&self.value(key).ok()?).ok()?).ok()
    }
}

/// The programs' ids in the owner's order, a line each.
const ORDER_FILE: &str = "live-order.txt";

fn save_order(programs: &[Entry]) {
    let order: String = programs.iter().map(|e| format!("{}\n", e.program.id.as_str())).collect();
    if let Err(e) = sdcard::data_file(ORDER_FILE).and_then(|p| sdcard::write_replacing(&p, order.as_bytes())) {
        log::warn!("live: saving the programs' order: {e}");
    }
}

/// Loads the programs from the card and starts the `live` thread. `player`: for the sound of a
/// notification, if there is audio.
pub fn start(player: Option<Player>) -> Result<()> {
    if let Some(player) = player {
        PLAYER.set(player).ok();
    }
    let mut loaded = Vec::new();
    if let Ok(dir) = sdcard::data_file("").and_then(std::fs::read_dir) {
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix("live-").and_then(|n| n.strip_suffix(".json")) else { continue };
            if id.ends_with(".state") {
                continue;
            }
            match std::fs::read(entry.path()).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Program>(&b).map_err(|e| e.to_string())) {
                Ok(program) => loaded.push(Entry::new(program, Duration::from_secs(20))),
                Err(e) => log::warn!("live program {name}: {e}; skipped"),
            }
        }
    }
    // The owner's order: it is the order of the home screen's pages.
    let order = sdcard::data_file(ORDER_FILE).and_then(std::fs::read_to_string).unwrap_or_default();
    let order: Vec<&str> = order.lines().collect();
    loaded.sort_by_key(|e| order.iter().position(|id| *id == e.program.id.as_str()).unwrap_or(usize::MAX));
    log::info!("{} live programs", loaded.len());
    *PROGRAMS.lock().expect("live lock") = loaded;
    refresh();
    let (tx, rx) = mpsc::channel();
    JOBS.set(Mutex::new(tx)).ok();
    spawn(c"live", Core::Core1, 2, Stack::Psram(64 * 1024), move || {
        crate::alloc::prefer_psram();
        thread(rx);
    })?;
    Ok(())
}

fn send(job: Job) -> Result<()> {
    JOBS.get()
        .ok_or_else(|| anyhow!("live programs need a memory card"))?
        .lock()
        .expect("live jobs")
        .send(job)
        .map_err(|_| anyhow!("the live thread stopped"))
}

fn thread(jobs: Receiver<Job>) {
    loop {
        let wait = {
            let programs = PROGRAMS.lock().expect("live lock");
            let enabled = || programs.iter().filter(|e| e.program.enabled);
            let timer = enabled().filter_map(|e| e.next).map(|n| n.at.saturating_duration_since(Instant::now())).min();
            let clock = enabled().any(|e| e.program.schedule.times().is_some()).then_some(CLOCK_CHECK);
            let wait = timer.into_iter().chain(clock).min().unwrap_or(Duration::from_secs(3600)).min(Duration::from_secs(60));
            // Nothing comes due while a program is being written: only look again now and then.
            if authoring() { wait.max(CLOCK_CHECK) } else { wait }
        };
        match jobs.recv_timeout(wait) {
            Ok(Job::Preview { draft, event, reply }) => {
                reply.send(preview_now(draft, event)).ok();
            }
            Ok(Job::Test { test, reply }) => {
                reply.send(test_now(&test)).ok();
            }
            Ok(Job::Approve { id, verdict }) => approve_now(id, verdict),
            Ok(Job::RunNow(id)) => run_program(&id, Trigger::Manual, true, None),
            Ok(Job::Tap { tap, value, turn }) => tap_now(tap, value, turn),
            Ok(Job::Woke) if authoring() => {}
            Ok(Job::Woke) => {
                let woken: Vec<ProgramId> = PROGRAMS
                    .lock()
                    .expect("live lock")
                    .iter()
                    // One that hasn't run yet is about to anyway.
                    .filter(|e| e.program.enabled && e.program.on_wake == OnWake::Run && e.last_run.is_some_and(|t| t.elapsed() >= WAKE_GAP))
                    .map(|e| e.program.id.clone())
                    .collect();
                for id in woken {
                    run_program(&id, Trigger::Wake, true, None);
                }
            }
            Ok(Job::Changed) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if AUTHORING.lock().expect("authoring lock").is_some_and(|since| since.elapsed() >= AUTHORING_IDLE) {
            end_authoring();
        }
        if authoring() {
            continue;
        }
        for (id, trigger, any_hour) in due() {
            run_program(&id, trigger, any_hour, None);
        }
    }
}

/// The programs to run now: a timer ran out, or one of its times of day came up.
fn due() -> Vec<(ProgramId, Trigger, bool)> {
    let now = stamp_now();
    let mut due = Vec::new();
    for e in PROGRAMS.lock().expect("live lock").iter_mut().filter(|e| e.program.enabled) {
        if let Some(next) = e.next.filter(|n| n.at <= Instant::now()) {
            due.push((e.program.id.clone(), next.trigger, next.any_hour));
        } else if let (Some(times), Some(now)) = (e.program.schedule.times(), now) {
            match e.armed {
                Some(since) if times.crossed(since, now) => {
                    e.armed = Some(now);
                    due.push((e.program.id.clone(), Trigger::Schedule, true));
                }
                // The clock was set back: start again from here.
                Some(since) if since <= now => {}
                _ => e.armed = Some(now),
            }
        }
    }
    due
}

fn stamp_now() -> Option<Stamp> {
    let t = crate::clock::local_time()?;
    Some(Stamp { date: Day { year: u16::try_from(t.year).ok()?, month: t.month, day: t.day }, time: TimeOfDay::new(t.hour, t.minute)? })
}

fn never() -> bool {
    false
}

fn night_now() -> bool {
    let night = crate::settings::current().display.night;
    crate::clock::local_time().is_some_and(|t| night.covers(t.hour, t.minute))
}

/// Runs a program, or puts the run off: while the assistant is in a turn or the clock isn't set,
/// and at night unless `any_hour`. A tap (`event`) isn't put off: the owner is waiting.
fn run_program(id: &ProgramId, trigger: Trigger, any_hour: bool, event: Option<Event>) {
    let Some((program, budget)) = ({
        let mut programs = PROGRAMS.lock().expect("live lock");
        programs.iter_mut().find(|e| e.program.id == *id).map(|e| {
            e.llm_uses.retain(|t| t.elapsed() < Duration::from_secs(3600));
            e.notifies.retain(|t| t.elapsed() < Duration::from_secs(3600));
            let llm = e.program.llm_per_hour.get().saturating_sub(e.llm_uses.len() as u8);
            let notify = NOTIFY_PER_HOUR.saturating_sub(e.notifies.len()) as u8;
            (e.program.clone(), Budget { llm, notify })
        })
    }) else {
        return;
    };
    // A run the user asked for goes ahead while the assistant is busy: asked by voice, the
    // assistant is in the turn that asked, and waiting would leave the old data up while it
    // says the program is running.
    let asked = trigger == Trigger::Manual;
    if trigger != Trigger::Tap {
        let postpone = |by: Duration| {
            if let Some(e) = PROGRAMS.lock().expect("live lock").iter_mut().find(|e| e.program.id == *id) {
                e.next = Next::after(by, trigger, any_hour);
            }
        };
        if (crate::agent::busy() && !asked) || crate::clock::local_time().is_none() {
            return postpone(RETRY);
        }
        if !any_hour && night_now() {
            return postpone(NIGHT_RETRY);
        }
        // After a restart Wi-Fi takes a while: a run before it would only fail and back off,
        // leaving the screen without the program's page for minutes.
        if crate::net::own_address().is_none() && started().elapsed() < WIFI_WAIT {
            return postpone(WIFI_RETRY);
        }
    }
    let state = saved_state(&program.id);
    let shelf = Shelf::new(CardStore(program.id.clone()), Changes::new());
    let report = {
        let _counted = crate::usage::during(program.id.as_str());
        run::run(&program, trigger, event.as_ref(), &state, shelf, budget, None, never)
    };
    finish(&program, report, trigger);
}

/// What the program last saved, read from the card for this run: it isn't kept in memory
/// between runs. `{}` when it has saved nothing (or the file doesn't read).
fn saved_state(id: &ProgramId) -> String {
    file(id, ".state.json").and_then(std::fs::read_to_string).unwrap_or_else(|_| "{}".into())
}

/// When the first run was considered: about when the device started.
fn started() -> Instant {
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

/// Applies a run's report: the scene, the state, the status and the next run.
fn finish(program: &Program, report: Report, trigger: Trigger) {
    let id = &program.id;
    if let Some(scene) = report.scene.clone() {
        let scene = bind(scene, Some(id));
        if let Some(e) = PROGRAMS.lock().expect("live lock").iter_mut().find(|e| e.program.id == *id) {
            e.scene = Some(scene.clone());
        }
        // (A run the owner asked for while a program is being written shows when that ends.)
        if !authoring() {
            UiHandle.send(UiEvent::LiveScene { id: id.as_str().to_owned(), placement: program.placement, scene: Box::new(scene) });
        }
    }
    if let Some(state) = &report.state
        && let Err(e) = file(id, ".state.json").and_then(|p| sdcard::write_replacing(&p, state.as_bytes()))
    {
        log::warn!("live {}: saving state: {e}", id.as_str());
    }
    if let Err(e) = CardStore(id.clone()).apply(&report.store) {
        log::warn!("live {}: writing its store: {e}", id.as_str());
    }
    let summary = match &report.error {
        None => format!("ok in {} ms", report.elapsed.as_millis()),
        Some(e) => format!("failed: {}", e.lines().next().unwrap_or(e)),
    };
    log::info!("live {} ({}): {summary}", id.as_str(), trigger.name());
    append_log(id, &report, &format!("{} {summary}", trigger.name()));
    let mut programs = PROGRAMS.lock().expect("live lock");
    let Some(entry) = programs.iter_mut().find(|e| e.program.id == *id) else { return };
    for _ in 0..report.llm_used {
        entry.llm_uses.push_back(Instant::now());
    }
    for _ in 0..report.notified {
        entry.notifies.push_back(Instant::now());
    }
    entry.last_run = Some(Instant::now());
    if report.error.is_none()
        && let Some(at) = crate::clock::local_time()
    {
        entry.refreshed = Some(at);
        if !authoring() {
            UiHandle.send(UiEvent::LiveRefreshed { id: id.as_str().to_owned(), at });
        }
    }
    if trigger == Trigger::Tap {
        // A tap leaves the schedule alone, unless the run asked for another; a failed one keeps
        // the card as it was and doesn't count towards backing off.
        match (&report.error, report.again) {
            (None, Some(again)) => entry.next = next_timer(&entry.program.schedule, Some(again), 0).and_then(|(wait, t)| Next::after(wait, t, false)),
            (None, None) => {}
            (Some(_), _) => entry.last = Some(summary),
        }
    } else {
        entry.needs_permission = report.needs_permission;
        entry.last = Some(summary);
        entry.failures = if report.error.is_some() { entry.failures + 1 } else { 0 };
        entry.next = next_timer(&entry.program.schedule, report.again, entry.failures).and_then(|(wait, t)| Next::after(wait, t, false));
    }
    drop(programs);
    refresh();
}

/// The owner used a widget on a program's card.
fn tap_now(tap: Tap, value: Option<Value>, turn: u32) {
    let (id, event) = match tap {
        Tap::Approve { id, verdict } => return approve_now(id, verdict),
        Tap::Preview => return,
        Tap::Event { program, event, args } => (program, Ok(Event { name: event.as_str().to_owned(), args, value })),
        Tap::Tool { program, tool, args, value_arg } => (program, Err((tool, args, value_arg, value))),
    };
    if LATEST_TAP.lock().expect("tap lock").iter().any(|(p, latest)| *p == id && *latest != turn) {
        return;
    }
    let Some(program) = PROGRAMS.lock().expect("live lock").iter().find(|e| e.program.id == id && e.program.enabled).map(|e| e.program.clone())
    else {
        log::info!("live {}: a tap for a program that's gone or paused", id.as_str());
        return;
    };
    if crate::agent::busy() {
        UiHandle.send(UiEvent::Line { speaker: Speaker::Notice, text: "Busy. Try again in a moment.".into() });
        return;
    }
    let event = match event {
        Ok(event) => event,
        Err((tool, mut args, value_arg, value)) => {
            if let (Some(name), Some(value)) = (&value_arg, &value) {
                args.insert(name.clone(), value.clone());
            }
            let tapped = {
                let _counted = crate::usage::during(program.id.as_str());
                run::tap_tool(&program, &tool, Value::Object(args), never)
            };
            let ok = match tapped {
                Ok((text, failed)) => {
                    log::info!("live {}: tapped {tool} -> {}", id.as_str(), text.chars().take(200).collect::<String>());
                    !failed
                }
                Err(e) => {
                    log::warn!("live {}: tapped {tool}: {e}", id.as_str());
                    let text = format!("{}: {}", program.name.as_str(), e.lines().next().unwrap_or(&e));
                    UiHandle.send(UiEvent::Line { speaker: Speaker::Notice, text });
                    false
                }
            };
            let Value::Object(args) = json!({ "tool": tool, "ok": ok }) else { unreachable!() };
            Event { name: "tool".into(), args, value }
        }
    };
    run_program(&id, Trigger::Tap, true, Some(event));
}

/// Whether a sound or speech would be heard and wouldn't be in the way: not at night, during a
/// recording, or while the assistant is listening, thinking or speaking.
fn may_sound() -> bool {
    !night_now()
        && crate::capture::status().is_none()
        && !crate::agent::busy()
        && crate::audio::capture_mode() == Capture::Off
        && PLAYER.get().is_some_and(Player::is_idle)
}

/// Gets the owner's attention for a program, as `how` says and the moment allows; what was done:
/// "shown" (the line on screen), "chimed" or "spoken". A test round only shows the line, as does
/// the first run of a program with times of day (`Trigger::may_sound`).
fn notify(program: &Program, text: &str, how: Attention, trigger: Trigger, cancel: fn() -> bool) -> &'static str {
    UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: format!("{}: {text}", program.name.as_str()) });
    let Some(player) = PLAYER.get().filter(|_| how > Attention::Notice && trigger.may_sound(&program.schedule) && may_sound()) else {
        return "shown";
    };
    // Text from a page could be anything: unattended, it's only said aloud if saying it fits
    // what the program is for.
    let speak = how == Attention::Speak
        && (trigger.attended()
            || crate::checker::Checker::new(cancel)
                .is_some_and(|c| c.check(&Check::Purpose { purpose: program.purpose.as_str(), action: &format!("say aloud to the owner: {text}") })));
    UiHandle.send(UiEvent::Wake);
    player.play(clips::notice());
    if speak {
        crate::agent::send(crate::agent::Request::Say(text.to_owned()));
        "spoken"
    } else {
        "chimed"
    }
}

/// The screen came back on: programs that asked (`on_wake`) run.
pub fn woke() {
    send(Job::Woke).ok();
}

fn append_log(id: &ProgramId, report: &Report, summary: &str) {
    let Ok(path) = file(id, ".log") else { return };
    let time = crate::clock::local_time().map(|t| format!("{:02}:{:02}", t.hour, t.minute)).unwrap_or_default();
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&format!("{time} {summary}\n"));
    for line in report.logs.iter().chain(&report.calls) {
        text.push_str(&format!("  {}\n", line.chars().take(200).collect::<String>().replace('\n', " ")));
    }
    if text.len() > MAX_LOG {
        // From a character's start: the log has whatever the pages and tools said.
        let cut = (text.len() - MAX_LOG / 2..text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(text.len());
        let cut = text[cut..].find('\n').map_or(cut, |n| cut + n + 1);
        text = text[cut..].to_owned();
    }
    if let Err(e) = std::fs::write(&path, text) {
        log::warn!("live {}: log: {e}", id.as_str());
    }
}

/// Runs a draft once as a test round and shows the result with Approve buttons; the report for
/// the assistant. Waits for the run (and any permission asked on screen).
/// `event`: a tap to try, on top of the state the last test round of this draft saved.
pub fn preview(draft: Draft, event: Option<Event>, cancel: fn() -> bool) -> Result<String> {
    let (tx, rx) = mpsc::channel();
    send(Job::Preview { draft, event, reply: tx })?;
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(report) => return Ok(report),
            Err(RecvTimeoutError::Timeout) if !cancel() && started.elapsed() < PREVIEW_WAIT => {}
            Err(RecvTimeoutError::Timeout) => bail!("the test round didn't finish"),
            Err(RecvTimeoutError::Disconnected) => bail!("the live thread stopped"),
        }
    }
}

/// Runs the draft of the last test round through `test`: its steps in a row on one state, with
/// the test's clock and stubs. Nothing is shown; the report is for the assistant.
pub fn test(test: Test, cancel: fn() -> bool) -> Result<String> {
    let (tx, rx) = mpsc::channel();
    send(Job::Test { test, reply: tx })?;
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(report) => return report.map_err(anyhow::Error::msg),
            Err(RecvTimeoutError::Timeout) if !cancel() && started.elapsed() < PREVIEW_WAIT => {}
            Err(RecvTimeoutError::Timeout) => bail!("the test didn't finish"),
            Err(RecvTimeoutError::Disconnected) => bail!("the live thread stopped"),
        }
    }
}

fn test_now(test: &Test) -> Result<String, String> {
    let (draft, grants) = PENDING
        .lock()
        .expect("pending lock")
        .as_ref()
        .map(|p| (p.draft.clone(), p.grants.clone()))
        .ok_or("there is no draft to test: call live_preview with the program first")?;
    begin_authoring();
    let now = run::local_now().ok_or("the clock isn't set yet")?;
    let program = Program::new(ProgramId::from_name("test"), draft.clone(), grants, Placement::Card);
    let budget = Budget { llm: draft.llm_per_hour.get().max(1), notify: NOTIFY_PER_HOUR as u8 };
    let mut session = testing::Session::default();
    let mut state = "{}".to_owned();
    let mut store = Changes::new();
    for (step, stubs, at) in test.runs(now) {
        let event = step.why.event().map(|e| Event { name: e.name.as_str().to_owned(), args: e.args.clone(), value: e.value.clone() });
        let shelf = Shelf::new(Nothing, std::mem::take(&mut store));
        let mut report = run::run(&program, step.why.trigger(), event.as_ref(), &state, shelf, budget, Some(&run::Sim { now: at, stubs }), never);
        // As on its schedule: what a run saved stays saved, even if it then failed.
        if let Some(saved) = &report.state {
            state.clone_from(saved);
        }
        store = std::mem::take(&mut report.store);
        session.record(
            step,
            at,
            testing::Outcome {
                error: report.error,
                scene: report.scene,
                notifies: report.notifies,
                again: report.again.map(|a| a.get()),
                state_bytes: state.len(),
                logs: report.logs,
                calls: report.calls.iter().map(|c| c.chars().take(200).collect()).collect(),
            },
        );
    }
    Ok(session.report())
}

fn preview_now(draft: Draft, event: Option<Event>) -> String {
    begin_authoring();
    // A draft revised in the same session keeps the tools already allowed for it, and so does a
    // saved program being changed (same name).
    let earlier = PENDING.lock().expect("pending lock").as_ref().filter(|p| p.draft.name == draft.name).map(|p| (p.grants.clone(), p.state.clone(), p.draft.clone(), p.store.clone()));
    let before = PENDING.lock().expect("pending lock").as_ref().filter(|p| p.draft.name == draft.name).and_then(|p| p.scene.clone());
    // A tap is tried on what the round before left; a plain round starts afresh.
    let state = earlier.as_ref().and_then(|(_, state, _, _)| state.clone()).filter(|_| event.is_some()).unwrap_or_else(|| "{}".into());
    let store = earlier.as_ref().map(|(_, _, _, store)| store.clone()).filter(|_| event.is_some()).unwrap_or_default();
    let notes = draft.notes(earlier.as_ref().map(|(_, _, before, _)| before));
    let grants = earlier.map(|(grants, _, _, _)| grants);
    // A saved program being changed (same name) keeps its grants, and its store is read.
    let saved = {
        let programs = PROGRAMS.lock().expect("live lock");
        programs.iter().find(|e| e.program.name == draft.name).map(|e| (e.program.grants.clone(), e.program.id.clone(), e.program.draft().script == draft.script))
    };
    let unchanged = saved.as_ref().is_some_and(|(_, _, same)| *same);
    let shelf = match &saved {
        Some((_, id, _)) => Shelf::new(CardStore(id.clone()), store),
        None => Shelf::new(Nothing, store),
    };
    let grants = grants.or_else(|| saved.map(|(grants, _, _)| grants));
    let program = Program::new(ProgramId::from_name("preview"), draft.clone(), grants.unwrap_or_default(), Placement::Card);
    let budget = Budget { llm: draft.llm_per_hour.get().max(1), notify: NOTIFY_PER_HOUR as u8 };
    let mut report = run::run(&program, Trigger::Preview, event.as_ref(), &state, shelf, budget, None, never);
    let store = std::mem::take(&mut report.store);
    // SAFETY: hardware RNG.
    let id = unsafe { sys::esp_random() };
    let shown = show_preview(id, &program, &report);
    let map = shown.as_ref().map(Scene::layout_map);
    let rendered = shown.as_ref().is_some_and(|s| s.cards().len() > 1) || report.scene.is_none();
    let state = report.state.clone().or(event.is_some().then_some(state));
    let tap = event.as_ref().filter(|_| report.error.is_none()).map(|e| (e.name.as_str(), before.is_some() && before == report.scene));
    let unfetched = report.error.is_none() && voice_core::live::drew_without_fetching(draft.script.as_str(), &report.calls);
    let round = voice_core::live::round_notes(state.as_ref().map_or(0, String::len), tap, unfetched);
    *PENDING.lock().expect("pending lock") = Some(Pending { id, draft, grants: report.grants.clone(), state, store, scene: report.scene.clone(), shown });
    let mut out = match &report.error {
        None => format!("The test round ran in {} ms.", report.elapsed.as_millis()),
        Some(e) => format!(
            "The test round failed: {e}\nNothing can be kept from a failed round, and the screen shows no button to keep it: \
             don't ask the user to tap one. Fix it and call live_preview again; if it failed for a reason outside the \
             program (the network, a server), try once more, then tell the user it couldn't be tested."
        ),
    };
    if unchanged {
        out.push_str(
            "\nIts script is the same as the saved program's: nothing the user asked for has changed yet. Change the \
             script, or if the device can't do what was asked, say so plainly instead of offering this to keep.",
        );
    }
    for note in notes {
        out.push_str(&format!("\n{note}"));
    }
    if event.is_some() && report.error.is_none() {
        out.push_str(&format!("\n{}", program.draft().after_tap(report.again)));
    }
    for note in round {
        out.push_str(&format!("\n{note}"));
    }
    if let Some((keys, bytes)) = report.store_usage {
        out.push_str(&format!("\nIts store holds {keys} key(s), {bytes} of {} bytes.", voice_core::live::store::MAX_TOTAL));
    }
    match &report.scene {
        Some(scene) => {
            out.push_str(&format!(
                "\nIt rendered {} card(s){}.",
                scene.cards().len(),
                scene.title().map(|t| format!(" titled \"{t}\"")).unwrap_or_default()
            ));
            for note in scene.notes(crate::settings::current().display.custom_colors) {
                out.push_str(&format!("\nNote: {note}."));
            }
            let events = events(scene);
            if !events.is_empty() {
                out.push_str(&format!(
                    "\nIts widgets send these events: {}. They do nothing until the program is approved; to try one, call live_preview again with \"event\".",
                    events.join(", ")
                ));
            }
            if let Some(map) = map.as_deref().filter(|_| rendered) {
                out.push_str(&format!("\nOn screen now, the approval card with its cards below it:\n{map}"));
            }
        }
        None if report.error.is_none() => out.push_str("\nrender() returned null: nothing would show."),
        None => {}
    }
    if !rendered {
        out.push_str("\n(Its scene couldn't be shown with the approval buttons.)");
    }
    let granted: Vec<String> = report.grants.iter().map(|g| format!("{} ({:?})", g.tool, g.access)).collect();
    if !granted.is_empty() {
        out.push_str(&format!("\nTools allowed: {}.", granted.join(", ")));
    }
    for line in &report.logs {
        out.push_str(&format!("\nlog: {line}"));
    }
    for call in &report.calls {
        out.push_str(&format!("\ncall: {call}"));
    }
    if report.error.is_none() {
        out.push_str("\nThe result is on the screen under a card with its buttons; the user taps the first to keep the program (a change to a saved program is saved where that program is).");
    }
    out
}

/// A test round's button: the owner's answer.
fn approve_button(id: u32, label: &str, verdict: Verdict) -> Value {
    json!({ "type": "button", "label": label, "action": Action::Tool(Tap::Approve { id, verdict }.to_action()) })
}

/// A change to a saved program (`revision`) is saved where the program is; a new one becomes
/// the home screen.
fn approve_buttons(id: u32, revision: bool) -> [Value; 2] {
    let keep = if revision {
        approve_button(id, "Save Changes", Verdict::Save)
    } else {
        approve_button(id, "Make it the home screen", Verdict::Home)
    };
    [keep, approve_button(id, "Not now", Verdict::Dismiss)]
}

/// Whether a program of that name is saved: a draft with it is a change to that program.
fn is_saved(name: &voice_core::live::Name) -> bool {
    PROGRAMS.lock().expect("live lock").iter().any(|e| &e.program.name == name)
}

/// Shows the test round's scene under an approval card (or just the error); what is shown. The
/// approval card comes first: below a long scene its buttons would be off the screen.
fn show_preview(id: u32, program: &Program, report: &Report) -> Option<Scene> {
    let revision = is_saved(&program.name);
    let approval = match &report.error {
        None => {
            let mut widgets = Vec::new();
            if let Some(allows) = program.attention.allows() {
                widgets.push(json!({ "type": "text", "text": format!("To get your attention, it {allows}.") }));
            }
            widgets.extend(approve_buttons(id, revision));
            let when = schedule_text(&program.schedule, program.on_wake);
            let title = if revision {
                format!("Save the changes to \"{}\"? It runs {when}.", program.name.as_str())
            } else {
                format!("Keep \"{}\" running {when}?", program.name.as_str())
            };
            json!({ "span": 4, "title": title, "widgets": widgets })
        }
        Some(e) => json!({ "span": 4, "title": "The test round failed", "widgets": [
            { "type": "text", "text": e.chars().take(600).collect::<String>() }, approve_button(id, "Close", Verdict::Dismiss),
        ] }),
    };
    let mut cards = vec![approval];
    if let Some(scene) = &report.scene {
        // Its widgets do nothing yet: there's no program for a tap to come back to.
        for card in bind(scene.clone(), None).cards().iter().take(6) {
            cards.push(serde_json::to_value(card).unwrap_or_default());
        }
    }
    let scene = json!({ "title": format!("Test round: {}", program.name.as_str()), "keep": "session", "cards": cards });
    let scene = Scene::parse(&scene.to_string()).or_else(|e| {
        log::warn!("live preview scene: {e}");
        let approval = json!({ "span": 4, "title": format!("Keep \"{}\" running?", program.name.as_str()), "widgets": approve_buttons(id, revision) });
        let fallback = json!({ "title": "Test round", "keep": "session", "cards": [approval] });
        Scene::parse(&fallback.to_string())
    });
    let scene = scene.ok()?;
    UiHandle.send(UiEvent::TestRound(Box::new(scene.clone())));
    Some(scene)
}

/// The test round on screen, waiting for the owner's tap (its cards and the approval card).
pub fn preview_shown() -> Option<Scene> {
    PENDING.lock().expect("pending lock").as_ref().and_then(|p| p.shown.clone())
}

/// The test round's buttons were dismissed (Home): as "Not now".
pub fn dismiss_preview() {
    let id = PENDING.lock().expect("pending lock").as_ref().map(|p| p.id);
    if let Some(id) = id {
        send(Job::Approve { id, verdict: Verdict::Dismiss }).ok();
    }
}

/// Takes a tap on a live program's widget or a test round's buttons; true when `action` was one.
/// `value`: a toggle's or slider's new value.
pub fn answer(action: &ToolAction, value: Option<Value>) -> bool {
    if action.tool != TAP_ACTION {
        return false;
    }
    match Tap::parse(action) {
        Some(Tap::Approve { id, verdict }) => {
            send(Job::Approve { id, verdict }).ok();
        }
        Some(Tap::Preview) => {
            UiHandle.send(UiEvent::Line { speaker: Speaker::Notice, text: "Buttons work once the program is approved.".into() });
        }
        Some(tap @ (Tap::Event { .. } | Tap::Tool { .. })) => {
            let (Tap::Event { program, .. } | Tap::Tool { program, .. }) = &tap else { unreachable!() };
            let turn = {
                let mut latest = LATEST_TAP.lock().expect("tap lock");
                match latest.iter_mut().find(|(p, _)| p == program) {
                    Some((_, turn)) => {
                        *turn = turn.wrapping_add(1);
                        *turn
                    }
                    None => {
                        latest.push((program.clone(), 0));
                        0
                    }
                }
            };
            send(Job::Tap { tap, value, turn }).ok();
        }
        None => log::warn!("a live tap that doesn't parse: {:?}", action.args),
    }
    true
}

fn approve_now(id: u32, verdict: Verdict) {
    let pending = {
        let mut slot = PENDING.lock().expect("pending lock");
        if slot.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        slot.take().expect("checked")
    };
    UiHandle.send(UiEvent::EndTestRound);
    end_authoring();
    FINISHED.store(true, Ordering::Release);
    let keep = match verdict {
        Verdict::Dismiss => {
            crate::agent::send(crate::agent::Request::Note("The user dismissed the test round.".into()));
            return;
        }
        Verdict::Home => Keep::AsHome,
        Verdict::Save => Keep::InPlace,
    };
    let saved = save_new(pending, keep);
    // The owner reads one line; the assistant is told what happened.
    let (shown, note) = match &saved {
        Ok((program, place)) => {
            let every = schedule_text(&program.schedule, program.on_wake);
            let place = format!("as {}", place.text());
            (
                format!("Saved \"{}\": runs {every}, {place}.", program.name.as_str()),
                format!("The user approved the live program \"{}\": it now runs {every}, {place}.", program.name.as_str()),
            )
        }
        Err(e) => (format!("Couldn't save the program: {e:#}"), format!("Saving the approved live program failed: {e:#}")),
    };
    UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: shown });
    crate::agent::send(crate::agent::Request::Note(note));
    if let Ok((program, _)) = saved {
        UiHandle.send(UiEvent::ShowLive { id: program.id.as_str().to_owned() });
        run_program(&program.id, Trigger::Start, false, None);
    }
}

/// Where an approved draft goes.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    /// The page the home screen opens on.
    AsHome,
    /// Where the saved program of its name is (as the home screen if there's none after all).
    InPlace,
}

/// Saves the approved draft and starts it; the program and where it now is.
fn save_new(pending: Pending, keep: Keep) -> Result<(Program, Place)> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    // The same name replaces the program (a revision); otherwise a new id.
    let existing = programs.iter().position(|e| e.program.name == pending.draft.name);
    // A revision saved in place stays where it was, in the order too.
    let in_place = existing.filter(|_| keep == Keep::InPlace);
    let placement = in_place.map_or(Placement::Home, |i| programs[i].program.placement);
    if existing.is_none() && programs.len() >= MAX_PROGRAMS {
        bail!("at most {MAX_PROGRAMS} live programs; delete one first");
    }
    let id = match existing {
        Some(i) => programs[i].program.id.clone(),
        None => {
            let taken: Vec<&ProgramId> = programs.iter().map(|e| &e.program.id).collect();
            ProgramId::from_name(pending.draft.name.as_str()).unique(&taken)
        }
    };
    let program = Program::new(id.clone(), pending.draft, pending.grants, placement);
    let path = file(&id, ".json")?;
    sdcard::write_replacing(&path, serde_json::to_string_pretty(&program)?.as_bytes())?;
    let state = pending.state.unwrap_or_else(|| "{}".into());
    if let Ok(p) = file(&id, ".state.json") {
        sdcard::write_replacing(&p, state.as_bytes()).ok();
    }
    // A revision keeps what the program stored; the rounds' changes go on top.
    if let Err(e) = CardStore(id.clone()).apply(&pending.store) {
        log::warn!("live {}: writing its store: {e}", id.as_str());
    }
    let entry = Entry::new(program.clone(), Duration::ZERO);
    if existing.is_some() {
        UiHandle.send(UiEvent::ClearLive { id: id.as_str().to_owned() });
    }
    let at = match (in_place, existing) {
        (Some(i), _) => {
            programs[i] = entry;
            i
        }
        // "Make it the home screen": the newest home page comes first.
        (None, existing) => {
            if let Some(i) = existing {
                programs.remove(i);
            }
            programs.insert(0, entry);
            0
        }
    };
    let place = place_of(&programs, at);
    save_order(&programs);
    drop(programs);
    refresh();
    Ok((program, place))
}

/// A program as listed to the owner and the assistant.
pub struct Summary {
    pub id: String,
    pub name: String,
    pub purpose: String,
    /// "every 15 min", "at 07:00 and 18:30, and when the screen wakes".
    pub schedule: String,
    pub every_minutes: Option<u16>,
    pub at: Vec<String>,
    pub on_wake: bool,
    pub attention: Attention,
    pub placement: Placement,
    pub place: Place,
    pub level: voice_core::live::Level,
    pub enabled: bool,
    pub last: Option<String>,
    pub needs_permission: Option<String>,
    pub tools: Vec<String>,
    pub hosts: Vec<String>,
    /// The tokens its runs used, if any were counted.
    pub usage: Option<voice_core::usage::Totals>,
}

pub fn list() -> Vec<Summary> {
    let programs = PROGRAMS.lock().expect("live lock");
    programs
        .iter()
        .enumerate()
        .map(|(i, e)| Summary {
            id: e.program.id.as_str().to_owned(),
            name: e.program.name.as_str().to_owned(),
            purpose: e.program.purpose.as_str().to_owned(),
            schedule: schedule_text(&e.program.schedule, e.program.on_wake),
            every_minutes: e.program.schedule.every_minutes(),
            at: e.program.schedule.times().into_iter().flat_map(|t| t.iter()).map(|t| t.to_string()).collect(),
            on_wake: e.program.on_wake == OnWake::Run,
            attention: e.program.attention,
            placement: e.program.placement,
            place: place_of(&programs, i),
            level: e.program.level,
            enabled: e.program.enabled,
            last: e.last.clone(),
            needs_permission: e.needs_permission.clone(),
            tools: e.program.grants.iter().map(|g| g.tool.clone()).collect(),
            hosts: e.program.fetch_hosts.iter().map(str::to_owned).collect(),
            usage: crate::usage::of_program(e.program.id.as_str()),
        })
        .collect()
}

/// Where a program is on the home screen: the first of the pages is the first one listed.
fn place_of(programs: &[Entry], i: usize) -> Place {
    match programs[i].program.placement {
        Placement::Card => Place::Card,
        Placement::Home if programs[..i].iter().any(|e| e.program.placement == Placement::Home) => Place::Page,
        Placement::Home => Place::FirstPage,
    }
}

/// The program named (by id, or by name ignoring case).
fn find(programs: &[Entry], query: &str) -> Result<usize> {
    let q = query.trim().to_lowercase();
    programs
        .iter()
        .position(|e| e.program.id.as_str() == q || e.program.name.as_str().to_lowercase() == q)
        .or_else(|| {
            let matches: Vec<usize> =
                programs.iter().enumerate().filter(|(_, e)| e.program.name.as_str().to_lowercase().contains(&q)).map(|(i, _)| i).collect();
            (matches.len() == 1).then(|| matches[0])
        })
        .ok_or_else(|| anyhow!("there is no live program called {query:?}"))
}

/// A saved program as a draft to change (`live_edit`), and where it shows.
pub fn draft_of(query: &str) -> Result<(Draft, Placement)> {
    let programs = PROGRAMS.lock().expect("live lock");
    let entry = &programs[find(&programs, query)?];
    Ok((entry.program.draft(), entry.program.placement))
}

/// Pauses or resumes a program; its name.
pub fn set_enabled(query: &str, enabled: bool) -> Result<String> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    let i = find(&programs, query)?;
    let entry = &mut programs[i];
    entry.program.enabled = enabled;
    entry.next = Next::after(Duration::ZERO, Trigger::Start, false);
    entry.armed = None;
    let path = file(&entry.program.id, ".json")?;
    sdcard::write_replacing(&path, serde_json::to_string_pretty(&entry.program)?.as_bytes())?;
    if !enabled {
        entry.scene = None;
        UiHandle.send(UiEvent::ClearLive { id: entry.program.id.as_str().to_owned() });
    }
    let name = entry.program.name.as_str().to_owned();
    drop(programs);
    send(Job::Changed).ok();
    refresh();
    Ok(name)
}

/// Moves a program on the home screen; its name and where it is now (making the only page a
/// page leaves it the first).
pub fn place(query: &str, place: Place) -> Result<(String, Place)> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    let mut i = find(&programs, query)?;
    programs[i].program.placement = place.placement();
    if place == Place::FirstPage {
        let entry = programs.remove(i);
        programs.insert(0, entry);
        i = 0;
    }
    let entry = &programs[i];
    let path = file(&entry.program.id, ".json")?;
    sdcard::write_replacing(&path, serde_json::to_string_pretty(&entry.program)?.as_bytes())?;
    save_order(&programs);
    if let Some(scene) = entry.scene.clone().filter(|_| entry.program.enabled && !authoring()) {
        UiHandle.send(UiEvent::LiveScene { id: entry.program.id.as_str().to_owned(), placement: entry.program.placement, scene: Box::new(scene) });
    }
    let done = (entry.program.name.as_str().to_owned(), place_of(&programs, i));
    drop(programs);
    refresh();
    Ok(done)
}

/// Moves a program one place along in the order (the order of the home screen's pages, and of
/// the programs' cards on it); its name. At the end already, it stays.
pub fn move_one(query: &str, toward: w7c_ui::Toward) -> Result<String> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    let i = find(&programs, query)?;
    let other = match toward {
        w7c_ui::Toward::Earlier => i.checked_sub(1),
        w7c_ui::Toward::Later => Some(i + 1).filter(|&j| j < programs.len()),
    };
    let name = programs[i].program.name.as_str().to_owned();
    if let Some(other) = other {
        programs.swap(i, other);
        save_order(&programs);
        drop(programs);
        // The screen puts the programs' scenes in the order they're listed in.
        refresh();
    }
    Ok(name)
}

/// Turns the home screen to a program (its page, or the page its cards are on); its name.
pub fn show(query: &str) -> Result<String> {
    let programs = PROGRAMS.lock().expect("live lock");
    let entry = &programs[find(&programs, query)?];
    let name = entry.program.name.as_str().to_owned();
    if !entry.program.enabled {
        bail!("{name} is paused, so it isn't on the screen; resume it first");
    }
    UiHandle.send(UiEvent::ShowLive { id: entry.program.id.as_str().to_owned() });
    Ok(name)
}

/// The scenes running programs have on screen, with where they go.
pub fn scenes() -> Vec<(Placement, Scene)> {
    PROGRAMS
        .lock()
        .expect("live lock")
        .iter()
        .filter(|e| e.program.enabled && !authoring())
        .filter_map(|e| e.scene.clone().map(|s| (e.program.placement, s)))
        .collect()
}

/// Removes a program and its files; its name.
pub fn delete(query: &str) -> Result<String> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    let i = find(&programs, query)?;
    let entry = programs.remove(i);
    for suffix in [".json", ".state.json", ".log"] {
        if let Ok(path) = file(&entry.program.id, suffix) {
            std::fs::remove_file(path).ok();
        }
    }
    if let Ok(path) = file(&entry.program.id, ".store") {
        std::fs::remove_dir_all(path).ok();
    }
    crate::usage::forget_program(entry.program.id.as_str());
    UiHandle.send(UiEvent::ClearLive { id: entry.program.id.as_str().to_owned() });
    save_order(&programs);
    drop(programs);
    refresh();
    Ok(entry.program.name.as_str().to_owned())
}

/// Sends the programs to the lists screen.
pub fn refresh() {
    let rows = list()
        .into_iter()
        .map(|p| {
            let place = match p.place {
                Place::Card => "a card",
                Place::Page => "a page",
                Place::FirstPage => "the first page",
            };
            let mut detail = format!("{} · {place}", capitalized(&p.schedule));
            if let Some(allows) = p.attention.allows() {
                detail.push_str(&format!(" · {allows}"));
            }
            if !p.enabled {
                detail.push_str(" · paused");
            }
            if let Some(tool) = &p.needs_permission {
                detail.push_str(&format!(" · needs permission for {tool}"));
            } else if let Some(last) = &p.last {
                detail.push_str(&format!(" · last run {last}"));
            }
            if let Some(usage) = &p.usage {
                detail.push_str(&format!(" · tokens today {}, month {}", usage.today.brief(), usage.kept.brief()));
            }
            let failing = p.needs_permission.is_some() || p.last.as_deref().is_some_and(|l| l.starts_with("failed"));
            w7c_ui::LiveRow { id: p.id, name: p.name, detail, enabled: p.enabled, failing, place: p.place }
        })
        .collect();
    UiHandle.send(UiEvent::LivePrograms(rows));
}

/// Runs a program now; its name.
pub fn run_now(query: &str) -> Result<String> {
    let (id, name) = {
        let programs = PROGRAMS.lock().expect("live lock");
        let i = find(&programs, query)?;
        (programs[i].program.id.clone(), programs[i].program.name.as_str().to_owned())
    };
    send(Job::RunNow(id))?;
    Ok(name)
}

/// The last lines of a program's run log.
pub fn log_tail(query: &str, lines: usize) -> Result<String> {
    let id = {
        let programs = PROGRAMS.lock().expect("live lock");
        programs[find(&programs, query)?].program.id.clone()
    };
    let text = std::fs::read_to_string(file(&id, ".log")?).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    Ok(all[all.len().saturating_sub(lines)..].join("\n"))
}

/// Answers the test round on screen, if any (the dev console's `/approve`, for testing).
#[cfg(feature = "dev-console")]
pub fn approve_pending(verdict: Verdict) -> bool {
    let id = PENDING.lock().expect("pending lock").as_ref().map(|p| p.id);
    id.is_some_and(|id| send(Job::Approve { id, verdict }).is_ok())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
