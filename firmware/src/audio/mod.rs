//! Audio: capture → resample → AFE (AEC, VAD, WakeNet), and a playback thread. A wake word (or
//! the microphone button) opens a listening window, shown on the conversation line; the agent
//! that consumes the speech arrives in M2.

mod afe;
mod resample;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;

use voice_core::settings::Percent;
use w7c_ui::{AssistantState, UiEvent, UiHandle};

use crate::task::{Stack, spawn, stack_left};

use crate::board::codec::{Codec, SAMPLE_RATE, rx_overflows};
use afe::Afe;
use resample::Resampler3to2;

/// Digital gain on the mic channel: the ES7210 PGA is at its maximum and speech at arm's length
/// still peaks low for WakeNet (×3 measured on this board in phase 2; ×6 clipped).
const MIC_GAIN: i32 = 3;
/// Which optional AFE stages run (bit 0: VAD, bit 1: AEC); applied by the speech thread. VAD and
/// AEC only run while listening after a wake word: together they cost about a third of the UI's
/// heavy-scroll frame rate (shared cache and PSRAM bus), WakeNet alone about a fifth.
static STAGES: AtomicU8 = AtomicU8::new(0);
pub const STAGE_VAD: u8 = 1;
pub const STAGE_AEC: u8 = 2;
/// How long listening lasts after the wake word or the last speech.
const LISTEN_FOR: Duration = Duration::from_secs(10);

/// Selects the optional AFE stages (WakeNet always runs). Used by the scroll benchmark.
#[allow(dead_code)]
pub fn set_stages(stages: u8) {
    STAGES.store(stages, Ordering::Relaxed);
}

/// Codec read size: 20 ms.
const READ_FRAMES: usize = SAMPLE_RATE as usize / 50;

/// How often the mic level goes to the UI while listening.
const LEVEL_EVERY: Duration = Duration::from_millis(100);

/// Requests from the UI thread to the speech thread.
static LISTEN_REQUESTED: AtomicBool = AtomicBool::new(false);
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Peak mic level since the speech thread last read it (0..=i16::MAX).
static MIC_PEAK: AtomicU32 = AtomicU32::new(0);

// The Xtensa backend fails ("Undefined temporary symbol") on some atomic read-modify-write
// operations (`swap`, `fetch_max`), so these use compare-exchange, which it handles.

