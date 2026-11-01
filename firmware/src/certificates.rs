//! Self-signed certificates of the owner's providers. A provider marked "Accept a self-signed
//! certificate" trusts the first certificate its server presents (checked as soon as the
//! provider is saved, else on its first request) and from then on only that one
//! (`Provider::certificate`, compared by `agent::http`). A different one is refused: it waits
//! here, the device says so, and the web page offers to accept it.

use std::sync::Mutex;

use esp_idf_svc::hal::cpu::Core;
use voice_core::http::Url;
use voice_core::settings::{Fingerprint, Settings};
use w7c_ui::{Speaker, UiEvent, UiHandle};

use crate::agent::http;
use crate::task::{Stack, spawn};

/// A server that presented a certificate other than the trusted one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub provider: String,
    pub server: String,
    pub trusted: Option<Fingerprint>,
    pub presented: Fingerprint,
}

static CHANGES: Mutex<Vec<Change>> = Mutex::new(Vec::new());

/// Trusts `sha256` for `provider`'s `server` when it trusts none for it yet (first sight).
pub fn trust_first(provider: &str, server: &str, sha256: [u8; 32]) {
    let current = crate::settings::current();
    let unpinned = current.providers.get(&match provider.try_into() {
        Ok(name) => name,
        Err(_) => return,
    });
    if unpinned.is_none_or(|p| !p.accept_self_signed || p.pinned_for(server).is_some()) {
        return;
    }
    let fingerprint = Fingerprint(sha256);
    let mut trusted = false;
    crate::settings::update(|s| trusted = s.trust_certificate(provider, server, fingerprint));
    if trusted {
        log::info!("trusting {provider}'s self-signed certificate for {server}: {fingerprint}");
    }
}

/// `server` presented `sha256`, not the certificate trusted for it: refused until the owner
/// accepts it. Said once per new certificate.
pub fn changed(provider: &str, server: &str, sha256: [u8; 32]) {
    let presented = Fingerprint(sha256);
    let trusted = crate::settings::current()
        .providers
        .iter()
        .find(|p| p.name.as_str() == provider)
        .and_then(|p| p.pinned_for(server).copied());
    let change = Change { provider: provider.to_owned(), server: server.to_owned(), trusted, presented };
    {
        let mut changes = CHANGES.lock().expect("certificates lock");
        if changes.contains(&change) {
            return;
        }
        changes.retain(|c| c.provider != provider);
        changes.push(change);
    }
    log::warn!("{provider} ({server}) presented a different certificate: {presented}");
    UiHandle.send(UiEvent::Said {
        speaker: Speaker::Notice,
        text: format!(
            "The server for \"{provider}\" presented a different certificate, so the device won't use it. If you changed it, accept the new one on the web page under Settings."
        ),
    });
}

/// Changes waiting for the owner.
pub fn pending() -> Vec<Change> {
    CHANGES.lock().expect("certificates lock").clone()
}

/// The owner accepted `provider`'s new certificate.
pub fn accept(provider: &str) -> Result<(), String> {
    let change = {
        let mut changes = CHANGES.lock().expect("certificates lock");
        let i = changes.iter().position(|c| c.provider == provider).ok_or("no certificate change is waiting for that provider")?;
        changes.remove(i)
    };
    crate::settings::update(|s| {
        s.trust_certificate(&change.provider, &change.server, change.presented);
    });
    log::info!("the owner accepted {provider}'s new certificate {}", change.presented);
    Ok(())
}

/// After the providers changed: looks at the certificate of each self-signed server not yet
/// trusted, so it's trusted at configuration time (not on the first request).
pub fn check_new(settings: &Settings) {
    let unpinned: Vec<(String, String)> = settings
        .providers
        .iter()
        .filter(|p| p.accept_self_signed)
        .filter_map(|p| {
            let url = Url::parse(p.base_url.as_str()).ok().filter(|u| u.tls)?;
            let server = format!("{}:{}", url.host, url.port);
            p.pinned_for(&server).is_none().then(|| (p.name.as_str().to_owned(), p.base_url.as_str().to_owned()))
        })
        .collect();
    if unpinned.is_empty() {
        return;
    }
    let started = spawn(c"certificates", Core::Core1, 3, Stack::Psram(24 * 1024), move || {
        for (provider, base) in unpinned {
            let Ok(url) = Url::parse(&base) else { continue };
            let server = format!("{}:{}", url.host, url.port);
            match http::presented_certificate(&url, std::time::Duration::from_secs(10)) {
                Ok(sha256) => trust_first(&provider, &server, sha256),
                Err(e) => log::warn!("{provider}: couldn't see its certificate yet ({e:#}); it's trusted on first use"),
            }
        }
    });
    if let Err(e) = started {
        log::warn!("certificate check: {e:#}");
    }
}
