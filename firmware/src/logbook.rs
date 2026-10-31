//! The recent log, kept for the web page (`GET /api/log`): opening the serial port restarts the
//! board, which clears whatever went wrong, so the log has to be readable over the network.
//!
//! Lines go to the console as before (`EspLogger`) and into a fixed ring in PSRAM, written in
//! place so logging doesn't allocate.

use std::fmt::{self, Write};
use std::sync::Mutex;

use esp_idf_svc::log::{EspIdfLogFilter, EspIdfLogger};
use esp_idf_svc::sys;
use log::{Log, Metadata, Record};

/// Bytes of log kept (the last few hundred lines).
const SIZE: usize = 48 * 1024;

static CONSOLE: EspIdfLogger<EspIdfLogFilter> = EspIdfLogger::new(EspIdfLogFilter::new());
static RING: Mutex<Option<Ring>> = Mutex::new(None);
static LOGBOOK: Logbook = Logbook;

struct Ring {
    buf: &'static mut [u8],
    at: usize,
    wrapped: bool,
}

impl Write for Ring {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            self.buf[self.at] = b;
            self.at += 1;
            if self.at == self.buf.len() {
                self.at = 0;
                self.wrapped = true;
            }
        }
        Ok(())
    }
}

struct Logbook;

impl Log for Logbook {
    fn enabled(&self, metadata: &Metadata) -> bool {
        CONSOLE.enabled(metadata)
    }

    fn log(&self, record: &Record) {
        CONSOLE.log(record);
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ring) = ring.as_mut() {
            // SAFETY: plain timer query.
            let ms = unsafe { sys::esp_timer_get_time() } / 1000;
            let level = record.level().as_str().as_bytes()[0] as char;
            let _ = writeln!(ring, "{}.{:03} {level} {}: {}", ms / 1000, ms % 1000, record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

/// Installs the logger (instead of `EspLogger::initialize_default`).
pub fn init() {
    // SAFETY: a plain allocation that lives for the process.
    let buf = unsafe { sys::heap_caps_malloc(SIZE, sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) };
    if !buf.is_null() {
        // SAFETY: `SIZE` bytes just allocated, never freed, only reached through `RING`.
        let buf = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), SIZE) };
        buf.fill(0);
        *RING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ring { buf, at: 0, wrapped: false });
    }
    if log::set_logger(&LOGBOOK).is_ok() {
        CONSOLE.filter().initialize();
    }
}

/// The kept log, oldest line first (a line cut by the wrap is left out).
pub fn text() -> String {
    let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ring) = ring.as_ref() else { return String::from("(no log kept: PSRAM was short at start)\n") };
    let mut bytes = Vec::with_capacity(SIZE);
    if ring.wrapped {
        let older = &ring.buf[ring.at..];
        let cut = older.iter().position(|&b| b == b'\n').map_or(older.len(), |i| i + 1);
        bytes.extend_from_slice(&older[cut..]);
    }
    bytes.extend_from_slice(&ring.buf[..ring.at]);
    String::from_utf8_lossy(&bytes).into_owned()
}
