//! Settings storage: one JSON blob (`voice_core::settings`) in NVS, namespace `w7c`, plus the
//! pinned home scene, the owner's MCP tool approvals and the web page's credentials (certificate,
//! key, token). Approvals are kept apart from the settings document, so posting settings can't
//! approve tools: only the approval page's own requests can.
//!
//! The current settings live here, shared by every thread. Changes are applied with [`update`]
//! and written by the main thread ([`Store::run`]), debounced, because a flash write needs the
//! writing task's stack in internal RAM (most of our threads have PSRAM stacks) and a slider
//! drag shouldn't wear the flash.
//!
//! Secrets (Wi-Fi passwords, API keys) are stored in plain NVS; see docs/security.md.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use voice_core::mcp::ToolGrants;
use voice_core::scene::Scene;
use voice_core::settings::{Assistant, BaseUrl, ChatOptions, Identifier, Secret, Settings, WifiNetwork};
use voice_core::web::Token;
use w7c_ui::{UiEvent, UiHandle};

const NAMESPACE: &str = "w7c";
const KEY: &str = "settings";
/// The pinned home scene (JSON), when the agent has pinned one.
const HOME_KEY: &str = "home";
/// The approved MCP tools (JSON, `voice_core::mcp::ToolGrants`).
const GRANTS_KEY: &str = "mcp_grants";
/// OAuth tokens by MCP server (JSON, `crate::oauth`).
const OAUTH_KEY: &str = "oauth_tokens";
/// The web page's certificate and private key (PEM) and access token.
const WEB_CERT_KEY: &str = "web_cert";
const WEB_PRIVATE_KEY: &str = "web_key";
const WEB_TOKEN_KEY: &str = "web_token";
/// Writes wait this long for further changes.
const DEBOUNCE: Duration = Duration::from_secs(2);

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);
static HOME: Mutex<Option<String>> = Mutex::new(None);
static GRANTS: Mutex<Option<ToolGrants>> = Mutex::new(None);
static OAUTH: Mutex<Option<String>> = Mutex::new(None);
static SAVES: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
static WEB: Mutex<Option<WebKeys>> = Mutex::new(None);
/// Counts changes, so an editor can tell its copy is stale.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// The web page's TLS certificate and key (PEM) and its access token.
#[derive(Clone, PartialEq, Eq)]
pub struct WebKeys {
    pub cert: String,
    pub key: String,
    pub token: Token,
}

/// The web page's credentials, once made.
pub fn web_keys() -> Option<WebKeys> {
    WEB.lock().expect("web keys lock").clone()
}

/// Stores new web credentials (written to flash by the store).
pub fn set_web_keys(keys: WebKeys) {
    *WEB.lock().expect("web keys lock") = Some(keys);
    schedule_save();
}

/// How many times the settings have changed since boot.
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// The current settings.
pub fn current() -> Settings {
    CURRENT.lock().expect("settings lock").clone().unwrap_or_default()
}

/// The pinned home scene, if one is stored.
pub fn home() -> Option<Scene> {
    let json = HOME.lock().expect("home lock").clone()?;
    Scene::parse(&json).map_err(|e| log::warn!("stored home scene: {e}")).ok()
}

/// Stores `scene` as the home scene.
pub fn save_home(scene: &Scene) {
    *HOME.lock().expect("home lock") = Some(scene.to_json());
    schedule_save();
}

/// The approved MCP tools, for servers still configured.
pub fn grants() -> ToolGrants {
    let mut grants = GRANTS.lock().expect("grants lock").clone().unwrap_or_default();
    let settings = current();
    let names: Vec<&str> = settings.mcp.iter().map(|s| s.name.as_str()).collect();
    grants.retain_servers(&names);
    grants
}

/// Changes the approved MCP tools and schedules a save.
pub fn update_grants<R>(edit: impl FnOnce(&mut ToolGrants) -> R) -> R {
    let result = {
        let mut grants = GRANTS.lock().expect("grants lock");
        edit(grants.get_or_insert_with(ToolGrants::default))
    };
    schedule_save();
    result
}

