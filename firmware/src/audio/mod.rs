//! Audio: capture → resample → AFE (AEC, VAD, WakeNet) → endpointing, and playback.
//!
//! The agent drives capture through [`set_capture`]: while a conversation listens, the speech
//! thread finds utterances and hands them to the agent (through the memory card, `spool`); while
//! the agent works it ignores the microphone (half duplex), except for the wake word, which
//! always reaches the agent.

mod afe;
mod player;
mod resample;
mod speech;
pub mod spool;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use voice_core::settings::Percent;

use crate::board::codec::{Codec, SAMPLE_RATE, rx_overflows};
use crate::task::{Stack, spawn, stack_left};
use afe::Afe;
pub use player::Player;
use resample::Resampler3to2;

/// Digital gain on the mic channel: the ES7210 PGA is at its maximum and speech at arm's length
/// still peaks low for WakeNet (×3 measured on this board in phase 2; ×6 clipped).
const MIC_GAIN: i32 = 3;

/// Codec read size: 20 ms.
const READ_FRAMES: usize = SAMPLE_RATE as usize / 50;

/// What happens to microphone audio after the AFE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Capture {
    /// No conversation: only the wake word is detected.
    Off = 0,
    /// A conversation is listening for the next utterance.
    Listening = 1,
    /// The agent is transcribing, thinking or speaking.
    Busy = 2,
    /// The microphone button is held: everything heard is the question, pauses and all, until
    /// it's let go ([`send_held`]).
    Held = 3,
}

static CAPTURE: AtomicU8 = AtomicU8::new(Capture::Off as u8);

pub fn set_capture(capture: Capture) {
    CAPTURE.store(capture as u8, Ordering::Release);
}

pub fn capture_mode() -> Capture {
    match CAPTURE.load(Ordering::Acquire) {
        1 => Capture::Listening,
        2 => Capture::Busy,
        3 => Capture::Held,
        _ => Capture::Off,
    }
}

/// The microphone button was let go: what was said while it was held goes to the agent. This is
/// the one change of capture mode that keeps the utterance in progress (Held to Busy: the speech
/// thread ends and sends it); any other change drops it.
pub fn send_held() {
    SENT_HELD.store(true, Ordering::Release);
    set_capture(Capture::Busy);
}

/// [`send_held`] was called since the last time this was: the speech thread owes the agent an
/// answer (an utterance, or that nothing was said), even if it never saw the hold itself, because
/// the button was pressed and let go between two of its frames.
static SENT_HELD: AtomicBool = AtomicBool::new(false);

pub(crate) fn take_sent_held() -> bool {
    SENT_HELD.swap(false, Ordering::AcqRel)
}

/// AFE stages forced by the scroll benchmark (bit 0: VAD, bit 1: AEC); `NOT_FORCED` lets the
/// capture mode decide (both on during a conversation, off otherwise: together they cost about a
/// third of the UI's heavy-scroll frame rate).
static FORCED_STAGES: AtomicU8 = AtomicU8::new(NOT_FORCED);
const NOT_FORCED: u8 = 0xff;
pub const STAGE_VAD: u8 = 1;
pub const STAGE_AEC: u8 = 2;

/// Forces the optional AFE stages (WakeNet always runs). Used by the scroll benchmark.
#[allow(dead_code)]
pub fn set_stages(stages: u8) {
    FORCED_STAGES.store(stages, Ordering::Relaxed);
}

/// The AFE's input ring as the speech thread last saw it, and its fullest since the last read:
/// thousandths free (`--features perf`).
#[cfg(feature = "perf")]
pub static RING_FREE: [AtomicU32; 2] = [AtomicU32::new(1000), AtomicU32::new(1000)];

/// Lets the capture mode decide the stages again.
#[cfg(feature = "perf")]
pub fn release_stages() {
    FORCED_STAGES.store(NOT_FORCED, Ordering::Relaxed);
}

/// What our own always-on audio code costs, per second of audio (`--features perf`).
#[cfg(feature = "perf")]
pub fn microbench() {
    let input: Vec<i16> = (0..READ_FRAMES).map(|i| (i as i16).wrapping_mul(331)).collect();
    let time = |name: &str, f: &mut dyn FnMut()| {
        let started = Instant::now();
        // 50 reads are a second of audio.
        (0..50).for_each(|_| f());
        log::info!("perf: {name}: {:.1} ms per second of audio", started.elapsed().as_secs_f32() * 1000.0);
    };
    let (mut resampler, mut out) = (Resampler3to2::new(), Vec::new());
    time("resampling one channel", &mut || {
        out.clear();
        resampler.process(&input, &mut out);
    });
    let mut levels = Levels::default();
    time("levels", &mut || levels.add(&input, &input, 0));
}

/// Peak mic level since the speech thread last read it (0..=i16::MAX).
static MIC_PEAK: AtomicU32 = AtomicU32::new(0);

