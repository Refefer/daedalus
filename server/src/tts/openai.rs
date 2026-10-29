//! TTS through a remote OpenAI-compatible `/audio/speech` endpoint.

use anyhow::{Context, bail};
use serde_json::json;

use super::{Speech, SynthesisOptions, TextToSpeech, VoiceCatalog, VoiceChoice};
use crate::config::RemoteTts;
use crate::remote::{blocking_client, endpoint, error_body};

/// The OpenAI-compatible `pcm` format: 24 kHz signed 16-bit little-endian mono.
const PCM_RATE: u32 = 24_000;

pub struct OpenAiTts {
    client: reqwest::blocking::Client,
    url: url::Url,
    cfg: RemoteTts,
}

impl OpenAiTts {
    pub fn new(cfg: &RemoteTts) -> anyhow::Result<Self> {
        Ok(Self {
            client: blocking_client(cfg.timeout)?,
            url: endpoint(&cfg.base_url, "audio/speech")?,
            cfg: cfg.clone(),
        })
    }
}

impl TextToSpeech for OpenAiTts {
    fn voices(&self) -> VoiceCatalog {
        VoiceCatalog::PassThrough
    }

    fn synthesize(&mut self, text: &str, options: &SynthesisOptions) -> anyhow::Result<Speech> {
        let voice = match &options.voice {
            VoiceChoice::Default => self.cfg.voice.as_str(),
            VoiceChoice::Named(name) => name.as_str(),
        };
        let mut body = json!({
            "model": self.cfg.model.as_str(),
            "input": text,
            "voice": voice,
            "response_format": "pcm",
        });
        if let Some(speed) = options.speed {
            body["speed"] = json!(speed.get());
        }
        let mut req = self.client.post(self.url.clone()).json(&body);
        if let Some(key) = &self.cfg.api_key {
            req = req.bearer_auth(key.as_str());
        }
        let resp = req.send().with_context(|| format!("POST {}", self.url))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("remote TTS returned {status}: {}", error_body(resp));
        }
        let bytes = resp.bytes().context("reading remote TTS audio")?;
        let samples = bytes
            .chunks_exact(2)
            .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
            .collect();
        Ok(Speech { samples, sample_rate: PCM_RATE })
    }
}
