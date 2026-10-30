//! The Wi-Fi setup hotspot: a WPA2 access point (password shown on screen), a DNS responder
//! that answers every name with our address (so phones open the page as a captive portal), and
//! a small HTTP server with the setup page.
//!
//! Everything here faces untrusted clients on the hotspot. Parsing is bounded and lives in
//! `voice_core::portal` (tested on the host); the server only runs while setup is open, accepts
//! a few sockets, and closes after 10 minutes or on success.

use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::http::Method;
use esp_idf_svc::http::server::{Configuration as HttpConfiguration, EspHttpServer};
use esp_idf_svc::io::Write;
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{AccessPointConfiguration, AuthMethod, BlockingWifi, Configuration, EspWifi};
use voice_core::portal::{DNS_MAX, FORM_MAX_BYTES, dns_answer, parse_form};
use voice_core::settings::{Ssid, WifiNetwork, WifiPassword};
use w7c_ui::{SetupStatus, UiEvent, UiHandle};

use super::{Command, Mode, connect, idle_client};
use crate::task::{Stack, spawn};

/// The hotspot closes after this long without success.
const OPEN_FOR: Duration = Duration::from_secs(10 * 60);
/// After connecting, the page and screen show success this long before the hotspot closes.
const LINGER: Duration = Duration::from_secs(5);

/// The last station disconnect reason (`wifi_err_reason_t`), to explain a failed join.
static DISCONNECT_REASON: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn on_disconnect(
    _arg: *mut core::ffi::c_void,
    _base: sys::esp_event_base_t,
    _id: i32,
    data: *mut core::ffi::c_void,
) {
    // SAFETY: the event loop passes a `wifi_event_sta_disconnected_t` for this event id.
    let event = unsafe { &*(data as *const sys::wifi_event_sta_disconnected_t) };
    DISCONNECT_REASON.store(u32::from(event.reason), Ordering::Relaxed);
}

/// Records station disconnect reasons (registered once).
pub fn watch_disconnects(_sysloop: &EspSystemEventLoop) -> Result<()> {
    // SAFETY: registers a plain function on the default event loop (which `_sysloop` keeps
    // alive) for one event id.
    sys::esp!(unsafe {
        sys::esp_event_handler_register(
            sys::WIFI_EVENT,
            sys::wifi_event_t_WIFI_EVENT_STA_DISCONNECTED as i32,
            Some(on_disconnect),
            std::ptr::null_mut(),
        )
    })?;
    Ok(())
}

pub fn clear_disconnect_reason() {
    DISCONNECT_REASON.store(0, Ordering::Relaxed);
}

/// Why joining `ssid` failed, in words.
fn failure_message(ssid: &str) -> String {
    let reason = DISCONNECT_REASON.load(Ordering::Relaxed);
    match reason {
        sys::wifi_err_reason_t_WIFI_REASON_4WAY_HANDSHAKE_TIMEOUT
        | sys::wifi_err_reason_t_WIFI_REASON_HANDSHAKE_TIMEOUT
        | sys::wifi_err_reason_t_WIFI_REASON_AUTH_FAIL
        | sys::wifi_err_reason_t_WIFI_REASON_MIC_FAILURE => {
            format!("{ssid} rejected the password. Check it and try again.")
        }
        sys::wifi_err_reason_t_WIFI_REASON_NO_AP_FOUND => format!("{ssid} is out of range or doesn't exist."),
        _ => format!("Couldn't join {ssid} (reason {reason}). Try again."),
    }
}

/// What the setup page shows.
#[derive(Clone, Debug)]
enum PageStatus {
    Waiting,
    Trying(String),
    Failed(String),
    Connected(String),
}

struct Shared {
    status: PageStatus,
    /// Visible networks: SSID, signal, open.
    networks: Vec<(String, i8, bool)>,
}

/// Runs setup until it succeeds, is cancelled or times out; returns the next mode.
pub fn run(wifi: &mut BlockingWifi<EspWifi<'static>>, ui: &UiHandle, commands: &Receiver<Command>) -> Mode {
    match open(wifi, ui, commands) {
        Ok(mode) => mode,
        Err(e) => {
            log::error!("Wi-Fi setup failed: {e:#}");
            ui.send(UiEvent::Setup(SetupStatus::Closed));
            restore_station(wifi);
            if crate::settings::current().wifi.is_empty() { Mode::Off } else { Mode::Searching { failures: 0 } }
        }
    }
}

