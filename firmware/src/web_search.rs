//! Web search for the assistant (`web_search`) through DuckDuckGo's HTML results
//! (`voice_core::search`): a browser-like GET, the lighter endpoint when the first answers with
//! its bot check, and then a pause, since asking again at once only prolongs the check. Searches
//! are paced and recent ones cached.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use voice_core::http::Url;
use voice_core::search::{self, Endpoint, Outcome, SearchResult};

use crate::agent::http::{self, Cancel, Reach};

const TIMEOUT: Duration = Duration::from_secs(15);
/// Least time between two searches.
const PACE: Duration = Duration::from_secs(3);
/// After DuckDuckGo shows its check on both endpoints, how long before asking again.
const BLOCKED_PAUSE: Duration = Duration::from_secs(5 * 60);
const CACHE_FOR: Duration = Duration::from_secs(10 * 60);
const CACHED: usize = 8;
const MAX_PAGE: usize = 256 * 1024;
pub const MAX_RESULTS: usize = 8;
const REGION: &str = "us-en";

struct Recent {
    last: Option<Instant>,
    blocked_until: Option<Instant>,
    cache: VecDeque<(String, Instant, Vec<SearchResult>)>,
}

static RECENT: Mutex<Recent> = Mutex::new(Recent { last: None, blocked_until: None, cache: VecDeque::new() });

/// Searches the web; errors are sentences the assistant can repeat.
pub fn search(query: &str, cancelled: Cancel<'_>) -> Result<Vec<SearchResult>> {
    let query = query.trim();
    if query.is_empty() {
        bail!("the search is empty");
    }
    let key = query.to_lowercase();
    let wait = {
        let mut recent = RECENT.lock().expect("search lock");
        recent.cache.retain(|(_, at, _)| at.elapsed() < CACHE_FOR);
        if let Some((_, _, results)) = recent.cache.iter().find(|(q, _, _)| *q == key) {
            return Ok(results.clone());
        }
        if let Some(until) = recent.blocked_until.filter(|u| *u > Instant::now()) {
            let minutes = (until - Instant::now()).as_secs().div_ceil(60);
            bail!("DuckDuckGo asked the device to prove it's a person a moment ago; searching again in about {minutes} min");
        }
        recent.last.map_or(Duration::ZERO, |l| PACE.saturating_sub(l.elapsed()))
    };
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if cancelled() {
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let policy = crate::web_fetch::policy();
    for endpoint in [Endpoint::Html, Endpoint::Lite] {
        RECENT.lock().expect("search lock").last = Some(Instant::now());
        let url = Url { tls: true, host: endpoint.host().to_owned(), port: 443, path: String::new() };
        let headers = endpoint.headers();
        let started = Instant::now();
        let mut response =
            http::get(&url, &endpoint.path(query, REGION), &headers, TIMEOUT, Reach::Guarded(&policy), cancelled)?;
        let status = response.status;
        let page = response.text(MAX_PAGE, cancelled)?;
        let outcome = if status == 202 { Outcome::Blocked } else { search::parse(endpoint, &page, MAX_RESULTS) };
        match outcome {
            Outcome::Results(results) if status == 200 => {
                log::info!("web_search {endpoint:?}: {} results in {} ms", results.len(), started.elapsed().as_millis());
                let mut recent = RECENT.lock().expect("search lock");
                if recent.cache.len() >= CACHED {
                    recent.cache.pop_front();
                }
                recent.cache.push_back((key, Instant::now(), results.clone()));
                return Ok(results);
            }
            Outcome::Results(_) => bail!("DuckDuckGo answered with status {status}"),
            Outcome::Blocked => log::warn!("web_search {endpoint:?}: DuckDuckGo answered with its check page ({status})"),
        }
    }
    RECENT.lock().expect("search lock").blocked_until = Some(Instant::now() + BLOCKED_PAUSE);
    bail!(
        "DuckDuckGo asked the device to prove it's a person instead of answering; searching again in {} min",
        BLOCKED_PAUSE.as_secs() / 60
    )
}
