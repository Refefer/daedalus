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
/// reasoning effort) moved into the free request fields.
pub const VERSION: u32 = 2;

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

/// The OpenAI-compatible endpoint and models. Nothing is assumed: unset fields stay unset
/// until the user (or the build environment) provides them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Assistant {
    pub base_url: Option<BaseUrl>,
    pub api_key: Option<Secret>,
    /// Sent with every request to the endpoint: chat, checks, speech to text, and speech.
    pub headers: Headers,
    pub chat_model: Option<Identifier>,
    /// For the quick checks and structured answers; unset, the chat model.
    pub checker_model: Option<Identifier>,
    /// Merged into the checks' and structured answers' requests after the chat options (objects
    /// merge), e.g. whatever turns a model's thinking off where it has any.
    pub check_params: Option<JsonObject>,
    pub stt_model: Option<Identifier>,
    pub tts_model: Option<Identifier>,
    pub voice: Option<Identifier>,
    /// Where speech is transcribed: the endpoint above unless set.
    pub speech_to_text: SpeechServer,
    /// Where replies are turned into speech: the endpoint above unless set.
    pub text_to_speech: SpeechServer,
    pub system_prompt: Option<LongText>,
    /// How chat requests are made (the same knobs as ai-town's endpoints).
    pub chat: ChatOptions,
    /// Questions answered in a row without the wake word; unset: no limit (the conversation
    /// still closes after 30 s of silence, on goodbye, or when speech wasn't meant for it).
    pub follow_ups: Option<FollowUps>,
    /// How long the device listens for a follow-up (or a first question) before it stops.
    pub listen_for: ListenSecs,
    /// Also say out loud that it stopped listening (it's always shown).
    pub say_idle: bool,
}

/// Another OpenAI-compatible server for one speech service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub base_url: BaseUrl,
    pub api_key: Option<Secret>,
    pub headers: Headers,
}

/// The server for speech to text or text to speech: the assistant's endpoint (with its key and
/// headers), or one of its own. A key or headers without a URL is refused rather than ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawSpeechServer", into = "RawSpeechServer")]
pub struct SpeechServer(Option<Endpoint>);

impl SpeechServer {
    /// Its own server, if set.
    pub fn own(&self) -> Option<&Endpoint> {
        self.0.as_ref()
    }
}

impl From<Endpoint> for SpeechServer {
    fn from(endpoint: Endpoint) -> Self {
        Self(Some(endpoint))
    }
}

/// The stored and posted form: every field optional (the web page sends an empty section as
/// nulls).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawSpeechServer {
    base_url: Option<BaseUrl>,
    api_key: Option<Secret>,
    headers: Headers,
}

impl TryFrom<RawSpeechServer> for SpeechServer {
    type Error = Invalid;
    fn try_from(raw: RawSpeechServer) -> Result<Self, Invalid> {
        match raw.base_url {
            Some(base_url) => Ok(Self(Some(Endpoint { base_url, api_key: raw.api_key, headers: raw.headers }))),
            None if raw.api_key.is_none() && raw.headers.is_empty() => Ok(Self(None)),
            None => invalid("base_url: set the server's address, or clear its key and headers to use the assistant's"),
        }
    }
}

impl From<SpeechServer> for RawSpeechServer {
    fn from(value: SpeechServer) -> Self {
        match value.0 {
            Some(e) => Self { base_url: Some(e.base_url), api_key: e.api_key, headers: e.headers },
            None => Self::default(),
        }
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "Option<serde_json::Map<String, serde_json::Value>>",
    into = "Option<serde_json::Map<String, serde_json::Value>>"
)]
pub struct Headers(Vec<(String, String)>);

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

/// Request options for chat completions. Unset options are left out of the request, so the
/// server's defaults apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatOptions {
    pub temperature: Option<Hundredths<200>>,
    pub top_p: Option<Hundredths<100>>,
    pub max_tokens: Option<std::num::NonZeroU32>,
    pub stop: StopList,
    /// Sent as `chat_template_kwargs`, for servers whose chat templates take arguments.
    pub chat_template_kwargs: Option<JsonObject>,
    /// Merged into the request last (objects merge into the device's own): whatever the model
    /// needs that the device doesn't send by itself, such as `reasoning_effort`.
    pub extra_params: Option<JsonObject>,
    pub timeout_s: TimeoutSecs,
    pub max_tool_rounds: ToolRounds,
}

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

/// When the screen turns off without touch or assistant activity. Stored as minutes, 0 = never.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum SleepAfter {
    Never,
    Minutes(NonZeroU16),
}

