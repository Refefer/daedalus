use std::path::Path;

use anyhow::anyhow;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig, OfflineWhisperModelConfig};

use super::{SpeechToText, TranscribeOptions};
use crate::config::SttConfig;
use crate::engine_files::model_file;

pub struct SherpaStt {
    recognizer: OfflineRecognizer,
}

impl SherpaStt {
    pub fn new(cfg: &SttConfig, models_dir: &Path) -> anyhow::Result<Self> {
        let mut rc = OfflineRecognizerConfig::default();
        match cfg {
            SttConfig::SherpaTransducer { encoder, decoder, joiner, tokens, model_type, num_threads } => {
                rc.model_config.transducer = OfflineTransducerModelConfig {
                    encoder: Some(model_file(models_dir, encoder)?),
                    decoder: Some(model_file(models_dir, decoder)?),
                    joiner: Some(model_file(models_dir, joiner)?),
                };
                rc.model_config.tokens = Some(model_file(models_dir, tokens)?);
                rc.model_config.model_type = model_type.as_ref().map(|t| t.to_string());
                rc.model_config.num_threads = num_threads.get();
            }
            SttConfig::SherpaWhisper { encoder, decoder, tokens, language, num_threads } => {
                rc.model_config.whisper = OfflineWhisperModelConfig {
                    encoder: Some(model_file(models_dir, encoder)?),
                    decoder: Some(model_file(models_dir, decoder)?),
                    language: language.as_ref().map(|l| l.to_string()),
                    task: Some("transcribe".into()),
                    tail_paddings: -1,
                    ..Default::default()
                };
                rc.model_config.tokens = Some(model_file(models_dir, tokens)?);
                rc.model_config.num_threads = num_threads.get();
            }
            SttConfig::OpenaiCompatible(_) => unreachable!("routed to the remote backend"),
            #[cfg(feature = "python")]
            SttConfig::Python(_) => unreachable!("routed to the python backend"),
        }
        rc.model_config.provider = Some("cpu".into());
        let recognizer = OfflineRecognizer::create(&rc)
            .ok_or_else(|| anyhow!("sherpa-onnx could not load the STT model (check the files and model_type)"))?;
        Ok(Self { recognizer })
    }
}

impl SpeechToText for SherpaStt {
    fn transcribe(&mut self, pcm: &[f32], sample_rate: u32, _options: &TranscribeOptions) -> anyhow::Result<String> {
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(sample_rate as i32, pcm);
        self.recognizer.decode(&stream);
        let result = stream.get_result().ok_or_else(|| anyhow!("STT produced no result"))?;
        Ok(result.text.trim().to_string())
    }
}