fn open(wifi: &mut BlockingWifi<EspWifi<'static>>, ui: &UiHandle, commands: &Receiver<Command>) -> Result<Mode> {
    let networks = scan(wifi);
    let ssid = hotspot_ssid();
    let password = random_password();
    wifi.stop().ok();
    wifi.set_configuration(&Configuration::Mixed(
        idle_client(),
        AccessPointConfiguration {
            ssid: ssid.as_str().try_into().map_err(|_| anyhow!("hotspot SSID"))?,
            password: password.as_str().try_into().map_err(|_| anyhow!("hotspot password"))?,
            auth_method: AuthMethod::WPA2Personal,
            max_connections: 2,
            ..Default::default()
        },
    ))?;
    wifi.start()?;
    let ip = wifi.wifi().ap_netif().get_ip_info()?.ip;
    let url = format!("http://{ip}/");
    let shared = Arc::new(Mutex::new(Shared { status: PageStatus::Waiting, networks }));
    let portal = Portal::start(ip, shared.clone())?;
    log::info!("Wi-Fi setup open: hotspot {ssid:?}, page {url}");
    crate::internal_ram("Wi-Fi setup");
    ui.send(UiEvent::Setup(SetupStatus::Started {
        ssid,
        password,
        url,
        closes_in_s: OPEN_FOR.as_secs() as u32,
    }));

    let deadline = Instant::now() + OPEN_FOR;
    let set_status = |status: PageStatus| shared.lock().expect("portal state").status = status;
    let joined = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log::info!("Wi-Fi setup timed out");
            break None;
        }
        match commands.recv_timeout(left.min(Duration::from_secs(1))) {
            Ok(Command::SetupConnect(network)) => {
                let name = network.ssid.as_str().to_owned();
                set_status(PageStatus::Trying(name.clone()));
                ui.send(UiEvent::Setup(SetupStatus::Progress(format!("Trying {name}…"))));
                match connect(wifi, &network) {
                    Ok(()) => {
                        let settings = crate::settings::update(|s| s.wifi.add(network.clone()));
                        ui.send(UiEvent::Settings(Box::new(settings)));
                        set_status(PageStatus::Connected(name.clone()));
                        ui.send(UiEvent::Setup(SetupStatus::Progress(format!("Connected to {name}."))));
                        std::thread::sleep(LINGER);
                        break Some(network.ssid);
                    }
                    Err(e) => {
                        log::warn!("setup: joining {name:?} failed: {e:#}");
                        let message = failure_message(&name);
                        set_status(PageStatus::Failed(message.clone()));
                        ui.send(UiEvent::Setup(SetupStatus::Failed(message)));
                    }
                }
            }
            Ok(Command::CancelSetup) => break None,
            Ok(Command::StartSetup | Command::NetworksChanged | Command::WebChanged) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };

    drop(portal);
    ui.send(UiEvent::Setup(SetupStatus::Closed));
    Ok(match joined {
        Some(ssid) => {
            // Drop the access point but keep the station link.
            // SAFETY: plain mode change on a started driver.
            if let Err(e) = sys::esp!(unsafe { sys::esp_wifi_set_mode(sys::wifi_mode_t_WIFI_MODE_STA) }) {
                log::warn!("closing the hotspot: {e}");
            }
            Mode::Connected { ssid }
        }
        None => {
            restore_station(wifi);
            if crate::settings::current().wifi.is_empty() { Mode::Off } else { Mode::Searching { failures: 0 } }
        }
    })
}

fn restore_station(wifi: &mut BlockingWifi<EspWifi<'static>>) {
    let result = wifi
        .stop()
        .and_then(|()| wifi.set_configuration(&Configuration::Client(idle_client())))
        .and_then(|()| wifi.start());
    if let Err(e) = result {
        log::error!("restoring Wi-Fi station mode: {e}");
    }
}

/// Visible networks, strongest first, one entry per name.
fn scan(wifi: &mut BlockingWifi<EspWifi<'static>>) -> Vec<(String, i8, bool)> {
    let mut found = match wifi.scan() {
        Ok(found) => found,
        Err(e) => {
            log::warn!("setup scan failed: {e}");
            return Vec::new();
        }
    };
    found.sort_by_key(|ap| std::cmp::Reverse(ap.signal_strength));
    let mut networks: Vec<(String, i8, bool)> = Vec::new();
    for ap in found {
        let name = ap.ssid.as_str();
        if !name.is_empty() && !networks.iter().any(|(n, ..)| n == name) {
            networks.push((name.to_owned(), ap.signal_strength, matches!(ap.auth_method, Some(AuthMethod::None) | None)));
        }
    }
    networks.truncate(20);
    networks
}

