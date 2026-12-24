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
//!   transcript, with a title and the conversation's to-dos (owners and due dates when said):
//!   in one request, unless the language model's context window (a setting) is too small for
//!   it; then in parts, which one more request sets against each other ([`final_notes`]).
//!
//! The notes are saved whole at each update as `notes.json` and `notes.md`, and shown on the
//! notes screen. A finished session's to-dos stay in its notes until the user ticks one there, which
//! puts it on the To-do list knowing the notes it's from; unticking it or taking it off the list is
//! remembered in the notes ([`track`], [`dismissed`]), and the screen can ask what was said around
//! a to-do or a decision ([`context`]).

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use voice_core::capture::{PageFrom, RecordingMeta, Segment, page};
use voice_core::chat::{build_request, build_request_once};
use voice_core::lists::{FromNotes, NewItem};
use voice_core::notes::{
    ActionItem, FinalNotes, Noted, Notes, Query, Reconciled, Tracking, Update, excerpt, final_messages, list_page,
    parse_at, part_bytes, reconcile_messages, split_transcript, timestamp, transcript_line, fill_in, has_speech, missed_line,
};
use voice_core::reminders::LocalDate;
use voice_core::settings::{Correction, Corrections};
use voice_core::text::{is_noise, normalize_transcript};
use voice_core::web::RecordingId;
use w7c_ui::{NoteContext, NoteSessionRow, NotesShown, NotesState, SessionPage, Speaker, UiEvent, UiHandle};

use super::{RecordingFile, path};
use crate::agent::api::{Api, HttpStatus};

/// Transcript lines kept in memory (for questions about the conversation).
const TAIL: usize = 200;
/// New lines kept for the next update while the server is unreachable.
const MAX_PENDING: usize = 300;
/// Pieces waiting to be transcribed (8–30 s each, a few bytes here: the audio is on the card):
/// more than the longest session has.
const MAX_QUEUED: usize = 8192;
/// Attempts at a piece the server itself refuses before it's marked as lost.
const MAX_TRIES: u32 = 5;
/// The longest wait before the next attempt, in `RETRY_AFTER`s.
const MAX_WAITS: u32 = 4;
/// Wait before the next attempt, times the failures so far.
const RETRY_AFTER: Duration = Duration::from_secs(15);
/// New lines that are enough for a notes update...
const ENOUGH_LINES: usize = 3;
/// ...once this long has passed since the last one ended.
const MIN_GAP: Duration = Duration::from_secs(20);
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
    /// The last transcription, or update of the notes, failed.
    not_transcribing: bool,
    not_writing: bool,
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
/// Held while a saved session's `notes.json` is read, changed and saved again (never while the
/// lists are changed: taking a to-do off them comes back here, [`dismissed`]).
static SAVED: Mutex<()> = Mutex::new(());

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

/// A saved session: its id and `meta.json`, if that reads.
type Saved = (RecordingId, Option<RecordingMeta>);

/// The saved session `id`, if it has notes or a transcript. Only its own folder is looked at.
fn find(id: &str) -> Result<Saved, String> {
    match RecordingId::parse(id).filter(super::has_notes) {
        Some(id) => {
            let meta = super::read_meta(&id);
            Ok((id, meta))
        }
        None => Err(unknown_id(id)),
    }
}

/// The newest `n` saved sessions with notes or a transcript (only those `meta.json` are read).
fn newest(n: usize) -> Vec<Saved> {
    let (ids, _) = super::sorted_ids();
    page(&ids, &PageFrom::Newest, n, super::has_notes)
        .indices
        .into_iter()
        .map(|i| {
            let meta = super::read_meta(&ids[i]);
            (ids[i].clone(), meta)
        })
        .collect()
}