/// The stored OAuth tokens (JSON, owned by `crate::oauth`).
pub fn oauth_tokens() -> Option<String> {
    OAUTH.lock().expect("oauth lock").clone()
}

/// Replaces the stored OAuth tokens and schedules a save.
pub fn set_oauth_tokens(json: String) {
    *OAUTH.lock().expect("oauth lock") = Some(json);
    schedule_save();
}

fn schedule_save() {
    if let Some(saves) = SAVES.get() {
        saves.lock().expect("save channel").send(()).ok();
    }
}

/// Changes the settings and schedules a save; returns the new settings.
pub fn update(edit: impl FnOnce(&mut Settings)) -> Settings {
    let updated = {
        let mut current = CURRENT.lock().expect("settings lock");
        let settings = current.get_or_insert_with(Settings::default);
        edit(settings);
        settings.clone()
    };
    GENERATION.fetch_add(1, Ordering::Relaxed);
    schedule_save();
    updated
}

/// Replaces the settings (from the web page) and applies what changed: the UI applies display,
/// volume and time zone; the network thread reconnects or restarts the web page as needed.
pub fn apply(new: Settings) -> Settings {
    let old = current();
    let applied = update(|s| *s = new);
    UiHandle.send(UiEvent::Settings(Box::new(applied.clone())));
    if old.wifi != applied.wifi {
        crate::net::networks_changed();
    }
    if old.web != applied.web {
        crate::net::web_changed();
    }
    applied
}

/// Persists settings in NVS.
pub struct Store {
    nvs: EspNvs<NvsDefault>,
    saves: Receiver<()>,
    /// What was last written, to skip unchanged blobs.
    written: Written,
}

#[derive(Default)]
struct Written {
    settings: String,
    home: Option<String>,
    grants: Option<String>,
    oauth: Option<String>,
    web: Option<WebKeys>,
}

