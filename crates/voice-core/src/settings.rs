//! Device settings: typed, validated on construction, stored as versioned JSON.
//!
//! Every field type checks its own invariants (`TryFrom`), and serde goes through those checks,
//! so a `Settings` value is valid by construction wherever it came from: NVS, the LAN page or a
//! test. Loading is per section: one invalid section falls back to its defaults (with a warning)
//! instead of discarding everything, so a bad URL never costs the saved Wi-Fi networks.

use std::fmt;
use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};

/// The settings schema version written by this build. 2: model-specific switches (thinking,
/// reasoning effort) moved into the free request fields. 3: providers and models, which the
/// assistant's roles pick by name.
pub const VERSION: u32 = 3;

/// A rejected value, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Invalid {}

fn invalid<T>(message: impl Into<String>) -> Result<T, Invalid> {
    Err(Invalid(message.into()))
}

/// Defines a string newtype that validates through `check` on every construction path.
macro_rules! checked_string {
    ($(#[$meta:meta])* $name:ident, $check:expr) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = Invalid;
            fn try_from(value: String) -> Result<Self, Invalid> {
                let check: fn(String) -> Result<String, Invalid> = $check;
                check(value).map(Self)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = Invalid;
            fn try_from(value: &str) -> Result<Self, Invalid> {
                Self::try_from(value.to_owned())
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

/// `Debug` prints the value (for non-secret newtypes).
macro_rules! debug_plain {
    ($name:ident) => {
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&self.0, f)
            }
        }
    };
}

/// `Debug` hides the value, so secrets never reach logs.
macro_rules! debug_redacted {
    ($name:ident) => {
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(if self.0.is_empty() { "\"\"" } else { "\"***\"" })
            }
        }
    };
}

checked_string!(
    /// A Wi-Fi network name: 1–32 bytes (802.11 limit).
    Ssid,
    |s| match s.len() {
        1..=32 => Ok(s),
        _ => invalid("an SSID must be 1–32 bytes"),
    }
);
debug_plain!(Ssid);

checked_string!(
    /// A WPA2 passphrase (8–63 printable ASCII characters), or empty for an open network.
    WifiPassword,
    |s| {
        if s.is_empty() || (8..=63).contains(&s.len()) && s.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            Ok(s)
        } else {
            invalid("a Wi-Fi password must be empty (open network) or 8–63 printable ASCII characters")
        }
    }
);
debug_redacted!(WifiPassword);

impl WifiPassword {
    pub fn is_open(&self) -> bool {
        self.0.is_empty()
    }
}

checked_string!(
    /// An API key or bearer token: 1–512 bytes without whitespace.
    Secret,
    |s| {
        if s.is_empty() || s.len() > 512 || s.chars().any(char::is_whitespace) {
            invalid("a key or token must be 1–512 characters without spaces")
        } else {
            Ok(s)
        }
    }
);
debug_redacted!(Secret);

checked_string!(
    /// An http(s) base URL with a host and no fragment; stored without a trailing slash.
    BaseUrl,
    |s| {
        let trimmed = s.trim().trim_end_matches('/');
        let rest = trimmed.strip_prefix("http://").or_else(|| trimmed.strip_prefix("https://"));
        let Some(rest) = rest else {
            return invalid("a URL must start with http:// or https://");
        };
        let host = rest.split(['/', '?']).next().unwrap_or_default();
        if host.is_empty() || host.starts_with(':') {
            invalid("a URL needs a host")
        } else if trimmed.len() > 256 || trimmed.contains('#') || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            invalid("a URL must be at most 256 characters, without spaces or a #fragment")
        } else {
            Ok(trimmed.to_owned())
        }
    }
);
debug_plain!(BaseUrl);

checked_string!(
    /// A model, voice or similar identifier: 1–128 characters without control characters.
    Identifier,
    |s| {
        let s = s.trim().to_owned();
        if s.is_empty() || s.len() > 128 || s.chars().any(char::is_control) {
            invalid("an identifier must be 1–128 characters")
        } else {
            Ok(s)
        }
    }
);
debug_plain!(Identifier);

checked_string!(
    /// Free text such as a system prompt: 1–4096 bytes after trimming.
    LongText,
    |s| {
        let s = s.trim().to_owned();
        if s.is_empty() || s.len() > 4096 { invalid("text must be 1–4096 bytes") } else { Ok(s) }
    }
);
debug_plain!(LongText);

checked_string!(
    /// An MCP server's short name, used to namespace its tools: 1–32 of `a-z 0-9 _ -`.
    McpName,
    |s| {
        if (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') {
            Ok(s)
        } else {
            invalid("a server name must be 1–32 characters of a-z, 0-9, _ and -")
        }
    }
);
debug_plain!(McpName);

checked_string!(
    /// A POSIX TZ string (`TZ` environment variable), such as `CET-1CEST,M3.5.0,M10.5.0/3`.
    TzString,
    |s| {
        let ok = (3..=64).contains(&s.len())
            && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '<')
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"<>+-,./:".contains(&b));
        if ok { Ok(s) } else { invalid("not a POSIX TZ string") }
    }
);
debug_plain!(TzString);

checked_string!(
    /// An NTP server: a hostname or IPv4 address.
    Hostname,
    |s| {
        let ok = (1..=253).contains(&s.len())
            && s.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            });
        if ok { Ok(s) } else { invalid("not a hostname") }
    }
);
debug_plain!(Hostname);

/// 0–100 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Percent(u8);

impl Percent {
    pub const fn new(value: u8) -> Option<Self> {
        if value <= 100 {
            Some(Self(value))
        } else {
            None
        }
    }

    /// Clamps into range (for slider input).
    pub fn saturating(value: i32) -> Self {
        Self(value.clamp(0, 100) as u8)
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Percent {
    type Error = Invalid;
    fn try_from(value: u8) -> Result<Self, Invalid> {
        Self::new(value).ok_or_else(|| Invalid("a percentage must be 0–100".into()))
    }
}

impl From<Percent> for u8 {
    fn from(value: Percent) -> u8 {
        value.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: Ssid,
    pub password: WifiPassword,
}

/// Saved Wi-Fi networks: at most [`WifiNetworks::MAX`], unique by SSID, most recently added
/// first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<WifiNetwork>", into = "Vec<WifiNetwork>")]
pub struct WifiNetworks(Vec<WifiNetwork>);

impl WifiNetworks {
    pub const MAX: usize = 8;

    /// Adds `network` (replacing a saved one with the same SSID) as the most recent; the
    /// oldest is dropped when the list is full.
    pub fn add(&mut self, network: WifiNetwork) {
        self.0.retain(|n| n.ssid != network.ssid);
        self.0.insert(0, network);
        self.0.truncate(Self::MAX);
    }

    /// Removes the network named `ssid`; returns whether it was saved.
    pub fn remove(&mut self, ssid: &Ssid) -> bool {
        let before = self.0.len();
        self.0.retain(|n| &n.ssid != ssid);
        self.0.len() != before
    }

    pub fn get(&self, ssid: &Ssid) -> Option<&WifiNetwork> {
        self.0.iter().find(|n| &n.ssid == ssid)
    }

    pub fn iter(&self) -> impl Iterator<Item = &WifiNetwork> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl TryFrom<Vec<WifiNetwork>> for WifiNetworks {
    type Error = Invalid;
    fn try_from(networks: Vec<WifiNetwork>) -> Result<Self, Invalid> {
        if networks.len() > Self::MAX {
            return invalid(format!("at most {} Wi-Fi networks", Self::MAX));
        }
        for (i, n) in networks.iter().enumerate() {
            if networks[..i].iter().any(|m| m.ssid == n.ssid) {
                return invalid(format!(
                    "Wi-Fi network {:?} is listed twice",
                    n.ssid.as_str()
                ));
            }
        }
        Ok(Self(networks))
    }
}

impl From<WifiNetworks> for Vec<WifiNetwork> {
    fn from(value: WifiNetworks) -> Self {
        value.0
    }
}

/// What the assistant uses and how it converses. Each role names a model from the model lists
/// (see [`models`]); nothing is assumed until the owner (or the build environment) sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Assistant {
    /// The language model that answers and calls tools.
    pub chat: Option<Name>,
    /// The language model for the quick checks and structured answers; unset, the chat model.
    pub checks: Option<Name>,
    pub speech_to_text: Option<Name>,
    pub text_to_speech: Option<Name>,
    pub system_prompt: Option<LongText>,
    pub max_tool_rounds: ToolRounds,
    /// Questions answered in a row without the wake word; unset: no limit (the conversation
    /// still closes after `listen_for` without speech, on goodbye, or when speech wasn't meant
    /// for it).
    pub follow_ups: Option<FollowUps>,
    /// How long the device listens for a follow-up (or a first question) before it stops.
    pub listen_for: ListenSecs,
    /// How long a pause ends what the user is saying (and the device answers).
    pub end_pause_ms: EndPause,
    /// Also say out loud that it stopped listening (it's always shown).
    pub say_idle: bool,
    /// Whether saying "Computer" starts a question (off: only the microphone button does).
    pub wake_word: WakeWord,
    /// What happens after a reply that asked something: listen for the answer, or wait for the
    /// wake word or button. (After any other reply the device waits.)
    pub after_answer: AfterAnswer,
    /// The assistant gives only each card's size and the device places the cards in order;
    /// off, the assistant gives positions too (`scene::layout::Placing`).
    pub auto_place_cards: bool,
}

impl Assistant {
    /// How the assistant places cards on the screen.
    pub fn placing(&self) -> crate::scene::layout::Placing {
        if self.auto_place_cards { crate::scene::layout::Placing::Automatic } else { crate::scene::layout::Placing::Positions }
    }
}

/// A value in hundredths, 0..=`MAX` (stored and written as a decimal: 0.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Hundredths<const MAX: u16>(u16);

impl<const MAX: u16> Hundredths<MAX> {
    pub fn get(self) -> f64 {
        f64::from(self.0) / 100.0
    }
}

impl<const MAX: u16> TryFrom<f64> for Hundredths<MAX> {
    type Error = Invalid;
    fn try_from(value: f64) -> Result<Self, Invalid> {
        let hundredths = (value * 100.0).round();
        if value.is_finite() && (0.0..=f64::from(MAX)).contains(&hundredths) {
            Ok(Self(hundredths as u16))
        } else {
            invalid(format!("must be between 0 and {}", f64::from(MAX) / 100.0))
        }
    }
}

impl<const MAX: u16> From<Hundredths<MAX>> for f64 {
    fn from(value: Hundredths<MAX>) -> f64 {
        value.get()
    }
}

/// A JSON object of at most 1 KB, passed through to the server as is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Map<String, serde_json::Value>", into = "serde_json::Map<String, serde_json::Value>")]
pub struct JsonObject(serde_json::Map<String, serde_json::Value>);

impl JsonObject {
    pub const MAX_BYTES: usize = 1024;

    pub fn get(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.0
    }
}

impl TryFrom<serde_json::Map<String, serde_json::Value>> for JsonObject {
    type Error = Invalid;
    fn try_from(map: serde_json::Map<String, serde_json::Value>) -> Result<Self, Invalid> {
        if serde_json::to_string(&map).map_or(usize::MAX, |s| s.len()) > Self::MAX_BYTES {
            invalid(format!("at most {} bytes of JSON", Self::MAX_BYTES))
        } else {
            Ok(Self(map))
        }
    }
}

impl From<JsonObject> for serde_json::Map<String, serde_json::Value> {
    fn from(value: JsonObject) -> Self {
        value.0
    }
}

/// Extra HTTP headers for the assistant's endpoint (a gateway's key, a tenant): up to
/// [`Headers::MAX`], each name a token as HTTP defines it and each value printable ASCII on one
/// line, so nothing posted can add a header or end the request head. The headers that frame the
/// request (`Host`, `Content-Type`, `Content-Length`, `Transfer-Encoding`, `Connection`,
/// `Accept-Encoding`) can't be set; any other replaces the device's own, so an `Authorization`
/// here replaces the API key's bearer token. Written as a JSON object; empty is `null`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "Option<serde_json::Map<String, serde_json::Value>>",
    into = "Option<serde_json::Map<String, serde_json::Value>>"
)]
pub struct Headers(Vec<(String, String)>);

/// `Debug` shows the names only: a value may be a gateway's key.
impl fmt::Debug for Headers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.0.iter().map(|(name, _)| (name, "***"))).finish()
    }
}