/// Audio health for the web page's Status tab, readable without restarting the device: the last
/// minute's levels, wake words, and whether the speech thread keeps fetching from the AFE.
static LAST_MINUTE: std::sync::Mutex<Option<(i16, u32, u32, u32)>> = std::sync::Mutex::new(None);
static WAKE_WORDS: AtomicU32 = AtomicU32::new(0);
static LAST_WAKE_MS: AtomicU32 = AtomicU32::new(0);
static LAST_FETCH_MS: AtomicU32 = AtomicU32::new(0);
/// The AFE stages running (bit 0: VAD, bit 1: AEC).
static STAGES_ON: AtomicU8 = AtomicU8::new(0);
/// The speech thread is this late fetching from the AFE: something is wrong.
const FETCH_STALL_MS: u32 = 2000;

fn now_ms() -> u32 {
    // SAFETY: plain timer query.
    (unsafe { esp_idf_svc::sys::esp_timer_get_time() } / 1000) as u32
}

/// The speech thread fetched a frame.
fn fetched() {
    LAST_FETCH_MS.store(now_ms(), Ordering::Relaxed);
}

/// The speech thread heard the wake word.
fn heard_wake_word() {
    WAKE_WORDS.fetch_add(1, Ordering::Relaxed);
    LAST_WAKE_MS.store(now_ms(), Ordering::Relaxed);
}

/// The audio pipeline's state, for the web page.
pub fn health() -> serde_json::Value {
    let now = now_ms();
    let last = *LAST_MINUTE.lock().expect("levels lock");
    let wake = LAST_WAKE_MS.load(Ordering::Relaxed);
    let stages = STAGES_ON.load(Ordering::Relaxed);
    serde_json::json!({
        "last_minute": last.map(|(peak, rms, floor, overflows)| serde_json::json!({
            "mic_peak": peak, "mic_rms": rms, "noise_floor": floor, "overflows": overflows,
        })),
        "ms_since_afe_fetch": now.saturating_sub(LAST_FETCH_MS.load(Ordering::Relaxed)),
        "wake_words": WAKE_WORDS.load(Ordering::Relaxed),
        "s_since_wake_word": (wake != 0).then(|| now.saturating_sub(wake) / 1000),
        "vad": stages & STAGE_VAD != 0,
        "aec": stages & STAGE_AEC != 0,
        "capture": format!("{:?}", capture_mode()),
    })
}

// The Xtensa backend fails ("Undefined temporary symbol") on some atomic read-modify-write
// operations (`swap`, `fetch_max`), so these use compare-exchange, which it handles.

