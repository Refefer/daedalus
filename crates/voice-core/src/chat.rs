//! OpenAI-compatible chat: messages, the streamed-response assembler, the request body and the
//! conversation history.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::settings::RequestOptions;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    /// The function name, as the model produced it.
    pub name: String,
    /// JSON text as produced by the model (may be invalid).
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Assistant messages that request tools.
    pub tool_calls: Vec<ToolCall>,
    /// Tool results: the call they answer.
    pub tool_call_id: Option<String>,
    /// User messages: a picture shown with the text, as a `data:` URL (`crate::png::data_url`).
    pub image: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self { role, content: content.into(), tool_calls: Vec::new(), tool_call_id: None, image: None }
    }

    /// A user message with a picture (the screen, for the model to look at).
    pub fn user_with_image(content: impl Into<String>, image: String) -> Self {
        Self { image: Some(image), ..Self::new(Role::User, content) }
    }

    pub fn assistant_calls(content: impl Into<String>, calls: Vec<ToolCall>) -> Self {
        Self { tool_calls: calls, ..Self::new(Role::Assistant, content) }
    }

    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self { tool_call_id: Some(call_id.into()), ..Self::new(Role::Tool, content) }
    }

    fn to_json(&self) -> Value {
        let mut m = json!({ "role": self.role.name() });
        if self.role == Role::Assistant && !self.tool_calls.is_empty() {
            m["content"] = if self.content.is_empty() { Value::Null } else { self.content.clone().into() };
            m["tool_calls"] = self
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": {
                            "name": c.name,
                            // Servers refuse a request whose history has arguments that aren't JSON;
                            // the call's result already told the model they weren't usable.
                            "arguments": if serde_json::from_str::<serde::de::IgnoredAny>(&c.arguments).is_ok() {
                                c.arguments.as_str()
                            } else {
                                "{}"
                            },
                        },
                    })
                })
                .collect();
        } else if let Some(image) = &self.image {
            m["content"] = json!([
                { "type": "text", "text": self.content },
                { "type": "image_url", "image_url": { "url": image } },
            ]);
        } else {
            m["content"] = self.content.clone().into();
        }
        if let Some(id) = &self.tool_call_id {
            m["tool_call_id"] = id.clone().into();
        }
        m
    }
}

/// The body of `POST /chat/completions` (streamed). `tools` is an array of OpenAI tool
/// definitions; an empty array sends none. Unset options are left out. The token counts are
/// asked for (`stream_options.include_usage`); `"stream_options": null` in the extra parameters
/// leaves that out, for a server that refuses it.
pub fn build_request<'a>(model: &str, messages: impl IntoIterator<Item = &'a Message>, tools: &[Value], options: &RequestOptions) -> String {
    request_text(model, messages, &tools_json(tools), options, true)
}

/// [`build_request`] with the tools already written by [`tools_json`] ("" for none).
pub fn build_request_with<'a>(model: &str, messages: impl IntoIterator<Item = &'a Message>, tools: &str, options: &RequestOptions) -> String {
    request_text(model, messages, tools, options, true)
}

/// Tool definitions as a request has them; "" for none.
pub fn tools_json(tools: &[Value]) -> String {
    if tools.is_empty() { String::new() } else { serde_json::to_string(tools).expect("our own JSON") }
}

