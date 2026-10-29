//! The UI thread: Slint on the RGB panel.

mod bench;
mod damage;
mod line_copy;
mod platform;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use esp_idf_svc::sys;
use slint::ComponentHandle;

use crate::board::lcd::Lcd;
use crate::board::touch::Gt911;
use platform::{EspPlatform, Stats, VariantHook};

slint::include_modules!();

fn internal_free_kb() -> (usize, usize) {
    // SAFETY: plain heap queries.
    unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) / 1024,
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL) / 1024,
        )
    }
}

/// Runs the UI until the process ends; call from the thread that owns the display.
pub fn run(lcd: Lcd, touch: Gt911) -> Result<()> {
    let stats = Rc::new(RefCell::new(Stats::default()));
    let variant_hook = VariantHook::default();
    slint::platform::set_platform(Box::new(EspPlatform::new(lcd, touch, stats.clone(), variant_hook.clone())))
        .map_err(|e| anyhow!("setting the Slint platform: {e:?}"))?;

    let ui = Spike::new().map_err(|e| anyhow!("creating the UI: {e:?}"))?;
    let weak = ui.as_weak();
    let for_bench = ui.as_weak();
    *variant_hook.borrow_mut() = Some(Box::new(move |v| {
        if let Some(ui) = for_bench.upgrade() {
            ui.set_variant(v);
        }
    }));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let mut s = stats.borrow_mut();
        let frames = s.frames.max(1);
        let (free, min_free) = internal_free_kb();
        // SAFETY: queries the calling task's own stack watermark.
        let stack_left = unsafe { sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) };
        let probe = 0u32;
        let stack_at = std::hint::black_box(&probe) as *const u32 as usize;
        let touch = s.last_touch_latency.map_or("-".to_string(), |d| format!("{} ms", d.as_millis()));
        let text = format!(
            "render {:.1} ms, copy {:.1} ms, wait {:.1} ms\ntouch to frame {touch}\ninternal RAM {free} KB (min {min_free} KB)\nstack left {stack_left} B at 0x{stack_at:08x}",
            s.render_time.as_secs_f32() * 1000.0 / frames as f32,
            s.copy_time.as_secs_f32() * 1000.0 / frames as f32,
            s.wait_time.as_secs_f32() * 1000.0 / frames as f32,
        );
        let [pressed, moved, released] = s.pointer;
        log::info!("{} fps | {} | pointer {pressed}/{moved}/{released}", s.frames, text.replace('\n', " | "));
        if let Some(ui) = weak.upgrade() {
            ui.set_fps(s.frames as i32);
            ui.set_stats(text.into());
        }
        let touch_errors = s.touch_errors;
        *s = Stats { touch_errors, ..Stats::default() };
    });
    ui.run().map_err(|e| anyhow!("UI event loop: {e:?}"))?;
    Ok(())
}
