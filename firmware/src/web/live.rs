//! Live programs on the web page (the Tools tab): what each shows, its tools and hosts, how its
//! last run went, and pause, resume, run now and delete.

use anyhow::Result;
use serde_json::{Value, json};
use voice_core::live::{Level, Placement};

use super::authed;
use super::httpd::{Method, Request, Server};

pub fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Get, "/api/live", authed(|req| req.json(200, &programs())))?;
    server.route(Method::Post, "/api/live/*", authed(post_action))?;
    Ok(())
}

fn programs() -> Value {
    let list: Vec<Value> = crate::live::list()
        .into_iter()
        .map(|p| {
            let log = crate::live::log_tail(&p.id, 12).unwrap_or_default();
            let script = crate::live::draft_of(&p.id).ok().map(|(draft, _)| draft.script.as_str().to_owned());
            json!({
                "id": p.id,
                "name": p.name,
                "purpose": p.purpose,
                "schedule": p.schedule,
                "every_minutes": p.every_minutes,
                "at": p.at,
                "on_wake": p.on_wake,
                "attention": p.attention,
                "placement": if p.placement == Placement::Home { "home" } else { "card" },
                "place": p.place,
                "level": if p.level == Level::Unrestricted { "unrestricted" } else { "restricted" },
                "enabled": p.enabled,
                "last": p.last,
                "needs_permission": p.needs_permission,
                "tools": p.tools,
                "hosts": p.hosts,
                "usage": p.usage.map(|u| json!({ "today": crate::usage::spent_json(&u.today), "kept": crate::usage::spent_json(&u.kept) })),
                "log": log,
                "script": script,
            })
        })
        .collect();
    json!({ "programs": list })
}

/// `{action: "pause" | "resume" | "run" | "delete"}`.
fn post_action(req: &mut Request) -> Result<()> {
    let id = req.path().trim_start_matches("/api/live/").to_owned();
    let body = req.body(1024).unwrap_or_default();
    let action = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v.get("action").and_then(Value::as_str).map(str::to_owned));
    let result = match action.as_deref() {
        Some("pause") => crate::live::set_enabled(&id, false),
        Some("resume") => crate::live::set_enabled(&id, true),
        Some("run") => crate::live::run_now(&id),
        Some("delete") => crate::live::delete(&id),
        _ => return req.json(400, &json!({ "ok": false, "error": "action must be pause, resume, run or delete" })),
    };
    match result {
        Ok(name) => {
            log::info!("live {name}: {} from the web page", action.unwrap_or_default());
            req.json(200, &json!({ "ok": true }))
        }
        Err(e) => req.json(400, &json!({ "ok": false, "error": format!("{e:#}") })),
    }
}
