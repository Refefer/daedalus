//! Capture sessions: long recordings (meetings) to the memory card, and the note taker built on
//! them (`notes`).
//!
//! The speech thread hands every AFE frame to [`tap`], which copies it into one of a few
//! preallocated one-second blocks and never waits: if the card falls behind and no block is free,
//! the audio is dropped and counted. The `recorder` thread (one per session) writes blocks to
//! `/sdcard/recordings/<id>/audio.wav`, rewriting the WAV header and syncing every 10 s so a
//! crash or power cut loses at most that much.

pub mod notes;
pub mod unfinished;

use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use serde_json::{Value, json};
use voice_core::capture::{
    PageFrom, RecordingMeta, Segment, Segmenter, SegmenterConfig, SessionKind, clean_title, newest_first, page, wav_header,
};
use voice_core::health::Part;
use voice_core::settings::WakeWhileRecording;
use voice_core::web::RecordingId;
use w7c_ui::{CaptureKind, CaptureStatus, Speaker, UiEvent, UiHandle};

use crate::board::sdcard;
use crate::task::{Stack, spawn};

/// The AFE's output rate.
pub const RATE: u32 = 16_000;
/// Where recordings live, one directory each.
pub const ROOT: &str = "/sdcard/recordings";
/// About a second of audio per block.
pub(crate) const BLOCK_SAMPLES: usize = RATE as usize;
/// Blocks in flight: the card may stall this many seconds before audio is dropped.
const POOL: usize = 10;
const PATCH_EVERY: Duration = Duration::from_secs(10);
const SPACE_CHECK_EVERY: Duration = Duration::from_secs(60);
/// Free space needed to start, and below which a recording stops.
const MIN_FREE_TO_START: u64 = 200 << 20;
const MIN_FREE: u64 = 50 << 20;
/// Pieces of conversation waiting for the note taker (at most 30 s each).
const NOTES_QUEUE: usize = 64;

/// The files a recording may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingFile {
    Audio,
    Transcript,
    /// The notes to read (Markdown).
    Notes,
    /// The notes in full, by topic (`voice_core::notes::Notes`).
    NotesData,
}

impl RecordingFile {
    pub const ALL: [RecordingFile; 4] = [Self::Audio, Self::Transcript, Self::Notes, Self::NotesData];

