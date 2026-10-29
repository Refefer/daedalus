//! STT through a remote OpenAI-compatible `/audio/transcriptions` endpoint.

use anyhow::{Context, bail};
use reqwest::blocking::multipart::{Form, Part};

use super::{SpeechToText, TranscribeOptions};
use crate::audio::container::wav_bytes;
use crate::config::RemoteSpeech;
use crate::remote::{blocking_client, endpoint, error_body};

pub struct OpenAiStt {
    client: reqwest::blocking::Client,
    url: url::Url,
    cfg: RemoteSpeech,
}

impl OpenAiStt {
    pub fn new(cfg: &RemoteSpeech) -> anyhow::Result<Self> {
        Ok(Self {
            client: blocking_client(cfg.timeout)?,
            url: endpoint(&cfg.base_url, "audio/transcriptions")?,
            cfg: cfg.clone(),
        })
    }
}

#[derive(serde::Deserialize)]
struct Transcription {
    text: String,
}

impl SpeechToText for OpenAiStt {
    fn transcribe(&mut self, pcm: &[f32], sample_rate: u32, options: &TranscribeOptions) -> anyhow::Result<String> {
        let file = Part::bytes(wav_bytes(pcm, sample_rate)?).file_name("audio.wav").mime_str("audio/wav")?;
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.cfg.model.to_string())
            .text("response_format", "json");
        if let Some(language) = &options.language {
            form = form.text("language", language.clone());
        }
        let mut req = self.client.post(self.url.clone()).multipart(form);
        if let Some(key) = &self.cfg.api_key {
            req = req.bearer_auth(key.as_str());
        }
        let resp = req.send().with_context(|| format!("POST {}", self.url))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("remote STT returned {status}: {}", error_body(resp));
        }
        Ok(resp.json::<Transcription>().context("parsing remote transcription")?.text.trim().to_string())
    }
}
