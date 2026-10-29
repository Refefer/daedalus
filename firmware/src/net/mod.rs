//! Networking (M0/S4 spike): Wi-Fi station from build-time credentials, and periodic HTTP and
//! HTTPS requests as load while audio and UI run.
//!
//! Build-time settings come from the gitignored `firmware/local.env` (see `scripts/build.sh`):
//! `W7C_WIFI_SSID`, `W7C_WIFI_PASSWORD`, optionally `LLM_BASE_URL` (an OpenAI-compatible
//! endpoint, e.g. the xzl gateway, including `/v1`) and `W7C_TLS_TEST_URL`.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use embedded_svc::http::client::Client;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::http::client::{Configuration as HttpConfiguration, EspHttpConnection};
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi};

use crate::task::{Stack, spawn, stack_left};

const SSID: Option<&str> = option_env!("W7C_WIFI_SSID");
const PASSWORD: Option<&str> = option_env!("W7C_WIFI_PASSWORD");
const LLM_BASE_URL: Option<&str> = option_env!("LLM_BASE_URL");
/// Any HTTPS URL the device may fetch; only the TLS handshake and transfer matter.
const TLS_TEST_URL: &str = match option_env!("W7C_TLS_TEST_URL") {
    Some(url) => url,
    None => "https://example.com/",
};
const REQUEST_EVERY: Duration = Duration::from_secs(10);

/// The Wi-Fi driver, created early (its task needs internal RAM before the heap fragments) and
/// started later with [`Network::start`].
pub struct Network {
    wifi: BlockingWifi<EspWifi<'static>>,
    ssid: &'static str,
    password: &'static str,
}

impl Network {
    /// Initialises the Wi-Fi driver; `None` without built-in credentials.
    pub fn init(modem: Modem<'static>, sysloop: EspSystemEventLoop) -> Result<Option<Self>> {
        let (Some(ssid), Some(password)) = (SSID, PASSWORD) else {
            log::warn!("no Wi-Fi credentials built in (firmware/local.env); networking off");
            return Ok(None);
        };
        // No NVS: Wi-Fi settings stay in RAM, so the network thread never writes flash and its
        // stack can live in PSRAM.
        // SAFETY: plain driver init (see components/w7c_shim); must precede EspWifi::new.
        sys::esp!(unsafe { sys::w7c_wifi_init() })?;
        let wifi = BlockingWifi::wrap(EspWifi::new(modem, sysloop.clone(), None)?, sysloop)?;
        crate::internal_ram("Wi-Fi driver");
        Ok(Some(Self { wifi, ssid, password }))
    }

    /// Connects and runs the request loop on a background thread.
    pub fn start(self) -> Result<()> {
        spawn(c"net", Core::Core0, 4, Stack::Psram(12 * 1024), move || {
            if let Err(e) = run(self) {
                log::error!("network stopped: {e:#}");
            }
        })?;
        Ok(())
    }
}

fn run(net: Network) -> Result<()> {
    let Network { mut wifi, ssid, password } = net;
    wifi.set_configuration(&Configuration::Client(ClientConfiguration {
        ssid: ssid.try_into().map_err(|_| anyhow::anyhow!("SSID too long"))?,
        password: password.try_into().map_err(|_| anyhow::anyhow!("password too long"))?,
        ..Default::default()
    }))?;
    wifi.start()?;
    crate::internal_ram("Wi-Fi start");
    loop {
        match wifi.connect().and_then(|()| wifi.wait_netif_up()) {
            Ok(()) => break,
            Err(e) => {
                log::warn!("Wi-Fi connect failed: {e}; retrying");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
    let ip = wifi.wifi().sta_netif().get_ip_info()?;
    log::info!("Wi-Fi up: {} via {}", ip.ip, ip.subnet.gateway);
    crate::internal_ram("Wi-Fi connected");

    let mut round = 0u32;
    loop {
        round += 1;
        if let Some(base) = LLM_BASE_URL {
            report("HTTP", &format!("{}/models", base.trim_end_matches('/')), round);
        }
        report("HTTPS", TLS_TEST_URL, round);
        if !wifi.is_connected().unwrap_or(false) {
            log::warn!("Wi-Fi dropped; reconnecting");
            let _ = wifi.connect().and_then(|()| wifi.wait_netif_up());
        }
        std::thread::sleep(REQUEST_EVERY);
    }
}

fn report(kind: &str, url: &str, round: u32) {
    let started = Instant::now();
    match get(url) {
        Ok((status, bytes)) => log::info!(
            "{kind} #{round} {url}: {status}, {bytes} bytes in {} ms (net stack left {} B)",
            started.elapsed().as_millis(),
            stack_left()
        ),
        Err(e) => log::warn!("{kind} #{round} {url} failed: {e:#}"),
    }
    if round <= 2 {
        crate::internal_ram(&format!("{kind} request"));
    }
}

/// GETs `url`, returning the status and body size.
fn get(url: &str) -> Result<(u16, usize)> {
    let config = HttpConfiguration {
        crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
        timeout: Some(Duration::from_secs(10)),
        ..Default::default()
    };
    let mut client = Client::wrap(EspHttpConnection::new(&config).context("HTTP client")?);
    let mut response = client.get(url)?.submit()?;
    let status = response.status();
    let mut buf = [0u8; 512];
    let mut bytes = 0;
    loop {
        match response.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes += n,
            Err(e) => bail!("reading the body: {e:?}"),
        }
    }
    Ok((status, bytes))
}