    pub fn name(self) -> &'static str {
        match self {
            Self::Audio => "audio.wav",
            Self::Transcript => "transcript.txt",
            Self::Notes => "notes.md",
            Self::NotesData => "notes.json",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Audio => "audio/wav",
            Self::Transcript => "text/plain; charset=utf-8",
            Self::Notes => "text/markdown; charset=utf-8",
            Self::NotesData => "application/json",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
}

pub fn dir(id: &RecordingId) -> PathBuf {
    PathBuf::from(ROOT).join(id.as_str())
}

pub fn path(id: &RecordingId, file: RecordingFile) -> PathBuf {
    dir(id).join(file.name())
}

/// One frame's flags within a block.
#[derive(Clone, Copy)]
pub struct FrameFlags {
    pub len: u16,
    pub speech: bool,
    /// During a conversation with the assistant that shouldn't be noted.
    pub excluded: bool,
}

/// About a second of audio, reused between the tap and the recorder.
pub struct Block {
    pub samples: Vec<i16>,
    pub frames: Vec<FrameFlags>,
}

impl Block {
    pub(crate) fn new() -> Block {
        Block { samples: Vec::with_capacity(BLOCK_SAMPLES + 1024), frames: Vec::with_capacity(64) }
    }
}

struct Tap {
    current: Option<Block>,
    free: Receiver<Block>,
    full: SyncSender<Block>,
}

/// A session is taking audio.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static TAP: Mutex<Option<Tap>> = Mutex::new(None);
/// Samples lost because no block was free.
static DROPPED: AtomicU32 = AtomicU32::new(0);

/// Adds to `DROPPED` (compare-exchange: the Xtensa backend fails on some atomic read-modify-write
/// operations).
fn count_dropped(samples: usize) {
    let mut current = DROPPED.load(Ordering::Relaxed);
    loop {
        let new = current.saturating_add(samples as u32);
        match DROPPED.compare_exchange_weak(current, new, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}
/// Whether the running session wants the VAD (the note taker cuts at pauses).
static WANTS_VAD: AtomicBool = AtomicBool::new(false);
/// Conversations with the assistant are left out of the notes (the setting, read at start).
static UNNOTED: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

struct Running {
    meta: RecordingMeta,
    started: Instant,
    /// The recorder's final metadata, when it has finished (taken by whoever waits for it).
    done: Option<Receiver<RecordingMeta>>,
}

/// Takes one AFE frame (from the speech thread). Never blocks or allocates.
pub fn tap(frame: &[i16], speech: bool, in_conversation: bool) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    // Start and stop hold the lock briefly; never wait for them here.
    let Ok(mut guard) = TAP.try_lock() else {
        count_dropped(frame.len());
        return;
    };
    let Some(tap) = guard.as_mut() else { return };
    if tap.current.is_none() {
        tap.current = tap.free.try_recv().ok();
    }
    let Some(block) = tap.current.as_mut() else {
        count_dropped(frame.len());
        return;
    };
    block.samples.extend_from_slice(frame);
    let excluded = in_conversation && UNNOTED.load(Ordering::Relaxed);
    block.frames.push(FrameFlags { len: frame.len() as u16, speech, excluded });
    if block.samples.len() >= BLOCK_SAMPLES
        && let Some(full) = tap.current.take()
    {
        // The channel holds every block there is, so this can't be full.
        tap.full.try_send(full).ok();
    }
}

/// Whether the wake word should be ignored now (a session runs and the setting says so).
pub fn ignores_wake_word() -> bool {
    ACTIVE.load(Ordering::Relaxed) && crate::settings::current().recording.wake_word == WakeWhileRecording::Ignore
}

/// Whether the speech thread should keep the VAD on outside conversations.
pub fn wants_vad() -> bool {
    ACTIVE.load(Ordering::Relaxed) && WANTS_VAD.load(Ordering::Relaxed)
}

/// The running session, for status reports: (metadata, seconds running, seconds dropped).
pub fn status() -> Option<(RecordingMeta, u64, u64)> {
    let running = RUNNING.lock().expect("capture lock");
    running.as_ref().map(|r| {
        (r.meta.clone(), r.started.elapsed().as_secs(), u64::from(DROPPED.load(Ordering::Relaxed)) / u64::from(RATE))
    })
}

/// The id of the running session, if any.
pub fn active_id() -> Option<String> {
    RUNNING.lock().expect("capture lock").as_ref().map(|r| r.meta.id.clone())
}

/// Starts a recording (`SessionKind::Recording`) or note taking.
pub fn start(kind: SessionKind, title: Option<&str>, keep_audio: bool) -> Result<RecordingMeta> {
    let mut running = RUNNING.lock().expect("capture lock");
    if let Some(r) = running.as_ref() {
        bail!("{} is already running (since {} s)", describe_kind(r.meta.kind), r.started.elapsed().as_secs());
    }
    // Kept afterwards. Note taking writes the audio file either way: the note taker transcribes
    // from it, and deletes it at the end when it isn't kept.
    let audio = kind == SessionKind::Recording || keep_audio;
    if !sdcard::mounted() {
        bail!("there's no memory card (a FAT32-formatted microSD card is needed)");
    }
    let free = sdcard::space().map(|(_, free)| free).unwrap_or(0);
    if free < MIN_FREE_TO_START {
        bail!("the memory card is nearly full ({} MB free)", free >> 20);
    }
    fs::create_dir_all(ROOT).context("creating the recordings folder")?;
    let id = new_id();
    fs::create_dir(dir(&id)).with_context(|| format!("creating {}", dir(&id).display()))?;
    let local = crate::clock::local_timestamp();
    let meta = RecordingMeta {
        id: id.as_str().to_owned(),
        title: title.and_then(clean_title),
        kind,
        started: local.map(|(t, _, _)| format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute)),
        started_unix: local.map(|(_, _, unix)| unix),
        duration_ms: 0,
        dropped_ms: 0,
        audio,
        finished: false,
    };
    let mut wav = File::create(path(&id, RecordingFile::Audio)).context("creating audio.wav")?;
    wav.write_all(&wav_header(RATE, 0))?;
    write_meta(&meta)?;

    let (full_tx, full_rx) = mpsc::sync_channel(POOL);
    let (free_tx, free_rx) = mpsc::sync_channel(POOL);
    for _ in 0..POOL {
        free_tx.send(Block::new()).ok();
    }
    let (done_tx, done_rx) = mpsc::channel();
    let notes = if kind == SessionKind::Notes {
        let (tx, rx) = mpsc::sync_channel(NOTES_QUEUE);
        let (lines_tx, lines_rx) = mpsc::channel();
        notes::begin(&meta);
        let writer = notes::Writer { meta: meta.clone(), lines: lines_rx, heard: false, lost: Vec::new() };
        spawn(c"notes-write", Core::Core1, 3, Stack::Psram(24 * 1024), move || writer.run())?;
        let worker = notes::Worker { meta: meta.clone(), segments: rx, lines: Some(lines_tx), lost: 0 };
        spawn(c"notes", Core::Core1, 3, Stack::Psram(16 * 1024), move || worker.run())?;
        Some((Segmenter::new(SegmenterConfig::default(), RATE), tx))
    } else {
        None
    };
    let recorder = Recorder { meta: meta.clone(), wav: Some(wav), full: full_rx, free: free_tx, done: done_tx, notes };
    DROPPED.store(0, Ordering::Relaxed);
    WANTS_VAD.store(kind == SessionKind::Notes, Ordering::Relaxed);
    let wake_word = crate::settings::current().recording.wake_word;
    UNNOTED.store(wake_word == WakeWhileRecording::AnswerUnnoted, Ordering::Relaxed);
    *TAP.lock().expect("tap lock") = Some(Tap { current: None, free: free_rx, full: full_tx });
    spawn(c"recorder", Core::Core1, 3, Stack::Psram(8 * 1024), move || recorder.run())?;
    ACTIVE.store(true, Ordering::Relaxed);
    *running = Some(Running { meta: meta.clone(), started: Instant::now(), done: Some(done_rx) });
    drop(running);
    UiHandle.send(UiEvent::Capture(Some(CaptureStatus { kind: ui_kind(kind), elapsed_s: 0 })));
    log::info!("{} {} started", describe_kind(kind), meta.id);
    if kind == SessionKind::Notes {
        // Said now, while something can be done about it.
        let broken = |part| crate::health::problem(part).is_some();
        let trouble = if broken(Part::SpeechToText) {
            Some("Recording, but speech to text isn't working: there may be no notes until it's fixed.")
        } else if broken(Part::Chat) {
            Some("Recording and transcribing, but the chat model isn't working: there may be no notes until it's fixed.")
        } else {
            None
        };
        if let Some(text) = trouble {
            UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: text.into() });
        }
    }
    Ok(meta)
}

