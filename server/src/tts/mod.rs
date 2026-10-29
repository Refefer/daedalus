//! Text-to-speech backends.

mod openai;
mod sherpa;
#[cfg(feature = "python")]
mod python;

use std::path::Path;

use crate::config::{Speed, TtsConfig};
use crate::engine::EngineHost;

/// Mono audio produced by a TTS engine.
#[derive(Debug, Clone)]
pub struct Speech {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Which voice to use; `Named` holds a name already validated against the backend's catalog
/// (or passed through untouched for backends that validate themselves).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum VoiceChoice {
    #[default]
    Default,
    Named(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SynthesisOptions {
    pub voice: VoiceChoice,
    /// Overrides the configured speed for this request.
    pub speed: Option<Speed>,
}

/// The voices a backend offers.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceCatalog {
    /// Names in speaker-id order.
    Known(Vec<String>),
    /// The backend validates voice names itself (remote services, Python without `voices`).
    PassThrough,
}

impl VoiceCatalog {
    /// Resolve a requested voice: an exact name, a numeric speaker id, or a unique suffix after
    /// the `_` (so `alloy` finds `af_alloy`).
    pub fn resolve(&self, requested: &str) -> Result<VoiceChoice, String> {
        let names = match self {
            VoiceCatalog::PassThrough => return Ok(VoiceChoice::Named(requested.to_string())),
            VoiceCatalog::Known(names) => names,
        };
        let wanted = requested.trim();
        if let Some(name) = names.iter().find(|n| n.eq_ignore_ascii_case(wanted)) {
            return Ok(VoiceChoice::Named(name.clone()));
        }
        if let Ok(id) = wanted.parse::<usize>() {
            return names
                .get(id)
                .map(|n| VoiceChoice::Named(n.clone()))
                .ok_or_else(|| format!("voice id {id} is out of range (0..{})", names.len()));
        }
        let matches: Vec<&String> = names
            .iter()
            .filter(|n| n.split_once('_').is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case(wanted)))
            .collect();
        match matches.as_slice() {
            [one] => Ok(VoiceChoice::Named((*one).clone())),
            [] => Err(format!("unknown voice {wanted:?}; available: {}", names.join(", "))),
            many => Err(format!(
                "voice {wanted:?} is ambiguous; use one of: {}",
                many.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            )),
        }
    }
}

pub trait TextToSpeech {
    fn synthesize(&mut self, text: &str, options: &SynthesisOptions) -> anyhow::Result<Speech>;
    fn voices(&self) -> VoiceCatalog;
}

pub type TtsHost = EngineHost<Box<dyn TextToSpeech>>;

pub fn build(cfg: &TtsConfig, models_dir: &Path) -> anyhow::Result<Box<dyn TextToSpeech>> {
    match cfg {
        TtsConfig::SherpaKokoro { .. } | TtsConfig::SherpaVits { .. } => {
            Ok(Box::new(sherpa::SherpaTts::new(cfg, models_dir)?))
        }
        TtsConfig::OpenaiCompatible(remote) => Ok(Box::new(openai::OpenAiTts::new(remote)?)),
        #[cfg(feature = "python")]
        TtsConfig::Python(py) => Ok(Box::new(python::PythonTts::new(py)?)),
    }
}

pub fn spawn(cfg: &TtsConfig, models_dir: &Path, workers: usize) -> anyhow::Result<TtsHost> {
    let (cfg, models_dir) = (cfg.clone(), models_dir.to_path_buf());
    EngineHost::spawn("tts", workers, move || build(&cfg, &models_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> VoiceCatalog {
        VoiceCatalog::Known(["af_alloy", "af_heart", "am_echo", "am_santa", "pm_santa"].map(String::from).to_vec())
    }

    #[test]
    fn resolves_names_ids_and_suffixes() {
        let c = catalog();
        assert_eq!(c.resolve("af_heart"), Ok(VoiceChoice::Named("af_heart".into())));
        assert_eq!(c.resolve("AF_Heart"), Ok(VoiceChoice::Named("af_heart".into())));
        assert_eq!(c.resolve("2"), Ok(VoiceChoice::Named("am_echo".into())));
        assert_eq!(c.resolve("alloy"), Ok(VoiceChoice::Named("af_alloy".into())));
        assert_eq!(c.resolve("echo"), Ok(VoiceChoice::Named("am_echo".into())));
    }

    #[test]
    fn rejects_unknown_ambiguous_and_out_of_range() {
        let c = catalog();
        assert!(c.resolve("shimmer").unwrap_err().contains("unknown voice"));
        assert!(c.resolve("santa").unwrap_err().contains("ambiguous"));
        assert!(c.resolve("9").unwrap_err().contains("out of range"));
    }

    #[test]
    fn pass_through_accepts_anything() {
        assert_eq!(VoiceCatalog::PassThrough.resolve("whatever"), Ok(VoiceChoice::Named("whatever".into())));
    }
}
