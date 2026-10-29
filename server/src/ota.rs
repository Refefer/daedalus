//! The OTA "check version" endpoint. Devices call it at boot; the reply tells them where the
//! WebSocket server is. It deliberately has no `activation`, `mqtt` or `firmware` sections,
//! so devices skip activation, use WebSocket, and never upgrade from here.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use chrono::{DateTime, Local};
use serde_json::{Value, json};
use tracing::info;

use crate::state::AppState;

pub const WS_PATH: &str = "/xiaozhi/v1/";

pub async fn handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Json<Value>, (StatusCode, String)> {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    info!(device = get("device-id"), agent = get("user-agent"), "OTA check");

    let ws_url = match &state.server.public_ws_url {
        Some(url) => url.to_string(),
        None => {
            let host = get(header::HOST.as_str());
            if host.is_empty() {
                return Err((StatusCode::BAD_REQUEST, "no Host header; set server.public_ws_url".into()));
            }
            format!("ws://{host}{WS_PATH}")
        }
    };
    let token = state.server.device_token.as_ref().map(|t| t.as_str()).unwrap_or("");
    Ok(Json(response(&ws_url, token, Local::now())))
}

pub fn response(ws_url: &str, token: &str, now: DateTime<Local>) -> Value {
    json!({
        "server_time": {
            "timestamp": now.timestamp_millis(),
            "timezone_offset": now.offset().local_minus_utc() / 60,
        },
        "websocket": {
            "url": ws_url,
            "token": token,
            "version": 1,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_websocket_and_time_sections() {
        let v = response("ws://h:1/xiaozhi/v1/", "", Local::now());
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&"server_time") && keys.contains(&"websocket"));
        assert_eq!(v["websocket"]["version"], 1);
        assert_eq!(v["websocket"]["url"], "ws://h:1/xiaozhi/v1/");
        assert!(v["server_time"]["timestamp"].as_i64().unwrap() > 1_700_000_000_000);
    }
}
