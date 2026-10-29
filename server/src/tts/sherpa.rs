use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, bail};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsKokoroModelConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};

use super::{Speech, SynthesisOptions, TextToSpeech, VoiceCatalog, VoiceChoice};
use crate::config::{Phonemizer, TtsConfig};
use crate::engine_files::model_file;

/// espeak-ng keeps global state, so phonemization is serialized across TTS workers.
static ESPEAK: Mutex<()> = Mutex::new(());

pub struct SherpaTts {
    tts: OfflineTts,
    /// Language for espeak-ng phonemization; `None` when the model uses a lexicon.
    espeak_lang: Option<String>,
    speaker_id: i32,
    speed: f32,
    /// Voice names in speaker-id order (speaker ids as strings when none are configured).
    voice_names: Vec<String>,
}

impl SherpaTts {
    pub fn new(cfg: &TtsConfig, models_dir: &Path) -> anyhow::Result<Self> {
        let mut model = OfflineTtsModelConfig { provider: Some("cpu".into()), ..Default::default() };
        let (phonemizer, speaker_id, speed, voice_names) = match cfg {
            TtsConfig::SherpaKokoro {
                model: m,
                voices,
                tokens,
                phonemizer,
                speaker_id,
                speed,
                num_threads,
                voice_names,
            } => {
                model.kokoro = OfflineTtsKokoroModelConfig {
                    model: Some(model_file(models_dir, m)?),
                    voices: Some(model_file(models_dir, voices)?),
                    tokens: Some(model_file(models_dir, tokens)?),
                    length_scale: 1.0,
                    ..Default::default()
                };
                if let Phonemizer::Lexicon { path, lang } = phonemizer {
                    model.kokoro.lexicon = Some(model_file(models_dir, path)?);
                    model.kokoro.lang = Some(lang.to_string());
                }
                model.num_threads = num_threads.get();
                (phonemizer, speaker_id, speed, voice_names)
            }
            TtsConfig::SherpaVits { model: m, tokens, phonemizer, speaker_id, speed, num_threads, voice_names } => {
                model.vits = OfflineTtsVitsModelConfig {
                    model: Some(model_file(models_dir, m)?),
                    tokens: Some(model_file(models_dir, tokens)?),
                    ..Default::default()
                };
                if let Phonemizer::Lexicon { path, .. } = phonemizer {
                    model.vits.lexicon = Some(model_file(models_dir, path)?);
                }
                model.num_threads = num_threads.get();
                (phonemizer, speaker_id, speed, voice_names)
            }
            TtsConfig::OpenaiCompatible(_) => unreachable!("routed to the remote backend"),
            #[cfg(feature = "python")]
            TtsConfig::Python(_) => unreachable!("routed to the python backend"),
        };

        let tts = OfflineTts::create(&OfflineTtsConfig { model, ..Default::default() })
            .ok_or_else(|| anyhow!("sherpa-onnx could not load the TTS model"))?;
        let speakers = tts.num_speakers();
        if speakers > 0 && i32::from(*speaker_id) >= speakers {
            bail!("speaker_id {speaker_id} is out of range: the model has {speakers} voices");
        }
        let speaker_count = usize::try_from(speakers.max(1)).unwrap_or(1);
        let voice_names = if voice_names.is_empty() {
            (0..speaker_count).map(|i| i.to_string()).collect()
        } else if voice_names.len() != speaker_count {
            bail!("voice_names lists {} voices but the model has {speaker_count}", voice_names.len());
        } else {
            voice_names.clone()
        };
        let espeak_lang = match phonemizer {
            Phonemizer::Espeak { lang } => Some(lang.to_string()),
            Phonemizer::Lexicon { .. } => None,
        };
        Ok(Self { tts, espeak_lang, speaker_id: i32::from(*speaker_id), speed: speed.get(), voice_names })
    }
}

impl TextToSpeech for SherpaTts {
    fn voices(&self) -> VoiceCatalog {
        VoiceCatalog::Known(self.voice_names.clone())
    }

    fn synthesize(&mut self, text: &str, options: &SynthesisOptions) -> anyhow::Result<Speech> {
        let sid = match &options.voice {
            VoiceChoice::Default => self.speaker_id,
            VoiceChoice::Named(name) => {
                let index = self.voice_names.iter().position(|n| n == name).ok_or_else(|| anyhow!("unknown voice {name:?}"))?;
                i32::try_from(index)?
            }
        };
        let speed = options.speed.map_or(self.speed, |s| s.get());
        let mut generation = GenerationConfig { sid, speed, ..Default::default() };
        let input = match &self.espeak_lang {
            Some(lang) => {
                let _guard = ESPEAK.lock().unwrap_or_else(|e| e.into_inner());
                let phonemes = piper_phonemize::phonemize(text, lang).ok_or_else(|| anyhow!("espeak-ng could not phonemize {text:?}"))?;
                let sentences: Vec<Vec<i32>> = (0..phonemes.num_sentences())
                    .filter_map(|i| phonemes.get_phonemes(i))
                    .filter(|p| !p.is_empty())
                    .collect();
                if sentences.is_empty() {
                    bail!("nothing to speak in {text:?}");
                }
                generation.phoneme_codepoints = Some(sentences);
                ""
            }
            None => text,
        };
        let audio = self
            .tts
            .generate_with_config(input, &generation, None::<fn(&[f32], f32) -> bool>)
            .ok_or_else(|| anyhow!("TTS failed for {text:?}"))?;
        Ok(Speech { samples: audio.samples().to_vec(), sample_rate: audio.sample_rate() as u32 })
    }
}