/// A request's text. The options (with the extra parameters merged in) are a small JSON object;
/// the messages and tools, nearly all of a long conversation's request, are written straight
/// after them, one message's JSON at a time, rather than built as a JSON tree of their own (on
/// the device that tree was several times the size of the text).
fn request_text<'a>(model: &str, messages: impl IntoIterator<Item = &'a Message>, tools: &str, options: &RequestOptions, stream: bool) -> String {
    let mut head = json!({ "stream": stream });
    if stream {
        // A streamed answer has its token counts only when asked.
        head["stream_options"] = json!({ "include_usage": true });
    }
    if !model.is_empty() {
        // No model id set: the server's default.
        head["model"] = model.into();
    }
    if let Some(t) = options.temperature {
        head["temperature"] = t.get().into();
    }
    if let Some(p) = options.top_p {
        head["top_p"] = p.get().into();
    }
    if let Some(n) = options.max_tokens {
        head["max_tokens"] = n.get().into();
    }
    if !options.stop.get().is_empty() {
        head["stop"] = options.stop.get().into();
    }
    if let Some(kwargs) = &options.chat_template_kwargs {
        head["chat_template_kwargs"] = Value::Object(kwargs.get().clone());
    }
    if let Some(extra) = &options.extra_params {
        merge(&mut head, extra.get());
    }
    if let Value::Object(fields) = &mut head {
        // These are ours, written below.
        fields.remove("messages");
        fields.remove("tools");
        // Ours too: the caller reads the answer as a stream, or as one JSON document.
        fields.insert("stream".into(), stream.into());
        if !stream || fields.get("stream_options").is_some_and(Value::is_null) {
            fields.remove("stream_options");
        }
    }
    let mut out = head.to_string().into_bytes();
    out.pop(); // the closing brace
    out.extend_from_slice(b",\"messages\":[");
    for (i, message) in messages.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, &message.to_json()).expect("JSON into memory");
    }
    out.push(b']');
    if !tools.is_empty() {
        out.extend_from_slice(b",\"tools\":");
        out.extend_from_slice(tools.as_bytes());
    }
    out.push(b'}');
    String::from_utf8(out).expect("JSON is UTF-8")
}

/// Merges `fields` into `body`: objects merge into objects at any depth (so
/// `{"chat_template_kwargs": {"x": 1}}` adds to the template arguments), anything else replaces.
pub fn merge(body: &mut Value, fields: &serde_json::Map<String, Value>) {
    let Value::Object(own) = body else {
        *body = Value::Object(fields.clone());
        return;
    };
    for (key, value) in fields {
        match (own.get_mut(key), value) {
            (Some(slot @ Value::Object(_)), Value::Object(more)) => merge(slot, more),
            _ => {
                own.insert(key.clone(), value.clone());
            }
        }
    }
}

/// A non-streamed request without tools, for background work (the note taker): the whole answer
/// comes back as one JSON response.
pub fn build_request_once(model: &str, messages: &[Message], options: &RequestOptions) -> String {
    request_text(model, messages, "", options, false)
}

/// A non-streamed request that offers tools (a live program's `agent()`).
pub fn build_request_once_with_tools(model: &str, messages: &[Message], tools: &[Value], options: &RequestOptions) -> String {
    request_text(model, messages, &tools_json(tools), options, false)
}

/// The text (without any `<think>` block) and tool calls of a non-streamed chat completion.
pub fn completion_message(body: &str) -> Result<(String, Vec<ToolCall>), String> {
    let value: Value = serde_json::from_str(body).map_err(|e| format!("the answer isn't JSON: {e}"))?;
    if let Some(error) = value.get("error") {
        return Err(format!("the server answered with an error: {error}"));
    }
    let message = value.pointer("/choices/0/message").ok_or_else(|| "the answer has no message".to_string())?;
    let content = message.get("content").and_then(Value::as_str).unwrap_or("");
    let mut think = crate::text::ThinkFilter::default();
    let mut text = think.push(content);
    text.push_str(&think.finish());
    let calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, c)| {
            let function = c.get("function")?;
            Some(ToolCall {
                id: c.get("id").and_then(Value::as_str).map_or_else(|| format!("call_{i}"), str::to_owned),
                name: function.get("name").and_then(Value::as_str)?.to_owned(),
                arguments: match function.get("arguments") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".into(),
                },
            })
        })
        .collect();
    Ok((text.trim().to_owned(), calls))
}

