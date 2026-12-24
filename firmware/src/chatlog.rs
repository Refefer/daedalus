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
//! so it can be replayed. Lines are written by a thread of their own, so a conversation never
//! waits for the card; each is appended and closed as it is written, so a crash loses only the last
//! few. The oldest files go once there are more than [`MAX_FILES`] or [`MAX_BYTES`].

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Mutex, OnceLock};

use anyhow::{Result, anyhow};
use esp_idf_svc::hal::cpu::Core;
use serde_json::{Map, Value, json};

use crate::board::sdcard;
use crate::task::{Stack, spawn};

/// The folder on the card.
const DIR: &str = "chats";
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Lines waiting for the card. A request is tens of kilobytes, so not many; past this (a card
/// that stopped answering) lines are dropped rather than holding up the conversation.
const WAITING: usize = 16;

/// Held while the folder changes: a line being written, or files being deleted.
static WRITING: Mutex<()> = Mutex::new(());
/// To the writer thread.
static LINES: OnceLock<SyncSender<Line>> = OnceLock::new();

/// A whole line (with its newline) for the end of the file at `path`.
struct Line {
    path: PathBuf,
    text: Vec<u8>,
}

/// Starts the writer thread. It runs even while chats aren't saved: the setting may change.
pub fn init() -> Result<()> {
    if !sdcard::mounted() {
        return Ok(());
    }
    let (tx, rx) = mpsc::sync_channel(WAITING);
    spawn(c"chat-log", Core::Core1, 2, Stack::Psram(8 * 1024), move || {
        crate::alloc::prefer_psram();
        run(&rx);
    })?;
    LINES.set(tx).ok();
    Ok(())
}

fn run(lines: &Receiver<Line>) {
    // Looking up every file's size takes seconds with a full folder (FAT searches the folder
    // from its start for each), so it's done once and kept up to date from then on.
    let mut files: Option<Vec<(String, u64)>> = enabled().then(|| list().ok()).flatten();
    for line in lines {
        let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = append(&mut files, &line) {
            log::warn!("chat log {}: {e}", line.path.display());
        }
    }
}

/// Appends `line` to its file; before making a new file, makes room for it.
fn append(files: &mut Option<Vec<(String, u64)>>, line: &Line) -> std::io::Result<()> {
    let (Some(dir), Some(name)) = (line.path.parent(), line.path.file_name().and_then(|n| n.to_str())) else {
        return Ok(());
    };
    let files = match files {
        Some(files) => files,
        None => files.insert(list().map_err(std::io::Error::other)?),
    };
    let at = match files.iter().position(|(n, _)| n == name) {
        Some(at) => at,
        None => {
            std::fs::create_dir_all(dir)?;
            prune(dir, files);
            files.push((name.to_owned(), 0));
            files.len() - 1
        }
    };
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&line.path)?;
    file.write_all(&line.text)?;
    files[at].1 += line.text.len() as u64;
    Ok(())
}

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
        // Named to the second, and one conversation at a time: no other file has this name.
        let log = Self { path: dir_path().join(format!("{}-conversation.jsonl", stamp(true))) };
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

    /// Queues `{"at", "event", ...fields}`; `fields` is an object (anything else goes under `data`).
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
        self.queue(text.into_bytes());
    }

    /// Queues a request: `body` is our own JSON, written as it was sent (re-encoded only if it
    /// somehow isn't one line).
    pub fn request(&self, to: &str, body: &str) {
        if body.contains('\n') || serde_json::from_str::<serde::de::IgnoredAny>(body).is_err() {
            let body = serde_json::from_str::<Value>(body).unwrap_or_else(|_| body.into());
            return self.write("request", json!({ "to": to, "body": body }));
        }
        let head = json!({ "at": now(), "event": "request", "to": to }).to_string();
        let mut text = Vec::with_capacity(head.len() + body.len() + 16);
        text.extend_from_slice(&head.as_bytes()[..head.len() - 1]);
        text.extend_from_slice(b",\"body\":");
        text.extend_from_slice(body.as_bytes());
        text.extend_from_slice(b"}\n");
        self.queue(text);
    }

    /// Hands a line to the writer thread; never waits.
    fn queue(&self, text: Vec<u8>) {
        let Some(lines) = LINES.get() else { return };
        if lines.try_send(Line { path: self.path.clone(), text }).is_err() {
            log::warn!("chat log: the card is behind; a line was dropped");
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

/// Removes the oldest of `files` beyond the limits (keeping room for the one about to be made).
/// One already deleted from the web page only leaves the list.
fn prune(dir: &Path, files: &mut Vec<(String, u64)>) {
    files.sort();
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