impl Headers {
    pub const MAX: usize = 8;
    pub const MAX_NAME: usize = 64;
    pub const MAX_VALUE: usize = 1024;
    /// Set by the device for every request.
    pub const RESERVED: [&str; 6] =
        ["host", "content-type", "content-length", "transfer-encoding", "connection", "accept-encoding"];

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The value of `name` (any case).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TryFrom<Vec<(String, String)>> for Headers {
    type Error = Invalid;
    fn try_from(headers: Vec<(String, String)>) -> Result<Self, Invalid> {
        if headers.len() > Self::MAX {
            return invalid(format!("at most {} headers", Self::MAX));
        }
        for (i, (name, value)) in headers.iter().enumerate() {
            // RFC 9110's token characters.
            let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
            if name.is_empty() || name.len() > Self::MAX_NAME || !name.chars().all(token) {
                return invalid(format!("{name:?} isn't a header name (letters, digits and - only, at most {})", Self::MAX_NAME));
            }
            if Self::RESERVED.iter().any(|r| name.eq_ignore_ascii_case(r)) {
                return invalid(format!("{name} is set by the device"));
            }
            if headers[..i].iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                return invalid(format!("{name} is listed twice"));
            }
            if value.len() > Self::MAX_VALUE || !value.chars().all(|c| c == '\t' || (' '..='~').contains(&c)) {
                return invalid(format!(
                    "{name}: a value is printable ASCII on one line, at most {} bytes",
                    Self::MAX_VALUE
                ));
            }
        }
        Ok(Self(headers))
    }
}

impl TryFrom<Option<serde_json::Map<String, serde_json::Value>>> for Headers {
    type Error = Invalid;
    fn try_from(map: Option<serde_json::Map<String, serde_json::Value>>) -> Result<Self, Invalid> {
        let mut headers = Vec::new();
        for (name, value) in map.into_iter().flatten() {
            let serde_json::Value::String(value) = value else {
                return invalid(format!("{name}: a header's value is a string"));
            };
            headers.push((name, value));
        }
        headers.try_into()
    }
}

impl From<Headers> for Option<serde_json::Map<String, serde_json::Value>> {
    fn from(value: Headers) -> Self {
        (!value.0.is_empty()).then(|| value.0.into_iter().map(|(n, v)| (n, v.into())).collect())
    }
}

/// Up to 4 stop sequences of 1–32 bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct StopList(Vec<String>);

impl StopList {
    pub fn get(&self) -> &[String] {
        &self.0
    }
}

impl TryFrom<Vec<String>> for StopList {
    type Error = Invalid;
    fn try_from(stops: Vec<String>) -> Result<Self, Invalid> {
        if stops.len() > 4 || stops.iter().any(|s| s.is_empty() || s.len() > 32) {
            invalid("at most 4 stop sequences of 1–32 bytes")
        } else {
            Ok(Self(stops))
        }
    }
}

impl From<StopList> for Vec<String> {
    fn from(value: StopList) -> Self {
        value.0
    }
}

/// Defines an integer newtype limited to `MIN..=MAX`, with a default, validated on every
/// construction path (serde included).
macro_rules! bounded {
    ($(#[$meta:meta])* $name:ident($int:ty), $min:literal..=$max:literal, default $default:literal, $message:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "u64", into = "u64")]
        pub struct $name($int);

        impl $name {
            pub const MIN: $int = $min;
            pub const MAX: $int = $max;
            pub const LOWEST: Self = Self($min);

            pub fn get(self) -> $int {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self($default)
            }
        }

        impl TryFrom<u64> for $name {
            type Error = Invalid;
            fn try_from(value: u64) -> Result<Self, Invalid> {
                match <$int>::try_from(value) {
                    Ok(v) if (Self::MIN..=Self::MAX).contains(&v) => Ok(Self(v)),
                    _ => invalid($message),
                }
            }
        }

        impl From<$name> for u64 {
            fn from(value: $name) -> u64 {
                value.0.into()
            }
        }
    };
}

bounded!(
    /// Seconds to wait for the chat server (connect, first token, between chunks).
    TimeoutSecs(u16), 5..=300, default 60, "a timeout must be 5–300 seconds"
);

bounded!(
    /// How many model rounds in one turn may call tools. One more round, offered no tools, makes
    /// the model answer in words; 0 turns tools off.
    ToolRounds(u8), 0..=16, default 6, "tool rounds must be 0–16"
);

bounded!(
    /// How many questions in a row are answered without the wake word, when limited: after that
    /// many follow-ups the conversation closes and the wake word is needed again. 0: after every
    /// answer.
    FollowUps(u8), 0..=20, default 3, "follow-ups must be 0–20"
);
bounded!(
    /// Seconds without speech before the device stops listening.
    ListenSecs(u8), 5..=120, default 20, "listen_for must be 5–120 seconds"
);
bounded!(
    /// Milliseconds of silence after speech that end the user's turn: long enough to pause and
    /// think mid-sentence, short enough not to keep them waiting.
    EndPause(u16), 300..=5000, default 1500, "end_pause_ms must be 300–5000 milliseconds"
);
bounded!(
    /// Minutes a finished timer keeps sounding (every few seconds) until it's dismissed.
    AlarmMinutes(u8), 1..=60, default 5, "alarm_minutes must be 1–60 minutes"
);

pub mod models;
pub use models::{
    ContextWindow, Fingerprint, LanguageModel, LanguageModels, Name, Named, PinnedCertificate, Provider, Providers, RequestOptions, Resolved,
    SpeechToTextModel, SpeechToTextModels, TextToSpeechModel, TextToSpeechModels,
};

/// An MCP server the assistant may use (its tools still need approving).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawMcpServer", into = "RawMcpServer")]
pub struct McpServer {
    pub name: McpName,
    pub url: BaseUrl,
    pub auth: McpAuth,
    pub enabled: bool,
}

/// How the device signs in to an MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpAuth {
    None,
    /// A fixed bearer token.
    Bearer(Secret),
    /// OAuth: the owner signs in from the web page; the tokens are kept apart from the settings.
    OAuth(OAuthClient),
}

/// The OAuth client the device signs in as (registered with the provider by the owner).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthClient {
    pub client_id: ClientId,
    pub client_secret: Option<Secret>,
    pub scopes: Option<Scopes>,
}

checked_string!(
    /// An OAuth client ID: 1–256 bytes without whitespace.
    ClientId,
    |s| {
        if (1..=256).contains(&s.len()) && !s.chars().any(char::is_whitespace) { Ok(s) } else { invalid("an OAuth client ID is 1–256 characters without spaces") }
    }
);
debug_plain!(ClientId);

checked_string!(
    /// OAuth scopes, separated by spaces: 1–1024 bytes.
    Scopes,
    |s| {
        let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if (1..=1024).contains(&t.len()) { Ok(t) } else { invalid("scopes are 1–1024 characters") }
    }
);
debug_plain!(Scopes);

/// The stored and posted form: flat, so the web page edits it like any list item.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    name: McpName,
    url: BaseUrl,
    #[serde(default)]
    token: Option<Secret>,
    #[serde(default)]
    oauth_client_id: Option<ClientId>,
    #[serde(default)]
    oauth_client_secret: Option<Secret>,
    #[serde(default)]
    oauth_scopes: Option<Scopes>,
    #[serde(default = "yes")]
    enabled: bool,
}