fn hotspot_ssid() -> String {
    let mut mac = [0u8; 6];
    // SAFETY: writes six bytes into `mac`.
    unsafe { sys::esp_read_mac(mac.as_mut_ptr(), sys::esp_mac_type_t_ESP_MAC_WIFI_SOFTAP) };
    format!("W7C-{:02X}{:02X}", mac[4], mac[5])
}

/// Nine characters from an alphabet without look-alikes, in groups of three: `k7m-p2x-9qr`.
fn random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut out = String::with_capacity(11);
    for i in 0..9 {
        if i > 0 && i % 3 == 0 {
            out.push('-');
        }
        // SAFETY: hardware RNG (true random while the radio is on).
        let r = unsafe { sys::esp_random() } as usize;
        out.push(char::from(ALPHABET[r % ALPHABET.len()]));
    }
    out
}

/// The page server and DNS responder; both stop when this is dropped.
struct Portal {
    _server: EspHttpServer<'static>,
    dns_stop: Arc<AtomicBool>,
}

impl Drop for Portal {
    fn drop(&mut self) {
        self.dns_stop.store(true, Ordering::Relaxed);
    }
}

impl Portal {
    fn start(ip: Ipv4Addr, shared: Arc<Mutex<Shared>>) -> Result<Self> {
        let dns_stop = Arc::new(AtomicBool::new(false));
        start_dns(ip, dns_stop.clone())?;
        let mut server = EspHttpServer::new(&HttpConfiguration {
            stack_size: 6 * 1024,
            max_open_sockets: 3,
            max_uri_handlers: 6,
            uri_match_wildcard: true,
            lru_purge_enable: true,
            ..Default::default()
        })
        .context("starting the setup page server")?;

        server.fn_handler::<anyhow::Error, _>("/", Method::Get, |req| {
            req.into_response(200, None, &[("Content-Type", "text/html; charset=utf-8"), ("Cache-Control", "no-store")])?
                .write_all(PAGE.as_bytes())?;
            Ok(())
        })?;

        let s = shared.clone();
        server.fn_handler::<anyhow::Error, _>("/scan", Method::Get, move |req| {
            let networks = s.lock().expect("portal state").networks.clone();
            let list: Vec<serde_json::Value> = networks
                .iter()
                .map(|(ssid, rssi, open)| serde_json::json!({ "ssid": ssid, "rssi": rssi, "open": open }))
                .collect();
            json(req, 200, &serde_json::Value::Array(list))
        })?;

        let s = shared.clone();
        server.fn_handler::<anyhow::Error, _>("/status", Method::Get, move |req| {
            let status = s.lock().expect("portal state").status.clone();
            let (state, message) = match status {
                PageStatus::Waiting => ("waiting", String::new()),
                PageStatus::Trying(ssid) => ("trying", format!("Trying {ssid}…")),
                PageStatus::Failed(message) => ("failed", message),
                PageStatus::Connected(ssid) => {
                    ("connected", format!("Connected to {ssid}. The device is online; you can close this page."))
                }
            };
            json(req, 200, &serde_json::json!({ "state": state, "message": message }))
        })?;

        let s = shared;
        server.fn_handler::<anyhow::Error, _>("/connect", Method::Post, move |mut req| {
            let mut body = [0u8; FORM_MAX_BYTES + 1];
            let mut len = 0;
            while len < body.len() {
                match req.read(&mut body[len..])? {
                    0 => break,
                    n => len += n,
                }
            }
            let network = parse_form(&body[..len]).and_then(|fields| {
                let field = |name: &str| fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
                let ssid = Ssid::try_from(field("ssid").unwrap_or_default()).map_err(|e| e.to_string())?;
                let password =
                    WifiPassword::try_from(field("password").unwrap_or_default()).map_err(|e| e.to_string())?;
                Ok(WifiNetwork { ssid, password })
            });
            match network {
                Err(message) => json(req, 400, &serde_json::json!({ "error": message })),
                Ok(_) if matches!(s.lock().expect("portal state").status, PageStatus::Trying(_)) => {
                    json(req, 409, &serde_json::json!({ "error": "Already trying a network; wait a moment." }))
                }
                Ok(network) => {
                    s.lock().expect("portal state").status = PageStatus::Trying(network.ssid.as_str().into());
                    super::command(Command::SetupConnect(network));
                    json(req, 200, &serde_json::json!({ "ok": true }))
                }
            }
        })?;

        // Everything else (phones' captive-portal probes): send them to the page.
        let location = format!("http://{ip}/");
        server.fn_handler::<anyhow::Error, _>("/*", Method::Get, move |req| {
            req.into_response(302, Some("Found"), &[("Location", location.as_str()), ("Cache-Control", "no-store")])?;
            Ok(())
        })?;

        Ok(Self { _server: server, dns_stop })
    }
}