/// The answer in a non-streamed chat completion, without any `<think>` block.
pub fn completion_text(body: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(body).map_err(|e| format!("the answer isn't JSON: {e}"))?;
    if let Some(error) = value.get("error") {
        return Err(format!("the server answered with an error: {error}"));
    }
    let content = value.pointer("/choices/0/message/content").and_then(Value::as_str).ok_or_else(|| {
        if value.pointer("/choices/0/finish_reason").and_then(Value::as_str) == Some("length") {
            "the answer was cut off at its token limit before any text (the model's reasoning used it up)".to_string()
        } else {
            "the answer has no message".to_string()
        }
    })?;
    let mut think = crate::text::ThinkFilter::default();
    let mut text = think.push(content);
    text.push_str(&think.finish());
    Ok(text.trim().to_owned())
}

/// One OpenAI function tool definition.
pub fn function_tool(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": { "name": name, "description": description, "parameters": parameters },
    })
}

/// The parameter every offered tool gains for a few words said aloud while it runs, so a turn
/// with several slow calls isn't silent. The device takes it out before running the tool.
pub const NARRATION: &str = "description";

/// Short, since every tool carries it; the system prompt says when to use it
/// ([`crate::prompt::NARRATION_GUIDE`]).
const NARRATION_HELP: &str = "A few words said aloud while this runs.";

/// Adds the narration parameter to each tool definition (`function_tool` shape) whose parameters
/// don't already have one of that name, as a required one: left optional, models mostly skip it
/// (the device decides which tools' narrations it says). The names of the tools that got it.
pub fn add_narration(tools: &mut [Value]) -> Vec<String> {
    let mut narrated = Vec::new();
    for tool in tools {
        let Some(function) = tool.get_mut("function") else { continue };
        let name = function["name"].as_str().unwrap_or_default().to_owned();
        let parameters = function.as_object_mut().map(|f| f.entry("parameters").or_insert_with(|| json!({ "type": "object" })));
        let Some(Value::Object(parameters)) = parameters else { continue };
        let properties = parameters.entry("properties").or_insert_with(|| json!({}));
        let Some(properties) = properties.as_object_mut() else { continue };
        if properties.contains_key(NARRATION) {
            continue; // the tool's own field: left alone
        }
        // First: servers that keep the schema's property order then never lose an argument to it
        // (written last, it could only cost the narration).
        let rest = std::mem::take(properties);
        properties.insert(NARRATION.into(), json!({ "type": "string", "description": NARRATION_HELP }));
        properties.extend(rest);
        if let Value::Array(required) = parameters.entry("required").or_insert_with(|| json!([])) {
            required.insert(0, NARRATION.into());
        }
        narrated.push(name);
    }
    narrated
}

/// Takes the narration out of a call's `arguments` (a JSON object as text): the arguments the
/// tool gets, and the words to say (`None` when empty or absent). Text that isn't an object
/// passes through unchanged.
pub fn take_narration(arguments: &str) -> (String, Option<String>) {
    match serde_json::from_str::<Value>(if arguments.trim().is_empty() { "{}" } else { arguments }) {
        Ok(Value::Object(mut args)) => {
            let said = args.remove(NARRATION).and_then(|v| v.as_str().map(|s| s.trim().to_owned())).filter(|s| !s.is_empty());
            (Value::Object(args).to_string(), said)
        }
        _ => (arguments.to_owned(), None),
    }
}

/// What one streamed chunk contributed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatDelta {
    /// Visible text in this chunk (may be empty).
    pub content: String,
    /// Reasoning the server sends apart from the text (`reasoning_content` or `reasoning`).
    pub reasoning: String,
    pub finish_reason: Option<String>,
}

/// Highest tool-call index accepted from a stream.
const MAX_TOOL_INDEX: u64 = 15;

/// Assembles a streamed chat completion: content deltas, and tool calls whose id, name and
/// arguments arrive in fragments.
#[derive(Debug, Default)]
pub struct ChatStream {
    done: bool,
    finish_reason: Option<String>,
    tool_calls: Vec<ToolCall>,
    /// The token counts, when the server sends them.
    usage: Option<Value>,
    /// The size of what the model wrote (content, reasoning, tool calls), for estimating them.
    reply_bytes: usize,
}

