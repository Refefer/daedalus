//! The OpenAI-compatible servers: transcription, streamed chat and streamed speech, as blocking
//! HTTP(S) requests on the calling thread. Each role (chat or the checks, speech to text, text
//! to speech) uses its own model on its own provider (`voice_core::settings::models`).

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::sys;
use voice_core::audio::{FormPart, multipart, wav};
use voice_core::http::Url;
use voice_core::settings::{LanguageModel, Provider, RequestOptions, Resolved, Settings, SpeechToTextModel, TextToSpeechModel};

use super::http::{self, Response};
use crate::chatlog::ChatLog;

/// Upload rate of the microphone audio.
const STT_RATE: u32 = 16_000;

/// A provider the device talks to.
#[derive(Clone)]
struct Connection {
    url: Url,
    base: String,
    authorization: Option<String>,
    headers: voice_core::settings::Headers,
    timeout: Duration,
    certificate: http::Certificate,
    /// The provider's name and `host:port`, for trusting a self-signed certificate.
    provider: String,
    server: String,
    /// "chat on lan (http://…)", for messages.
    label: String,
}

impl Connection {
    fn new(provider: &Provider, model_name: &str) -> Option<Self> {
        let base = provider.base_url.as_str();
        let url = Url::parse(base).map_err(|e| log::warn!("provider {}: {e}", provider.name.as_str())).ok()?;
        let server = format!("{}:{}", url.host, url.port);
        let certificate = if provider.accept_self_signed {
            http::Certificate::SelfSigned { pinned: provider.pinned_for(&server).map(|f| f.0) }
        } else {
            http::Certificate::Checked
        };
        Some(Self {
            url,
            base: base.to_owned(),
            authorization: provider.api_key.as_ref().map(|k| format!("Bearer {}", k.as_str())),
            headers: provider.headers.clone(),
            timeout: Duration::from_secs(u64::from(provider.timeout_s.get())),
            certificate,
            provider: provider.name.as_str().to_owned(),
            server,
            label: format!("{model_name} on {} ({base})", provider.name.as_str()),
        })
    }
}

/// A role's model and the connection to its provider.
#[derive(Clone)]
struct Role<M> {
    to: Connection,
    model: M,
}

impl<M: Clone + voice_core::settings::Named> Role<M> {
    fn new(resolved: Resolved<'_, M>) -> Option<Self> {
        Some(Self { to: Connection::new(resolved.provider, resolved.model.name().as_str())?, model: resolved.model.clone() })
    }
}

#[derive(Clone)]
pub struct Api {
    /// The language model this client asks (the chat model, or the checks' for the checker).
    chat: Role<LanguageModel>,
    speech_to_text: Option<Role<SpeechToTextModel>>,
    text_to_speech: Option<Role<TextToSpeechModel>>,
    /// Requests give up when this returns true (the agent's turn was interrupted).
    cancel: fn() -> bool,
    /// Where chat requests and answers are saved (debug mode).
    log: Option<ChatLog>,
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
    /// With the chat model; `None` when none is set (or its provider is unusable).
    pub fn new(settings: &Settings) -> Option<Self> {
        Self::asking(settings, settings.chat()?)
    }

    /// With the quick checks' model (the chat model unless one is set).
    pub fn for_checks(settings: &Settings) -> Option<Self> {
        Self::asking(settings, settings.checks()?)
    }

    fn asking(settings: &Settings, model: Resolved<'_, LanguageModel>) -> Option<Self> {
        Some(Self {
            chat: Role::new(model)?,
            speech_to_text: settings.speech_to_text().and_then(Role::new),
            text_to_speech: settings.text_to_speech().and_then(Role::new),
            cancel: super::cancelled,
            log: crate::chatlog::current(),
        })
    }

    /// For callers other than the agent's turns: stop when `cancel` says so.
    pub fn with_cancel(mut self, cancel: fn() -> bool) -> Self {
        self.cancel = cancel;
        self
    }

    /// Saves chat requests and answers to `log` (none: not saved). By default they go to the
    /// calling thread's conversation, if it's having one (`crate::chatlog::begin`).
    pub fn with_log(mut self, log: Option<ChatLog>) -> Self {
        self.log = log;
        self
    }

    /// Whether chat requests are being saved.
    pub fn saving(&self) -> bool {
        self.log.is_some()
    }

    /// Adds an event to the chat log, if chats are saved (`fields` is a JSON object).
    pub fn log(&self, event: &str, fields: impl FnOnce() -> serde_json::Value) {
        if let Some(log) = &self.log {
            log.write(event, fields());
        }
    }

