//! Streaming chat client for an OpenAI-compatible `/chat/completions` endpoint.

use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use eventsource_stream::{Event, EventStreamError, Eventsource};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::LlmConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self { role, content: content.into() }
    }
}

#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    cfg: LlmConfig,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

type EventStream = Pin<Box<dyn Stream<Item = Result<Event, EventStreamError<reqwest::Error>>> + Send>>;

/// The content deltas of one streamed completion.
pub struct ChatStream {
    events: EventStream,
    done: bool,
}

impl LlmClient {
    pub fn new(cfg: LlmConfig) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { http, cfg })
    }

    pub fn model(&self) -> &str {
        self.cfg.model.as_str()
    }

    pub fn token_timeout(&self) -> Duration {
        self.cfg.token_timeout
    }

    pub fn system_prompt(&self) -> &str {
        &self.cfg.system_prompt
    }

    /// `base_url` + `path`, keeping any path prefix such as `/v1`.
    fn endpoint(&self, path: &str) -> anyhow::Result<Url> {
        let mut base = self.cfg.base_url.clone();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(base.join(path)?)
    }

    fn authorize(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.cfg.api_key {
            Some(key) => req.bearer_auth(key.as_str()),
            None => req,
        }
    }

    pub async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        let url = self.endpoint("models")?;
        let resp = self
            .authorize(self.http.get(url.clone()))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let resp = check_status(resp).await?;
        let list: ModelList = resp.json().await.context("parsing model list")?;
        Ok(list.data.into_iter().map(|m| m.id).collect())
    }

    pub async fn stream_chat(&self, messages: &[ChatMessage]) -> anyhow::Result<ChatStream> {
        let url = self.endpoint("chat/completions")?;
        let body = ChatRequest {
            model: self.cfg.model.as_str(),
            messages,
            stream: true,
            max_tokens: self.cfg.max_tokens,
            temperature: self.cfg.temperature,
        };
        let resp = self
            .authorize(self.http.post(url.clone()))
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let resp = check_status(resp).await?;
        Ok(ChatStream { events: Box::pin(resp.bytes_stream().eventsource()), done: false })
    }
}

async fn check_status(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let body: String = body.chars().take(300).collect();
    bail!("LLM endpoint returned {status}: {body}")
}

impl ChatStream {
    /// Next non-empty content delta; `None` at the end of the stream.
    pub async fn next_delta(&mut self) -> Option<anyhow::Result<String>> {
        while !self.done {
            let event = match self.events.next().await {
                None => {
                    self.done = true;
                    return None;
                }
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(anyhow!("LLM stream error: {e}")));
                }
                Some(Ok(event)) => event,
            };
            match parse_event(&event.data) {
                Ok(Delta::Done) => self.done = true,
                Ok(Delta::Content(text)) => return Some(Ok(text)),
                Ok(Delta::Nothing) => {}
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
        None
    }
}

#[derive(Debug, PartialEq)]
enum Delta {
    Content(String),
    /// Role-only chunks, reasoning deltas, usage reports, keep-alives.
    Nothing,
    Done,
}

fn parse_event(data: &str) -> anyhow::Result<Delta> {
    let data = data.trim();
    if data.is_empty() {
        return Ok(Delta::Nothing);
    }
    if data == "[DONE]" {
        return Ok(Delta::Done);
    }
    let v: serde_json::Value = serde_json::from_str(data).context("LLM sent invalid JSON")?;
    if let Some(err) = v.get("error") {
        bail!("LLM error: {err}");
    }
    let choice = &v["choices"][0];
    match choice["delta"]["content"].as_str() {
        Some(text) if !text.is_empty() => Ok(Delta::Content(text.to_string())),
        _ => Ok(Delta::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stream_events() {
        assert_eq!(parse_event("[DONE]").unwrap(), Delta::Done);
        assert_eq!(parse_event("").unwrap(), Delta::Nothing);
        assert_eq!(
            parse_event(r#"{"choices":[{"delta":{"content":"Hi"}}]}"#).unwrap(),
            Delta::Content("Hi".into())
        );
        assert_eq!(parse_event(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#).unwrap(), Delta::Nothing);
        assert_eq!(
            parse_event(r#"{"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#).unwrap(),
            Delta::Nothing
        );
        assert_eq!(
            parse_event(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#).unwrap(),
            Delta::Nothing
        );
        assert_eq!(parse_event(r#"{"choices":[],"usage":{"total_tokens":5}}"#).unwrap(), Delta::Nothing);
        assert!(parse_event(r#"{"error":{"message":"boom"}}"#).is_err());
        assert!(parse_event("not json").is_err());
    }

    #[test]
    fn endpoint_keeps_the_version_prefix() {
        for base in ["http://h:1/v1", "http://h:1/v1/"] {
            let cfg = LlmConfig {
                base_url: base.parse().unwrap(),
                model: crate::config::NonEmptyString::new("m").unwrap(),
                api_key: None,
                system_prompt: String::new(),
                max_tokens: None,
                temperature: None,
                token_timeout: Duration::from_secs(1),
            };
            let c = LlmClient::new(cfg).unwrap();
            assert_eq!(c.endpoint("chat/completions").unwrap().as_str(), "http://h:1/v1/chat/completions");
        }
    }
}
