//! Reads a web page for the assistant (`web_fetch`): a GET with redirects, each one checked
//! against the address floor and the owner's lists (`voice_core::url_guard`), the body streamed
//! through `voice_core::html_text` and never held whole. [`screen`] then asks the checker whether
//! the page carries instructions aimed at an assistant; such a page reaches the model only as a
//! checked summary in a fixed shape, without its links.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use voice_core::html_text::{Config, HtmlText};
use voice_core::page::{BodyKind, Page};
use voice_core::url_guard::{Policy, Target};

use crate::agent::http::{self, Cancel, Reach, Response};

/// Longest page text passed to the model (bytes).
pub const MAX_RESULT: usize = 7000;
const MAX_LINKS: usize = 15;

/// Longest wait for the server (connecting, the head, each read).
const TIMEOUT: Duration = Duration::from_secs(15);
/// Longest time spent reading one body.
const BODY_BUDGET: Duration = Duration::from_secs(8);
const MAX_REDIRECTS: usize = 3;
/// Most bytes of HTML downloaded (the extractor stops reading earlier on most pages).
const MAX_RAW: usize = 1024 * 1024;
/// Most bytes of JSON or text read.
const MAX_TEXT_BODY: usize = 64 * 1024;
/// Characters of JSON or text kept.
const MAX_TEXT_CHARS: usize = 6000;
/// Most bytes of JSON read for a program (`json()`).
const MAX_JSON: usize = 256 * 1024;

const ACCEPT: &str = "text/html, application/xhtml+xml, application/json;q=0.9, text/*;q=0.8, */*;q=0.5";
const USER_AGENT: &str = concat!("w7c/", env!("CARGO_PKG_VERSION"));

/// The owner's lists and the device's own address, as they are now.
pub fn policy() -> Policy {
    let fetch = crate::settings::current().fetch;
    Policy::new(fetch.lan_hosts.iter(), fetch.blocked_hosts.iter(), crate::net::own_address().into_iter().collect())
}

/// Reads `url`. Errors are sentences the assistant can repeat.
pub fn fetch(url: &str, cancel: Cancel<'_>) -> Result<Page> {
    let (target, mut response) = open(url, ACCEPT, cancel)?;
    read(&target, &mut response, cancel)
}

/// The parsed JSON at `url` (an API), at most 256 KB.
pub fn fetch_json(url: &str, cancel: Cancel<'_>) -> Result<serde_json::Value> {
    let (target, mut response) = open(url, "application/json, */*;q=0.5", cancel)?;
    let body = response.text(MAX_JSON, cancel)?;
    serde_json::from_str(&body).map_err(|e| anyhow!("{target} didn't answer with JSON: {e}"))
}

/// GETs `url`, following redirects; the final address and its response (status 2xx).
fn open(url: &str, accept: &str, cancelled: Cancel<'_>) -> Result<(Target, Response)> {
    let policy = policy();
    let mut target = Target::parse(url).map_err(|e| anyhow!(e))?;
    let headers = [("Accept", accept), ("Accept-Encoding", "identity"), ("User-Agent", USER_AGENT)];
    for hop in 0..=MAX_REDIRECTS {
        let response = http::get(&target.base, &target.path, &headers, TIMEOUT, Reach::Guarded(&policy), cancelled)?;
        let status = response.status;
        match status {
            200..=299 => return Ok((target, response)),
            301 | 302 | 303 | 307 | 308 => {
                let Some(location) = response.headers.location.clone() else {
                    bail!("the site redirected ({status}) without saying where");
                };
                let next = target.join(&location).map_err(|e| anyhow!(e))?;
                if target.base.tls && !next.base.tls {
                    bail!("the site redirected from https to plain http ({next}); not followed");
                }
                if hop == MAX_REDIRECTS {
                    bail!("the site redirected more than {MAX_REDIRECTS} times");
                }
                log::info!("web_fetch: {status} from {target} to {next}");
                target = next;
            }
            429 | 503 => {
                let wait = response.headers.retry_after.map(|r| format!("; it asks to wait {r} s")).unwrap_or_default();
                bail!("the site is busy ({status}){wait}");
            }
            401 | 403 => bail!("the site refused access ({status})"),
            404 | 410 => bail!("there is no such page ({status})"),
            _ => bail!("the site answered with status {status}"),
        }
    }
    unreachable!("the loop returns or fails by its last hop")
}

fn read(target: &Target, response: &mut Response, cancelled: Cancel<'_>) -> Result<Page> {
    let started = Instant::now();
    let mut buf = vec![0u8; 2048];
    let first = response.read(&mut buf, cancelled)?;
    let media_type = response.headers.media_type();
    let kind = BodyKind::of(media_type.as_deref(), &buf[..first]);
    let mut total = first;
    match kind {
        BodyKind::Html => {
            let latin1 = response
                .headers
                .charset()
                .is_some_and(|c| matches!(c.as_str(), "iso-8859-1" | "latin1" | "windows-1252" | "cp1252"));
            let mut html = HtmlText::new(Config { latin1, ..Config::default() });
            let mut more = html.feed(&buf[..first]);
            while more && total < MAX_RAW && started.elapsed() < BODY_BUDGET {
                let n = response.read(&mut buf, cancelled)?;
                if n == 0 {
                    break;
                }
                total += n;
                more = html.feed(&buf[..n]);
            }
            let extract = html.finish();
            let stats = &extract.stats;
            log::info!(
                "web_fetch: {target}: {total} bytes in {} ms; {} of {} blocks kept, {} chars, {} links{}",
                started.elapsed().as_millis(),
                stats.blocks_kept,
                stats.blocks_seen,
                extract.text.chars().count(),
                extract.links.len(),
                stats.stopped.map(|s| format!(", stopped at {s:?}")).unwrap_or_default()
            );
            Ok(Page::from_html(target, extract))
        }
        BodyKind::Json | BodyKind::Text => {
            let mut body = buf[..first].to_vec();
            let mut truncated = false;
            loop {
                if body.len() >= MAX_TEXT_BODY || started.elapsed() >= BODY_BUDGET {
                    truncated = true;
                    break;
                }
                let n = response.read(&mut buf, cancelled)?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n]);
            }
            log::info!("web_fetch: {target}: {kind:?}, {} bytes", body.len());
            Ok(Page::from_text(target, kind, &body, MAX_TEXT_CHARS, truncated))
        }
        BodyKind::Binary => {
            bail!("{target} isn't a page with text ({})", media_type.unwrap_or_else(|| "unknown type".into()))
        }
    }
}

/// What the model reads of `page`: its text, unless the injection check flags it (or can't run);
/// then a checked summary instead, without the page's links or the rest of its address.
pub fn screen(page: &Page, cancel: fn() -> bool) -> Result<String> {
    let mut content = page.title.clone().unwrap_or_default();
    for part in [&page.text].into_iter().chain(&page.structured) {
        content.push('\n');
        content.push_str(part);
    }
    for link in page.links.iter().take(MAX_LINKS) {
        content.push('\n');
        content.push_str(&link.text);
    }
    match crate::checker::screen(&content, cancel).map_err(|e| anyhow!("the page: {e:#}"))? {
        None => Ok(page.to_tool_text(MAX_RESULT, MAX_LINKS)),
        Some(summary) => {
            log::warn!("web_fetch: {} may carry instructions aimed at an assistant; passing a checked summary", page.url);
            // Only the site: the rest of the address can carry the same instructions.
            let site = Target::parse(&page.url).map(|t| t.base.host).unwrap_or_default();
            Ok(format!("Site: {site}\nThe page (no links): {summary}"))
        }
    }
}
