//! Spoken requests buffered on the memory card, so one can be as long as [`MAX_MS`] (a
//! monologue) without needing a block of memory its size.
//!
//! The speech thread hands an utterance's samples to a [`SpoolSink`], which copies them into one
//! of a few one-second blocks and never waits (as `crate::capture::tap` does): if
//! the card falls behind and no block is free, the samples are counted as lost. The `spool`
//! thread writes the blocks to [`PATH`] and cuts the utterance into pieces at pauses
//! (`voice_core::audio::PieceCutter`): each piece goes to the agent as soon as the card has it,
//! to be transcribed while the speaker goes on, and the end of the utterance follows as
//! `Heard::Spooled`. The agent clears the file once it has the transcript.
//!
//! When the speaker pauses, the writer also hands the agent everything since the last piece
//! (`Request::SpeechPause`), to be transcribed on the chance that it was the end.
//!
//! Without a card, or once writing to it has failed, [`SpoolSink::begin`] gives `None` and the
//! speech thread collects the utterance in memory instead.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use esp_idf_svc::hal::cpu::Core;
use voice_core::audio::{Piece, PieceCutter, Sink};
use voice_core::capture::wav_header;

use crate::agent::{self, Heard, Request};
use crate::board::sdcard;
use crate::capture::{BLOCK_SAMPLES, Block, FrameFlags, RATE, write_samples};
use crate::task::{Stack, spawn};

/// The utterance being heard (or the last one, until the agent clears it).
pub const PATH: &str = "/sdcard/w7c/utterance.wav";
/// The longest utterance: then it ends, and is answered.
pub const MAX_MS: u32 = 10 * 60 * 1000;
/// Blocks in flight: the card may stall this many seconds before samples are lost. Their memory
/// (about 34 KB each) is taken when an utterance first needs them and given back when the
/// conversation closes ([`release`]).
const POOL: usize = 4;

enum Msg {
    /// A new utterance: start the file again.
    Begin(u32),
    Block(u32, Block),
    /// The speaker paused: offer the agent what there is so far.
    Pause(u32, Pause),
    /// The utterance is over: `lost` samples never reached a block.
    End { generation: u32, keep: bool, lost: usize },
    /// Forget this utterance (discarded, or transcribed): empty the file, unless a newer one is
    /// being written.
    Clear(u32),
}

struct Channels {
    writer: SyncSender<Msg>,
    /// Only the speech thread takes blocks; the lock is never contended.
    free: Mutex<Receiver<Block>>,
}

static CHANNELS: OnceLock<Channels> = OnceLock::new();
/// The file is open and writing to it hasn't failed.
static READY: AtomicBool = AtomicBool::new(false);
/// The last utterance's number (written only by the speech thread).
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Longer than this since the last piece, a pause isn't worth another upload of all of it.
const EARLY_MAX_MS: u32 = 12_000;

/// The pause that lasts now, or 0: the speaker isn't pausing.
static PAUSE: AtomicU32 = AtomicU32::new(0);

/// A pause in an utterance, by number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pause(u32);

impl Pause {
    /// The speaker hasn't gone on since (the end of the utterance is no going on).
    pub fn lasts(self) -> bool {
        PAUSE.load(Ordering::Acquire) == self.0
    }
}

/// The speaker went on, or the utterance was dropped.
pub fn pause_over() -> bool {
    PAUSE.load(Ordering::Acquire) == 0
}

/// Starts the `spool` thread, if there is a card.
pub fn init() -> Result<()> {
    if !sdcard::mounted() {
        log::info!("spool: no memory card; requests are heard in memory (at most 30 s)");
        return Ok(());
    }
    // Room for every block, and the control messages around them.
    let (writer, rx) = mpsc::sync_channel(POOL + 4);
    let (free_tx, free_rx) = mpsc::sync_channel(POOL);
    CHANNELS.set(Channels { writer, free: Mutex::new(free_rx) }).ok();
    spawn(c"spool", Core::Core1, 3, Stack::Psram(8 * 1024), move || run(&rx, &free_tx))?;
    Ok(())
}

/// Whether utterances go to the card.
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed) && sdcard::mounted()
}

