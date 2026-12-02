//! Providers and models: named OpenAI-compatible servers, and named models on them, which the
//! assistant's roles (chat, quick checks, speech to text, text to speech) pick by name.
//!
//! A provider is a server with its key, headers and timeout. A model is a provider, the model id
//! it is asked for, and the settings that belong to that model (sampling and template arguments
//! for a language model, the voice for speech). One list per kind, so each form holds only its
//! own fields and each role can only pick a model of the right kind.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{BaseUrl, Headers, Hundredths, Identifier, Invalid, JsonObject, Secret, StopList, TimeoutSecs, invalid};

checked_string!(
    /// A provider's or model's name, which roles and models refer to it by: 1–32 of
    /// `a-z 0-9 _ -`.
    Name,
    |s| {
        if (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') {
            Ok(s)
        } else {
            invalid("a name must be 1–32 characters of a-z, 0-9, _ and -")
        }
    }
);
debug_plain!(Name);

/// Something listed by name.
pub trait Named {
    fn name(&self) -> &Name;
    /// What one is called in messages ("provider", "language model").
    const KIND: &'static str;
}

/// A list of named entries: at most `MAX`, names unique.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<T>", into = "Vec<T>")]
#[serde(bound(deserialize = "T: Named + Deserialize<'de> + Clone", serialize = "T: Serialize + Clone"))]
pub struct NamedList<T, const MAX: usize>(Vec<T>);

impl<T, const MAX: usize> Default for NamedList<T, MAX> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Named, const MAX: usize> NamedList<T, MAX> {
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter()
    }

    pub fn get(&self, name: &Name) -> Option<&T> {
        self.0.iter().find(|e| e.name() == name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn get_mut(&mut self, name: &str) -> Option<&mut T> {
        self.0.iter_mut().find(|e| e.name().as_str() == name)
    }

    /// Keeps the entries `keep` says yes to.
    pub(super) fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.0.retain(keep);
    }
}

impl<T: Named, const MAX: usize> TryFrom<Vec<T>> for NamedList<T, MAX> {
    type Error = Invalid;
    fn try_from(entries: Vec<T>) -> Result<Self, Invalid> {
        if entries.len() > MAX {
            return invalid(format!("at most {MAX} of them"));
        }
        for (i, e) in entries.iter().enumerate() {
            if entries[..i].iter().any(|f| f.name() == e.name()) {
                return invalid(format!("the {} name {:?} is used twice", T::KIND, e.name().as_str()));
            }
        }
        Ok(Self(entries))
    }
}

impl<T, const MAX: usize> From<NamedList<T, MAX>> for Vec<T> {
    fn from(value: NamedList<T, MAX>) -> Self {
        value.0
    }
}

/// An OpenAI-compatible server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: Name,
    pub base_url: BaseUrl,
    #[serde(default)]
    pub api_key: Option<Secret>,
    /// Sent with every request to it; one named here replaces the device's own.
    #[serde(default)]
    pub headers: Headers,
    /// How long to wait for it.
    #[serde(default)]
    pub timeout_s: TimeoutSecs,
    /// Accept a self-signed certificate from an `https://` server (one on the owner's network):
    /// the first one it presents is trusted ([`Provider::certificate`]) and must stay the same.
    #[serde(default)]
    pub accept_self_signed: bool,
    /// The self-signed certificate trusted for this provider, set by the device when it first
    /// connects (with `accept_self_signed`); a different one is refused until the owner
    /// accepts it.
    #[serde(default)]
    pub certificate: Option<PinnedCertificate>,
}

impl Provider {
    /// The trusted certificate for `server` (`host:port`), when it was trusted for that server.
    pub fn pinned_for(&self, server: &str) -> Option<&Fingerprint> {
        self.certificate.as_ref().filter(|c| c.server == server).map(|c| &c.sha256)
    }
}

/// A certificate's SHA-256, written as colon-separated hex pairs (`AB:CD:…`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint(pub [u8; 32]);

impl TryFrom<String> for Fingerprint {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Invalid> {
        let hex: String = s.chars().filter(|c| *c != ':').collect();
        let mut bytes = [0u8; 32];
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return invalid("a certificate fingerprint is 32 bytes of hex");
        }
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("checked hex");
        }
        Ok(Self(bytes))
    }
}

