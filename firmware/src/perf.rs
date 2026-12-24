//! Where the processor time and memory go (`--features perf`): runs once, a minute after boot, and
//! logs its findings as `perf:` lines. Each step holds for a few seconds with a known set of
//! speech stages running, and logs every task's share of its core. FreeRTOS charges interrupts to
//! the task they interrupt, so those are measured apart, by a task nothing else can preempt
//! watching the cycle counter for gaps.

use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;

use crate::audio::{STAGE_AEC, STAGE_VAD};
use crate::task::{Stack, spawn};

/// After the live programs have started.
const START_AFTER: Duration = Duration::from_secs(60);
/// How long the gap watcher holds a core: short enough for the microphone's DMA buffers.
const WATCH: Duration = Duration::from_millis(40);
/// Cycles between two looks at the counter that can only be an interrupt.
const GAP: u32 = 400;
const MHZ: u32 = 240;

pub fn start() -> Result<()> {
    spawn(c"perf", Core::Core1, 3, Stack::Psram(16 * 1024), run)?;
    Ok(())
}

/// The device has restarted itself: the panel's interrupts are on core 0 this time, to compare.
pub fn restarted() -> bool {
    // SAFETY: plain query.
    unsafe { sys::esp_reset_reason() == sys::esp_reset_reason_t_ESP_RST_SW }
}

fn run() {
    crate::alloc::prefer_psram();
    std::thread::sleep(START_AFTER);
    log::info!("perf: begin, panel on core {}", u8::from(!restarted()));
    screens();
    memory();
    interrupts(Core::Core0, "core 0");
    interrupts(Core::Core1, "core 1");
    crate::audio::microbench();
    wrong_frames("a quiet screen", &mut || ());
    // What may hold interrupts off, on either core.
    for core in [Core::Core0, Core::Core1] {
        let on = move |name: &str, work: fn()| {
            wrong_frames(&format!("core {}, 5 times: {name}", core as u32), &mut || {
                spawn(c"perf-load", core, 3, Stack::Psram(8 * 1024), work).map(|t| t.join().ok()).ok();
            });
        };
        on("finding PSRAM's largest free block", || {
            // SAFETY: plain heap query.
            std::hint::black_box(unsafe { sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM) });
        });
        on("ESP-IDF growing a 100 KB block", || grow(true));
        on("our allocator growing one", || grow(false));
    }
    for (name, load) in [("scrolling", Load::Scroll), ("scrolling + tools made", Load::ScrollTools)] {
        crate::audio::set_stages(0);
        std::thread::sleep(Duration::from_secs(3));
        wrong_frames(name, &mut || after_wake(name, load));
    }
    crate::audio::release_stages();
    if restarted() {
        log::info!("perf: end");
    } else {
        log::info!("perf: restarting");
        std::thread::sleep(Duration::from_secs(1));
        // SAFETY: nothing is being recorded or stored: whoever flashed this checked it's idle.
        unsafe { sys::esp_restart() };
    }
}

/// Logs how many frames the panel shows wrong while `work` runs (5 times, or once if it's long).
fn wrong_frames(name: &str, work: &mut dyn FnMut()) {
    let before = crate::board::lcd::irregular_frames();
    let started = Instant::now();
    for _ in 0..5 {
        work();
        std::thread::sleep(Duration::from_millis(200));
        if started.elapsed() > Duration::from_secs(5) {
            break;
        }
    }
    log::info!("perf: frames shown wrong: {} in {} ms: {name}", crate::board::lcd::irregular_frames().wrapping_sub(before), started.elapsed().as_millis());
}