fn json(
    req: esp_idf_svc::http::server::Request<&mut esp_idf_svc::http::server::EspHttpConnection<'_>>,
    status: u16,
    value: &serde_json::Value,
) -> Result<()> {
    req.into_response(status, None, &[("Content-Type", "application/json"), ("Cache-Control", "no-store")])?
        .write_all(value.to_string().as_bytes())?;
    Ok(())
}

/// Answers DNS queries on port 53 until `stop` is set.
fn start_dns(ip: Ipv4Addr, stop: Arc<AtomicBool>) -> Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 53)).context("binding DNS port 53")?;
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    let ip = ip.octets();
    spawn(c"dns", Core::Core0, 3, Stack::Psram(4 * 1024), move || {
        let mut buf = [0u8; DNS_MAX];
        while !stop.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((n, from)) => {
                    if let Some(answer) = dns_answer(&buf[..n], ip) {
                        socket.send_to(&answer, from).ok();
                    }
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => {
                    log::warn!("DNS responder: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
    })?;
    Ok(())
}

/// The setup page: pick a network, enter its password, watch the result.
const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Wi-Fi setup</title>
<style>
:root{color-scheme:light dark;--a:#17847b}
body{font:17px/1.4 system-ui,sans-serif;margin:0;padding:24px 16px;max-width:440px;margin:auto}
h1{font-size:22px;margin:0 0 4px}p{margin:0 0 16px;opacity:.75}
label{display:block;font-weight:600;margin:16px 0 6px}
select,input,button{width:100%;box-sizing:border-box;font:inherit;padding:12px;border-radius:10px;border:1px solid #8888}
button{background:var(--a);color:#fff;border:0;font-weight:700;margin-top:20px}
button:disabled{opacity:.5}
#msg{margin-top:16px;min-height:1.4em}.bad{color:#c8372b}.good{color:#2f8f3e}
</style></head><body>
<h1>Connect the device to Wi-Fi</h1>
<p>Choose your network and enter its password. The device's screen shows the result too.</p>
<form id="f">
<label for="pick">Network</label>
<select id="pick"><option value="">Loading…</option></select>
<input id="ssid" name="ssid" placeholder="Network name" maxlength="32" style="display:none;margin-top:8px" autocapitalize="off" autocomplete="off">
<label for="pw">Password</label>
<input id="pw" name="password" type="password" maxlength="63" autocomplete="off">
<button id="go">Connect</button>
</form>
<div id="msg"></div>
<script>
const $=id=>document.getElementById(id);
const other="\u0000other";
fetch("/scan").then(r=>r.json()).then(list=>{
  const pick=$("pick");pick.innerHTML="";
  for(const n of list){const o=document.createElement("option");o.value=n.ssid;o.textContent=n.ssid+(n.open?" (open)":"");pick.append(o);}
  const o=document.createElement("option");o.value=other;o.textContent="Other network…";pick.append(o);
  pick.onchange();
});
$("pick").onchange=()=>{const manual=$("pick").value===other;$("ssid").style.display=manual?"":"none";};
function show(text,cls){const m=$("msg");m.textContent=text;m.className=cls||"";}
function poll(){fetch("/status").then(r=>r.json()).then(s=>{
  if(s.state==="trying"){show(s.message);setTimeout(poll,1000);}
  else if(s.state==="failed"){show(s.message,"bad");$("go").disabled=false;}
  else if(s.state==="connected"){show(s.message,"good");}
  else setTimeout(poll,1000);
}).catch(()=>setTimeout(poll,1500));}
$("f").onsubmit=e=>{e.preventDefault();
  const ssid=$("pick").value===other?$("ssid").value:$("pick").value;
  const body=new URLSearchParams({ssid:ssid,password:$("pw").value});
  $("go").disabled=true;show("Sending…");
  fetch("/connect",{method:"POST",body}).then(r=>r.json()).then(r=>{
    if(r.error){show(r.error,"bad");$("go").disabled=false;}else poll();
  }).catch(()=>{show("The device didn't answer. Are you still on its hotspot?","bad");$("go").disabled=false;});
};
</script></body></html>
"#;