impl TryFrom<RawMcpServer> for McpServer {
    type Error = Invalid;
    fn try_from(raw: RawMcpServer) -> Result<Self, Invalid> {
        let auth = match (raw.token, raw.oauth_client_id) {
            (Some(_), Some(_)) => return invalid("use either a token or an OAuth client ID, not both"),
            (Some(token), None) => McpAuth::Bearer(token),
            (None, Some(client_id)) => McpAuth::OAuth(OAuthClient { client_id, client_secret: raw.oauth_client_secret, scopes: raw.oauth_scopes }),
            (None, None) if raw.oauth_client_secret.is_some() || raw.oauth_scopes.is_some() => {
                return invalid("an OAuth secret or scopes need an OAuth client ID");
            }
            (None, None) => McpAuth::None,
        };
        Ok(McpServer { name: raw.name, url: raw.url, auth, enabled: raw.enabled })
    }
}

impl From<McpServer> for RawMcpServer {
    fn from(s: McpServer) -> Self {
        let (token, oauth) = match s.auth {
            McpAuth::None => (None, None),
            McpAuth::Bearer(token) => (Some(token), None),
            McpAuth::OAuth(client) => (None, Some(client)),
        };
        RawMcpServer {
            name: s.name,
            url: s.url,
            token,
            oauth_client_id: oauth.as_ref().map(|c| c.client_id.clone()),
            oauth_client_secret: oauth.as_ref().and_then(|c| c.client_secret.clone()),
            oauth_scopes: oauth.and_then(|c| c.scopes),
            enabled: s.enabled,
        }
    }
}

fn yes() -> bool {
    true
}

/// Configured MCP servers: at most [`McpServers::MAX`], unique by name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<McpServer>", into = "Vec<McpServer>")]
pub struct McpServers(Vec<McpServer>);

impl McpServers {
    pub const MAX: usize = 8;

    pub fn iter(&self) -> impl Iterator<Item = &McpServer> {
        self.0.iter()
    }
}

impl TryFrom<Vec<McpServer>> for McpServers {
    type Error = Invalid;
    fn try_from(servers: Vec<McpServer>) -> Result<Self, Invalid> {
        if servers.len() > Self::MAX {
            return invalid(format!("at most {} MCP servers", Self::MAX));
        }
        for (i, s) in servers.iter().enumerate() {
            if servers[..i].iter().any(|t| t.name == s.name) {
                return invalid(format!(
                    "MCP server name {:?} is used twice",
                    s.name.as_str()
                ));
            }
        }
        Ok(Self(servers))
    }
}

impl From<McpServers> for Vec<McpServer> {
    fn from(value: McpServers) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// How long the screen stays bright at night without touch or assistant activity (during the day
/// it never dims). Stored as minutes, 0 = never.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum SleepAfter {
    Never,
    Minutes(NonZeroU16),
}

impl SleepAfter {
    pub const MAX_MINUTES: u16 = 240;
    /// The choices the settings screen offers (never: turn night mode off; the web page can
    /// still store 0).
    pub const CHOICES: [u16; 5] = [1, 5, 10, 30, 60];

    pub fn minutes(self) -> Option<u16> {
        match self {
            Self::Never => None,
            Self::Minutes(m) => Some(m.get()),
        }
    }
}

impl Default for SleepAfter {
    fn default() -> Self {
        Self::Minutes(NonZeroU16::new(10).expect("non-zero"))
    }
}

impl TryFrom<u16> for SleepAfter {
    type Error = Invalid;
    fn try_from(minutes: u16) -> Result<Self, Invalid> {
        match NonZeroU16::new(minutes) {
            None => Ok(Self::Never),
            Some(m) if m.get() <= Self::MAX_MINUTES => Ok(Self::Minutes(m)),
            Some(_) => invalid(format!(
                "screen sleep must be 0 (never) to {} minutes",
                Self::MAX_MINUTES
            )),
        }
    }
}

impl From<SleepAfter> for u16 {
    fn from(value: SleepAfter) -> u16 {
        value.minutes().unwrap_or(0)
    }
}

checked_string!(
    /// A time of day, `HH:MM` (24-hour).
    ClockTime,
    |s| {
        let t = s.trim();
        let valid = t
            .split_once(':')
            .and_then(|(h, m)| Some((h.parse::<u8>().ok()?, m.parse::<u8>().ok()?, m.len() == 2)))
            .is_some_and(|(h, m, two)| h < 24 && m < 60 && two);
        if valid { Ok(t.to_owned()) } else { invalid("a time must be HH:MM, e.g. 22:00") }
    }
);
debug_plain!(ClockTime);

impl ClockTime {
    /// Minutes since midnight.
    pub fn minutes(&self) -> u16 {
        let (h, m) = self.0.split_once(':').expect("validated");
        u16::from(h.parse::<u8>().unwrap_or(0)) * 60 + u16::from(m.parse::<u8>().unwrap_or(0))
    }
}

/// Whether the wake word starts a question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeWord {
    #[default]
    On,
    /// Only the microphone button starts a question (held, or tapped).
    Off,
}

/// After an answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterAnswer {
    /// Listen for what the user says next without the wake word or button (for `listen_for`
    /// seconds).
    #[default]
    Listen,
    /// Listen only when the reply asked the user something.
    Question,
    /// Stop listening until the wake word or the button; the conversation is still remembered.
    Wait,
}

/// What an idle screen does at night.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NightScreen {
    /// The backlight at its lowest: still readable in the dark.
    #[default]
    Dim,
    Off,
}

/// Night hours: the only time an idle screen dims or turns off (after
/// [`Display::sleep_after`]); a touch wakes it, and it comes back by itself when they end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NightMode {
    pub enabled: bool,
    pub from: ClockTime,
    pub to: ClockTime,
    pub screen: NightScreen,
}

impl Default for NightMode {
    fn default() -> Self {
        Self { enabled: false, from: ClockTime("22:00".into()), to: ClockTime("07:00".into()), screen: NightScreen::Dim }
    }
}

impl NightMode {
    /// Whether `hour:minute` is in the night hours (which may run past midnight; equal times
    /// mean none).
    pub fn covers(&self, hour: u8, minute: u8) -> bool {
        let now = u16::from(hour) * 60 + u16::from(minute);
        let (from, to) = (self.from.minutes(), self.to.minutes());
        self.enabled && if from <= to { (from..to).contains(&now) } else { now >= from || now < to }
    }
}

/// How often the home screen turns to its next page while nobody is using the device. Stored as
/// seconds, 0 = it doesn't.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum TurnPages {
    #[default]
    Off,
    Every(NonZeroU16),
}

impl TurnPages {
    pub const MIN_SECONDS: u16 = 5;
    pub const MAX_SECONDS: u16 = 3600;
    /// The choices the device offers, in seconds (0: off); the web page can store any.
    pub const CHOICES: [u16; 5] = [0, 15, 30, 60, 300];

    pub fn seconds(self) -> Option<u16> {
        match self {
            Self::Off => None,
            Self::Every(s) => Some(s.get()),
        }
    }

    /// The choice after this one, round again (the first for a value that isn't a choice).
    pub fn next_choice(self) -> TurnPages {
        let at = Self::CHOICES.iter().position(|&s| s == u16::from(self)).map_or(0, |i| (i + 1) % Self::CHOICES.len());
        Self::try_from(Self::CHOICES[at]).unwrap_or_default()
    }

    /// "Off", "Every 15 s", "Every minute", "Every 5 min".
    pub fn text(self) -> String {
        match self.seconds() {
            None => "Off".to_owned(),
            Some(60) => "Every minute".to_owned(),
            Some(s) if s % 60 == 0 => format!("Every {} min", s / 60),
            Some(s) => format!("Every {s} s"),
        }
    }
}

impl TryFrom<u16> for TurnPages {
    type Error = Invalid;
    fn try_from(seconds: u16) -> Result<Self, Invalid> {
        match NonZeroU16::new(seconds) {
            None => Ok(Self::Off),
            Some(s) if (Self::MIN_SECONDS..=Self::MAX_SECONDS).contains(&s.get()) => Ok(Self::Every(s)),
            Some(_) => invalid(format!("turning the pages must be 0 (off) or every {} to {} seconds", Self::MIN_SECONDS, Self::MAX_SECONDS)),
        }
    }
}

impl From<TurnPages> for u16 {
    fn from(value: TurnPages) -> u16 {
        value.seconds().unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Display {
    pub brightness: Percent,
    pub theme: Theme,
    pub sleep_after: SleepAfter,
    pub night: NightMode,
    /// The assistant may colour widgets with any `#rrggbb`; otherwise only theme tones (see
    /// `scene::Color::resolve`).
    pub custom_colors: bool,
    /// The home screen turns to its next page while nobody is using the device.
    pub turn_pages: TurnPages,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            brightness: Percent(80),
            theme: Theme::default(),
            sleep_after: SleepAfter::default(),
            night: NightMode::default(),
            custom_colors: false,
            turn_pages: TurnPages::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    pub volume: Percent,
    /// How long a finished timer keeps sounding when nobody dismisses it.
    pub alarm_minutes: AlarmMinutes,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            volume: Percent(70),
            alarm_minutes: AlarmMinutes::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Time {
    /// The time zone as a POSIX TZ string; see [`TIME_ZONES`] for named choices.
    pub tz: TzString,
    /// Used alongside any NTP server the DHCP server announces.
    pub ntp_server: Hostname,
    /// 24-hour clock (`14:05`) or 12-hour (`2:05 PM`).
    pub clock_24h: bool,
}

impl Default for Time {
    fn default() -> Self {
        Self {
            tz: TzString("UTC0".into()),
            ntp_server: Hostname("pool.ntp.org".into()),
            clock_24h: true,
        }
    }
}

/// The device's web page (settings, recordings, questions), over HTTPS with a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    pub enabled: bool,
    /// Also serve an MCP server at `/mcp` (with an access code of its own), through which an
    /// agent can read the notes, transcripts, lists, reminders and saved views. Nothing can be
    /// changed through it.
    pub mcp: bool,
}

impl Default for Web {
    fn default() -> Self {
        Self { enabled: true, mcp: false }
    }
}

/// Help for looking into what the assistant does.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Diagnostics {
    /// Every request to the language models and its answer, saved to the memory card.
    pub save_chats: bool,
}

/// What the wake word does while a recording or note taking runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeWhileRecording {
    /// Answer as usual; the exchange is recorded and noted like everything else.
    #[default]
    Answer,
    /// Answer; the audio is recorded but the exchange is left out of the notes.
    AnswerUnnoted,
    /// Don't answer (tap the microphone to talk).
    Ignore,
}

