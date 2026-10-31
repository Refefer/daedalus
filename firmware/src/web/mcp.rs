//! The Tools tab: each MCP server's tools as it lists them now, and the owner's approvals. A tool
//! reaches the model only once approved here, and only while its definition is the one approved.
//!
//! Approving every tool at once needs the count the page showed (`confirm`), so a request that
//! didn't come from someone looking at the list can't approve tools wholesale.

use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use serde_json::{Value, json};
use voice_core::mcp::{Access, ToolInfo};
use voice_core::settings::McpAuth;

use super::authed;
use super::httpd::{Method, Request, Server};
use crate::task::{Stack, spawn};

/// Longest wait for a server's tool list.
const LIST_WAIT: Duration = Duration::from_secs(45);
const BODY_MAX: usize = 16 * 1024;

pub fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Get, "/api/mcp", authed(|req| req.json(200, &servers())))?;
    server.route(Method::Get, "/api/mcp/*", authed(get_tools))?;
    server.route(Method::Post, "/api/mcp/*", authed(post_approvals))?;
    Ok(())
}

/// `{action: "start"}`, `{action: "finish", pasted}` or `{action: "sign_out"}`. Runs on a thread
/// with room for TLS, like listing tools.
fn post_oauth(req: &mut Request, server: &str, posted: &Value) -> Result<()> {
    let action = posted.get("action").and_then(Value::as_str).unwrap_or_default().to_owned();
    let pasted = posted.get("pasted").and_then(Value::as_str).unwrap_or_default().to_owned();
    let owned = server.to_owned();
    let result = on_thread(move || -> Result<Value, String> {
        match action.as_str() {
            "start" => match crate::oauth::start(&owned).map_err(|e| format!("{e:#}"))? {
                crate::oauth::Started::Paste { url } => {
                    Ok(json!({ "kind": "paste", "url": url, "redirect_uri": crate::oauth::REDIRECT_URI }))
                }
                crate::oauth::Started::Device { user_code, verification_uri, complete } => {
                    Ok(json!({ "kind": "device", "user_code": user_code, "verification_uri": verification_uri, "complete": complete }))
                }
            },
            "finish" => crate::oauth::finish(&owned, &pasted).map(|()| json!({ "signed_in": true })).map_err(|e| format!("{e:#}")),
            "sign_out" => {
                crate::oauth::sign_out(&owned);
                Ok(json!({ "signed_in": false }))
            }
            _ => Err("action must be start, finish or sign_out".into()),
        }
    });
    match result {
        Ok(mut value) => {
            value["ok"] = true.into();
            req.json(200, &value)
        }
        Err(error) => req.json(400, &json!({ "ok": false, "error": error })),
    }
}

/// Runs `f` on a thread with a stack big enough for TLS, and waits for it.
fn on_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    spawn(c"mcp-web", Core::Core1, 3, Stack::Psram(20 * 1024), move || {
        crate::alloc::prefer_psram();
        tx.send(f()).ok();
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    })
    .map_err(|e| format!("{e:#}"))?;
    rx.recv_timeout(LIST_WAIT).map_err(|_| format!("no answer in {} s", LIST_WAIT.as_secs()))?
}

fn servers() -> Value {
    let settings = crate::settings::current();
    let grants = crate::settings::grants();
    let list: Vec<Value> = settings
        .mcp
        .iter()
        .map(|s| {
            let auth = match s.auth {
                McpAuth::None => "none",
                McpAuth::Bearer(_) => "token",
                McpAuth::OAuth(_) => "oauth",
            };
            json!({
                "name": s.name.as_str(),
                "url": s.url.as_str(),
                "enabled": s.enabled,
                "approved": grants.count_for(s.name.as_str()),
                "auth": auth,
                "oauth": (auth == "oauth").then(|| crate::oauth::status(s.name.as_str())),
            })
        })
        .collect();
    json!({ "servers": list })
}

fn server_name(req: &Request) -> String {
    req.path().trim_start_matches("/api/mcp/").trim_end_matches('/').to_owned()
}

/// Lists a server's tools (on a thread with room for TLS).
fn list(name: &str, refresh: bool) -> Result<Vec<ToolInfo>, String> {
    let owned = name.to_owned();
    on_thread(move || crate::mcp::catalog(&owned, refresh, &|| false).map_err(|e| format!("{e:#}")))
}

fn get_tools(req: &mut Request) -> Result<()> {
    let name = server_name(req);
    if let Some(server) = name.strip_suffix("/oauth") {
        return req.json(200, &crate::oauth::status(server));
    }
    let refresh = req.query("refresh").is_some();
    let tools = match list(&name, refresh) {
        Ok(tools) => tools,
        Err(error) => return req.json(502, &json!({ "server": name, "error": error })),
    };
    let grants = crate::settings::grants();
    let rows: Vec<Value> = tools
        .iter()
        .map(|t| {
            let state = match grants.get(&name, &t.name) {
                Some(a) if a.hash == t.hash() => "approved",
                Some(_) => "changed",
                None => "new",
            };
            json!({
                "name": t.name,
                "title": t.title,
                "description": t.description,
                "access": if t.access == Access::Read { "read" } else { "write" },
                "destructive": t.destructive,
                "state": state,
                "usable": t.offered_name(&name).is_some(),
            })
        })
        .collect();
    req.json(200, &json!({ "server": name, "tools": rows, "limit": crate::mcp::MAX_OFFERED }))
}

/// `{approve: [names], revoke: [names]}`, or `{all: true, confirm: <count>}`.
fn post_approvals(req: &mut Request) -> Result<()> {
    let name = server_name(req);
    let body = match req.body(BODY_MAX) {
        Ok(body) => body,
        Err(e) => return req.json(413, &json!({ "ok": false, "error": format!("{e:#}") })),
    };
    let Ok(posted) = serde_json::from_slice::<Value>(&body) else {
        return req.json(400, &json!({ "ok": false, "error": "not JSON" }));
    };
    if let Some(server) = name.strip_suffix("/oauth") {
        return post_oauth(req, server, &posted);
    }
    let tools = match list(&name, false) {
        Ok(tools) => tools,
        Err(error) => return req.json(502, &json!({ "ok": false, "error": error })),
    };
    let names = |key: &str| -> Vec<String> {
        posted.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
    };
    let approve: Vec<&ToolInfo> = if posted.get("all").and_then(Value::as_bool) == Some(true) {
        if posted.get("confirm").and_then(Value::as_u64) != Some(tools.len() as u64) {
            return req.json(
                409,
                &json!({ "ok": false, "error": "Approving every tool needs the count you confirmed; the list may have changed. Reload it." }),
            );
        }
        tools.iter().collect()
    } else {
        let wanted = names("approve");
        if let Some(unknown) = wanted.iter().find(|w| !tools.iter().any(|t| &t.name == *w)) {
            return req.json(400, &json!({ "ok": false, "error": format!("{name} has no tool {unknown:?} now") }));
        }
        tools.iter().filter(|t| wanted.contains(&t.name)).collect()
    };
    let revoke = names("revoke");
    let result = crate::settings::update_grants(|grants| -> Result<(), String> {
        for tool in &approve {
            grants.approve(&name, tool)?;
        }
        for tool in &revoke {
            grants.revoke(&name, tool);
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            log::info!("MCP {name}: {} approved, {} revoked on the web page", approve.len(), revoke.len());
            req.json(200, &json!({ "ok": true, "approved": crate::settings::grants().count_for(&name) }))
        }
        Err(error) => req.json(400, &json!({ "ok": false, "error": error })),
    }
}
