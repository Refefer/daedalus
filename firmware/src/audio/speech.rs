//! The speech thread: fetches processed 16 kHz frames from the AFE, hands them to a running
//! recording (`crate::capture::tap`), reports wake words to the agent, and while a conversation
//! listens, finds utterances (`voice_core::audio::Endpointer`).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use voice_core::audio::{EndpointConfig, Endpoint, Endpointer};
use w7c_ui::{UiEvent, UiHandle};

use super::afe::Afe;
use super::{Capture, FORCED_STAGES, NOT_FORCED, STAGE_AEC, STAGE_VAD, STAGES_ON, capture_mode, heard_wake_word, set_capture, take_mic_level};
use crate::agent::{self, Request};
use crate::task::stack_left;

/// The AFE's output rate.
const RATE: u32 = 16_000;
/// How often the mic level goes to the UI while listening.
const LEVEL_EVERY: Duration = Duration::from_millis(100);

pub fn run(afe: &Afe) {
    let mut endpointer = Endpointer::new(EndpointConfig::default(), RATE);
    // The AFE starts with every stage on; the first frame applies the wanted ones.
    let mut stages = STAGE_VAD | STAGE_AEC;
    let mut last_mode = Capture::Off;
    let mut level_sent = Instant::now();
    let mut fetched = 0u32;
    let mut ring_free_min = 1f32;
    loop {
        let mode = capture_mode();
        let forced = FORCED_STAGES.load(Ordering::Relaxed);
        let wanted = if forced != NOT_FORCED {
            forced
        } else if mode == Capture::Off {
            // The note taker cuts its transcript at pauses.
            if crate::capture::wants_vad() { STAGE_VAD } else { 0 }
        } else {
            STAGE_VAD | STAGE_AEC
        };
        if wanted != stages {
            afe.set_vad(wanted & STAGE_VAD != 0);
            afe.set_aec(wanted & STAGE_AEC != 0);
            log::info!("AFE stages: VAD {}, AEC {}", wanted & STAGE_VAD != 0, wanted & STAGE_AEC != 0);
            stages = wanted;
            STAGES_ON.store(stages, Ordering::Relaxed);
        }
        if mode != last_mode {
            endpointer.reset();
            last_mode = mode;
        }

        let Some(frame) = afe.fetch() else { continue };
        super::fetched();
        fetched += 1;
        ring_free_min = ring_free_min.min(frame.ring_free);
        if fetched == 1 || fetched % 3000 == 0 {
            crate::internal_ram(&format!(
                "{fetched} AFE fetches (ring free min {:.0}%, speech stack left {} B)",
                ring_free_min * 100.0,
                stack_left()
            ));
            ring_free_min = 1.0;
        }
        crate::capture::tap(frame.audio, frame.speech && stages & STAGE_VAD != 0, mode != Capture::Off);
        if frame.wake_word {
            if crate::capture::ignores_wake_word() {
                log::info!("wake word ignored while recording (Settings → Recording)");
                continue;
            }
            log::info!("wake word");
            heard_wake_word();
            agent::send(Request::Wake);
            continue;
        }
        if mode != Capture::Listening {
            continue;
        }
        if level_sent.elapsed() >= LEVEL_EVERY {
            level_sent = Instant::now();
            UiHandle.send(UiEvent::MicLevel(take_mic_level()));
        }
        // VAD needs AEC and VAD running; until the stage change lands, treat audio as silence.
        let speech = frame.speech && stages & STAGE_VAD != 0;
        match endpointer.push(frame.audio, speech) {
            Some(Endpoint::SpeechStarted) => agent::send(Request::SpeechStarted),
            Some(Endpoint::Utterance(samples)) => {
                // Its level after the AFE: a faint or clipped utterance transcribes badly.
                let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
                let rms = (samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / samples.len().max(1) as f64).sqrt();
                let clipped = samples.iter().filter(|s| s.unsigned_abs() >= 32_000).count();
                log::info!(
                    "utterance: {} ms, peak {peak} rms {rms:.0}, {clipped} samples clipped",
                    samples.len() as u32 * 1000 / RATE
                );
                // Half duplex: nothing more until the agent listens again.
                set_capture(Capture::Busy);
                last_mode = Capture::Busy;
                agent::send(Request::Utterance(samples));
            }
            None => {}
        }
    }
}