/// Clears `flag`, returning whether it was set.
fn take(flag: &AtomicBool) -> bool {
    flag.compare_exchange(true, false, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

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

/// Controls for the running audio threads.
#[derive(Clone)]
pub struct Audio {
    codec: Arc<Codec>,
}

impl Audio {
    pub fn set_volume(&self, volume: Percent) {
        if let Err(e) = self.codec.set_volume(volume.get()) {
            log::warn!("setting the volume: {e:#}");
        }
    }

    /// Starts listening as if the wake word had been heard.
    pub fn listen(&self) {
        LISTEN_REQUESTED.store(true, Ordering::Relaxed);
    }

    /// Ends listening (and, from M2, speaking).
    pub fn stop(&self) {
        STOP_REQUESTED.store(true, Ordering::Relaxed);
    }
}

/// Starts capture, speech processing and playback. Plays a short sweep once as a speaker test.
pub fn start(codec: Codec, ui: UiHandle) -> Result<Audio> {
    let codec = Arc::new(codec);
    let afe = Arc::new(Afe::new()?);
    crate::internal_ram("AFE");
    let (play, clips) = mpsc::channel::<Vec<i16>>();

    let c = codec.clone();
    spawn(c"playback", Core::Core1, 6, Stack::Psram(6 * 1024), move || playback(&c, clips))?;
    let (c, a) = (codec.clone(), afe.clone());
    spawn(c"capture", Core::Core0, 8, Stack::Internal(6 * 1024), move || capture(&c, &a))?;
    let a = afe.clone();
    let p = play.clone();
    spawn(c"speech", Core::Core0, 7, Stack::Internal(6 * 1024), move || speech(&a, &p, ui))?;

    play.send(sweep(400.0, 1200.0, Duration::from_millis(300))).ok();
    Ok(Audio { codec })
}

fn capture(codec: &Codec, afe: &Afe) {
    let mut raw = vec![0i16; READ_FRAMES * 2];
    let (mut mic_in, mut ref_in) = (Vec::with_capacity(READ_FRAMES), Vec::with_capacity(READ_FRAMES));
    let (mut mic_rs, mut ref_rs) = (Resampler3to2::new(), Resampler3to2::new());
    let (mut mic_16k, mut ref_16k) = (Vec::new(), Vec::new());
    let mut feed = Vec::with_capacity(afe.feed_samples() * 2);
    let mut levels = Levels::default();
    let mut failures = 0u32;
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

fn speech(afe: &Afe, play: &Sender<Vec<i16>>, ui: UiHandle) {
    let mut speaking = false;
    let mut since = Instant::now();
    let mut wakes = 0u32;
    let mut fetched = 0u32;
    // The AFE starts with every stage on; the first iteration applies STAGES.
    let mut stages = STAGE_VAD | STAGE_AEC;
    let mut listening_until: Option<Instant> = None;
    let mut ring_free_min = 1f32;
    let mut level_sent = Instant::now();
    loop {
        let wanted = STAGES.load(Ordering::Relaxed);
        if wanted != stages {
            afe.set_vad(wanted & STAGE_VAD != 0);
            afe.set_aec(wanted & STAGE_AEC != 0);
            log::info!("AFE stages: VAD {}, AEC {}", wanted & STAGE_VAD != 0, wanted & STAGE_AEC != 0);
            stages = wanted;
        }
        let Some(frame) = afe.fetch() else { continue };
        fetched += 1;
        ring_free_min = ring_free_min.min(frame.ring_free);
        if fetched == 1 || fetched % 600 == 0 {
            crate::internal_ram(&format!(
                "{fetched} AFE fetches (ring free min {:.0}%, speech stack left {} B)",
                ring_free_min * 100.0,
                stack_left()
            ));
            ring_free_min = 1.0;
        }
        let requested = take(&LISTEN_REQUESTED);
        if frame.wake_word || requested {
            wakes += 1;
            log::info!("{} #{wakes}: listening", if requested { "talk button" } else { "wake word" });
            play.send(chime()).ok();
            if listening_until.is_none() {
                ui.send(UiEvent::Assistant(AssistantState::Listening));
            }
            listening_until = Some(Instant::now() + LISTEN_FOR);
            STAGES.store(STAGE_VAD | STAGE_AEC, Ordering::Relaxed);
        }
        let stop = take(&STOP_REQUESTED);
        match listening_until {
            Some(_) if stop => listening_until = Some(Instant::now()),
            Some(_) if frame.speech => listening_until = Some(Instant::now() + LISTEN_FOR),
            _ => {}
        }
        match listening_until {
            Some(until) if Instant::now() >= until => {
                log::info!("listening ended");
                listening_until = None;
                STAGES.store(0, Ordering::Relaxed);
                ui.send(UiEvent::Assistant(AssistantState::Idle));
            }
            Some(_) if level_sent.elapsed() >= LEVEL_EVERY => {
                level_sent = Instant::now();
                let peak = MIC_PEAK.load(Ordering::Relaxed);
                MIC_PEAK.store(0, Ordering::Relaxed);
                ui.send(UiEvent::MicLevel(peak as f32 / f32::from(i16::MAX)));
            }
            _ => {}
        }
        if frame.speech != speaking {
            let held = since.elapsed();
            speaking = frame.speech;
            since = Instant::now();
            log::info!(
                "VAD: {} (after {} ms of {})",
                if speaking { "speech" } else { "silence" },
                held.as_millis(),
                if speaking { "silence" } else { "speech" }
            );
        }
        let _ = frame.audio;
    }
}

fn playback(codec: &Codec, clips: Receiver<Vec<i16>>) {
    let mut stereo = Vec::new();
    for clip in clips {
        for chunk in clip.chunks(READ_FRAMES) {
            stereo.clear();
            stereo.extend(chunk.iter().flat_map(|&s| [s, s]));
            if let Err(e) = codec.write(&stereo) {
                log::warn!("speaker write failed: {e:#}");
                break;
            }
        }
    }
}

/// Mic and reference peak/RMS, logged every 5 s.
#[derive(Default)]
struct Levels {
    started: Option<Instant>,
    mic_peak: i16,
    ref_peak: i16,
    mic_sq: f64,
    count: usize,
}

impl Levels {
    fn add(&mut self, mic: &[i16], reference: &[i16], overflows: u32) {
        let started = *self.started.get_or_insert_with(Instant::now);
        for (&m, &r) in mic.iter().zip(reference) {
            self.mic_peak = self.mic_peak.max(m.saturating_abs());
            self.ref_peak = self.ref_peak.max(r.saturating_abs());
            self.mic_sq += f64::from(m) * f64::from(m);
        }
        self.count += mic.len();
        if started.elapsed() >= Duration::from_secs(5) {
            let rms = (self.mic_sq / self.count.max(1) as f64).sqrt();
            log::info!(
                "levels: mic peak {} rms {:.0}, reference peak {} | mic overflows {} | capture stack left {} B",
                self.mic_peak,
                rms,
                self.ref_peak,
                overflows,
                stack_left()
            );
            *self = Self::default();
        }
    }
}

/// A sine sweep with short fades, as mono 24 kHz samples.
fn sweep(from_hz: f32, to_hz: f32, length: Duration) -> Vec<i16> {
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

fn chime() -> Vec<i16> {
    let mut clip = sweep(880.0, 880.0, Duration::from_millis(120));
    clip.extend(sweep(1320.0, 1320.0, Duration::from_millis(160)));
    clip
}
