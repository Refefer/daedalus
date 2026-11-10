//! Live programs: small programs the assistant writes with the owner that keep part of the screen
//! up to date (see `docs/live-programs.md`, `voice_core::live` and [`run`]).
//!
//! Programs are kept on the memory card (`/sdcard/w7c/live-<id>.json`, with `.state.json` and a
//! `.log`), and run on the `live` thread on their schedules: never during a conversation turn,
//! not at night (night mode), backing off when they fail. Their scenes go to the canvas's live
//! slot, never to the stored home scene. A test round (`preview`) runs a draft the same way, then
//! shows its result with Approve buttons; only the owner's tap approves (the buttons carry a
//! reserved action with a random id, answered by the UI, as `crate::confirm` does).

pub mod js;
mod run;

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use serde_json::json;
use voice_core::live::{Draft, Grants, Placement, Program, ProgramId, every_text};
use voice_core::scene::{Scene, ToolAction};
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::board::sdcard;
use crate::task::{Stack, spawn};
use run::{Mode, Report};

/// The action the test round's approval buttons carry (no tool has this name).
pub const APPROVE_ACTION: &str = "w7c_live";
/// A program that can't run (busy, no clock) tries again after this.
const RETRY: Duration = Duration::from_secs(30);
const MAX_BACKOFF_MINUTES: u64 = 60;
/// Longest wait for a test round.
const PREVIEW_WAIT: Duration = Duration::from_secs(180);
const MAX_LOG: usize = 16 * 1024;
const MAX_PROGRAMS: usize = 12;

struct Entry {
    program: Program,
    state: String,
    next_due: Instant,
    failures: u32,
    last: Option<String>,
    needs_permission: Option<String>,
    llm_uses: VecDeque<Instant>,
    /// What it last put on screen, while it's shown (for the agent's map of the screen).
    scene: Option<Scene>,
}

/// A test round's draft, waiting for the owner's tap.
struct Pending {
    id: u32,
    draft: Draft,
    grants: Grants,
    state: Option<String>,
    /// What's on screen: the test round's cards and the approval card.
    shown: Option<Scene>,
}

enum Job {
    Preview { draft: Draft, reply: Sender<String> },
    Approve { id: u32, placement: Option<Placement> },
    RunNow(ProgramId),
    Changed,
}

static PROGRAMS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static JOBS: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
/// A test round was approved or dismissed since the agent last asked (authoring is over).
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Whether a test round was approved or dismissed since the last call.
pub fn take_finished() -> bool {
    FINISHED.swap(false, Ordering::AcqRel)
}

fn file(id: &ProgramId, suffix: &str) -> std::io::Result<std::path::PathBuf> {
    sdcard::data_file(&format!("live-{}{suffix}", id.as_str()))
}

