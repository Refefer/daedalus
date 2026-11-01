//! The OpenAI-compatible endpoint: transcription, streamed chat and streamed speech, as
//! blocking HTTP(S) requests on the calling thread.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::sys;
use voice_core::audio::{FormPart, multipart, wav};
use voice_core::http::Url;
use voice_core::settings::{Assistant, Headers, Secret, SpeechServer};

use super::http::{self, Response};

/// Upload rate of the microphone audio.
const STT_RATE: u32 = 16_000;

/// One server the device talks to: the assistant's endpoint, or a speech service's own.
#[derive(Clone)]
struct Connection {
    url: Url,
    base: String,
    authorization: Option<String>,
    headers: Headers,
}

impl Connection {
    fn new(base: &str, api_key: Option<&Secret>, headers: &Headers) -> Option<Self> {
        let url = Url::parse(base).map_err(|e| log::warn!("endpoint {base}: {e}")).ok()?;
        let authorization = api_key.map(|k| format!("Bearer {}", k.as_str()));
        Some(Self { url, base: base.to_owned(), authorization, headers: headers.clone() })
    }

    /// A speech service's own server, or `fallback` (the assistant's).
    fn for_speech(server: &SpeechServer, fallback: &Connection) -> Option<Self> {
        match server.own() {
            Some(e) => Self::new(e.base_url.as_str(), e.api_key.as_ref(), &e.headers),
            None => Some(fallback.clone()),
        }
    }
}

pub struct Api {
    /// Chat (and the checks).
    chat: Connection,
    speech_to_text: Connection,
    text_to_speech: Connection,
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
        let chat = Connection::new(assistant.base_url.as_ref()?.as_str(), assistant.api_key.as_ref(), &assistant.headers)?;
        Some(Self {
            speech_to_text: Connection::for_speech(&assistant.speech_to_text, &chat)?,
            text_to_speech: Connection::for_speech(&assistant.text_to_speech, &chat)?,
            chat,
            assistant: assistant.clone(),
            cancel: super::cancelled,
        })
    }

    /// For callers other than the agent's turns: stop when `cancel` says so.
    pub fn with_cancel(mut self, cancel: fn() -> bool) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn speech_to_text_base(&self) -> &str {
        &self.speech_to_text.base
    }

    pub fn text_to_speech_base(&self) -> &str {
        &self.text_to_speech.base
    }

    /// The configured wait for the server (a loaded server can be slow for every request).
    fn timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.assistant.chat.timeout_s.get()))
    }

    fn post(&self, to: &Connection, path: &str, content_type: &str, body: &[u8]) -> Result<Body> {
        let timeout = self.timeout();
        let mut headers = vec![("Content-Type", content_type), ("Accept-Encoding", "identity")];
        if let Some(auth) = &to.authorization {
            headers.push(("Authorization", auth.as_str()));
        }
        // The configured headers last, each replacing the device's own of the same name.
        for (name, value) in to.headers.iter() {
            headers.retain(|(own, _)| !own.eq_ignore_ascii_case(name));
            headers.push((name, value));
        }
        let mut response = http::post(&to.url, path, &headers, body, timeout, &self.cancel)?;
        if !(200..300).contains(&response.status) {
            let detail = response.text(300, &self.cancel).unwrap_or_default();
            let message = format!("{}{path} returned {}: {detail}", to.base, response.status);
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
            &self.speech_to_text,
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
        let mut response = self.post(&self.chat, "/chat/completions", "application/json", request.as_bytes())?;
        let body = response.text(256 * 1024, &self.cancel)?;
        voice_core::chat::completion_text(&body).map_err(|e| anyhow!(e))
    }

    /// A non-streamed chat completion's whole body (for answers with tool calls).
    pub fn chat_once_body(&self, request: &str) -> Result<String> {
        let mut response = self.post(&self.chat, "/chat/completions", "application/json", request.as_bytes())?;
        response.text(256 * 1024, &self.cancel)
    }

    pub fn assistant(&self) -> &Assistant {
        &self.assistant
    }

    /// Starts a streamed chat completion; the body is an event stream.
    pub fn chat(&self, request: &str) -> Result<Body> {
        self.post(&self.chat, "/chat/completions", "application/json", request.as_bytes())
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
        self.post(&self.text_to_speech, "/audio/speech", "application/json", request.to_string().as_bytes())
    }
}
