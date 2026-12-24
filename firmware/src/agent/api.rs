//! The OpenAI-compatible servers: transcription, streamed chat and streamed speech, as blocking
//! HTTP(S) requests on the calling thread. Each role (chat or the checks, speech to text, text
//! to speech) uses its own model on its own provider (`voice_core::settings::models`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::sys;
use voice_core::audio::{FormPart, multipart_around_wav};
use voice_core::capture::WAV_HEADER_BYTES;
use voice_core::chat::ChatStream;
use voice_core::health::{Part, Problem, lists_model};
use voice_core::http::Url;
use voice_core::settings::{LanguageModel, Provider, RequestOptions, Resolved, Settings, SpeechToTextModel, TextToSpeechModel};
use voice_core::sse::SseParser;
use voice_core::text::ThinkFilter;

use super::http::{self, BodySource, Response};
use crate::board::sdcard;
use crate::chatlog::ChatLog;

/// Upload rate of the microphone audio.
const STT_RATE: u32 = 16_000;

/// A provider the device talks to, for one of the assistant's parts.
#[derive(Clone)]
struct Connection {
    part: Part,
    /// The model's id there ("" for the server's default).
    model: String,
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
    fn new(part: Part, provider: &Provider, model_name: &str, model: Option<&str>) -> Option<Self> {
        let base = provider.base_url.as_str();
        let url = Url::parse(base).map_err(|e| log::warn!("provider {}: {e}", provider.name.as_str())).ok()?;
        let server = format!("{}:{}", url.host, url.port);
        let certificate = if provider.accept_self_signed {
            http::Certificate::SelfSigned { pinned: provider.pinned_for(&server).map(|f| f.0) }
        } else {
            http::Certificate::Checked
        };
        Some(Self {
            part,
            model: model.unwrap_or_default().to_owned(),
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

    /// `own` headers with the key, then the configured ones, each replacing the device's own of
    /// the same name.
    fn headers_with<'a>(&'a self, own: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut headers = own.to_vec();
        if let Some(auth) = &self.authorization {
            headers.push(("Authorization", auth.as_str()));
        }
        for (name, value) in self.headers.iter() {
            headers.retain(|(own, _)| !own.eq_ignore_ascii_case(name));
            headers.push((name, value));
        }
        headers
    }

    /// Trusts the self-signed certificate the server presented, if none is trusted for it yet.
    /// Whatever sends the key must do this, or the next request would take any other certificate.
    fn trust_first(&self, response: &Response) {
        if let (http::Certificate::SelfSigned { pinned: None }, Some(seen)) = (self.certificate, response.certificate) {
            crate::certificates::trust_first(&self.provider, &self.server, seen);
        }
    }
}

/// A role's model and the connection to its provider.
#[derive(Clone)]
struct Role<M> {
    to: Connection,
    model: M,
}

impl<M: Clone + voice_core::settings::Named> Role<M> {
    fn new(part: Part, resolved: Resolved<'_, M>, model: Option<&str>) -> Option<Self> {
        let to = Connection::new(part, resolved.provider, resolved.model.name().as_str(), model)?;
        Some(Self { to, model: resolved.model.clone() })
    }
}

fn language(part: Part, model: Resolved<'_, LanguageModel>) -> Option<Role<LanguageModel>> {
    Role::new(part, model, model.model.model.as_ref().map(|m| m.as_str()))
}

fn speech_to_text(settings: &Settings) -> Option<Role<SpeechToTextModel>> {
    let model = settings.speech_to_text()?;
    Role::new(Part::SpeechToText, model, model.model.model.as_ref().map(|m| m.as_str()))
}

fn text_to_speech(settings: &Settings) -> Option<Role<TextToSpeechModel>> {
    let model = settings.text_to_speech()?;
    Role::new(Part::TextToSpeech, model, model.model.model.as_ref().map(|m| m.as_str()))
}

/// The longest wait for a server's list of models.
const LOOK_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest list of models read (a server with hundreds of them sends a few hundred KB).
const MODELS_MAX: usize = 512 * 1024;

/// The server and model of one of the assistant's parts, to look at (`crate::health`).
pub struct Target(Connection);

impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        let key = |t: &Self| (t.0.base.clone(), t.0.model.clone(), t.0.authorization.clone(), t.0.headers.clone());
        key(self) == key(other)
    }
}

impl Target {
    /// Each part's, in the order of `Part::ALL`; `None` where no model is set.
    pub fn all(settings: &Settings) -> [Option<Self>; 4] {
        [
            settings.chat().and_then(|m| language(Part::Chat, m)).map(|r| r.to),
            settings.checks().and_then(|m| language(Part::Checks, m)).map(|r| r.to),
            speech_to_text(settings).map(|r| r.to),
            text_to_speech(settings).map(|r| r.to),
        ]
        .map(|to| to.map(Self))
    }

