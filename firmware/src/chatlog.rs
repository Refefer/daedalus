//! Debug mode (Settings → Debugging → Save chats, off by default): the requests to the language
//! models and their answers, written to the memory card as JSON lines for looking into what the
//! assistant did and why. `/sdcard/w7c/chats/`:
//!
//! - `<date>-<time>-conversation.jsonl`: one per conversation with the assistant (wake word to
//!   closing), with what was heard, every request as sent, every reply (with any reasoning and
//!   tool calls), the tools' results and each turn's end;
//! - `<date>-<source>.jsonl`: a day of `checks`, `ask` (web page questions) or `live` (programs)
//!   requests and answers, made outside a conversation. (Not the note taker's: it runs for hours
//!   on a small stack beside the recorder, and its requests are in the session's own files.) (Checks and programs run during
//!   one, on the agent's thread, go in the conversation's file: see [`begin`].)
//!
//! Each line is `{"at": local time, "event": …, …}`; a request's `body` is exactly what was sent,
//! so it can be replayed. Every line is appended and closed right away, so a crash keeps what came
//! before it. The oldest files go once there are more than [`MAX_FILES`] or [`MAX_BYTES`].

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};

use crate::board::sdcard;

/// The folder on the card.
const DIR: &str = "chats";
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Serialises appends, so lines from two threads (a check during a turn) never interleave.
static WRITING: Mutex<()> = Mutex::new(());

/// A chat file being written; cheap to clone (just its path).
#[derive(Clone, Debug)]
pub struct ChatLog {
    path: PathBuf,
}

thread_local! {
    /// The conversation this thread is having (the agent's), if chats are saved.
    static CURRENT: RefCell<Option<ChatLog>> = const { RefCell::new(None) };
}

/// Starts saving this thread's conversation to a new file, if chats are saved and none is open.
pub fn begin() {
    CURRENT.with_borrow_mut(|current| {
        if current.is_none() {
            *current = ChatLog::conversation();
        }
    });
}

/// The conversation is over: the next one gets its own file.
pub fn end() {
    if let Some(log) = CURRENT.take() {
        log.write("end", Value::Null);
    }
}

/// This thread's conversation's file, if one is open.
pub fn current() -> Option<ChatLog> {
    CURRENT.with_borrow(Clone::clone)
}

/// Whether chats are being saved.
pub fn enabled() -> bool {
    crate::settings::current().debug.save_chats && sdcard::mounted()
}

impl ChatLog {
    /// A new file for a conversation with the assistant; `None` when chats aren't saved.
    fn conversation() -> Option<Self> {
        if !enabled() {
            return None;
        }
        let dir = dir().map_err(|e| log::warn!("chat log: {e:#}")).ok()?;
        let stamp = stamp(true);
        let mut path = dir.join(format!("{stamp}-conversation.jsonl"));
        let mut n = 2;
        while path.exists() {
            path = dir.join(format!("{stamp}-conversation-{n}.jsonl"));
            n += 1;
        }
        let log = Self { path };
        log.write("start", json!({ "firmware": env!("CARGO_PKG_VERSION") }));
        Some(log)
    }

    /// Today's file for `source` (`checks`, `ask`, `live`), or the conversation this thread is
    /// having; `None` when chats aren't saved. Touches the card only once something is written.
    pub fn daily(source: &str) -> Option<Self> {
        if let Some(log) = current() {
            return Some(log);
        }
        if !enabled() {
            return None;
        }
        Some(Self { path: dir_path().join(format!("{}-{source}.jsonl", stamp(false))) })
    }

    /// Appends `{"at", "event", ...fields}`; `fields` is an object (anything else goes under `data`).
    pub fn write(&self, event: &str, fields: Value) {
        let mut line = Map::new();
        line.insert("at".into(), now().into());
        line.insert("event".into(), event.into());
        match fields {
            Value::Object(fields) => line.extend(fields),
            Value::Null => {}
            other => {
                line.insert("data".into(), other);
            }
        }
        let mut text = Value::Object(line).to_string();
        text.push('\n');
        self.append(text.as_bytes());
    }

    /// Appends a request: `body` is our own JSON, written as it was sent (re-encoded only if it
    /// somehow isn't one line).
    pub fn request(&self, to: &str, body: &str) {
        if body.contains('\n') || serde_json::from_str::<serde::de::IgnoredAny>(body).is_err() {
            let body = serde_json::from_str::<Value>(body).unwrap_or_else(|_| body.into());
            return self.write("request", json!({ "to": to, "body": body }));
        }
        // Written in parts, so the body (tens of kilobytes) isn't copied into the line.
        let head = json!({ "at": now(), "event": "request", "to": to }).to_string();
        self.append_parts(&[&head.as_bytes()[..head.len() - 1], b",\"body\":", body.as_bytes(), b"}\n"]);
    }