    /// Chat requests wait at most `timeout` (the follow-up check, which someone is waiting on).
    pub fn with_chat_timeout(mut self, timeout: Duration) -> Self {
        self.chat.to.timeout = self.chat.to.timeout.min(timeout);
        self
    }

    /// The model id to put in chat requests ("" for the server's default).
    pub fn model_id(&self) -> &str {
        self.chat.model.model.as_ref().map_or("", |m| m.as_str())
    }

    /// How the language model is asked.
    pub fn options(&self) -> &RequestOptions {
        &self.chat.model.options
    }

    pub fn speech_to_text_label(&self) -> &str {
        self.speech_to_text.as_ref().map_or("no speech-to-text model", |r| r.to.label.as_str())
    }

    pub fn text_to_speech_label(&self) -> &str {
        self.text_to_speech.as_ref().map_or("no text-to-speech model", |r| r.to.label.as_str())
    }

    fn post(&self, to: &Connection, path: &str, content_type: &str, body: &[u8]) -> Result<Body> {
        let timeout = to.timeout;
        let mut headers = vec![("Content-Type", content_type), ("Accept-Encoding", "identity")];
        if let Some(auth) = &to.authorization {
            headers.push(("Authorization", auth.as_str()));
        }
        // The configured headers last, each replacing the device's own of the same name.
        for (name, value) in to.headers.iter() {
            headers.retain(|(own, _)| !own.eq_ignore_ascii_case(name));
            headers.push((name, value));
        }
        let mut response = match http::post(&to.url, path, &headers, body, timeout, to.certificate, &self.cancel) {
            Ok(response) => response,
            Err(e) => {
                if let Some(changed) = e.downcast_ref::<http::CertificateChanged>() {
                    crate::certificates::changed(&to.provider, &to.server, changed.presented);
                    return Err(anyhow!(
                        "{} presented a different certificate than the trusted one; accept it on the web page (Settings) if you changed it",
                        to.label
                    ));
                }
                return Err(e);
            }
        };
        if let (http::Certificate::SelfSigned { pinned: None }, Some(seen)) = (to.certificate, response.certificate) {
            crate::certificates::trust_first(&to.provider, &to.server, seen);
        }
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
        let role = self.speech_to_text.as_ref().ok_or_else(|| anyhow!("no speech-to-text model is set"))?;
        if let Some(model) = &role.model.model {
            parts.push(FormPart { name: "model", value: model.as_str().as_bytes(), file: None });
        }
        // SAFETY: hardware RNG.
        let boundary = format!("w7c-{:08x}{:08x}", unsafe { sys::esp_random() }, unsafe { sys::esp_random() });
        let body = multipart(&parts, &boundary);
        drop(audio);
        let mut response = self.post(
            &role.to,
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
        let body = self.chat_once_body(request)?;
        voice_core::chat::completion_text(&body).map_err(|e| anyhow!(e))
    }

    /// A non-streamed chat completion's whole body (for answers with tool calls).
    pub fn chat_once_body(&self, request: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let answer = self.chat(request)?.text(256 * 1024, &self.cancel);
        self.log("answer", || {
            let ms = started.elapsed().as_millis() as u64;
            match &answer {
                Ok(body) => {
                    let body = serde_json::from_str::<serde_json::Value>(body).unwrap_or_else(|_| body.as_str().into());
                    serde_json::json!({ "ms": ms, "body": body })
                }
                Err(e) => serde_json::json!({ "ms": ms, "error": format!("{e:#}") }),
            }
        });
        answer
    }

    /// Starts a streamed chat completion; the body is an event stream. (Saved chats get the
    /// request here and an error if it fails; the caller adds the reply it reads.)
    pub fn chat(&self, request: &str) -> Result<Body> {
        if let Some(log) = &self.log {
            log.request(&self.chat.to.label, request);
        }
        let response = self.post(&self.chat.to, "/chat/completions", "application/json", request.as_bytes());
        if let Err(e) = &response {
            self.log("error", || serde_json::json!({ "error": format!("{e:#}") }));
        }
        response
    }

    /// Starts speech for `text`; the body is 24 kHz mono s16le PCM.
    pub fn speech(&self, text: &str) -> Result<Body> {
        let role = self.text_to_speech.as_ref().ok_or_else(|| anyhow!("no text-to-speech model is set"))?;
        let mut request = serde_json::json!({ "input": text, "response_format": "pcm" });
        if let Some(voice) = &role.model.voice {
            request["voice"] = voice.as_str().into();
        }
        if let Some(model) = &role.model.model {
            request["model"] = model.as_str().into();
        }
        if let Some(extra) = &role.model.extra_params {
            voice_core::chat::merge(&mut request, extra.get());
        }
        self.post(&role.to, "/audio/speech", "application/json", request.to_string().as_bytes())
    }
}
