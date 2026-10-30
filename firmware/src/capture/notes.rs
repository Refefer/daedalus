//! The note taker: transcribes each piece of conversation the recorder cuts at a pause, appends
//! it to `transcript.txt` (line by line, so a crash keeps everything transcribed so far), and every
//! few minutes of new conversation asks the model what those lines add to the notes, which are
//! kept by topic and only ever grow (`voice_core::notes`). They're saved whole at each update as
//! `notes.json` and `notes.md`, and shown on the notes screen. Pieces the server can't take yet wait in order and are
//! retried; only after several failures is one marked as lost in the transcript.
//!
//! It runs on its own thread, so the recording never waits for the server, and the agent's
//! conversations go on as usual (both share the endpoint).

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use voice_core::capture::{RecordingMeta, Segment};
use voice_core::chat::build_request_once;
use voice_core::notes::{Notes, Update, transcript_line};
use voice_core::text::{is_noise, normalize_transcript};
use voice_core::web::RecordingId;
use w7c_ui::{NoteSessionRow, NotesShown, Speaker, UiEvent, UiHandle};

use super::{RecordingFile, path};
use crate::agent::api::Api;

/// Transcript lines kept in memory (for questions about the conversation).
const TAIL: usize = 200;
/// New lines kept for the next update while the server is unreachable.
const MAX_PENDING: usize = 300;
/// Pieces waiting to be transcribed (8–30 s each): about half an hour or more.
const MAX_QUEUED: usize = 120;
/// Attempts at a piece before it's marked as lost.
const MAX_TRIES: u32 = 5;
/// Wait before the next attempt, times the failures so far.
const RETRY_AFTER: Duration = Duration::from_secs(15);

/// The notes being taken, shared with the agent and the web page.
pub struct Live {
    pub id: String,
    pub title: String,
    pub notes: Notes,
    pub tail: VecDeque<String>,
    pub lines: usize,
    pub started: Instant,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// Development console: typed lines stand in for the microphone, so the note taker can be tested
/// silently (`/notes-text`, `/line`).
#[cfg(feature = "dev-console")]
pub mod typed {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static ON: AtomicBool = AtomicBool::new(false);
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Starts note taking that ignores the microphone and takes typed lines instead.
    pub fn start(title: &str) -> anyhow::Result<()> {
        ON.store(true, Ordering::Relaxed);
        let started = super::super::start(voice_core::capture::SessionKind::Notes, Some(title), false);
        if started.is_err() {
            ON.store(false, Ordering::Relaxed);
        }
        started.map(|_| ())
    }

    pub fn line(text: &str) {
        LINES.lock().expect("typed lock").push(text.to_owned());
    }

    pub(super) fn on() -> bool {
        ON.load(Ordering::Relaxed)
    }

    pub(super) fn take() -> Vec<String> {
        std::mem::take(&mut *LINES.lock().expect("typed lock"))
    }

