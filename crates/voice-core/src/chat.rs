//! OpenAI-compatible chat: messages, the streamed-response assembler, the request body and the
//! conversation history.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::settings::{ChatOptions, ReasoningEffort, Thinking};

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
                            "arguments": if c.arguments.is_empty() { "{}" } else { c.arguments.as_str() },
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
/// definitions; an empty array sends none. Unset options are left out.
pub fn build_request(model: &str, messages: &[Message], tools: &[Value], options: &ChatOptions) -> String {
    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": messages.iter().map(Message::to_json).collect::<Vec<_>>(),
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }
    if let Some(t) = options.temperature {
        body["temperature"] = t.get().into();
    }
    if let Some(p) = options.top_p {
        body["top_p"] = p.get().into();
    }
    if let Some(n) = options.max_tokens {
        body["max_tokens"] = n.get().into();
    }
    if !options.stop.get().is_empty() {
        body["stop"] = options.stop.get().into();
    }
    if options.thinking != Thinking::Off
        && let Some(effort) = options.reasoning_effort
    {
        body["reasoning_effort"] = match effort {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh => "xhigh",
        }
        .into();
    }
    let mut kwargs = options.chat_template_kwargs.as_ref().map(|k| k.get().clone()).unwrap_or_default();
    match options.thinking {
        Thinking::On => {
            kwargs.insert("enable_thinking".into(), true.into());
        }
        Thinking::Off => {
            kwargs.insert("enable_thinking".into(), false.into());
        }
        Thinking::Default => {}
    }
    if !kwargs.is_empty() {
        body["chat_template_kwargs"] = Value::Object(kwargs);
    }
    if let Some(extra) = &options.extra_params {
        for (key, value) in extra.get() {
            // Objects merge into the device's own one level deep, so {"chat_template_kwargs":
            // {"reasoning_effort": "low"}} adds to the template arguments instead of replacing
            // them (enable_thinking stays).
            match (body.get_mut(key.as_str()), value) {
                (Some(Value::Object(own)), Value::Object(more)) => {
                    for (k, v) in more {
                        own.insert(k.clone(), v.clone());
                    }
                }
                _ => body[key.as_str()] = value.clone(),
            }
        }
    }
    body.to_string()
}

/// A non-streamed request without tools, for background work (the note taker): the whole answer
/// comes back as one JSON response.
pub fn build_request_once(model: &str, messages: &[Message], options: &ChatOptions) -> String {
    let mut body: Value = serde_json::from_str(&build_request(model, messages, &[], options)).expect("our own JSON");
    body["stream"] = false.into();
    body.to_string()
}

/// A non-streamed request that offers tools (a live program's `agent()`).
pub fn build_request_once_with_tools(model: &str, messages: &[Message], tools: &[Value], options: &ChatOptions) -> String {
    let mut body: Value = serde_json::from_str(&build_request(model, messages, tools, options)).expect("our own JSON");
    body["stream"] = false.into();
    body.to_string()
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
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| "the answer has no message".to_string())?;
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