impl From<Fingerprint> for String {
    fn from(f: Fingerprint) -> String {
        f.to_string()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex: Vec<String> = self.0.iter().map(|b| format!("{b:02X}")).collect();
        f.write_str(&hex.join(":"))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A trusted self-signed certificate: for which server (`host:port`), and its fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedCertificate {
    pub server: String,
    pub sha256: Fingerprint,
}

impl Named for Provider {
    const KIND: &'static str = "provider";
    fn name(&self) -> &Name {
        &self.name
    }
}

/// How a language model is asked: unset options are left out, so the server's defaults apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestOptions {
    pub temperature: Option<Hundredths<200>>,
    pub top_p: Option<Hundredths<100>>,
    pub max_tokens: Option<std::num::NonZeroU32>,
    pub stop: StopList,
    /// Sent as `chat_template_kwargs`, for servers whose chat templates take arguments.
    pub chat_template_kwargs: Option<JsonObject>,
    /// Merged into the request last (objects merge into the device's own): whatever the model
    /// takes that the device doesn't send by itself.
    pub extra_params: Option<JsonObject>,
}

/// A language model: a provider, the id to ask it for (unset: its default), and its options.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawLanguageModel", into = "RawLanguageModel")]
pub struct LanguageModel {
    pub name: Name,
    pub provider: Name,
    pub model: Option<Identifier>,
    pub options: RequestOptions,
    /// What the provider charges per million tokens sent to the model, and per million it
    /// answers with: for the cost shown with the tokens used. Unset: no cost is shown.
    pub price_in: Option<Price>,
    pub price_out: Option<Price>,
    /// How many tokens the model takes in one request, its answer included. Unset: no limit is
    /// assumed, so nothing is ever cut into parts to fit.
    pub context_window: Option<ContextWindow>,
}

/// A model's context window in tokens (stored as a whole number), at least enough for a prompt
/// and an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct ContextWindow(u32);

impl ContextWindow {
    pub const MIN: u32 = 2048;

    pub fn tokens(self) -> u32 {
        self.0
    }
}

impl TryFrom<u64> for ContextWindow {
    type Error = Invalid;
    fn try_from(value: u64) -> Result<Self, Invalid> {
        match u32::try_from(value) {
            Ok(tokens) if tokens >= Self::MIN => Ok(Self(tokens)),
            _ => Err(Invalid(format!("a context window must be {} tokens or more", Self::MIN))),
        }
    }
}

impl From<ContextWindow> for u64 {
    fn from(value: ContextWindow) -> u64 {
        value.0.into()
    }
}

impl LanguageModel {
    /// `(input, output)` prices per million tokens, when either is set (the other is then free).
    pub fn price(&self) -> Option<(f64, f64)> {
        (self.price_in.is_some() || self.price_out.is_some())
            .then(|| (self.price_in.map_or(0.0, Price::get), self.price_out.map_or(0.0, Price::get)))
    }
}

/// A price per million tokens in thousandths, in whatever currency the provider charges
/// (stored and written as a decimal: 0.15), up to 10000.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Price(u32);

impl Price {
    pub const MAX: f64 = 10_000.0;

