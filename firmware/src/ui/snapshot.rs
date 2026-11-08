//! Screenshots: the frame on the panel as a PNG, for the web page (`GET /api/screen`) and the
//! assistant's `screen_look` tool (so it can see a live program's layout: text cut off, crowding).
//!
//! The screen is copied a strip of rows at a time: the screenshot's thread asks for the next
//! strip, the UI thread copies it between frames into a buffer the thread reserved (so the UI
//! never allocates), and the thread deflates it (`voice_core::png::PngEncoder`) before asking for
//! the next. A whole frame is never copied, so a screenshot needs no block of memory near its
//! size (768 KB). If the screen changes meanwhile, strips may come from different frames.

use std::sync::Mutex;
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use esp_idf_svc::hal::cpu::Core;
use voice_core::png::PngEncoder;

use crate::board::lcd::Lcd;
use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::task::{Stack, spawn};

/// Rows copied at a time (75 KB).
const STRIP_ROWS: usize = 48;
/// The deflater's tables come in one block of about 230 KB (allocated where a failure would
/// crash the board): a screenshot needs a free block this big to start.
const DEFLATER_BLOCK: usize = 256 * 1024;

/// A request for rows from `first_row`, as many as `buffer` has room for.
struct Strip {
    first_row: usize,
    buffer: Vec<u16>,
    reply: SyncSender<Vec<u16>>,
}

/// A waiting request for a strip of the screen.
static REQUEST: Mutex<Option<Strip>> = Mutex::new(None);
/// One screenshot at a time.
static TAKING: Mutex<()> = Mutex::new(());

/// Called by the UI thread between frames: answers a waiting request, into its buffer.
pub(super) fn serve(lcd: &mut Lcd) {
    let Some(Strip { first_row, mut buffer, reply }) = REQUEST.lock().ok().and_then(|mut r| r.take()) else { return };
    let shown = lcd.pixels(lcd.shown());
    let start = (first_row * LCD_WIDTH).min(shown.len());
    let end = (start + buffer.capacity()).min(shown.len());
    buffer.clear();
    buffer.extend_from_slice(&shown[start..end]);
    reply.try_send(buffer).ok();
}

/// The screen as it looks now, as a PNG (800×480).
pub fn png() -> Result<Vec<u8>> {
    let _one = TAKING.try_lock().map_err(|_| anyhow!("another screenshot is being taken"))?;
    let started = Instant::now();
    // SAFETY: a plain heap query.
    let largest = unsafe { esp_idf_svc::sys::heap_caps_get_largest_free_block(esp_idf_svc::sys::MALLOC_CAP_SPIRAM) };
    if largest < DEFLATER_BLOCK {
        return Err(anyhow!("not enough memory to make the picture now (largest free block {} KB)", largest / 1024));
    }
    let (done_tx, done_rx) = mpsc::channel();
    // The deflater keeps its 64 KB code buffer on the stack.
    spawn(c"snapshot", Core::Core1, 2, Stack::Psram(160 * 1024), move || {
        done_tx.send(encode()).ok();
    })
    .map_err(|_| anyhow!("not enough memory to start making the picture"))?;
    let png = done_rx.recv_timeout(Duration::from_secs(30)).map_err(|_| anyhow!("making the picture failed"))??;
    log::info!("screenshot: {} KB in {} ms", png.len() / 1024, started.elapsed().as_millis());
    Ok(png)
}

/// Asks the UI thread for each strip in turn and deflates it.
fn encode() -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(STRIP_ROWS * LCD_WIDTH)
        .map_err(|_| anyhow!("not enough memory for a strip of the screen ({} KB)", STRIP_ROWS * LCD_WIDTH * 2 / 1024))?;
    let mut png = PngEncoder::new(LCD_WIDTH, LCD_HEIGHT);
    for first_row in (0..LCD_HEIGHT).step_by(STRIP_ROWS) {
        let (tx, rx) = mpsc::sync_channel(1);
        *REQUEST.lock().map_err(|_| anyhow!("screenshot lock"))? = Some(Strip { first_row, buffer, reply: tx });
        buffer = rx.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("the screen didn't answer"))?;
        png.push(&buffer[..buffer.len() - buffer.len() % LCD_WIDTH]);
    }
    Ok(png.finish())
}
