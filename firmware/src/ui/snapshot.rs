//! Screenshots: the frame on the panel as a PNG, for the web page (`GET /api/screen`) and the
//! assistant's `screen_look` tool (so it can see a live program's layout: text cut off, crowding).
//!
//! The UI thread copies the shown framebuffer between frames (about 1.2 MB, PSRAM to PSRAM);
//! the PNG is made on a short-lived thread, so neither the UI nor the caller's stack pays for it.

use std::sync::Mutex;
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use esp_idf_svc::hal::cpu::Core;

use crate::board::lcd::Lcd;
use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::task::{Stack, spawn};

/// A waiting request for the next copy of the screen.
static REQUEST: Mutex<Option<SyncSender<Vec<u16>>>> = Mutex::new(None);

/// Called by the UI thread between frames: answers a waiting request.
pub(super) fn serve(lcd: &mut Lcd) {
    let Some(reply) = REQUEST.lock().ok().and_then(|mut r| r.take()) else { return };
    let shown = lcd.shown();
    reply.try_send(lcd.pixels(shown).to_vec()).ok();
}

/// The screen as it looks now, as a PNG (800×480).
pub fn png() -> Result<Vec<u8>> {
    let started = Instant::now();
    let (tx, rx) = mpsc::sync_channel(1);
    // A newer request replaces a waiting one, which then fails: one screenshot at a time.
    *REQUEST.lock().map_err(|_| anyhow!("screenshot lock"))? = Some(tx);
    let pixels = rx.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("the screen didn't answer"))?;
    let (done_tx, done_rx) = mpsc::channel();
    // The deflater keeps its 64 KB code buffer on the stack.
    spawn(c"snapshot", Core::Core1, 2, Stack::Psram(160 * 1024), move || {
        done_tx.send(voice_core::png::from_rgb565(&pixels, LCD_WIDTH, LCD_HEIGHT)).ok();
    })?;
    let png = done_rx.recv_timeout(Duration::from_secs(30)).map_err(|_| anyhow!("making the picture failed"))?;
    log::info!("screenshot: {} KB in {} ms", png.len() / 1024, started.elapsed().as_millis());
    Ok(png)
}