/// Stops the session without waiting for it to finish writing (for the UI thread).
pub fn request_stop() {
    ACTIVE.store(false, Ordering::Relaxed);
    if let Some(mut tap) = TAP.lock().expect("tap lock").take()
        && let Some(block) = tap.current.take()
        && !block.samples.is_empty()
    {
        tap.full.try_send(block).ok();
    }
    // Dropping the tap closes the recorder's channel: it writes what's left and finishes.
}

/// Stops the session and waits for its files to be complete.
pub fn stop() -> Result<RecordingMeta> {
    let done = {
        let mut running = RUNNING.lock().expect("capture lock");
        let Some(r) = running.as_mut() else { bail!("nothing is recording") };
        r.done.take().ok_or_else(|| anyhow!("it is already stopping"))?
    };
    request_stop();
    done.recv_timeout(Duration::from_secs(15)).map_err(|_| anyhow!("the recording didn't finish writing"))
}

fn ui_kind(kind: SessionKind) -> CaptureKind {
    match kind {
        SessionKind::Recording => CaptureKind::Recording,
        SessionKind::Notes => CaptureKind::Notes,
    }
}

pub fn describe_kind(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Recording => "a recording",
        SessionKind::Notes => "note taking",
    }
}

/// `YYYYMMDD-HHMMSS` from the clock (or uptime), unused so far.
fn new_id() -> RecordingId {
    let base = match crate::clock::local_timestamp() {
        Some((t, second, _)) => RecordingId::from_time(t.year as u16, t.month, t.day, t.hour, t.minute, second),
        None => {
            // SAFETY: plain timer and RNG queries.
            let (uptime, random) = unsafe { (sys::esp_timer_get_time() / 1_000_000, sys::esp_random() % 10_000) };
            RecordingId::from_uptime(random, uptime as u64)
        }
    };
    let mut id = base.clone();
    let mut n = 2;
    while dir(&id).exists() {
        id = base.with_suffix(n);
        n += 1;
    }
    id
}

