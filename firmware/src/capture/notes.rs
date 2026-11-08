//! The note taker, on two threads of its own (so the recording never waits for a server, and the
//! agent's conversations go on as usual):
//!
//! - the transcriber ([`Worker`]) transcribes each piece of conversation the recorder cuts at a
//!   pause (read back from `audio.wav`), appends it to `transcript.txt` (line by line, so a crash
//!   keeps everything transcribed so far) and hands the line on. Pieces the server can't take yet
//!   wait in order and are retried; only after several failures is one marked as lost.
//! - the writer ([`Writer`]) asks the model what new lines add to the notes, which are kept by
//!   topic and only ever grow (`voice_core::notes`), as soon as a few lines are new (or one has
//!   waited `notes_every_s`), never while the last update is still fresh. A slow model never holds
//!   up the transcript. When the session ends, it writes the notes again from the whole
//!   transcript, with a title and the conversation's to-dos (owners and due dates when said).
//!
//! The notes are saved whole at each update as `notes.json` and `notes.md`, and shown on the
//! notes screen, where the final notes' to-dos can be added to the To-do list ([`add_todos`]).

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use voice_core::capture::{RecordingMeta, Segment};
use voice_core::chat::{build_request, build_request_once};
use voice_core::lists::NewItem;
use voice_core::notes::{
    FinalNotes, Notes, Query, Update, action_label, combine_messages, final_messages, parse_combined, split_transcript,
    transcript_line,
};
use voice_core::reminders::LocalDate;
use voice_core::settings::{Correction, Corrections};
use voice_core::text::{is_noise, normalize_transcript};
use voice_core::web::RecordingId;
use w7c_ui::{NoteSessionRow, NotesShown, NotesState, Speaker, UiEvent, UiHandle};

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
/// New lines that are enough for a notes update...
const ENOUGH_LINES: usize = 3;
/// ...once this long has passed since the last one ended.
const MIN_GAP: Duration = Duration::from_secs(20);
/// The most transcript sent at once for the final notes (about 12k tokens); a longer one goes in
/// parts.
const FINAL_PART_BYTES: usize = 48 * 1024;
/// The longest final notes answer read.
const FINAL_ANSWER_MAX: usize = 96 * 1024;
/// The list to-dos from notes go to (found loosely: "todo", "To-dos"; made if missing).
const TODO_LIST: &str = "To-do";

/// The notes being taken, shared with the agent and the web page.
pub struct Live {
    pub id: String,
    pub title: String,
    pub notes: Notes,
    pub tail: VecDeque<String>,
    pub lines: usize,
    pub started: Instant,
    /// Corrections for this session only (not remembered in settings).
    pub extra: Corrections,
    phase: Phase,
}

/// How far along the session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Taking,
    /// Stopped; the last pieces are being transcribed.
    Transcribing,
    /// Writing the final notes.
    Writing,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Held while a transcript is appended to or rewritten (a correction while notes are taken).
static TRANSCRIPT: Mutex<()> = Mutex::new(());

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
        clip(&mut notes, DESCRIBE_MAX);
        format!("The notes so far:\n{notes}\n\nLatest transcript ({} of {} lines):\n{}", tail.len(), live.lines, tail.join("\n"))
    })
}

/// The sessions on the card with notes or a transcript, newest first.
fn saved() -> Vec<(RecordingId, Option<RecordingMeta>)> {
    let mut found: Vec<(RecordingId, Option<RecordingMeta>)> = std::fs::read_dir(super::ROOT)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().and_then(RecordingId::parse))
        .filter(|id| {
            [RecordingFile::NotesData, RecordingFile::Notes, RecordingFile::Transcript].iter().any(|f| path(id, *f).exists())
        })
        .map(|id| {
            let meta = super::read_meta(&id);
            (id, meta)
        })
        .collect();
    found.sort_by(|a, b| {
        let key = |m: &Option<RecordingMeta>| m.as_ref().and_then(|m| m.started_unix).unwrap_or(0);
        key(&b.1).cmp(&key(&a.1)).then_with(|| b.0.as_str().cmp(a.0.as_str()))
    });
    found
}

