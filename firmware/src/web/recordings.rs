//! Recordings over the web page: the list, downloads, deleting, starting and stopping.
//!
//! Downloads use short-lived tickets so the browser can fetch a file with a plain link (and
//! resume it with `Range`) without the access code ever appearing in a URL: the page asks for a
//! ticket with its token, then navigates to `/dl/<ticket>/<file>`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::sys;
use serde_json::{Value, json};
use voice_core::capture::{PageFrom, SessionKind};
use voice_core::web::{RangeRequest, RecordingId, parse_range};

use super::httpd::{Method, Request, Server};
use super::authed;
use crate::board::sdcard;
use crate::capture::{self, RecordingFile};

/// How long a download ticket works (long enough to resume a stalled download).
const TICKET_LIFE: Duration = Duration::from_secs(10 * 60);
const MAX_TICKETS: usize = 16;
/// Bytes read from the card and sent per step.
const CHUNK: usize = 8 * 1024;

struct Ticket {
    value: String,
    id: RecordingId,
    expires: Instant,
}

static TICKETS: Mutex<Vec<Ticket>> = Mutex::new(Vec::new());

pub fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Get, "/api/recordings", authed(get_recordings))?;
    server.route(Method::Post, "/api/recordings/*", authed(post_recording))?;
    server.route(Method::Delete, "/api/recordings/*", authed(|req| {
        let Some(id) = recording_id(req.path()) else { return req.json(404, &json!({ "error": "no such recording" })) };
        match capture::delete(&id) {
            Ok(()) => req.json(200, &json!({ "ok": true })),
            Err(e) => req.json(409, &json!({ "error": format!("{e:#}") })),
        }
    }))?;
    server.route(Method::Post, "/api/capture", authed(post_capture))?;
    server.route(Method::Get, "/dl/*", download)?;
    Ok(())
}

/// Recordings on a page, unless the query says otherwise.
const PAGE: usize = 25;

/// `GET /api/recordings[?older_than=<id>][&limit=<1–50>][&notes=1]`: a page of the recordings,
/// newest first, with `older` (the `older_than` of the next page, or null at the oldest). With
/// `notes=1`, only the ones with notes or a transcript that aren't running.
fn get_recordings(req: &mut Request) -> Result<()> {
    let from = match req.query("older_than") {
        None => PageFrom::Newest,
        Some(id) => match RecordingId::parse(&id) {
            Some(id) => PageFrom::OlderThan(id),
            None => return req.json(400, &json!({ "error": "older_than must be a recording's id" })),
        },
    };
    let limit = match req.query("limit") {
        None => PAGE,
        Some(n) => match n.parse::<usize>() {
            Ok(n) => n.clamp(1, capture::LIST_MAX),
            Err(_) => return req.json(400, &json!({ "error": format!("limit must be a number from 1 to {}", capture::LIST_MAX) })),
        },
    };
    let notes_only = req.query("notes").is_some_and(|v| v == "1");
    match capture::list(&from, limit, notes_only) {
        Ok(list) => req.json(200, &list),
        Err(e) => req.json(500, &json!({ "error": format!("{e:#}") })),
    }
}

/// The id in `/api/recordings/<id>[/...]`.
fn recording_id(path: &str) -> Option<RecordingId> {
    let rest = path.strip_prefix("/api/recordings/")?;
    RecordingId::parse(rest.split('/').next()?)
}

/// `POST /api/recordings/<id>/ticket`: a download ticket for that recording.
fn post_recording(req: &mut Request) -> Result<()> {
    let path = req.path().to_owned();
    let (Some(id), true) = (recording_id(&path), path.ends_with("/ticket")) else {
        return req.json(404, &json!({ "error": "not found" }));
    };
    if !capture::dir(&id).exists() {
        return req.json(404, &json!({ "error": "no such recording" }));
    }
    let mut bytes = [0u8; 16];
    // SAFETY: fills `bytes` from the hardware RNG.
    unsafe { sys::esp_fill_random(bytes.as_mut_ptr().cast(), bytes.len()) };
    let value: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut tickets = TICKETS.lock().expect("tickets lock");
    let now = Instant::now();
    tickets.retain(|t| t.expires > now);
    if tickets.len() >= MAX_TICKETS {
        tickets.remove(0);
    }
    tickets.push(Ticket { value: value.clone(), id, expires: now + TICKET_LIFE });
    drop(tickets);
    req.json(200, &json!({ "ticket": value, "expires_s": TICKET_LIFE.as_secs() }))
}

