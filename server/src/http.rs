//! HTTP routes: OTA config, the device WebSocket and a health check.

use std::sync::Arc;

use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tracing::warn;

use crate::ota;
use crate::session;
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router {
    let mut router = Router::new();
    if state.gateway.cfg.enabled {
        router = router.nest("/v1", crate::gateway::router(state.clone()));
    }
    router
        .route("/xiaozhi/ota/", get(ota::handler).post(ota::handler))
        .route("/xiaozhi/ota", get(ota::handler).post(ota::handler))
        .route(ota::WS_PATH, get(websocket))
        .route(ota::WS_PATH.trim_end_matches('/'), get(websocket))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(state)
}

async fn websocket(State(state): State<Arc<AppState>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let device = get("device-id").or_else(|| get("client-id")).unwrap_or("unknown").to_string();

    if let Some(token) = &state.server.device_token {
        let expected = format!("Bearer {token}");
        if get(header::AUTHORIZATION.as_str()) != Some(expected.as_str()) {
            warn!(%device, "rejected: bad or missing token");
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let allowed = &state.server.allowed_device_ids;
    if !allowed.is_empty() && !allowed.iter().any(|a| a.eq_ignore_ascii_case(&device)) {
        warn!(%device, "rejected: not in allowed_device_ids");
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(move |socket| session::run(state, socket, device))
}
