//! The quick checks and the structured answerer (`voice_core::checks`, `voice_core::structured`)
//! as requests to the checker model: Settings → Assistant → Checker model, else the chat model,
//! with thinking off and no sampling randomness.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Result, anyhow};
use esp_idf_svc::sys;
use serde_json::Value;
use voice_core::chat::{Message, Role, build_request_once};
use voice_core::checks::Check;
use voice_core::settings::{ChatOptions, Hundredths, Thinking, TimeoutSecs};
use voice_core::structured::{self, Shape};

use crate::agent::api::{Api, HttpStatus};

/// The follow-up check's wait for the server (someone is waiting to be answered); slower counts as
/// a check that couldn't run. Other checks wait as long as any request.
const ADDRESSED_TIMEOUT: TimeoutSecs = TimeoutSecs::LOWEST;
/// Longest structured answer.
const EXTRACT_TOKENS: u32 = 2048;
/// The server refused `response_format` once; until a reboot, ask without it.
static NO_SCHEMA: AtomicBool = AtomicBool::new(false);

pub struct Checker {
    model: String,
    options: ChatOptions,
    quick: Api,
    full: Api,
}

impl Checker {
    /// `None` without an endpoint or a model. Requests stop when `cancel` says so.
    pub fn new(cancel: fn() -> bool) -> Option<Self> {
        let assistant = crate::settings::current().assistant;
        let model = assistant.checker_model.as_ref().or(assistant.chat_model.as_ref())?.as_str().to_owned();
        let mut options = assistant.chat.clone();
        options.thinking = Thinking::Off;
        options.temperature = Hundredths::try_from(0.0).ok();
        let mut quick = assistant.clone();
        quick.chat.timeout_s = ADDRESSED_TIMEOUT;
        Some(Self {
            model,
            options,
            quick: Api::new(&quick)?.with_cancel(cancel),
            full: Api::new(&assistant)?.with_cancel(cancel),
        })
    }

    /// Asks `check`; whether the guarded work may go on (each check fails to its own safe side).
    pub fn check(&self, check: &Check) -> bool {
        let mut options = self.options.clone();
        options.max_tokens = NonZeroU32::new(3);
        let request = build_request_once(&self.model, &[Message::new(Role::User, check.prompt(&nonce()))], &options);
        let started = Instant::now();
        let api = if matches!(check, Check::Addressed { .. }) { &self.quick } else { &self.full };
        let answer = api.chat_once(&request).map_err(|e| log::warn!("{} check couldn't run: {e:#}", check.name())).ok();
        let passes = check.passes(answer.as_deref());
        log::info!(
            "{} check: {answer:?}, {} ({} ms)",
            check.name(),
            if passes { "go on" } else { "stop" },
            started.elapsed().as_millis()
        );
        passes
    }

    /// The structured answer to `instruction` about `input`, checked against `shape`. One retry
    /// tells the model what didn't fit.
    pub fn extract(&self, instruction: &str, input: &str, shape: &Shape) -> Result<Value> {
        let mut options = self.options.clone();
        options.max_tokens = NonZeroU32::new(EXTRACT_TOKENS);
        let mut messages = structured::messages(instruction, input, shape, &nonce());
        let started = Instant::now();
        let mut retried = false;
        loop {
            let mut request: Value = serde_json::from_str(&build_request_once(&self.model, &messages, &options))?;
            let schema = !NO_SCHEMA.load(Ordering::Relaxed);
            if schema {
                structured::with_schema(&mut request, shape);
            }
            let text = match self.full.chat_once(&request.to_string()) {
                Err(e) if schema && e.downcast_ref::<HttpStatus>().is_some_and(|s| matches!(s.status, 400 | 422)) => {
                    log::warn!("the server refused response_format; asking without it until reboot: {e:#}");
                    NO_SCHEMA.store(true, Ordering::Relaxed);
                    continue;
                }
                result => result?,
            };
            match structured::parse_answer(&text, shape) {
                Ok(value) => {
                    log::info!("structured answer in {} ms", started.elapsed().as_millis());
                    return Ok(value);
                }
                Err(e) if !retried => {
                    log::warn!("structured answer didn't fit ({e}); asking again");
                    retried = true;
                    messages.push(Message::new(Role::Assistant, text));
                    messages.push(Message::new(
                        Role::User,
                        format!("That answer doesn't fit the shape: {e}. Answer again with the JSON object only."),
                    ));
                }
                Err(e) => return Err(anyhow!("the answer didn't fit the shape: {e}")),
            }
        }
    }
}

/// A random marker for fencing untrusted text.
fn nonce() -> String {
    // SAFETY: hardware RNG.
    format!("{:08x}", unsafe { sys::esp_random() })
}