/// Gives back the memory of the blocks waiting in the pool (called when a conversation closes;
/// the next utterance takes it again). Only the speech thread takes blocks, so it calls this.
pub fn release() {
    let Some(channels) = CHANNELS.get() else { return };
    let Ok(free) = channels.free.lock() else { return };
    let mut released = 0;
    while let Ok(mut block) = free.try_recv() {
        block.samples = Vec::new();
        block.frames = Vec::new();
        // Back by way of the writer, which owns the pool's sending side.
        if channels.writer.try_send(Msg::Block(u32::MAX, block)).is_ok() {
            released += 1;
        }
    }
    if released > 0 {
        log::info!("spool: gave back {released} blocks' memory");
    }
}

/// Empties the file of utterance `generation`: the agent has its transcript (or gave up on it).
pub fn clear(generation: u32) {
    if let Some(channels) = CHANNELS.get() {
        channels.writer.send(Msg::Clear(generation)).ok();
    }
}

/// An utterance on its way to the card (see the module docs).
pub struct SpoolSink {
    generation: u32,
    current: Option<Block>,
    /// Samples that found no free block.
    lost: usize,
    /// The speaker has paused ([`Self::pause`]) and not gone on since.
    pausing: bool,
    finished: bool,
}

impl SpoolSink {
    /// Starts a new utterance; `None` when there's no card to put it on.
    pub fn begin() -> Option<SpoolSink> {
        let channels = CHANNELS.get().filter(|_| ready())?;
        let generation = GENERATION.load(Ordering::Relaxed).wrapping_add(1);
        GENERATION.store(generation, Ordering::Relaxed);
        channels.writer.try_send(Msg::Begin(generation)).ok()?;
        Some(SpoolSink { generation, current: None, lost: 0, pausing: false, finished: false })
    }

    /// The speaker paused: what's been said goes on the card now, and to the agent.
    pub fn pause(&mut self) {
        /// The last pause's number; only the speech thread counts.
        static LAST: AtomicU32 = AtomicU32::new(0);
        let Some(channels) = CHANNELS.get() else { return };
        if let Some(block) = self.current.take().filter(|b| !b.samples.is_empty())
            && let Err(e) = channels.writer.try_send(Msg::Block(self.generation, block))
        {
            self.lost += lost_samples(&e);
            return;
        }
        let number = LAST.load(Ordering::Relaxed).wrapping_add(1).max(1);
        LAST.store(number, Ordering::Relaxed);
        PAUSE.store(number, Ordering::Release);
        self.pausing = true;
        // Without room for it, the utterance is transcribed at its end as usual.
        channels.writer.try_send(Msg::Pause(self.generation, Pause(number))).ok();
    }

    /// The utterance is over: `keep` it (it goes to the agent once written) or not.
    pub fn finish(mut self, keep: bool) {
        self.finished = true;
        let Some(channels) = CHANNELS.get() else { return };
        if let Some(block) = self.current.take().filter(|b| !b.samples.is_empty()) {
            if let Err(e) = channels.writer.try_send(Msg::Block(self.generation, block)) {
                self.lost += lost_samples(&e);
            }
        }
        let end = Msg::End { generation: self.generation, keep, lost: self.lost };
        if channels.writer.try_send(end).is_err() {
            // Every slot is a block being written, so this is a moment's wait at most.
            log::warn!("spool: the writer is behind; waiting to end the utterance");
            channels.writer.send(Msg::End { generation: self.generation, keep, lost: self.lost }).ok();
        }
    }
}