/// `{action: "start", kind: "recording" | "notes", title?, keep_audio?}` or `{action: "stop"}`.
fn post_capture(req: &mut Request) -> Result<()> {
    let body = req.body(1024)?;
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let result = match request["action"].as_str() {
        Some("start") => {
            let kind = match request["kind"].as_str() {
                Some("notes") => SessionKind::Notes,
                _ => SessionKind::Recording,
            };
            let keep_audio = request["keep_audio"].as_bool().unwrap_or(true);
            capture::start(kind, request["title"].as_str(), keep_audio)
        }
        Some("stop") => capture::stop(),
        _ => return req.json(400, &json!({ "error": "action must be \"start\" or \"stop\"" })),
    };
    match result {
        Ok(meta) => req.json(200, &json!({ "ok": true, "meta": meta })),
        Err(e) => req.json(409, &json!({ "error": format!("{e:#}") })),
    }
}

/// `GET /dl/<ticket>/<file>`: a recording's file, with `Range` support.
fn download(req: &mut Request) -> Result<()> {
    let path = req.path().to_owned();
    let mut parts = path.trim_start_matches("/dl/").splitn(2, '/');
    let (Some(ticket), Some(name)) = (parts.next(), parts.next()) else {
        return req.json(404, &json!({ "error": "not found" }));
    };
    let id = {
        let tickets = TICKETS.lock().expect("tickets lock");
        tickets.iter().find(|t| t.value == ticket && t.expires > Instant::now()).map(|t| t.id.clone())
    };
    let Some(id) = id else {
        return req.json(403, &json!({ "error": "this download link has expired; start it again from the page" }));
    };
    let Some(file) = RecordingFile::from_name(name) else {
        return req.json(404, &json!({ "error": "no such file" }));
    };
    if file == RecordingFile::Audio && capture::active_id().as_deref() == Some(id.as_str()) {
        return req.json(409, &json!({ "error": "still recording; stop it to download the audio" }));
    }
    let Ok(mut f) = File::open(capture::path(&id, file)) else {
        return req.json(404, &json!({ "error": "this recording has no such file" }));
    };
    let len = f.metadata()?.len();
    let disposition = format!("attachment; filename=\"{}-{}\"", id.as_str(), file.name());
    let common = [
        ("Content-Type", file.content_type()),
        ("Content-Disposition", disposition.as_str()),
        ("Accept-Ranges", "bytes"),
        ("Cache-Control", "no-store"),
    ];
    let (start, end) = match parse_range(req.header("Range").as_deref(), len) {
        RangeRequest::Unsatisfiable => {
            let range = format!("bytes */{len}");
            return req.respond_with(416, "text/plain", &[("Content-Range", &range)], b"");
        }
        RangeRequest::Full => {
            req.start_raw(200, &common, len)?;
            (0, len.saturating_sub(1))
        }
        RangeRequest::Part { start, end } => {
            let range = format!("bytes {start}-{end}/{len}");
            let mut headers = common.to_vec();
            headers.push(("Content-Range", &range));
            req.start_raw(206, &headers, end - start + 1)?;
            (start, end)
        }
    };
    if len == 0 {
        return Ok(());
    }
    f.seek(SeekFrom::Start(start))?;
    let mut left = end - start + 1;
    // DMA-capable internal RAM: the SD driver reads whole runs of sectors into it, where a PSRAM
    // buffer would make it read one 512-byte sector per transfer (about 4x slower).
    let mut buf = sdcard::DmaBuffer::up_to(CHUNK)?;
    while left > 0 {
        let want = (left as usize).min(buf.len());
        let n = f.read(&mut buf.as_mut()[..want])?;
        if n == 0 {
            anyhow::bail!("the file ended early");
        }
        req.send_raw(&buf.as_mut()[..n])?;
        left -= n as u64;
    }
    Ok(())
}
