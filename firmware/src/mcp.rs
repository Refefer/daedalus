//! MCP servers (Settings → MCP servers) as tool sources, over Streamable HTTP: a session per
//! server, its tool catalog cached, and the owner's approvals (`voice_core::mcp::ToolGrants`,
//! stored by `crate::settings`) deciding which tools the model sees.
//!
//! One lock per server keeps the agent and anything else from interleaving a session's requests.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use voice_core::http::Url;
use voice_core::mcp::{self, ToolInfo};
use voice_core::settings::{McpAuth, McpServer};

use crate::agent::http::{self, Cancel};

/// Longest wait for a server.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long a tool catalog is used before it is listed again.
const CATALOG_TTL: Duration = Duration::from_secs(10 * 60);
/// After a server fails, how long before it is tried again (so a turn doesn't wait on it each time).
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(120);
const MAX_BODY: usize = 512 * 1024;
const MAX_PAGES: usize = 8;
/// Longest tool result passed to the model.
pub const MAX_RESULT: usize = 4000;
/// Most connector tools offered to the model, and their schemas' total size, so a local model's
/// context isn't swamped.
pub const MAX_OFFERED: usize = 24;
pub const MAX_OFFERED_SCHEMA: usize = 12 * 1024;

struct Session {
    id: Option<String>,
    version: String,
}

struct Client {
    name: String,
    url: Url,
    auth: McpAuth,
    session: Option<Session>,
    next_id: u64,
    catalog: Option<(Vec<ToolInfo>, Instant)>,
    failed: Option<(String, Instant)>,
}

struct Entry {
    server: McpServer,
    client: Arc<Mutex<Client>>,
}

static CLIENTS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// The client for `server`, made again when its settings changed.
fn client(server: &McpServer) -> Result<Arc<Mutex<Client>>> {
    let mut clients = CLIENTS.lock().expect("mcp clients lock");
    if let Some(entry) = clients.iter().find(|e| e.server == *server) {
        return Ok(entry.client.clone());
    }
    clients.retain(|e| e.server.name != server.name);
    let url = Url::parse(server.url.as_str()).map_err(|e| anyhow!("{}: {e}", server.name.as_str()))?;
    let client = Arc::new(Mutex::new(Client {
        name: server.name.as_str().to_owned(),
        url,
        auth: server.auth.clone(),
        session: None,
        next_id: 1,
        catalog: None,
        failed: None,
    }));
    clients.push(Entry { server: server.clone(), client: client.clone() });
    Ok(client)
}

impl Client {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// POSTs one message; the status, media type, body and any session id the server assigned.
    fn exchange(&self, body: &str, cancel: Cancel<'_>) -> Result<(u16, Option<String>, String, Option<String>)> {
        let auth = match &self.auth {
            McpAuth::None => None,
            McpAuth::Bearer(token) => Some(format!("Bearer {}", token.as_str())),
            McpAuth::OAuth(client) => Some(format!("Bearer {}", crate::oauth::access_token(&self.name, client, cancel)?)),
        };
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Accept-Encoding", "identity"),
        ];
        if let Some(auth) = &auth {
            headers.push(("Authorization", auth));
        }
        if let Some(session) = &self.session {
            headers.push(("MCP-Protocol-Version", &session.version));
            if let Some(id) = &session.id {
                headers.push(("Mcp-Session-Id", id));
            }
        }
        let mut response = http::post(&self.url, "", &headers, body.as_bytes(), TIMEOUT, http::Certificate::Checked, cancel)?;
        let media = response.headers.media_type();
        let session = response.headers.mcp_session_id.clone();
        let text = response.text(MAX_BODY, cancel)?;
        Ok((response.status, media, text, session))
    }

    fn ensure_session(&mut self, cancel: Cancel<'_>) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        let id = self.next_id();
        let request = mcp::request(id, "initialize", mcp::initialize_params(env!("CARGO_PKG_VERSION")));
        let (mut status, mut media, mut text, mut session) = self.exchange(&request, cancel)?;
        if status == 401 && matches!(self.auth, McpAuth::OAuth(_)) {
            // The access token was refused: renew it and try once more.
            crate::oauth::expire(&self.name);
            (status, media, text, session) = self.exchange(&request, cancel)?;
        }
        check_status(&self.name, status, &text)?;
        let result = mcp::parse_response(media.as_deref(), &text, id)?;
        let version = result.get("protocolVersion").and_then(Value::as_str).unwrap_or(mcp::PROTOCOL_VERSION).to_owned();
        self.session = Some(Session { id: session, version: version.clone() });
        let (status, _, _, _) = self.exchange(&mcp::notification("notifications/initialized"), cancel)?;
        if !(200..300).contains(&status) {
            log::warn!("MCP {}: the initialized notification got {status}", self.name);
        }
        log::info!("MCP {}: session started (protocol {version})", self.name);
        Ok(())
    }

    fn rpc(&mut self, method: &str, params: Value, cancel: Cancel<'_>) -> Result<Value> {
        for attempt in 0..2 {
            self.ensure_session(cancel)?;
            let id = self.next_id();
            let (status, media, text, _) = self.exchange(&mcp::request(id, method, params.clone()), cancel)?;
            if status == 401 && matches!(self.auth, McpAuth::OAuth(_)) && attempt == 0 {
                crate::oauth::expire(&self.name);
                continue;
            }
            let had_session = self.session.as_ref().is_some_and(|s| s.id.is_some());
            if status == 404 && had_session && attempt == 0 {
                log::info!("MCP {}: the session expired; starting another", self.name);
                self.session = None;
                continue;
            }
            check_status(&self.name, status, &text)?;
            return Ok(mcp::parse_response(media.as_deref(), &text, id)?);
        }
        bail!("{}: the session keeps expiring", self.name)
    }

    fn list_tools(&mut self, cancel: Cancel<'_>) -> Result<Vec<ToolInfo>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = cursor.take().map_or_else(|| json!({}), |c| json!({ "cursor": c }));
            let (tools, next) = mcp::parse_tools(&self.rpc("tools/list", params, cancel)?)?;
            all.extend(tools);
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(all)
    }

    fn tools(&mut self, refresh: bool, cancel: Cancel<'_>) -> Result<Vec<ToolInfo>> {
        if !refresh {
            if let Some((tools, at)) = &self.catalog
                && at.elapsed() < CATALOG_TTL
            {
                return Ok(tools.clone());
            }
            if let Some((why, at)) = &self.failed
                && at.elapsed() < RETRY_AFTER_FAILURE
            {
                bail!("{why}");
            }
        }
        match self.list_tools(cancel) {
            Ok(tools) => {
                log::info!("MCP {}: {} tools", self.name, tools.len());
                self.catalog = Some((tools.clone(), Instant::now()));
                self.failed = None;
                Ok(tools)
            }
            Err(e) => {
                self.session = None;
                self.failed = Some((format!("{e:#}"), Instant::now()));
                Err(e)
            }
        }
    }
}