    fn append(&self, bytes: &[u8]) {
        self.append_parts(&[bytes]);
    }

    /// Appends `parts` as one line, under the lock so no other line lands between them.
    fn append_parts(&self, parts: &[&[u8]]) {
        let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        // A new file: make room for it first.
        if !self.path.exists()
            && let Some(dir) = self.path.parent()
        {
            if let Err(e) = std::fs::create_dir_all(dir) {
                log::warn!("chat log {}: {e}", dir.display());
                return;
            }
            prune(dir);
        }
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| parts.iter().try_for_each(|part| f.write_all(part)));
        if let Err(e) = result {
            log::warn!("chat log {}: {e}", self.path.display());
        }
    }
}

/// `/sdcard/w7c/chats`, without touching the card.
fn dir_path() -> PathBuf {
    Path::new(sdcard::MOUNT_POINT).join("w7c").join(DIR)
}

/// `/sdcard/w7c/chats`, created when needed.
fn dir() -> Result<PathBuf> {
    let dir = sdcard::data_file(DIR)?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The saved files, oldest first: (name, bytes).
pub fn list() -> Result<Vec<(String, u64)>> {
    if !sdcard::mounted() {
        return Err(anyhow!("there's no memory card"));
    }
    let dir = dir()?;
    let mut files: Vec<(String, u64)> = std::fs::read_dir(&dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            name.ends_with(".jsonl").then(|| (name, entry.metadata().map(|m| m.len()).unwrap_or(0)))
        })
        .collect();
    // Names start with the date and time, so they sort oldest first.
    files.sort();
    Ok(files)
}

/// The path of a saved file, if `name` is one (no other folder can be named).
pub fn path(name: &str) -> Option<PathBuf> {
    let plain = name.ends_with(".jsonl") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !plain || name.starts_with('.') {
        return None;
    }
    let path = dir().ok()?.join(name);
    path.is_file().then_some(path)
}

/// Deletes one saved file, or all of them.
pub fn delete(name: Option<&str>) -> Result<usize> {
    let names: Vec<String> = match name {
        Some(name) => {
            path(name).ok_or_else(|| anyhow!("no such chat file"))?;
            vec![name.to_owned()]
        }
        None => list()?.into_iter().map(|(name, _)| name).collect(),
    };
    let dir = dir()?;
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    for name in &names {
        std::fs::remove_file(dir.join(name))?;
    }
    Ok(names.len())
}

/// Removes the oldest files beyond the limits (keeping room for the one about to be made).
fn prune(dir: &Path) {
    let Ok(mut files) = list() else { return };
    let mut total: u64 = files.iter().map(|(_, len)| len).sum();
    let mut removed = 0;
    while !files.is_empty() && (files.len() >= MAX_FILES || total > MAX_BYTES) {
        let (name, len) = files.remove(0);
        if std::fs::remove_file(dir.join(&name)).is_ok() {
            removed += 1;
        }
        total = total.saturating_sub(len);
    }
    if removed > 0 {
        log::info!("chat log: removed the {removed} oldest files");
    }
}

/// `2026-11-01-203105` (with the time) or `2026-11-01`; before the clock is set, the time since
/// boot (`0000-00-00-<seconds>`), which sorts before every dated file.
fn stamp(with_time: bool) -> String {
    match crate::clock::local_timestamp() {
        Some((t, s, _)) if with_time => {
            format!("{:04}-{:02}-{:02}-{:02}{:02}{s:02}", t.year, t.month, t.day, t.hour, t.minute)
        }
        Some((t, _, _)) => format!("{:04}-{:02}-{:02}", t.year, t.month, t.day),
        None => format!("0000-00-00-{}", uptime_ms() / 1000),
    }
}

/// `2026-11-01T20:31:05.123` local time, or `+12.345s` since boot before the clock is set.
fn now() -> String {
    let Some((t, s, _)) = crate::clock::local_timestamp() else {
        let ms = uptime_ms();
        return format!("+{}.{:03}s", ms / 1000, ms % 1000);
    };
    let mut tv = esp_idf_svc::sys::timeval { tv_sec: 0, tv_usec: 0 };
    // SAFETY: fills the out-parameter; no time zone asked for.
    unsafe { esp_idf_svc::sys::gettimeofday(&mut tv, std::ptr::null_mut()) };
    let ms = tv.tv_usec / 1000;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{s:02}.{ms:03}", t.year, t.month, t.day, t.hour, t.minute)
}

fn uptime_ms() -> u64 {
    // SAFETY: reads the system timer.
    (unsafe { esp_idf_svc::sys::esp_timer_get_time() } / 1000) as u64
}
