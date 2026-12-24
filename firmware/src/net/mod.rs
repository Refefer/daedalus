//! Networking: Wi-Fi station over the saved networks, network time, and the Wi-Fi setup
//! hotspot (`setup`).
//!
//! One thread owns the Wi-Fi driver and runs a small state machine; other threads steer it with
//! [`start_setup`], [`cancel_setup`] and [`networks_changed`], and it reports to the UI.

mod setup;
mod time;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};
use voice_core::settings::{Ssid, WifiNetwork};
use w7c_ui::{UiEvent, UiHandle, WifiStatus};

use crate::task::{Stack, spawn};

/// What other threads ask of the network thread.
#[derive(Debug)]
enum Command {
    StartSetup,
    CancelSetup,
    /// The saved networks changed (one was forgotten).
    NetworksChanged,
    /// From the setup page: try this network.
    SetupConnect(WifiNetwork),
    /// The web page was turned on or off.
    WebChanged,
}

static COMMANDS: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();
/// The last reported Wi-Fi status.
static STATUS: Mutex<Option<WifiStatus>> = Mutex::new(None);

/// Reports Wi-Fi status to the UI (and keeps it for [`describe`]).
fn report(ui: &UiHandle, status: WifiStatus) {
    *STATUS.lock().expect("status lock") = Some(status.clone());
    ui.send(UiEvent::Wifi(status));
}

/// The Wi-Fi state in words, for the agent.
pub fn describe() -> String {
    match STATUS.lock().expect("status lock").clone() {
        Some(WifiStatus::Connected { ssid, rssi, ip }) => format!("connected to {ssid} ({rssi} dBm, {ip})"),
        Some(WifiStatus::Connecting { ssid }) => format!("connecting to {ssid}"),
        Some(WifiStatus::Offline { .. }) => "offline, retrying".into(),
        Some(WifiStatus::Off) | None => "off".into(),
    }
}

/// The device's own address on the network, if connected (never fetched for a model).
pub fn own_address() -> Option<std::net::IpAddr> {
    match &*STATUS.lock().expect("status lock") {
        Some(WifiStatus::Connected { ip, .. }) => ip.parse().ok(),
        _ => None,
    }
}

fn command(c: Command) {
    match COMMANDS.get() {
        Some(tx) => {
            tx.lock().expect("command channel").send(c).ok();
        }
        None => log::warn!("network not running; {c:?} ignored"),
    }
}

/// Opens the Wi-Fi setup hotspot.
pub fn start_setup() {
    command(Command::StartSetup);
}

pub fn cancel_setup() {
    command(Command::CancelSetup);
}

/// Call after removing a saved network.
pub fn networks_changed() {
    command(Command::NetworksChanged);
}

/// Call after turning the web page on or off.
pub fn web_changed() {
    command(Command::WebChanged);
}

/// Retry delays after every saved network failed.
const BACKOFF: [Duration; 4] =
    [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(30), Duration::from_secs(60)];
/// How often a connected station checks the link and reports signal strength.
const LINK_CHECK: Duration = Duration::from_secs(5);
const RSSI_EVERY: Duration = Duration::from_secs(30);

/// The Wi-Fi driver, created early (its task needs internal RAM before the heap fragments) and
/// run by [`Network::start`].
pub struct Network {
    wifi: BlockingWifi<EspWifi<'static>>,
    sysloop: EspSystemEventLoop,
}

impl Network {
    pub fn init(modem: Modem<'static>, sysloop: EspSystemEventLoop) -> Result<Self> {
        // No NVS for the driver: its settings stay in RAM (ours are in `settings`), so the
        // network thread never writes flash and its stack can live in PSRAM.
        // SAFETY: plain driver init (see components/w7c_shim); must precede EspWifi::new.
        sys::esp!(unsafe { sys::w7c_wifi_init() })?;
        let wifi = BlockingWifi::wrap(EspWifi::new(modem, sysloop.clone(), None)?, sysloop.clone())?;
        crate::internal_ram("Wi-Fi driver");
        Ok(Self { wifi, sysloop })
    }

