//! Shared harness for integration tests: fake speech engines, a stub OpenAI-compatible LLM, and
//! a server on an ephemeral port.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::{Value, json};

use xiaozhi_local_server::config::{Config, defaults, with_override};
use xiaozhi_local_server::engine::EngineHost;
use xiaozhi_local_server::state::{AppState, Engines};
use xiaozhi_local_server::stt::{SpeechToText, TranscribeOptions};
use xiaozhi_local_server::tts::{Speech, SynthesisOptions, TextToSpeech, VoiceCatalog};
use xiaozhi_local_server::vad::{Segmenter, VadEvent};

pub struct FixedStt;
impl SpeechToText for FixedStt {
    fn transcribe(&mut self, _: &[f32], _: u32, _: &TranscribeOptions) -> anyhow::Result<String> {
        Ok("what time is it".into())
    }
}

/// 0.3 s of tone per sentence, after an optional delay (to observe streaming).
pub struct ToneTts {
    pub delay: Duration,
}

impl TextToSpeech for ToneTts {
    fn synthesize(&mut self, _: &str, _: &SynthesisOptions) -> anyhow::Result<Speech> {
        std::thread::sleep(self.delay);
        Ok(Speech { samples: tone(24_000, 0.3), sample_rate: 24_000 })
    }

    fn voices(&self) -> VoiceCatalog {
        VoiceCatalog::Known(vec!["af_heart".into()])
    }
}

/// Speech is anything loud; an utterance ends after 300 ms of quiet.
#[derive(Default)]
pub struct EnergySegmenter {
    buf: Vec<f32>,
    speaking: bool,
    quiet: usize,
}

impl Segmenter for EnergySegmenter {
    fn push(&mut self, pcm: &[f32]) -> Vec<VadEvent> {
        let rms = (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
        let mut events = Vec::new();
        if rms > 0.05 {
            if !self.speaking {
                self.speaking = true;
                events.push(VadEvent::SpeechStarted);
            }
            self.quiet = 0;
            self.buf.extend_from_slice(pcm);
        } else if self.speaking {
            self.buf.extend_from_slice(pcm);
            self.quiet += pcm.len();
            if self.quiet >= 4800 {
                self.speaking = false;
                events.push(VadEvent::Utterance(std::mem::take(&mut self.buf)));
            }
        }
        events
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

pub fn tone(rate: u32, secs: f32) -> Vec<f32> {
    (0..(rate as f32 * secs) as usize)
        .map(|i| 0.3 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / rate as f32).sin())
        .collect()
}

pub fn sse(sentences: &[&str]) -> String {
    let mut body = String::from("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n");
    for s in sentences {
        body += &format!("data: {}\n\n", json!({"choices": [{"delta": {"content": format!("{s} ")}}]}));
    }
    body + "data: [DONE]\n\n"
}

/// Serves `/v1/models` and a streamed `/v1/chat/completions` reply.
pub async fn stub_llm(sentences: Vec<&'static str>) -> SocketAddr {
    let body = sse(&sentences);
    let app = Router::new()
        .route("/v1/models", get(|| async { axum::Json(json!({"data": [{"id": "stub"}]})) }))
        .route(
            "/v1/chat/completions",
            post(move || {
                let body = body.clone();
                async move { ([("content-type", "text/event-stream")], body).into_response() }
            }),
        );
    serve(app).await
}

pub async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

pub fn fake_engines(tts_delay: Duration) -> Engines {
    Engines {
        stt: EngineHost::spawn("stt", 1, || Ok(Box::new(FixedStt) as Box<dyn SpeechToText>)).unwrap(),
        tts: EngineHost::spawn("tts", 1, move || Ok(Box::new(ToneTts { delay: tts_delay }) as Box<dyn TextToSpeech>))
            .unwrap(),
        segmenter: Arc::new(|| Ok(Box::new(EnergySegmenter::default()) as Box<dyn Segmenter>)),
    }
}

pub async fn start_server(llm_url: String, overrides: &[(&str, Value)]) -> SocketAddr {
    start_server_with(llm_url, overrides, fake_engines(Duration::ZERO)).await
}

pub async fn start_server_with(llm_url: String, overrides: &[(&str, Value)], engines: Engines) -> SocketAddr {
    let mut f = with_override(defaults(), "llm.base_url", llm_url);
    f = with_override(f, "llm.model", "stub");
    f = with_override(f, "conversation.post_tts_guard", "0ms");
    for (k, v) in overrides {
        f = with_override(f, k, v.clone());
    }
    let cfg: Config = f.extract().unwrap();
    let state = AppState::new(cfg.server, cfg.conversation, cfg.llm, cfg.gateway, engines).await.unwrap();
    serve(xiaozhi_local_server::http::router(state)).await
}