bounded!(
    /// Longest recording before it stops by itself, in hours.
    RecordingHours(u8), 1..=12, default 4, "a recording limit must be 1–12 hours"
);

bounded!(
    /// The longest a new transcript line waits for the notes (they update sooner once a few lines
    /// are new), in seconds.
    NotesInterval(u16), 30..=600, default 90, "notes must update every 30–600 seconds"
);

checked_string!(
    /// A word or short phrase in a transcription correction: 1–40 characters, trimmed, with at
    /// least one letter or digit.
    Phrase,
    |s| {
        let t = s.trim();
        if t.chars().count() > 40 || !t.chars().any(char::is_alphanumeric) {
            invalid("a correction must be 1–40 characters with a letter or digit")
        } else {
            Ok(t.to_owned())
        }
    }
);
debug_plain!(Phrase);

/// Speech-to-text heard `heard` where `correct` was said ("Desi" for "Jessie").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    pub heard: Phrase,
    pub correct: Phrase,
}

/// Corrections applied to transcripts and notes: at most [`Corrections::MAX`], each `heard`
/// listed once (case aside) and different from its `correct`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Correction>", into = "Vec<Correction>")]
pub struct Corrections(Vec<Correction>);

impl Corrections {
    pub const MAX: usize = 50;

    /// Adds `correction`, replacing one for the same `heard`; the oldest goes when full.
    pub fn add(&mut self, correction: Correction) -> Result<(), Invalid> {
        if correction.heard.as_str() == correction.correct.as_str() {
            return invalid("a correction must change something");
        }
        self.0.retain(|c| !c.heard.as_str().eq_ignore_ascii_case(correction.heard.as_str()));
        self.0.push(correction);
        if self.0.len() > Self::MAX {
            self.0.remove(0);
        }
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Correction> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `text` with every correction applied in turn, to whole words only ("Desi" isn't in
    /// "Design"), ignoring ASCII case. Text already reading `correct` is left alone, so applying
    /// twice changes nothing more.
    pub fn apply<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let mut out = std::borrow::Cow::Borrowed(text);
        for c in &self.0 {
            if let Some(changed) = replace_words(&out, c.heard.as_str(), c.correct.as_str()) {
                out = std::borrow::Cow::Owned(changed);
            }
        }
        out
    }
}

/// `text` with whole-word `heard` replaced by `correct`; `None` if there was none.
fn replace_words(text: &str, heard: &str, correct: &str) -> Option<String> {
    let at_word_edge = |i: usize| {
        text.is_char_boundary(i)
            && !text[..i].chars().next_back().is_some_and(char::is_alphanumeric)
    };
    let word_ends = |end: usize| {
        text.is_char_boundary(end) && !text[end..].chars().next().is_some_and(char::is_alphanumeric)
    };
    let matches_at = |i: usize, word: &str| {
        let end = i + word.len();
        end <= text.len() && text.as_bytes()[i..end].eq_ignore_ascii_case(word.as_bytes()) && word_ends(end)
    };
    let mut out = String::new();
    let (mut i, mut copied) = (0, 0);
    while i < text.len() {
        if at_word_edge(i) {
            if matches_at(i, correct) {
                i += correct.len();
                continue;
            }
            if matches_at(i, heard) {
                out.push_str(&text[copied..i]);
                out.push_str(correct);
                i += heard.len();
                copied = i;
                continue;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    (copied > 0).then(|| {
        out.push_str(&text[copied..]);
        out
    })
}

impl TryFrom<Vec<Correction>> for Corrections {
    type Error = Invalid;
    fn try_from(list: Vec<Correction>) -> Result<Self, Invalid> {
        if list.len() > Self::MAX {
            return invalid(format!("at most {} corrections", Self::MAX));
        }
        for (i, c) in list.iter().enumerate() {
            if c.heard.as_str() == c.correct.as_str() {
                return invalid(format!("the correction for {:?} doesn't change it", c.heard.as_str()));
            }
            if list[..i].iter().any(|d| d.heard.as_str().eq_ignore_ascii_case(c.heard.as_str())) {
                return invalid(format!("{:?} is corrected twice", c.heard.as_str()));
            }
        }
        Ok(Self(list))
    }
}

impl From<Corrections> for Vec<Correction> {
    fn from(c: Corrections) -> Self {
        c.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recording {
    pub wake_word: WakeWhileRecording,
    pub max_hours: RecordingHours,
    pub notes_every_s: NotesInterval,
    /// Names and words speech-to-text gets wrong, fixed in transcripts and notes.
    pub corrections: Corrections,
}

/// Named time zones offered on the device, as (name, POSIX TZ). Any other zone can be entered
/// as a TZ string from the LAN settings page.
pub const TIME_ZONES: &[(&str, &str)] = &[
    ("UTC", "UTC0"),
    ("Honolulu", "HST10"),
    ("Anchorage", "AKST9AKDT,M3.2.0,M11.1.0"),
    ("Los Angeles", "PST8PDT,M3.2.0,M11.1.0"),
    ("Phoenix", "MST7"),
    ("Denver", "MST7MDT,M3.2.0,M11.1.0"),
    ("Chicago", "CST6CDT,M3.2.0,M11.1.0"),
    ("New York", "EST5EDT,M3.2.0,M11.1.0"),
    ("Halifax", "AST4ADT,M3.2.0,M11.1.0"),
    ("Mexico City", "CST6"),
    ("Bogotá", "<-05>5"),
    ("São Paulo", "<-03>3"),
    ("Buenos Aires", "<-03>3"),
    ("London", "GMT0BST,M3.5.0/1,M10.5.0"),
    ("Dublin", "IST-1GMT0,M10.5.0,M3.5.0/1"),
    ("Lisbon", "WET0WEST,M3.5.0/1,M10.5.0"),
    ("Paris / Berlin", "CET-1CEST,M3.5.0,M10.5.0/3"),
    ("Athens / Helsinki", "EET-2EEST,M3.5.0/3,M10.5.0/4"),
    ("Istanbul", "<+03>-3"),
    ("Moscow", "MSK-3"),
    ("Cairo", "EET-2EEST,M4.5.5/0,M10.5.4/24"),
    ("Johannesburg", "SAST-2"),
    ("Nairobi", "EAT-3"),
    ("Dubai", "<+04>-4"),
    ("Karachi", "PKT-5"),
    ("India", "IST-5:30"),
    ("Bangkok / Jakarta", "<+07>-7"),
    ("Singapore", "<+08>-8"),
    ("China", "CST-8"),
    ("Tokyo", "JST-9"),
    ("Seoul", "KST-9"),
    ("Brisbane", "AEST-10"),
    ("Sydney", "AEST-10AEDT,M10.1.0,M4.1.0/3"),
    ("Auckland", "NZST-12NZDT,M9.5.0,M4.1.0/3"),
];

/// The name for `tz` in [`TIME_ZONES`], if it is one of them.
pub fn time_zone_name(tz: &TzString) -> Option<&'static str> {
    TIME_ZONES
        .iter()
        .find(|(_, posix)| *posix == tz.as_str())
        .map(|(name, _)| *name)
}

/// Host names or IPv4 addresses, unique (case-insensitively), at most `MAX`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Hostname>", into = "Vec<Hostname>")]
pub struct HostList<const MAX: usize>(Vec<Hostname>);

impl<const MAX: usize> HostList<MAX> {
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(Hostname::as_str)
    }
}

impl<const MAX: usize> TryFrom<Vec<Hostname>> for HostList<MAX> {
    type Error = Invalid;
    fn try_from(hosts: Vec<Hostname>) -> Result<Self, Invalid> {
        if hosts.len() > MAX {
            return invalid(format!("at most {MAX} hosts"));
        }
        for (i, h) in hosts.iter().enumerate() {
            if hosts[..i].iter().any(|g| g.as_str().eq_ignore_ascii_case(h.as_str())) {
                return invalid(format!("{:?} is listed twice", h.as_str()));
            }
        }
        Ok(Self(hosts))
    }
}

impl<const MAX: usize> From<HostList<MAX>> for Vec<Hostname> {
    fn from(value: HostList<MAX>) -> Self {
        value.0
    }
}

/// Reading web pages for the assistant (`web_fetch`). Addresses on the device itself, loopback,
/// link-local and the like are never read; private-network hosts only when listed here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fetch {
    pub enabled: bool,
    /// The assistant can search the web (DuckDuckGo).
    pub search: bool,
    /// Hosts on the local network the assistant may read (names or addresses).
    pub lan_hosts: HostList<16>,
    /// Hosts never read, with their subdomains.
    pub blocked_hosts: HostList<32>,
}

impl Default for Fetch {
    fn default() -> Self {
        Self { enabled: true, search: true, lan_hosts: HostList::default(), blocked_hosts: HostList::default() }
    }
}

/// Everything the device stores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub wifi: WifiNetworks,
    pub assistant: Assistant,
    pub providers: Providers,
    pub language_models: LanguageModels,
    pub speech_to_text_models: SpeechToTextModels,
    pub text_to_speech_models: TextToSpeechModels,
    pub mcp: McpServers,
    pub fetch: Fetch,
    pub display: Display,
    pub audio: Audio,
    pub time: Time,
    pub web: Web,
    pub recording: Recording,
    pub debug: Diagnostics,
}

/// Version 1 had typed switches for one family of models: `chat.thinking` (sent as
/// `chat_template_kwargs.enable_thinking`), `chat.reasoning_effort` (left out while thinking was
/// off), and checks always sent with thinking off. They become the same fields in the free
/// request settings, so the device sends what it sent before.
fn migrate_v1_assistant(assistant: &mut serde_json::Map<String, serde_json::Value>) {
    use serde_json::{Value, json};
    let object = |slot: &mut Value| {
        if !slot.is_object() {
            *slot = json!({});
        }
    };
    if let Some(Value::Object(chat)) = assistant.get_mut("chat") {
        let thinking = chat.remove("thinking");
        let effort = chat.remove("reasoning_effort");
        let enable = match thinking.as_ref().and_then(Value::as_str) {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        };
        if let Some(enable) = enable {
            let kwargs = chat.entry("chat_template_kwargs").or_insert(Value::Null);
            object(kwargs);
            kwargs["enable_thinking"] = enable.into();
        }
        if let Some(effort) = effort.filter(Value::is_string)
            && enable != Some(false)
        {
            let extra = chat.entry("extra_params").or_insert(Value::Null);
            object(extra);
            if extra.get("reasoning_effort").is_none() {
                extra["reasoning_effort"] = effort;
            }
        }
    }
    assistant
        .entry("check_params")
        .or_insert_with(|| json!({ "chat_template_kwargs": { "enable_thinking": false } }));
}

/// The stored form: the version plus each section.
#[derive(Serialize)]
struct Stored<'a> {
    version: u32,
    wifi: &'a WifiNetworks,
    assistant: &'a Assistant,
    providers: &'a Providers,
    language_models: &'a LanguageModels,
    speech_to_text_models: &'a SpeechToTextModels,
    text_to_speech_models: &'a TextToSpeechModels,
    mcp: &'a McpServers,
    fetch: &'a Fetch,
    display: &'a Display,
    audio: &'a Audio,
    time: &'a Time,
    web: &'a Web,
    recording: &'a Recording,
    debug: &'a Diagnostics,
}

/// Why stored settings couldn't be used at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not a JSON object.
    Corrupt(String),
    /// Written by a newer firmware with a schema this build doesn't know.
    TooNew(u32),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt(e) => write!(f, "stored settings are corrupt: {e}"),
            Self::TooNew(v) => write!(
                f,
                "stored settings are version {v}, newer than this firmware ({VERSION})"
            ),
        }
    }
}