/// A recording's `meta.json`, if it reads.
pub fn read_meta(id: &RecordingId) -> Option<RecordingMeta> {
    fs::read(dir(id).join("meta.json")).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

pub(super) fn write_meta(meta: &RecordingMeta) -> Result<()> {
    let id = RecordingId::parse(&meta.id).ok_or_else(|| anyhow!("bad id"))?;
    let json = serde_json::to_vec_pretty(meta)?;
    fs::write(dir(&id).join("meta.json"), json).context("writing meta.json")
}

struct Recorder {
    meta: RecordingMeta,
    /// The audio file, until it is closed at the end.
    wav: Option<File>,
    full: Receiver<Block>,
    free: SyncSender<Block>,
    done: mpsc::Sender<RecordingMeta>,
    /// For note taking: cuts the stream into pieces for the note taker's thread.
    notes: Option<(Segmenter, SyncSender<Segment>)>,
}

impl Recorder {
    fn run(mut self) {
        crate::alloc::prefer_psram();
        let max = Duration::from_secs(u64::from(crate::settings::current().recording.max_hours.get()) * 3600);
        let mut samples: u64 = 0;
        let mut last_patch = Instant::now();
        let mut last_space = Instant::now();
        let mut stopping: Option<&'static str> = None;
        let mut failed = None;
        loop {
            match self.full.recv_timeout(Duration::from_secs(1)) {
                Ok(mut block) => {
                    if let Some(wav) = self.wav.as_mut()
                        && failed.is_none()
                        && let Err(e) = write_samples(wav, &block.samples)
                    {
                        failed = Some(format!("{e:#}"));
                        request_stop();
                    }
                    samples += block.samples.len() as u64;
                    self.segment(&block);
                    block.samples.clear();
                    block.frames.clear();
                    self.free.try_send(block).ok();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if last_patch.elapsed() >= PATCH_EVERY {
                last_patch = Instant::now();
                self.checkpoint(samples, false);
            }
            if stopping.is_none() && samples / u64::from(RATE) >= max.as_secs() {
                stopping = Some("it reached the longest recording set in Settings");
                request_stop();
            }
            if stopping.is_none() && self.wav.is_some() && last_space.elapsed() >= SPACE_CHECK_EVERY {
                last_space = Instant::now();
                if sdcard::space().is_some_and(|(_, free)| free < MIN_FREE) {
                    stopping = Some("the memory card is nearly full");
                    request_stop();
                }
            }
        }
        self.checkpoint(samples, true);
        // Closed before the note taker hears the session is over: it reads the file, and may
        // delete it.
        self.wav = None;
        if let Some((mut segmenter, tx)) = self.notes.take()
            && let Some(last) = segmenter.finish()
        {
            tx.send(last).ok();
            // Dropping `tx` tells the note taker the session is over.
        }
        let meta = self.meta.clone();
        *RUNNING.lock().expect("capture lock") = None;
        UiHandle.send(UiEvent::Capture(None));
        let why = failed.as_deref().map(|e| format!("writing to the card failed: {e}")).or(stopping.map(str::to_owned));
        let line = match &why {
            Some(why) => format!("Stopped {} because {why}.", describe_kind(meta.kind)),
            None => format!("Stopped {} ({}).", describe_kind(meta.kind), duration_words(meta.duration_ms / 1000)),
        };
        log::info!("{line}");
        UiHandle.send(UiEvent::Said { speaker: Speaker::Notice, text: line });
        self.done.send(meta).ok();
        drop(self);
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
    }

    /// Feeds a block (already in the audio file) to the note taker's segmenter. A piece is handed
    /// over once the file on the card has it, since the note taker reads it from there.
    fn segment(&mut self, block: &Block) {
        let Self { notes, wav, meta, .. } = self;
        let Some((segmenter, tx)) = notes.as_mut() else { return };
        let mut offset = 0;
        let mut synced = false;
        for f in &block.frames {
            let frame = &block.samples[offset..offset + usize::from(f.len)];
            offset += usize::from(f.len);
            let Some(segment) = segmenter.push(frame, f.speech, f.excluded) else { continue };
            if !synced && let Some(wav) = wav.as_mut() {
                synced = true;
                if let Err(e) = wav.sync_data() {
                    log::warn!("recording {}: writing the audio out: {e}", meta.id);
                }
            }
            if tx.try_send(segment).is_err() {
                log::warn!("recording {}: the note taker is behind; a piece was skipped", meta.id);
            }
        }
    }

    /// Makes the files consistent up to now.
    fn checkpoint(&mut self, samples: u64, finished: bool) {
        self.meta.duration_ms = samples * 1000 / u64::from(RATE);
        self.meta.dropped_ms = u64::from(DROPPED.load(Ordering::Relaxed)) * 1000 / u64::from(RATE);
        self.meta.finished = finished;
        if let Some(wav) = self.wav.as_mut() {
            let bytes = (samples * 2).min(u64::from(u32::MAX - 36)) as u32;
            let patched = wav
                .seek(SeekFrom::Start(0))
                .and_then(|_| wav.write_all(&wav_header(RATE, bytes)))
                .and_then(|_| wav.seek(SeekFrom::End(0)))
                .and_then(|_| wav.sync_data());
            if let Err(e) = patched {
                log::warn!("recording {}: updating the header: {e}", self.meta.id);
            }
        }
        if let Err(e) = write_meta(&self.meta) {
            log::warn!("recording {}: {e:#}", self.meta.id);
        }
    }
}

pub(crate) fn write_samples(file: &mut File, samples: &[i16]) -> std::io::Result<()> {
    // SAFETY: i16 has no padding; the target is little-endian, as WAV is.
    let bytes = unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), samples.len() * 2) };
    file.write_all(bytes)
}