    /// Asks the server for its models: whether it answers, takes the key and has this one. A
    /// server that has no such list is fine as long as it answers.
    pub fn look(&self) -> Result<(), Problem> {
        let to = &self.0;
        #[cfg(feature = "dev-console")]
        if crate::health::pretend::broken(to.part) {
            return Err(Problem::NoAnswer { server: to.provider.clone() });
        }
        let never = || false;
        let headers = to.headers_with(&[("Accept", "application/json"), ("Accept-Encoding", "identity")]);
        let reach = http::Reach::Configured(to.certificate);
        let mut response = match http::get(&to.url, "/models", &headers, to.timeout.min(LOOK_TIMEOUT), reach, &never) {
            Ok(response) => response,
            // Asked about on the web page when a request meets it (`Api::post`).
            Err(e) if e.is::<http::CertificateChanged>() => return Ok(()),
            Err(e) => {
                log::warn!("{}: {e:#}", to.label);
                return Err(Problem::NoAnswer { server: to.provider.clone() });
            }
        };
        to.trust_first(&response);
        match response.status {
            200..=299 if !to.model.is_empty() => {
                let listed = response.text(MODELS_MAX, &never).ok().and_then(|answer| lists_model(&answer, &to.model));
                match listed {
                    Some(false) => Err(Problem::ModelMissing { server: to.provider.clone(), model: to.model.clone() }),
                    _ => Ok(()),
                }
            }
            404 => Ok(()),
            status => Problem::from_status(status, &to.provider, &to.model).map_or(Ok(()), Err),
        }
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

/// A request body, and whether its connection is worth keeping.
enum Payload<'a> {
    /// Sent over the connection kept for chat requests (`http::post_kept`).
    Kept(&'a [u8]),
    /// Sent over a connection of its own.
    Once(&'a mut dyn BodySource),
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
        Self::asking(settings, language(Part::Chat, settings.chat()?)?)
    }

    /// With the quick checks' model (the chat model unless one is set).
    pub fn for_checks(settings: &Settings) -> Option<Self> {
        Self::asking(settings, language(Part::Checks, settings.checks()?)?)
    }

    fn asking(settings: &Settings, chat: Role<LanguageModel>) -> Option<Self> {
        Some(Self {
            chat,
            speech_to_text: speech_to_text(settings),
            text_to_speech: text_to_speech(settings),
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

    /// Connects to the chat model's server ahead of the question (`http::warm`).
    pub fn warm(&self) {
        http::warm(self.chat.to.url.clone(), self.chat.to.certificate);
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

    /// The language model's context window in tokens, when the settings say.
    pub fn context_window(&self) -> Option<u32> {
        self.chat.model.context_window.map(|window| window.tokens())
    }

    pub fn speech_to_text_label(&self) -> &str {
        self.speech_to_text.as_ref().map_or("no speech-to-text model", |r| r.to.label.as_str())
    }

    pub fn text_to_speech_label(&self) -> &str {
        self.text_to_speech.as_ref().map_or("no text-to-speech model", |r| r.to.label.as_str())
    }

    fn post(&self, to: &Connection, path: &str, content_type: &str, payload: Payload<'_>) -> Result<Body> {
        #[cfg(feature = "dev-console")]
        if crate::health::pretend::broken(to.part) {
            crate::health::asked(to.part, Err(Problem::NoAnswer { server: to.provider.clone() }));
            return Err(anyhow!("{} is made to fail (/fail)", to.label));
        }
        let timeout = to.timeout;
        let headers = to.headers_with(&[("Content-Type", content_type), ("Accept-Encoding", "identity")]);
        let sent = match payload {
            Payload::Kept(body) => http::post_kept(&to.url, path, &headers, body, timeout, to.certificate, &self.cancel),
            Payload::Once(body) => http::post_from(&to.url, path, &headers, body, timeout, to.certificate, &self.cancel),
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(e) => {
                if let Some(changed) = e.downcast_ref::<http::CertificateChanged>() {
                    crate::certificates::changed(&to.provider, &to.server, changed.presented);
                    return Err(anyhow!(
                        "{} presented a different certificate than the trusted one; accept it on the web page (Settings) if you changed it",
                        to.label
                    ));
                }
                if !(self.cancel)() {
                    crate::health::asked(to.part, Err(Problem::NoAnswer { server: to.provider.clone() }));
                }
                return Err(e);
            }
        };
        to.trust_first(&response);
        if !(200..300).contains(&response.status) {
            if let Some(problem) = Problem::from_status(response.status, &to.provider, &to.model) {
                crate::health::asked(to.part, Err(problem));
            }
            let detail = response.text(300, &self.cancel).unwrap_or_default();
            let message = format!("{}{path} returned {}: {detail}", to.base, response.status);
            return Err(HttpStatus { status: response.status, message }.into());
        }
        crate::health::asked(to.part, Ok(()));
        Ok(response)
    }

    /// Speech to text: 16 kHz mono samples to a transcript (an utterance, up to 30 s). The samples
    /// are sent as they are, a piece at a time: a long utterance is close to 1 MB, and a copy of
    /// it may find no block of PSRAM that big.
    pub fn transcribe(&self, samples: &[i16]) -> Result<String> {
        let fields: Vec<FormPart<'_>> = transcription_fields(self.speech_to_text_model()?).collect();
        let boundary = boundary();
        let (head, tail) = multipart_around_wav("file", "utterance.wav", samples.len(), STT_RATE, &fields, &boundary);
        self.transcription(&boundary, &mut SamplesBody { head, samples, tail })
    }

    /// Speech to text for `samples` samples from `start` of a 16 kHz mono WAV file on the card (a
    /// capture's audio, which may still be growing): streamed from the file as it is sent, so a
    /// long piece costs a few KB of memory rather than three copies of itself.
    pub fn transcribe_file(&self, file: &Path, start: u64, samples: usize) -> Result<String> {
        let audio = File::open(file).with_context(|| format!("opening {}", file.display()))?;
        let from = WAV_HEADER_BYTES as u64 + start * 2;
        let bytes = samples * 2;
        let on_card = audio.metadata()?.len();
        if on_card < from + bytes as u64 {
            anyhow::bail!("{} has {on_card} bytes, short of this piece's end ({})", file.display(), from + bytes as u64);
        }
        let fields: Vec<FormPart<'_>> = transcription_fields(self.speech_to_text_model()?).collect();
        let boundary = boundary();
        let (head, tail) = multipart_around_wav("file", "utterance.wav", samples, STT_RATE, &fields, &boundary);
        let started = Instant::now();
        let mut body = FileBody { head, audio, from, bytes, tail, reading: Duration::ZERO, sending: Duration::ZERO };
        let text = self.transcription(&boundary, &mut body);
        log::info!(
            "speech to text: {} KB from the card read in {} ms, sent in {} ms, answered after {} ms",
            bytes / 1024,
            body.reading.as_millis(),
            body.sending.as_millis(),
            started.elapsed().as_millis()
        );
        text
    }

    fn speech_to_text_model(&self) -> Result<&Role<SpeechToTextModel>> {
        self.speech_to_text.as_ref().ok_or_else(|| anyhow!("no speech-to-text model is set"))
    }

    /// Sends a transcription request's multipart `body`; the transcript.
    fn transcription(&self, boundary: &str, body: &mut dyn BodySource) -> Result<String> {
        let role = self.speech_to_text_model()?;
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let mut response = self.post(&role.to, "/audio/transcriptions", &content_type, Payload::Once(body))?;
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
        if let Ok(body) = &answer {
            self.count(voice_core::usage::Used::of_answer(request.len(), body));
        }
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

    /// A streamed chat completion's whole text (`voice_core::chat::build_request`), without any
    /// `<think>` block: for long answers, which would wait out the timeout if not streamed (the
    /// timeout is then per piece of the stream). Up to `max` bytes.
    pub fn chat_text(&self, request: &str, max: usize) -> Result<String> {
        let started = std::time::Instant::now();
        let mut response = self.chat(request)?;
        let (mut sse, mut chat, mut think) = (SseParser::default(), ChatStream::default(), ThinkFilter::default());
        let (mut text, mut reasoning, mut failed) = (String::new(), String::new(), None);
        let mut buf = vec![0u8; 1024];
        while !chat.done() && failed.is_none() {
            let n = response.read(&mut buf, &self.cancel)?;
            if n == 0 {
                break;
            }
            sse.feed(&buf[..n], &mut |data| match chat.feed(data) {
                Ok(delta) => {
                    text.push_str(&think.push(&delta.content));
                    reasoning.push_str(&delta.reasoning);
                }
                Err(e) => failed = Some(e),
            });
            if text.len() > max {
                anyhow::bail!("the answer is longer than {max} bytes");
            }
        }
        text.push_str(&think.finish());
        let usage = self.count_usage(chat.usage_or_estimate(request.len()));
        self.log("reply", || {
            serde_json::json!({
                "ms": started.elapsed().as_millis() as u64,
                "content": text,
                "reasoning": (!reasoning.is_empty()).then_some(&reasoning),
                "finish_reason": chat.finish_reason(),
                "usage": usage,
                "error": failed,
            })
        });
        match failed {
            Some(e) => Err(anyhow!("the answer stream failed: {e}")),
            None => Ok(text),
        }
    }

    /// Adds an answer's tokens to the day's count for this model.
    fn count(&self, used: voice_core::usage::Used) {
        crate::usage::record(self.chat.model.name.as_str(), used);
    }

    /// Counts a streamed answer's `usage` (`ChatStream::usage_or_estimate`) and hands it back
    /// for the chat log.
    pub fn count_usage(&self, usage: serde_json::Value) -> serde_json::Value {
        if let Some(used) = voice_core::usage::Used::from_usage(&usage) {
            self.count(used);
        }
        usage
    }

    /// Starts a streamed chat completion; the body is an event stream. (Saved chats get the
    /// request here and an error if it fails; the caller adds the reply it reads.)
    pub fn chat(&self, request: &str) -> Result<Body> {
        if let Some(log) = &self.log {
            log.request(&self.chat.to.label, request);
        }
        let response = self.post(&self.chat.to, "/chat/completions", "application/json", Payload::Kept(request.as_bytes()));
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
        self.post(&role.to, "/audio/speech", "application/json", Payload::Once(&mut request.to_string().as_bytes()))
    }
}

/// A multipart boundary no audio is likely to contain.
fn boundary() -> String {
    // SAFETY: hardware RNG.
    format!("w7c-{:08x}{:08x}", unsafe { sys::esp_random() }, unsafe { sys::esp_random() })
}

/// The form fields after the audio: the response format, and the model if one is named.
fn transcription_fields(role: &Role<SpeechToTextModel>) -> impl Iterator<Item = FormPart<'_>> {
    let model = role.model.model.as_ref().map(|m| FormPart { name: "model", value: m.as_str().as_bytes(), file: None });
    std::iter::once(FormPart { name: "response_format", value: b"json", file: None }).chain(model)
}

/// Bytes of audio sent per piece, made from samples in memory.
const SEND_CHUNK: usize = 4 * 1024;

/// A multipart body around samples in memory, made little-endian a piece at a time as it is sent.
struct SamplesBody<'a> {
    head: Vec<u8>,
    samples: &'a [i16],
    tail: Vec<u8>,
}

impl BodySource for SamplesBody<'_> {
    fn bytes(&self) -> usize {
        self.head.len() + self.samples.len() * 2 + self.tail.len()
    }

    fn send(&mut self, send: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        send(&self.head)?;
        let mut chunk = Vec::with_capacity(SEND_CHUNK);
        for piece in self.samples.chunks(SEND_CHUNK / 2) {
            chunk.clear();
            chunk.extend(piece.iter().flat_map(|s| s.to_le_bytes()));
            send(&chunk)?;
        }
        send(&self.tail)
    }
}

/// Bytes of audio read from the card at a time, into internal RAM.
const CARD_CHUNK: usize = 8 * 1024;
/// The card's sector size: reads start on a sector so the SD driver reads straight into the buffer.
const SECTOR: u64 = 512;

/// A multipart body around audio read from a file as it is sent.
struct FileBody {
    head: Vec<u8>,
    audio: File,
    /// Where the audio starts in the file, and its length.
    from: u64,
    bytes: usize,
    tail: Vec<u8>,
    /// Time spent reading the card, and sending the whole body (reading included).
    reading: Duration,
    sending: Duration,
}

impl BodySource for FileBody {
    fn bytes(&self) -> usize {
        self.head.len() + self.bytes + self.tail.len()
    }

    fn send(&mut self, send: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let started = Instant::now();
        send(&self.head)?;
        let mut buf = sdcard::DmaBuffer::up_to(CARD_CHUNK)?;
        let end = self.from + self.bytes as u64;
        let mut at = self.from / SECTOR * SECTOR;
        self.audio.seek(SeekFrom::Start(at))?;
        while at < end {
            let len = (end - at).min(buf.len() as u64) as usize;
            let read = Instant::now();
            self.audio.read_exact(&mut buf.as_mut()[..len]).context("reading the audio from the card")?;
            self.reading += read.elapsed();
            // The first read starts up to a sector before the audio.
            let skip = self.from.saturating_sub(at) as usize;
            send(&buf.as_mut()[skip..len])?;
            at += len as u64;
        }
        send(&self.tail)?;
        self.sending = started.elapsed();
        Ok(())
    }
}
