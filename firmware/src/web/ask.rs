//! Questions typed on the web page, answered on the page: nothing is spoken, nothing goes to the
//! device's transcript, and the voice agent, a recording and the note taker carry on undisturbed.
//!
//! One question at a time runs on the `ask` thread; the page polls for the answer as it streams
//! in (so the server's task isn't held for the whole answer). Each browser conversation keeps a
//! short history. The context is the live notes, a past recording's notes and transcript, or
//! nothing; either way the model can read the saved notes, lists, reminders and views with the
//! read-only tools (`agent::tools::READ_TOOLS`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use serde_json::{Value, json};
use voice_core::chat::{ChatStream, History, Message, Role, ToolCall, build_request};
use voice_core::prompt::time_line;
use voice_core::scene::Scene;
use voice_core::sse::SseParser;
use voice_core::text::ThinkFilter;
use voice_core::tool_markup::{MarkupFilter, recover};
use voice_core::web::RecordingId;
use w7c_ui::{UiEvent, UiHandle};

use super::authed;
use super::httpd::{Method, Request, Server};
use crate::agent::api::Api;
use crate::capture::{self, RecordingFile};
use crate::task::{Stack, spawn};

const MAX_QUESTION: usize = 2000;
const HISTORY_EXCHANGES: usize = 10;
const HISTORY_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_CONVERSATIONS: usize = 4;
/// Most of a past recording's notes and transcript given as context.
const MAX_NOTES_CONTEXT: usize = 8 * 1024;
const MAX_TRANSCRIPT_CONTEXT: usize = 12 * 1024;
/// Rounds of reading saved notes and lists before the model must answer.
const MAX_TOOL_ROUNDS: usize = 6;
const MAX_TOOL_RESULT: usize = 8 * 1024;

const SYSTEM: &str = "You are the assistant on a small device with a screen. This question was \
typed on the device's web page, and your answer is read there, not spoken: answer \
in Markdown the page renders (headings, lists, tables, code) where it helps. Be direct and brief. If notes \
or a transcript are given, answer from them and say so when they don't contain the answer. For anything \
about past meetings or conversations, the user's lists, reminders or saved views, read them with your \
tools first (notes_list and notes_search find saved notes by date and keyword) instead of asking the \
user to paste them.";

/// What the page asked about.
enum Context {
    None,
    /// The notes being taken now.
    Live,
    Recording(RecordingId),
}

struct Job {
    id: u32,
    conversation: String,
    question: String,
    context: Context,
    show_on_device: bool,
}

/// The answer to the current (or last) question, as it streams in.
struct Answer {
    id: u32,
    text: String,
    done: bool,
    error: Option<String>,
}

static JOBS: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
static ANSWER: Mutex<Option<Answer>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static NEXT_ID: Mutex<u32> = Mutex::new(1);

fn cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

pub fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Post, "/api/ask", authed(post_ask))?;
    server.route(Method::Get, "/api/ask/*", authed(get_answer))?;
    server.route(Method::Delete, "/api/ask/*", authed(|req| {
        CANCEL.store(true, Ordering::Relaxed);
        req.json(200, &json!({ "ok": true }))
    }))?;
    Ok(())
}

/// `{question, conversation?, context?: "live" | "none" | <recording id>, show_on_device?}`.
fn post_ask(req: &mut Request) -> Result<()> {
    let body = req.body(MAX_QUESTION * 2 + 512)?;
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let question = request["question"].as_str().unwrap_or("").trim().to_owned();
    if question.is_empty() || question.len() > MAX_QUESTION {
        return req.json(400, &json!({ "error": format!("ask a question of 1–{MAX_QUESTION} characters") }));
    }
    if ANSWER.lock().expect("answer lock").as_ref().is_some_and(|a| !a.done) {
        return req.json(429, &json!({ "error": "still answering the last question" }));
    }
    let context = match request["context"].as_str() {
        Some("live") => Context::Live,
        Some("none") | None => Context::None,
        Some(id) => match RecordingId::parse(id) {
            Some(id) => Context::Recording(id),
            None => return req.json(400, &json!({ "error": "no such recording" })),
        },
    };
    let conversation = request["conversation"]
        .as_str()
        .filter(|c| (1..=40).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("c{}", next_id()));
    let id = next_id();
    *ANSWER.lock().expect("answer lock") = Some(Answer { id, text: String::new(), done: false, error: None });
    CANCEL.store(false, Ordering::Relaxed);
    let job = Job { id, conversation: conversation.clone(), question, context, show_on_device: request["show_on_device"] == true };
    jobs()?.lock().expect("ask channel").send(job)?;
    req.json(200, &json!({ "job": id, "conversation": conversation }))
}