pub fn duration_words(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min {} s", seconds / 60, seconds % 60),
        _ => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
    }
}

/// The recordings' ids on the card, in the folder's order, and why the folder couldn't be read to
/// its end, if it couldn't. The names are all read before any recording's files are opened: the
/// folder isn't read again between those, and a folder read that fails ends the listing, so it
/// says so rather than leaving the rest out unnoticed.
fn scan() -> (Vec<RecordingId>, Option<String>) {
    let mut ids = Vec::new();
    let entries = match fs::read_dir(ROOT) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (ids, None),
        Err(e) => {
            log::warn!("reading {ROOT}: {e}");
            return (ids, Some(format!("the recordings folder can't be read: {e}")));
        }
    };
    let mut seen = 0;
    for entry in entries {
        seen += 1;
        match entry {
            Ok(entry) => {
                if let Some(id) = entry.file_name().to_str().and_then(RecordingId::parse) {
                    ids.push(id);
                }
            }
            Err(e) => {
                log::warn!("reading {ROOT}: stopped after {seen} entries: {e}");
                let error = format!("the recordings folder could be read only in part ({} recordings): {e}", ids.len());
                return (ids, Some(error));
            }
        }
    }
    (ids, None)
}

/// The recordings' ids, newest first ([`newest_first`]), and why the folder couldn't be read to
/// its end, if it couldn't: names only, nothing opened.
pub(crate) fn sorted_ids() -> (Vec<RecordingId>, Option<String>) {
    let (mut ids, error) = scan();
    ids.sort_by(newest_first);
    (ids, error)
}

