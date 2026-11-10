//! Everything under `/v1` that the gateway doesn't serve itself goes to the upstream
//! OpenAI-compatible endpoint. Responses (including SSE) are streamed through untouched.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName};
use axum::response::Response;
use tracing::warn;

use super::ApiError;
use crate::state::AppState;

/// Headers that describe one hop, or that the proxy sets itself.
fn forwardable(name: &HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "host" | "authorization" | "content-length" | "connection" | "keep-alive" | "proxy-authorization"
            | "te" | "trailer" | "transfer-encoding" | "upgrade"
    )
}

fn copy_headers(from: &HeaderMap, to: &mut HeaderMap) {
    for (name, value) in from {
        if forwardable(name) {
            to.append(name.clone(), value.clone());
        }
    }
}

pub async fn handler(State(state): State<Arc<AppState>>, req: Request) -> Result<Response, ApiError> {
    let gw = &state.gateway;
    let (parts, body) = req.into_parts();
    // Request bodies (chat messages, embeddings input) are small; buffering them lets the
    // upstream see a Content-Length, which some servers require.
    let limit = gw.cfg.max_upload_mb as usize * 1024 * 1024;
    let body = to_bytes(body, limit).await.map_err(|_| ApiError::too_large("request body too large"))?;

    // Nested under /v1, so the path here is relative to the upstream base URL.
    let mut url = gw
        .upstream
        .join(parts.uri.path().trim_start_matches('/'))
        .map_err(|e| ApiError::invalid(format!("bad path: {e}")))?;
    // A path can be a whole URL ("/v1/http://other.host/…") or climb out ("/v1/../admin"):
    // joined, it must still be under the upstream's base, which is where the key may go.
    if url.origin() != gw.upstream.origin() || !url.path().starts_with(gw.upstream.path()) {
        return Err(ApiError::invalid("bad path: not under the upstream's base URL"));
    }
    url.set_query(parts.uri.query());

    let mut headers = HeaderMap::new();
    copy_headers(&parts.headers, &mut headers);
    let mut upstream = gw.http.request(parts.method, url.clone()).headers(headers).body(body);
    if let Some(key) = &gw.upstream_key {
        upstream = upstream.bearer_auth(key);
    }
    let resp = upstream.send().await.map_err(|e| {
        warn!("proxying to {url}: {e}");
        ApiError::upstream(format!("the upstream model server is unreachable: {e}"))
    })?;

    let mut out = Response::builder().status(resp.status());
    if let Some(h) = out.headers_mut() {
        // Bytes pass through raw, so Content-Encoding stays accurate.
        copy_headers(resp.headers(), h);
    }
    out.body(Body::from_stream(resp.bytes_stream()))
        .map_err(|e| ApiError::internal(format!("building response: {e}")))
}