impl Sink for SpoolSink {
    fn take(&mut self, samples: &[i16], speech: bool) -> bool {
        if !READY.load(Ordering::Relaxed) {
            // Writing failed: end the utterance with what the card has.
            return false;
        }
        if speech && self.pausing {
            self.pausing = false;
            PAUSE.store(0, Ordering::Release);
        }
        if samples.is_empty() {
            return true;
        }
        let Some(channels) = CHANNELS.get() else { return false };
        if self.current.is_none() {
            self.current = channels.free.lock().ok().and_then(|free| free.try_recv().ok());
            // A block given back while idle gets its memory again; without it, the samples are
            // lost and the empty block goes back to the pool by way of the writer.
            if let Some(block) = self.current.as_mut()
                && block.samples.capacity() < BLOCK_SAMPLES
                && (block.samples.try_reserve_exact(BLOCK_SAMPLES + 1024).is_err() || block.frames.try_reserve_exact(64).is_err())
                && let Some(empty) = self.current.take()
            {
                channels.writer.try_send(Msg::Block(self.generation, empty)).ok();
            }
        }
        let Some(block) = self.current.as_mut() else {
            self.lost += samples.len();
            return true;
        };
        block.samples.extend_from_slice(samples);
        block.frames.push(FrameFlags { len: samples.len() as u16, speech, excluded: false });
        if block.samples.len() >= BLOCK_SAMPLES
            && let Some(full) = self.current.take()
            && let Err(e) = channels.writer.try_send(Msg::Block(self.generation, full))
        {
            self.lost += lost_samples(&e);
        }
        true
    }
}

impl Drop for SpoolSink {
    fn drop(&mut self) {
        if !self.finished {
            // Listening stopped mid-utterance: nothing to hear.
            PAUSE.store(0, Ordering::Release);
            if let Some(channels) = CHANNELS.get() {
                channels.writer.try_send(Msg::Clear(self.generation)).ok();
            }
        }
    }
}

/// The samples in a block that couldn't be sent (the block itself is gone with them).
fn lost_samples(e: &mpsc::TrySendError<Msg>) -> usize {
    match e {
        mpsc::TrySendError::Full(Msg::Block(_, block)) | mpsc::TrySendError::Disconnected(Msg::Block(_, block)) => {
            block.samples.len()
        }
        _ => 0,
    }
}

/// The utterance being written.
struct Utterance {
    generation: u32,
    cutter: PieceCutter,
    /// Samples received.
    samples: u64,
    /// Samples on the card (fewer than `samples` once writing failed).
    written: u64,
    /// The loudest sample, and the loudest since the VAD last heard speech.
    peak: u16,
    hush_peak: u16,
}

impl Utterance {
    /// Where the last speech ended, going by the VAD unless what followed was louder than 18 dB
    /// below the voice: soft last words it missed must not be left out of the transcript.
    fn speech_end(&self) -> u64 {
        if u32::from(self.hush_peak) * 8 > u32::from(self.peak) { self.samples } else { self.cutter.speech_end() }
    }
}

fn run(messages: &Receiver<Msg>, free: &SyncSender<Block>) {
    crate::alloc::prefer_psram();
    // Without memory until an utterance needs it (`SpoolSink::take`).
    for _ in 0..POOL {
        free.send(Block { samples: Vec::new(), frames: Vec::new() }).ok();
    }
    let mut file = match open() {
        Ok(file) => file,
        Err(e) => {
            log::warn!("spool: {e:#}; requests are heard in memory (at most 30 s)");
            return;
        }
    };
    READY.store(true, Ordering::Relaxed);
    let mut current: Option<Utterance> = None;
    for message in messages {
        match message {
            Msg::Begin(generation) => {
                if let Err(e) = restart(&mut file) {
                    fail(&e);
                }
                current = Some(Utterance { generation, cutter: PieceCutter::new(RATE), samples: 0, written: 0, peak: 0, hush_peak: 0 });
            }
            Msg::Block(generation, mut block) => {
                if let Some(u) = current.as_mut().filter(|u| u.generation == generation) {
                    write(&mut file, u, &block);
                }
                block.samples.clear();
                block.frames.clear();
                free.try_send(block).ok();
            }
            Msg::Pause(generation, pause) => {
                let Some(u) = current.as_ref().filter(|u| u.generation == generation) else { continue };
                let Some(piece) = u.cutter.so_far().and_then(|p| within(p, u.written)) else { continue };
                if u.written < u.samples || ms(piece.len as u64) > EARLY_MAX_MS || !pause.lasts() {
                    continue;
                }
                // Another handle reads it: the card must have it, and the file's length.
                match file.sync_data() {
                    Ok(()) => agent::send(Request::SpeechPause { generation, pause, piece }),
                    Err(e) => log::warn!("spool: syncing: {e}"),
                }
            }
            Msg::End { generation, keep, lost } => {
                let Some(mut u) = current.take().filter(|u| u.generation == generation) else { continue };
                if !keep {
                    truncate(&mut file);
                    continue;
                }
                let bytes = (u.written * 2).min(u64::from(u32::MAX - 36)) as u32;
                let patched = file
                    .seek(SeekFrom::Start(0))
                    .and_then(|_| file.write_all(&wav_header(RATE, bytes)))
                    .and_then(|_| file.seek(SeekFrom::End(0)))
                    .and_then(|_| file.sync_data());
                if let Err(e) = patched {
                    fail(&anyhow::Error::from(e).context("finishing the file"));
                }
                let speech_end = u.speech_end();
                let last = u.cutter.finish().and_then(|p| within(p, u.written));
                let heard_ms = ms(u.samples + lost as u64);
                let lost = lost as u64 + (u.samples - u.written);
                let heard = Heard::Spooled {
                    generation,
                    last,
                    speech_end,
                    ms: heard_ms,
                    lost_ms: ms(lost),
                    ok: u.written == u.samples,
                };
                log::info!("spool: {} ms on the card ({} ms lost)", ms(u.written), ms(lost));
                agent::send(Request::Utterance(heard));
            }
            Msg::Clear(generation) => {
                if current.as_ref().is_some_and(|u| u.generation != generation) {
                    continue;
                }
                current = None;
                truncate(&mut file);
            }
        }
    }
}

