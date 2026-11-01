//! The OpenAI-compatible endpoint: transcription, streamed chat and streamed speech, as
//! blocking HTTP(S) requests on the calling thread.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::sys;
use voice_core::audio::{FormPart, multipart, wav};
use voice_core::http::Url;
use voice_core::settings::Assistant;

use super::http::{self, Response};

/// Upload rate of the microphone audio.
const STT_RATE: u32 = 16_000;

pub struct Api {
    url: Url,
    base: String,
    authorization: Option<String>,
    assistant: Assistant,
    /// Requests give up when this returns true (the agent's turn was interrupted).
    cancel: fn() -> bool,
}

/// A response body being read.
pub type Body = Response;

/// The endpoint answered with an error status (kept typed, so callers can tell a refused request
/// option, 400, from an unreachable server).
#[derive(Debug)]
pub struct HttpStatus {
    pub status: u16,
    message: String,
}

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpStatus {}

impl Api {
    /// `None` without a usable endpoint in the settings.
    pub fn new(assistant: &Assistant) -> Option<Self> {
        let base = assistant.base_url.as_ref()?.as_str().to_owned();
        let url = Url::parse(&base).map_err(|e| log::warn!("assistant URL: {e}")).ok()?;
        let authorization = assistant.api_key.as_ref().map(|k| format!("Bearer {}", k.as_str()));
        Some(Self { url, base, authorization, assistant: assistant.clone(), cancel: super::cancelled })
    }

    /// For callers other than the agent's turns: stop when `cancel` says so.
    pub fn with_cancel(mut self, cancel: fn() -> bool) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// The configured wait for the server (a loaded server can be slow for every request).
    fn timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.assistant.chat.timeout_s.get()))
    }

    fn post(&self, path: &str, content_type: &str, body: &[u8]) -> Result<Body> {
        let timeout = self.timeout();
        let mut headers = vec![("Content-Type", content_type), ("Accept-Encoding", "identity")];
        if let Some(auth) = &self.authorization {
            headers.push(("Authorization", auth.as_str()));
        }
        // The configured headers last, each replacing the device's own of the same name.
        for (name, value) in self.assistant.headers.iter() {
            headers.retain(|(own, _)| !own.eq_ignore_ascii_case(name));
            headers.push((name, value));
        }
        let mut response = http::post(&self.url, path, &headers, body, timeout, &self.cancel)?;
        if !(200..300).contains(&response.status) {
            let detail = response.text(300, &self.cancel).unwrap_or_default();
            let message = format!("{}{path} returned {}: {detail}", self.base, response.status);
            return Err(HttpStatus { status: response.status, message }.into());
        }
        Ok(response)
    }

    /// Speech to text: 16 kHz mono samples to a transcript.
    pub fn transcribe(&self, samples: &[i16]) -> Result<String> {
        let audio = wav(samples, STT_RATE);
        let mut parts =
            vec![FormPart { name: "file", value: &audio, file: Some(("utterance.wav", "audio/wav")) }, FormPart {
                name: "response_format",
                value: b"json",
                file: None,
            }];
        if let Some(model) = &self.assistant.stt_model {
            parts.push(FormPart { name: "model", value: model.as_str().as_bytes(), file: None });
        }
        // SAFETY: hardware RNG.
        let boundary = format!("w7c-{:08x}{:08x}", unsafe { sys::esp_random() }, unsafe { sys::esp_random() });
        let body = multipart(&parts, &boundary);
        drop(audio);
        let mut response = self.post(
            "/audio/transcriptions",
            &format!("multipart/form-data; boundary={boundary}"),
            &body,
        )?;
        let text = response.text(64 * 1024, &self.cancel)?;
        let json: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("transcription response isn't JSON: {text:.200}"))?;
        json.get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("transcription response has no text: {text:.200}"))
    }

    /// A non-streamed chat completion (`voice_core::chat::build_request_once`): the answer's text.
    pub fn chat_once(&self, request: &str) -> Result<String> {
        let mut response = self.post("/chat/completions", "application/json", request.as_bytes())?;
        let body = response.text(256 * 1024, &self.cancel)?;
        voice_core::chat::completion_text(&body).map_err(|e| anyhow!(e))
    }

    /// A non-streamed chat completion's whole body (for answers with tool calls).
    pub fn chat_once_body(&self, request: &str) -> Result<String> {
        let mut response = self.post("/chat/completions", "application/json", request.as_bytes())?;
        response.text(256 * 1024, &self.cancel)
    }

    pub fn assistant(&self) -> &Assistant {
        &self.assistant
    }

    /// Starts a streamed chat completion; the body is an event stream.
    pub fn chat(&self, request: &str) -> Result<Body> {
        self.post("/chat/completions", "application/json", request.as_bytes())
    }

    /// Starts speech for `text`; the body is 24 kHz mono s16le PCM.
    pub fn speech(&self, text: &str) -> Result<Body> {
        let mut request = serde_json::json!({ "input": text, "response_format": "pcm" });
        if let Some(voice) = &self.assistant.voice {
            request["voice"] = voice.as_str().into();
        }
        if let Some(model) = &self.assistant.tts_model {
            request["model"] = model.as_str().into();
        }
        self.post("/audio/speech", "application/json", request.to_string().as_bytes())
    }
}
