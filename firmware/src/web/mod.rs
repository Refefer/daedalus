//! The device's web page over HTTPS: settings, recordings (`recordings.rs`) and questions
//! answered on the page (`ask.rs`).
//!
//! The certificate is self-signed and made on the device the first time the page starts (with
//! the radio on, so the random numbers are true random); the browser warns once. Every `/api/`
//! route needs `Authorization: Bearer <token>`, the access code shown in Settings → Web page.
//! There are no cookies, so other sites can't make a browser act on the device. Port 80 only
//! redirects to HTTPS. See docs/security.md.

mod ask;
mod live;
mod mcp;
mod httpd;
mod recordings;

use std::ffi::{CStr, CString};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::mdns::EspMdns;
use esp_idf_svc::sys;
use serde_json::{Value, json};
use voice_core::settings::Settings;
use voice_core::settings_web;
use voice_core::web::{Token, bearer};
use w7c_ui::{UiEvent, UiHandle, WebStatus};

use crate::settings::WebKeys;
use httpd::{Config, Method, Request, Server};

const PAGE_HTML: &str = include_str!("page/index.html");
const PAGE_JS: &str = include_str!("page/app.js");
const PAGE_CSS: &str = include_str!("page/app.css");

/// Largest settings document accepted.
const SETTINGS_MAX: usize = 16 * 1024;
/// A wrong token waits this long before its 401, to slow guessing.
const WRONG_TOKEN_DELAY: Duration = Duration::from_secs(1);

/// The device's name on the network: `w7c-` and the last two bytes of its MAC address.
pub fn hostname() -> String {
    let mut mac = [0u8; 6];
    // SAFETY: writes 6 bytes into `mac`.
    unsafe { sys::esp_read_mac(mac.as_mut_ptr(), sys::esp_mac_type_t_ESP_MAC_WIFI_STA) };
    format!("w7c-{:02x}{:02x}", mac[4], mac[5])
}

/// The running servers (HTTPS and the HTTP redirect); both stop when dropped.
pub struct Web {
    _https: Server,
    _http: Server,
}

/// The certificate and key, made once and kept for the life of the firmware (the server
/// needs them `'static`).
static TLS: OnceLock<(&'static CStr, &'static CStr, String)> = OnceLock::new();
static MDNS: Mutex<Option<EspMdns>> = Mutex::new(None);
/// The device's IP address while serving (for the status shown on screen).
static IP: Mutex<Option<String>> = Mutex::new(None);

/// Starts the page on `ip`.
pub fn start(ip: &str) -> Result<Web> {
    let keys = ensure_keys()?;
    let (cert, key, _) = TLS.get_or_init(|| {
        let leak = |pem: &str| -> &'static CStr { Box::leak(CString::new(pem).expect("PEM has no NUL").into_boxed_c_str()) };
        (leak(&keys.cert), leak(&keys.key), fingerprint(&keys.cert))
    });
    let mut https = Server::start(Config {
        tls: Some((cert, key)),
        port: 443,
        ctrl_port: 32768,
        stack_size: 12 * 1024,
        max_sockets: 4,
        max_handlers: 24,
        priority: 4,
        core: 1,
    })
    .context("starting the HTTPS server")?;
    routes(&mut https)?;
    let mut http = Server::start(Config {
        tls: None,
        port: 80,
        ctrl_port: 32769,
        stack_size: 4 * 1024,
        max_sockets: 2,
        max_handlers: 1,
        priority: 3,
        core: 1,
    })
    .context("starting the HTTP redirect")?;
    let location = format!("https://{}.local/", hostname());
    http.route(Method::Get, "/*", move |req| {
        req.respond_with(302, "text/plain", &[("Location", &location)], b"")
    })?;
    advertise();
    *IP.lock().expect("ip lock") = Some(ip.to_owned());
    report();
    log::info!("web page on https://{}.local and https://{ip}", hostname());
    crate::internal_ram("web page");
    Ok(Web { _https: https, _http: http })
}

impl Drop for Web {
    fn drop(&mut self) {
        *IP.lock().expect("ip lock") = None;
        report();
    }
}

