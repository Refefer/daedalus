//! The tokens the language models were asked for and answered with, by day and by model, and
//! what they cost at the prices set on the models.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::BYTES_PER_TOKEN;

/// Days with model calls that are kept; older ones are dropped.
pub const KEEP_DAYS: usize = 31;

/// What one answer used. Estimated: the server sent no counts, so they're from the sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Used {
    pub input: u64,
    pub output: u64,
    pub estimated: bool,
}

impl Used {
    /// From a chat completion's `usage` object (`ChatStream::usage_or_estimate` marks its own
    /// estimates).
    pub fn from_usage(usage: &Value) -> Option<Used> {
        Some(Used {
            input: usage.get("prompt_tokens")?.as_u64()?,
            output: usage.get("completion_tokens")?.as_u64()?,
            estimated: usage.get("estimated").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Of a non-streamed answer: its `usage`, or an estimate from the request's and its sizes.
    pub fn of_answer(request_bytes: usize, body: &str) -> Used {
        #[derive(Deserialize)]
        struct Answer {
            usage: Option<Value>,
        }
        serde_json::from_str::<Answer>(body).ok().and_then(|a| Used::from_usage(&a.usage?)).unwrap_or(Used {
            input: request_bytes.div_ceil(BYTES_PER_TOKEN) as u64,
            output: body.len().div_ceil(BYTES_PER_TOKEN) as u64,
            estimated: true,
        })
    }
}

/// A model's tokens over some time. `estimated`: how many of the `requests` were estimates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub requests: u32,
    #[serde(default)]
    pub estimated: u32,
}

impl Tokens {
    fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.requests += other.requests;
        self.estimated += other.estimated;
    }

    /// At `(input, output)` prices per million tokens.
    pub fn cost(&self, price: (f64, f64)) -> f64 {
        (self.input as f64 * price.0 + self.output as f64 * price.1) / 1e6
    }

    /// "12.4k in · 1.1k out · 9 requests · cost 0.04", with "about" when some were estimated.
    pub fn describe(&self, price: Option<(f64, f64)>) -> String {
        let about = if self.estimated > 0 { "about " } else { "" };
        let requests = if self.requests == 1 { "request" } else { "requests" };
        let mut text = format!("{about}{} in · {} out · {} {requests}", short(self.input), short(self.output), self.requests);
        if let Some(price) = price {
            text.push_str(&format!(" · cost {}", money(self.cost(price))));
        }
        text
    }

    /// For a narrow row: "13.5k (0.04)", the tokens both ways and their cost; "~" when some
    /// were estimated.
    pub fn brief(&self, price: Option<(f64, f64)>) -> String {
        let about = if self.estimated > 0 { "~" } else { "" };
        let total = short(self.input + self.output);
        match price {
            Some(price) => format!("{about}{total} ({})", money(self.cost(price))),
            None => format!("{about}{total}"),
        }
    }
}

/// 950, 12.4k, 3.2M.
fn short(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

/// Two decimals, or four for what would otherwise show as nothing.
fn money(cost: f64) -> String {
    if cost > 0.0 && cost < 0.01 { format!("{cost:.4}") } else { format!("{cost:.2}") }
}

/// A model's tokens today and over all the days kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub model: String,
    pub today: Tokens,
    pub kept: Tokens,
}

/// Tokens by day (`YYYY-MM-DD`) and by model (its name in the settings).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ledger(BTreeMap<String, BTreeMap<String, Tokens>>);

impl Ledger {
    pub fn add(&mut self, day: &str, model: &str, used: Used) {
        let tokens = self.0.entry(day.to_owned()).or_default().entry(model.to_owned()).or_default();
        tokens.add(&Tokens { input: used.input, output: used.output, requests: 1, estimated: u32::from(used.estimated) });
        while self.0.len() > KEEP_DAYS {
            self.0.pop_first();
        }
    }

    /// The first day kept.
    pub fn since(&self) -> Option<&str> {
        self.0.keys().next().map(String::as_str)
    }

    /// Each model with tokens in the days kept, by name.
    pub fn summary(&self, today: &str) -> Vec<Summary> {
        let mut models: BTreeMap<&str, Summary> = BTreeMap::new();
        for (day, by_model) in &self.0 {
            for (model, tokens) in by_model {
                let summary = models.entry(model).or_insert_with(|| Summary { model: model.clone(), today: Tokens::default(), kept: Tokens::default() });
                summary.kept.add(tokens);
                if day == today {
                    summary.today.add(tokens);
                }
            }
        }
        models.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answers_tokens_are_the_servers_or_an_estimate() {
        let counted = Used::from_usage(&json!({ "prompt_tokens": 1200, "completion_tokens": 80, "total_tokens": 1280 })).unwrap();
        assert_eq!(counted, Used { input: 1200, output: 80, estimated: false });
        assert!(Used::from_usage(&json!({ "prompt_tokens": 4, "completion_tokens": 1, "estimated": true })).unwrap().estimated);
        assert_eq!(Used::from_usage(&json!({ "total_tokens": 5 })), None);
        let body = r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":9,"completion_tokens":2}}"#;
        assert_eq!(Used::of_answer(400, body), Used { input: 9, output: 2, estimated: false });
        assert_eq!(Used::of_answer(400, "12345678"), Used { input: 100, output: 2, estimated: true });
    }

    #[test]
    fn tokens_add_up_by_day_and_model_and_old_days_go() {
        let mut ledger = Ledger::default();
        let used = |input, estimated| Used { input, output: 10, estimated };
        ledger.add("2026-11-22", "chat", used(1000, false));
        ledger.add("2026-11-23", "chat", used(2000, false));
        ledger.add("2026-11-23", "chat", used(500, true));
        ledger.add("2026-11-23", "quick", used(7, false));
        let summary = ledger.summary("2026-11-23");
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].model, "chat");
        assert_eq!(summary[0].today, Tokens { input: 2500, output: 20, requests: 2, estimated: 1 });
        assert_eq!(summary[0].kept, Tokens { input: 3500, output: 30, requests: 3, estimated: 1 });
        assert_eq!(summary[1].today, summary[1].kept);
        assert_eq!(ledger.summary("2026-11-24")[0].today, Tokens::default());
        let again: Ledger = serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
        assert_eq!(again, ledger);
        for day in 1..=40 {
            ledger.add(&format!("2027-01-{day:02}"), "chat", used(1, false));
        }
        assert_eq!(ledger.0.len(), KEEP_DAYS);
        assert_eq!(ledger.since(), Some("2027-01-10"));
    }

    #[test]
    fn tokens_are_described_with_their_cost() {
        let tokens = Tokens { input: 12_400, output: 1_100, requests: 9, estimated: 0 };
        assert_eq!(tokens.describe(None), "12.4k in · 1.1k out · 9 requests");
        assert_eq!(tokens.describe(Some((2.5, 10.0))), "12.4k in · 1.1k out · 9 requests · cost 0.04");
        let small = Tokens { input: 950, output: 3_200_000, requests: 1, estimated: 1 };
        assert_eq!(small.describe(Some((0.1, 0.0))), "about 950 in · 3.20M out · 1 request · cost 0.0001");
        assert_eq!(Tokens::default().describe(Some((1.0, 1.0))), "0 in · 0 out · 0 requests · cost 0.00");
        assert_eq!((tokens.brief(None), tokens.brief(Some((2.5, 10.0)))), ("13.5k".into(), "13.5k (0.04)".into()));
        assert_eq!(small.brief(Some((0.1, 0.0))), "~3.20M (0.0001)");
    }
}
