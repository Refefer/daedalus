//! Settings storage: one JSON blob (`voice_core::settings`) in NVS, namespace `w7c`.
//!
//! The current settings live here, shared by every thread. Changes are applied with [`update`]
//! and written by the main thread ([`Store::run`]), debounced, because a flash write needs the
//! writing task's stack in internal RAM (most of our threads have PSRAM stacks) and a slider
//! drag shouldn't wear the flash.
//!
//! Secrets (Wi-Fi passwords, API keys) are stored in plain NVS; see docs/security.md.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use voice_core::settings::{BaseUrl, Identifier, Secret, Settings, WifiNetwork};

const NAMESPACE: &str = "w7c";
const KEY: &str = "settings";
/// Writes wait this long for further changes.
const DEBOUNCE: Duration = Duration::from_secs(2);

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);
static SAVES: OnceLock<Mutex<Sender<()>>> = OnceLock::new();

/// The current settings.
pub fn current() -> Settings {
    CURRENT.lock().expect("settings lock").clone().unwrap_or_default()
}

/// Changes the settings and schedules a save; returns the new settings.
pub fn update(edit: impl FnOnce(&mut Settings)) -> Settings {
    let updated = {
        let mut current = CURRENT.lock().expect("settings lock");
        let settings = current.get_or_insert_with(Settings::default);
        edit(settings);
        settings.clone()
    };
    if let Some(saves) = SAVES.get() {
        saves.lock().expect("save channel").send(()).ok();
    }
    updated
}

/// Persists settings in NVS.
pub struct Store {
    nvs: EspNvs<NvsDefault>,
    saves: Receiver<()>,
}

impl Store {
    /// Opens the store and loads the settings into [`current`]. Missing settings are seeded
    /// from the build environment (`firmware/local.env`) and saved.
    pub fn open(partition: EspDefaultNvsPartition) -> Result<Self> {
        let nvs = EspNvs::new(partition, NAMESPACE, true).context("opening NVS")?;
        let (tx, saves) = mpsc::channel();
        SAVES.set(Mutex::new(tx)).ok();
        let store = Self { nvs, saves };
        let (settings, seeded) = match store.read() {
            Ok(Some(settings)) => (settings, false),
            Ok(None) => {
                log::info!("no stored settings; starting from defaults and the build environment");
                (from_build_env(), true)
            }
            Err(e) => {
                log::error!("{e:#}; starting from defaults");
                (Settings::default(), true)
            }
        };
        // Debug output redacts secrets.
        log::info!("settings: {settings:?}");
        *CURRENT.lock().expect("settings lock") = Some(settings);
        if seeded {
            update(|_| {});
        }
        Ok(store)
    }

    fn read(&self) -> Result<Option<Settings>> {
        let Some(len) = self.nvs.blob_len(KEY)? else { return Ok(None) };
        let mut buffer = vec![0u8; len];
        let Some(bytes) = self.nvs.get_blob(KEY, &mut buffer)? else { return Ok(None) };
        let (settings, warnings) = Settings::from_json(bytes).context("reading stored settings")?;
        for warning in warnings {
            log::warn!("stored settings: {warning}");
        }
        Ok(Some(settings))
    }

    /// Writes settings as they change; never returns. Run on a thread with an internal-RAM
    /// stack (the main task).
    pub fn run(self) -> ! {
        loop {
            if self.saves.recv().is_err() {
                // No senders can exist while SAVES holds one; idle rather than spin.
                std::thread::sleep(Duration::from_secs(3600));
                continue;
            }
            // Wait for changes to settle.
            loop {
                match self.saves.recv_timeout(DEBOUNCE) {
                    Ok(()) => continue,
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                }
            }
            let json = current().to_json();
            match self.nvs.set_blob(KEY, json.as_bytes()) {
                Ok(()) => log::info!("settings saved ({} bytes)", json.len()),
                Err(e) => log::error!("saving settings: {e:#}"),
            }
        }
    }
}

/// Defaults plus what `firmware/local.env` provided at build time.
fn from_build_env() -> Settings {
    let mut settings = Settings::default();
    if let Some(ssid) = option_env!("W7C_WIFI_SSID") {
        let password = option_env!("W7C_WIFI_PASSWORD").unwrap_or("");
        match (ssid.try_into(), password.try_into()) {
            (Ok(ssid), Ok(password)) => settings.wifi.add(WifiNetwork { ssid, password }),
            _ => log::warn!("build-time Wi-Fi credentials are invalid; ignored"),
        }
    }
    let assistant = &mut settings.assistant;
    assistant.base_url = option_env!("LLM_BASE_URL").and_then(|v| BaseUrl::try_from(v).ok());
    assistant.chat_model = option_env!("LLM_MODEL").and_then(|v| Identifier::try_from(v).ok());
    assistant.api_key = option_env!("LLM_API_KEY").and_then(|v| Secret::try_from(v).ok());
    settings
}
