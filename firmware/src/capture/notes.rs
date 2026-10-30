//! The note taker: transcribes each piece of conversation the recorder cuts at a pause, appends
//! it to `transcript.txt` (line by line, so a crash keeps everything transcribed so far), and every
//! few minutes of new conversation asks the model to update the notes (`notes.md`, rewritten each
//! time, and the live notes on screen). Pieces the server can't take yet wait in order and are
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
use voice_core::notes::{Notes, transcript_line};
use voice_core::scene::Keep;
use voice_core::text::{is_noise, normalize_transcript};
use voice_core::web::RecordingId;
use w7c_ui::{Speaker, UiEvent, UiHandle};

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
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// Calls `f` with the live notes, if note taking is running.
pub fn with_live<R>(f: impl FnOnce(&Live) -> R) -> Option<R> {
    LIVE.lock().expect("notes lock").as_ref().map(f)
}

/// The live notes and the last `lines` transcript lines, as text for the model.
pub fn describe(lines: usize) -> Option<String> {
    with_live(|live| {
        let tail: Vec<&str> = live.tail.iter().rev().take(lines).rev().map(String::as_str).collect();
        format!(
            "Notes on \"{}\" so far: {}\n\nLatest transcript ({} of {} lines):\n{}",
            live.title,
            live.notes.to_json(),
            tail.len(),
            live.lines,
            tail.join("\n")
        )
    })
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
            Some(Live { id: self.meta.id.clone(), title: title.clone(), notes: Notes::default(), tail: VecDeque::new(), lines: 0 });
        let started = Instant::now();
        let every = Duration::from_secs(u64::from(crate::settings::current().recording.notes_every_s.get()));
        let mut pending: Vec<String> = Vec::new();
        let mut last_update = Instant::now();
        let mut notes = Notes::default();
        self.show(&notes, &title, &format!("Taking notes · {}", super::duration_words(0)));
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
                    Ok(segment) => queue.push_back(segment),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => ended = true,
                }
                while let Ok(segment) = self.segments.try_recv() {
                    queue.push_back(segment);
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
                if let Some(updated) = self.update(&notes, &pending, false) {
                    notes = updated;
                    pending.clear();
                    self.save(&id, &notes, &title);
                }
                let status = format!("Taking notes · {}", super::duration_words(started.elapsed().as_secs()));
                self.show(&notes, &title, &status);
            }
        }
        // The session ended: the last lines and the final notes.
        let had_lines = with_live(|l| l.lines > 0).unwrap_or(false);
        if had_lines {
            if let Some(updated) = self.update(&notes, &pending, true) {
                notes = updated;
            }
            self.save(&id, &notes, &title);
        }
        let mine = LIVE.lock().expect("notes lock").take_if(|l| l.id == self.meta.id).is_some();
        if mine {
            UiHandle.send(UiEvent::Standing(None));
            if had_lines {
                // The final notes stay up until the next question.
                let scene = notes.to_scene(&title, "Final notes · download them from the web page", Keep::Turn);
                UiHandle.send(UiEvent::Scene(Box::new(scene)));
            }
        }
        let line = if had_lines { "The final notes are ready." } else { "Nothing was said, so there are no notes." };
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line.into() });
        log::info!("notes {}: done", self.meta.id);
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

    /// The notes updated with `lines`, or `None` if the server didn't answer usefully.
    fn update(&self, notes: &Notes, lines: &[String], finished: bool) -> Option<Notes> {
        let api = self.api()?;
        let model = api.assistant().chat_model.clone()?;
        let request = build_request_once(model.as_str(), &notes.update_messages(lines, finished), &api.assistant().chat);
        let started = Instant::now();
        match api.chat_once(&request).map(|answer| Notes::parse_lenient(&answer)) {
            Ok(Ok(updated)) => {
                log::info!("notes {}: updated from {} lines in {} ms", self.meta.id, lines.len(), started.elapsed().as_millis());
                if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == self.meta.id) {
                    live.notes = updated.clone();
                }
                Some(updated)
            }
            Ok(Err(e)) => {
                log::warn!("notes {}: the model's notes didn't parse: {e}", self.meta.id);
                None
            }
            Err(e) => {
                log::warn!("notes {}: updating failed: {e:#}", self.meta.id);
                None
            }
        }
    }

    fn save(&self, id: &RecordingId, notes: &Notes, title: &str) {
        let markdown = notes.to_markdown(title, self.meta.started.as_deref());
        // Written beside, then swapped in, so a crash mid-write keeps the previous notes. (FAT
        // can't rename over a file, so the old one goes first.)
        let target = path(id, RecordingFile::Notes);
        let fresh = target.with_extension("new");
        let saved = std::fs::write(&fresh, markdown)
            .and_then(|()| match std::fs::remove_file(&target) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            })
            .and_then(|()| std::fs::rename(&fresh, &target));
        if let Err(e) = saved {
            log::warn!("notes {}: writing notes.md: {e}", self.meta.id);
        }
    }

    fn show(&self, notes: &Notes, title: &str, status: &str) {
        if with_live(|l| l.id == self.meta.id).unwrap_or(false) {
            UiHandle.send(UiEvent::Standing(Some(Box::new(notes.to_scene(title, status, Keep::Session)))));
        }
    }
}