fn title_of(meta: &Option<RecordingMeta>) -> String {
    meta.as_ref().and_then(|m| m.title.clone()).unwrap_or_else(|| "Notes".into())
}

/// "2026-10-30 15:41 · 12 minutes" (or the id when the clock wasn't set).
fn when_of(id: &RecordingId, meta: &Option<RecordingMeta>) -> String {
    let mut parts = vec![meta.as_ref().and_then(|m| m.started.clone()).unwrap_or_else(|| id.as_str().to_owned())];
    if let Some(m) = meta {
        parts.push(super::duration_words(m.duration_ms / 1000));
    }
    parts.join(" · ")
}

/// A saved session's notes: `notes.json`, or (from before notes were kept by topic) `notes.md`
/// as the summary.
fn read_notes(id: &RecordingId) -> Option<Notes> {
    match std::fs::read(path(id, RecordingFile::NotesData)) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(_) => {
            let text = std::fs::read_to_string(path(id, RecordingFile::Notes)).ok()?;
            Some(Notes { summary: text.chars().take(2000).collect(), ..Notes::default() })
        }
    }
}

/// The sessions with notes on the card, newest first, for "All notes".
pub fn sessions() -> Vec<NoteSessionRow> {
    saved()
        .into_iter()
        .filter(|(id, _)| [RecordingFile::NotesData, RecordingFile::Notes].iter().any(|f| path(id, *f).exists()))
        .map(|(id, meta)| {
            let mut detail = when_of(&id, &meta);
            if with_live(|l| l.id == id.as_str()).unwrap_or(false) {
                detail.push_str(" · taking notes now");
            }
            let active = super::active_id().as_deref() == Some(id.as_str());
            NoteSessionRow { id: id.as_str().to_owned(), title: title_of(&meta), detail, active }
        })
        .collect()
}

/// Sessions listed for the agent.
const LIST_MAX: usize = 30;
/// Sessions a search looks through, newest first.
const SEARCH_SESSIONS: usize = 100;
const SEARCH_NOTE_HITS: usize = 8;
const SEARCH_LINE_HITS: usize = 6;
const SEARCH_MAX: usize = 6 * 1024;

/// The saved notes on the card, for the agent: id, title, date, length and topics.
pub fn list_saved() -> String {
    let all = saved();
    if all.is_empty() {
        return "There are no saved notes on the memory card.".into();
    }
    let mut out = format!("{} saved sessions, newest first:\n", all.len());
    for (id, meta) in all.iter().take(LIST_MAX) {
        out.push_str(&format!("- id {}: \"{}\", {}", id.as_str(), title_of(meta), when_of(id, meta)));
        let topics: Vec<String> = read_notes(id).map(|n| n.topics.into_iter().map(|t| t.title).collect()).unwrap_or_default();
        if !topics.is_empty() {
            out.push_str(&format!("; topics: {}", topics.join(", ")));
        }
        out.push('\n');
    }
    if all.len() > LIST_MAX {
        out.push_str(&format!("(and {} older ones; search finds those too)\n", all.len() - LIST_MAX));
    }
    out
}