/// Loads the programs from the card and starts the `live` thread.
pub fn start() -> Result<()> {
    let mut loaded = Vec::new();
    if let Ok(dir) = sdcard::data_file("").and_then(std::fs::read_dir) {
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix("live-").and_then(|n| n.strip_suffix(".json")) else { continue };
            if id.ends_with(".state") {
                continue;
            }
            match std::fs::read(entry.path()).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Program>(&b).map_err(|e| e.to_string())) {
                Ok(program) => {
                    let state = file(&program.id, ".state.json").and_then(std::fs::read_to_string).unwrap_or_else(|_| "{}".into());
                    loaded.push(Entry {
                        program,
                        state,
                        next_due: Instant::now() + Duration::from_secs(20),
                        failures: 0,
                        last: None,
                        needs_permission: None,
                        llm_uses: VecDeque::new(),
                        scene: None,
                    });
                }
                Err(e) => log::warn!("live program {name}: {e}; skipped"),
            }
        }
    }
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
            programs
                .iter()
                .filter(|e| e.program.enabled)
                .map(|e| e.next_due.saturating_duration_since(Instant::now()))
                .min()
                .unwrap_or(Duration::from_secs(3600))
                .min(Duration::from_secs(60))
        };
        match jobs.recv_timeout(wait) {
            Ok(Job::Preview { draft, reply }) => {
                reply.send(preview_now(draft)).ok();
            }
            Ok(Job::Approve { id, placement }) => approve_now(id, placement),
            Ok(Job::RunNow(id)) => run_scheduled(&id),
            Ok(Job::Changed) => {}
            Err(RecvTimeoutError::Timeout) => {
                let due: Vec<ProgramId> = PROGRAMS
                    .lock()
                    .expect("live lock")
                    .iter()
                    .filter(|e| e.program.enabled && e.next_due <= Instant::now())
                    .map(|e| e.program.id.clone())
                    .collect();
                for id in due {
                    run_scheduled(&id);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn never() -> bool {
    false
}

fn night_now() -> bool {
    let night = crate::settings::current().display.night;
    crate::clock::local_time().is_some_and(|t| night.covers(t.hour, t.minute))
}

fn run_scheduled(id: &ProgramId) {
    let Some((program, state, llm_left)) = ({
        let mut programs = PROGRAMS.lock().expect("live lock");
        programs.iter_mut().find(|e| e.program.id == *id).map(|e| {
            e.llm_uses.retain(|t| t.elapsed() < Duration::from_secs(3600));
            let left = e.program.llm_per_hour.get().saturating_sub(e.llm_uses.len() as u8);
            (e.program.clone(), e.state.clone(), left)
        })
    }) else {
        return;
    };
    let postpone = |by: Duration| {
        if let Some(e) = PROGRAMS.lock().expect("live lock").iter_mut().find(|e| e.program.id == *id) {
            e.next_due = Instant::now() + by;
        }
    };
    if crate::agent::busy() || crate::clock::local_time().is_none() {
        return postpone(RETRY);
    }
    if night_now() {
        return postpone(Duration::from_secs(10 * 60));
    }
    let report = run::run(&program, Mode::Scheduled, &state, llm_left, never);
    finish(&program, report);
}

/// Applies a scheduled run's report: the scene, the state, the status and the next run.
fn finish(program: &Program, report: Report) {
    let id = &program.id;
    if let Some(scene) = report.scene.clone() {
        if let Some(e) = PROGRAMS.lock().expect("live lock").iter_mut().find(|e| e.program.id == *id) {
            e.scene = Some(scene.clone());
        }
        UiHandle.send(UiEvent::LiveScene { id: id.as_str().to_owned(), placement: program.placement, scene: Box::new(scene) });
    }
    if let Some(state) = &report.state
        && let Err(e) = file(id, ".state.json").and_then(|p| sdcard::write_replacing(&p, state.as_bytes()))
    {
        log::warn!("live {}: saving state: {e}", id.as_str());
    }
    let summary = match &report.error {
        None => format!("ok in {} ms", report.elapsed.as_millis()),
        Some(e) => format!("failed: {}", e.lines().next().unwrap_or(e)),
    };
    log::info!("live {}: {summary}", id.as_str());
    append_log(id, &report, &summary);
    let mut programs = PROGRAMS.lock().expect("live lock");
    let Some(entry) = programs.iter_mut().find(|e| e.program.id == *id) else { return };
    for _ in 0..report.llm_used {
        entry.llm_uses.push_back(Instant::now());
    }
    if let Some(state) = report.state {
        entry.state = state;
    }
    entry.needs_permission = report.needs_permission;
    entry.last = Some(summary);
    let every = Duration::from_secs(u64::from(entry.program.every_minutes.get()) * 60);
    if report.error.is_some() {
        entry.failures += 1;
        let backoff = Duration::from_secs(60 * (1u64 << entry.failures.min(6)).min(MAX_BACKOFF_MINUTES));
        entry.next_due = Instant::now() + backoff.min(every.max(Duration::from_secs(60)));
    } else {
        entry.failures = 0;
        entry.next_due = Instant::now() + every;
    }
    drop(programs);
    refresh();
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
pub fn preview(draft: Draft, cancel: fn() -> bool) -> Result<String> {
    let (tx, rx) = mpsc::channel();
    send(Job::Preview { draft, reply: tx })?;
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

fn preview_now(draft: Draft) -> String {
    // A draft revised in the same session keeps the tools already allowed for it, and so does a
    // saved program being changed (same name).
    let grants = PENDING.lock().expect("pending lock").as_ref().filter(|p| p.draft.name == draft.name).map(|p| p.grants.clone());
    let grants = grants.or_else(|| {
        let programs = PROGRAMS.lock().expect("live lock");
        programs.iter().find(|e| e.program.name == draft.name).map(|e| e.program.grants.clone())
    });
    let program = Program::new(ProgramId::from_name("preview"), draft.clone(), grants.unwrap_or_default(), Placement::Card);
    let report = run::run(&program, Mode::Preview, "{}", draft.llm_per_hour.get().max(1), never);
    // SAFETY: hardware RNG.
    let id = unsafe { sys::esp_random() };
    let shown = show_preview(id, &program, &report);
    let map = shown.as_ref().map(Scene::layout_map);
    let rendered = shown.as_ref().is_some_and(|s| s.cards().len() > 1) || report.scene.is_none();
    *PENDING.lock().expect("pending lock") =
        Some(Pending { id, draft, grants: report.grants.clone(), state: report.state.clone(), shown });
    let mut out = match &report.error {
        None => format!("The test round ran in {} ms.", report.elapsed.as_millis()),
        Some(e) => format!("The test round failed: {e}"),
    };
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
            if let Some(map) = map.as_deref().filter(|_| rendered) {
                out.push_str(&format!("\nOn screen now, its cards with the approval card below them:\n{map}"));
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
        out.push_str("\nThe result is on the screen with Approve buttons; the user taps one to keep the program running.");
    }
    out
}

/// Shows the test round's scene with an approval card (or just the error); what is shown.
fn show_preview(id: u32, program: &Program, report: &Report) -> Option<Scene> {
    let button = |label: &str, placement: &str| {
        json!({ "type": "button", "label": label, "action": { "tool": APPROVE_ACTION, "args": { "id": id, "placement": placement } } })
    };
    let mut cards: Vec<serde_json::Value> = Vec::new();
    if let Some(scene) = &report.scene {
        for card in scene.cards().iter().take(6) {
            cards.push(serde_json::to_value(card).unwrap_or_default());
        }
    }
    let approval = match &report.error {
        None => json!({ "span": 4, "title": format!("Keep \"{}\" running {}?", program.name.as_str(), every_text(program.every_minutes.get())), "widgets": [
            button("Make it the home screen", "home"), button("Add it to home as a card", "card"), button("Not now", "none"),
        ] }),
        Some(e) => json!({ "span": 4, "title": "The test round failed", "widgets": [
            { "type": "text", "text": e.chars().take(600).collect::<String>() }, button("Close", "none"),
        ] }),
    };
    cards.push(approval);
    let scene = json!({ "title": format!("Test round: {}", program.name.as_str()), "keep": "session", "cards": cards });
    let scene = Scene::parse(&scene.to_string()).or_else(|e| {
        log::warn!("live preview scene: {e}");
        let fallback = json!({ "title": "Test round", "keep": "session", "cards": [approval_only(id, program)] });
        Scene::parse(&fallback.to_string())
    });
    let scene = scene.ok()?;
    UiHandle.send(UiEvent::Scene(Box::new(scene.clone())));
    Some(scene)
}

fn approval_only(id: u32, program: &Program) -> serde_json::Value {
    let button = |label: &str, placement: &str| {
        json!({ "type": "button", "label": label, "action": { "tool": APPROVE_ACTION, "args": { "id": id, "placement": placement } } })
    };
    json!({ "span": 4, "title": format!("Keep \"{}\" running?", program.name.as_str()), "widgets": [
        button("Make it the home screen", "home"), button("Add it to home as a card", "card"), button("Not now", "none"),
    ] })
}

/// The test round on screen, waiting for the owner's tap (its cards and the approval card).
pub fn preview_shown() -> Option<Scene> {
    PENDING.lock().expect("pending lock").as_ref().and_then(|p| p.shown.clone())
}

/// The test round's buttons were dismissed (Home): as "Not now".
pub fn dismiss_preview() {
    let id = PENDING.lock().expect("pending lock").as_ref().map(|p| p.id);
    if let Some(id) = id {
        send(Job::Approve { id, placement: None }).ok();
    }
}

/// Takes a tap on a test round's buttons; true when `action` was one.
pub fn answer(action: &ToolAction) -> bool {
    if action.tool != APPROVE_ACTION {
        return false;
    }
    let id = action.args.get("id").and_then(serde_json::Value::as_u64);
    let placement = match action.args.get("placement").and_then(serde_json::Value::as_str) {
        Some("home") => Some(Placement::Home),
        Some("card") => Some(Placement::Card),
        _ => None,
    };
    if let Some(id) = id.and_then(|i| u32::try_from(i).ok()) {
        send(Job::Approve { id, placement }).ok();
    }
    true
}

fn approve_now(id: u32, placement: Option<Placement>) {
    let pending = {
        let mut slot = PENDING.lock().expect("pending lock");
        if slot.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        slot.take().expect("checked")
    };
    UiHandle.send(UiEvent::ClearScene);
    FINISHED.store(true, Ordering::Release);
    let Some(placement) = placement else {
        crate::agent::send(crate::agent::Request::Note("The user dismissed the test round.".into()));
        return;
    };
    let saved = save_new(pending, placement);
    let place = if placement == Placement::Home { "as the home screen" } else { "as a card on the home screen" };
    // The owner reads one line; the assistant is told what happened.
    let (shown, note) = match &saved {
        Ok(program) => {
            let every = every_text(program.every_minutes.get());
            (
                format!("Saved \"{}\": runs {every}, {place}.", program.name.as_str()),
                format!("The user approved the live program \"{}\": it now runs {every}, {place}.", program.name.as_str()),
            )
        }
        Err(e) => (format!("Couldn't save the program: {e:#}"), format!("Saving the approved live program failed: {e:#}")),
    };
    UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: shown });
    crate::agent::send(crate::agent::Request::Note(note));
    if let Ok(program) = saved {
        run_scheduled(&program.id);
    }
}

fn save_new(pending: Pending, placement: Placement) -> Result<Program> {
    let mut programs = PROGRAMS.lock().expect("live lock");
    // The same name replaces the program (a revision); otherwise a new id.
    let existing = programs.iter().position(|e| e.program.name == pending.draft.name);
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
    let entry = Entry {
        program: program.clone(),
        state,
        next_due: Instant::now(),
        failures: 0,
        last: None,
        needs_permission: None,
        llm_uses: VecDeque::new(),
        scene: None,
    };
    match existing {
        Some(i) => {
            UiHandle.send(UiEvent::ClearLive { id: id.as_str().to_owned() });
            programs[i] = entry;
        }
        None => programs.push(entry),
    }
    drop(programs);
    refresh();
    Ok(program)
}

/// A program as listed to the owner and the assistant.
pub struct Summary {
    pub id: String,
    pub name: String,
    pub purpose: String,
    pub every_minutes: u16,
    pub placement: Placement,
    pub level: voice_core::live::Level,
    pub enabled: bool,
    pub last: Option<String>,
    pub needs_permission: Option<String>,
    pub tools: Vec<String>,
    pub hosts: Vec<String>,
}

pub fn list() -> Vec<Summary> {
    PROGRAMS
        .lock()
        .expect("live lock")
        .iter()
        .map(|e| Summary {
            id: e.program.id.as_str().to_owned(),
            name: e.program.name.as_str().to_owned(),
            purpose: e.program.purpose.as_str().to_owned(),
            every_minutes: e.program.every_minutes.get(),
            placement: e.program.placement,
            level: e.program.level,
            enabled: e.program.enabled,
            last: e.last.clone(),
            needs_permission: e.needs_permission.clone(),
            tools: e.program.grants.iter().map(|g| g.tool.clone()).collect(),
            hosts: e.program.fetch_hosts.iter().map(str::to_owned).collect(),
        })
        .collect()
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
    entry.next_due = Instant::now();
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

/// The scenes running programs have on screen, with where they go.
pub fn scenes() -> Vec<(Placement, Scene)> {
    PROGRAMS
        .lock()
        .expect("live lock")
        .iter()
        .filter(|e| e.program.enabled)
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
    UiHandle.send(UiEvent::ClearLive { id: entry.program.id.as_str().to_owned() });
    drop(programs);
    refresh();
    Ok(entry.program.name.as_str().to_owned())
}

/// Sends the programs to the lists screen.
pub fn refresh() {
    let rows = list()
        .into_iter()
        .map(|p| {
            let mut detail = format!(
                "{} · {}",
                capitalized(&every_text(p.every_minutes)),
                if p.placement == Placement::Home { "the home screen" } else { "a card" }
            );
            if !p.enabled {
                detail.push_str(" · paused");
            }
            if let Some(tool) = &p.needs_permission {
                detail.push_str(&format!(" · needs permission for {tool}"));
            } else if let Some(last) = &p.last {
                detail.push_str(&format!(" · last run {last}"));
            }
            let failing = p.needs_permission.is_some() || p.last.as_deref().is_some_and(|l| l.starts_with("failed"));
            w7c_ui::LiveRow { id: p.id, name: p.name, detail, enabled: p.enabled, failing }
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
pub fn approve_pending(placement: Option<Placement>) -> bool {
    let id = PENDING.lock().expect("pending lock").as_ref().map(|p| p.id);
    id.is_some_and(|id| send(Job::Approve { id, placement }).is_ok())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