/// What one streamed chunk contributed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatDelta {
    /// Visible text in this chunk (may be empty).
    pub content: String,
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
}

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
        let Some(choice) = root.get("choices").and_then(|c| c.get(0)) else {
            return Ok(delta); // usage-only or keep-alive chunk
        };
        let d = &choice["delta"];
        if let Some(content) = d.get("content").and_then(Value::as_str) {
            delta.content = content.to_string();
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
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    tc.arguments.push_str(arguments);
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

    fn expire(&mut self, now: Instant) {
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
            &ChatOptions::default(),
        ))
        .unwrap();
        assert_eq!((request["stream"].as_bool(), request["tools"][0]["function"]["name"].as_str()), (Some(false), Some("t")));
    }

    #[test]
    fn non_streamed_requests_and_answers() {
        let messages = vec![Message::new(Role::User, "hi")];
        let body: Value = serde_json::from_str(&build_request_once("m", &messages, &ChatOptions::default())).unwrap();
        assert_eq!(body["stream"], false);
        assert!(body.get("tools").is_none());
        let answer = r#"{"choices":[{"message":{"role":"assistant","content":"<think>hmm</think> {\"a\":1} "}}]}"#;
        assert_eq!(completion_text(answer).unwrap(), "{\"a\":1}");
        assert!(completion_text(r#"{"error":{"message":"overloaded"}}"#).unwrap_err().contains("overloaded"));
        assert!(completion_text("<html>").is_err());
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
        assert!(s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":99}]}}]}"#).is_err());
    }

    #[test]
    fn builds_requests() {
        let messages = [
            Message::new(Role::System, "Be brief."),
            Message::new(Role::User, "Volume to 3"),
            Message::assistant_calls(
                "",
                vec![ToolCall { id: "c1".into(), name: "set_volume".into(), arguments: String::new() }],
            ),
            Message::tool_result("c1", "ok"),
        ];
        let tools = [function_tool("set_volume", "Sets it.", json!({"type": "object"}))];
        let body: Value = serde_json::from_str(&build_request("m", &messages, &tools, &ChatOptions::default())).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "m",
                "stream": true,
                "messages": [
                    {"role": "system", "content": "Be brief."},
                    {"role": "user", "content": "Volume to 3"},
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "set_volume", "arguments": "{}"}}
                    ]},
                    {"role": "tool", "content": "ok", "tool_call_id": "c1"},
                ],
                "tools": [{"type": "function", "function": {
                    "name": "set_volume", "description": "Sets it.", "parameters": {"type": "object"}
                }}],
            })
        );
        let plain: Value = serde_json::from_str(&build_request("m", &messages[..1], &[], &ChatOptions::default())).unwrap();
        assert!(plain.get("tools").is_none());
    }

    #[test]
    fn applies_chat_options() {
        let options: ChatOptions = serde_json::from_str(
            r#"{"temperature":0.7,"max_tokens":300,"thinking":"off","reasoning_effort":"low","stop":["END"],
                "chat_template_kwargs":{"enable_thinking":true,"x":1},"extra_params":{"temperature":0.2,"seed":7}}"#,
        )
        .unwrap();
        let body: Value =
            serde_json::from_str(&build_request("m", &[Message::new(Role::User, "hi")], &[], &options)).unwrap();
        assert_eq!(body["max_tokens"], 300);
        assert_eq!(body["stop"], json!(["END"]));
        // Thinking wins over the raw kwargs; effort is dropped when thinking is off.
        assert_eq!(body["chat_template_kwargs"], json!({"enable_thinking": false, "x": 1}));
        assert!(body.get("reasoning_effort").is_none());
        // Extra parameters are merged last.
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["seed"], 7);
        let default: Value =
            serde_json::from_str(&build_request("m", &[], &[], &ChatOptions::default())).unwrap();
        assert!(default.get("chat_template_kwargs").is_none() && default.get("temperature").is_none());
    }

    #[test]
    fn extra_objects_merge_into_the_devices_own() {
        let options: ChatOptions = serde_json::from_str(
            r#"{"thinking":"on","reasoning_effort":"xhigh",
                "extra_params":{"chat_template_kwargs":{"reasoning_effort":"low"},"top_k":20}}"#,
        )
        .unwrap();
        let body: Value = serde_json::from_str(&build_request("m", &[], &[], &options)).unwrap();
        assert_eq!(body["chat_template_kwargs"], json!({"enable_thinking": true, "reasoning_effort": "low"}));
        assert_eq!((body["reasoning_effort"].as_str(), body["top_k"].as_i64()), (Some("xhigh"), Some(20)));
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
        let body: Value = serde_json::from_str(&build_request("m", &[shot.clone()], &[], &ChatOptions::default())).unwrap();
        assert_eq!(body["messages"][0]["content"][0], json!({ "type": "text", "text": "The screen now." }));
        assert_eq!(body["messages"][0]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
        let mut h = History::new(2, Duration::from_secs(600));
        h.record(vec![shot, Message::new(Role::Assistant, "Looks fine.")], Instant::now());
        let snap = h.snapshot(Instant::now());
        assert!(snap[0].image.is_none());
        assert_eq!(snap[0].content, "The screen now. (The picture isn't kept.)");
    }
}
