//! The recent log, kept for the web page (`GET /api/log`): opening the serial port restarts the
//! board, which clears whatever went wrong, so the log has to be readable over the network.
//!
//! Lines go to the console as before (`EspLogger`) and into a fixed ring in PSRAM, written in
//! place so logging doesn't allocate.
//!
//! A crash restarts the board and loses that ring, so the last lines also go to a small ring in
//! RTC memory, which a restart leaves alone, with the cause beside them when it is known (a
//! panic's message, or a failed allocation: those abort without one). The next start puts them
//! at the top of its own log, and `GET /api/status` shows the cause.

use std::cell::UnsafeCell;
use std::fmt::{self, Write};
use std::mem::MaybeUninit;
use std::sync::{Mutex, OnceLock};

use esp_idf_svc::log::{EspIdfLogFilter, EspIdfLogger};
use esp_idf_svc::sys;
use log::{Log, Metadata, Record};

/// Bytes of log kept (the last few hundred lines).
const SIZE: usize = 48 * 1024;

static CONSOLE: EspIdfLogger<EspIdfLogFilter> = EspIdfLogger::new(EspIdfLogFilter::new());
static RING: Mutex<Option<Ring>> = Mutex::new(None);
static LOGBOOK: Logbook = Logbook;

/// The last lines kept across a restart, and the panic message.
const KEPT_LINES: usize = 4 * 1024;
const KEPT_PANIC: usize = 512;
/// Marks `Kept` as written by this firmware (after power-on, RTC memory holds noise).
const KEPT_MAGIC: u32 = 0x7737_6c67;

#[repr(C)]
struct Kept {
    magic: u32,
    /// Where the next line goes in `lines`, and whether it wrapped (as `Ring`).
    at: u32,
    wrapped: u32,
    panic_len: u32,
    lines: [u8; KEPT_LINES],
    panic: [u8; KEPT_PANIC],
}

struct KeptCell(UnsafeCell<MaybeUninit<Kept>>);

// SAFETY: written through `TAIL`'s lock, the panic hook (its own fields) and `init` (before the
// logger is installed).
unsafe impl Sync for KeptCell {}

#[unsafe(link_section = ".rtc_noinit")]
static KEPT: KeptCell = KeptCell(UnsafeCell::new(MaybeUninit::uninit()));

/// The ring over `Kept::lines`; its position is copied back into `Kept` after every line.
static TAIL: Mutex<Option<Ring>> = Mutex::new(None);

/// What made the previous run crash, if it is known.
static LAST_PANIC: OnceLock<String> = OnceLock::new();

fn kept() -> *mut Kept {
    KEPT.0.get().cast()
}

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
        // SAFETY: plain timer query.
        let ms = unsafe { sys::esp_timer_get_time() } / 1000;
        let level = record.level().as_str().as_bytes()[0] as char;
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ring) = ring.as_mut() {
            let _ = writeln!(ring, "{}.{:03} {level} {}: {}", ms / 1000, ms % 1000, record.target(), record.args());
        }
        drop(ring);
        let mut tail = TAIL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tail) = tail.as_mut() {
            let _ = writeln!(tail, "{}.{:03} {level} {}: {}", ms / 1000, ms % 1000, record.target(), record.args());
            // SAFETY: `Kept`'s header is only written under this lock once the logger runs.
            unsafe {
                (*kept()).at = tail.at as u32;
                (*kept()).wrapped = u32::from(tail.wrapped);
            }
        }
    }

    fn flush(&self) {}
}

