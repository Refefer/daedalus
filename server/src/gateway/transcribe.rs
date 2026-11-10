//! `POST /v1/audio/transcriptions` (multipart form, OpenAI-compatible).

use std::sync::Arc;

use axum::Json;
use axum::extract::multipart::MultipartError;
use axum::extract::{Multipart, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::json;
use tracing::debug;

use super::ApiError;
use crate::audio::STT_RATE;
use crate::audio::container::{TooLong, decode_upload_within};
use crate::audio::resample::resample;
use crate::state::AppState;
use crate::stt::TranscribeOptions;

enum Format {
    Json,
    Text,
    VerboseJson,
}

fn multipart_error(e: MultipartError) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::too_large("the uploaded file is too large")
    } else {
        ApiError::invalid(format!("invalid multipart form: {e}"))
    }
}

pub async fn handler(State(state): State<Arc<AppState>>, mut form: Multipart) -> Result<Response, ApiError> {
    let gw = &state.gateway;
    let mut file: Option<(Bytes, Option<String>)> = None;
    let mut language = None;
    let mut format = Format::Json;
    while let Some(field) = form.next_field().await.map_err(multipart_error)? {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                let filename = field.file_name().map(str::to_string);
                file = Some((field.bytes().await.map_err(multipart_error)?, filename));
            }
            "model" => {
                let model = field.text().await.map_err(multipart_error)?;
                if model != gw.cfg.stt_model.as_str() {
                    debug!(%model, "transcription requested for another model id; serving it anyway");
                }
            }
            "language" => {
                let value = field.text().await.map_err(multipart_error)?;
                language = Some(value.trim().to_string()).filter(|l| !l.is_empty());
            }
            "response_format" => {
                format = match field.text().await.map_err(multipart_error)?.as_str() {
                    "json" => Format::Json,
                    "text" => Format::Text,
                    "verbose_json" => Format::VerboseJson,
                    "srt" | "vtt" => {
                        return Err(ApiError::invalid_param(
                            "response_format",
                            "srt and vtt need timestamps, which this server doesn't produce; use json, text or verbose_json",
                        ));
                    }
                    other => return Err(ApiError::invalid_param("response_format", format!("unknown response_format {other:?}"))),
                };
            }
            "stream" => {
                let stream = field.text().await.map_err(multipart_error)?;
                if stream.trim() == "true" {
                    return Err(ApiError::invalid_param("stream", "streaming transcription is not supported"));
                }
            }
            // prompt, temperature, timestamp_granularities[], chunking_strategy, …
            _ => {}
        }
    }
    let (bytes, filename) = file.ok_or_else(|| ApiError::invalid_param("file", "a 'file' field is required"))?;

    let max_audio = gw.cfg.max_audio;
    let (pcm, duration) = tokio::task::spawn_blocking(move || {
        // The limit applies while decoding: nothing longer is decoded in full, or resampled.
        let decoded = decode_upload_within(&bytes, filename.as_deref(), max_audio)?;
        let duration = decoded.duration_secs();
        anyhow::Ok((resample(&decoded.samples, decoded.sample_rate, STT_RATE), duration))
    })
    .await
    .map_err(|e| ApiError::internal(format!("decoder task failed: {e}")))?
    .map_err(|e| match e.downcast_ref::<TooLong>() {
        Some(too_long) => ApiError::too_large(format!("{too_long}")),
        None => ApiError::invalid_param("file", format!("{e:#}")),
    })?;

    let options = TranscribeOptions { language: language.clone() };
    let text = state
        .engines
        .stt
        .run(move |e| e.transcribe(&pcm, STT_RATE, &options))
        .await
        .and_then(|r| r)
        .map_err(|e| ApiError::internal(format!("transcription failed: {e:#}")))?;

    Ok(match format {
        Format::Json => Json(json!({ "text": text })).into_response(),
        Format::Text => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        Format::VerboseJson => Json(json!({
            "task": "transcribe",
            "language": language.unwrap_or_else(|| "unknown".into()),
            "duration": duration,
            "text": text,
            "segments": [],
        }))
        .into_response(),
    })
}
