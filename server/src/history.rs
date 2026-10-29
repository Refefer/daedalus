//! Per-device conversation history, kept in memory.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::llm::{ChatMessage, Role};

#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    pub user: String,
    pub assistant: String,
}

struct Conversation {
    exchanges: VecDeque<Exchange>,
    last_used: Instant,
}

pub struct HistoryStore {
    max_exchanges: usize,
    ttl: Duration,
    devices: Mutex<HashMap<String, Conversation>>,
}

impl HistoryStore {
    pub fn new(max_exchanges: usize, ttl: Duration) -> Self {
        Self { max_exchanges, ttl, devices: Mutex::new(HashMap::new()) }
    }

    /// The device's history as chat messages, or nothing if it has expired.
    pub fn messages(&self, device: &str, now: Instant) -> Vec<ChatMessage> {
        let mut devices = self.devices.lock().unwrap();
        let Some(conv) = devices.get(device) else { return Vec::new() };
        if now.duration_since(conv.last_used) > self.ttl {
            devices.remove(device);
            return Vec::new();
        }
        conv.exchanges
            .iter()
            .flat_map(|e| {
                [ChatMessage::new(Role::User, e.user.clone()), ChatMessage::new(Role::Assistant, e.assistant.clone())]
            })
            .collect()
    }

    pub fn record(&self, device: &str, exchange: Exchange, now: Instant) {
        if self.max_exchanges == 0 {
            return;
        }
        let mut devices = self.devices.lock().unwrap();
        let conv = devices
            .entry(device.to_string())
            .or_insert_with(|| Conversation { exchanges: VecDeque::new(), last_used: now });
        if now.duration_since(conv.last_used) > self.ttl {
            conv.exchanges.clear();
        }
        conv.exchanges.push_back(exchange);
        while conv.exchanges.len() > self.max_exchanges {
            conv.exchanges.pop_front();
        }
        conv.last_used = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(n: usize) -> Exchange {
        Exchange { user: format!("q{n}"), assistant: format!("a{n}") }
    }

    #[test]
    fn caps_the_number_of_exchanges() {
        let h = HistoryStore::new(2, Duration::from_secs(60));
        let t = Instant::now();
        for n in 0..3 {
            h.record("d", ex(n), t);
        }
        let m = h.messages("d", t);
        assert_eq!(m.len(), 4);
        assert_eq!(m[0], ChatMessage::new(Role::User, "q1"));
        assert_eq!(m[3], ChatMessage::new(Role::Assistant, "a2"));
        assert!(h.messages("other", t).is_empty());
    }

    #[test]
    fn expires_after_the_ttl() {
        let h = HistoryStore::new(5, Duration::from_secs(60));
        let t = Instant::now();
        h.record("d", ex(0), t);
        assert_eq!(h.messages("d", t + Duration::from_secs(59)).len(), 2);
        assert!(h.messages("d", t + Duration::from_secs(61)).is_empty());

        h.record("d", ex(1), t);
        h.record("d", ex(2), t + Duration::from_secs(120));
        assert_eq!(h.messages("d", t + Duration::from_secs(120)).len(), 2);
    }
}
