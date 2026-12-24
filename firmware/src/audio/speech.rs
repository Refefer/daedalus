//! The speech thread: fetches processed 16 kHz frames from the AFE, hands them to a running
//! recording (`crate::capture::tap`), reports wake words to the agent (unless they're off), and
//! while a conversation listens, finds utterances (`voice_core::audio::Endpointer`); while the
//! microphone button is held, everything heard is the utterance until it's let go. It goes to the memory
//! card as it is spoken (`super::spool`), so it may be a monologue of up to ten minutes; without a
//! card it is collected in memory, up to [`IN_MEMORY_MS`].

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use voice_core::audio::{EndpointConfig, Endpoint, Endpointer, MemorySink, Sink, VoiceStats};
use voice_core::settings::WakeWord;
use w7c_ui::{UiEvent, UiHandle};

use super::afe::Afe;
use super::spool::{self, SpoolSink};
use super::{Capture, FORCED_STAGES, NOT_FORCED, STAGE_AEC, STAGE_VAD, STAGES_ON, capture_mode, heard_wake_word, set_capture, take_mic_level};
use crate::agent::{self, Heard, Request};
use crate::task::stack_left;

/// The AFE's output rate.
const RATE: u32 = 16_000;
/// How often the mic level goes to the UI while listening.
const LEVEL_EVERY: Duration = Duration::from_millis(100);
/// A pause this long may be the end: what was said so far is transcribed during the rest of it
/// (`Request::SpeechPause`), which takes about a second.
const EARLY_PAUSE_MS: u32 = 400;
/// The longest utterance collected in memory (about 1 MB), when there's no card for it.
const IN_MEMORY_MS: u32 = 30_000;

/// Finding utterances with the owner's pause (`assistant.end_pause_ms`), read when listening
/// starts so a change applies to the next question.
fn new_endpointer() -> Endpointer {
    let end_silence_ms = u32::from(crate::settings::current().assistant.end_pause_ms.get());
    Endpointer::new(EndpointConfig { end_silence_ms, early_pause_ms: Some(EARLY_PAUSE_MS), max_ms: spool::MAX_MS, ..EndpointConfig::default() }, RATE)
}

/// Where the utterance being heard goes.
enum Collector {
    Spool(SpoolSink),
    Memory(MemorySink),
}

/// The endpointer's sink: picks the card or memory on the utterance's first samples, and
/// measures its level.
#[derive(Default)]
struct Utterance {
    collector: Option<Collector>,
    samples: usize,
    peak: u16,
    sum_squares: u64,
    clipped: usize,
}

impl Sink for Utterance {
    fn take(&mut self, samples: &[i16], speech: bool) -> bool {
        self.samples += samples.len();
        for &s in samples {
            self.peak = self.peak.max(s.unsigned_abs());
            self.sum_squares += u64::from(s.unsigned_abs()) * u64::from(s.unsigned_abs());
            self.clipped += usize::from(s.unsigned_abs() >= 32_000);
        }
        let collector = self.collector.get_or_insert_with(|| match SpoolSink::begin() {
            Some(spool) => Collector::Spool(spool),
            None => Collector::Memory(MemorySink::default()),
        });
        match collector {
            Collector::Spool(spool) => spool.take(samples, speech),
            Collector::Memory(memory) => {
                memory.take(samples, speech) && (self.samples as u64) * 1000 < u64::from(IN_MEMORY_MS) * u64::from(RATE)
            }
        }
    }
}

impl Utterance {
    /// The speaker paused.
    fn pause(&mut self) {
        if let Some(Collector::Spool(spool)) = &mut self.collector {
            spool.pause();
        }
    }

    /// The utterance ended: to the agent if it's worth keeping.
    fn end(self, keep: bool, voice: VoiceStats) {
        // Its level after the AFE: a faint or clipped utterance transcribes badly. Speech far
        // below the voice (from across the room) counted as pause.
        let rms = (self.sum_squares as f64 / self.samples.max(1) as f64).sqrt();
        log::info!(
            "utterance: {} ms, peak {} rms {rms:.0}, {} samples clipped; voice {} ms at up to {}, \
             quieter speech {} ms at up to {}{}",
            (self.samples as u64 * 1000 / u64::from(RATE)),
            self.peak,
            self.clipped,
            voice.voice_ms,
            voice.level,
            voice.quiet_ms,
            voice.loudest_quiet,
            if keep { "" } else { " (too little speech: dropped)" }
        );
        if keep {
            // Half duplex: nothing more until the agent listens again.
            set_capture(Capture::Busy);
        } else {
            agent::send(Request::SpeechDiscarded);
        }
        match self.collector {
            // The spool sends it on once the card has it all.
            Some(Collector::Spool(spool)) => spool.finish(keep),
            Some(Collector::Memory(memory)) if keep => agent::send(Request::Utterance(Heard::Samples(memory.into_samples()))),
            _ => {}
        }
    }
}

