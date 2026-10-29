//! `POST /v1/audio/speech` (JSON, OpenAI-compatible). Long input is synthesized sentence by
//! sentence and streamed, so the first audio arrives after the first sentence.

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use super::ApiError;
use crate::audio::DOWNLINK_RATE;
use crate::audio::container::{Mp3Writer, OggOpusWriter, pcm_s16le, wav_bytes};
use crate::audio::resample::resample;
use crate::config::Speed;
use crate::state::AppState;
use crate::text::{SentenceSplitter, clean_for_speech};
use crate::tts::{SynthesisOptions, VoiceChoice};

#[derive(Deserialize)]
pub struct SpeechRequest {
    #[serde(default)]
    model: Option<String>,
    input: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    response_format: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
    #[serde(default)]
    stream_format: Option<String>,
    // `instructions` and anything else are ignored.
}

#[derive(Clone, Copy)]
enum Format {
    Mp3,
    Opus,
    Wav,
    Pcm,
}

impl Format {
    fn parse(value: Option<&str>) -> Result<Self, ApiError> {
        match value.unwrap_or("mp3") {
            "mp3" => Ok(Self::Mp3),
            "opus" => Ok(Self::Opus),
            "wav" => Ok(Self::Wav),
            "pcm" => Ok(Self::Pcm),
            other => Err(ApiError::invalid_param(
                "response_format",
                format!("unsupported response_format {other:?}; use mp3, opus, wav or pcm"),
            )),
        }
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
            Self::Wav => "audio/wav",
            Self::Pcm => "audio/pcm",
        }
    }
}

/// Incremental encoders for the streamed formats.
enum StreamEncoder {
    Mp3(Mp3Writer),
    Opus(OggOpusWriter),
    Pcm,
}

impl StreamEncoder {
    fn new(format: Format) -> anyhow::Result<Self> {
        Ok(match format {
            Format::Mp3 => Self::Mp3(Mp3Writer::new()?),
            Format::Opus => Self::Opus(OggOpusWriter::new()?),
            Format::Pcm | Format::Wav => Self::Pcm,
        })
    }

    fn push(&mut self, pcm: &[f32]) -> anyhow::Result<Bytes> {
        match self {
            Self::Mp3(w) => w.push(pcm),
            Self::Opus(w) => w.push(pcm),
            Self::Pcm => Ok(Bytes::from(pcm_s16le(pcm))),
        }
    }

    fn finish(self) -> anyhow::Result<Bytes> {
        match self {
            Self::Mp3(w) => w.finish(),
            Self::Opus(w) => w.finish(),
            Self::Pcm => Ok(Bytes::new()),
        }
    }
}

/// Validated request, ready to synthesize.
struct Job {
    sentences: Vec<String>,
    options: SynthesisOptions,
    format: Format,
}

fn validate(state: &AppState, req: SpeechRequest) -> Result<Job, ApiError> {
    let gw = &state.gateway;
    if let Some(model) = &req.model
        && model != gw.cfg.tts_model.as_str()
    {
        debug!(%model, "speech requested for another model id; serving it anyway");
    }
    if req.stream_format.as_deref().is_some_and(|f| f != "audio") {
        return Err(ApiError::invalid_param("stream_format", "only stream_format \"audio\" is supported"));
    }
    let format = Format::parse(req.response_format.as_deref())?;
    let chars = req.input.chars().count();
    if chars > gw.cfg.max_speech_chars {
        return Err(ApiError::invalid_param(
            "input",
            format!("input is {chars} characters; the limit is {}", gw.cfg.max_speech_chars),
        ));
    }
    let voice = match req.voice.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => gw.voices.resolve(v).map_err(|e| ApiError::invalid_param("voice", e))?,
        None => VoiceChoice::Default,
    };
    let speed = match req.speed {
        Some(s) => Some(Speed::new(s).ok_or_else(|| ApiError::invalid_param("speed", "speed must be between 0.25 and 4.0"))?),
        None => None,
    };

    let mut splitter = SentenceSplitter::default();
    let mut pieces = splitter.push(&req.input);
    pieces.extend(splitter.finish());
    let sentences: Vec<String> = pieces.iter().filter_map(|p| clean_for_speech(p)).map(|s| s.text).collect();
    if sentences.is_empty() {
        return Err(ApiError::invalid_param("input", "input has nothing to speak"));
    }
    Ok(Job { sentences, options: SynthesisOptions { voice, speed }, format })
}

pub async fn handler(
    State(state): State<Arc<AppState>>,
    body: Result<Json<SpeechRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(req) = body.map_err(|e| ApiError::invalid(e.body_text()))?;
    let job = validate(&state, req)?;
    let content_type = job.format.content_type();

    if let Format::Wav = job.format {
        let mut all = Vec::new();
        for sentence in job.sentences {
            match synthesize(&state, sentence, job.options.clone()).await {
                Ok(pcm) => all.extend(pcm),
                Err(e) => warn!("speech: skipping a sentence: {e:#}"),
            }
        }
        if all.is_empty() {
            return Err(ApiError::internal("speech synthesis failed"));
        }
        let wav = wav_bytes(&all, DOWNLINK_RATE).map_err(|e| ApiError::internal(format!("{e:#}")))?;
        return Ok(([(header::CONTENT_TYPE, content_type)], wav).into_response());
    }

    // Stream: a producer synthesizes and encodes sentence by sentence; a closed channel (client
    // gone) stops it at the next sentence.
    let (tx, mut rx) = mpsc::channel::<Bytes>(4);
    let producer_state = state.clone();
    tokio::spawn(async move {
        let mut encoder = match StreamEncoder::new(job.format) {
            Ok(e) => e,
            Err(e) => {
                warn!("speech: creating encoder: {e:#}");
                return;
            }
        };
        let mut sent_any = false;
        for sentence in job.sentences {
            let pcm = match synthesize(&producer_state, sentence, job.options.clone()).await {
                Ok(pcm) => pcm,
                Err(e) => {
                    warn!("speech: skipping a sentence: {e:#}");
                    continue;
                }
            };
            let chunk = match encoder.push(&pcm) {
                Ok(c) => c,
                Err(e) => {
                    warn!("speech: encoding: {e:#}");
                    return;
                }
            };
            if !chunk.is_empty() {
                if tx.send(chunk).await.is_err() {
                    debug!("speech: client went away");
                    return;
                }
                sent_any = true;
            }
        }
        // Nothing was synthesized: close without output so the handler reports an error.
        if sent_any && let Ok(tail) = encoder.finish() {
            let _ = tx.send(tail).await;
        }
    });

    // Wait for the first chunk so a total failure can still become an error status.
    let Some(first) = rx.recv().await else {
        return Err(ApiError::internal("speech synthesis failed"));
    };
    let rest = stream::poll_fn(move |cx| rx.poll_recv(cx));
    let body = stream::iter([first]).chain(rest).map(Ok::<_, std::convert::Infallible>);
    Ok(([(header::CONTENT_TYPE, content_type)], Body::from_stream(body)).into_response())
}

/// One sentence, resampled to the output rate.
async fn synthesize(state: &AppState, sentence: String, options: SynthesisOptions) -> anyhow::Result<Vec<f32>> {
    let speech = state.engines.tts.run(move |e| e.synthesize(&sentence, &options)).await??;
    Ok(resample(&speech.samples, speech.sample_rate, DOWNLINK_RATE))
}