impl SleepAfter {
    pub const MAX_MINUTES: u16 = 240;
    /// The choices the settings screen cycles through.
    pub const CHOICES: [u16; 6] = [1, 5, 10, 30, 60, 0];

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

/// Night hours, when an idle screen turns off instead of dimming.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NightMode {
    pub enabled: bool,
    pub from: ClockTime,
    pub to: ClockTime,
}

impl Default for NightMode {
    fn default() -> Self {
        Self { enabled: false, from: ClockTime("22:00".into()), to: ClockTime("07:00".into()) }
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
}

impl Default for Display {
    fn default() -> Self {
        Self {
            brightness: Percent(80),
            theme: Theme::default(),
            sleep_after: SleepAfter::default(),
            night: NightMode::default(),
            custom_colors: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    pub volume: Percent,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            volume: Percent(70),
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
}

impl Default for Web {
    fn default() -> Self {
        Self { enabled: true }
    }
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
    /// How often the note taker updates the notes, in seconds of new conversation.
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
    pub mcp: McpServers,
    pub fetch: Fetch,
    pub display: Display,
    pub audio: Audio,
    pub time: Time,
    pub web: Web,
    pub recording: Recording,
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
    mcp: &'a McpServers,
    fetch: &'a Fetch,
    display: &'a Display,
    audio: &'a Audio,
    time: &'a Time,
    web: &'a Web,
    recording: &'a Recording,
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
            mcp: &self.mcp,
            fetch: &self.fetch,
            display: &self.display,
            audio: &self.audio,
            time: &self.time,
            web: &self.web,
            recording: &self.recording,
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
            mcp: take("mcp", section("mcp"), &mut warnings),
            fetch: take("fetch", section("fetch"), &mut warnings),
            display: take("display", section("display"), &mut warnings),
            audio: take("audio", section("audio"), &mut warnings),
            time: take("time", section("time"), &mut warnings),
            web: take("web", section("web"), &mut warnings),
            recording: take("recording", section("recording"), &mut warnings),
        };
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
        Ok(Settings {
            wifi: doc.wifi,
            assistant: doc.assistant,
            mcp: doc.mcp,
            fetch: doc.fetch,
            display: doc.display,
            audio: doc.audio,
            time: doc.time,
            web: doc.web,
            recording: doc.recording,
        })
    }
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
        settings.assistant.api_key = Some("sk-secret".try_into().unwrap());
        let debug = format!("{settings:?}");
        assert!(
            !debug.contains("hunter2") && !debug.contains("sk-secret"),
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

    #[test]
    fn speech_servers_default_to_the_assistant() {
        let assistant: Assistant = serde_json::from_str("{}").unwrap();
        assert!(assistant.speech_to_text.own().is_none() && assistant.text_to_speech.own().is_none());
        let empty: Assistant = serde_json::from_str(r#"{"text_to_speech":{"base_url":null,"api_key":null,"headers":null}}"#).unwrap();
        assert!(empty.text_to_speech.own().is_none(), "the page's empty section");
        let own: Assistant = serde_json::from_str(
            r#"{"text_to_speech":{"base_url":"https://api.example.com/v1","api_key":"sk-1","headers":{"X-Org":"me"}}}"#,
        )
        .unwrap();
        let e = own.text_to_speech.own().unwrap();
        assert_eq!((e.base_url.as_str(), e.headers.get("x-org")), ("https://api.example.com/v1", Some("me")));
        let err = Settings::from_json_strict(br#"{"assistant":{"speech_to_text":{"api_key":"sk-1"}}}"#).unwrap_err();
        assert!(err.contains("set the server's address"), "{err}");
        let back: Assistant = serde_json::from_str(&serde_json::to_string(&own).unwrap()).unwrap();
        assert_eq!(back, own);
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
    }

    #[test]
    fn version_1_switches_move_to_the_free_fields() {
        let v1 = br#"{"version":1,"assistant":{"chat":{"thinking":"on","reasoning_effort":"medium",
            "extra_params":{"top_k":20}}}}"#;
        let (settings, warnings) = Settings::from_json(v1).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let chat = &settings.assistant.chat;
        assert_eq!(serde_json::to_value(&chat.chat_template_kwargs).unwrap(), serde_json::json!({"enable_thinking": true}));
        assert_eq!(serde_json::to_value(&chat.extra_params).unwrap(), serde_json::json!({"top_k": 20, "reasoning_effort": "medium"}));
        assert_eq!(
            serde_json::to_value(&settings.assistant.check_params).unwrap(),
            serde_json::json!({"chat_template_kwargs": {"enable_thinking": false}}),
            "checks were always sent with thinking off"
        );
        // Thinking off left the effort out; default sent neither switch.
        let (off, _) = Settings::from_json(br#"{"version":1,"assistant":{"chat":{"thinking":"off","reasoning_effort":"low"}}}"#).unwrap();
        assert_eq!(off.assistant.chat.extra_params, None);
        let (plain, _) = Settings::from_json(br#"{"version":1,"assistant":{"chat":{"thinking":"default"}}}"#).unwrap();
        assert_eq!((plain.assistant.chat.chat_template_kwargs.clone(), plain.assistant.chat.extra_params.clone()), (None, None));
        // New installs send nothing model-specific.
        assert_eq!(Settings::default().assistant.check_params, None);
        assert!(Settings::default().to_json().contains("\"version\":2"));
    }

    #[test]
    fn chat_options_validate_and_round_trip() {
        let json = r#"{"temperature":0.7,"top_p":1,"max_tokens":300,
            "stop":["\n\n"],"chat_template_kwargs":{"foo":true},"extra_params":{"seed":1},"timeout_s":90,
            "max_tool_rounds":0}"#;
        let options: ChatOptions = serde_json::from_str(json).unwrap();
        assert_eq!(options.temperature.unwrap().get(), 0.7);
        assert!(serde_json::from_str::<ChatOptions>(r#"{"thinking":"off"}"#).is_err(), "only version 1 had it");
        assert_eq!(options.max_tool_rounds.get(), 0);
        let back: ChatOptions = serde_json::from_str(&serde_json::to_string(&options).unwrap()).unwrap();
        assert_eq!(back, options);
        assert!(serde_json::from_str::<ChatOptions>(r#"{"temperature":2.5}"#).is_err());
        assert!(serde_json::from_str::<ChatOptions>(r#"{"timeout_s":1}"#).is_err());
        assert!(serde_json::from_str::<ChatOptions>(r#"{"stop":["a","b","c","d","e"]}"#).is_err());
        assert!(serde_json::from_str::<ChatOptions>(r#"{"extra_params":[1]}"#).is_err());
        assert!(serde_json::from_str::<ChatOptions>(r#"{"max_tool_rounds":17}"#).is_err());
        assert_eq!(ChatOptions::default().timeout_s.get(), 60);
        assert_eq!(ChatOptions::default().max_tool_rounds.get(), 6);
    }

    #[test]
    fn round_trips() {
        let mut settings = Settings::default();
        settings.wifi.add(network("home", "correct horse"));
        settings.assistant.base_url = Some("http://192.168.1.2:8090/v1".try_into().unwrap());
        settings.display.theme = Theme::Light;
        settings.display.sleep_after = SleepAfter::Never;
        settings.time.tz = "CET-1CEST,M3.5.0,M10.5.0/3".try_into().unwrap();
        let json = settings.to_json();
        assert!(json.contains("\"version\":2"));
        let (loaded, warnings) = Settings::from_json(json.as_bytes()).unwrap();
        assert_eq!(loaded, settings);
        assert!(warnings.is_empty());
    }

    #[test]
    fn invalid_section_falls_back_alone() {
        let json = r#"{"version":1,
            "wifi":[{"ssid":"home","password":"correct horse"}],
            "assistant":{"base_url":"not a url"},
            "display":{"brightness":250}}"#;
        let (settings, warnings) = Settings::from_json(json.as_bytes()).unwrap();
        assert_eq!(settings.wifi.len(), 1);
        assert_eq!(settings.assistant, Assistant::default());
        assert_eq!(settings.display, Display::default());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].starts_with("assistant.base_url"),
            "{warnings:?}"
        );
        assert!(
            warnings[1].starts_with("display.brightness"),
            "{warnings:?}"
        );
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
        let night = |from: &str, to: &str| NightMode { enabled: true, from: from.try_into().unwrap(), to: to.try_into().unwrap() };
        let n = night("22:00", "07:00");
        assert!(n.covers(23, 30) && n.covers(0, 0) && n.covers(6, 59) && n.covers(22, 0));
        assert!(!n.covers(7, 0) && !n.covers(12, 0) && !n.covers(21, 59));
        let day = night("01:00", "05:30");
        assert!(day.covers(3, 0) && !day.covers(5, 30) && !day.covers(0, 59));
        assert!(!night("07:00", "07:00").covers(7, 0));
        assert!(!NightMode::default().covers(23, 0), "off by default");
        assert!(ClockTime::try_from("24:00").is_err() && ClockTime::try_from("7:5").is_err() && ClockTime::try_from("7:05").is_ok());
    }
}