    pub fn get(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

impl TryFrom<f64> for Price {
    type Error = Invalid;
    fn try_from(value: f64) -> Result<Self, Invalid> {
        if value.is_finite() && (0.0..=Self::MAX).contains(&value) {
            Ok(Self((value * 1000.0).round() as u32))
        } else {
            Err(Invalid(format!("must be between 0 and {}", Self::MAX)))
        }
    }
}

impl From<Price> for f64 {
    fn from(value: Price) -> f64 {
        value.get()
    }
}

/// The stored form: the options written alongside the name (flat, as the page edits them).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLanguageModel {
    name: Name,
    provider: Name,
    #[serde(default)]
    model: Option<Identifier>,
    #[serde(default)]
    temperature: Option<Hundredths<200>>,
    #[serde(default)]
    top_p: Option<Hundredths<100>>,
    #[serde(default)]
    max_tokens: Option<std::num::NonZeroU32>,
    #[serde(default)]
    stop: StopList,
    #[serde(default)]
    chat_template_kwargs: Option<JsonObject>,
    #[serde(default)]
    extra_params: Option<JsonObject>,
    #[serde(default)]
    price_in: Option<Price>,
    #[serde(default)]
    price_out: Option<Price>,
    #[serde(default)]
    context_window: Option<ContextWindow>,
}

impl From<RawLanguageModel> for LanguageModel {
    fn from(r: RawLanguageModel) -> Self {
        Self {
            name: r.name,
            provider: r.provider,
            model: r.model,
            options: RequestOptions {
                temperature: r.temperature,
                top_p: r.top_p,
                max_tokens: r.max_tokens,
                stop: r.stop,
                chat_template_kwargs: r.chat_template_kwargs,
                extra_params: r.extra_params,
            },
            price_in: r.price_in,
            price_out: r.price_out,
            context_window: r.context_window,
        }
    }
}

impl From<LanguageModel> for RawLanguageModel {
    fn from(m: LanguageModel) -> Self {
        let o = m.options;
        Self {
            name: m.name,
            provider: m.provider,
            model: m.model,
            temperature: o.temperature,
            top_p: o.top_p,
            max_tokens: o.max_tokens,
            stop: o.stop,
            chat_template_kwargs: o.chat_template_kwargs,
            extra_params: o.extra_params,
            price_in: m.price_in,
            price_out: m.price_out,
            context_window: m.context_window,
        }
    }
}

impl Named for LanguageModel {
    const KIND: &'static str = "language model";
    fn name(&self) -> &Name {
        &self.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechToTextModel {
    pub name: Name,
    pub provider: Name,
    #[serde(default)]
    pub model: Option<Identifier>,
}

impl Named for SpeechToTextModel {
    const KIND: &'static str = "speech-to-text model";
    fn name(&self) -> &Name {
        &self.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextToSpeechModel {
    pub name: Name,
    pub provider: Name,
    #[serde(default)]
    pub model: Option<Identifier>,
    #[serde(default)]
    pub voice: Option<Identifier>,
    /// Merged into the speech request last.
    #[serde(default)]
    pub extra_params: Option<JsonObject>,
}

impl Named for TextToSpeechModel {
    const KIND: &'static str = "text-to-speech model";
    fn name(&self) -> &Name {
        &self.name
    }
}

pub type Providers = NamedList<Provider, 8>;
pub type LanguageModels = NamedList<LanguageModel, 8>;
pub type SpeechToTextModels = NamedList<SpeechToTextModel, 4>;
pub type TextToSpeechModels = NamedList<TextToSpeechModel, 4>;

/// A role's model with its provider.
#[derive(Debug)]
pub struct Resolved<'a, M> {
    pub provider: &'a Provider,
    pub model: &'a M,
}

// Two references: copyable whatever the model type is (a derive would ask for `M: Copy`).
impl<M> Clone for Resolved<'_, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for Resolved<'_, M> {}

/// A model of some kind: which provider it is on.
pub trait OnProvider: Named {
    fn provider(&self) -> &Name;
}

impl OnProvider for LanguageModel {
    fn provider(&self) -> &Name {
        &self.provider
    }
}

impl OnProvider for SpeechToTextModel {
    fn provider(&self) -> &Name {
        &self.provider
    }
}

impl OnProvider for TextToSpeechModel {
    fn provider(&self) -> &Name {
        &self.provider
    }
}

/// The model `name` in `models` with its provider, when both exist.
pub(super) fn resolve<'a, M: OnProvider, const N: usize>(
    providers: &'a Providers,
    models: &'a NamedList<M, N>,
    name: Option<&Name>,
) -> Option<Resolved<'a, M>> {
    let model = models.get(name?)?;
    Some(Resolved { provider: providers.get(model.provider())?, model })
}

/// The first model in `models` whose provider isn't in `providers`: (index, provider name).
pub(super) fn missing_provider<M: OnProvider, const N: usize>(providers: &Providers, models: &NamedList<M, N>) -> Option<(usize, String)> {
    models.iter().enumerate().find(|(_, m)| providers.get(m.provider()).is_none()).map(|(i, m)| (i, m.provider().as_str().to_owned()))
}
