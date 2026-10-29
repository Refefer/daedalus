//! Voice activity detection: turns the device's continuous mic stream into utterances.

use std::path::Path;
use std::sync::Arc;

use anyhow::anyhow;
use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use crate::audio::STT_RATE;
use crate::config::VadConfig;
use crate::engine_files::model_file;

#[derive(Debug, Clone, PartialEq)]
pub enum VadEvent {
    SpeechStarted,
    /// A complete utterance at [`STT_RATE`].
    Utterance(Vec<f32>),
}

/// Per-session segmenter. Input is mono audio at [`STT_RATE`].
pub trait Segmenter: Send {
    fn push(&mut self, pcm: &[f32]) -> Vec<VadEvent>;
    /// Forget buffered audio and any speech in progress.
    fn reset(&mut self);
}

pub type SegmenterFactory = Arc<dyn Fn() -> anyhow::Result<Box<dyn Segmenter>> + Send + Sync>;

/// Silero window size at 16 kHz.
const WINDOW: usize = 512;

pub struct SileroSegmenter {
    vad: VoiceActivityDetector,
    pending: Vec<f32>,
    in_speech: bool,
}

impl SileroSegmenter {
    fn new(cfg: &VadModelConfig, buffer_secs: f32) -> anyhow::Result<Self> {
        let vad = VoiceActivityDetector::create(cfg, buffer_secs)
            .ok_or_else(|| anyhow!("sherpa-onnx could not load the VAD model"))?;
        Ok(Self { vad, pending: Vec::with_capacity(WINDOW * 4), in_speech: false })
    }
}

impl Segmenter for SileroSegmenter {
    fn push(&mut self, pcm: &[f32]) -> Vec<VadEvent> {
        self.pending.extend_from_slice(pcm);
        let mut events = Vec::new();
        let mut consumed = 0;
        while self.pending.len() - consumed >= WINDOW {
            self.vad.accept_waveform(&self.pending[consumed..consumed + WINDOW]);
            consumed += WINDOW;
            let detected = self.vad.detected();
            if detected && !self.in_speech {
                events.push(VadEvent::SpeechStarted);
            }
            self.in_speech = detected;
            while let Some(segment) = self.vad.front() {
                events.push(VadEvent::Utterance(segment.samples().to_vec()));
                self.vad.pop();
            }
        }
        self.pending.drain(..consumed);
        events
    }

    fn reset(&mut self) {
        self.vad.reset();
        self.pending.clear();
        self.in_speech = false;
    }
}

/// Validates the model by building one segmenter, then returns a factory for sessions.
pub fn silero_factory(cfg: &VadConfig, models_dir: &Path) -> anyhow::Result<SegmenterFactory> {
    let model_cfg = VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: Some(model_file(models_dir, &cfg.model)?),
            threshold: cfg.threshold.get(),
            min_silence_duration: cfg.min_silence.as_secs_f32(),
            min_speech_duration: cfg.min_speech.as_secs_f32(),
            window_size: WINDOW as i32,
            max_speech_duration: cfg.max_speech.as_secs_f32(),
        },
        sample_rate: STT_RATE as i32,
        num_threads: 1,
        provider: Some("cpu".into()),
        ..Default::default()
    };
    let buffer_secs = cfg.max_speech.as_secs_f32() + 5.0;
    SileroSegmenter::new(&model_cfg, buffer_secs)?;
    Ok(Arc::new(move || Ok(Box::new(SileroSegmenter::new(&model_cfg, buffer_secs)?) as Box<dyn Segmenter>)))
}