/// Tells the UI how to reach the page (or why it can't be reached).
pub fn report() {
    let status = if !crate::settings::current().web.enabled {
        WebStatus::Disabled
    } else {
        match (IP.lock().expect("ip lock").clone(), crate::settings::web_keys(), TLS.get()) {
            (Some(ip), Some(keys), Some((_, _, fingerprint))) => WebStatus::Serving {
                url: format!("https://{}.local", hostname()),
                ip_url: format!("https://{ip}"),
                token: keys.token.grouped(),
                fingerprint: fingerprint.clone(),
            },
            _ => WebStatus::Offline,
        }
    };
    UiHandle.send(UiEvent::Web(status));
}

/// Replaces the access token: every browser has to sign in again.
pub fn new_token() {
    if let Some(mut keys) = crate::settings::web_keys() {
        keys.token = random_token();
        crate::settings::set_web_keys(keys);
        log::info!("new web access code");
        report();
    }
}

fn random_token() -> Token {
    let mut bytes = [0u8; 13];
    // SAFETY: fills `bytes` from the hardware RNG (true random while the radio is on).
    unsafe { sys::esp_fill_random(bytes.as_mut_ptr().cast(), bytes.len()) };
    Token::from_random(bytes)
}

/// The stored credentials, or new ones (a P-256 key, a self-signed certificate, a token).
fn ensure_keys() -> Result<WebKeys> {
    if let Some(keys) = crate::settings::web_keys() {
        return Ok(keys);
    }
    let host = CString::new(format!("{}.local", hostname()))?;
    let mut cert = vec![0u8; 2048];
    let mut key = vec![0u8; 512];
    // SAFETY: the buffers are writable for their lengths; the results are NUL-terminated PEM.
    let rc = unsafe {
        sys::w7c_make_cert(host.as_ptr(), cert.as_mut_ptr().cast(), cert.len(), key.as_mut_ptr().cast(), key.len())
    };
    if rc != 0 {
        return Err(anyhow!("making the web certificate failed ({rc})"));
    }
    let pem = |buf: &[u8]| -> Result<String> {
        let text = CStr::from_bytes_until_nul(buf).context("PEM not terminated")?;
        Ok(text.to_str()?.to_owned())
    };
    let keys = WebKeys { cert: pem(&cert)?, key: pem(&key)?, token: random_token() };
    log::info!("made the web page's certificate");
    crate::settings::set_web_keys(keys.clone());
    Ok(keys)
}

/// The certificate's SHA-256 fingerprint as browsers show it: `AB:CD:…`.
fn fingerprint(cert_pem: &str) -> String {
    let Ok(pem) = CString::new(cert_pem) else { return String::new() };
    let mut digest = [0u8; 32];
    // SAFETY: `pem` is NUL-terminated; `digest` holds 32 bytes.
    if unsafe { sys::w7c_cert_fingerprint(pem.as_ptr(), digest.as_mut_ptr()) } != 0 {
        return String::new();
    }
    digest.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Announces `<host>.local` and the HTTPS service (once; mDNS follows the network itself).
fn advertise() {
    let mut mdns = MDNS.lock().expect("mdns lock");
    if mdns.is_some() {
        return;
    }
    let started = EspMdns::take().and_then(|mut m| {
        m.set_hostname(hostname())?;
        m.set_instance_name("W7C voice assistant")?;
        m.add_service(None, "_https", "_tcp", 443, &[("path", "/")])?;
        Ok(m)
    });
    match started {
        Ok(m) => *mdns = Some(m),
        Err(e) => log::warn!("mDNS: {e}"),
    }
}

/// Wraps an `/api/` handler with the token check.
pub(crate) fn authed(
    handler: impl Fn(&mut Request) -> Result<()> + Send + Sync + 'static,
) -> impl Fn(&mut Request) -> Result<()> + Send + Sync + 'static {
    move |req| {
        let presented = req.header("Authorization");
        let ok = match (crate::settings::web_keys(), presented.as_deref().and_then(bearer)) {
            (Some(keys), Some(token)) => keys.token.matches(token),
            _ => false,
        };
        if !ok {
            std::thread::sleep(WRONG_TOKEN_DELAY);
            return req.json(401, &json!({ "error": "Enter the access code shown in Settings → Web page on the device." }));
        }
        handler(req)
    }
}