    /// Starts the network thread.
    pub fn start(self, ui: UiHandle) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        COMMANDS.set(Mutex::new(tx)).map_err(|_| anyhow!("network started twice"))?;
        setup::watch_disconnects(&self.sysloop)?;
        spawn(c"net", Core::Core0, 4, Stack::Psram(12 * 1024), move || {
            crate::alloc::prefer_psram();
            if let Err(e) = run(self, ui, rx) {
                log::error!("network stopped: {e:#}");
                report(&ui, WifiStatus::Off);
            }
        })?;
        Ok(())
    }
}

/// The network thread's state.
enum Mode {
    /// Trying the saved networks; `failures` rounds have failed so far.
    Searching { failures: usize },
    Connected { ssid: Ssid },
    Setup,
    /// No saved networks and no setup running.
    Off,
}

fn run(net: Network, ui: UiHandle, commands: Receiver<Command>) -> Result<()> {
    let Network { mut wifi, .. } = net;
    time::start(&crate::settings::current().time.ntp_server);
    wifi.set_configuration(&Configuration::Client(idle_client()))?;
    // The name the router (and its DNS) knows the device by; mDNS announces the same.
    let hostname = std::ffi::CString::new(crate::web::hostname())?;
    // SAFETY: a valid netif handle and a NUL-terminated name (copied by the call).
    if let Err(e) = sys::esp!(unsafe { sys::esp_netif_set_hostname(wifi.wifi().sta_netif().handle(), hostname.as_ptr()) }) {
        log::warn!("setting the hostname: {e}");
    }
    wifi.start()?;
    crate::internal_ram("Wi-Fi start");

    let mut mode =
        if crate::settings::current().wifi.is_empty() { Mode::Setup } else { Mode::Searching { failures: 0 } };
    loop {
        mode = match mode {
            Mode::Searching { failures } => search(&mut wifi, &ui, &commands, failures),
            Mode::Connected { ssid } => stay_connected(&mut wifi, &ui, &commands, ssid),
            Mode::Setup => setup::run(&mut wifi, &ui, &commands),
            Mode::Off => {
                report(&ui, WifiStatus::Off);
                match commands.recv() {
                    Ok(Command::StartSetup) => Mode::Setup,
                    Ok(_) if !crate::settings::current().wifi.is_empty() => Mode::Searching { failures: 0 },
                    Ok(_) => Mode::Off,
                    Err(_) => return Ok(()),
                }
            }
        };
    }
}

/// Connects to the strongest visible saved network, or waits and retries.
fn search(wifi: &mut BlockingWifi<EspWifi<'static>>, ui: &UiHandle, commands: &Receiver<Command>, failures: usize) -> Mode {
    let saved = crate::settings::current().wifi;
    if saved.is_empty() {
        return Mode::Off;
    }
    let mut candidates: Vec<(WifiNetwork, i8)> = match wifi.scan() {
        Ok(found) => saved
            .iter()
            .filter_map(|n| {
                let best = found.iter().filter(|ap| ap.ssid.as_str() == n.ssid.as_str()).map(|ap| ap.signal_strength).max();
                best.map(|rssi| (n.clone(), rssi))
            })
            .collect(),
        Err(e) => {
            log::warn!("Wi-Fi scan failed: {e}");
            // Try them all, in saved order.
            saved.iter().map(|n| (n.clone(), i8::MIN)).collect()
        }
    };
    candidates.sort_by_key(|(_, rssi)| std::cmp::Reverse(*rssi));
    for (network, _) in candidates {
        report(ui, WifiStatus::Connecting { ssid: network.ssid.as_str().into() });
        match connect(wifi, &network) {
            Ok(()) => return Mode::Connected { ssid: network.ssid },
            Err(e) => log::warn!("Wi-Fi {:?}: {e:#}", network.ssid.as_str()),
        }
    }
    let wait = BACKOFF[failures.min(BACKOFF.len() - 1)];
    report(ui, WifiStatus::Offline { retry_in_s: wait.as_secs() as u32 });
    match commands.recv_timeout(wait) {
        Ok(Command::StartSetup) => Mode::Setup,
        Ok(_) | Err(RecvTimeoutError::Timeout) => Mode::Searching { failures: failures + 1 },
        Err(RecvTimeoutError::Disconnected) => Mode::Off,
    }
}

