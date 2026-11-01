//! OAuth sign-in for MCP servers that use it (Settings → MCP servers → OAuth client ID), from the
//! web page's Tools tab: discovery from the server (RFC 9728, then RFC 8414 / OpenID), the device
//! grant where the provider allows it, else signing in in a browser and pasting back the address
//! it ends on (`voice_core::oauth`). Access tokens are renewed before they expire.
//!
//! Tokens are stored in NVS by `crate::settings` (one JSON blob, by server name), never in the
//! settings document, the web page or the logs.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use serde::{Deserialize, Serialize};
use voice_core::http::Url;
use voice_core::oauth::{self as flow, DeviceStart, Endpoints, TokenAnswer, Tokens};
use voice_core::settings::{McpAuth, McpServer, OAuthClient};

use crate::agent::http::{self, Cancel, Reach};
use crate::task::{Stack, spawn};

/// Where the browser is sent after signing in, for the paste-back flow; register it with the
/// provider. Nothing listens there: the owner copies the address the browser ends on.
pub const REDIRECT_URI: &str = "http://localhost:8765/";
const TIMEOUT: Duration = Duration::from_secs(20);
/// An access token this close to expiring is renewed first (or within the last quarter of a
/// shorter lifetime).
const RENEW_BEFORE: i64 = 120;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Stored {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Unix time the access token expires.
    #[serde(default)]
    expires_at: Option<i64>,
    /// Seconds it lasted when issued.
    #[serde(default)]
    lifetime: Option<i64>,
    token_endpoint: String,
}

/// A sign-in in progress.
enum Flow {
    Paste { state: String, verifier: String, endpoints: Endpoints },
    Device { start: DeviceStart, started: Instant, error: Option<String> },
}

static FLOWS: Mutex<BTreeMap<String, Flow>> = Mutex::new(BTreeMap::new());

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn random(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    // SAFETY: fills our buffer from the hardware RNG.
    unsafe { sys::esp_fill_random(bytes.as_mut_ptr().cast(), bytes.len()) };
    flow::random_token(&bytes)
}

