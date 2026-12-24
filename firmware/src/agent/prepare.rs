//! The tools part of a chat request: the definitions of the device's tools and of the approved
//! MCP tools, and their JSON (about 50 KB, most of a request, and close to half a second's work
//! on the device). Made once, after start, and kept: it is made again only when something it
//! depends on has changed ([`Basis`], the MCP tools). MCP servers are asked for their tools from
//! the wake word on, on a thread of its own, so the set is there when the transcript is.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use serde_json::Value;
use voice_core::chat::{add_narration, tools_json};

use super::tools::{self, Basis};
use crate::mcp::Offered;
use crate::task::{Stack, spawn};

/// How long the MCP servers' answer is taken as it was.
const FRESH: Duration = Duration::from_secs(60);

/// The tools offered with a request.
#[derive(Default)]
pub struct ToolSet {
    basis: Basis,
    pub offered: Vec<Offered>,
    pub definitions: Vec<Value>,
    /// The tools that got the narration parameter.
    pub narrated: Vec<String>,
    /// `definitions` as the request has them.
    pub json: String,
}

impl ToolSet {
    fn new(basis: Basis, offered: Vec<Offered>) -> Self {
        let mut definitions = tools::definitions(&offered, &basis);
        let narrated = add_narration(&mut definitions);
        let json = tools_json(&definitions);
        Self { basis, offered, definitions, narrated, json }
    }
}

struct Kept {
    tools: Arc<ToolSet>,
    /// When the MCP servers were asked; not yet, for the set made after start.
    asked: Option<Instant>,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
/// A thread is making one. Set only by the agent's thread, cleared only by that thread's helper.
static MAKING: AtomicBool = AtomicBool::new(false);
/// The conversation it was for is over.
static UNWANTED: AtomicBool = AtomicBool::new(false);

fn kept() -> MutexGuard<'static, Option<Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// The kept set, if it still suits and the MCP servers were asked lately.
fn fresh(basis: &Basis) -> Option<Arc<ToolSet>> {
    let kept = kept();
    let kept = kept.as_ref()?;
    (kept.tools.basis == *basis && kept.asked.is_some_and(|at| at.elapsed() < FRESH)).then(|| kept.tools.clone())
}

/// The set with these MCP tools: the kept one, or a new one if anything has changed.
fn made(basis: Basis, offered: Vec<Offered>, asked: Option<Instant>) -> Arc<ToolSet> {
    {
        let mut kept = kept();
        if let Some(kept) = kept.as_mut().filter(|k| k.tools.basis == basis && k.tools.offered == offered) {
            kept.asked = asked;
            return kept.tools.clone();
        }
        // Not both at once in memory.
        *kept = None;
    }
    let started = Instant::now();
    let tools = Arc::new(ToolSet::new(basis, offered));
    log::info!("tools made in {} ms ({} KB)", started.elapsed().as_millis(), tools.json.len() / 1024);
    *kept() = Some(Kept { tools: tools.clone(), asked });
    tools
}

/// Makes the device's own tools (after start, so the first conversation finds them).
pub fn begin() {
    on_thread(|| {
        made(Basis::current(false), Vec::new(), None);
    });
}

/// Gets the tools ready for the next request, unless they are or that is under way.
pub fn start(authoring: bool) {
    UNWANTED.store(false, Ordering::Release);
    let basis = Basis::current(authoring);
    if MAKING.load(Ordering::Acquire) || fresh(&basis).is_some() {
        return;
    }
    on_thread(move || {
        let offered = crate::mcp::offered(&|| UNWANTED.load(Ordering::Acquire));
        // Cut short, the answer isn't what the servers offer.
        if !UNWANTED.load(Ordering::Acquire) {
            made(basis, offered, Some(Instant::now()));
        }
    });
}

fn on_thread(work: impl FnOnce() + Send + 'static) {
    MAKING.store(true, Ordering::Release);
    let spawned = spawn(c"chat-tools", Core::Core1, 3, Stack::Psram(32 * 1024), move || {
        crate::alloc::prefer_psram();
        work();
        MAKING.store(false, Ordering::Release);
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        log::warn!("preparing the tools: {e:#}");
        MAKING.store(false, Ordering::Release);
    }
}

/// The tools for a request now (waiting for those being made).
pub fn take(authoring: bool, cancelled: fn() -> bool) -> Arc<ToolSet> {
    while MAKING.load(Ordering::Acquire) && !cancelled() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let basis = Basis::current(authoring);
    fresh(&basis).unwrap_or_else(|| {
        let offered = crate::mcp::offered(&cancelled);
        // Cut short, the answer isn't what the servers offer: they're asked again next time.
        made(basis, offered, (!cancelled()).then(Instant::now))
    })
}

/// The tools with the same MCP tools as `tools`, when something else has changed mid-turn.
pub fn again(tools: &ToolSet, authoring: bool) -> Arc<ToolSet> {
    made(Basis::current(authoring), tools.offered.clone(), Some(Instant::now()))
}

/// The conversation is over: stops asking the MCP servers.
pub fn stop() {
    UNWANTED.store(true, Ordering::Release);
}

/// Makes a set from nothing, as after start (`--features perf`).
#[cfg(feature = "perf")]
pub fn make_for_perf() {
    std::hint::black_box(&ToolSet::new(Basis::current(false), Vec::new()).json);
}