fn check_status(name: &str, status: u16, body: &str) -> Result<()> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => bail!("{name} refused the token ({status})"),
        _ => bail!("{name} answered {status}: {}", body.chars().take(200).collect::<String>()),
    }
}

fn server(name: &str) -> Result<McpServer> {
    crate::settings::current()
        .mcp
        .iter()
        .find(|s| s.name.as_str() == name)
        .cloned()
        .ok_or_else(|| anyhow!("there is no MCP server named {name:?}"))
}

/// A server's tools as listed now (from the cache unless `refresh`).
pub fn catalog(name: &str, refresh: bool, cancel: Cancel<'_>) -> Result<Vec<ToolInfo>> {
    let client = client(&server(name)?)?;
    let mut client = client.lock().expect("mcp client lock");
    client.tools(refresh, cancel)
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq)]
pub struct Offered {
    /// `<server>__<tool>`.
    pub name: String,
    pub server: String,
    pub tool: ToolInfo,
}

/// The approved tools of enabled servers whose definitions still match their approval, within
/// the offer budget. A server that can't be reached is skipped (and not asked again for a while).
pub fn offered(cancel: Cancel<'_>) -> Vec<Offered> {
    let settings = crate::settings::current();
    let grants = crate::settings::grants();
    let mut out = Vec::new();
    let mut schema_bytes = 0;
    for server in settings.mcp.iter().filter(|s| s.enabled) {
        let name = server.name.as_str();
        if grants.count_for(name) == 0 {
            continue;
        }
        let tools = match client(server).and_then(|c| c.lock().expect("mcp client lock").tools(false, cancel)) {
            Ok(tools) => tools,
            Err(e) => {
                log::warn!("MCP {name}: {e:#}");
                continue;
            }
        };
        for tool in tools {
            if !grants.allows(name, &tool) {
                if grants.get(name, &tool.name).is_some() {
                    log::warn!("MCP {name}: {} changed since it was approved; withheld", tool.name);
                }
                continue;
            }
            let Some(offered_name) = tool.offered_name(name) else { continue };
            let size = tool.input_schema.to_string().len() + tool.description.len();
            if out.len() >= MAX_OFFERED || schema_bytes + size > MAX_OFFERED_SCHEMA {
                log::warn!("MCP: more approved tools than fit; {offered_name} left out");
                continue;
            }
            schema_bytes += size;
            out.push(Offered { name: offered_name, server: name.to_owned(), tool });
        }
    }
    out
}

/// Calls an offered tool; its result as text for the model, and whether the tool said it failed.
pub fn call(offered: &Offered, arguments: Value, cancel: Cancel<'_>) -> Result<(String, bool)> {
    let client = client(&server(&offered.server)?)?;
    let mut client = client.lock().expect("mcp client lock");
    let started = Instant::now();
    let result = client.rpc("tools/call", json!({ "name": offered.tool.name, "arguments": arguments }), cancel)?;
    log::info!("MCP {}: {} answered in {} ms", offered.server, offered.tool.name, started.elapsed().as_millis());
    Ok(mcp::call_result_text(&result, MAX_RESULT))
}