fn load() -> BTreeMap<String, Stored> {
    crate::settings::oauth_tokens().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

fn save(all: &BTreeMap<String, Stored>) {
    crate::settings::set_oauth_tokens(serde_json::to_string(all).expect("tokens serialise"));
}

fn server(name: &str) -> Result<(McpServer, OAuthClient)> {
    let server = crate::settings::current()
        .mcp
        .iter()
        .find(|s| s.name.as_str() == name)
        .cloned()
        .ok_or_else(|| anyhow!("there is no MCP server named {name:?}"))?;
    match &server.auth {
        McpAuth::OAuth(client) => {
            let client = client.clone();
            Ok((server, client))
        }
        _ => bail!("{name} doesn't use OAuth (set its OAuth client ID in Settings → MCP servers)"),
    }
}

fn get_text(url: &str) -> Result<(u16, String)> {
    let parsed = Url::parse(url).map_err(|e| anyhow!(e))?;
    let mut response = http::get(&parsed, "", &[("Accept", "application/json")], TIMEOUT, Reach::Configured(http::Certificate::Checked), &|| false)?;
    let body = response.text(64 * 1024, &|| false)?;
    Ok((response.status, body))
}

fn post_form(url: &str, body: &str) -> Result<(u16, String)> {
    let parsed = Url::parse(url).map_err(|e| anyhow!(e))?;
    let headers = [("Content-Type", "application/x-www-form-urlencoded"), ("Accept", "application/json")];
    let mut response = http::post(&parsed, "", &headers, body.as_bytes(), TIMEOUT, http::Certificate::Checked, &|| false)?;
    let text = response.text(64 * 1024, &|| false)?;
    Ok((response.status, text))
}

/// Where the server's provider takes requests: its protected-resource metadata names the
/// authorization server, whose metadata names the endpoints.
fn discover(server: &McpServer) -> Result<Endpoints> {
    let resource = flow::protected_resource_url(server.url.as_str()).ok_or_else(|| anyhow!("bad server URL"))?;
    let (status, body) = get_text(&resource)?;
    if !(200..300).contains(&status) {
        bail!("{} doesn't publish where to sign in ({status} from {resource})", server.name.as_str());
    }
    let issuer = flow::parse_protected_resource(&body).map_err(|e| anyhow!(e))?;
    for url in flow::metadata_urls(&issuer) {
        if let Ok((200..=299, body)) = get_text(&url) {
            return flow::parse_metadata(&body).map_err(|e| anyhow!(e));
        }
    }
    bail!("{issuer} doesn't publish its endpoints")
}

/// How the owner continues a sign-in.
pub enum Started {
    /// Open `url`, sign in, and paste back the address the browser ends on.
    Paste { url: String },
    /// Enter `user_code` at `verification_uri` (or open `complete`) on any device.
    Device { user_code: String, verification_uri: String, complete: Option<String> },
}

/// Starts signing in to `name`.
pub fn start(name: &str) -> Result<Started> {
    let (server, client) = server(name)?;
    let endpoints = discover(&server)?;
    let scopes: Vec<&str> = client.scopes.as_ref().map(|s| s.as_str().split(' ').collect()).unwrap_or_default();
    if let Some(device) = &endpoints.device_authorization {
        let (status, body) = post_form(device, &flow::device_request(client.client_id.as_str(), &scopes))?;
        match flow::parse_device_start(&body) {
            Ok(start) if (200..300).contains(&status) => {
                let started = Started::Device {
                    user_code: start.user_code.clone(),
                    verification_uri: start.verification_uri.clone(),
                    complete: start.verification_uri_complete.clone(),
                };
                FLOWS.lock().expect("flows").insert(name.to_owned(), Flow::Device { start: start.clone(), started: Instant::now(), error: None });
                let (owned, token) = (name.to_owned(), endpoints.token.clone());
                spawn(c"oauth-poll", Core::Core1, 3, Stack::Psram(20 * 1024), move || {
                    crate::alloc::prefer_psram();
                    poll_device(&owned, &client, &token, &start);
                    // SAFETY: plain query of the running task, which is about to end.
                    crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
                })?;
                return Ok(started);
            }
            // Some providers refuse the device grant for these scopes (Google's calendar ones):
            // sign in in a browser instead.
            _ => log::info!("OAuth {name}: no device grant ({status}); using a browser sign-in"),
        }
    }
    let (state, verifier) = (random(16), random(32));
    let url = flow::authorize_url(&endpoints, client.client_id.as_str(), REDIRECT_URI, &scopes, &state, &flow::pkce_challenge(&verifier))
        .ok_or_else(|| anyhow!("{name}'s provider has no sign-in page"))?;
    FLOWS.lock().expect("flows").insert(name.to_owned(), Flow::Paste { state, verifier, endpoints });
    Ok(Started::Paste { url })
}

fn poll_device(name: &str, client: &OAuthClient, token_endpoint: &str, start: &DeviceStart) {
    let mut interval = Duration::from_secs(start.interval);
    let deadline = Instant::now() + Duration::from_secs(start.expires_in);
    let body = flow::device_poll_request(&start.device_code, client.client_id.as_str(), client.client_secret.as_ref().map(|s| s.as_str()));
    let set_error = |error: String| {
        if let Some(Flow::Device { error: e, .. }) = FLOWS.lock().expect("flows").get_mut(name) {
            *e = Some(error);
        }
    };
    while Instant::now() < deadline {
        std::thread::sleep(interval);
        if !matches!(FLOWS.lock().expect("flows").get(name), Some(Flow::Device { .. })) {
            return; // replaced or cancelled
        }
        let answer = post_form(token_endpoint, &body).map_err(|e| format!("{e:#}")).and_then(|(_, b)| flow::parse_token_answer(&b));
        match answer {
            Ok(TokenAnswer::Pending) => {}
            Ok(TokenAnswer::SlowDown) => interval += Duration::from_secs(5),
            Ok(TokenAnswer::Granted(tokens)) => {
                keep(name, tokens, token_endpoint);
                FLOWS.lock().expect("flows").remove(name);
                log::info!("OAuth {name}: signed in");
                return;
            }
            Ok(TokenAnswer::Refused(why)) => return set_error(why),
            Err(e) => log::warn!("OAuth {name}: polling: {e}"),
        }
    }
    set_error("the code expired; start again".into());
}

fn keep(name: &str, tokens: Tokens, token_endpoint: &str) {
    let mut all = load();
    let previous = all.remove(name);
    all.insert(
        name.to_owned(),
        Stored {
            access_token: tokens.access_token,
            // A renewal may not send a new refresh token: keep the old one.
            refresh_token: tokens.refresh_token.or_else(|| previous.and_then(|p| p.refresh_token)),
            expires_at: tokens.expires_in.map(|s| now() + s as i64),
            lifetime: tokens.expires_in.map(|s| s as i64),
            token_endpoint: token_endpoint.to_owned(),
        },
    );
    save(&all);
}

/// Finishes a browser sign-in with the address the browser ended on.
pub fn finish(name: &str, pasted: &str) -> Result<()> {
    let (_, client) = server(name)?;
    let flow = FLOWS.lock().expect("flows").remove(name);
    let Some(Flow::Paste { state, verifier, endpoints }) = flow else { bail!("start signing in first") };
    let code = match flow::parse_redirect(pasted, &state) {
        Ok(code) => code,
        Err(e) => {
            FLOWS.lock().expect("flows").insert(name.to_owned(), Flow::Paste { state, verifier, endpoints });
            bail!(e);
        }
    };
    let body = flow::code_request(&code, &verifier, client.client_id.as_str(), client.client_secret.as_ref().map(|s| s.as_str()), REDIRECT_URI);
    let (_, answer) = post_form(&endpoints.token, &body)?;
    match flow::parse_token_answer(&answer).map_err(|e| anyhow!(e))? {
        TokenAnswer::Granted(tokens) => {
            keep(name, tokens, &endpoints.token);
            log::info!("OAuth {name}: signed in");
            Ok(())
        }
        TokenAnswer::Refused(why) => bail!("the provider refused: {why}"),
        _ => bail!("the provider didn't answer with a token"),
    }
}

/// Forgets `name`'s tokens.
pub fn sign_out(name: &str) {
    let mut all = load();
    if all.remove(name).is_some() {
        save(&all);
    }
    FLOWS.lock().expect("flows").remove(name);
}

/// The sign-in state, for the web page: signed in (and until when), a code to enter, or an error.
pub fn status(name: &str) -> serde_json::Value {
    let stored = load().remove(name);
    let pending = match FLOWS.lock().expect("flows").get(name) {
        Some(Flow::Device { start, started, error }) => serde_json::json!({
            "kind": "device",
            "user_code": start.user_code,
            "verification_uri": start.verification_uri,
            "complete": start.verification_uri_complete,
            "seconds_left": start.expires_in.saturating_sub(started.elapsed().as_secs()),
            "error": error,
        }),
        Some(Flow::Paste { .. }) => serde_json::json!({ "kind": "paste" }),
        None => serde_json::Value::Null,
    };
    serde_json::json!({
        "signed_in": stored.as_ref().is_some_and(|s| s.refresh_token.is_some() || s.expires_at.is_none_or(|e| e > now())),
        "renews": stored.as_ref().is_some_and(|s| s.refresh_token.is_some()),
        "pending": pending,
        "redirect_uri": REDIRECT_URI,
    })
}

/// A current access token for `name`, renewed first when it is about to expire.
pub fn access_token(name: &str, client: &OAuthClient, _cancel: Cancel<'_>) -> Result<String> {
    let mut all = load();
    let stored = all.get(name).cloned().ok_or_else(|| anyhow!("{name} needs signing in on the web page's Tools tab"))?;
    let margin = stored.lifetime.map_or(RENEW_BEFORE, |l| RENEW_BEFORE.min(l / 4));
    if stored.expires_at.is_none_or(|e| e - margin > now()) {
        return Ok(stored.access_token);
    }
    let refresh = stored.refresh_token.clone().ok_or_else(|| anyhow!("{name}'s sign-in expired; sign in again on the Tools tab"))?;
    let scopes: Vec<&str> = client.scopes.as_ref().map(|s| s.as_str().split(' ').collect()).unwrap_or_default();
    let body = flow::refresh_request(&refresh, client.client_id.as_str(), client.client_secret.as_ref().map(|s| s.as_str()), &scopes);
    let (_, answer) = post_form(&stored.token_endpoint, &body).context("renewing the sign-in")?;
    match flow::parse_token_answer(&answer).map_err(|e| anyhow!(e))? {
        TokenAnswer::Granted(tokens) => {
            let token = tokens.access_token.clone();
            keep(name, tokens, &stored.token_endpoint);
            log::info!("OAuth {name}: access renewed");
            Ok(token)
        }
        TokenAnswer::Refused(why) => {
            all.remove(name);
            save(&all);
            bail!("{name}'s sign-in was refused ({why}); sign in again on the Tools tab")
        }
        _ => bail!("{name}'s provider didn't renew the sign-in"),
    }
}

/// The server refused the access token (401): renew it at the next request.
pub fn expire(name: &str) {
    let mut all = load();
    if let Some(stored) = all.get_mut(name) {
        stored.expires_at = Some(0);
        save(&all);
    }
}