/// `GET /api/ask/<job>?from=N`: the answer from character N on.
fn get_answer(req: &mut Request) -> Result<()> {
    let id: Option<u32> = req.path().trim_start_matches("/api/ask/").parse().ok();
    let from: usize = req.query("from").and_then(|f| f.parse().ok()).unwrap_or(0);
    let answer = ANSWER.lock().expect("answer lock");
    let Some(a) = answer.as_ref().filter(|a| Some(a.id) == id) else {
        return req.json(404, &json!({ "error": "no such question" }));
    };
    let text: String = a.text.chars().skip(from).collect();
    let reply = json!({ "text": text, "done": a.done, "error": a.error });
    drop(answer);
    req.json(200, &reply)
}

fn next_id() -> u32 {
    let mut next = NEXT_ID.lock().expect("id lock");
    let id = *next;
    *next = next.wrapping_add(1).max(1);
    id
}

fn jobs() -> Result<&'static Mutex<Sender<Job>>> {
    if let Some(jobs) = JOBS.get() {
        return Ok(jobs);
    }
    let (tx, rx) = mpsc::channel::<Job>();
    spawn(c"ask", Core::Core1, 3, Stack::Psram(32 * 1024), move || {
        crate::alloc::prefer_psram();
        let mut conversations: HashMap<String, (History, Instant)> = HashMap::new();
        for job in rx {
            let id = job.id;
            let result = answer(&job, &mut conversations);
            let mut answer = ANSWER.lock().expect("answer lock");
            if let Some(a) = answer.as_mut().filter(|a| a.id == id) {
                a.done = true;
                if let Err(e) = &result {
                    a.error = Some(if cancelled() { "Stopped.".into() } else { format!("{e:#}") });
                }
            }
        }
    })?;
    Ok(JOBS.get_or_init(|| Mutex::new(tx)))
}

fn context_text(context: &Context) -> Option<String> {
    match context {
        Context::None => None,
        Context::Live => capture::notes::describe(60).or_else(|| Some("(No notes are being taken right now.)".into())),
        Context::Recording(id) => {
            let read = |file: RecordingFile, max: usize, tail: bool| -> Option<String> {
                let text = std::fs::read_to_string(capture::path(id, file)).ok()?;
                if text.len() <= max {
                    return Some(text);
                }
                let mut cut = if tail { text.len() - max } else { max };
                while !text.is_char_boundary(cut) {
                    if tail { cut += 1 } else { cut -= 1 }
                }
                Some(if tail { format!("…{}", &text[cut..]) } else { format!("{}…", &text[..cut]) })
            };
            let notes = read(RecordingFile::Notes, MAX_NOTES_CONTEXT, false);
            let transcript = read(RecordingFile::Transcript, MAX_TRANSCRIPT_CONTEXT, true);
            match (notes, transcript) {
                (None, None) => Some(format!("(Recording {} has no notes or transcript.)", id.as_str())),
                (notes, transcript) => Some(format!(
                    "Recording {}.\n\nNotes:\n{}\n\nTranscript:\n{}",
                    id.as_str(),
                    notes.unwrap_or_else(|| "(none)".into()),
                    transcript.unwrap_or_else(|| "(none)".into())
                )),
            }
        }
    }
}

fn answer(job: &Job, conversations: &mut HashMap<String, (History, Instant)>) -> Result<()> {
    let settings = crate::settings::current();
    let api = Api::new(&settings)
        .ok_or_else(|| anyhow::anyhow!("no chat model is set"))?
        .with_cancel(cancelled)
        .with_log(crate::chatlog::ChatLog::daily("ask"));
    let mut system = SYSTEM.to_owned();
    if let Some(t) = crate::clock::local_time() {
        system.push_str("\n\n");
        system.push_str(&time_line(t.year, t.month, t.day, t.weekday, t.hour, t.minute));
    }
    if let Some(context) = context_text(&job.context) {
        system.push_str("\n\n");
        system.push_str(&context);
    }
    let now = Instant::now();
    if !conversations.contains_key(&job.conversation) && conversations.len() >= MAX_CONVERSATIONS {
        let oldest = conversations.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone());
        if let Some(oldest) = oldest {
            conversations.remove(&oldest);
        }
    }
    let (history, used) = conversations
        .entry(job.conversation.clone())
        .or_insert_with(|| (History::new(HISTORY_EXCHANGES, HISTORY_TTL), now));
    *used = now;
    let mut messages = vec![Message::new(Role::System, system)];
    messages.extend(history.snapshot(now));
    messages.push(Message::new(Role::User, job.question.clone()));
    let tools = crate::agent::tools::read_definitions();
    // Rounds of the model reading what the device keeps, then its answer.
    for round in 0.. {
        let offered: &[Value] = if round < MAX_TOOL_ROUNDS { &tools } else { &[] };
        let body = build_request(api.model_id(), &messages, offered, api.options());
        let (text, calls) = stream_round(&api, &body, job.id, offered)?;
        if calls.is_empty() {
            break;
        }
        messages.push(Message::assistant_calls(text, calls.clone()));
        for call in calls {
            let args = serde_json::from_str::<Value>(&call.arguments).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
            let result = match crate::agent::tools::read_tool(&call.name, &args) {
                Some(Ok(text)) => clipped(text),
                Some(Err(e)) => format!("error: {e}"),
                None => format!("error: there is no tool named {}", call.name),
            };
            log::info!("ask: {}({:.200}) -> {} bytes", call.name, call.arguments, result.len());
            messages.push(Message::tool_result(call.id, result));
        }
        // What was written before the calls stays, apart from what follows.
        if ANSWER.lock().expect("answer lock").as_ref().is_some_and(|a| a.id == job.id && !a.text.trim().is_empty()) {
            append(job.id, "\n\n");
        }
    }
    let full = ANSWER.lock().expect("answer lock").as_ref().filter(|a| a.id == job.id).map(|a| a.text.clone()).unwrap_or_default();
    history.record(vec![Message::new(Role::User, job.question.clone()), Message::new(Role::Assistant, full.clone())], now);
    if job.show_on_device && !full.trim().is_empty() {
        show_on_device(&job.question, &full);
    }
    Ok(())
}

