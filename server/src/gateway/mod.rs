//! OpenAI-compatible gateway under `/v1`: speech endpoints served by the local engines, the
//! model list merged with the upstream LLM's, and everything else proxied to the upstream.

mod error;
mod models;
mod proxy;
mod speech;
mod transcribe;

use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

pub use error::ApiError;

use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let max_bytes = state.gateway.cfg.max_upload_mb as usize * 1024 * 1024;
    Router::new()
        .route("/audio/transcriptions", post(transcribe::handler))
        .route("/audio/speech", post(speech::handler))
        .route("/models", get(models::handler))
        .fallback(proxy::handler)
        .layer(DefaultBodyLimit::max(max_bytes))
        .layer(middleware::from_fn_with_state(state, require_api_key))
}

async fn require_api_key(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if let Some(key) = &state.gateway.cfg.api_key {
        let presented = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), key.as_str().as_bytes()) {
            return ApiError::unauthorized().into_response();
        }
    }
    next.run(req).await
}

/// Compares without short-circuiting on the first differing byte.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn constant_time_eq_compares_whole_strings() {
        assert!(super::constant_time_eq(b"secret", b"secret"));
        assert!(!super::constant_time_eq(b"secret", b"secreT"));
        assert!(!super::constant_time_eq(b"secret", b"secret!"));
        assert!(!super::constant_time_eq(b"", b"x"));
    }
}