/// The saved session `id`, or with none the most recent.
fn pick(id: Option<&str>) -> Result<Saved, String> {
    match id {
        Some(id) => find(id),
        None => newest(1).into_iter().next().ok_or_else(|| "there are no saved notes on the memory card".to_owned()),
    }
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

/// Sessions on a page of "All notes".
pub const SESSIONS_PAGE: usize = 20;

/// A page of the sessions with notes on the card, newest first, for "All notes": from the newest,
/// or after the session `older_than` (from the page before). Only the page's sessions are read.
pub fn sessions(older_than: Option<&str>) -> SessionPage {
    let (ids, _) = super::sorted_ids();
    let from = older_than.and_then(RecordingId::parse).map_or(PageFrom::Newest, PageFrom::OlderThan);
    let with_notes = |id: &RecordingId| [RecordingFile::NotesData, RecordingFile::Notes].iter().any(|f| path(id, *f).exists());
    let paged = page(&ids, &from, SESSIONS_PAGE, with_notes);
    let active = super::active_id();
    let rows = paged
        .indices
        .iter()
        .map(|&i| {
            let id = &ids[i];
            let meta = super::read_meta(id);
            let mut detail = when_of(id, &meta);
            if with_live(|l| l.id == id.as_str()).unwrap_or(false) {
                detail.push_str(" · taking notes now");
            }
            NoteSessionRow {
                id: id.as_str().to_owned(),
                title: title_of(&meta),
                detail,
                active: active.as_deref() == Some(id.as_str()),
            }
        })
        .collect();
    SessionPage { from: older_than.map(str::to_owned), rows, older: paged.older.map(|id| id.as_str().to_owned()) }
}

/// Sessions a search looks through, newest first.
const SEARCH_SESSIONS: usize = 100;
const SEARCH_NOTE_HITS: usize = 8;
const SEARCH_LINE_HITS: usize = 6;
const SEARCH_MAX: usize = 6 * 1024;

/// The most sessions one `notes_list` page reads; the page shows as many as fit.
const LIST_ROWS: usize = 40;

/// A page of the saved notes on the card, for the agent, from the `offset`th newest on: id,
/// title, date, length, participants and topics, and the offset of the next page.
pub fn list_saved(offset: usize) -> String {
    let (ids, _) = super::sorted_ids();
    let paged = page(&ids, &PageFrom::Skip(offset), LIST_ROWS, super::has_notes);
    let rows = paged.indices.iter().map(|&i| {
        let id = &ids[i];
        let meta = &super::read_meta(id);
        let mut row = format!("- id {}: \"{}\", {}", id.as_str(), title_of(meta), when_of(id, meta));
        let notes = read_notes(id).unwrap_or_default();
        if !notes.participants.is_empty() {
            row.push_str(&format!("; with: {}", notes.participants.join(", ")));
        }
        let topics: Vec<String> = notes.topics.into_iter().map(|t| t.title).collect();
        if !topics.is_empty() {
            row.push_str(&format!("; topics: {}", topics.join(", ")));
        }
        row
    });
    list_page(offset, rows, paged.older.is_some())
}

/// A saved session's notes in full (capped), for the agent; with no id, the most recent.
pub fn read_saved(id: Option<&str>) -> Result<String, String> {
    let (id, meta) = pick(id)?;
    let lines = std::fs::read_to_string(path(&id, RecordingFile::Transcript)).map(|t| t.lines().count()).unwrap_or(0);
    let mut out = match read_notes(&id) {
        Some(notes) => notes.to_markdown(&title_of(&meta), Some(&when_of(&id, &meta))),
        None => format!("# {}\n\n_{}_\n\n(No notes were written.)\n", title_of(&meta), when_of(&id, &meta)),
    };
    clip(&mut out, DESCRIBE_MAX);
    out.push_str(&format!(
        "\n(id {}; the transcript has {lines} lines: notes_search finds what was said, notes_transcript reads it)",
        id.as_str()
    ));
    Ok(out)
}

/// What one `notes_transcript` call returns at most.
const TRANSCRIPT_MAX: usize = 6 * 1024;

/// A stretch of a session's transcript as it was said, for the agent: from `from` (`hh:mm:ss` or
/// `mm:ss`; the start without it), as much as one call holds. With no id, the most recent session
/// (the one running, if one is).
pub fn read_transcript(id: Option<&str>, from: Option<&str>) -> Result<String, String> {
    let from_ms = match from {
        Some(from) => Some(parse_at(from).ok_or_else(|| format!("\"{from}\" isn't a time: give from as hh:mm:ss or mm:ss, e.g. 00:12:30"))?),
        None => None,
    };
    let (id, meta) = pick(id)?;
    let read = {
        let _transcript = TRANSCRIPT.lock().expect("transcript lock");
        let file = std::fs::File::open(path(&id, RecordingFile::Transcript)).map_err(|_| format!("session {} has no transcript", id.as_str()))?;
        excerpt(std::io::BufReader::new(file).lines().map_while(Result::ok), from_ms, TRANSCRIPT_MAX)
    };
    let ends = read.last_ms.map(timestamp).unwrap_or_else(|| "00:00:00".into());
    if read.lines.is_empty() {
        return Err(match read.total {
            0 => format!("the transcript of session {} is empty", id.as_str()),
            _ => format!("nothing was said that late: the transcript's last line is at {ends}"),
        });
    }
    let mut out = format!(
        "Transcript of \"{}\" (id {}, {}; {} lines, to {ends}). Speakers aren't labelled.\n{}\n",
        title_of(&meta),
        id.as_str(),
        when_of(&id, &meta),
        read.total,
        read.lines.join("\n")
    );
    match read.next_ms {
        Some(next) => out.push_str(&format!("(it goes on: call again with from {} for what comes next)", timestamp(next))),
        None => out.push_str("(that is the end of the transcript)"),
    }
    Ok(out)
}

/// The notes and transcript lines that match `query`, across the saved sessions (or one).
pub fn search_saved(query: &str, id: Option<&str>) -> Result<String, String> {
    let query = Query::parse(query).ok_or("search for a few keywords, e.g. \"launch date\"")?;
    // The sessions' `meta.json` are read only for those with matches.
    let all: Vec<RecordingId> = match id {
        Some(id) => vec![find(id)?.0],
        None => {
            let (ids, _) = super::sorted_ids();
            page(&ids, &PageFrom::Newest, SEARCH_SESSIONS, super::has_notes).indices.into_iter().map(|i| ids[i].clone()).collect()
        }
    };
    if all.is_empty() {
        return Err("there are no saved notes on the memory card".into());
    }
    let mut out = String::new();
    let mut found = 0;
    for id in &all {
        let mut section = Vec::new();
        if let Some(notes) = read_notes(id) {
            for hit in notes.search(&query).into_iter().take(SEARCH_NOTE_HITS) {
                section.push(match &hit.topic {
                    Some(topic) => format!("- {} under \"{topic}\": {}", hit.kind, hit.text),
                    None => format!("- {}: {}", hit.kind, hit.text),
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
        let meta = &super::read_meta(id);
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
    let live_id = with_live(|l| l.id.clone());
    let (id, meta) = pick(id.or(live_id.as_deref()))?;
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
    let _saved = SAVED.lock().expect("saved notes lock");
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

/// The error for an id the model made up, with the newest real ones to pick from.
fn unknown_id(id: &str) -> String {
    let known: Vec<String> = newest(5).iter().map(|(i, m)| format!("{} (\"{}\")", i.as_str(), title_of(m))).collect();
    if known.is_empty() {
        return "there are no saved notes on the memory card".into();
    }
    format!("no saved notes with id {id}; the newest are: {} (notes_list pages through the rest)", known.join(", "))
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
        Phase::Taking if live.not_transcribing => {
            (NotesState::Taking, "Not transcribing · retrying".to_owned())
        }
        Phase::Taking if live.not_writing => {
            (NotesState::Taking, "Notes not updating · retrying".to_owned())
        }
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
        not_transcribing: false,
        not_writing: false,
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

/// The segment's text as a transcript line, `None` for noise; an error if the server didn't
/// answer (the piece is tried again).
pub(super) fn transcribe(id: &RecordingId, segment: &Segment) -> anyhow::Result<Option<String>> {
    let api = api().ok_or_else(|| anyhow::anyhow!("no assistant endpoint is set"))?;
    let started = Instant::now();
    let heard = api.transcribe_file(&path(id, RecordingFile::Audio), segment.start, segment.len)?;
    let text = corrections(id.as_str()).apply(heard.trim()).into_owned();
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

/// Whether the server answered but won't take this piece (others may do better), rather than
/// being unreachable, failing or without the model.
pub(super) fn refused(e: &anyhow::Error) -> bool {
    e.downcast_ref::<HttpStatus>().is_some_and(|s| matches!(s.status, 400 | 413 | 415 | 422 | 500))
}

/// Puts lines transcribed later into a finished session's transcript (`voice_core::notes::fill_in`);
/// whether it now has anything that was said.
pub(super) fn fill_transcript(id: &RecordingId, recovered: &[String], missed: &[u64]) -> std::io::Result<bool> {
    let _transcript = TRANSCRIPT.lock().expect("transcript lock");
    let file = path(id, RecordingFile::Transcript);
    // (A crash may have left it half swapped.)
    let old = match crate::board::sdcard::read_replaced(&file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let new = fill_in(&old, recovered, missed);
    if new != old {
        crate::board::sdcard::write_replacing(&file, new.as_bytes())?;
    }
    Ok(has_speech(&new))
}

/// What a transcript line stands for.
pub(super) enum Said {
    Heard,
    /// Pieces that couldn't be transcribed.
    Lost(Vec<Segment>),
}

/// The transcriber: turns the recorder's pieces into transcript lines, and hands them to the
/// writer.
pub(super) struct Worker {
    pub meta: RecordingMeta,
    pub segments: Receiver<Segment>,
    /// To the writer; dropped once everything is transcribed.
    pub lines: Option<Sender<(String, Said)>>,
    /// Pieces that couldn't be transcribed.
    pub lost: usize,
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
                    self.append(&id, &line, Said::Heard);
                }
                while queue.len() > MAX_QUEUED {
                    let lost = queue.pop_front().expect("not empty");
                    self.append(&id, &missed_line(lost.start_ms, 1), Said::Lost(vec![lost]));
                }
            }
            if let Some(segment) = queue.front()
                && Instant::now() >= retry_at
            {
                match transcribe(&id, segment) {
                    Ok(line) => {
                        failures = 0;
                        self.transcribing(true);
                        if let Some(line) = line {
                            self.append(&id, &line, Said::Heard);
                        }
                        queue.pop_front();
                    }
                    Err(e) => {
                        failures += 1;
                        log::warn!("notes {}: transcription failed ({failures}): {e:#}", self.meta.id);
                        self.transcribing(false);
                        // The server answers, but not for this piece: the others may do better.
                        let refused = refused(&e);
                        if refused && failures >= if ended { 2 } else { MAX_TRIES } {
                            failures = 0;
                            let lost = queue.pop_front().expect("not empty");
                            self.append(&id, &missed_line(lost.start_ms, 1), Said::Lost(vec![lost]));
                        } else if !refused && ended && failures >= 2 {
                            // After the session a dead server isn't waited for: the audio is kept,
                            // and the rest is done once it's back (`super::unfinished`).
                            let line = missed_line(segment.start_ms, queue.len());
                            self.append(&id, &line, Said::Lost(queue.drain(..).collect()));
                        } else {
                            // While it lasts, everything waits for the server to come back.
                            retry_at = Instant::now() + RETRY_AFTER * failures.min(MAX_WAITS);
                        }
                    }
                }
            } else if ended && queue.is_empty() {
                break;
            } else if !queue.is_empty() {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        // Without "keep the audio", the file was only for transcribing; it's all there is of the
        // parts that couldn't be.
        let lost = self.lost;
        if lost > 0 && !self.meta.audio {
            log::warn!("notes {}: {lost} parts weren't transcribed; keeping the audio", self.meta.id);
            if let Some(mut meta) = super::read_meta(&id) {
                meta.audio = true;
                if let Err(e) = super::write_meta(&meta) {
                    log::warn!("notes {}: {e:#}", self.meta.id);
                }
            }
        } else if !self.meta.audio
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

    /// Shows whether transcribing works, when that changes.
    fn transcribing(&self, works: bool) {
        if with_live(|l| l.not_transcribing) == Some(works) {
            change_live(&self.meta.id, |l| l.not_transcribing = !works);
        }
    }

    /// Adds a line to the transcript (on the card and in memory) and hands it to the writer.
    fn append(&mut self, id: &RecordingId, line: &str, said: Said) {
        if let Said::Lost(pieces) = &said {
            self.lost += pieces.len();
        }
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
            lines.send((line.to_owned(), said)).ok();
        }
    }
}

/// The writer: keeps the notes up to date as lines come, and writes the final notes at the end.
pub(super) struct Writer {
    pub meta: RecordingMeta,
    pub lines: Receiver<(String, Said)>,
    /// Whether anything said was transcribed, and the pieces that couldn't be.
    pub heard: bool,
    pub lost: Vec<Segment>,
}

impl Writer {
    pub fn run(mut self) {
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
            let mut next = match self.lines.recv_timeout(Duration::from_secs(1)) {
                Ok(line) => Some(line),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    ended = true;
                    None
                }
            };
            while let Some((line, said)) = next {
                match said {
                    Said::Heard => self.heard = true,
                    Said::Lost(pieces) => self.lost.extend(pieces),
                }
                pending.push(line);
                next = self.lines.try_recv().ok();
            }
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
            let updated = self.update(&mut notes, &pending, false);
            change_live(&self.meta.id, |l| l.not_writing = !updated);
            if updated {
                pending.clear();
                waiting_since = None;
                save_notes(&id, &notes, &self.title(&notes), self.meta.started.as_deref());
            } else {
                // Tried; the lines wait their turn again rather than retrying at once.
                waiting_since = Some(Instant::now());
            }
            last_update = Some(Instant::now());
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
    fn finish(mut self, id: &RecordingId, mut notes: Notes, pending: &[String]) {
        let missed = std::mem::take(&mut self.lost);
        let (heard, lost) = (self.heard, missed.len());
        let mut written = true;
        if heard {
            change_live(&self.meta.id, |l| l.phase = Phase::Writing);
            match final_notes(&self.meta.id, id, self.meta.started.as_deref()) {
                Ok(written) => notes = written,
                Err(e) => {
                    log::warn!("notes {}: final notes from the transcript failed ({e:#}); finishing the live notes", self.meta.id);
                    written = self.update(&mut notes, pending, true);
                }
            }
            let title = self.title(&notes);
            {
                let _saved = SAVED.lock().expect("saved notes lock");
                save_notes(id, &notes, &title, self.meta.started.as_deref());
            }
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
            let what = if written && lost == 0 { "Final notes" } else { "Incomplete notes" };
            let status = match &self.meta.started {
                Some(started) => format!("{what} · {started}"),
                None => what.into(),
            };
            UiHandle.send(UiEvent::Notes(Box::new(NotesShown {
                id: self.meta.id.clone(),
                title: self.title(&notes),
                status,
                state: NotesState::Done,
                notes,
            })));
        }
        // Its to-dos stay in the notes: the user ticks the ones they want on the To-do list.
        let line = match (heard, written, lost) {
            (false, _, 0) => "Nothing was said, so there are no notes.".to_owned(),
            (false, ..) => "Speech to text didn't work, so there are no notes yet. The audio is kept, and they'll be written once it works.".into(),
            (true, true, 0) => "The final notes are ready.".into(),
            (true, true, n) => format!("The notes are ready, but {n} parts couldn't be transcribed. The audio is kept, and they'll be added once it works."),
            (true, false, 0) => "The chat model didn't work, so the notes are incomplete. The transcript is saved, and they'll be finished once it works.".into(),
            (true, false, n) => format!("The notes are incomplete, and {n} parts couldn't be transcribed. The transcript and the audio are saved, and they'll be finished once it works."),
        };
        if !written || lost > 0 {
            super::unfinished::add(&self.meta, missed);
            UiHandle.send(UiEvent::Wake);
        }
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line });
        log::info!("notes {}: done (stack left {} B)", self.meta.id, crate::task::stack_left());
        #[cfg(feature = "dev-console")]
        typed::end();
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    }
}

/// Session `session`'s notes written from its whole transcript. In one request when the model
/// has no stated context window or the transcript and the answer fit it; else in parts (each told
/// the topics found before it, and no more of the others), after which one more request gives
/// the whole conversation's title and summary and says which of the parts' decisions, to-dos and
/// open questions the rest of the conversation overtook.
fn final_notes(session: &str, id: &RecordingId, started: Option<&str>) -> anyhow::Result<Notes> {
    let api = api().ok_or_else(|| anyhow::anyhow!("no assistant endpoint is set"))?;
    let began = Instant::now();
    let fixes = corrections(session);
    let transcript = {
        let _transcript = TRANSCRIPT.lock().expect("transcript lock");
        std::fs::read_to_string(path(id, RecordingFile::Transcript))?
    };
    let transcript: String = transcript.lines().map(|line| format!("{}\n", fixes.apply(line))).collect();
    let date = started.and_then(|s| s.get(..10)).and_then(LocalDate::parse);
    let words = vocabulary(&fixes);
    let limit = part_bytes(api.context_window(), api.options().max_tokens.map(|n| n.get()));
    let parts = split_transcript(&transcript, limit);
    let mut written: Vec<FinalNotes> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let earlier: Vec<String> = written.iter().flat_map(|w| w.topics.iter().map(|t| t.title.clone())).collect();
        let earlier: Vec<&str> = earlier.iter().map(String::as_str).collect();
        let messages = final_messages(part, (i + 1, parts.len()), &earlier, date, &words);
        let answer = api.chat_text(&build_request(api.model_id(), &messages, &[], api.options()), FINAL_ANSWER_MAX)?;
        written.push(FinalNotes::parse(&answer, part).map_err(|e| anyhow::anyhow!("part {} of {}: {e}", i + 1, parts.len()))?);
    }
    let summaries: Vec<String> = written.iter().filter_map(|w| w.summary.clone()).collect();
    let mut notes = Notes::from_final(written);
    let mut settled = None;
    if parts.len() > 1 {
        // Without it, the parts stand as they were noted, under the first part's title and summary.
        let request = build_request(api.model_id(), &reconcile_messages(&notes, &summaries, date), &[], api.options());
        match api.chat_text(&request, FINAL_ANSWER_MAX).map(|answer| Reconciled::parse(&answer)) {
            Ok(Ok(reconciled)) => {
                settled = notes.reconcile(reconciled);
                if settled.is_none() {
                    log::warn!("notes {session}: setting the parts against each other would drop most of them; all are kept");
                }
            }
            Ok(Err(e)) => log::warn!("notes {session}: setting the parts against each other didn't parse: {e}"),
            Err(e) => log::warn!("notes {session}: setting the parts against each other failed: {e:#}"),
        }
    }
    notes.correct(&fixes);
    log::info!(
        "notes {session}: final notes from {} lines ({} KB, {} parts, {} items overtaken) in {} ms: {} topics, {} to-dos, {} participants",
        transcript.lines().count(),
        transcript.len() / 1024,
        parts.len(),
        settled.unwrap_or(0),
        began.elapsed().as_millis(),
        notes.topics.len(),
        notes.todos.len(),
        notes.participants.len()
    );
    Ok(notes)
}

/// Writes a finished session's notes again from its transcript ([`final_notes`]), in place of
/// the ones saved. Its to-dos keep what's known of them (on the To-do list, or taken off for
/// good); those on the list follow the notes, and ones the notes no longer have come off it (new
/// ones wait in the notes to be ticked, as always). If the notes can't be written or the list can't
/// be changed, the saved notes and the list stay as they were. Says what changed.
pub fn rewrite(session: &str) -> Result<String, String> {
    if with_live(|l| l.id == session).unwrap_or(false) {
        return Err("these notes are still being taken".into());
    }
    let id = RecordingId::parse(session).ok_or("there are no such notes")?;
    let meta = super::read_meta(&id);
    let started = meta.as_ref().and_then(|m| m.started.clone());
    let mut notes = final_notes(session, &id, started.as_deref()).map_err(|e| format!("{e:#}"))?;
    if notes.topics.is_empty() {
        return Err("the model noted nothing".into());
    }
    let old = read_notes(&id);
    let now = old.as_ref().map(|old| notes.carry_tracking(old)).unwrap_or_default();
    // A name the model gave it follows the new notes; the user's own stays.
    let named_by_model = meta.as_ref().is_some_and(|m| m.title.is_none() || m.title == old.as_ref().and_then(|o| o.title.clone()));
    let own = meta.as_ref().and_then(|m| m.title.as_deref()).filter(|_| !named_by_model);
    let title = title_for(own, &notes);
    let off = crate::lists::change_for_notes(|lists| Ok(lists.renumber_from_notes(session, &now)))?;
    {
        let _saved = SAVED.lock().expect("saved notes lock");
        save_notes(&id, &notes, &title, started.as_deref());
    }
    if named_by_model
        && let Some(named) = &notes.title
        && let Some(mut meta) = meta
        && meta.title.as_ref() != Some(named)
    {
        meta.title = Some(named.clone());
        if let Err(e) = super::write_meta(&meta) {
            log::warn!("notes {session}: naming it: {e:#}");
        }
    }
    show_saved(&id);
    let count = |notes: &Notes| (notes.decisions().count(), notes.todo_items().len(), notes.open_questions().count());
    let (decisions, todos, questions) = count(&notes);
    let was = old.as_ref().map(count).map_or(String::new(), |(d, t, q)| format!(" (were {d}, {t}, {q})"));
    Ok(format!(
        "{} topics, {decisions} decisions, {todos} to-dos, {questions} open questions{was}; {off} to-dos off the list",
        notes.topics.len()
    ))
}

/// Development console (`/renote`): writes again the notes of session `which`, or with
/// `over <KB>` of every finished session whose transcript is longer than that (the ones an
/// earlier limit cut into parts), one after the other on a task of its own (the console's stack
/// is too small even to list the sessions).
#[cfg(feature = "dev-console")]
pub fn rewrite_from_console(which: &str) {
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering;
    let over = match which.trim().strip_prefix("over ").map(|kb| kb.trim().parse::<u64>()) {
        Some(Ok(kb)) => Some(kb),
        Some(Err(_)) => return println!("renote: over how many KB?"),
        None => None,
    };
    if RUNNING.swap(true, Ordering::AcqRel) {
        return println!("renote: already writing notes again");
    }
    let which = which.trim().to_owned();
    let spawned = crate::task::spawn(c"renote", Core::Core1, 2, crate::task::Stack::Psram(24 * 1024), move || {
        crate::alloc::prefer_psram();
        let sessions: Vec<String> = match over {
            // By hand only (the console): every session on the card is looked at.
            Some(kb) => super::sorted_ids()
                .0
                .into_iter()
                .filter(|id| std::fs::metadata(path(id, RecordingFile::Transcript)).is_ok_and(|m| m.len() > kb * 1024))
                .map(|id| id.as_str().to_owned())
                .collect(),
            None => vec![which],
        };
        log::info!("renote: {} sessions: {}", sessions.len(), sessions.join(", "));
        for session in &sessions {
            match rewrite(session) {
                Ok(what) => log::info!("renote {session}: {what}"),
                Err(e) => log::warn!("renote {session}: left as it was: {e}"),
            }
        }
        log::info!("renote: done (stack left {} B)", crate::task::stack_left());
        RUNNING.store(false, Ordering::Release);
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        RUNNING.store(false, Ordering::Release);
        println!("renote: {e:#}");
    }
}

/// The to-dos `which` picks (by position in the notes' `todo_items`) as items for the To-do list,
/// each saying where it's from.
fn todo_entries(
    id: &str,
    title: &str,
    started: Option<&str>,
    notes: &Notes,
    which: impl Fn(usize, &ActionItem) -> bool,
) -> Vec<(usize, NewItem)> {
    let date = started.and_then(|s| s.get(..10)).and_then(LocalDate::parse);
    notes
        .todo_items()
        .into_iter()
        .enumerate()
        .filter(|(todo, (_, a))| which(*todo, a))
        .map(|(todo, (topic, a))| {
            let from = FromNotes {
                session: id.to_owned(),
                todo,
                title: title.to_owned(),
                date,
                topic: topic.map(str::to_owned),
                owner: a.owner.clone(),
            };
            (todo, NewItem { text: a.text.clone(), due: a.due, from: Some(from) })
        })
        .collect()
}

/// Puts them on the To-do list (made if missing), with their due dates, so their reminders
/// follow: all or none. How many were added (one already on a list isn't added twice).
fn put_on_list(entries: &[(usize, NewItem)]) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let items: Vec<NewItem> = entries.iter().map(|(_, item)| item.clone()).collect();
    let (_, added) = crate::lists::change(|lists| lists.add_entries(TODO_LIST, &items))?;
    log::info!("notes {}: {added} to-dos added to {TODO_LIST}", items[0].from.as_ref().map_or("", |f| f.session.as_str()));
    Ok(added)
}

/// A saved session's `notes.json`, changed by `f` and saved (with `notes.md`) if `f` says it
/// changed anything; the notes after. `None`: there are no such notes.
fn change_saved(id: &RecordingId, f: impl FnOnce(&mut Notes) -> bool) -> Option<Notes> {
    let _saved = SAVED.lock().expect("saved notes lock");
    let bytes = std::fs::read(path(id, RecordingFile::NotesData)).ok()?;
    let mut notes: Notes = serde_json::from_slice(&bytes).ok()?;
    if f(&mut notes) {
        let meta = super::read_meta(id);
        let title = title_for(meta.as_ref().and_then(|m| m.title.as_deref()), &notes);
        save_notes(id, &notes, &title, meta.as_ref().and_then(|m| m.started.as_deref()));
    }
    Some(notes)
}

/// Shows a saved session's notes again where the notes screen has them.
fn show_saved(id: &RecordingId) {
    if let Some(shown) = load(id.as_str()) {
        UiHandle.send(UiEvent::NotesUpdated(Box::new(shown)));
    }
}

/// Puts a finished session's to-do (its position in the notes' `todo_items`) on the To-do list,
/// or takes it off for good; the notes remember which.
pub fn track(id: &str, todo: usize, on: bool) -> Result<(), String> {
    if with_live(|l| l.id == id).unwrap_or(false) {
        return Err("these notes are still being taken".into());
    }
    let id = RecordingId::parse(id).ok_or("there are no such notes")?;
    if on {
        let notes = read_notes(&id).ok_or("there are no such notes")?;
        let meta = super::read_meta(&id);
        let title = title_for(meta.as_ref().and_then(|m| m.title.as_deref()), &notes);
        let entries = todo_entries(id.as_str(), &title, meta.as_ref().and_then(|m| m.started.as_deref()), &notes, |i, _| i == todo);
        if entries.is_empty() {
            return Err("those notes no longer have that to-do".into());
        }
        put_on_list(&entries)?;
    } else {
        crate::lists::change(|lists| Ok(lists.remove_from_notes(id.as_str(), todo)))?;
    }
    let tracking = if on { Tracking::Listed } else { Tracking::Dismissed };
    change_saved(&id, |notes| notes.set_tracking(todo, tracking)).ok_or("there are no such notes")?;
    show_saved(&id);
    Ok(())
}

/// To-dos from notes (session, to-do) were taken off the lists while still to do: their notes
/// remember it, so they aren't offered as tracked again. On a task of its own: the lists are
/// changed from the UI thread, whose stack is small. Sessions since deleted are passed over.
pub fn dismissed(gone: Vec<(String, usize)>) {
    if gone.is_empty() {
        return;
    }
    let spawned = crate::task::spawn(c"notes-off", Core::Core1, 3, crate::task::Stack::Psram(16 * 1024), move || {
        crate::alloc::prefer_psram();
        let mut sessions: Vec<&str> = gone.iter().map(|(session, _)| session.as_str()).collect();
        sessions.sort_unstable();
        sessions.dedup();
        for session in sessions {
            let Some(id) = RecordingId::parse(session) else { continue };
            let changed = change_saved(&id, |notes| {
                let mut changed = false;
                for (_, todo) in gone.iter().filter(|(s, _)| s == session) {
                    changed |= notes.set_tracking(*todo, Tracking::Dismissed);
                }
                changed
            });
            if changed.is_some() {
                show_saved(&id);
            }
        }
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        log::warn!("notes: remembering to-dos taken off the list: {e:#}");
    }
}

/// What a session's notes and transcript have on one of its to-dos or decisions.
pub fn context(id: &str, noted: Noted) -> NoteContext {
    let session = RecordingId::parse(id);
    let meta = session.as_ref().and_then(super::read_meta);
    let notes = session.as_ref().and_then(read_notes);
    let title = match &notes {
        Some(notes) => title_for(meta.as_ref().and_then(|m| m.title.as_deref()), notes),
        None => title_of(&meta),
    };
    let date = meta.as_ref().and_then(|m| m.started.as_deref()).and_then(|s| s.get(..10)).and_then(LocalDate::parse);
    let context = session.as_ref().zip(notes.as_ref()).and_then(|(session, notes)| {
        let _transcript = TRANSCRIPT.lock().expect("transcript lock");
        // Line by line: an afternoon's transcript needn't be in memory at once.
        let lines = std::fs::File::open(path(session, RecordingFile::Transcript)).ok().map(std::io::BufReader::new);
        notes.context_of(noted, lines.into_iter().flat_map(|file| file.lines().map_while(Result::ok)))
    });
    NoteContext { id: id.to_owned(), noted, session: title, date, context }
}