/// Joins `network` as a station (the driver must be started in a mode with a station).
fn connect(wifi: &mut BlockingWifi<EspWifi<'static>>, network: &WifiNetwork) -> Result<()> {
    let config = client_config(network)?;
    let current = wifi.get_configuration()?;
    let config = match current {
        Configuration::Mixed(_, ap) => Configuration::Mixed(config, ap),
        _ => Configuration::Client(config),
    };
    wifi.set_configuration(&config)?;
    setup::clear_disconnect_reason();
    wifi.connect()?;
    wifi.wait_netif_up()?;
    let ip = wifi.wifi().sta_netif().get_ip_info()?;
    log::info!("Wi-Fi up on {:?}: {} via {}", network.ssid.as_str(), ip.ip, ip.subnet.gateway);
    crate::internal_ram("Wi-Fi connected");
    Ok(())
}

fn client_config(network: &WifiNetwork) -> Result<ClientConfiguration> {
    Ok(ClientConfiguration {
        ssid: network.ssid.as_str().try_into().map_err(|_| anyhow!("SSID too long"))?,
        password: network.password.as_str().try_into().map_err(|_| anyhow!("password too long"))?,
        // A minimum: WPA2 also admits WPA2/WPA3 networks.
        auth_method: if network.password.is_open() { AuthMethod::None } else { AuthMethod::WPA2Personal },
        ..Default::default()
    })
}

/// A station configuration that joins nothing (lets the driver start and scan).
pub(super) fn idle_client() -> ClientConfiguration {
    ClientConfiguration { auth_method: AuthMethod::None, ..Default::default() }
}

fn rssi() -> Option<i8> {
    // SAFETY: plain query into a zeroed out-parameter.
    unsafe {
        let mut info: sys::wifi_ap_record_t = std::mem::zeroed();
        (sys::esp_wifi_sta_get_ap_info(&mut info) == sys::ESP_OK).then_some(info.rssi)
    }
}

/// The web page, if it is turned on (and starts).
fn start_web(ip: &str) -> Option<crate::web::Web> {
    let web = if crate::settings::current().web.enabled {
        crate::web::start(ip).map_err(|e| log::error!("web page: {e:#}")).ok()
    } else {
        None
    };
    if web.is_none() {
        crate::web::report();
    }
    web
}

/// Reports the link while it lasts.
fn stay_connected(
    wifi: &mut BlockingWifi<EspWifi<'static>>,
    ui: &UiHandle,
    commands: &Receiver<Command>,
    ssid: Ssid,
) -> Mode {
    let ip = wifi.wifi().sta_netif().get_ip_info().map(|i| i.ip.to_string()).unwrap_or_default();
    let report = |rssi: i8| {
        report(ui, WifiStatus::Connected { ssid: ssid.as_str().into(), rssi, ip: ip.clone() });
    };
    report(rssi().unwrap_or(-70));
    let mut web = start_web(&ip);
    let mut reported = Instant::now();
    loop {
        match commands.recv_timeout(LINK_CHECK) {
            Ok(Command::StartSetup) => return Mode::Setup,
            Ok(Command::WebChanged) => {
                drop(web.take()); // frees the ports first
                web = start_web(&ip);
            }
            Ok(Command::NetworksChanged) if crate::settings::current().wifi.get(&ssid).is_none() => {
                log::info!("{:?} was forgotten; disconnecting", ssid.as_str());
                wifi.disconnect().ok();
                return Mode::Searching { failures: 0 };
            }
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Mode::Off,
        }
        if !wifi.is_connected().unwrap_or(false) {
            log::warn!("Wi-Fi {:?} dropped", ssid.as_str());
            return Mode::Searching { failures: 0 };
        }
        if reported.elapsed() >= RSSI_EVERY {
            reported = Instant::now();
            if let Some(rssi) = rssi() {
                report(rssi);
            }
        }
    }
}

/// Keeps the radio awake during a conversation. Otherwise it sleeps between the access point's
/// beacons (ESP-IDF's default), which made every round trip up to a tenth of a second longer, and
/// an answer takes a dozen or more.
pub fn stay_awake(on: bool) {
    let mode = if on { sys::wifi_ps_type_t_WIFI_PS_NONE } else { sys::wifi_ps_type_t_WIFI_PS_MIN_MODEM };
    // SAFETY: plain driver call; without Wi-Fi it only returns an error.
    if let Err(e) = sys::esp!(unsafe { sys::esp_wifi_set_ps(mode) }) {
        log::warn!("Wi-Fi power saving: {e}");
    }
}