/// A saved session's notes in full (capped), for the agent; with no id, the most recent.
pub fn read_saved(id: Option<&str>) -> Result<String, String> {
    let all = saved();
    let (id, meta) = match id {
        Some(id) => match all.iter().position(|(i, _)| i.as_str() == id) {
            Some(at) => all.into_iter().nth(at).expect("found"),
            None => return Err(unknown_id(id, &all)),
        },
        None => all.into_iter().next().ok_or("there are no saved notes on the memory card")?,
    };
    let lines = std::fs::read_to_string(path(&id, RecordingFile::Transcript)).map(|t| t.lines().count()).unwrap_or(0);
    let mut out = match read_notes(&id) {
        Some(notes) => notes.to_markdown(&title_of(&meta), Some(&when_of(&id, &meta))),
        None => format!("# {}\n\n_{}_\n\n(No notes were written.)\n", title_of(&meta), when_of(&id, &meta)),
    };
    clip(&mut out, DESCRIBE_MAX);
    out.push_str(&format!("\n(id {}; the transcript has {lines} lines: notes_search finds what was said)", id.as_str()));
    Ok(out)
}

/// The notes and transcript lines that match `query`, across the saved sessions (or one).
pub fn search_saved(query: &str, id: Option<&str>) -> Result<String, String> {
    let query = Query::parse(query).ok_or("search for a few keywords, e.g. \"launch date\"")?;
    let all: Vec<_> = saved().into_iter().filter(|(i, _)| id.is_none_or(|id| i.as_str() == id)).take(SEARCH_SESSIONS).collect();
    if all.is_empty() {
        return Err(match id {
            Some(id) => unknown_id(id, &saved()),
            None => "there are no saved notes on the memory card".into(),
        });
    }
    let mut out = String::new();
    let mut found = 0;
    for (id, meta) in &all {
        let mut section = Vec::new();
        if let Some(notes) = read_notes(id) {
            for hit in notes.search(&query).into_iter().take(SEARCH_NOTE_HITS) {
                section.push(match &hit.topic {
                    Some(topic) => format!("- {} under \"{topic}\": {}", hit.kind, hit.text),
                    None => format!("- summary: {}", hit.text),
                });
            }
        }
        // The transcript can be long: read it a line at a time, keeping the best few.
        let mut lines: Vec<(usize, String)> = Vec::new();
        if let Ok(file) = std::fs::File::open(path(id, RecordingFile::Transcript)) {
            for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
                if let Some(score) = query.matches(&line) {
                    lines.push((score, line));
                }
            }
        }
        lines.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let more = lines.len().saturating_sub(SEARCH_LINE_HITS);
        lines.truncate(SEARCH_LINE_HITS);
        // Back in the order they were said.
        lines.sort_by(|a, b| a.1.cmp(&b.1));
        section.extend(lines.into_iter().map(|(_, line)| format!("- said {line}")));
        if more > 0 {
            section.push(format!("- ({more} more matching transcript lines)"));
        }
        if section.is_empty() {
            continue;
        }
        found += 1;
        out.push_str(&format!("\n## \"{}\" (id {}, {})\n{}\n", title_of(meta), id.as_str(), when_of(id, meta), section.join("\n")));
        if out.len() > SEARCH_MAX {
            clip(&mut out, SEARCH_MAX);
            out.push_str("\n(more matches left out: search one session by id, or with more keywords)");
            break;
        }
    }
    Ok(if found == 0 {
        format!("nothing in the {} saved sessions matches", all.len())
    } else {
        format!("Matches in {found} of {} saved sessions, newest first:\n{out}", all.len())
    })
}

