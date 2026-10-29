//! Shared server state: engines, LLM client, history, canned clips and live sessions.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::audio::DOWNLINK_RATE;
use crate::audio::codec::DownlinkEncoder;
use crate::audio::resample::resample;
use crate::config::{ConversationConfig, GatewayConfig, LlmConfig, ServerConfig};
use crate::history::HistoryStore;
use crate::llm::LlmClient;
use crate::stt::SttHost;
use crate::text::normalize_transcript;
use crate::tts::{SynthesisOptions, TtsHost, VoiceCatalog};
use crate::vad::SegmenterFactory;

pub struct Engines {
    pub stt: SttHost,
    pub tts: TtsHost,
    pub segmenter: SegmenterFactory,
}

/// A pre-synthesized line, ready to stream.
#[derive(Clone)]
pub struct Clip {
    pub text: String,
    pub frames: Arc<[Bytes]>,
}

pub struct Clips {
    pub greeting: Option<Clip>,
    pub llm_error: Clip,
    pub no_answer: Clip,
}

/// What the OpenAI-compatible gateway needs beyond the engines.
pub struct GatewayState {
    pub cfg: GatewayConfig,
    /// Voices the TTS backend offers, for validating requests before they are queued.
    pub voices: VoiceCatalog,
    /// Client for the upstream LLM endpoint (no total timeout: responses may be long streams).
    pub http: reqwest::Client,
    /// Upstream base URL with a trailing slash, so relative paths keep its `/v1` prefix.
    pub upstream: url::Url,
    pub upstream_key: Option<String>,
}

pub struct AppState {
    pub server: ServerConfig,
    pub gateway: GatewayState,
    pub conversation: ConversationConfig,
    pub engines: Engines,
    pub llm: LlmClient,
    pub history: HistoryStore,
    pub clips: Clips,
    ignore: Vec<String>,
    sessions: Mutex<HashMap<String, (u64, CancellationToken)>>,
    next_session: AtomicU64,
}

/// Identifies a session registration so only its owner can remove it.
pub struct SessionTicket {
    pub id: u64,
    /// Cancelled when a newer connection from the same device replaces this one.
    pub replaced: CancellationToken,
}

impl AppState {
    pub async fn new(
        server: ServerConfig,
        conversation: ConversationConfig,
        llm: LlmConfig,
        gateway: GatewayConfig,
        engines: Engines,
    ) -> anyhow::Result<Arc<Self>> {
        let voices = engines.tts.run(|e| e.voices()).await?;
        let mut upstream = llm.base_url.clone();
        if !upstream.path().ends_with('/') {
            upstream.set_path(&format!("{}/", upstream.path()));
        }
        let gateway = GatewayState {
            cfg: gateway,
            voices,
            http: reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(5)).build()?,
            upstream,
            upstream_key: llm.api_key.as_ref().map(|k| k.to_string()),
        };
        let synth = |text: String| synthesize_clip(&engines.tts, text);
        let greeting = match &conversation.greeting {
            Some(g) => Some(synth(g.to_string()).await.context("synthesizing the greeting")?),
            None => None,
        };
        let clips = Clips {
            greeting,
            llm_error: synth(conversation.llm_error_line.to_string()).await?,
            no_answer: synth(conversation.no_answer_line.to_string()).await?,
        };
        let ignore = conversation.ignore_transcripts.iter().map(|s| normalize_transcript(s)).collect();
        Ok(Arc::new(Self {
            gateway,
            history: HistoryStore::new(conversation.history_turns, conversation.history_ttl),
            llm: LlmClient::new(llm)?,
            server,
            conversation,
            engines,
            clips,
            ignore,
            sessions: Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(1),
        }))
    }

    /// Transcripts too short or on the ignore list are treated as noise.
    pub fn is_noise(&self, transcript: &str) -> bool {
        let norm = normalize_transcript(transcript);
        norm.chars().filter(|c| c.is_alphanumeric()).count() < 2 || self.ignore.contains(&norm)
    }

    /// Register a connection, replacing (cancelling) any older one from the same device.
    pub fn register_session(&self, device: &str) -> SessionTicket {
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let replaced = CancellationToken::new();
        let previous = self.sessions.lock().unwrap().insert(device.to_string(), (id, replaced.clone()));
        if let Some((_, old)) = previous {
            old.cancel();
        }
        SessionTicket { id, replaced }
    }

    pub fn unregister_session(&self, device: &str, ticket: &SessionTicket) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.get(device).is_some_and(|(id, _)| *id == ticket.id) {
            sessions.remove(device);
        }
    }
}

/// Synthesize `text` and encode it as downlink Opus frames.
pub async fn synthesize_clip(tts: &TtsHost, text: String) -> anyhow::Result<Clip> {
    let input = text.clone();
    let speech = tts.run(move |engine| engine.synthesize(&input, &SynthesisOptions::default())).await??;
    let pcm = resample(&speech.samples, speech.sample_rate, DOWNLINK_RATE);
    let frames = DownlinkEncoder::new()?.encode(&pcm)?;
    Ok(Clip { text, frames: frames.into() })
}
