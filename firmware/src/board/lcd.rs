//! The 800x480 RGB565 parallel panel through ESP-IDF's esp_lcd RGB driver, with three
//! framebuffers in PSRAM. Frames are rendered into a free buffer and handed to the driver without
//! waiting; the driver switches to the newest one at the end of the frame it is scanning.
//!
//! The driver's interrupts copy the picture from PSRAM into its bounce buffers, 30 MB a second:
//! about a tenth of a core, on the core that creates the panel. That is core 1 ([`Lcd::new`]):
//! on core 0 they took the time the speech front end needs.
//!
//! When is a buffer free again? The driver's bounce-buffer interrupt reads which buffer
//! to show next when it wraps at the end of a frame, and calls `on_frame_buf_complete` right
//! after. A wrap that read the index just before our present can call back just after it, so the
//! replaced buffer is only known to be unused after a wrap callback well after the present: the
//! read-to-callback gap is about a microsecond, the margin is a millisecond.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::{self, esp};

use super::{LCD_HEIGHT, LCD_WIDTH};
use crate::task::{Stack, spawn};

const PCLK_HZ: u32 = 16_000_000;
const PIN_VSYNC: i32 = 3;
const PIN_HSYNC: i32 = 46;
const PIN_DE: i32 = 5;
const PIN_PCLK: i32 = 7;
/// B3..B7, G2..G7, R3..R7
const PIN_DATA: [i32; 16] = [14, 38, 18, 17, 10, 39, 0, 45, 9, 8, 21, 1, 2, 42, 41, 40];

/// The driver's maximum.
pub const NUM_BUFFERS: usize = 3;
/// A wrap this long after a present has seen it (see above).
const WRAP_MARGIN_US: u32 = 1_000;
/// Longer than any frame: a buffer replaced this long ago is unused even if wraps stopped.
const STALE_US: u32 = 100_000;
/// One refresh: (800 + 20 blanking) x (480 + 20 blanking) pixels at 16 MHz.
pub const REFRESH_PERIOD: Duration = Duration::from_micros(25_625);

/// Low 32 bits of `esp_timer_get_time()` at the latest end-of-frame wrap.
static LAST_WRAP_US: AtomicU32 = AtomicU32::new(0);

/// Frames that didn't end when they should have, since start: the interrupt that refills the
/// driver's bounce buffers came too late (it has about half a millisecond), so part of the
/// picture was wrong until the driver restarted the transfer at the next frame.
static IRREGULAR: AtomicU32 = AtomicU32::new(0);
/// How far off a frame's end may be: more than interrupts are ever delayed.
const IRREGULAR_US: u32 = 3_000;

/// Frames shown wrong since start (see [`IRREGULAR`]).
pub fn irregular_frames() -> u32 {
    IRREGULAR.load(Ordering::Relaxed)
}

fn now_us() -> u32 {
    // SAFETY: plain timer read; usable from ISRs.
    unsafe { sys::esp_timer_get_time() as u32 }
}

