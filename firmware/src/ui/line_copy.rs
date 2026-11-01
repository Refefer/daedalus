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
//! A frame may also take lines from the previous frame instead of rendering them (see [`Shift`]).
//! Those are queued as chunks before rendering starts, so the helper copies them (PSRAM to PSRAM)
//! while the renderer prepares its scene; the UI thread copies what is left at the end. Chunks
//! are claimed like slots.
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

use crate::board::{LCD_HEIGHT, LCD_WIDTH};

const SLOTS: usize = 8;

/// Lines per chunk of a shift.
const CHUNK_LINES: usize = 8;
const CHUNKS: usize = LCD_HEIGHT.div_ceil(CHUNK_LINES);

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

/// Lines of the previous frame to copy into the framebuffer.
struct Chunk {
    state: AtomicU8,
    /// Source, destination offset in the framebuffer, and pixel count.
    job: UnsafeCell<(*const u16, usize, usize)>,
}

impl Chunk {
    /// Copies the chunk if it is full and this thread wins the claim (as `Slot::try_copy`).
    fn try_copy(&self, framebuffer: *mut u16) -> bool {
        if self.state.compare_exchange(FULL, COPYING, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return false;
        }
        // SAFETY: as for slots; the source frame is borrowed by the `Frame` until every chunk is
        // empty.
        unsafe {
            let (src, dst, len) = *self.job.get();
            std::ptr::copy_nonoverlapping(src, framebuffer.add(dst), len);
        }
        self.state.store(EMPTY, Ordering::Release);
        true
    }
}

struct Ring {
    slots: [Slot; SLOTS],
    chunks: [Chunk; CHUNKS],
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
    chunks: [const { Chunk { state: AtomicU8::new(EMPTY), job: UnsafeCell::new((std::ptr::null(), 0, 0)) } }; CHUNKS],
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

    /// A line provider for one frame into `framebuffer`, taking lines from the previous frame
    /// where `shift` says so; the frame's lines are all in the framebuffer once the returned
    /// value is dropped.
    pub fn frame<'a>(&'a self, framebuffer: &'a mut [Rgb565Pixel], shift: Option<Shift<'a>>) -> Frame<'a> {
        RING.framebuffer.store(framebuffer.as_mut_ptr().cast(), Ordering::Release);
        let copied = shift.as_ref().map_or(0..0, Shift::copied);
        assert!(copied.end * LCD_WIDTH <= framebuffer.len(), "shifted lines outside the framebuffer");
        if let Some(shift) = &shift {
            for (chunk, first) in RING.chunks.iter().zip(copied.clone().step_by(CHUNK_LINES)) {
                let lines = CHUNK_LINES.min(copied.end - first);
                let from = first.saturating_add_signed(shift.by) * LCD_WIDTH;
                let src = shift.previous[from..from + lines * LCD_WIDTH].as_ptr();
                // SAFETY: every chunk is empty between frames (see `Drop`), so this thread owns it.
                unsafe { *chunk.job.get() = (src, first * LCD_WIDTH, lines * LCD_WIDTH) };
                chunk.state.store(FULL, Ordering::Release);
            }
        }
        RING.active.store(true, Ordering::Release);
        self.helper.unpark();
        Frame { copier: self, framebuffer, shift, copied, next: 0 }
    }
}

/// Lines a frame takes from the previous frame: in a scrolled area, the lines both frames show
/// are the previous frame's lines, moved by the scroll distance.
pub struct Shift<'a> {
    /// The previous frame, complete.
    pub previous: &'a [u16],
    /// The lines that scrolled (the same in both frames).
    pub lines: Range<usize>,
    /// How far the content moved up: line `y` now shows what line `y + by` showed.
    pub by: isize,
}

impl Shift<'_> {
    /// The lines that come from the previous frame: those whose content was on screen there.
    fn copied(&self) -> Range<usize> {
        let (start, end) = (self.lines.start as isize, self.lines.end as isize);
        let range = (start - self.by.min(0)).max(start)..(end - self.by.max(0)).min(end);
        if range.is_empty() { 0..0 } else { range.start as usize..range.end as usize }
    }
}

pub struct Frame<'a> {
    copier: &'a LineCopier,
    /// Held so nothing else touches the framebuffer while lines are copied into it.
    framebuffer: &'a mut [Rgb565Pixel],
    /// Keeps the previous frame borrowed while chunks are copied from it.
    #[allow(dead_code)]
    shift: Option<Shift<'a>>,
    /// The lines copied from the previous frame (not rendered).
    copied: Range<usize>,
    /// The slot to fill next (round robin).
    next: usize,
}

impl Frame<'_> {
    /// Lines taken from the previous frame.
    pub fn shifted(&self) -> usize {
        self.copied.len()
    }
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
        if self.copied.contains(&line) {
            return; // a chunk brings the whole line (the canvas is all that's drawn there)
        }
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
        let framebuffer = RING.framebuffer.load(Ordering::Relaxed);
        for chunk in &RING.chunks {
            while chunk.state.load(Ordering::Acquire) != EMPTY {
                if !chunk.try_copy(framebuffer) {
                    std::hint::spin_loop(); // the helper is mid-copy: eight lines
                }
            }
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
        // Rendered lines first (the UI thread may be waiting for a slot), then one chunk.
        let mut copied = RING.slots.iter().filter(|slot| slot.try_copy(framebuffer)).count();
        if copied == 0 && RING.chunks.iter().any(|chunk| chunk.try_copy(framebuffer)) {
            copied = 1;
        }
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
    let pending = RING.slots.iter().any(|slot| slot.state.load(Ordering::Acquire) == FULL)
        || RING.chunks.iter().any(|chunk| chunk.state.load(Ordering::Acquire) == FULL);
    if !pending {
        std::thread::park();
    }
    RING.parked.store(false, Ordering::Release);
}