impl Store {
    /// Opens the store and loads the settings into [`current`]. Missing settings are seeded
    /// from the build environment (`firmware/local.env`) and saved.
    pub fn open(partition: EspDefaultNvsPartition) -> Result<Self> {
        let nvs = EspNvs::new(partition, NAMESPACE, true).context("opening NVS")?;
        let (tx, saves) = mpsc::channel();
        SAVES.set(Mutex::new(tx)).ok();
        let mut store = Self { nvs, saves, written: Written::default() };
        let (mut settings, seeded) = match store.read() {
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
        let filled = fill_from_build_env(&mut settings);
        // Debug output redacts secrets.
        log::info!("settings: {settings:?}");
        store.written.settings = if seeded || filled { String::new() } else { settings.to_json() };
        *CURRENT.lock().expect("settings lock") = Some(settings);
        let home = store.read_home();
        store.written.home = home.clone();
        *HOME.lock().expect("home lock") = home;
        let grants = store.read_text(GRANTS_KEY);
        *GRANTS.lock().expect("grants lock") = grants.as_deref().and_then(|json| {
            serde_json::from_str(json).map_err(|e| log::warn!("stored tool approvals: {e}; none kept")).ok()
        });
        store.written.grants = grants;
        let oauth = store.read_text(OAUTH_KEY);
        *OAUTH.lock().expect("oauth lock") = oauth.clone();
        store.written.oauth = oauth;
        let web = store.read_web();
        store.written.web = web.clone();
        *WEB.lock().expect("web keys lock") = web;
        if seeded || filled {
            schedule_save();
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

    fn read_text(&self, key: &str) -> Option<String> {
        let len = self.nvs.blob_len(key).ok()??;
        let mut buffer = vec![0u8; len];
        let bytes = self.nvs.get_blob(key, &mut buffer).ok()??;
        String::from_utf8(bytes.to_vec()).ok()
    }

    fn read_home(&self) -> Option<String> {
        self.read_text(HOME_KEY)
    }

    fn read_web(&self) -> Option<WebKeys> {
        let cert = self.read_text(WEB_CERT_KEY)?;
        let key = self.read_text(WEB_PRIVATE_KEY)?;
        let token = Token::parse(&self.read_text(WEB_TOKEN_KEY)?)?;
        Some(WebKeys { cert, key, token })
    }

    fn write_web(&mut self, keys: &WebKeys) -> Result<()> {
        let old = self.written.web.as_ref();
        if old.is_none_or(|o| o.cert != keys.cert || o.key != keys.key) {
            self.nvs.set_blob(WEB_CERT_KEY, keys.cert.as_bytes())?;
            self.nvs.set_blob(WEB_PRIVATE_KEY, keys.key.as_bytes())?;
        }
        self.nvs.set_blob(WEB_TOKEN_KEY, keys.token.as_str().as_bytes())?;
        Ok(())
    }

    /// Writes settings as they change; never returns. Run on a thread with an internal-RAM
    /// stack (the main task).
    pub fn run(mut self) -> ! {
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
            if json != self.written.settings {
                match self.nvs.set_blob(KEY, json.as_bytes()) {
                    Ok(()) => {
                        log::info!("settings saved ({} bytes)", json.len());
                        self.written.settings = json;
                    }
                    Err(e) => log::error!("saving settings: {e:#}"),
                }
            }
            let home = HOME.lock().expect("home lock").clone();
            if home != self.written.home
                && let Some(json) = &home
            {
                match self.nvs.set_blob(HOME_KEY, json.as_bytes()) {
                    Ok(()) => {
                        log::info!("home scene saved ({} bytes)", json.len());
                        self.written.home = home;
                    }
                    Err(e) => log::error!("saving the home scene: {e:#}"),
                }
            }
            let grants = GRANTS.lock().expect("grants lock").as_ref().and_then(|g| serde_json::to_string(g).ok());
            if grants != self.written.grants
                && let Some(json) = &grants
            {
                match self.nvs.set_blob(GRANTS_KEY, json.as_bytes()) {
                    Ok(()) => {
                        log::info!("tool approvals saved ({} bytes)", json.len());
                        self.written.grants = grants;
                    }
                    Err(e) => log::error!("saving the tool approvals: {e:#}"),
                }
            }
            let oauth = oauth_tokens();
            if oauth != self.written.oauth
                && let Some(json) = &oauth
            {
                match self.nvs.set_blob(OAUTH_KEY, json.as_bytes()) {
                    Ok(()) => {
                        log::info!("OAuth tokens saved");
                        self.written.oauth = oauth;
                    }
                    Err(e) => log::error!("saving the OAuth tokens: {e:#}"),
                }
            }
            let web = web_keys();
            if web != self.written.web
                && let Some(keys) = &web
            {
                match self.write_web(keys) {
                    Ok(()) => {
                        log::info!("web credentials saved");
                        self.written.web = web;
                    }
                    Err(e) => log::error!("saving the web credentials: {e:#}"),
                }
            }
        }
    }
}

/// Fills assistant settings that are still unset from `firmware/local.env` (at every boot, so
/// adding a value there and reflashing takes effect). Returns whether anything changed.
fn fill_from_build_env(settings: &mut Settings) -> bool {
    let a = &mut settings.assistant;
    let filled = |a: &Assistant| {
        (a.base_url.is_some(), a.chat_model.is_some(), a.api_key.is_some(), a.headers.is_empty(), a.check_params.is_some())
    };
    let before = filled(a);
    if a.base_url.is_none() {
        a.base_url = option_env!("LLM_BASE_URL").and_then(|v| BaseUrl::try_from(v).ok());
    }
    if a.chat_model.is_none() {
        a.chat_model = option_env!("LLM_MODEL").and_then(|v| Identifier::try_from(v).ok());
    }
    if a.api_key.is_none() {
        a.api_key = option_env!("LLM_API_KEY").and_then(|v| Secret::try_from(v).ok());
    }
    if a.check_params.is_none()
        && let Some(json) = option_env!("LLM_CHECK_PARAMS")
    {
        match serde_json::from_str(json) {
            Ok(params) => a.check_params = Some(params),
            Err(e) => log::warn!("LLM_CHECK_PARAMS in local.env: {e}"),
        }
    }
    if a.headers.is_empty()
        && let Some(json) = option_env!("LLM_HEADERS")
    {
        match serde_json::from_str(json) {
            Ok(headers) => a.headers = headers,
            Err(e) => log::warn!("LLM_HEADERS in local.env: {e}"),
        }
    }
    let mut changed = before != filled(a);
    if let Some(options) = fill_chat_options(&a.chat)
        && options != a.chat
    {
        a.chat = options;
        changed = true;
    }
    changed
}

/// `current` with each chat option that is still at its default replaced by the one from
/// `LLM_TEMPERATURE`, `LLM_TOP_P`, `LLM_MAX_TOKENS`, `LLM_STOP` (`|`-separated),
/// `LLM_CHAT_TEMPLATE_KWARGS` and `LLM_EXTRA_PARAMS` (JSON objects), `LLM_TIMEOUT_S` and
/// `LLM_MAX_TOOL_ROUNDS`. `None` when none of them is set.
fn fill_chat_options(current: &ChatOptions) -> Option<ChatOptions> {
    use serde_json::Value;
    let defaults = serde_json::to_value(ChatOptions::default()).ok()?;
    let Value::Object(mut object) = serde_json::to_value(current).ok()? else { return None };
    let mut found = false;
    let number = |v: &str| v.trim().parse::<f64>().ok().map(Value::from);
    let integer = |v: &str| v.trim().parse::<u64>().ok().map(Value::from);
    let json = |v: &str| serde_json::from_str::<Value>(v).ok();
    let stops = |v: &str| Some(Value::from(v.split('|').map(str::to_owned).collect::<Vec<_>>()));
    let fields: [(&str, Option<&str>, &dyn Fn(&str) -> Option<Value>); 8] = [
        ("temperature", option_env!("LLM_TEMPERATURE"), &number),
        ("top_p", option_env!("LLM_TOP_P"), &number),
        ("max_tokens", option_env!("LLM_MAX_TOKENS"), &integer),
        ("stop", option_env!("LLM_STOP"), &stops),
        ("chat_template_kwargs", option_env!("LLM_CHAT_TEMPLATE_KWARGS"), &json),
        ("extra_params", option_env!("LLM_EXTRA_PARAMS"), &json),
        ("timeout_s", option_env!("LLM_TIMEOUT_S"), &integer),
        ("max_tool_rounds", option_env!("LLM_MAX_TOOL_ROUNDS"), &integer),
    ];
    for (key, raw, parse) in fields {
        let Some(raw) = raw.filter(|r| !r.trim().is_empty()) else { continue };
        found = true;
        if object.get(key) != defaults.get(key) {
            continue; // set on the device
        }
        match parse(raw) {
            Some(value) => {
                object.insert(key.into(), value);
            }
            None => log::warn!("local.env: can't read the {key} chat option; ignored"),
        }
    }
    if !found {
        return None;
    }
    serde_json::from_value(Value::Object(object)).map_err(|e| log::warn!("local.env chat options: {e}; ignored")).ok()
}

/// Defaults plus the Wi-Fi network `firmware/local.env` provided at build time (first boot).
fn from_build_env() -> Settings {
    let mut settings = Settings::default();
    if let Some(ssid) = option_env!("W7C_WIFI_SSID") {
        let password = option_env!("W7C_WIFI_PASSWORD").unwrap_or("");
        match (ssid.try_into(), password.try_into()) {
            (Ok(ssid), Ok(password)) => settings.wifi.add(WifiNetwork { ssid, password }),
            _ => log::warn!("build-time Wi-Fi credentials are invalid; ignored"),
        }
    }
    settings
}