/// Bytes to a token, roughly, for counts the server didn't send.
pub(crate) const BYTES_PER_TOKEN: usize = 4;

impl ChatStream {
    /// Feeds one SSE data payload. `[DONE]` marks the end; an error object becomes an error.
    pub fn feed(&mut self, data: &str) -> Result<ChatDelta, String> {
        let mut delta = ChatDelta::default();
        if data == "[DONE]" {
            self.done = true;
            return Ok(delta);
        }
        let root: Value = serde_json::from_str(data).map_err(|_| "the model server sent invalid JSON".to_string())?;
        if let Some(error) = root.get("error") {
            let message = error.get("message").and_then(Value::as_str).unwrap_or("unknown");
            return Err(format!("model server error: {message}"));
        }
        if let Some(usage) = root.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage.clone());
        }
        let Some(choice) = root.get("choices").and_then(|c| c.get(0)) else {
            return Ok(delta); // usage-only or keep-alive chunk
        };
        let d = &choice["delta"];
        if let Some(content) = d.get("content").and_then(Value::as_str) {
            delta.content = content.to_string();
            self.reply_bytes += content.len();
        }
        if let Some(reasoning) = d.get("reasoning_content").or_else(|| d.get("reasoning")).and_then(Value::as_str) {
            delta.reasoning = reasoning.to_string();
            self.reply_bytes += reasoning.len();
        }
        if let Some(calls) = d.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                if index > MAX_TOOL_INDEX {
                    return Err("tool call index out of range".into());
                }
                let index = index as usize;
                if index >= self.tool_calls.len() {
                    self.tool_calls.resize(index + 1, ToolCall::default());
                }
                let tc = &mut self.tool_calls[index];
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    tc.id = id.to_string();
                }
                let function = &call["function"];
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    tc.name.push_str(name);
                    self.reply_bytes += name.len();
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    tc.arguments.push_str(arguments);
                    self.reply_bytes += arguments.len();
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            delta.finish_reason = Some(reason.to_string());
            self.finish_reason = Some(reason.to_string());
        }
        Ok(delta)
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn finish_reason(&self) -> Option<&str> {
        self.finish_reason.as_deref()
    }

    pub fn usage(&self) -> Option<&Value> {
        self.usage.as_ref()
    }

    /// The token counts for the chat log: the server's, or when it sent none, an estimate from
    /// the sizes of the request (`request_bytes`) and of the reply so far, marked
    /// `"estimated": true`.
    pub fn usage_or_estimate(&self, request_bytes: usize) -> Value {
        if let Some(usage) = &self.usage {
            return usage.clone();
        }
        let (prompt, completion) = (request_bytes.div_ceil(BYTES_PER_TOKEN), self.reply_bytes.div_ceil(BYTES_PER_TOKEN));
        json!({ "prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion, "estimated": true })
    }

    /// The tool calls in index order. Calls without an id get `call_<index>`; nameless ones are
    /// dropped.
    pub fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        let mut calls = std::mem::take(&mut self.tool_calls);
        for (i, call) in calls.iter_mut().enumerate() {
            if call.id.is_empty() {
                call.id = format!("call_{i}");
            }
        }
        calls.retain(|c| !c.name.is_empty());
        calls
    }
}

/// Recent exchanges (a user message, any tool round trips, the final reply), capped and
/// forgotten after a period without use.
#[derive(Debug)]
pub struct History {
    max_exchanges: usize,
    ttl: Duration,
    exchanges: VecDeque<Vec<Message>>,
    last_used: Option<Instant>,
}

impl History {
    pub fn new(max_exchanges: usize, ttl: Duration) -> Self {
        Self { max_exchanges, ttl, exchanges: VecDeque::new(), last_used: None }
    }

