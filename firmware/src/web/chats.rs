//! Saved chats (debug mode, `crate::chatlog`) over the web page: the list, a file, deleting.

use std::fs::File;
use std::io::Read;

use anyhow::Result;
use serde_json::json;

use super::authed;
use super::httpd::{Method, Request, Server};
use crate::chatlog;

/// Bytes read from the card and sent per step.
const CHUNK: usize = 4 * 1024;

pub fn routes(server: &mut Server) -> Result<()> {
    // `/api/chats` and `/api/chats/<name>`.
    server.route(Method::Get, "/api/chats*", authed(get))?;
    server.route(Method::Delete, "/api/chats*", authed(delete))?;
    Ok(())
}

/// The file name in `/api/chats/<name>`; `Ok(None)` for `/api/chats` itself.
fn name(path: &str) -> Result<Option<&str>, ()> {
    match path.strip_prefix("/api/chats") {
        Some("" | "/") => Ok(None),
        Some(rest) => rest.strip_prefix('/').map(Some).ok_or(()),
        None => Err(()),
    }
}

/// `GET /api/chats`: `{saving, files: [{name, bytes}]}`, newest first. `GET /api/chats/<name>`:
/// that file.
fn get(req: &mut Request) -> Result<()> {
    let path = req.path().to_owned();
    match name(&path) {
        Err(()) => req.json(404, &json!({ "error": "not found" })),
        Ok(None) => match chatlog::list() {
            Ok(files) => {
                let files: Vec<_> = files.iter().rev().map(|(name, bytes)| json!({ "name": name, "bytes": bytes })).collect();
                req.json(200, &json!({ "saving": chatlog::enabled(), "files": files }))
            }
            Err(e) => req.json(409, &json!({ "saving": false, "files": [], "error": format!("{e:#}") })),
        },
        Ok(Some(name)) => {
            let Some(file) = chatlog::path(name) else { return req.json(404, &json!({ "error": "no such chat file" })) };
            let mut f = File::open(file)?;
            let len = f.metadata()?.len();
            let disposition = format!("attachment; filename=\"{name}\"");
            req.start_raw(
                200,
                &[
                    ("Content-Type", "application/x-ndjson"),
                    ("Content-Disposition", &disposition),
                    ("Cache-Control", "no-store"),
                ],
                len,
            )?;
            // The file may still be growing: send exactly the length announced.
            let mut left = len;
            let mut buf = vec![0u8; CHUNK];
            while left > 0 {
                let want = (left as usize).min(CHUNK);
                let n = f.read(&mut buf[..want])?;
                if n == 0 {
                    anyhow::bail!("the file ended early");
                }
                req.send_raw(&buf[..n])?;
                left -= n as u64;
            }
            Ok(())
        }
    }
}

/// `DELETE /api/chats` (all of them) or `DELETE /api/chats/<name>`.
fn delete(req: &mut Request) -> Result<()> {
    let path = req.path().to_owned();
    let Ok(name) = name(&path) else { return req.json(404, &json!({ "error": "not found" })) };
    match chatlog::delete(name) {
        Ok(deleted) => req.json(200, &json!({ "ok": true, "deleted": deleted })),
        Err(e) => req.json(409, &json!({ "error": format!("{e:#}") })),
    }
}
