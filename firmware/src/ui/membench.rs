//! Memory benchmarks for drawing decisions (`POST /api/bench`): what filling, copying and
//! converting a canvas-sized area costs on this chip, with the panel scanning and audio running.
//! Runs on core 1 at the UI thread's priority, as drawing does.

use std::time::Instant;

use anyhow::{Result, anyhow};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;

use crate::board::LCD_WIDTH;
use crate::task::{Stack, spawn};

/// The canvas: the full width, the height between the top bar and the strip.
const LINES: usize = 361;

fn psram(bytes: usize) -> Result<&'static mut [u8]> {
    // SAFETY: a plain allocation, freed by `free` below before returning.
    let p = unsafe { sys::heap_caps_malloc(bytes, sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) };
    if p.is_null() {
        return Err(anyhow!("no PSRAM for the benchmark"));
    }
    // SAFETY: `bytes` bytes just allocated.
    Ok(unsafe { std::slice::from_raw_parts_mut(p.cast(), bytes) })
}

fn free(buf: &mut [u8]) {
    // SAFETY: allocated by `psram`.
    unsafe { sys::heap_caps_free(buf.as_mut_ptr().cast()) };
}

fn time(f: impl FnOnce()) -> f64 {
    let started = Instant::now();
    f();
    started.elapsed().as_secs_f64() * 1000.0
}

fn run() -> Result<Vec<(&'static str, f64)>> {
    let area = LCD_WIDTH * LINES;
    let a = psram(area * 2)?;
    let b = psram(area * 2)?;
    let rgb = psram(area * 3)?;
    let mut line = [0u16; LCD_WIDTH];
    let mut out = Vec::new();

    // Filling lines in internal RAM, as the renderer does for each layer.
    out.push(("fill u16, internal (per layer)", time(|| {
        for y in 0..LINES {
            line.fill(y as u16);
            std::hint::black_box(&line);
        }
    })));
    let mut wide = [0u32; LCD_WIDTH / 2];
    out.push(("fill u32, internal (per layer)", time(|| {
        for y in 0..LINES {
            wide.fill(y as u32 * 0x0001_0001);
            std::hint::black_box(&wide);
        }
    })));
    // Copying finished lines into the PSRAM framebuffer.
    out.push(("copy lines internal -> PSRAM", time(|| {
        let line_bytes = unsafe { std::slice::from_raw_parts(line.as_ptr().cast::<u8>(), LCD_WIDTH * 2) };
        for chunk in a.chunks_exact_mut(LCD_WIDTH * 2) {
            chunk.copy_from_slice(line_bytes);
        }
    })));
    // Showing a cached canvas: one PSRAM buffer into another.
    out.push(("copy PSRAM -> PSRAM (memcpy)", time(|| b.copy_from_slice(a))));
    // Through an internal line, as a line renderer would.
    out.push(("copy PSRAM -> line -> PSRAM", time(|| {
        let line_bytes = unsafe { std::slice::from_raw_parts_mut(line.as_mut_ptr().cast::<u8>(), LCD_WIDTH * 2) };
        for (src, dst) in a.chunks_exact(LCD_WIDTH * 2).zip(b.chunks_exact_mut(LCD_WIDTH * 2)) {
            line_bytes.copy_from_slice(src);
            dst.copy_from_slice(line_bytes);
        }
    })));
    // A cached canvas as a 24-bit image (all Slint can draw): converted to RGB565 each frame.
    out.push(("RGB888 -> RGB565 into line", time(|| {
        for src in rgb.chunks_exact(LCD_WIDTH * 3) {
            for (px, c) in line.iter_mut().zip(src.chunks_exact(3)) {
                *px = (u16::from(c[0] & 0xf8) << 8) | (u16::from(c[1] & 0xfc) << 3) | u16::from(c[2] >> 3);
            }
            std::hint::black_box(&line);
        }
    })));
    free(a);
    free(b);
    free(rgb);
    Ok(out)
}

/// Runs the benchmarks: (name, milliseconds) for a canvas-sized area each.
pub fn bench() -> Result<Vec<(&'static str, f64)>> {
    let (tx, rx) = std::sync::mpsc::channel();
    spawn(c"membench", Core::Core1, 5, Stack::Psram(8 * 1024), move || {
        tx.send(run()).ok();
    })?;
    rx.recv().map_err(|_| anyhow!("the benchmark thread stopped"))?
}