/// Whether a recording has notes or a transcript (a note taking session, or a recording the
/// note taker worked on).
pub(crate) fn has_notes(id: &RecordingId) -> bool {
    [RecordingFile::NotesData, RecordingFile::Notes, RecordingFile::Transcript].iter().any(|f| path(id, *f).exists())
}

/// The most the web page gets in one page.
pub const LIST_MAX: usize = 50;

/// A page of the recordings on the card, newest first, with file sizes; the card's space; and
/// `older`, where the next page starts. With `notes_only`, the ones with notes or a transcript
/// that aren't running (what can be asked about). Only the page's recordings are opened.
pub fn list(from: &PageFrom, limit: usize, notes_only: bool) -> Result<Value> {
    let space = sdcard::space();
    let active = active_id();
    let (ids, mut error) = sorted_ids();
    let paged = page(&ids, from, limit.min(LIST_MAX), |id| {
        !notes_only || (active.as_deref() != Some(id.as_str()) && has_notes(id))
    });
    // The first file that couldn't be read, beside any folder error: the page goes on without it.
    let mut unread = None;
    let mut recordings = Vec::with_capacity(paged.indices.len());
    for id in paged.indices.iter().map(|&i| &ids[i]) {
        let meta = match fs::read(dir(id).join("meta.json")) {
            Ok(bytes) => serde_json::from_slice::<RecordingMeta>(&bytes).ok(),
            Err(e) => {
                unread.get_or_insert_with(|| format!("{}/meta.json: {e}", id.as_str()));
                None
            }
        };
        let mut files = serde_json::Map::new();
        for file in RecordingFile::ALL {
            match fs::metadata(path(id, file)) {
                Ok(m) => {
                    files.insert(file.name().into(), m.len().into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    unread.get_or_insert_with(|| format!("{}/{}: {e}", id.as_str(), file.name()));
                }
            }
        }
        recordings.push(json!({
            "id": id.as_str(),
            "meta": meta,
            "files": files,
            "active": active.as_deref() == Some(id.as_str()),
        }));
    }
    if let Some(unread) = unread {
        log::warn!("listing recordings: {unread}");
        let unread = format!("some files couldn't be read (first {unread})");
        error = Some(match error {
            Some(e) => format!("{e}; {unread}"),
            None => unread,
        });
    }
    Ok(json!({
        "card": sdcard::mounted(),
        "total_bytes": space.map(|s| s.0),
        "free_bytes": space.map(|s| s.1),
        "recordings": recordings,
        "older": paged.older.as_ref().map(RecordingId::as_str),
        "error": error,
    }))
}

/// Deletes a recording that isn't running.
pub fn delete(id: &RecordingId) -> Result<()> {
    if active_id().as_deref() == Some(id.as_str()) {
        bail!("it is still running; stop it first");
    }
    let dir = dir(id);
    if !dir.exists() {
        bail!("no such recording");
    }
    for entry in fs::read_dir(&dir)?.flatten() {
        fs::remove_file(entry.path()).with_context(|| format!("removing {}", entry.path().display()))?;
    }
    fs::remove_dir(&dir).context("removing the folder")?;
    log::info!("recording {} deleted", id.as_str());
    Ok(())
}