unsafe extern "C" fn on_frame_buf_complete(
    _panel: sys::esp_lcd_panel_handle_t,
    _data: *const sys::esp_lcd_rgb_panel_event_data_t,
    _ctx: *mut core::ffi::c_void,
) -> bool {
    let (last, now) = (LAST_WRAP_US.load(Ordering::Relaxed), now_us());
    if last != 0 && now.wrapping_sub(last).abs_diff(REFRESH_PERIOD.as_micros() as u32) > IRREGULAR_US {
        // Only this interrupt writes it.
        IRREGULAR.store(IRREGULAR.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    }
    LAST_WRAP_US.store(now, Ordering::Release);
    false
}

/// What the panel is doing with a framebuffer.
#[derive(Clone, Copy, Debug)]
enum Use {
    /// Not read by the panel.
    Free,
    /// Shown, or queued to be shown.
    Shown,
    /// Replaced by a later present at this time; read until a wrap after it (see above).
    Replaced { at_us: u32 },
}

/// Identifies one of the panel's framebuffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferId(usize);

pub struct Lcd {
    panel: sys::esp_lcd_panel_handle_t,
    buffers: [*mut u16; NUM_BUFFERS],
    uses: [Use; NUM_BUFFERS],
    /// The buffer presented last (the driver shows buffer 0 from init), and when, if we
    /// presented it.
    shown: BufferId,
    shown_at_us: Option<u32>,
}

// SAFETY: the panel and its framebuffers are only used from the thread that owns `Lcd`.
unsafe impl Send for Lcd {}

impl Lcd {
    /// Creates the panel, from a passing thread on core 1: the driver's interrupts stay on the core
    /// that creates it.
    pub fn new() -> Result<Self> {
        let (created, lcd) = std::sync::mpsc::channel();
        // The measuring build compares both cores (`perf.rs`).
        #[cfg(feature = "perf")]
        let core = if crate::perf::restarted() { Core::Core0 } else { Core::Core1 };
        #[cfg(not(feature = "perf"))]
        let core = Core::Core1;
        spawn(c"panel", core, 5, Stack::Internal(6 * 1024), move || {
            created.send(Self::create()).ok();
        })?;
        lcd.recv().context("the panel thread stopped")?
    }

    fn create() -> Result<Self> {
        let mut config: sys::esp_lcd_rgb_panel_config_t = Default::default();
        config.clk_src = sys::soc_periph_lcd_clk_src_t_LCD_CLK_SRC_DEFAULT;
        config.timings.pclk_hz = PCLK_HZ;
        config.timings.h_res = LCD_WIDTH as u32;
        config.timings.v_res = LCD_HEIGHT as u32;
        config.timings.hsync_pulse_width = 4;
        config.timings.hsync_back_porch = 8;
        config.timings.hsync_front_porch = 8;
        config.timings.vsync_pulse_width = 4;
        config.timings.vsync_back_porch = 8;
        config.timings.vsync_front_porch = 8;
        config.timings.flags.set_pclk_active_neg(1);
        config.data_width = 16;
        config.bits_per_pixel = 16;
        config.num_fbs = NUM_BUFFERS;
        config.bounce_buffer_size_px = LCD_WIDTH * 10;
        config.__bindgen_anon_1.dma_burst_size = 64;
        config.hsync_gpio_num = PIN_HSYNC;
        config.vsync_gpio_num = PIN_VSYNC;
        config.de_gpio_num = PIN_DE;
        config.pclk_gpio_num = PIN_PCLK;
        config.disp_gpio_num = -1;
        config.data_gpio_nums[..16].copy_from_slice(&PIN_DATA);
        config.flags.set_fb_in_psram(1);

        let mut panel = std::ptr::null_mut();
        // SAFETY: config is fully initialised.
        esp!(unsafe { sys::esp_lcd_new_rgb_panel(&config, &mut panel) }).context("creating the RGB panel")?;
        let mut callbacks = sys::esp_lcd_rgb_panel_event_callbacks_t::default();
        callbacks.__bindgen_anon_1.on_frame_buf_complete = Some(on_frame_buf_complete);
        // SAFETY: the callbacks struct is copied by the driver; the callback is 'static.
        esp!(unsafe { sys::esp_lcd_rgb_panel_register_event_callbacks(panel, &callbacks, std::ptr::null_mut()) })?;
        esp!(unsafe { sys::esp_lcd_panel_reset(panel) })?;
        esp!(unsafe { sys::esp_lcd_panel_init(panel) })?;

        let mut fbs: [*mut core::ffi::c_void; NUM_BUFFERS] = [std::ptr::null_mut(); NUM_BUFFERS];
        let out = fbs.as_mut_ptr();
        // SAFETY: the panel was created with num_fbs = NUM_BUFFERS; the variadic call takes one
        // out-pointer per buffer, all within `fbs`.
        esp!(unsafe { sys::esp_lcd_rgb_panel_get_frame_buffer(panel, NUM_BUFFERS as u32, out, out.add(1), out.add(2)) })?;
        log::info!("RGB panel ready: {LCD_WIDTH}x{LCD_HEIGHT}, {NUM_BUFFERS} framebuffers at {fbs:?}");
        let mut uses = [Use::Free; NUM_BUFFERS];
        uses[0] = Use::Shown;
        Ok(Self { panel, buffers: fbs.map(|fb| fb.cast()), uses, shown: BufferId(0), shown_at_us: None })
    }

    /// The buffer holding the frame presented last.
    pub fn shown(&self) -> BufferId {
        self.shown
    }

    /// Waits until a buffer is no longer read by the panel, and returns it (preferring one that
    /// was never shown, then the one replaced longest ago, so it holds the oldest frame).
    pub fn acquire(&mut self) -> BufferId {
        loop {
            let wrap = LAST_WRAP_US.load(Ordering::Acquire);
            let now = now_us();
            let mut best: Option<(usize, u32)> = None; // (index, age in us; never shown = MAX)
            for (i, used) in self.uses.iter().enumerate() {
                let age = match *used {
                    Use::Free => u32::MAX,
                    Use::Shown => continue,
                    Use::Replaced { at_us } => {
                        let wrapped_after = wrap.wrapping_sub(at_us) as i32 > WRAP_MARGIN_US as i32;
                        let age = now.wrapping_sub(at_us);
                        if !wrapped_after && age < STALE_US {
                            continue;
                        }
                        age
                    }
                };
                if best.is_none_or(|(_, best_age)| age > best_age) {
                    best = Some((i, age));
                }
            }
            if let Some((i, _)) = best {
                self.uses[i] = Use::Free;
                return BufferId(i);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits until the panel has picked up the frame presented last, so the next one isn't
    /// presented over it before it was ever shown.
    pub fn wait_until_shown(&self) {
        let Some(at_us) = self.shown_at_us else { return };
        loop {
            let wrap = LAST_WRAP_US.load(Ordering::Acquire);
            if wrap.wrapping_sub(at_us) as i32 > WRAP_MARGIN_US as i32 || now_us().wrapping_sub(at_us) >= STALE_US {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn pixels(&mut self, id: BufferId) -> &mut [u16] {
        // SAFETY: each framebuffer is WIDTH*HEIGHT u16s allocated by the driver for the panel's
        // lifetime; `&mut self` keeps this the only Rust reference.
        unsafe { std::slice::from_raw_parts_mut(self.buffers[id.0], LCD_WIDTH * LCD_HEIGHT) }
    }

    /// Two buffers at once: (`dst` mutable, `src` shared). Panics if they are the same buffer.
    pub fn pixels_pair(&mut self, dst: BufferId, src: BufferId) -> (&mut [u16], &[u16]) {
        assert_ne!(dst, src, "a framebuffer can't be copied onto itself");
        let len = LCD_WIDTH * LCD_HEIGHT;
        // SAFETY: distinct, non-overlapping driver allocations (see `pixels`).
        unsafe {
            (
                std::slice::from_raw_parts_mut(self.buffers[dst.0], len),
                std::slice::from_raw_parts(self.buffers[src.0], len),
            )
        }
    }

    /// Queues `id` to be shown from the end of the frame being scanned; doesn't wait.
    pub fn present(&mut self, id: BufferId) -> Result<()> {
        // SAFETY: passing one of the panel's own framebuffers makes the driver switch to it
        // instead of copying.
        esp!(unsafe {
            sys::esp_lcd_panel_draw_bitmap(
                self.panel,
                0,
                0,
                LCD_WIDTH as i32,
                LCD_HEIGHT as i32,
                self.buffers[id.0].cast(),
            )
        })?;
        let now = now_us();
        self.uses[self.shown.0] = Use::Replaced { at_us: now };
        self.uses[id.0] = Use::Shown;
        self.shown = id;
        self.shown_at_us = Some(now);
        Ok(())
    }
}