    /// Forgets the exchanges once the conversation has been idle longer than the TTL (also
    /// done by [`snapshot`](Self::snapshot) and [`record`](Self::record)): call it while idle so
    /// an old conversation doesn't stay in memory until the next one.
    pub fn expire(&mut self, now: Instant) {
        if self.last_used.is_some_and(|t| now.saturating_duration_since(t) > self.ttl) {
            self.exchanges.clear();
        }
    }

    /// The remembered messages, oldest first.
    pub fn snapshot(&mut self, now: Instant) -> Vec<Message> {
        self.expire(now);
        self.exchanges.iter().flatten().cloned().collect()
    }

    /// Remembers an exchange. Pictures are left out (each is hundreds of KB, and the screen they
    /// showed has moved on); their messages say one was there.
    pub fn record(&mut self, mut exchange: Vec<Message>, now: Instant) {
        if self.max_exchanges == 0 || exchange.is_empty() {
            return;
        }
        for message in &mut exchange {
            if message.image.take().is_some() {
                message.content.push_str(" (The picture isn't kept.)");
            }
        }
        self.expire(now);
        self.exchanges.push_back(exchange);
        while self.exchanges.len() > self.max_exchanges {
            self.exchanges.pop_front();
        }
        self.last_used = Some(now);
    }

    pub fn clear(&mut self) {
        self.exchanges.clear();
    }

    pub fn len(&self) -> usize {
        self.exchanges.len()
    }

