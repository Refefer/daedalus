//! Notes that couldn't be finished because a server was down or a model was missing: what each
//! session still needs is kept on the memory card, and done when the models work again and
//! nothing else is going on. The missed pieces are transcribed from the kept audio, their lines
//! put into the transcript, and the notes written again from it; then the audio goes, if it
//! wasn't meant to be kept.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use serde::{Deserialize, Serialize};
use voice_core::capture::{RecordingMeta, Segment};
use voice_core::health::Part;
use voice_core::web::RecordingId;
use w7c_ui::{Speaker, UiEvent, UiHandle};

use super::{RecordingFile, notes, path};
use crate::audio::Capture;
use crate::board::sdcard;
use crate::task::{Stack, spawn};

const FILE: &str = "unfinished-notes.json";
/// The first wait before trying again; it doubles up to the longest.
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
/// Attempts at writing the notes with a model that answers, but not usefully.
const MAX_TRIES: u8 = 3;

/// What a session still needs: its missed pieces transcribed, if any, and its notes written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Unfinished {
    id: String,
    missed: Vec<Segment>,
    /// Where pieces start that the server won't take: left as they are, and the audio kept.
    #[serde(default)]
    refused: Vec<u64>,
    keep_audio: bool,
    #[serde(default)]
    tries: u8,
}

struct Queue {
    /// `None` until read from the card.
    sessions: Option<Vec<Unfinished>>,
    next: Option<Instant>,
    wait: Duration,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { sessions: None, next: None, wait: FIRST_WAIT });
static WORKING: AtomicBool = AtomicBool::new(false);

/// Changes the list, on the card too.
fn change(f: impl FnOnce(&mut Vec<Unfinished>)) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let known = queue.sessions.take().or_else(read);
    let sessions = queue.sessions.insert(known.unwrap_or_default());
    let before = sessions.clone();
    f(sessions);
    if *sessions != before
        && let Err(e) = sdcard::data_file(FILE)
            .and_then(|file| sdcard::write_replacing(&file, &serde_json::to_vec(sessions).unwrap_or_default()))
    {
        log::warn!("unfinished notes: writing the list: {e}");
    }
}

/// The list on the card; `None` if the card can't be read now.
fn read() -> Option<Vec<Unfinished>> {
    match sdcard::data_file(FILE).and_then(|file| sdcard::read_replaced(&file)) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("{FILE}: {e}; starting anew");
            Vec::new()
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(e) => {
            log::warn!("{FILE}: {e}");
            None
        }
    }
}

/// Session `meta` ended with pieces not transcribed (`missed`) or its notes not written.
pub(super) fn add(meta: &RecordingMeta, missed: Vec<Segment>) {
    log::info!("notes {}: to be finished later ({} parts to transcribe)", meta.id, missed.len());
    let session = Unfinished { id: meta.id.clone(), missed, refused: Vec::new(), keep_audio: meta.audio, tries: 0 };
    change(|sessions| {
        sessions.retain(|s| s.id != session.id);
        sessions.push(session);
    });
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue.wait = FIRST_WAIT;
    queue.next = Some(Instant::now() + FIRST_WAIT);
}

/// Nobody is talking to the device or having notes taken.
fn idle() -> bool {
    super::active_id().is_none() && notes::with_live(|_| ()).is_none() && crate::audio::capture_mode() == Capture::Off
}

