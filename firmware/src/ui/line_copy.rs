//! Overlaps writing rendered lines into the PSRAM framebuffer with rendering the next ones: the
//! UI thread (core 1) renders each line into a slot of an internal-RAM ring, and a copier thread
//! on core 0 moves finished slots into the framebuffer. PSRAM writes were about a third of a
//! scrolling frame's cost when done inline.
//!
//! The ring is single-producer (the UI thread, inside `render_by_line`) and single-consumer (the
//! copier). The copier sleeps between frames and spins only while a frame is being rendered, so
//! it never holds core 0 for longer than one render.

use std::cell::UnsafeCell;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::thread::Thread;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use slint::platform::software_renderer::{LineBufferProvider, Rgb565Pixel};

use crate::board::LCD_WIDTH;

const SLOTS: usize = 8;

struct Slot {
    pixels: UnsafeCell<[Rgb565Pixel; LCD_WIDTH]>,
    /// Destination offset in the framebuffer and pixel count.
    dst: UnsafeCell<(usize, usize)>,
}

struct Ring {
    slots: [Slot; SLOTS],
    /// Slots published by the producer / taken by the consumer (monotonic counts).
    head: AtomicUsize,
    tail: AtomicUsize,
    /// True while a frame is being rendered; the copier spins only then.
    active: AtomicBool,
    framebuffer: AtomicPtr<u16>,
}

// SAFETY: slot `i` is written only by the producer while `head - tail < SLOTS` guarantees the
// consumer is done with it, and read only by the consumer after `head` (Release/Acquire) shows it
// was published.
unsafe impl Sync for Ring {}

/// In .bss, i.e. internal RAM (a heap allocation this size would land in PSRAM).
static RING: Ring = Ring {
    slots: [const { Slot { pixels: UnsafeCell::new([Rgb565Pixel(0); LCD_WIDTH]), dst: UnsafeCell::new((0, 0)) } }; SLOTS],
    head: AtomicUsize::new(0),
    tail: AtomicUsize::new(0),
    active: AtomicBool::new(false),
    framebuffer: AtomicPtr::new(std::ptr::null_mut()),
};

/// Handle to the copier thread; one per process.
pub struct LineCopier {
    copier: Thread,
}

impl LineCopier {
    pub fn start() -> Result<Self> {
        ThreadSpawnConfiguration {
            name: Some(c"line-copy"),
            priority: 2,
            pin_to_core: Some(Core::Core0),
            ..Default::default()
        }
        .set()?;
        let handle = std::thread::Builder::new().stack_size(4096).spawn(copier_loop)?;
        ThreadSpawnConfiguration::default().set()?;
        Ok(Self { copier: handle.thread().clone() })
    }

    /// A line provider for one frame into `framebuffer`; the frame's lines are all in the
    /// framebuffer once the returned value is dropped.
    pub fn frame<'a>(&'a self, framebuffer: &'a mut [Rgb565Pixel]) -> Frame<'a> {
        RING.framebuffer.store(framebuffer.as_mut_ptr().cast(), Ordering::Release);
        RING.active.store(true, Ordering::Release);
        self.copier.unpark();
        Frame { _copier: self, framebuffer }
    }
}

pub struct Frame<'a> {
    _copier: &'a LineCopier,
    /// Held so nothing else touches the framebuffer while the copier writes to it.
    framebuffer: &'a mut [Rgb565Pixel],
}

impl LineBufferProvider for &mut Frame<'_> {
    type TargetPixel = Rgb565Pixel;

    fn process_line(&mut self, line: usize, range: Range<usize>, render_fn: impl FnOnce(&mut [Rgb565Pixel])) {
        let head = RING.head.load(Ordering::Relaxed);
        while head - RING.tail.load(Ordering::Acquire) >= SLOTS {
            std::hint::spin_loop();
        }
        let start = line * LCD_WIDTH + range.start;
        debug_assert!(start + range.len() <= self.framebuffer.len());
        let slot = &RING.slots[head % SLOTS];
        // SAFETY: the consumer has finished with this slot (checked above) and won't read it
        // before `head` is advanced.
        unsafe {
            let pixels = &mut *slot.pixels.get();
            render_fn(&mut pixels[..range.len()]);
            *slot.dst.get() = (start, range.len());
        }
        RING.head.store(head + 1, Ordering::Release);
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        RING.active.store(false, Ordering::Release);
        while RING.tail.load(Ordering::Acquire) != RING.head.load(Ordering::Relaxed) {
            std::hint::spin_loop();
        }
    }
}

fn copier_loop() {
    loop {
        std::thread::park();
        loop {
            let tail = RING.tail.load(Ordering::Relaxed);
            if tail != RING.head.load(Ordering::Acquire) {
                let slot = &RING.slots[tail % SLOTS];
                let framebuffer = RING.framebuffer.load(Ordering::Acquire);
                // SAFETY: the slot was published (head > tail); the framebuffer pointer and the
                // destination range come from the producer's checked `Frame`, which keeps the
                // buffer borrowed until every slot is consumed.
                unsafe {
                    let (dst, len) = *slot.dst.get();
                    let pixels = &*slot.pixels.get();
                    std::ptr::copy_nonoverlapping(pixels.as_ptr().cast::<u16>(), framebuffer.add(dst), len);
                }
                RING.tail.store(tail + 1, Ordering::Release);
            } else if !RING.active.load(Ordering::Acquire) {
                // Frame finished and drained: sleep until the next one.
                if RING.tail.load(Ordering::Relaxed) == RING.head.load(Ordering::Acquire) {
                    break;
                }
            } else {
                std::hint::spin_loop();
            }
        }
    }
}