/// Fixes a misheard word or name in a session's transcript and notes: `id`, or else the notes
/// being taken, or else the most recent session. Returns the session's title and how many
/// lines and notes changed. While the session is live, the note taker keeps applying it.
pub fn correct_session(id: Option<&str>, correction: &Correction) -> Result<(String, usize), String> {
    let mut fixes = Corrections::default();
    fixes.add(correction.clone()).map_err(|e| e.to_string())?;
    let all = saved();
    let live_id = with_live(|l| l.id.clone());
    let (id, meta) = match id.or(live_id.as_deref()) {
        Some(id) => match all.iter().position(|(i, _)| i.as_str() == id) {
            Some(at) => all.into_iter().nth(at).expect("found"),
            None => return Err(unknown_id(id, &all)),
        },
        None => all.into_iter().next().ok_or("there are no saved notes on the memory card")?,
    };
    let mut changed = 0;
    // The live copies, so the screen, questions and the next update see the fix.
    if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == id.as_str()) {
        live.extra.add(correction.clone()).ok();
        live.notes.correct(&fixes);
        for line in live.tail.iter_mut() {
            if let std::borrow::Cow::Owned(fixed) = fixes.apply(line) {
                *line = fixed;
            }
        }
    }
    {
        let _transcript = TRANSCRIPT.lock().expect("transcript lock");
        let file = path(&id, RecordingFile::Transcript);
        if let Ok(text) = std::fs::read_to_string(&file) {
            let mut out = String::with_capacity(text.len());
            for line in text.lines() {
                let fixed = fixes.apply(line);
                changed += usize::from(matches!(fixed, std::borrow::Cow::Owned(_)));
                out.push_str(&fixed);
                out.push('\n');
            }
            if changed > 0 {
                crate::board::sdcard::write_replacing(&file, out.as_bytes()).map_err(|e| format!("writing the transcript: {e}"))?;
            }
        }
    }
    if let Ok(bytes) = std::fs::read(path(&id, RecordingFile::NotesData))
        && let Ok(mut notes) = serde_json::from_slice::<Notes>(&bytes)
    {
        let fixed = notes.correct(&fixes);
        if fixed > 0 {
            changed += fixed;
            let json = serde_json::to_vec_pretty(&notes).unwrap_or_default();
            let markdown = notes.to_markdown(&title_of(&meta), meta.as_ref().and_then(|m| m.started.as_deref()));
            for (file, bytes) in [(RecordingFile::NotesData, json), (RecordingFile::Notes, markdown.into_bytes())] {
                crate::board::sdcard::write_replacing(&path(&id, file), &bytes)
                    .map_err(|e| format!("writing {}: {e}", file.name()))?;
            }
        }
    }
    if live_id.as_deref() == Some(id.as_str())
        && let Some(shown) = with_live(|l| live_shown(l))
    {
        UiHandle.send(UiEvent::Notes(Box::new(shown)));
    }
    Ok((title_of(&meta), changed))
}

/// The error for an id the model made up, with the real ones to pick from.
fn unknown_id(id: &str, all: &[(RecordingId, Option<RecordingMeta>)]) -> String {
    let known: Vec<String> = all.iter().take(5).map(|(i, m)| format!("{} (\"{}\")", i.as_str(), title_of(m))).collect();
    if known.is_empty() {
        return "there are no saved notes on the memory card".into();
    }
    format!("no saved notes with id {id}; the newest are: {} (notes_list has them all)", known.join(", "))
}

fn clip(text: &mut String, max: usize) {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
}

/// A session's notes: the live ones, `notes.json`, or (from before notes were kept by topic)
/// `notes.md` as text.
pub fn load(id: &str) -> Option<NotesShown> {
    if let Some(shown) = with_live(|l| (l.id == id).then(|| live_shown(l))).flatten() {
        return Some(shown);
    }
    let id = RecordingId::parse(id)?;
    let meta = super::read_meta(&id);
    let notes = read_notes(&id)?;
    let title = title_for(meta.as_ref().and_then(|m| m.title.as_deref()), &notes);
    Some(NotesShown { id: id.as_str().to_owned(), title, status: when_of(&id, &meta), state: NotesState::Done, notes })
}

/// The name a session goes by: the user's, else the model's, else "Notes".
fn title_for(own: Option<&str>, notes: &Notes) -> String {
    own.or(notes.title.as_deref()).unwrap_or("Notes").to_owned()
}

