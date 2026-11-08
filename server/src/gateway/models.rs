use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};
use tracing::warn;

use crate::state::AppState;

/// The upstream LLM's models plus the speech models this gateway serves. The speech entries are
/// listed even when the upstream is unreachable.
pub async fn handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    let gw = &state.gateway;
    let mut data: Vec<Value> = match fetch_upstream(&state).await {
        Ok(list) => list,
        Err(e) => {
            warn!("listing upstream models: {e:#}");
            Vec::new()
        }
    };
    for id in [&gw.cfg.stt_model, &gw.cfg.tts_model] {
        data.push(json!({ "id": id.as_str(), "object": "model", "created": 0, "owned_by": "tincan" }));
    }
    Json(json!({ "object": "list", "data": data }))
}

async fn fetch_upstream(state: &AppState) -> anyhow::Result<Vec<Value>> {
    let gw = &state.gateway;
    let mut req = gw.http.get(gw.upstream.join("models")?).timeout(Duration::from_secs(5));
    if let Some(key) = &gw.upstream_key {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await?.error_for_status()?;
    let body: Value = resp.json().await?;
    Ok(body["data"].as_array().cloned().unwrap_or_default())
}