/// Raises `MIC_PEAK` to at least `peak`.
fn raise_peak(peak: u32) {
    let mut current = MIC_PEAK.load(Ordering::Relaxed);
    while peak > current {
        match MIC_PEAK.compare_exchange_weak(current, peak, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

/// Reads and clears the mic peak, 0..=1.
fn take_mic_level() -> f32 {
    let peak = MIC_PEAK.load(Ordering::Relaxed);
    MIC_PEAK.store(0, Ordering::Relaxed);
    peak as f32 / f32::from(i16::MAX)
}

/// Controls for the running audio threads.
#[derive(Clone)]
pub struct Audio {
    codec: Arc<Codec>,
    player: Player,
}

impl Audio {
    pub fn set_volume(&self, volume: Percent) {
        if let Err(e) = self.codec.set_volume(volume.get()) {
            log::warn!("setting the volume: {e:#}");
        }
    }

    pub fn player(&self) -> &Player {
        &self.player
    }
}

/// Starts capture, speech processing and playback. Plays a short sweep once as a speaker test.
pub fn start(codec: Codec) -> Result<Audio> {
    let codec = Arc::new(codec);
    let afe = Arc::new(Afe::new()?);
    crate::internal_ram("AFE");
    let player = player::start(codec.clone())?;
    let (c, a) = (codec.clone(), afe.clone());
    spawn(c"capture", Core::Core0, 8, Stack::Internal(6 * 1024), move || capture(&c, &a))?;
    if let Err(e) = spool::init() {
        log::warn!("spool: {e:#}; requests are heard in memory (at most 30 s)");
    }
    let a = afe.clone();
    spawn(c"speech", Core::Core0, 7, Stack::Internal(6 * 1024), move || speech::run(&a))?;
    // The measuring build is flashed when nobody may be expecting a sound.
    if !cfg!(feature = "perf") {
        player.play(clips::sweep(400.0, 1200.0, Duration::from_millis(300)));
    }
    Ok(Audio { codec, player })
}

fn capture(codec: &Codec, afe: &Afe) {
    let mut raw = vec![0i16; READ_FRAMES * 2];
    let (mut mic_in, mut ref_in) = (Vec::with_capacity(READ_FRAMES), Vec::with_capacity(READ_FRAMES));
    let (mut mic_rs, mut ref_rs) = (Resampler3to2::new(), Resampler3to2::new());
    let (mut mic_16k, mut ref_16k) = (Vec::new(), Vec::new());
    let mut feed = Vec::with_capacity(afe.feed_samples() * 2);
    let mut levels = Levels::default();
    let mut failures = 0u32;
    let mut stall_logged = false;
    // Overflows before this point are from init, when nothing was reading yet.
    let overflows_at_start = rx_overflows();

    loop {
        if let Err(e) = codec.read(&mut raw) {
            failures += 1;
            if failures <= 3 || failures % 100 == 0 {
                log::warn!("mic read failed ({failures}x): {e:#}");
            }
            continue;
        }
        mic_in.clear();
        ref_in.clear();
        for frame in raw.chunks_exact(2) {
            let boosted = (i32::from(frame[0]) * MIC_GAIN).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            mic_in.push(boosted);
            ref_in.push(frame[1]);
        }
        levels.add(&mic_in, &ref_in, rx_overflows() - overflows_at_start);
        let since_fetch = now_ms().saturating_sub(LAST_FETCH_MS.load(Ordering::Relaxed));
        if since_fetch > FETCH_STALL_MS && LAST_FETCH_MS.load(Ordering::Relaxed) != 0 && !stall_logged {
            log::error!("the speech thread hasn't fetched audio for {since_fetch} ms: wake words can't be heard");
            stall_logged = true;
        } else if since_fetch <= FETCH_STALL_MS {
            stall_logged = false;
        }
        let peak = mic_in.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        raise_peak(u32::from(peak));
        mic_rs.process(&mic_in, &mut mic_16k);
        ref_rs.process(&ref_in, &mut ref_16k);

        let n = mic_16k.len().min(ref_16k.len());
        for i in 0..n {
            feed.push(mic_16k[i]);
            feed.push(ref_16k[i]);
            if feed.len() == afe.feed_samples() * 2 {
                afe.feed(&feed);
                feed.clear();
            }
        }
        mic_16k.drain(..n);
        ref_16k.drain(..n);
    }
}

/// Mic and reference peak/RMS, logged every minute, with the mic's noise floor: the quietest
/// second's RMS, which talking doesn't raise (electrical noise does; it masks the wake word).
#[derive(Default)]
struct Levels {
    started: Option<Instant>,
    mic_peak: i16,
    ref_peak: i16,
    mic_sq: f64,
    count: usize,
    second_sq: f64,
    second_count: usize,
    floor: Option<f64>,
}

impl Levels {
    fn add(&mut self, mic: &[i16], reference: &[i16], overflows: u32) {
        let started = *self.started.get_or_insert_with(Instant::now);
        // In integers: this runs all the time, and the chip has no hardware for f64.
        let mut sq = 0i64;
        for (&m, &r) in mic.iter().zip(reference) {
            self.mic_peak = self.mic_peak.max(m.saturating_abs());
            self.ref_peak = self.ref_peak.max(r.saturating_abs());
            sq += i64::from(i32::from(m) * i32::from(m));
        }
        self.mic_sq += sq as f64;
        self.second_sq += sq as f64;
        self.count += mic.len();
        self.second_count += mic.len();
        if self.second_count >= SAMPLE_RATE as usize {
            let rms = (self.second_sq / self.second_count as f64).sqrt();
            self.floor = Some(self.floor.map_or(rms, |f| f.min(rms)));
            self.second_sq = 0.0;
            self.second_count = 0;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            let rms = (self.mic_sq / self.count.max(1) as f64).sqrt();
            *LAST_MINUTE.lock().expect("levels lock") =
                Some((self.mic_peak, rms as u32, self.floor.unwrap_or(0.0) as u32, overflows));
            log::info!(
                "levels: mic peak {} rms {:.0} floor {:.0}, reference peak {} | mic overflows {} | capture stack left {} B",
                self.mic_peak,
                rms,
                self.floor.unwrap_or(0.0),
                self.ref_peak,
                overflows,
                stack_left()
            );
            *self = Self::default();
        }
    }
}

pub mod clips {
    //! Short tones, as mono 24 kHz samples.

    use std::time::Duration;

    use crate::board::codec::SAMPLE_RATE;

    /// A sine sweep with short fades, as mono 24 kHz samples.
    pub fn sweep(from_hz: f32, to_hz: f32, length: Duration) -> Vec<i16> {
        let n = (length.as_secs_f32() * SAMPLE_RATE as f32) as usize;
        let fade = SAMPLE_RATE as usize / 100;
        let mut phase = 0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / n as f32;
                phase += 2.0 * std::f32::consts::PI * (from_hz + (to_hz - from_hz) * t) / SAMPLE_RATE as f32;
                let envelope = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
                (phase.sin() * envelope * 8000.0) as i16
            })
            .collect()
    }
    
    pub fn chime() -> Vec<i16> {
        let mut clip = sweep(880.0, 880.0, Duration::from_millis(120));
        clip.extend(sweep(1320.0, 1320.0, Duration::from_millis(160)));
        clip
    }

    /// A live program wants attention: two falling tones (the chime, which means "listening",
    /// rises).
    pub fn notice() -> Vec<i16> {
        let mut clip = sweep(1175.0, 1175.0, Duration::from_millis(110));
        clip.extend(sweep(880.0, 880.0, Duration::from_millis(180)));
        clip
    }

    /// A timer going off: three rising double tones.
    pub fn alarm() -> Vec<i16> {
        let mut clip = Vec::new();
        for _ in 0..3 {
            clip.extend(chime());
            clip.extend(std::iter::repeat_n(0, SAMPLE_RATE as usize / 4));
        }
        clip
    }
}