fn live_shown(live: &Live) -> NotesShown {
    let (state, status) = match live.phase {
        Phase::Taking => (
            NotesState::Taking,
            format!(
                "Taking notes · {} · {} topics",
                super::duration_words(live.started.elapsed().as_secs()),
                live.notes.topics.len()
            ),
        ),
        Phase::Transcribing => (NotesState::Finishing, "Stopped · transcribing the last part…".to_owned()),
        Phase::Writing => (NotesState::Finishing, "Stopped · writing the final notes…".to_owned()),
    };
    NotesShown { id: live.id.clone(), title: live.title.clone(), status, state, notes: live.notes.clone() }
}

/// Starts a session's live notes (before its threads start).
pub(super) fn begin(meta: &RecordingMeta) {
    *LIVE.lock().expect("notes lock") = Some(Live {
        id: meta.id.clone(),
        title: meta.title.clone().unwrap_or_else(|| "Notes".into()),
        notes: Notes::default(),
        tail: VecDeque::new(),
        lines: 0,
        started: Instant::now(),
        extra: Corrections::default(),
        phase: Phase::Taking,
    });
    show_live(&meta.id);
}

/// Changes the live session `id`, then shows it.
fn change_live(id: &str, f: impl FnOnce(&mut Live)) {
    if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == id) {
        f(live);
    }
    show_live(id);
}

fn show_live(id: &str) {
    if let Some(shown) = with_live(|l| (l.id == id).then(|| live_shown(l))).flatten() {
        UiHandle.send(UiEvent::Notes(Box::new(shown)));
    }
}

/// Background requests never stop half way (a stopped session still gets its final notes).
fn never() -> bool {
    false
}

fn api() -> Option<Api> {
    Api::new(&crate::settings::current()).map(|api| api.with_cancel(never))
}

/// The remembered corrections and session `id`'s own.
fn corrections(id: &str) -> Corrections {
    let mut fixes = crate::settings::current().recording.corrections.clone();
    let extra = with_live(|l| (l.id == id).then(|| l.extra.clone())).flatten().unwrap_or_default();
    for c in extra.iter() {
        fixes.add(c.clone()).ok();
    }
    fixes
}

/// The names and terms the corrections spell out, for the model.
fn vocabulary(fixes: &Corrections) -> Vec<&str> {
    let mut words: Vec<&str> = fixes.iter().map(|c| c.correct.as_str()).collect();
    words.dedup();
    words
}

/// `notes.json` (everything, by topic) and `notes.md` (to read), each replaced whole.
fn save_notes(id: &RecordingId, notes: &Notes, title: &str, started: Option<&str>) {
    let json = serde_json::to_vec_pretty(notes).unwrap_or_default();
    let markdown = notes.to_markdown(title, started);
    for (file, bytes) in [(RecordingFile::NotesData, json), (RecordingFile::Notes, markdown.into_bytes())] {
        if let Err(e) = crate::board::sdcard::write_replacing(&path(id, file), &bytes) {
            log::warn!("notes {}: writing {}: {e}", id.as_str(), file.name());
        }
    }
}

/// The transcriber: turns the recorder's pieces into transcript lines, and hands them to the
/// writer.
pub(super) struct Worker {
    pub meta: RecordingMeta,
    pub segments: Receiver<Segment>,
    /// To the writer; dropped once everything is transcribed.
    pub lines: Option<Sender<String>>,
}