fn routes(server: &mut Server) -> Result<()> {
    server.route(Method::Get, "/", |req| req.respond(200, "text/html; charset=utf-8", PAGE_HTML.as_bytes()))?;
    server.route(Method::Get, "/app.js", |req| req.respond(200, "text/javascript; charset=utf-8", PAGE_JS.as_bytes()))?;
    server.route(Method::Get, "/app.css", |req| req.respond(200, "text/css; charset=utf-8", PAGE_CSS.as_bytes()))?;
    server.route(Method::Get, "/api/status", authed(|req| req.json(200, &status())))?;
    server.route(
        Method::Get,
        "/api/log",
        authed(|req| req.respond(200, "text/plain; charset=utf-8", crate::logbook::text().as_bytes())),
    )?;
    server.route(Method::Get, "/api/schema", authed(|req| req.json(200, &settings_web::schema())))?;
    server.route(Method::Get, "/api/settings", authed(|req| req.json(200, &settings_document())))?;
    server.route(Method::Post, "/api/settings", authed(post_settings))?;
    server.route(
        Method::Post,
        "/api/token",
        authed(|req| {
            new_token();
            req.json(200, &json!({ "ok": true }))
        }),
    )?;
    recordings::routes(server)?;
    ask::routes(server)?;
    mcp::routes(server)?;
    live::routes(server)?;
    // Last: routes match in order.
    server.route(Method::Get, "/*", |req| req.json(404, &json!({ "error": "not found" })))?;
    Ok(())
}

fn settings_document() -> Value {
    json!({
        "generation": crate::settings::generation(),
        "settings": settings_web::redacted(&crate::settings::current()),
    })
}

/// `{generation, settings}`: the whole settings document, applied or rejected as a whole.
fn post_settings(req: &mut Request) -> Result<()> {
    let body = match req.body(SETTINGS_MAX) {
        Ok(body) => body,
        Err(e) => return req.json(413, &json!({ "ok": false, "error": format!("{e:#}") })),
    };
    let posted: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return req.json(400, &json!({ "ok": false, "error": format!("not JSON: {e}") })),
    };
    let generation = posted.get("generation").and_then(Value::as_u64);
    if generation.is_some_and(|g| g != u64::from(crate::settings::generation())) {
        return req.json(
            409,
            &json!({ "ok": false, "error": "The settings changed on the device since this page loaded them. Reload to see them." }),
        );
    }
    let current = crate::settings::current();
    let mut document = posted.get("settings").cloned().unwrap_or(Value::Null);
    let parsed = settings_web::merge_secrets(&mut document, &current)
        .and_then(|()| Settings::from_json_strict(document.to_string().as_bytes()));
    match parsed {
        Err(error) => req.json(400, &json!({ "ok": false, "error": error })),
        Ok(new) => {
            crate::settings::apply(new);
            log::info!("settings changed from the web page");
            let mut reply = settings_document();
            reply["ok"] = true.into();
            req.json(200, &reply)
        }
    }
}

fn status() -> Value {
    let settings = crate::settings::current();
    let time = crate::clock::local_time()
        .map(|t| format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute));
    let battery = crate::board::battery::last().map(|b| json!({ "percent": b.percent, "charging": b.charging }));
    // SAFETY: plain heap and timer queries.
    let (internal, psram, uptime_s) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
            sys::esp_timer_get_time() / 1_000_000,
        )
    };
    json!({
        "name": hostname(),
        "firmware": env!("CARGO_PKG_VERSION"),
        "uptime_s": uptime_s,
        "time": time,
        "wifi": crate::net::describe(),
        "battery": battery,
        "volume": settings.audio.volume.get(),
        "brightness": settings.display.brightness.get(),
        "memory": { "internal_free": internal, "psram_free": psram },
        "audio": crate::audio::health(),
        "capture": crate::capture::status().map(|(meta, running_s, dropped_s)| json!({
            "meta": meta, "running_s": running_s, "dropped_s": dropped_s,
        })),
    })
}