/// Writes a block of the utterance and hands the agent each piece the card now has.
fn write(file: &mut File, u: &mut Utterance, block: &Block) {
    // Once writing has failed (here or starting the file), nothing more of it goes on the card.
    let failed = u.written < u.samples || !READY.load(Ordering::Relaxed);
    if !failed {
        match write_samples(file, &block.samples) {
            Ok(()) => u.written += block.samples.len() as u64,
            Err(e) => fail(&anyhow::Error::from(e).context("writing")),
        }
    }
    u.samples += block.samples.len() as u64;
    let mut synced = false;
    let mut rest = block.samples.as_slice();
    for frame in &block.frames {
        let (samples, after) = rest.split_at(usize::from(frame.len).min(rest.len()));
        rest = after;
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        u.peak = u.peak.max(peak);
        u.hush_peak = if frame.speech { 0 } else { u.hush_peak.max(peak) };
        let Some(piece) = u.cutter.push(usize::from(frame.len), frame.speech) else { continue };
        let Some(piece) = within(piece, u.written) else { continue };
        if !synced {
            synced = true;
            // Another handle reads the piece: the card must have it, and the file's length.
            if let Err(e) = file.sync_data() {
                log::warn!("spool: syncing: {e}");
            }
        }
        agent::send(Request::SpeechPiece { generation: u.generation, piece });
    }
}

/// The part of `piece` the card has.
fn within(piece: Piece, written: u64) -> Option<Piece> {
    let end = (piece.start + piece.len as u64).min(written);
    (end > piece.start).then(|| Piece { start: piece.start, len: (end - piece.start) as usize })
}

fn open() -> Result<File> {
    let path = std::path::Path::new(PATH);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut file =
        OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path).with_context(|| format!("opening {PATH}"))?;
    file.write_all(&wav_header(RATE, 0)).context("writing the header")?;
    Ok(file)
}

/// Starts the file again for a new utterance.
fn restart(file: &mut File) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&wav_header(RATE, 0))?;
    Ok(())
}

/// Empties the file (nothing said stays on the card).
fn truncate(file: &mut File) {
    let emptied = file.set_len(0).and_then(|_| file.seek(SeekFrom::Start(0))).and_then(|_| file.sync_data());
    if let Err(e) = emptied {
        log::warn!("spool: emptying {PATH}: {e}");
    }
}

/// Writing failed: this utterance keeps what the card has, and later ones are heard in memory.
fn fail(e: &anyhow::Error) {
    log::error!("spool: {e:#}; requests are heard in memory from now on");
    READY.store(false, Ordering::Relaxed);
}

fn ms(samples: u64) -> u32 {
    (samples * 1000 / u64::from(RATE)) as u32
}