    /// The remembered messages, oldest first, without copying them (call [`expire`](Self::expire)
    /// first).
    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.exchanges.iter().flatten()
    }

    pub fn is_empty(&self) -> bool {
        self.exchanges.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_whole_answers_with_tool_calls() {
        let body = r#"{"choices":[{"message":{"content":"<think>hm</think>Checking.","tool_calls":[
            {"id":"a1","type":"function","function":{"name":"page","arguments":"{\"url\":\"https://x.example\"}"}},
            {"type":"function","function":{"name":"gcal__list_events","arguments":{"date":"2026-10-31"}}}]}}]}"#;
        let (text, calls) = completion_message(body).unwrap();
        assert_eq!(text, "Checking.");
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].id.as_str(), calls[0].name.as_str()), ("a1", "page"));
        assert_eq!(calls[1].id, "call_1");
        assert_eq!(calls[1].arguments, r#"{"date":"2026-10-31"}"#);
        assert!(completion_message(r#"{"error":"busy"}"#).is_err());
        let request: Value = serde_json::from_str(&build_request_once_with_tools(
            "m",
            &[Message::new(Role::User, "hi")],
            &[function_tool("t", "d", json!({"type": "object"}))],
            &RequestOptions::default(),
        ))
        .unwrap();
        assert_eq!((request["stream"].as_bool(), request["tools"][0]["function"]["name"].as_str()), (Some(false), Some("t")));
    }

    #[test]
    fn non_streamed_requests_and_answers() {
        let messages = vec![Message::new(Role::User, "hi")];
        let body: Value = serde_json::from_str(&build_request_once("m", &messages, &RequestOptions::default())).unwrap();
        assert_eq!(body["stream"], false);
        assert!(body.get("tools").is_none());
        let answer = r#"{"choices":[{"message":{"role":"assistant","content":"<think>hmm</think> {\"a\":1} "}}]}"#;
        assert_eq!(completion_text(answer).unwrap(), "{\"a\":1}");
        assert!(completion_text(r#"{"error":{"message":"overloaded"}}"#).unwrap_err().contains("overloaded"));
        assert!(completion_text("<html>").is_err());
        let cut = r#"{"choices":[{"message":{"content":null,"reasoning":"The"},"finish_reason":"length"}]}"#;
        assert!(completion_text(cut).unwrap_err().contains("token limit"));
    }

    #[test]
    fn assembles_content_and_fragmented_tool_calls() {
        let mut s = ChatStream::default();
        let d = s.feed(r#"{"choices":[{"delta":{"content":"Hel"}}]}"#).unwrap();
        assert_eq!(d.content, "Hel");
        s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"set_","arguments":"{\"le"}}]}}]}"#)
            .unwrap();
        s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"volume","arguments":"vel\":3}"}}]}}]}"#)
            .unwrap();
        s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"ui_clear"}}]}}]}"#).unwrap();
        let d = s.feed(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#).unwrap();
        assert_eq!(d.finish_reason.as_deref(), Some("tool_calls"));
        s.feed("[DONE]").unwrap();
        assert!(s.done());
        let calls = s.take_tool_calls();
        assert_eq!(
            calls,
            [
                ToolCall { id: "c1".into(), name: "set_volume".into(), arguments: "{\"level\":3}".into() },
                ToolCall { id: "call_1".into(), name: "ui_clear".into(), arguments: String::new() },
            ]
        );
    }

    #[test]
    fn reports_errors_and_skips_empty_chunks() {
        let mut s = ChatStream::default();
        assert_eq!(s.feed(r#"{"error":{"message":"overloaded"}}"#), Err("model server error: overloaded".into()));
        assert!(s.feed("not json").is_err());
        assert_eq!(s.feed(r#"{"usage":{"total_tokens":5},"choices":[]}"#).unwrap(), ChatDelta::default());
        assert_eq!(s.usage(), Some(&json!({"total_tokens": 5})));
        assert_eq!(s.usage_or_estimate(4000), json!({"total_tokens": 5}), "the server's counts stand");
        assert!(s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":99}]}}]}"#).is_err());
    }

    #[test]
    fn keeps_reasoning_apart_from_the_text() {
        let mut s = ChatStream::default();
        let d = s.feed(r#"{"choices":[{"delta":{"reasoning_content":"Hmm"}}]}"#).unwrap();
        assert_eq!((d.content.as_str(), d.reasoning.as_str()), ("", "Hmm"));
        let d = s.feed(r#"{"choices":[{"delta":{"reasoning":"so","content":"Hi"}}]}"#).unwrap();
        assert_eq!((d.content.as_str(), d.reasoning.as_str()), ("Hi", "so"));
    }

    #[test]
    fn builds_requests() {
        let messages = [
            Message::new(Role::System, "Be brief."),
            Message::new(Role::User, "Volume to 3"),
            Message::assistant_calls(
                "",
                vec![
                    ToolCall { id: "c1".into(), name: "set_volume".into(), arguments: String::new() },
                    ToolCall { id: "c2".into(), name: "ui_show".into(), arguments: r#"{"cards": [}"#.into() },
                ],
            ),
            Message::tool_result("c1", "ok"),
        ];
        let tools = [function_tool("set_volume", "Sets it.", json!({"type": "object"}))];
        let body: Value = serde_json::from_str(&build_request("m", &messages, &tools, &RequestOptions::default())).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "m",
                "stream": true,
                "stream_options": {"include_usage": true},
                "messages": [
                    {"role": "system", "content": "Be brief."},
                    {"role": "user", "content": "Volume to 3"},
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "set_volume", "arguments": "{}"}},
                        {"id": "c2", "type": "function", "function": {"name": "ui_show", "arguments": "{}"}}
                    ]},
                    {"role": "tool", "content": "ok", "tool_call_id": "c1"},
                ],
                "tools": [{"type": "function", "function": {
                    "name": "set_volume", "description": "Sets it.", "parameters": {"type": "object"}
                }}],
            })
        );
        let plain: Value = serde_json::from_str(&build_request("m", &messages[..1], &[], &RequestOptions::default())).unwrap();
        assert!(plain.get("tools").is_none());
        let unnamed: Value = serde_json::from_str(&build_request("", &messages[..1], &[], &RequestOptions::default())).unwrap();
        assert!(unnamed.get("model").is_none(), "no model id: the server's default");
    }

    #[test]
    fn applies_chat_options() {
        let options: RequestOptions = serde_json::from_str(
            r#"{"temperature":0.7,"max_tokens":300,"stop":["END"],
                "chat_template_kwargs":{"x":1},"extra_params":{"temperature":0.2,"seed":7,"reasoning_effort":"low"}}"#,
        )
        .unwrap();
        let body: Value =
            serde_json::from_str(&build_request("m", &[Message::new(Role::User, "hi")], &[], &options)).unwrap();
        assert_eq!(body["max_tokens"], 300);
        assert_eq!(body["stop"], json!(["END"]));
        assert_eq!(body["chat_template_kwargs"], json!({"x": 1}));
        // Extra parameters are merged last.
        assert_eq!(body["temperature"], 0.2);
        assert_eq!((body["seed"].as_i64(), body["reasoning_effort"].as_str()), (Some(7), Some("low")));
        let default: Value =
            serde_json::from_str(&build_request("m", &[], &[], &RequestOptions::default())).unwrap();
        assert!(default.get("chat_template_kwargs").is_none() && default.get("temperature").is_none());
        assert!(default.get("reasoning_effort").is_none(), "nothing model-specific by default");
    }

    #[test]
    fn extra_parameters_cant_replace_the_messages_or_tools() {
        let options: RequestOptions = serde_json::from_str(r#"{"extra_params":{"messages":[],"tools":[1],"top_k":20}}"#).unwrap();
        let messages = [Message::new(Role::User, "hi \"there\"")];
        let tools = [json!({"type": "function", "function": {"name": "f"}})];
        let text = build_request("m", &messages, &tools, &options);
        assert_eq!(text, build_request_with("m", &messages, &tools_json(&tools), &options), "tools written ahead");
        assert_eq!(build_request("m", &messages, &[], &options), build_request_with("m", &messages, "", &options));
        assert_eq!(text.matches("\"messages\"").count(), 1, "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["messages"][0]["content"], "hi \"there\"");
        assert_eq!(body["tools"], json!(tools));
        assert_eq!((body["top_k"].as_i64(), body["stream"].as_bool()), (Some(20), Some(true)));
        let once: Value = serde_json::from_str(&build_request_once("m", &messages, &options)).unwrap();
        assert_eq!((once["stream"].as_bool(), once.get("tools")), (Some(false), None));
        // Nor whether the answer is streamed: the reader of the response depends on it.
        let options: RequestOptions = serde_json::from_str(r#"{"extra_params":{"stream":false}}"#).unwrap();
        let body: Value = serde_json::from_str(&build_request("m", &messages, &tools, &options)).unwrap();
        assert_eq!(body["stream"].as_bool(), Some(true));
    }

    #[test]
    fn streamed_requests_ask_for_token_counts_and_absent_ones_are_estimated() {
        let messages = [Message::new(Role::User, "hi")];
        let body: Value = serde_json::from_str(&build_request("m", &messages, &[], &RequestOptions::default())).unwrap();
        assert_eq!(body["stream_options"], json!({"include_usage": true}));
        let once: Value = serde_json::from_str(&build_request_once("m", &messages, &RequestOptions::default())).unwrap();
        assert_eq!(once.get("stream_options"), None, "a whole answer has its counts anyway");
        // A server that refuses the option: null in the extra parameters leaves it out.
        let options: RequestOptions = serde_json::from_str(r#"{"extra_params":{"stream_options":null}}"#).unwrap();
        let body: Value = serde_json::from_str(&build_request("m", &messages, &[], &options)).unwrap();
        assert_eq!(body.get("stream_options"), None);
        // No counts in the stream: an estimate, four bytes to a token, of the request and of
        // everything the model wrote.
        let mut s = ChatStream::default();
        s.feed(r#"{"usage":null,"choices":[{"delta":{"content":"12345678","reasoning_content":"1234"}}]}"#).unwrap();
        s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"abcd","arguments":"{\"x\":1}"}}]}}]}"#).unwrap();
        assert_eq!(s.usage_or_estimate(401), json!({"prompt_tokens": 101, "completion_tokens": 6, "total_tokens": 107, "estimated": true}));
    }

    #[test]
    fn extra_objects_merge_at_any_depth() {
        let options: RequestOptions = serde_json::from_str(
            r#"{"chat_template_kwargs":{"a":1},"extra_params":{"chat_template_kwargs":{"b":2},"top_k":20}}"#,
        )
        .unwrap();
        let mut body: Value = serde_json::from_str(&build_request("m", &[], &[], &options)).unwrap();
        assert_eq!(body["chat_template_kwargs"], json!({"a": 1, "b": 2}));
        merge(&mut body, json!({"chat_template_kwargs": {"a": false}, "max_tokens": 3}).as_object().unwrap());
        assert_eq!(body["chat_template_kwargs"], json!({"a": false, "b": 2}));
        assert_eq!((body["top_k"].as_i64(), body["max_tokens"].as_i64()), (Some(20), Some(3)));
    }

    #[test]
    fn every_tool_can_say_what_it_is_doing() {
        let mut tools = vec![
            function_tool("web_search", "Search.", json!({ "type": "object", "properties": { "query": { "type": "string" } } })),
            function_tool("screen_off", "Off.", json!({ "type": "object", "properties": {} })),
            function_tool("cal__create_event", "Create.", json!({ "type": "object", "properties": { "description": { "type": "string" } } })),
            function_tool("bare", "No schema properties.", json!({ "type": "object" })),
        ];
        let narrated = add_narration(&mut tools);
        assert_eq!(narrated, ["web_search", "screen_off", "bare"], "a tool's own description is left alone");
        assert!(tools[0]["function"]["parameters"]["properties"][NARRATION]["description"].is_string());
        let order: Vec<&String> = tools[0]["function"]["parameters"]["properties"].as_object().unwrap().keys().collect();
        assert_eq!(order, [NARRATION, "query"], "first, so a server keeping the schema's order never loses an argument to it");
        assert_eq!(tools[2]["function"]["parameters"]["properties"]["description"], json!({ "type": "string" }));
        assert_eq!(tools[0]["function"]["parameters"]["required"], json!([NARRATION]), "required, or models leave it out");
        assert_eq!(tools[2]["function"]["parameters"].get("required"), None);
        let (args, said) = take_narration(r#"{"query":"tides","description":"Checking the tides"}"#);
        assert_eq!((args.as_str(), said.as_deref()), (r#"{"query":"tides"}"#, Some("Checking the tides")));
        assert_eq!(take_narration(r#"{"description":"  "}"#).1, None);
        assert_eq!(take_narration("").0, "{}");
        assert_eq!(take_narration("not json").0, "not json");
    }

    #[test]
    fn history_caps_and_expires() {
        let t0 = Instant::now();
        let mut h = History::new(2, Duration::from_secs(600));
        for i in 0..3 {
            h.record(vec![Message::new(Role::User, format!("q{i}")), Message::new(Role::Assistant, "a")], t0);
        }
        let snap = h.snapshot(t0 + Duration::from_secs(10));
        assert_eq!(snap.len(), 4);
        assert_eq!(snap[0].content, "q1");
        assert!(h.snapshot(t0 + Duration::from_secs(601)).is_empty());
        h.record(Vec::new(), t0);
        assert!(h.is_empty());
    }

    #[test]
    fn pictures_go_as_parts_and_are_not_remembered() {
        let shot = Message::user_with_image("The screen now.", "data:image/png;base64,AAAA".into());
        let body: Value = serde_json::from_str(&build_request("m", &[shot.clone()], &[], &RequestOptions::default())).unwrap();
        assert_eq!(body["messages"][0]["content"][0], json!({ "type": "text", "text": "The screen now." }));
        assert_eq!(body["messages"][0]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
        let mut h = History::new(2, Duration::from_secs(600));
        h.record(vec![shot, Message::new(Role::Assistant, "Looks fine.")], Instant::now());
        let snap = h.snapshot(Instant::now());
        assert!(snap[0].image.is_none());
        assert_eq!(snap[0].content, "The screen now. (The picture isn't kept.)");
    }
}