impl Worker {
    pub fn run(mut self) {
        crate::alloc::prefer_psram();
        let Some(id) = RecordingId::parse(&self.meta.id) else { return };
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
                    Err(RecvTimeoutError::Disconnected) => {
                        ended = true;
                        change_live(&self.meta.id, |l| l.phase = Phase::Transcribing);
                    }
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
                    let line = transcript_line(at, &corrections(&self.meta.id).apply(&text));
                    self.append(&id, &line);
                }
                while queue.len() > MAX_QUEUED {
                    let lost = queue.pop_front().expect("not empty");
                    self.append(&id, &transcript_line(lost.start_ms, "(not transcribed: the server fell too far behind)"));
                }
            }
            if let Some(segment) = queue.front()
                && Instant::now() >= retry_at
            {
                match self.transcribe(&id, segment) {
                    Ok(line) => {
                        failures = 0;
                        if let Some(line) = line {
                            self.append(&id, &line);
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
        }
        // Everything is transcribed; without "keep the audio", the file was only for that.
        if !self.meta.audio
            && let Err(e) = std::fs::remove_file(path(&id, RecordingFile::Audio))
        {
            log::warn!("notes {}: removing the audio: {e}", self.meta.id);
        }
        // The writer now writes the final notes.
        self.lines = None;
        log::info!("notes {}: transcribed (stack left {} B)", self.meta.id, crate::task::stack_left());
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    }

    /// The segment's text as a transcript line, `None` for noise; an error if the server didn't
    /// answer (the piece is tried again).
    fn transcribe(&self, id: &RecordingId, segment: &Segment) -> anyhow::Result<Option<String>> {
        let api = api().ok_or_else(|| anyhow::anyhow!("no assistant endpoint is set"))?;
        let started = Instant::now();
        let heard = api.transcribe_file(&path(id, RecordingFile::Audio), segment.start, segment.len)?;
        let text = corrections(&self.meta.id).apply(heard.trim()).into_owned();
        log::info!(
            "notes: {} s of speech in {} ms: {text:?}",
            segment.len / super::RATE as usize,
            started.elapsed().as_millis()
        );
        // The cleaned-up form (lower case, no punctuation) only decides what is noise.
        let plain = normalize_transcript(&text);
        if plain.is_empty() || is_noise(&plain) {
            return Ok(None);
        }
        Ok(Some(transcript_line(segment.start_ms, &text)))
    }

    /// Adds a line to the transcript (on the card and in memory) and hands it to the writer.
    fn append(&self, id: &RecordingId, line: &str) {
        let _transcript = TRANSCRIPT.lock().expect("transcript lock");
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
        if let Some(lines) = &self.lines {
            lines.send(line.to_owned()).ok();
        }
    }
}

/// The writer: keeps the notes up to date as lines come, and writes the final notes at the end.
pub(super) struct Writer {
    pub meta: RecordingMeta,
    pub lines: Receiver<String>,
}

impl Writer {
    pub fn run(self) {
        crate::alloc::prefer_psram();
        let Some(id) = RecordingId::parse(&self.meta.id) else { return };
        let every = Duration::from_secs(u64::from(crate::settings::current().recording.notes_every_s.get()));
        let mut notes = Notes::default();
        // Lines not in the notes yet, and since when the oldest has waited.
        let mut pending: Vec<String> = Vec::new();
        let mut waiting_since: Option<Instant> = None;
        // When the last update ended (or failed).
        let mut last_update: Option<Instant> = None;
        loop {
            let mut ended = false;
            match self.lines.recv_timeout(Duration::from_secs(1)) {
                Ok(line) => pending.push(line),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => ended = true,
            }
            pending.extend(self.lines.try_iter());
            if ended {
                break;
            }
            if pending.is_empty() {
                continue;
            }
            if pending.len() > MAX_PENDING {
                pending.drain(..pending.len() - MAX_PENDING);
            }
            let now = Instant::now();
            let since = *waiting_since.get_or_insert(now);
            let enough = pending.len() >= ENOUGH_LINES && last_update.is_none_or(|t| now.duration_since(t) >= MIN_GAP);
            if !enough && now.duration_since(since) < every {
                continue;
            }
            if self.update(&mut notes, &pending, false) {
                pending.clear();
                waiting_since = None;
                save_notes(&id, &notes, &self.title(&notes), self.meta.started.as_deref());
            } else {
                // Tried; the lines wait their turn again rather than retrying at once.
                waiting_since = Some(Instant::now());
            }
            last_update = Some(Instant::now());
            show_live(&self.meta.id);
        }
        self.finish(&id, notes, &pending);
    }

    /// The session's name: the user's, else the model's, else "Notes".
    fn title(&self, notes: &Notes) -> String {
        title_for(self.meta.title.as_deref(), notes)
    }

    /// Adds what `lines` say to `notes`; false if the server didn't answer usefully (the lines
    /// are offered again next time).
    fn update(&self, notes: &mut Notes, lines: &[String], finished: bool) -> bool {
        let Some(api) = api() else { return false };
        // Corrections made since (remembered or for this session) reach the notes and the lines.
        let fixes = corrections(&self.meta.id);
        notes.correct(&fixes);
        let lines: Vec<String> = lines.iter().map(|l| fixes.apply(l).into_owned()).collect();
        let ask_title = self.meta.title.is_none() && notes.title.is_none();
        let messages = notes.update_messages(&lines, finished, &vocabulary(&fixes), ask_title);
        let request = build_request_once(api.model_id(), &messages, api.options());
        let started = Instant::now();
        match api.chat_once(&request).map(|answer| Update::parse(&answer)) {
            Ok(Ok(update)) => {
                notes.merge(update);
                notes.correct(&fixes);
                log::info!(
                    "notes {}: {} lines merged in {} ms ({} topics)",
                    self.meta.id,
                    lines.len(),
                    started.elapsed().as_millis(),
                    notes.topics.len()
                );
                let title = self.title(notes);
                if let Some(live) = LIVE.lock().expect("notes lock").as_mut().filter(|l| l.id == self.meta.id) {
                    live.notes = notes.clone();
                    live.title = title;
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

    /// The session ended and everything is transcribed: the final notes, from the whole
    /// transcript (or, if that fails, the live notes with the last lines added).
    fn finish(self, id: &RecordingId, mut notes: Notes, pending: &[String]) {
        let had_lines = with_live(|l| l.lines > 0).unwrap_or(false);
        if had_lines {
            change_live(&self.meta.id, |l| l.phase = Phase::Writing);
            match self.final_notes(id) {
                Ok(written) => notes = written,
                Err(e) => {
                    log::warn!("notes {}: final notes from the transcript failed ({e:#}); finishing the live notes", self.meta.id);
                    self.update(&mut notes, pending, true);
                }
            }
            let title = self.title(&notes);
            save_notes(id, &notes, &title, self.meta.started.as_deref());
            // The model's name for it, for "All notes" (the recorder has finished with meta.json).
            if self.meta.title.is_none()
                && let Some(named) = &notes.title
                && let Some(mut meta) = super::read_meta(id)
            {
                meta.title = Some(named.clone());
                if let Err(e) = super::write_meta(&meta) {
                    log::warn!("notes {}: naming it: {e:#}", self.meta.id);
                }
            }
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
                title: self.title(&notes),
                status,
                state: NotesState::Done,
                notes,
            })));
        }
        let line = if had_lines { "The final notes are ready." } else { "Nothing was said, so there are no notes." };
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line.into() });
        log::info!("notes {}: done (stack left {} B)", self.meta.id, crate::task::stack_left());
        #[cfg(feature = "dev-console")]
        typed::end();
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    }

    /// The notes written from the whole transcript: in parts when it's long (each told the
    /// topics found before it), then combined.
    fn final_notes(&self, id: &RecordingId) -> anyhow::Result<Notes> {
        let api = api().ok_or_else(|| anyhow::anyhow!("no assistant endpoint is set"))?;
        let started = Instant::now();
        let fixes = corrections(&self.meta.id);
        let transcript = {
            let _transcript = TRANSCRIPT.lock().expect("transcript lock");
            std::fs::read_to_string(path(id, RecordingFile::Transcript))?
        };
        let transcript: String = transcript.lines().map(|line| format!("{}\n", fixes.apply(line))).collect();
        let date = self.meta.started.as_deref().and_then(|s| s.get(..10)).and_then(LocalDate::parse);
        let words = vocabulary(&fixes);
        let parts = split_transcript(&transcript, FINAL_PART_BYTES);
        let mut written: Vec<FinalNotes> = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let earlier: Vec<String> = written.iter().flat_map(|w| w.topics.iter().map(|t| t.title.clone())).collect();
            let earlier: Vec<&str> = earlier.iter().map(String::as_str).collect();
            let messages = final_messages(part, (i + 1, parts.len()), &earlier, date, &words);
            let answer = api.chat_text(&build_request(api.model_id(), &messages, &[], api.options()), FINAL_ANSWER_MAX)?;
            written.push(FinalNotes::parse(&answer, part).map_err(|e| anyhow::anyhow!("part {} of {}: {e}", i + 1, parts.len()))?);
        }
        let combined = if written.len() > 1 {
            let summaries: Vec<String> = written.iter().filter_map(|w| w.summary.clone()).collect();
            let topics: Vec<&str> = written.iter().flat_map(|w| w.topics.iter().map(|t| t.title.as_str())).collect();
            let request = build_request(api.model_id(), &combine_messages(&summaries, &topics, date), &[], api.options());
            // Without it, the first part's title and summary stand.
            match api.chat_text(&request, FINAL_ANSWER_MAX).map(|answer| parse_combined(&answer)) {
                Ok(Ok(combined)) => Some(combined),
                Ok(Err(e)) => {
                    log::warn!("notes {}: the combined summary didn't parse: {e}", self.meta.id);
                    None
                }
                Err(e) => {
                    log::warn!("notes {}: combining the parts failed: {e:#}", self.meta.id);
                    None
                }
            }
        } else {
            None
        };
        let mut notes = Notes::from_final(written, combined);
        notes.correct(&fixes);
        log::info!(
            "notes {}: final notes from {} lines ({} KB, {} parts) in {} ms: {} topics, {} to-dos",
            self.meta.id,
            transcript.lines().count(),
            transcript.len() / 1024,
            parts.len(),
            started.elapsed().as_millis(),
            notes.topics.len(),
            notes.todos.len()
        );
        Ok(notes)
    }
}

