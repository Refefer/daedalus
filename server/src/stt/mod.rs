//! Speech-to-text backends.

mod openai;
mod sherpa;
#[cfg(feature = "python")]
mod python;

use std::path::Path;

use crate::config::SttConfig;
use crate::engine::EngineHost;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscribeOptions {
    /// ISO-639-1 hint; backends that cannot use it ignore it.
    pub language: Option<String>,
}

pub trait SpeechToText {
    /// Transcribe one utterance of mono audio.
    fn transcribe(&mut self, pcm: &[f32], sample_rate: u32, options: &TranscribeOptions) -> anyhow::Result<String>;
}

pub type SttHost = EngineHost<Box<dyn SpeechToText>>;

pub fn build(cfg: &SttConfig, models_dir: &Path) -> anyhow::Result<Box<dyn SpeechToText>> {
    match cfg {
        SttConfig::SherpaTransducer { .. } | SttConfig::SherpaWhisper { .. } => {
            Ok(Box::new(sherpa::SherpaStt::new(cfg, models_dir)?))
        }
        SttConfig::OpenaiCompatible(remote) => Ok(Box::new(openai::OpenAiStt::new(remote)?)),
        #[cfg(feature = "python")]
        SttConfig::Python(py) => Ok(Box::new(python::PythonStt::new(py)?)),
    }
}

pub fn spawn(cfg: &SttConfig, models_dir: &Path, workers: usize) -> anyhow::Result<SttHost> {
    let (cfg, models_dir) = (cfg.clone(), models_dir.to_path_buf());
    EngineHost::spawn("stt", workers, move || build(&cfg, &models_dir))
}
