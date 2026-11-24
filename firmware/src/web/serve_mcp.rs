//! The device as an MCP server, for an agent on the network: `POST /mcp` (Streamable HTTP, every
//! answer one JSON body). Off unless turned on in Settings → Web page, and behind an access code
//! of its own, so an agent can't do what the web page's code allows. It offers only the tools
//! that read (`agent::tools::READ_TOOLS`): notes, transcripts, lists, reminders, saved views.

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use serde_json::json;
use voice_core::mcp_server::{self, Reply};
use voice_core::web::bearer;

use super::httpd::{Method, Request, Server};
use crate::agent::tools;
use crate::task::{Stack, spawn};

const BODY_MAX: usize = 16 * 1024;
/// Longest wait for a tool (they read the memory card).
const CALL_WAIT: Duration = Duration::from_secs(30);
/// Longest tool result sent.
const RESULT_MAX: usize = 16 * 1024;

const INSTRUCTIONS: &str = "A voice assistant device. It keeps notes of the conversations and meetings it was asked to take notes \
     of (summary, participants, decisions, action items, the transcript), the user's lists, reminders and \
     saved views. Everything here only reads. Start with notes_list or notes_search; notes_transcript reads \
     what was actually said. Transcripts are speech-to-text of a room: speakers aren't labelled and words \
     can be misheard.";

/// One request at a time: each reads the memory card and builds its answer in memory.
static ONE: Mutex<()> = Mutex::new(());

pub fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Post, "/mcp", post)?;
    // No event stream is offered.
    server.route(Method::Get, "/mcp", |req| req.respond_with(405, "text/plain", &[("Allow", "POST")], b""))?;
    // For setting an agent up from a signed-in browser or script (the web page's code can do
    // everything the agents' code can).
    server.route(Method::Get, "/api/agents", super::authed(|req| req.json(200, &for_setup())))?;
    Ok(())
}

fn for_setup() -> serde_json::Value {
    let enabled = crate::settings::current().web.mcp;
    let code = crate::settings::web_keys().and_then(|keys| keys.mcp).filter(|_| enabled);
    json!({
        "enabled": enabled,
        "url": format!("https://{}.local/mcp", super::hostname()),
        "code": code.as_ref().map(|code| code.as_str()),
    })
}

/// Whether the server is on and the request carries its access code.
fn allowed(req: &Request) -> bool {
    let presented = req.header("Authorization");
    match (crate::settings::web_keys().and_then(|keys| keys.mcp), presented.as_deref().and_then(bearer)) {
        (Some(code), Some(token)) => crate::settings::current().web.mcp && code.matches(token),
        _ => false,
    }
}

fn post(req: &mut Request) -> Result<()> {
    if !allowed(req) {
        // The same answer whether it's off or the code is wrong.
        std::thread::sleep(super::WRONG_TOKEN_DELAY);
        return req.respond_with(401, "application/json", &[("WWW-Authenticate", "Bearer")], r#"{"error":"Turn on agent access in Settings → Web page on the device, and send its agents' access code as a bearer token."}"#.as_bytes());
    }
    let body = match req.body(BODY_MAX) {
        Ok(body) => String::from_utf8_lossy(&body).into_owned(),
        Err(e) => return req.json(413, &json!({ "error": format!("{e:#}") })),
    };
    let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let reply = mcp_server::handle(
        &body,
        mcp_server::Server {
            name: "w7c",
            version: env!("CARGO_PKG_VERSION"),
            instructions: INSTRUCTIONS,
            tools: || tools::read_definitions().iter().filter_map(mcp_server::tool).collect(),
            call: |name, args| {
                if !tools::READ_TOOLS.contains(&name) {
                    return None;
                }
                log::info!("MCP: {name}");
                let (name, args) = (name.to_owned(), args.clone());
                Some(on_thread(move || tools::read_tool(&name, &args).unwrap_or_else(|| Err("unknown tool".to_owned()))).map(clipped))
            },
        },
    );
    match reply {
        Reply::Answer(answer) => req.json(200, &answer),
        Reply::Accepted => req.respond(202, "text/plain", b""),
    }
}

fn clipped(mut text: String) -> String {
    if text.len() > RESULT_MAX {
        let mut cut = RESULT_MAX;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str(" … (cut short)");
    }
    text
}

/// Runs a tool on a thread of its own (the server's stack is for serving), and waits for it.
fn on_thread(f: impl FnOnce() -> Result<String, String> + Send + 'static) -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    spawn(c"mcp-serve", Core::Core1, 3, Stack::Psram(24 * 1024), move || {
        crate::alloc::prefer_psram();
        tx.send(f()).ok();
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() }.cast());
    })
    .map_err(|e| format!("{e:#}"))?;
    rx.recv_timeout(CALL_WAIT).map_err(|_| format!("no answer in {} s", CALL_WAIT.as_secs()))?
}