impl std::error::Error for LoadError {}

impl Settings {
    /// Serialises for storage.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&Stored {
            version: VERSION,
            wifi: &self.wifi,
            assistant: &self.assistant,
            providers: &self.providers,
            language_models: &self.language_models,
            speech_to_text_models: &self.speech_to_text_models,
            text_to_speech_models: &self.text_to_speech_models,
            mcp: &self.mcp,
            fetch: &self.fetch,
            display: &self.display,
            audio: &self.audio,
            time: &self.time,
            web: &self.web,
            recording: &self.recording,
            debug: &self.debug,
        })
        .expect("settings always serialise")
    }

    /// Loads stored settings. A section that fails validation is replaced by its defaults and
    /// reported in the returned warnings; only an unreadable document fails as a whole.
    pub fn from_json(bytes: &[u8]) -> Result<(Settings, Vec<String>), LoadError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| LoadError::Corrupt(e.to_string()))?;
        let serde_json::Value::Object(mut map) = value else {
            return Err(LoadError::Corrupt("not a JSON object".into()));
        };
        let version = map
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if version > u64::from(VERSION) {
            return Err(LoadError::TooNew(version.try_into().unwrap_or(u32::MAX)));
        }
        if version < 2
            && let Some(serde_json::Value::Object(assistant)) = map.get_mut("assistant")
        {
            migrate_v1_assistant(assistant);
        }
        if version < 3 {
            migrate_v2(&mut map);
        }
        let mut warnings = Vec::new();
        let mut section = |name: &str| map.remove(name);
        fn take<T: Default + serde::de::DeserializeOwned>(
            name: &str,
            value: Option<serde_json::Value>,
            warnings: &mut Vec<String>,
        ) -> T {
            let Some(value) = value else {
                return T::default();
            };
            match serde_path_to_error::deserialize(value) {
                Ok(v) => v,
                Err(e) => {
                    warnings.push(format!(
                        "{name}.{}: {}; using defaults",
                        e.path(),
                        e.inner()
                    ));
                    T::default()
                }
            }
        }
        let settings = Settings {
            wifi: take("wifi", section("wifi"), &mut warnings),
            assistant: take("assistant", section("assistant"), &mut warnings),
            providers: take("providers", section("providers"), &mut warnings),
            language_models: take("language_models", section("language_models"), &mut warnings),
            speech_to_text_models: take("speech_to_text_models", section("speech_to_text_models"), &mut warnings),
            text_to_speech_models: take("text_to_speech_models", section("text_to_speech_models"), &mut warnings),
            mcp: take("mcp", section("mcp"), &mut warnings),
            fetch: take("fetch", section("fetch"), &mut warnings),
            display: take("display", section("display"), &mut warnings),
            audio: take("audio", section("audio"), &mut warnings),
            time: take("time", section("time"), &mut warnings),
            web: take("web", section("web"), &mut warnings),
            recording: take("recording", section("recording"), &mut warnings),
            debug: take("debug", section("debug"), &mut warnings),
        };
        let mut settings = settings;
        warnings.extend(settings.repair_references());
        Ok((settings, warnings))
    }

    /// Parses a whole settings document (from the web page), rejecting it if anything is
    /// invalid, with the path of the first problem: `assistant.base_url: a URL must ...`.
    /// Missing sections and fields take their defaults; unknown ones are errors.
    pub fn from_json_strict(bytes: &[u8]) -> Result<Settings, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            #[serde(default)]
            version: Option<u32>,
            #[serde(default)]
            wifi: WifiNetworks,
            #[serde(default)]
            assistant: Assistant,
            #[serde(default)]
            providers: Providers,
            #[serde(default)]
            language_models: LanguageModels,
            #[serde(default)]
            speech_to_text_models: SpeechToTextModels,
            #[serde(default)]
            text_to_speech_models: TextToSpeechModels,
            #[serde(default)]
            mcp: McpServers,
            #[serde(default)]
            fetch: Fetch,
            #[serde(default)]
            display: Display,
            #[serde(default)]
            audio: Audio,
            #[serde(default)]
            time: Time,
            #[serde(default)]
            web: Web,
            #[serde(default)]
            recording: Recording,
            #[serde(default)]
            debug: Diagnostics,
        }
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let doc: Document = serde_path_to_error::deserialize(&mut deserializer).map_err(|e| {
            let path = e.path().to_string();
            let mut message = e.into_inner().to_string();
            // serde_json appends " at line L column C"; the path says where.
            if let Some(at) = message.rfind(" at line ") {
                message.truncate(at);
            }
            if path.is_empty() || path == "." { message } else { format!("{path}: {message}") }
        })?;
        deserializer.end().map_err(|_| "trailing characters after the settings".to_string())?;
        if doc.version.is_some_and(|v| v > VERSION) {
            return Err(format!("settings version {} is newer than this firmware", doc.version.unwrap_or(0)));
        }
        let settings = Settings {
            wifi: doc.wifi,
            assistant: doc.assistant,
            providers: doc.providers,
            language_models: doc.language_models,
            speech_to_text_models: doc.speech_to_text_models,
            text_to_speech_models: doc.text_to_speech_models,
            mcp: doc.mcp,
            fetch: doc.fetch,
            display: doc.display,
            audio: doc.audio,
            time: doc.time,
            web: doc.web,
            recording: doc.recording,
            debug: doc.debug,
        };
        settings.check_references()?;
        Ok(settings)
    }

    /// Trusts the self-signed certificate `sha256` for `provider`'s server `server` (`host:port`),
    /// replacing any other; only for a provider that accepts self-signed certificates. Whether
    /// it changed anything.
    pub fn trust_certificate(&mut self, provider: &str, server: &str, sha256: Fingerprint) -> bool {
        match self.providers.get_mut(provider) {
            Some(p) if p.accept_self_signed && p.pinned_for(server) != Some(&sha256) => {
                p.certificate = Some(PinnedCertificate { server: server.to_owned(), sha256 });
                true
            }
            _ => false,
        }
    }

    /// The chat model with its provider, if set and both exist.
    pub fn chat(&self) -> Option<Resolved<'_, LanguageModel>> {
        models::resolve(&self.providers, &self.language_models, self.assistant.chat.as_ref())
    }

    /// The quick checks' model: its own, else the chat model.
    pub fn checks(&self) -> Option<Resolved<'_, LanguageModel>> {
        models::resolve(&self.providers, &self.language_models, self.assistant.checks.as_ref()).or_else(|| self.chat())
    }

    pub fn speech_to_text(&self) -> Option<Resolved<'_, SpeechToTextModel>> {
        models::resolve(&self.providers, &self.speech_to_text_models, self.assistant.speech_to_text.as_ref())
    }

    pub fn text_to_speech(&self) -> Option<Resolved<'_, TextToSpeechModel>> {
        models::resolve(&self.providers, &self.text_to_speech_models, self.assistant.text_to_speech.as_ref())
    }

    /// Every name refers to something that exists: each model's provider, each role's model.
    /// The first that doesn't, with its path.
    pub fn check_references(&self) -> Result<(), String> {
        if let Some((i, p)) = models::missing_provider(&self.providers, &self.language_models) {
            return Err(format!("language_models[{i}].provider: no provider named {p:?}"));
        }
        if let Some((i, p)) = models::missing_provider(&self.providers, &self.speech_to_text_models) {
            return Err(format!("speech_to_text_models[{i}].provider: no provider named {p:?}"));
        }
        if let Some((i, p)) = models::missing_provider(&self.providers, &self.text_to_speech_models) {
            return Err(format!("text_to_speech_models[{i}].provider: no provider named {p:?}"));
        }
        let a = &self.assistant;
        let missing = |role: &str, name: &Option<Name>, kind: &str, exists: bool| match name {
            Some(n) if !exists => Err(format!("assistant.{role}: no {kind} named {:?}", n.as_str())),
            _ => Ok(()),
        };
        missing("chat", &a.chat, "language model", a.chat.as_ref().is_some_and(|n| self.language_models.get(n).is_some()))?;
        missing("checks", &a.checks, "language model", a.checks.as_ref().is_some_and(|n| self.language_models.get(n).is_some()))?;
        missing(
            "speech_to_text",
            &a.speech_to_text,
            "speech-to-text model",
            a.speech_to_text.as_ref().is_some_and(|n| self.speech_to_text_models.get(n).is_some()),
        )?;
        missing(
            "text_to_speech",
            &a.text_to_speech,
            "text-to-speech model",
            a.text_to_speech.as_ref().is_some_and(|n| self.text_to_speech_models.get(n).is_some()),
        )
    }

    /// For stored settings: drops models whose provider is gone and roles whose model is gone,
    /// so the device still starts; what was dropped, as warnings.
    fn repair_references(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();
        while let Err(problem) = self.check_references() {
            warnings.push(format!("{problem}; dropped"));
            let providers = self.providers.clone();
            let has = |p: &Name| providers.get(p).is_some();
            if problem.starts_with("language_models") {
                self.language_models.retain(|m| has(&m.provider));
            } else if problem.starts_with("speech_to_text_models") {
                self.speech_to_text_models.retain(|m| has(&m.provider));
            } else if problem.starts_with("text_to_speech_models") {
                self.text_to_speech_models.retain(|m| has(&m.provider));
            } else if problem.starts_with("assistant.chat") {
                self.assistant.chat = None;
            } else if problem.starts_with("assistant.checks") {
                self.assistant.checks = None;
            } else if problem.starts_with("assistant.speech_to_text") {
                self.assistant.speech_to_text = None;
            } else {
                self.assistant.text_to_speech = None;
            }
        }
        warnings
    }
}

