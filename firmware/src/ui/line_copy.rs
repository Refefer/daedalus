//! Overlaps writing rendered lines into the PSRAM framebuffer with rendering the next ones: the
//! UI thread (core 1) renders each line into a slot of an internal-RAM ring, and a helper thread
//! on core 0 moves finished slots into the framebuffer. PSRAM writes were about a third of a
//! scrolling frame's cost when done inline.
//!
//! Core 0 also runs audio at higher priority, so the helper may be starved. The UI thread never
//! waits for it: when it needs a slot that is still full, it copies that line itself. Each slot
//! has a state (empty → full → copying → empty) claimed with compare-and-swap, so a line is
//! copied exactly once, by whichever thread claims it. Lines of one frame go to disjoint parts of
//! the framebuffer, so the order they land in doesn't matter.
//!
//! The helper spins briefly when the ring is empty (the next line is usually microseconds away),
//! then parks until the UI thread fills a slot: during long renders, a helper that only spun
//! would keep core 0's idle task (and the task watchdog) from ever running.

use std::cell::UnsafeCell;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::thread::Thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;

use crate::task::{Stack, spawn};
use w7c_ui::slint::platform::software_renderer::{LineBufferProvider, Rgb565Pixel};

use crate::board::LCD_WIDTH;

const SLOTS: usize = 8;

/// How long the helper spins on an empty ring before parking.
const SPIN_FOR: Duration = Duration::from_micros(200);

const EMPTY: u8 = 0;
const FULL: u8 = 1;
const COPYING: u8 = 2;

struct Slot {
    state: AtomicU8,
    pixels: UnsafeCell<[Rgb565Pixel; LCD_WIDTH]>,
    /// Destination offset in the framebuffer and pixel count.
    dst: UnsafeCell<(usize, usize)>,
}

impl Slot {
    /// Copies the slot into `framebuffer` if it is full and this thread wins the claim.
    fn try_copy(&self, framebuffer: *mut u16) -> bool {
        if self.state.compare_exchange(FULL, COPYING, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return false;
        }
        // SAFETY: the claim gives this thread exclusive access to the slot until it is marked
        // empty; the destination was checked against the framebuffer when the slot was filled,
        // and the producer keeps the framebuffer borrowed until every slot is empty.
        unsafe {
            let (dst, len) = *self.dst.get();
            let pixels = &*self.pixels.get();
            std::ptr::copy_nonoverlapping(pixels.as_ptr().cast::<u16>(), framebuffer.add(dst), len);
        }
        self.state.store(EMPTY, Ordering::Release);
        true
    }
}

struct Ring {
    slots: [Slot; SLOTS],
    /// True while a frame is being rendered; the helper spins only then.
    active: AtomicBool,
    /// The helper is parked (or about to): the producer must unpark it after filling a slot.
    parked: AtomicBool,
    framebuffer: AtomicPtr<u16>,
}

// SAFETY: slot contents are only touched by the thread that owns the slot's current state (the
// producer while empty, the claimer while copying).
unsafe impl Sync for Ring {}

/// In .bss, i.e. internal RAM (a heap allocation this size would land in PSRAM).
static RING: Ring = Ring {
    slots: [const {
        Slot {
            state: AtomicU8::new(EMPTY),
            pixels: UnsafeCell::new([Rgb565Pixel(0); LCD_WIDTH]),
            dst: UnsafeCell::new((0, 0)),
        }
    }; SLOTS],
    active: AtomicBool::new(false),
    parked: AtomicBool::new(false),
    framebuffer: AtomicPtr::new(std::ptr::null_mut()),
};

/// Handle to the helper thread; one per process.
pub struct LineCopier {
    helper: Thread,
}

impl LineCopier {
    pub fn start() -> Result<Self> {
        let handle = spawn(c"line-copy", Core::Core0, 2, Stack::Psram(3 * 1024), helper_loop)?;
        Ok(Self { helper: handle.thread().clone() })
    }

    /// A line provider for one frame into `framebuffer`; the frame's lines are all in the
    /// framebuffer once the returned value is dropped.
    pub fn frame<'a>(&'a self, framebuffer: &'a mut [Rgb565Pixel]) -> Frame<'a> {
        RING.framebuffer.store(framebuffer.as_mut_ptr().cast(), Ordering::Release);
        RING.active.store(true, Ordering::Release);
        self.helper.unpark();
        Frame { copier: self, framebuffer, next: 0 }
    }
}

pub struct Frame<'a> {
    copier: &'a LineCopier,
    /// Held so nothing else touches the framebuffer while lines are copied into it.
    framebuffer: &'a mut [Rgb565Pixel],
    /// The slot to fill next (round robin).
    next: usize,
}

impl Frame<'_> {
    /// Waits until `slot` is empty, copying its line here if the helper hasn't.
    fn reclaim(&self, slot: &Slot) {
        let framebuffer = RING.framebuffer.load(Ordering::Relaxed);
        loop {
            match slot.state.load(Ordering::Acquire) {
                EMPTY => return,
                FULL => {
                    slot.try_copy(framebuffer);
                }
                _ => std::hint::spin_loop(), // the helper is mid-copy: one line, microseconds
            }
        }
    }
}

impl LineBufferProvider for &mut Frame<'_> {
    type TargetPixel = Rgb565Pixel;

    fn process_line(&mut self, line: usize, range: Range<usize>, render_fn: impl FnOnce(&mut [Rgb565Pixel])) {
        let slot = &RING.slots[self.next];
        self.next = (self.next + 1) % SLOTS;
        self.reclaim(slot);
        let start = line * LCD_WIDTH + range.start;
        assert!(start + range.len() <= self.framebuffer.len(), "line outside the framebuffer");
        // SAFETY: the slot is empty, so this thread owns it until it is marked full.
        unsafe {
            let pixels = &mut *slot.pixels.get();
            render_fn(&mut pixels[..range.len()]);
            *slot.dst.get() = (start, range.len());
        }
        slot.state.store(FULL, Ordering::Release);
        if RING.parked.load(Ordering::Acquire) {
            self.copier.helper.unpark();
        }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        RING.active.store(false, Ordering::Release);
        for slot in &RING.slots {
            self.reclaim(slot);
        }
    }
}

fn helper_loop() {
    let mut idle_since: Option<Instant> = None;
    loop {
        if !RING.active.load(Ordering::Acquire) {
            park();
            continue;
        }
        let framebuffer = RING.framebuffer.load(Ordering::Acquire);
        let copied = RING.slots.iter().filter(|slot| slot.try_copy(framebuffer)).count();
        if copied > 0 {
            idle_since = None;
        } else if idle_since.get_or_insert_with(Instant::now).elapsed() < SPIN_FOR {
            std::hint::spin_loop();
        } else {
            idle_since = None;
            park();
        }
    }
}

/// Parks until the producer fills a slot or starts a frame. The flag is raised before the
/// final check, so a slot filled in between is either seen here or followed by an unpark (and
/// a stray unpark only makes the next `park` return at once).
fn park() {
    RING.parked.store(true, Ordering::Release);
    let pending = RING.slots.iter().any(|slot| slot.state.load(Ordering::Acquire) == FULL);
    if !pending {
        std::thread::park();
    }
    RING.parked.store(false, Ordering::Release);
}