pub fn run(afe: &Afe) {
    let mut endpointer = new_endpointer();
    let mut utterance = Utterance::default();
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
            let sent_held = super::take_sent_held();
            match (last_mode, mode) {
                // The button was let go: what was said while it was held is the question.
                (Capture::Held, Capture::Busy) => {
                    match endpointer.release() {
                        Some(Endpoint::Ended { keep, voice }) => std::mem::take(&mut utterance).end(keep, voice),
                        // Let go before a single frame: nothing was heard.
                        _ => agent::send(Request::SpeechDiscarded),
                    }
                    endpointer = new_endpointer();
                    utterance = Utterance::default();
                }
                // Held while already talking: the utterance under way goes on as the held one.
                (Capture::Listening, Capture::Held) => {}
                // The answer is over: what the endpointer heard just before (as pre-roll only)
                // is the start of a reply that came as it ended.
                (Capture::Busy, Capture::Listening) => utterance = Utterance::default(),
                _ => {
                    endpointer = new_endpointer();
                    // Listening stopped mid-utterance: it's dropped (and cleared from the card).
                    utterance = Utterance::default();
                    // Held and let go between two frames: the agent is waiting to hear of it.
                    if sent_held && mode == Capture::Busy {
                        agent::send(Request::SpeechDiscarded);
                    }
                }
            }
            // The conversation closed: the spool's blocks aren't needed until the next one.
            if mode == Capture::Off {
                spool::release();
            }
            last_mode = mode;
        }

        let Some(frame) = afe.fetch() else { continue };
        super::fetched();
        fetched += 1;
        #[cfg(feature = "perf")]
        {
            let free = (frame.ring_free * 1000.0) as u32;
            super::RING_FREE[0].store(free, Ordering::Relaxed);
            super::RING_FREE[1].store(free.min(super::RING_FREE[1].load(Ordering::Relaxed)), Ordering::Relaxed);
        }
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
        // While the button is held the frame is part of the question, wake word or not.
        if frame.wake_word && mode != Capture::Held {
            if crate::settings::current().assistant.wake_word == WakeWord::Off {
                log::info!("wake word ignored: it's off (Settings → Sound)");
            } else if crate::capture::ignores_wake_word() {
                log::info!("wake word ignored while recording (Settings → Recording)");
                continue;
            } else {
                log::info!("wake word");
                // The word itself isn't part of the question.
                endpointer.reset();
                heard_wake_word();
                agent::send(Request::Wake);
                continue;
            }
        }
        let held = match mode {
            Capture::Listening => false,
            Capture::Held => true,
            Capture::Busy => {
                endpointer.push_ahead(frame.audio);
                continue;
            }
            Capture::Off => continue,
        };
        if level_sent.elapsed() >= LEVEL_EVERY {
            level_sent = Instant::now();
            UiHandle.send(UiEvent::MicLevel(take_mic_level()));
        }
        // VAD needs AEC and VAD running; until the stage change lands, treat audio as silence.
        let speech = frame.speech && stages & STAGE_VAD != 0;
        let event = if held {
            endpointer.push_held(frame.audio, speech, &mut utterance)
        } else {
            endpointer.push(frame.audio, speech, &mut utterance)
        };
        match event {
            Some(Endpoint::SpeechStarted) => {
                log::info!("speech started");
                agent::send(Request::SpeechStarted);
            }
            Some(Endpoint::Paused) => utterance.pause(),
            Some(Endpoint::Ended { keep, voice }) => {
                std::mem::take(&mut utterance).end(keep, voice);
                if keep {
                    last_mode = Capture::Busy;
                }
            }
            None => {}
        }
    }
}