/// Version 2 kept one endpoint on the assistant (with speech servers as overrides) and the
/// chat options beside it. Version 3 names providers and models: the endpoint becomes provider
/// `default` (and speech servers of their own `speech-to-text`/`text-to-speech`), the chat
/// options become language model `chat`, the checks (when they had a model or fields of their
/// own) language model `checks` with those fields merged in last as before, and the speech
/// settings speech models. Requests stay exactly as they were.
fn migrate_v2(map: &mut serde_json::Map<String, serde_json::Value>) {
    use serde_json::{Map, Value, json};
    let Some(Value::Object(mut old)) = map.remove("assistant") else { return };
    let take = |old: &mut Map<String, Value>, key: &str| old.remove(key).filter(|v| !v.is_null());
    let mut chat = match take(&mut old, "chat") {
        Some(Value::Object(chat)) => chat,
        _ => Map::new(),
    };
    let timeout = chat.remove("timeout_s");
    let rounds = chat.remove("max_tool_rounds");
    let provider = |base: Value, key: Option<Value>, headers: Option<Value>, name: &str| {
        let mut p = json!({ "name": name, "base_url": base });
        if let Some(key) = key {
            p["api_key"] = key;
        }
        if let Some(headers) = headers {
            p["headers"] = headers;
        }
        if let Some(t) = &timeout {
            p["timeout_s"] = t.clone();
        }
        p
    };
    let mut providers = Vec::new();
    let mut assistant = Map::new();
    let main = take(&mut old, "base_url");
    let (key, headers) = (take(&mut old, "api_key"), take(&mut old, "headers"));
    if let Some(base) = main.clone() {
        providers.push(provider(base, key, headers, "default"));
    }
    // A speech service's own server, else the default one.
    let mut speech_provider = |section: Option<Value>, name: &str| -> Option<String> {
        let own = section.and_then(|s| match s {
            Value::Object(mut s) => {
                let base = s.remove("base_url").filter(|v| !v.is_null())?;
                Some(provider(base, s.remove("api_key").filter(|v| !v.is_null()), s.remove("headers").filter(|v| !v.is_null()), name))
            }
            _ => None,
        });
        match own {
            Some(p) => {
                providers.push(p);
                Some(name.to_owned())
            }
            None => main.as_ref().map(|_| "default".to_owned()),
        }
    };
    let stt_provider = speech_provider(take(&mut old, "speech_to_text"), "speech-to-text");
    let tts_provider = speech_provider(take(&mut old, "text_to_speech"), "text-to-speech");

    let mut language = Vec::new();
    if main.is_some() {
        let mut model = chat.clone();
        model.insert("name".into(), "chat".into());
        model.insert("provider".into(), "default".into());
        if let Some(id) = old.get("chat_model").filter(|v| !v.is_null()) {
            model.insert("model".into(), id.clone());
        }
        language.push(Value::Object(model));
        assistant.insert("chat".into(), "chat".into());
        let checker = take(&mut old, "checker_model");
        let params = take(&mut old, "check_params");
        if checker.is_some() || params.is_some() {
            let mut model = chat.clone();
            model.insert("name".into(), "checks".into());
            model.insert("provider".into(), "default".into());
            if let Some(id) = checker.or_else(|| old.get("chat_model").filter(|v| !v.is_null()).cloned()) {
                model.insert("model".into(), id);
            }
            if let Some(Value::Object(params)) = params {
                let extra = model.entry("extra_params").or_insert(Value::Null);
                if !extra.is_object() {
                    *extra = json!({});
                }
                crate::chat::merge(extra, &params);
            }
            language.push(Value::Object(model));
            assistant.insert("checks".into(), "checks".into());
        }
    }
    let mut stt = Vec::new();
    if let Some(provider) = stt_provider {
        let mut m = json!({ "name": "speech-to-text", "provider": provider });
        if let Some(id) = take(&mut old, "stt_model") {
            m["model"] = id;
        }
        stt.push(m);
        assistant.insert("speech_to_text".into(), "speech-to-text".into());
    }
    let mut tts = Vec::new();
    if let Some(provider) = tts_provider {
        let mut m = json!({ "name": "text-to-speech", "provider": provider });
        if let Some(id) = take(&mut old, "tts_model") {
            m["model"] = id;
        }
        if let Some(voice) = take(&mut old, "voice") {
            m["voice"] = voice;
        }
        tts.push(m);
        assistant.insert("text_to_speech".into(), "text-to-speech".into());
    }
    if let Some(rounds) = rounds {
        assistant.insert("max_tool_rounds".into(), rounds);
    }
    for key in ["system_prompt", "follow_ups", "listen_for", "end_pause_ms", "say_idle"] {
        if let Some(v) = old.remove(key) {
            assistant.insert(key.into(), v);
        }
    }
    map.insert("assistant".into(), Value::Object(assistant));
    map.insert("providers".into(), Value::Array(providers));
    map.insert("language_models".into(), Value::Array(language));
    map.insert("speech_to_text_models".into(), Value::Array(stt));
    map.insert("text_to_speech_models".into(), Value::Array(tts));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_are_checked() {
        let parse = |json: &str| serde_json::from_str::<Headers>(json);
        let ok = parse(r#"{"X-Api-Key":"abc 123","Authorization":"Basic dTpw"}"#).unwrap();
        assert_eq!(ok.get("x-api-key"), Some("abc 123"));
        assert_eq!(parse("null").unwrap(), Headers::default());
        assert_eq!(serde_json::to_string(&Headers::default()).unwrap(), "null");
        for bad in [
            r#"{"X-Bad":"one\r\nHost: evil"}"#,
            r#"{"Bad Name":"v"}"#,
            r#"{"":"v"}"#,
            r#"{"content-length":"5"}"#,
            r#"{"Accept-Encoding":"gzip"}"#,
            r#"{"X-A":"1","x-a":"2"}"#,
            r#"{"X-Num":5}"#,
            r#"{"X-Café":"v"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let many: serde_json::Map<String, serde_json::Value> =
            (0..=Headers::MAX).map(|i| (format!("X-{i}"), "v".into())).collect();
        assert!(Headers::try_from(Some(many)).is_err());
    }

    fn network(ssid: &str, password: &str) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.try_into().unwrap(),
            password: password.try_into().unwrap(),
        }
    }

    #[test]
    fn newtypes_reject_invalid_values() {
        assert!(Ssid::try_from("").is_err());
        assert!(Ssid::try_from("x".repeat(33)).is_err());
        assert!(WifiPassword::try_from("short").is_err());
        assert!(WifiPassword::try_from("").unwrap().is_open());
        assert!(WifiPassword::try_from("tab\there!").is_err());
        assert!(BaseUrl::try_from("ftp://host").is_err());
        assert!(BaseUrl::try_from("http://").is_err());
        assert!(BaseUrl::try_from("http://host/v1#x").is_err());
        assert_eq!(
            BaseUrl::try_from("http://host:1234/v1/").unwrap().as_str(),
            "http://host:1234/v1"
        );
        assert!(McpName::try_from("Home").is_err());
        assert!(Percent::try_from(101).is_err());
        assert!(SleepAfter::try_from(241).is_err());
        assert_eq!(SleepAfter::try_from(0).unwrap(), SleepAfter::Never);
        assert_eq!(TurnPages::try_from(0).unwrap(), TurnPages::Off);
        assert!(TurnPages::try_from(4).is_err() && TurnPages::try_from(3601).is_err());
        let texts: Vec<String> = TurnPages::CHOICES.iter().map(|&s| TurnPages::try_from(s).unwrap().text()).collect();
        assert_eq!(texts, ["Off", "Every 15 s", "Every 30 s", "Every minute", "Every 5 min"]);
        assert_eq!(TurnPages::try_from(300).unwrap().next_choice(), TurnPages::Off);
        assert_eq!(TurnPages::Off.next_choice().seconds(), Some(15));
        // One set on the web page that the device doesn't offer.
        assert_eq!(TurnPages::try_from(45).unwrap().next_choice(), TurnPages::Off);
        assert!(TzString::try_from("rm -rf").is_err());
        assert!(Hostname::try_from("-bad.example").is_err());
        assert!(Hostname::try_from("192.168.1.1").is_ok());
    }

    #[test]
    fn all_named_time_zones_are_valid() {
        for (name, tz) in TIME_ZONES {
            assert!(TzString::try_from(*tz).is_ok(), "{name}: {tz}");
        }
    }

    #[test]
    fn secrets_never_print() {
        let password = WifiPassword::try_from("hunter2hunter2").unwrap();
        assert!(!format!("{password:?}").contains("hunter2"));
        let mut settings = Settings::default();
        settings.wifi.add(WifiNetwork {
            ssid: "home".try_into().unwrap(),
            password,
        });
        settings.providers = serde_json::from_str(r#"[{"name":"lan","base_url":"http://h/v1","api_key":"sk-secret","headers":{"X-Gateway-Key":"gw-secret"}}]"#).unwrap();
        let debug = format!("{settings:?}");
        assert!(debug.contains("X-Gateway-Key"), "{debug}");
        assert!(
            !debug.contains("hunter2") && !debug.contains("sk-secret") && !debug.contains("gw-secret"),
            "{debug}"
        );
    }

    #[test]
    fn wifi_networks_stay_unique_and_bounded() {
        let mut networks = WifiNetworks::default();
        for i in 0..10 {
            networks.add(network(&format!("net{i}"), ""));
        }
        assert_eq!(networks.len(), WifiNetworks::MAX);
        assert_eq!(networks.iter().next().unwrap().ssid.as_str(), "net9");
        networks.add(network("net5", "password123"));
        assert_eq!(networks.len(), WifiNetworks::MAX);
        assert_eq!(
            networks.iter().next().unwrap().password.as_str(),
            "password123"
        );
        assert!(networks.remove(&"net5".try_into().unwrap()));
        assert!(!networks.remove(&"net5".try_into().unwrap()));
        let duplicate = r#"[{"ssid":"a","password":""},{"ssid":"a","password":""}]"#;
        assert!(serde_json::from_str::<WifiNetworks>(duplicate).is_err());
    }

    #[test]
    fn mcp_servers_sign_in_one_way() {
        let bearer: McpServer = serde_json::from_str(r#"{"name":"home","url":"http://h:1","token":"tok"}"#).unwrap();
        assert!(matches!(bearer.auth, McpAuth::Bearer(_)) && bearer.enabled);
        let oauth: McpServer =
            serde_json::from_str(r#"{"name":"gcal","url":"https://calendarmcp.googleapis.com/mcp/v1","oauth_client_id":"123.apps","oauth_scopes":"a  b"}"#).unwrap();
        let McpAuth::OAuth(client) = &oauth.auth else { panic!() };
        assert_eq!((client.client_id.as_str(), client.scopes.as_ref().map(Scopes::as_str)), ("123.apps", Some("a b")));
        assert_eq!(serde_json::from_str::<McpServer>(&serde_json::to_string(&oauth).unwrap()).unwrap(), oauth);
        assert!(serde_json::from_str::<McpServer>(r#"{"name":"x","url":"http://h","token":"t","oauth_client_id":"c"}"#).is_err());
        assert!(serde_json::from_str::<McpServer>(r#"{"name":"x","url":"http://h","oauth_scopes":"s"}"#).is_err());
        let none: McpServer = serde_json::from_str(r#"{"name":"x","url":"http://h"}"#).unwrap();
        assert_eq!(none.auth, McpAuth::None);
    }

    #[test]
    fn fetch_host_lists_validate() {
        let fetch: Fetch = serde_json::from_str("{}").unwrap();
        assert!(fetch.enabled);
        let fetch: Fetch = serde_json::from_str(r#"{"lan_hosts":["homeassistant.local","192.168.8.20"]}"#).unwrap();
        assert_eq!(fetch.lan_hosts.iter().collect::<Vec<_>>(), ["homeassistant.local", "192.168.8.20"]);
        assert!(serde_json::from_str::<Fetch>(r#"{"lan_hosts":["a.local","A.local"]}"#).is_err());
        assert!(serde_json::from_str::<Fetch>(r#"{"blocked_hosts":["not a host"]}"#).is_err());
        let many: Vec<String> = (0..17).map(|i| format!("h{i}.local")).collect();
        assert!(serde_json::from_value::<Fetch>(serde_json::json!({ "lan_hosts": many })).is_err());
    }

    /// Providers and models as the page writes them: a gateway, a chat and a quick model on it,
    /// speech on a hosted server.
    const MODELS: &[u8] = br#"{"version":3,
        "providers":[{"name":"lan","base_url":"http://192.168.1.2:8090/v1","headers":{"X-Class":"priority"}},
                     {"name":"hosted","base_url":"https://api.example.com/v1","api_key":"sk-1","timeout_s":30}],
        "language_models":[{"name":"chat","provider":"lan","model":"big","temperature":0.7,"extra_params":{"top_k":20}},
                           {"name":"quick","provider":"lan","model":"big","extra_params":{"chat_template_kwargs":{"enable_thinking":false}}}],
        "speech_to_text_models":[{"name":"whisper","provider":"hosted","model":"whisper-1"}],
        "text_to_speech_models":[{"name":"voice","provider":"hosted","model":"tts-1","voice":"alloy"}],
        "assistant":{"chat":"chat","checks":"quick","speech_to_text":"whisper","text_to_speech":"voice"}}"#;

    #[test]
    fn roles_resolve_to_a_model_and_its_provider() {
        let settings = Settings::from_json_strict(MODELS).unwrap();
        let chat = settings.chat().unwrap();
        assert_eq!((chat.model.name.as_str(), chat.provider.name.as_str()), ("chat", "lan"));
        assert_eq!(settings.checks().unwrap().model.name.as_str(), "quick");
        let tts = settings.text_to_speech().unwrap();
        assert_eq!((tts.provider.timeout_s.get(), tts.model.voice.as_ref().map(Identifier::as_str)), (30, Some("alloy")));
        // No checks model: the chat model.
        let mut no_checks = settings.clone();
        no_checks.assistant.checks = None;
        assert_eq!(no_checks.checks().unwrap().model.name.as_str(), "chat");
        assert!(Settings::default().chat().is_none());
        let back = Settings::from_json_strict(settings.to_json().as_bytes()).unwrap();
        assert_eq!(back, settings);
    }

    #[test]
    fn a_pinned_certificate_belongs_to_its_server() {
        let provider: Provider = serde_json::from_value(serde_json::json!({
            "name": "router", "base_url": "https://192.168.8.233:8444/v1", "accept_self_signed": true,
            "certificate": { "server": "192.168.8.233:8444", "sha256": "ab".repeat(32) }
        }))
        .unwrap();
        let pin = provider.pinned_for("192.168.8.233:8444").unwrap();
        assert!(pin.to_string().starts_with("AB:AB:") && pin.to_string().len() == 95);
        assert!(provider.pinned_for("192.168.8.233:9000").is_none(), "another server: not trusted");
        let back: Provider = serde_json::from_str(&serde_json::to_string(&provider).unwrap()).unwrap();
        assert_eq!(back, provider);
        assert!(Fingerprint::try_from("12:34".to_owned()).is_err());
    }

    #[test]
    fn names_must_resolve_and_be_unique() {
        let doc: serde_json::Value = serde_json::from_slice(MODELS).unwrap();
        let with = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut doc = doc.clone();
            change(&mut doc);
            Settings::from_json_strict(doc.to_string().as_bytes())
        };
        let e = with(&|d| d["language_models"][1]["provider"] = "gone".into()).unwrap_err();
        assert_eq!(e, "language_models[1].provider: no provider named \"gone\"");
        let e = with(&|d| d["assistant"]["text_to_speech"] = "whisper".into()).unwrap_err();
        assert_eq!(e, "assistant.text_to_speech: no text-to-speech model named \"whisper\"");
        let e = with(&|d| d["providers"][1]["name"] = "lan".into()).unwrap_err();
        assert!(e.contains("the provider name \"lan\" is used twice"), "{e}");
        assert!(with(&|d| d["providers"][0]["name"] = "Not A Name".into()).is_err());
        // Stored settings are repaired, not refused: the device still starts.
        let mut broken = doc.clone();
        broken["providers"] = serde_json::json!([]);
        let (settings, warnings) = Settings::from_json(broken.to_string().as_bytes()).unwrap();
        assert!(settings.language_models.is_empty() && settings.chat().is_none());
        assert!(warnings.iter().any(|w| w.contains("no provider named")), "{warnings:?}");
    }

    #[test]
    fn version_2_becomes_providers_and_models() {
        let v2 = br#"{"version":2,"assistant":{"base_url":"http://192.168.8.254:8090/v1","headers":{"x-class":"priority"},
            "chat_model":"Big","stt_model":null,"voice":"nova",
            "text_to_speech":{"base_url":"https://api.example.com/v1","api_key":"sk-tts","headers":null},
            "speech_to_text":{"base_url":null,"api_key":null,"headers":null},
            "check_params":{"chat_template_kwargs":{"enable_thinking":false}},
            "chat":{"temperature":1.0,"top_p":0.95,"chat_template_kwargs":{"enable_thinking":true},
                    "extra_params":{"top_k":20,"chat_template_kwargs":{"x":1}},"timeout_s":90,"max_tool_rounds":8},
            "follow_ups":null,"listen_for":25,"say_idle":true}}"#;
        let (settings, warnings) = Settings::from_json(v2).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let names = |v: Vec<&Name>| v.into_iter().map(Name::as_str).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(names(settings.providers.iter().map(|p| &p.name).collect()), ["default", "text-to-speech"]);
        let chat = settings.chat().unwrap();
        assert_eq!((chat.model.model.as_ref().map(Identifier::as_str), chat.provider.timeout_s.get()), (Some("Big"), 90));
        assert_eq!(chat.provider.headers.get("x-class"), Some("priority"));
        // The checks were the chat options with check_params merged in last.
        let checks = settings.checks().unwrap().model;
        assert_eq!(checks.name.as_str(), "checks");
        assert_eq!(
            serde_json::to_value(&checks.options.extra_params).unwrap(),
            serde_json::json!({"top_k": 20, "chat_template_kwargs": {"x": 1, "enable_thinking": false}})
        );
        let stt = settings.speech_to_text().unwrap();
        assert_eq!((stt.provider.name.as_str(), stt.model.model.clone()), ("default", None));
        let tts = settings.text_to_speech().unwrap();
        assert_eq!((tts.provider.name.as_str(), tts.provider.api_key.as_ref().map(Secret::as_str)), ("text-to-speech", Some("sk-tts")));
        assert_eq!(tts.model.voice.as_ref().map(Identifier::as_str), Some("nova"));
        let a = &settings.assistant;
        assert_eq!((a.max_tool_rounds.get(), a.listen_for.get(), a.say_idle), (8, 25, true));
        // Nothing set at all: nothing made up.
        let (empty, _) = Settings::from_json(br#"{"version":2,"assistant":{}}"#).unwrap();
        assert!(empty.providers.is_empty() && empty.language_models.is_empty() && empty.chat().is_none());
    }

    #[test]
    fn version_1_switches_move_to_the_free_fields() {
        let v1 = br#"{"version":1,"assistant":{"base_url":"http://h/v1","chat_model":"m",
            "chat":{"thinking":"on","reasoning_effort":"medium","extra_params":{"top_k":20}}}}"#;
        let (settings, warnings) = Settings::from_json(v1).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let chat = &settings.chat().unwrap().model.options;
        assert_eq!(serde_json::to_value(&chat.chat_template_kwargs).unwrap(), serde_json::json!({"enable_thinking": true}));
        assert_eq!(serde_json::to_value(&chat.extra_params).unwrap(), serde_json::json!({"top_k": 20, "reasoning_effort": "medium"}));
        // Checks were always sent with thinking off: a checks model says so.
        let checks = &settings.checks().unwrap().model.options;
        assert_eq!(checks.extra_params.as_ref().unwrap().get()["chat_template_kwargs"], serde_json::json!({"enable_thinking": false}));
        assert!(Settings::default().to_json().contains("\"version\":3"));
    }

    #[test]
    fn request_options_validate() {
        let json = r#"{"temperature":0.7,"top_p":1,"max_tokens":300,
            "stop":["\n\n"],"chat_template_kwargs":{"foo":true},"extra_params":{"seed":1}}"#;
        let options: RequestOptions = serde_json::from_str(json).unwrap();
        assert_eq!(options.temperature.unwrap().get(), 0.7);
        let back: RequestOptions = serde_json::from_str(&serde_json::to_string(&options).unwrap()).unwrap();
        assert_eq!(back, options);
        for bad in [r#"{"temperature":2.5}"#, r#"{"stop":["a","b","c","d","e"]}"#, r#"{"extra_params":[1]}"#, r#"{"thinking":"off"}"#] {
            assert!(serde_json::from_str::<RequestOptions>(bad).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Provider>(r#"{"name":"a","base_url":"http://h/v1","timeout_s":1}"#).is_err());
        assert_eq!(Assistant::default().max_tool_rounds.get(), 6);
    }

    #[test]
    fn follow_ups_and_listening_defaults_and_bounds() {
        let assistant: Assistant = serde_json::from_str("{}").unwrap();
        assert_eq!(assistant.follow_ups, None, "no limit");
        assert_eq!((assistant.listen_for.get(), assistant.say_idle), (20, false));
        let assistant: Assistant = serde_json::from_str(r#"{"follow_ups":0,"listen_for":45}"#).unwrap();
        assert_eq!((assistant.follow_ups.map(FollowUps::get), assistant.listen_for.get()), (Some(0), 45));
        assert!(serde_json::from_str::<Assistant>(r#"{"follow_ups":21}"#).is_err());
        assert!(serde_json::from_str::<Assistant>(r#"{"listen_for":2}"#).is_err());
        assert_eq!(assistant.end_pause_ms.get(), 1500, "unset: a pause of a second and a half");
        let assistant: Assistant = serde_json::from_str(r#"{"end_pause_ms":2500}"#).unwrap();
        assert_eq!(assistant.end_pause_ms.get(), 2500);
        assert!(serde_json::from_str::<Assistant>(r#"{"end_pause_ms":100}"#).is_err());
        let audio: Audio = serde_json::from_str(r#"{"volume":40}"#).unwrap();
        assert_eq!(audio.alarm_minutes.get(), 5, "unset: a timer rings for five minutes");
        assert_eq!(serde_json::from_str::<Audio>(r#"{"alarm_minutes":15}"#).unwrap().alarm_minutes.get(), 15);
        assert!(serde_json::from_str::<Audio>(r#"{"alarm_minutes":0}"#).is_err());
    }

    #[test]
    fn round_trips() {
        let mut settings = Settings::default();
        settings.wifi.add(network("home", "correct horse"));
        settings.providers = serde_json::from_str(r#"[{"name":"lan","base_url":"http://192.168.1.2:8090/v1"}]"#).unwrap();
        settings.display.theme = Theme::Light;
        settings.display.sleep_after = SleepAfter::Never;
        settings.time.tz = "CET-1CEST,M3.5.0,M10.5.0/3".try_into().unwrap();
        let json = settings.to_json();
        assert!(json.contains("\"version\":3"));
        let (loaded, warnings) = Settings::from_json(json.as_bytes()).unwrap();
        assert_eq!(loaded, settings);
        assert!(warnings.is_empty());
    }

    #[test]
    fn invalid_section_falls_back_alone() {
        let json = r#"{"version":3,
            "wifi":[{"ssid":"home","password":"correct horse"}],
            "providers":[{"name":"lan","base_url":"not a url"}],
            "display":{"brightness":250}}"#;
        let (settings, warnings) = Settings::from_json(json.as_bytes()).unwrap();
        assert_eq!(settings.wifi.len(), 1);
        assert!(settings.providers.is_empty());
        assert_eq!(settings.display, Display::default());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("providers"), "{warnings:?}");
        assert!(warnings[1].starts_with("display.brightness"), "{warnings:?}");
    }

    #[test]
    fn rejects_unreadable_and_newer_documents() {
        assert!(matches!(
            Settings::from_json(b"\xff"),
            Err(LoadError::Corrupt(_))
        ));
        assert!(matches!(
            Settings::from_json(b"[1]"),
            Err(LoadError::Corrupt(_))
        ));
        assert_eq!(
            Settings::from_json(br#"{"version":9}"#),
            Err(LoadError::TooNew(9))
        );
        let (settings, warnings) = Settings::from_json(b"{}").unwrap();
        assert_eq!(settings, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn corrections_fix_whole_words_once() {
        let c = |heard: &str, correct: &str| Correction { heard: heard.try_into().unwrap(), correct: correct.try_into().unwrap() };
        let list = Corrections::try_from(vec![c("Desi", "Jessie"), c("ann", "Ann Lee"), c("quen", "Qwen")]).unwrap();
        assert_eq!(list.apply("Post this for desi. Design, Desi's call."), "Post this for Jessie. Design, Jessie's call.");
        assert_eq!(list.apply("Ann and Ann Lee"), "Ann Lee and Ann Lee", "already right stays right");
        assert_eq!(list.apply(&list.apply("ann")), "Ann Lee", "applying twice changes nothing more");
        assert_eq!(list.apply("the Quen model"), "the Qwen model");
        assert!(matches!(list.apply("nothing here"), std::borrow::Cow::Borrowed(_)));
        assert_eq!(list.apply("café desi"), "café Jessie");
        assert!(Corrections::try_from(vec![c("Desi", "Jessie"), c("desi", "Jess")]).is_err());
        assert!(Corrections::try_from(vec![c("Jessie", "Jessie")]).is_err());
        assert!(Phrase::try_from("  ").is_err());
        let mut list = list;
        list.add(c("DESI", "Jess")).unwrap();
        assert_eq!(list.apply("desi"), "Jess", "replaced, not added twice");
    }

    #[test]
    fn night_hours_wrap_past_midnight() {
        let night = |from: &str, to: &str| NightMode {
            enabled: true,
            from: from.try_into().unwrap(),
            to: to.try_into().unwrap(),
            ..NightMode::default()
        };
        let n = night("22:00", "07:00");
        assert!(n.covers(23, 30) && n.covers(0, 0) && n.covers(6, 59) && n.covers(22, 0));
        assert!(!n.covers(7, 0) && !n.covers(12, 0) && !n.covers(21, 59));
        let day = night("01:00", "05:30");
        assert!(day.covers(3, 0) && !day.covers(5, 30) && !day.covers(0, 59));
        assert!(!night("07:00", "07:00").covers(7, 0));
        assert!(!NightMode::default().covers(23, 0), "off by default");
        assert!(ClockTime::try_from("24:00").is_err() && ClockTime::try_from("7:5").is_err() && ClockTime::try_from("7:05").is_ok());
    }

    #[test]
    fn night_mode_dims_unless_told_to_turn_off() {
        let old: NightMode = serde_json::from_str(r#"{"enabled":true,"from":"22:00","to":"07:00"}"#).unwrap();
        assert_eq!(old.screen, NightScreen::Dim, "settings saved before the choice existed");
        let off: NightMode = serde_json::from_str(r#"{"enabled":true,"screen":"off"}"#).unwrap();
        assert_eq!(off.screen, NightScreen::Off);
        assert!(serde_json::from_str::<NightMode>(r#"{"screen":"dark"}"#).is_err());
    }

    #[test]
    fn the_wake_word_and_follow_ups_are_on_unless_turned_off() {
        let old: Assistant = serde_json::from_str(r#"{"listen_for":20}"#).unwrap();
        assert_eq!((old.wake_word, old.after_answer), (WakeWord::On, AfterAnswer::Listen), "settings saved before the choices existed");
        let quiet: Assistant = serde_json::from_str(r#"{"wake_word":"off","after_answer":"wait"}"#).unwrap();
        assert_eq!((quiet.wake_word, quiet.after_answer), (WakeWord::Off, AfterAnswer::Wait));
        let asked: Assistant = serde_json::from_str(r#"{"after_answer":"question"}"#).unwrap();
        assert_eq!(asked.after_answer, AfterAnswer::Question);
        let json = serde_json::to_value(&quiet).unwrap();
        assert_eq!((json["wake_word"].as_str(), json["after_answer"].as_str()), (Some("off"), Some("wait")));
        assert!(serde_json::from_str::<Assistant>(r#"{"wake_word":"maybe"}"#).is_err());
    }
}