/// Installs the logger (instead of `EspLogger::initialize_default`) and the panic hook, and puts
/// what the previous run kept at the top of the log.
pub fn init() {
    let previous = take_kept();
    // SAFETY: a plain allocation that lives for the process.
    let buf = unsafe { sys::heap_caps_malloc(SIZE, sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) };
    if !buf.is_null() {
        // SAFETY: `SIZE` bytes just allocated, never freed, only reached through `RING`.
        let buf = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), SIZE) };
        buf.fill(0);
        let mut ring = Ring { buf, at: 0, wrapped: false };
        if let Some((lines, _)) = &previous {
            let _ = write!(ring, "--- the last lines before this start ---\n{lines}--- this start ---\n");
        }
        *RING.lock().unwrap_or_else(|e| e.into_inner()) = Some(ring);
    }
    // SAFETY: the logger isn't installed yet, so nothing else reaches `KEPT`; `lines` lives for
    // the process (a static) and from here on is only reached through `TAIL`.
    unsafe {
        let kept = kept();
        (*kept).magic = KEPT_MAGIC;
        (*kept).at = 0;
        (*kept).wrapped = 0;
        (*kept).panic_len = 0;
        let lines = &mut *std::ptr::addr_of_mut!((*kept).lines);
        *TAIL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ring { buf: lines, at: 0, wrapped: false });
    }
    if log::set_logger(&LOGBOOK).is_ok() {
        CONSOLE.filter().initialize();
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        keep_panic(info);
        default_hook(info);
    }));
    // SAFETY: plain query.
    let crashed = unsafe { sys::esp_reset_reason() } == sys::esp_reset_reason_t_ESP_RST_PANIC;
    if let Some((_, Some(panic))) = previous
        && crashed
    {
        log::error!("the last run crashed: {panic}");
        LAST_PANIC.set(panic).ok();
    }
}

/// What the previous run kept, if it was this firmware: its last lines (oldest first) and its
/// panic message.
fn take_kept() -> Option<(String, Option<String>)> {
    // SAFETY: plain reads of RTC memory; any bytes are a valid `Kept` (integers and byte arrays),
    // and the logger isn't installed yet.
    let kept = unsafe { &*kept() };
    let (at, panic_len) = (kept.at as usize, kept.panic_len as usize);
    if kept.magic != KEPT_MAGIC || at >= KEPT_LINES || panic_len > KEPT_PANIC {
        return None;
    }
    let mut bytes = Vec::with_capacity(KEPT_LINES);
    if kept.wrapped != 0 {
        let older = &kept.lines[at..];
        let cut = older.iter().position(|&b| b == b'\n').map_or(older.len(), |i| i + 1);
        bytes.extend_from_slice(&older[cut..]);
    }
    bytes.extend_from_slice(&kept.lines[..at]);
    let lines = String::from_utf8_lossy(&bytes).into_owned();
    let panic = (panic_len > 0).then(|| String::from_utf8_lossy(&kept.panic[..panic_len]).into_owned());
    Some((lines, panic))
}

/// Writes into `Kept::panic`, dropping what doesn't fit.
struct PanicText {
    len: usize,
}

impl Write for PanicText {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // SAFETY: only the panic hook writes these bytes (see `keep_panic`).
        let panic = unsafe { &mut *std::ptr::addr_of_mut!((*kept()).panic) };
        let n = s.len().min(KEPT_PANIC - self.len);
        panic[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Keeps a panic's task, place and message for the next start. Allocates nothing and takes no
/// lock: the panic may have come from inside the logger, or from running out of memory.
fn keep_panic(info: &std::panic::PanicHookInfo<'_>) {
    // SAFETY: the running task's own name, a C string the task keeps.
    let task = unsafe { std::ffi::CStr::from_ptr(sys::pcTaskGetName(std::ptr::null_mut())) };
    let mut text = PanicText { len: 0 };
    let _ = write!(text, "in task {}: {info}", task.to_string_lossy());
    // SAFETY: a panic stops the board, so a second writer is a second panic at the same moment;
    // the length is written last and never exceeds the buffer.
    unsafe { (*kept()).panic_len = text.len as u32 };
}

/// Keeps a failed allocation as the cause, should the board now crash (a Rust allocation that
/// fails aborts). Allocates nothing and takes no lock.
pub fn keep_alloc_failure(bytes: usize) {
    // SAFETY: as `keep_panic`.
    let task = unsafe { std::ffi::CStr::from_ptr(sys::pcTaskGetName(std::ptr::null_mut())) };
    let mut text = PanicText { len: 0 };
    // SAFETY: plain heap queries.
    let (internal, psram) = unsafe {
        (
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM),
        )
    };
    let _ = write!(
        text,
        "in task {}: allocating {bytes} bytes failed (largest free block: {internal} B internal, {psram} B PSRAM)",
        task.to_string_lossy()
    );
    // SAFETY: as `keep_panic`.
    unsafe { (*kept()).panic_len = text.len as u32 };
}

/// What made the previous run crash (a panic's task, place and message, or a failed
/// allocation), if it is known.
pub fn last_panic() -> Option<&'static str> {
    LAST_PANIC.get().map(String::as_str)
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
