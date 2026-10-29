//! The 800x480 RGB565 parallel panel through ESP-IDF's esp_lcd RGB driver, with two framebuffers
//! in PSRAM. Rendering goes into the back buffer; `present` hands it to the driver, which switches
//! on the next vsync (no copy), and waits for that switch so the next frame never draws into the
//! buffer being scanned out.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use esp_idf_svc::sys::{self, esp};

use super::{LCD_HEIGHT, LCD_WIDTH};

const PCLK_HZ: u32 = 16_000_000;
const PIN_VSYNC: i32 = 3;
const PIN_HSYNC: i32 = 46;
const PIN_DE: i32 = 5;
const PIN_PCLK: i32 = 7;
/// B3..B7, G2..G7, R3..R7
const PIN_DATA: [i32; 16] = [14, 38, 18, 17, 10, 39, 0, 45, 9, 8, 21, 1, 2, 42, 41, 40];

static VSYNC_COUNT: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn on_vsync(
    _panel: sys::esp_lcd_panel_handle_t,
    _data: *const sys::esp_lcd_rgb_panel_event_data_t,
    _ctx: *mut core::ffi::c_void,
) -> bool {
    VSYNC_COUNT.fetch_add(1, Ordering::Release);
    false
}

pub struct Lcd {
    panel: sys::esp_lcd_panel_handle_t,
    buffers: [*mut u16; 2],
    back: usize,
}

// SAFETY: the panel and its framebuffers are only used from the thread that owns `Lcd`.
unsafe impl Send for Lcd {}

impl Lcd {
    pub fn new() -> Result<Self> {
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
        config.num_fbs = 2;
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
        let callbacks = sys::esp_lcd_rgb_panel_event_callbacks_t { on_vsync: Some(on_vsync), ..Default::default() };
        // SAFETY: the callbacks struct is copied by the driver; the callback is 'static.
        esp!(unsafe { sys::esp_lcd_rgb_panel_register_event_callbacks(panel, &callbacks, std::ptr::null_mut()) })?;
        esp!(unsafe { sys::esp_lcd_panel_reset(panel) })?;
        esp!(unsafe { sys::esp_lcd_panel_init(panel) })?;

        let mut fb0: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut fb1: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the panel was created with num_fbs = 2.
        esp!(unsafe { sys::esp_lcd_rgb_panel_get_frame_buffer(panel, 2, &mut fb0, &mut fb1) })?;
        let lcd = Self { panel, buffers: [fb0.cast(), fb1.cast()], back: 1 };
        log::info!("RGB panel ready: {LCD_WIDTH}x{LCD_HEIGHT}, framebuffers at {fb0:p} / {fb1:p}");
        Ok(lcd)
    }

    /// The buffer to draw the next frame into.
    pub fn back_buffer(&mut self) -> &mut [u16] {
        // SAFETY: each framebuffer is WIDTH*HEIGHT u16s allocated by the driver for the panel's
        // lifetime; the back buffer is not being scanned out (see `present`).
        unsafe { std::slice::from_raw_parts_mut(self.buffers[self.back], LCD_WIDTH * LCD_HEIGHT) }
    }

    /// Show the back buffer from the next vsync, and wait until the switch has happened.
    pub fn present(&mut self) -> Result<()> {
        let before = VSYNC_COUNT.load(Ordering::Acquire);
        // SAFETY: passing one of the panel's own framebuffers makes the driver switch to it
        // instead of copying.
        esp!(unsafe {
            sys::esp_lcd_panel_draw_bitmap(
                self.panel,
                0,
                0,
                LCD_WIDTH as i32,
                LCD_HEIGHT as i32,
                self.buffers[self.back].cast(),
            )
        })?;
        let deadline = Instant::now() + Duration::from_millis(60);
        while VSYNC_COUNT.load(Ordering::Acquire) == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.back ^= 1;
        Ok(())
    }
}