    pub(super) fn end() {
        ON.store(false, Ordering::Relaxed);
        LINES.lock().expect("typed lock").clear();
    }
}

/// Calls `f` with the live notes, if note taking is running.
pub fn with_live<R>(f: impl FnOnce(&Live) -> R) -> Option<R> {
    LIVE.lock().expect("notes lock").as_ref().map(f)
}

/// Most of the notes given to the model when it's asked about them.
const DESCRIBE_MAX: usize = 12 * 1024;

/// The live notes and the last `lines` transcript lines, as text for the model.
pub fn describe(lines: usize) -> Option<String> {
    with_live(|live| {
        let tail: Vec<&str> = live.tail.iter().rev().take(lines).rev().map(String::as_str).collect();
        let mut notes = live.notes.to_markdown(&live.title, None);
        if notes.len() > DESCRIBE_MAX {
            let mut cut = DESCRIBE_MAX;
            while !notes.is_char_boundary(cut) {
                cut -= 1;
            }
            notes.truncate(cut);
            notes.push_str("…");
        }
        format!("The notes so far:\n{notes}\n\nLatest transcript ({} of {} lines):\n{}", tail.len(), live.lines, tail.join("\n"))
    })
}

/// The sessions with notes on the card, newest first, for "All notes".
pub fn sessions() -> Vec<NoteSessionRow> {
    let mut rows: Vec<(i64, NoteSessionRow)> = Vec::new();
    for entry in std::fs::read_dir(super::ROOT).into_iter().flatten().flatten() {
        let Some(id) = entry.file_name().to_str().and_then(RecordingId::parse) else { continue };
        let has_notes = [RecordingFile::NotesData, RecordingFile::Notes].iter().any(|f| path(&id, *f).exists());
        if !has_notes {
            continue;
        }
        let meta = super::read_meta(&id);
        let title = meta.as_ref().and_then(|m| m.title.clone()).unwrap_or_else(|| "Notes".into());
        let mut detail = vec![meta.as_ref().and_then(|m| m.started.clone()).unwrap_or_else(|| id.as_str().to_owned())];
        if let Some(m) = &meta {
            detail.push(super::duration_words(m.duration_ms / 1000));
        }
        if with_live(|l| l.id == id.as_str()).unwrap_or(false) {
            detail.push("taking notes now".into());
        }
        let key = meta.as_ref().and_then(|m| m.started_unix).unwrap_or(0);
        rows.push((key, NoteSessionRow { id: id.as_str().to_owned(), title, detail: detail.join(" · ") }));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// A session's notes: the live ones, `notes.json`, or (from before notes were kept by topic)
/// `notes.md` as text.
pub fn load(id: &str) -> Option<NotesShown> {
    if let Some(shown) = with_live(|l| (l.id == id).then(|| live_shown(l))).flatten() {
        return Some(shown);
    }
    let id = RecordingId::parse(id)?;
    let meta = super::read_meta(&id);
    let notes = match std::fs::read(path(&id, RecordingFile::NotesData)) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok()?,
        Err(_) => {
            let text = std::fs::read_to_string(path(&id, RecordingFile::Notes)).ok()?;
            Notes { summary: text.chars().take(2000).collect(), ..Notes::default() }
        }
    };
    let mut status = vec![meta.as_ref().and_then(|m| m.started.clone()).unwrap_or_else(|| id.as_str().to_owned())];
    if let Some(m) = &meta {
        status.push(super::duration_words(m.duration_ms / 1000));
    }
    Some(NotesShown {
        id: id.as_str().to_owned(),
        title: meta.and_then(|m| m.title).unwrap_or_else(|| "Notes".into()),
        status: status.join(" · "),
        live: false,
        notes,
    })
}

fn live_shown(live: &Live) -> NotesShown {
    NotesShown {
        id: live.id.clone(),
        title: live.title.clone(),
        status: format!(
            "Taking notes · {} · {} topics",
            super::duration_words(live.started.elapsed().as_secs()),
            live.notes.topics.len()
        ),
        live: true,
        notes: live.notes.clone(),
    }
}

/// Background requests never stop half way (a stopped session still gets its final notes).
fn never() -> bool {
    false
}

pub(super) struct Worker {
    pub meta: RecordingMeta,
    pub segments: Receiver<Segment>,
}

impl Worker {
    pub fn run(self) {
        crate::alloc::prefer_psram();
        let Some(id) = RecordingId::parse(&self.meta.id) else { return };
        let title = self.meta.title.clone().unwrap_or_else(|| "Notes".into());
        *LIVE.lock().expect("notes lock") =
            Some(Live {
                id: self.meta.id.clone(),
                title: title.clone(),
                notes: Notes::default(),
                tail: VecDeque::new(),
                lines: 0,
                started: Instant::now(),
            });
        let every = Duration::from_secs(u64::from(crate::settings::current().recording.notes_every_s.get()));
        let mut pending: Vec<String> = Vec::new();
        let mut last_update = Instant::now();
        let mut notes = Notes::default();
        self.show_live();
        // Pieces wait here, in order, until transcribed: a busy or unreachable server delays the
        // transcript instead of losing parts of it.
        let mut queue: VecDeque<Segment> = VecDeque::new();
        let mut failures = 0;
        let mut retry_at = Instant::now();
        let mut ended = false;
        loop {
            if !ended {
                let wait = if queue.is_empty() { Duration::from_secs(1) } else { Duration::ZERO };
                match self.segments.recv_timeout(wait) {
                    #[cfg(feature = "dev-console")]
                    Ok(_) if typed::on() => {}
                    Ok(segment) => queue.push_back(segment),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => ended = true,
                }
                while let Ok(segment) = self.segments.try_recv() {
                    #[cfg(feature = "dev-console")]
                    if typed::on() {
                        continue;
                    }
                    queue.push_back(segment);
                }
                #[cfg(feature = "dev-console")]
                for text in typed::take() {
                    let at = with_live(|l| l.started.elapsed().as_millis() as u64).unwrap_or(0);
                    let line = transcript_line(at, &text);
                    self.append(&id, &line);
                    pending.push(line);
                }
                while queue.len() > MAX_QUEUED {
                    let lost = queue.pop_front().expect("not empty");
                    self.append(&id, &transcript_line(lost.start_ms, "(not transcribed: the server fell too far behind)"));
                }
            }
            if let Some(segment) = queue.front()
                && Instant::now() >= retry_at
            {
                match self.transcribe(segment) {
                    Ok(line) => {
                        failures = 0;
                        if let Some(line) = line {
                            self.append(&id, &line);
                            pending.push(line);
                            if pending.len() > MAX_PENDING {
                                pending.remove(0);
                            }
                        }
                        queue.pop_front();
                    }
                    Err(e) => {
                        failures += 1;
                        log::warn!("notes {}: transcription failed ({failures}): {e:#}", self.meta.id);
                        // After the session, don't keep a dead server's queue waiting long.
                        if failures >= if ended { 2 } else { MAX_TRIES } {
                            failures = 0;
                            let lost = queue.pop_front().expect("not empty");
                            self.append(&id, &transcript_line(lost.start_ms, "(couldn't transcribe this part)"));
                        } else {
                            retry_at = Instant::now() + RETRY_AFTER * failures;
                        }
                    }
                }
            } else if ended && queue.is_empty() {
                break;
            } else if !queue.is_empty() {
                std::thread::sleep(Duration::from_millis(500));
            }
            if !ended && !pending.is_empty() && last_update.elapsed() >= every {
                last_update = Instant::now();
                if self.update(&mut notes, &pending, false) {
                    pending.clear();
                    self.save(&id, &notes, &title);
                }
                self.show_live();
            }
        }
        // The session ended: the last lines and the final notes.
        let had_lines = with_live(|l| l.lines > 0).unwrap_or(false);
        if had_lines {
            self.update(&mut notes, &pending, true);
            self.save(&id, &notes, &title);
        }
        let mine = LIVE.lock().expect("notes lock").take_if(|l| l.id == self.meta.id).is_some();
        if mine {
            // The notes screen keeps showing them, now final (if it's open).
            let status = match &self.meta.started {
                Some(started) => format!("Final notes · {started}"),
                None => "Final notes".into(),
            };
            UiHandle.send(UiEvent::Notes(Box::new(NotesShown {
                id: self.meta.id.clone(),
                title: title.clone(),
                status,
                live: false,
                notes: notes.clone(),
            })));
        }
        let line = if had_lines { "The final notes are ready." } else { "Nothing was said, so there are no notes." };
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line.into() });
        log::info!("notes {}: done", self.meta.id);
        #[cfg(feature = "dev-console")]
        typed::end();
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    }