/// Starts on the first session that can be finished now, if any (called every few seconds).
pub fn poll() {
    if WORKING.load(Ordering::Acquire) || !sdcard::mounted() || !idle() || crate::net::own_address().is_none() {
        return;
    }
    let works = |part| crate::health::problem(part).is_none();
    let session = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if queue.next.is_some_and(|next| Instant::now() < next) {
            return;
        }
        if queue.sessions.is_none() {
            queue.sessions = read();
        }
        let Some(sessions) = &queue.sessions else {
            queue.next = Some(Instant::now() + FIRST_WAIT);
            return;
        };
        let ready = |s: &&Unfinished| works(Part::Chat) && (s.missed.is_empty() || works(Part::SpeechToText));
        let Some(session) = sessions.iter().find(ready).cloned() else { return };
        // Until this attempt says otherwise.
        queue.next = Some(Instant::now() + queue.wait);
        queue.wait = (queue.wait * 2).min(LONGEST_WAIT);
        session
    };
    WORKING.store(true, Ordering::Release);
    let spawned = spawn(c"notes-later", Core::Core1, 2, Stack::Psram(24 * 1024), move || {
        crate::alloc::prefer_psram();
        let id = session.id.clone();
        let mut session = session;
        let done = finish(&mut session);
        change(|sessions| {
            sessions.retain(|s| s.id != id);
            if done.is_none() {
                // Behind the others, so one that keeps failing doesn't hold them up.
                sessions.push(session);
            }
        });
        if let Some(line) = done {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            queue.next = None;
            queue.wait = FIRST_WAIT;
            drop(queue);
            if !line.is_empty() {
                log::info!("notes {id}: {line}");
                UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line });
            }
        }
        WORKING.store(false, Ordering::Release);
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        log::warn!("unfinished notes: {e:#}");
        WORKING.store(false, Ordering::Release);
    }
}

/// Does what `session` still needs. What to say once there's nothing more to do for it; `None`
/// to go on another time (`session` then has what's left).
fn finish(session: &mut Unfinished) -> Option<String> {
    let Some(id) = RecordingId::parse(&session.id).filter(|id| super::dir(id).exists()) else {
        return Some(String::new()); // deleted since
    };
    log::info!("notes {}: finishing them ({} parts to transcribe)", session.id, session.missed.len());
    let (mut left, mut refused, mut recovered) = (session.missed.clone(), session.refused.clone(), Vec::new());
    while let Some(piece) = left.first().copied() {
        if !idle() {
            break;
        }
        match notes::transcribe(&id, &piece) {
            Ok(line) => recovered.extend(line),
            Err(e) => {
                log::warn!("notes {}: transcribing later: {e:#}", session.id);
                if !notes::refused(&e) {
                    break;
                }
                refused.push(piece.start_ms);
            }
        }
        left.remove(0);
    }
    let still: Vec<u64> = left.iter().map(|p| p.start_ms).chain(refused.iter().copied()).collect();
    let speech = match notes::fill_transcript(&id, &recovered, &still) {
        Ok(speech) => speech,
        Err(e) => {
            log::warn!("notes {}: writing the transcript: {e}", session.id);
            return None;
        }
    };
    // Only now are those pieces done with.
    (session.missed, session.refused) = (left, refused);
    if !session.missed.is_empty() || !idle() {
        return None;
    }
    let mut written = true;
    if speech && let Err(e) = notes::rewrite(&session.id) {
        log::warn!("notes {}: writing them later: {e}", session.id);
        if crate::health::problem(Part::Chat).is_some() {
            return None;
        }
        session.tries += 1;
        if session.tries < MAX_TRIES {
            return None;
        }
        written = false;
    }
    if session.refused.is_empty() && !session.keep_audio {
        drop_audio(&id);
    }
    let title = notes::load(&session.id).map_or_else(|| "the last session".to_owned(), |n| format!("\"{}\"", n.title));
    Some(match (speech, written, session.refused.len()) {
        (false, _, 0) => "Nothing was said in the notes that were waiting to be transcribed.".to_owned(),
        (false, ..) => "The audio of the last notes couldn't be transcribed. It's on the web page under Recordings.".to_owned(),
        (true, true, 0) => format!("The notes for {title} are complete now."),
        (true, true, n) => format!("The notes for {title} are written, but {n} parts couldn't be transcribed. The audio is kept."),
        (true, false, _) => format!("The notes for {title} couldn't be written. The transcript is saved."),
    })
}

/// The audio was only kept for this.
fn drop_audio(id: &RecordingId) {
    match std::fs::remove_file(path(id, RecordingFile::Audio)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("notes {}: removing the audio: {e}", id.as_str());
        }
        _ => {
            if let Some(mut meta) = super::read_meta(id).filter(|m| m.audio) {
                meta.audio = false;
                if let Err(e) = super::write_meta(&meta) {
                    log::warn!("notes {}: {e:#}", id.as_str());
                }
            }
        }
    }
}