/// Grows a 100 KB block that can't grow in place, with ESP-IDF's `realloc` or our allocator's.
fn grow(idf: bool) {
    crate::alloc::prefer_psram();
    if idf {
        // SAFETY: plain heap calls; both blocks are freed.
        unsafe {
            let block = sys::heap_caps_malloc(100 * 1024, sys::MALLOC_CAP_SPIRAM);
            let behind = sys::heap_caps_malloc(64, sys::MALLOC_CAP_SPIRAM);
            let grown = sys::heap_caps_realloc(block, 140 * 1024, sys::MALLOC_CAP_SPIRAM);
            sys::heap_caps_free(if grown.is_null() { block } else { grown });
            sys::heap_caps_free(behind);
        }
    } else {
        let mut block = vec![1u8; 100 * 1024];
        let behind = std::hint::black_box(vec![1u8; 64]);
        block.reserve_exact(40 * 1024);
        std::hint::black_box((&block, &behind));
    }
    // SAFETY: plain query of the running task, which is about to end.
    crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
}

/// Drags the home screen up and down for a while.
fn scroll() {
    for _ in 0..8 {
        crate::ui::remote::drag((400, 330), (400, 130), 12);
        crate::ui::remote::drag((400, 130), (400, 330), 12);
    }
}

/// Scrolls the home screen, then opens and closes screens, with nobody speaking: the UI's own log
/// lines (`UI: … frames in 10 s`, `touch to frame`) say how fast.
fn screens() {
    log::info!("perf: ui: scrolling");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(21) {
        scroll();
        while !crate::ui::remote::played() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    log::info!("perf: ui: opening screens");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(21) {
        // The top bar's lists and settings buttons, then each screen's way back.
        for (open, back) in [((606, 20), (28, 68)), ((726, 20), (28, 24))] {
            for at in [open, back] {
                crate::ui::remote::tap(at.0, at.1);
                std::thread::sleep(Duration::from_millis(700));
            }
        }
    }
    log::info!("perf: ui: end");
}

fn memory() {
    for (name, caps) in [
        ("internal", sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT),
        ("internal, DMA", sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_DMA),
        ("PSRAM", sys::MALLOC_CAP_SPIRAM),
    ] {
        // SAFETY: plain heap queries.
        let (free, min, largest) = unsafe {
            (sys::heap_caps_get_free_size(caps), sys::heap_caps_get_minimum_free_size(caps), sys::heap_caps_get_largest_free_block(caps))
        };
        log::info!("perf: heap {name}: {} KB free, min {} KB, largest block {} KB", free / 1024, min / 1024, largest / 1024);
    }
    for t in tasks().iter().filter(|t| t.stack_internal) {
        log::info!("perf: internal stack of {} (core {}, priority {}): {} B never used", t.name, t.core, t.priority, t.stack_left);
    }
}

struct Task {
    id: u32,
    name: String,
    core: i32,
    priority: u32,
    time: u32,
    stack_left: u32,
    stack_internal: bool,
}

fn tasks() -> Vec<Task> {
    // SAFETY: the array holds as many entries as FreeRTOS is told; names are copied at once.
    unsafe {
        let room = sys::uxTaskGetNumberOfTasks() + 8;
        let mut status: Vec<sys::TaskStatus_t> = Vec::with_capacity(room as usize);
        let n = sys::uxTaskGetSystemState(status.as_mut_ptr(), room, std::ptr::null_mut());
        status.set_len(n as usize);
        status
            .iter()
            .map(|t| Task {
                id: t.xTaskNumber as u32,
                name: std::ffi::CStr::from_ptr(t.pcTaskName).to_string_lossy().into_owned(),
                core: match sys::xTaskGetCoreID(t.xHandle) {
                    core @ (0 | 1) => core,
                    _ => -1, // either
                },
                priority: t.uxCurrentPriority as u32,
                time: t.ulRunTimeCounter as u32,
                stack_left: t.usStackHighWaterMark as u32,
                stack_internal: (0x3fc8_0000..0x3fd0_0000).contains(&(t.pxStackBase as usize)),
            })
            .collect()
    }
}

/// The share of `core` that interrupts take, their number and the longest.
fn interrupts(core: Core, name: &'static str) {
    let (found, result) = std::sync::mpsc::channel();
    let watched = spawn(c"perf-gaps", core, 24, Stack::Internal(4 * 1024), move || {
        let now = || -> u32 {
            let c: u32;
            // SAFETY: reads the cycle counter.
            unsafe { core::arch::asm!("rsr.ccount {0}", out(reg) c, options(nomem, nostack)) };
            c
        };
        let total = WATCH.as_micros() as u32 * MHZ;
        let (begun, mut last) = (now(), now());
        let (mut stolen, mut count, mut longest) = (0u32, 0u32, 0u32);
        while last.wrapping_sub(begun) < total {
            let t = now();
            let gap = t.wrapping_sub(last);
            if gap > GAP {
                stolen += gap;
                count += 1;
                longest = longest.max(gap);
            }
            last = t;
        }
        found.send((stolen, count, longest, total)).ok();
    });
    match watched.map(|_| result.recv()) {
        Ok(Ok((stolen, count, longest, total))) => log::info!(
            "perf: interrupts on {name}: {:.1}% of the time, {} a second, longest {} us",
            stolen as f32 * 100.0 / total as f32,
            count * 1000 / WATCH.as_millis() as u32,
            longest / MHZ
        ),
        _ => log::warn!("perf: the interrupt watch on {name} failed"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Load {
    None,
    /// The home screen dragged up and down.
    Scroll,
    /// That, and the request's tools built once, as at a wake word.
    ScrollTools,
}

/// Turns VAD and AEC on with `load` on core 1, and logs every 250 ms how free the AFE's ring is
/// and how long a task like the agent's (core 0, priority 4) waits to run.
fn after_wake(name: &str, load: Load) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let stop = Arc::new(AtomicBool::new(false));
    let longest = Arc::new(AtomicU32::new(0));
    let (s, l) = (stop.clone(), longest.clone());
    let waiter = spawn(c"perf-wait", Core::Core0, 4, Stack::Psram(4 * 1024), move || {
        while !s.load(Ordering::Relaxed) {
            let started = Instant::now();
            std::thread::sleep(Duration::from_millis(5));
            let late = started.elapsed().as_millis() as u32;
            if late > l.load(Ordering::Relaxed) {
                l.store(late, Ordering::Relaxed);
            }
        }
    });
    let loader = (load == Load::ScrollTools).then(|| {
        spawn(c"perf-load", Core::Core1, 3, Stack::Psram(32 * 1024), || {
            crate::alloc::prefer_psram();
            let started = Instant::now();
            crate::agent::make_for_perf();
            log::info!("perf: tools built in {} ms", started.elapsed().as_millis());
            // SAFETY: plain query of the running task, which is about to end.
            crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
        })
    });
    if load != Load::None {
        scroll();
    }
    let frames = crate::ui::last_frame();
    let ring = &crate::audio::RING_FREE;
    let before = tasks();
    let started = Instant::now();
    crate::audio::set_stages(STAGE_VAD | STAGE_AEC);
    let mut line = String::new();
    for _ in 0..24 {
        longest.store(0, Ordering::Relaxed);
        ring[1].store(1000, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(250));
        line.push_str(&format!(" {}/{}", ring[1].load(Ordering::Relaxed) / 10, longest.load(Ordering::Relaxed)));
    }
    let us = started.elapsed().as_micros() as f32;
    let after = tasks();
    stop.store(true, Ordering::Relaxed);
    log::info!("perf: after wake, {name}: ring free %/agent-like wait ms, every 250 ms:{line}");
    let mut shares = String::new();
    for t in &after {
        if let Some(b) = before.iter().find(|b| b.id == t.id) {
            let percent = t.time.wrapping_sub(b.time) as f32 * 100.0 / us;
            if percent >= 0.5 {
                shares.push_str(&format!(" {} {percent:.0}%", t.name));
            }
        }
    }
    log::info!("perf: after wake, {name}:{shares} | last frame {frames:?} -> {:?}", crate::ui::last_frame());
    waiter.map(|t| t.join().ok()).ok();
    loader.map(|t| t.map(|t| t.join().ok()).ok());
}