    fn api(&self) -> Option<Api> {
        Api::new(&crate::settings::current().assistant).map(|api| api.with_cancel(never))
    }

    /// The segment's text as a transcript line, `None` for noise; an error if the server didn't
    /// answer (the piece is tried again).
    fn transcribe(&self, segment: &Segment) -> anyhow::Result<Option<String>> {
        let api = self.api().ok_or_else(|| anyhow::anyhow!("no assistant endpoint is set"))?;
        let started = Instant::now();
        let text = api.transcribe(&segment.samples)?.trim().to_owned();
        log::info!(
            "notes: {} s of speech in {} ms: {text:?}",
            segment.samples.len() / super::RATE as usize,
            started.elapsed().as_millis()
        );
        // The cleaned-up form (lower case, no punctuation) only decides what is noise.
        let plain = normalize_transcript(&text);
        if plain.is_empty() || is_noise(&plain) {
            return Ok(None);
        }
        Ok(Some(transcript_line(segment.start_ms, &text)))
    }

    fn append(&self, id: &RecordingId, line: &str) {
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path(id, RecordingFile::Transcript))
            .and_then(|mut f| writeln!(f, "{line}"));
        if let Err(e) = written {
            log::warn!("notes {}: writing the transcript: {e}", self.meta.id);
        }
        if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == self.meta.id) {
            live.tail.push_back(line.to_owned());
            if live.tail.len() > TAIL {
                live.tail.pop_front();
            }
            live.lines += 1;
        }
    }

    /// Adds what `lines` say to `notes`; false if the server didn't answer usefully (the lines
    /// are offered again next time).
    fn update(&self, notes: &mut Notes, lines: &[String], finished: bool) -> bool {
        let Some(api) = self.api() else { return false };
        let Some(model) = api.assistant().chat_model.clone() else { return false };
        let request = build_request_once(model.as_str(), &notes.update_messages(lines, finished), &api.assistant().chat);
        let started = Instant::now();
        match api.chat_once(&request).map(|answer| Update::parse(&answer)) {
            Ok(Ok(update)) => {
                notes.merge(update);
                log::info!(
                    "notes {}: {} lines merged in {} ms ({} topics)",
                    self.meta.id,
                    lines.len(),
                    started.elapsed().as_millis(),
                    notes.topics.len()
                );
                if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == self.meta.id) {
                    live.notes = notes.clone();
                }
                true
            }
            Ok(Err(e)) => {
                log::warn!("notes {}: the model's notes didn't parse: {e}", self.meta.id);
                false
            }
            Err(e) => {
                log::warn!("notes {}: updating failed: {e:#}", self.meta.id);
                false
            }
        }
    }

    /// `notes.json` (everything, by topic) and `notes.md` (to read), each replaced whole.
    fn save(&self, id: &RecordingId, notes: &Notes, title: &str) {
        let json = serde_json::to_vec_pretty(notes).unwrap_or_default();
        let markdown = notes.to_markdown(title, self.meta.started.as_deref());
        for (file, bytes) in [(RecordingFile::NotesData, json), (RecordingFile::Notes, markdown.into_bytes())] {
            if let Err(e) = write_replacing(&path(id, file), &bytes) {
                log::warn!("notes {}: writing {}: {e}", self.meta.id, file.name());
            }
        }
    }

    fn show_live(&self) {
        if let Some(shown) = with_live(|l| (l.id == self.meta.id).then(|| live_shown(l))).flatten() {
            UiHandle.send(UiEvent::Notes(Box::new(shown)));
        }
    }
}

/// Writes beside, then swaps in, so a crash mid-write keeps the previous version. (FAT can't
/// rename over a file, so the old one goes first.)
fn write_replacing(target: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let fresh = target.with_extension("new");
    std::fs::write(&fresh, bytes)?;
    match std::fs::remove_file(target) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::rename(&fresh, target)
}