/// A tool's result, no longer than a request should carry.
fn clipped(mut text: String) -> String {
    if text.len() > MAX_TOOL_RESULT {
        let mut cut = MAX_TOOL_RESULT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// One request: its text goes to the answer as it streams in. The text, and the calls it made
/// to the `offered` tools (as the endpoint returned them, or as the model wrote them in its text).
fn stream_round(api: &Api, body: &str, id: u32, offered: &[Value]) -> Result<(String, Vec<ToolCall>)> {
    let started = Instant::now();
    let mut response = api.chat(body)?;
    // For saved chats: the reply as sent, and any reasoning sent apart from it.
    let (mut sent, mut reasoning) = (String::new(), String::new());
    let mut shown = String::new();
    let mut sse = SseParser::default();
    let mut chat = ChatStream::default();
    let mut think = ThinkFilter::default();
    let mut markup = MarkupFilter::default();
    let mut buf = vec![0u8; 1024];
    let mut stream_error = None;
    loop {
        let n = response.read(&mut buf, &cancelled)?;
        if n == 0 {
            break;
        }
        let mut text = String::new();
        sse.feed(&buf[..n], &mut |data| match chat.feed(data) {
            Ok(delta) => {
                if api.saving() {
                    sent.push_str(&delta.content);
                    reasoning.push_str(&delta.reasoning);
                }
                text.push_str(&markup.push(&think.push(&delta.content)));
            }
            Err(e) => stream_error = Some(e),
        });
        append(id, &text);
        shown.push_str(&text);
        if stream_error.is_some() || chat.done() {
            break;
        }
    }
    let usage = api.count_usage(chat.usage_or_estimate(body.len()));
    let calls = chat.take_tool_calls();
    api.log("reply", || {
        serde_json::json!({
            "ms": started.elapsed().as_millis() as u64,
            "content": sent,
            "reasoning": (!reasoning.is_empty()).then_some(&reasoning),
            "tool_calls": calls.iter().map(|c| json!({ "name": c.name, "arguments": c.arguments })).collect::<Vec<_>>(),
            "finish_reason": chat.finish_reason(),
            "usage": usage,
            "complete": chat.done(),
            "error": stream_error,
        })
    });
    if let Some(e) = stream_error {
        anyhow::bail!(e);
    }
    let ending = markup.push(&think.finish());
    let (rest, written) = markup.finish();
    for text in [ending, rest] {
        append(id, &text);
        shown.push_str(&text);
    }
    let recovery = recover(calls, &written, offered);
    for line in &recovery.log {
        log::warn!("ask: tool-call markup: {line}");
    }
    Ok((shown, recovery.calls))
}

fn append(id: u32, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(a) = ANSWER.lock().expect("answer lock").as_mut().filter(|a| a.id == id) {
        a.text.push_str(text);
    }
}

/// The answer as a card on the canvas (silent; it stays until the next question).
fn show_on_device(question: &str, answer: &str) {
    let clip = |s: &str, max: usize| -> String {
        let s: String = s.chars().take(max).collect();
        s
    };
    let scene = json!({
        "title": "Answer",
        "cards": [{ "span": 4, "title": clip(question, 80), "widgets": [{ "type": "text", "text": clip(answer.trim(), 1500) }] }],
    });
    match Scene::parse(&scene.to_string()) {
        Ok(scene) => UiHandle.send(UiEvent::Scene(Box::new(scene))),
        Err(e) => log::warn!("showing an answer: {e}"),
    }
}