/// Adds the to-dos at `picked` (positions in the final notes' `todo_items`) to the To-do list
/// (made if missing), with their due dates; marks them added in the notes. How many were added
/// (ones already open on the list aren't added twice, but are marked).
pub fn add_todos(id: &str, picked: &[usize]) -> Result<usize, String> {
    if with_live(|l| l.id == id).unwrap_or(false) {
        return Err("these notes are still being taken".into());
    }
    let id = RecordingId::parse(id).ok_or("there are no such notes")?;
    let bytes = std::fs::read(path(&id, RecordingFile::NotesData)).map_err(|e| format!("reading the notes: {e}"))?;
    let mut notes: Notes = serde_json::from_slice(&bytes).map_err(|e| format!("reading the notes: {e}"))?;
    let items: Vec<NewItem> = notes
        .todo_items()
        .into_iter()
        .enumerate()
        .filter(|(i, (_, a))| picked.contains(i) && !a.added)
        .map(|(_, (_, a))| NewItem { text: action_label(a), due: a.due })
        .collect();
    if items.is_empty() {
        return Ok(0);
    }
    let (_, added) = crate::lists::change(|lists| lists.add_entries(TODO_LIST, &items))?;
    notes.mark_added(picked);
    let meta = super::read_meta(&id);
    let title = title_for(meta.as_ref().and_then(|m| m.title.as_deref()), &notes);
    save_notes(&id, &notes, &title, meta.as_ref().and_then(|m| m.started.as_deref()));
    if let Some(shown) = load(id.as_str()) {
        UiHandle.send(UiEvent::Notes(Box::new(shown)));
    }
    log::info!("notes {}: {added} to-dos added to {TODO_LIST}", id.as_str());
    Ok(added)
}
