//! Typed configuration. Every backend variant carries exactly the fields it needs, and
//! values with constraints are newtypes validated during deserialization, so a loaded
//! `Config` is always usable.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use figment::value::{Dict, Value};
use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

/// Built-in defaults. LLM settings are deliberately absent: they must come from the user.
const DEFAULTS: &str = include_str!("../config.default.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub llm: LlmConfig,
    pub stt: SttConfig,
    pub tts: TtsConfig,
    pub vad: VadConfig,
    pub conversation: ConversationConfig,
    pub gateway: GatewayConfig,
}

/// The OpenAI-compatible gateway under `/v1`: speech endpoints served locally, everything else
/// proxied to the `[llm]` endpoint.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    pub enabled: bool,
    /// When set, `/v1` requires `Authorization: Bearer <key>`.
    #[serde(default, deserialize_with = "empty_as_none")]
    pub api_key: Option<NonEmptyString>,
    /// Model ids advertised in `/v1/models` for the speech endpoints.
    pub stt_model: NonEmptyString,
    pub tts_model: NonEmptyString,
    pub max_upload_mb: u32,
    /// Longest audio accepted for transcription.
    #[serde(with = "humantime_serde")]
    pub max_audio: Duration,
    pub max_speech_chars: usize,
}

/// A remote speech service speaking the OpenAI-compatible audio API.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteSpeech {
    /// Base URL including the version path, e.g. `http://localhost:PORT/v1`.
    pub base_url: Url,
    pub model: NonEmptyString,
    #[serde(default, deserialize_with = "empty_as_none")]
    pub api_key: Option<NonEmptyString>,
    #[serde(with = "humantime_serde", default = "default_remote_timeout")]
    pub timeout: Duration,
}

/// A remote OpenAI-compatible TTS service.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteTts {
    pub base_url: Url,
    pub model: NonEmptyString,
    /// Voice used when a request doesn't name one.
    pub voice: NonEmptyString,
    #[serde(default, deserialize_with = "empty_as_none")]
    pub api_key: Option<NonEmptyString>,
    #[serde(with = "humantime_serde", default = "default_remote_timeout")]
    pub timeout: Duration,
}

fn default_remote_timeout() -> Duration {
    Duration::from_secs(60)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    /// Directory that relative model paths are resolved against.
    pub models_dir: PathBuf,
    /// WebSocket URL handed to devices; derived from the OTA request's Host header when unset.
    #[serde(default, deserialize_with = "empty_as_none")]
    pub public_ws_url: Option<Url>,
    /// When set, devices must present `Authorization: Bearer <token>` (LAN-grade only).
    #[serde(default, deserialize_with = "empty_as_none")]
    pub device_token: Option<NonEmptyString>,
    /// When non-empty, only these Device-Id headers (MAC addresses) may connect.
    #[serde(default)]
    pub allowed_device_ids: Vec<String>,
    /// Engine instances (threads) for each stage; turns from several devices queue on them.
    pub stt_workers: Workers,
    pub tts_workers: Workers,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    /// Base URL of an OpenAI-compatible API, including the version path (e.g. `/v1`).
    pub base_url: Url,
    pub model: NonEmptyString,
    #[serde(default, deserialize_with = "empty_as_none")]
    pub api_key: Option<NonEmptyString>,
    pub system_prompt: String,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Maximum wait for the first token, and between subsequent tokens.
    #[serde(with = "humantime_serde")]
    pub token_timeout: Duration,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SttConfig {
    /// NeMo/Parakeet or Zipformer transducer models.
    SherpaTransducer {
        encoder: PathBuf,
        decoder: PathBuf,
        joiner: PathBuf,
        tokens: PathBuf,
        /// e.g. `nemo_transducer`; empty lets sherpa-onnx infer it from the model metadata.
        #[serde(default, deserialize_with = "empty_as_none")]
        model_type: Option<NonEmptyString>,
        num_threads: Threads,
    },
    SherpaWhisper {
        encoder: PathBuf,
        decoder: PathBuf,
        tokens: PathBuf,
        #[serde(default, deserialize_with = "empty_as_none")]
        language: Option<NonEmptyString>,
        num_threads: Threads,
    },
    OpenaiCompatible(RemoteSpeech),
    #[cfg(feature = "python")]
    Python(PythonBackend),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case", deny_unknown_fields)]
pub enum TtsConfig {
    SherpaKokoro {
        model: PathBuf,
        voices: PathBuf,
        tokens: PathBuf,
        phonemizer: Phonemizer,
        speaker_id: u16,
        speed: Speed,
        num_threads: Threads,
        /// Voice names in speaker-id order; requests may name a voice or give its id.
        #[serde(default)]
        voice_names: Vec<String>,
    },
    /// VITS models, including Piper voices.
    SherpaVits {
        model: PathBuf,
        tokens: PathBuf,
        phonemizer: Phonemizer,
        speaker_id: u16,
        speed: Speed,
        num_threads: Threads,
        #[serde(default)]
        voice_names: Vec<String>,
    },
    OpenaiCompatible(RemoteTts),
    #[cfg(feature = "python")]
    Python(PythonBackend),
}

/// How text becomes phonemes before reaching a sherpa TTS model.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Phonemizer {
    /// espeak-ng (handles any word, number or abbreviation).
    Espeak { lang: NonEmptyString },
    /// A word → phoneme lexicon file; out-of-vocabulary words are skipped by sherpa-onnx.
    Lexicon { path: PathBuf, lang: NonEmptyString },
}

#[cfg(feature = "python")]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PythonBackend {
    /// Importable module name, e.g. `tincan_example.backends`.
    pub module: NonEmptyString,
    /// Class within the module; instantiated once per worker with `options` as kwargs.
    pub class: NonEmptyString,
    /// Extra entries prepended to `sys.path`.
    #[serde(default)]
    pub python_path: Vec<PathBuf>,
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VadConfig {
    pub model: PathBuf,
    pub threshold: Probability,
    /// Trailing silence that ends an utterance.
    #[serde(with = "humantime_serde")]
    pub min_silence: Duration,
    /// Shorter blips are not treated as speech.
    #[serde(with = "humantime_serde")]
    pub min_speech: Duration,
    /// Longer speech is cut into several utterances.
    #[serde(with = "humantime_serde")]
    pub max_speech: Duration,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationConfig {
    /// Spoken after the wake word; empty disables it.
    #[serde(default, deserialize_with = "empty_as_none")]
    pub greeting: Option<NonEmptyString>,
    /// Spoken when the LLM cannot be reached or fails.
    pub llm_error_line: NonEmptyString,
    /// Spoken when the LLM returns nothing speakable.
    pub no_answer_line: NonEmptyString,
    /// Close the session after this long without speech while listening.
    #[serde(with = "humantime_serde")]
    pub idle_timeout: Duration,
    /// Exchanges (user + assistant) kept per device.
    pub history_turns: usize,
    /// History is forgotten after this long without a conversation.
    #[serde(with = "humantime_serde")]
    pub history_ttl: Duration,
    /// Uplink audio is ignored for this long after speaking ends (echo tail).
    #[serde(with = "humantime_serde")]
    pub post_tts_guard: Duration,
    /// Let user speech interrupt a response (needs good device-side echo cancellation).
    pub barge_in: bool,
    /// Transcripts that are dropped as noise (compared case-insensitively, without punctuation).
    #[serde(default)]
    pub ignore_transcripts: Vec<String>,
}

/// A string that is guaranteed non-empty after trimming.
#[derive(Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct NonEmptyString(String);

impl NonEmptyString {
    pub fn new(s: impl Into<String>) -> Option<Self> {
        let s = s.into();
        if s.trim().is_empty() { None } else { Some(Self(s)) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for NonEmptyString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for NonEmptyString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for NonEmptyString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::new(s).ok_or_else(|| serde::de::Error::custom("must not be empty"))
    }
}

/// Deserializes `""` (as produced by `KEY=` in an env file) as `None`.
fn empty_as_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Option::<serde_json::Value>::deserialize(d)?;
    match value {
        None => Ok(None),
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(v) => T::deserialize(v).map(Some).map_err(serde::de::Error::custom),
    }
}

macro_rules! bounded_f32 {
    ($name:ident, $min:expr, $max:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $name(f32);

        impl $name {
            pub fn get(self) -> f32 {
                self.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = f32::deserialize(d)?;
                if ($min..=$max).contains(&v) {
                    Ok(Self(v))
                } else {
                    Err(serde::de::Error::custom(format!(
                        "{v} is outside {}..={}",
                        $min, $max
                    )))
                }
            }
        }
    };
}

bounded_f32!(Probability, 0.0, 1.0);
bounded_f32!(Speed, 0.25, 4.0);

impl Speed {
    pub fn new(v: f32) -> Option<Self> {
        (0.25..=4.0).contains(&v).then_some(Self(v))
    }
}

/// Inference thread count, 1..=64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Threads(u8);

impl Threads {
    pub fn get(self) -> i32 {
        i32::from(self.0)
    }
}

impl<'de> Deserialize<'de> for Threads {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = u8::deserialize(d)?;
        if (1..=64).contains(&v) {
            Ok(Self(v))
        } else {
            Err(serde::de::Error::custom(format!("{v} threads is outside 1..=64")))
        }
    }
}

/// Engine worker count, 1..=16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workers(u8);

impl Workers {
    pub fn get(self) -> usize {
        usize::from(self.0)
    }
}

impl<'de> Deserialize<'de> for Workers {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = u8::deserialize(d)?;
        if (1..=16).contains(&v) {
            Ok(Self(v))
        } else {
            Err(serde::de::Error::custom(format!("{v} workers is outside 1..=16")))
        }
    }
}

/// Configuration sources, layered: built-in defaults, optional TOML file, `TINCAN_*` env vars
/// (`__` nests, e.g. `TINCAN_TTS__SPEAKER_ID`), then the generic `LLM_*` variables.
pub fn figment(file: Option<&Path>) -> Figment {
    let mut user = Figment::new();
    if let Some(path) = file {
        user = user.merge(Toml::file_exact(path));
    }
    let user = user.merge(Env::prefixed("TINCAN_").split("__")).merge(
        Env::raw()
            .only(&["LLM_BASE_URL", "LLM_MODEL", "LLM_API_KEY"])
            .map(|k| format!("llm.{}", &k.as_str()[4..]).into()),
    );
    defaults_under(&user).merge(user)
}

/// Only the built-in defaults, without files or environment.
pub fn defaults() -> Figment {
    defaults_under(&Figment::new())
}

/// The built-in defaults to layer beneath `user`. Merging is per key, so a user choosing a
/// different backend (or phonemizer) would inherit the default variant's fields and fail
/// validation; such default sections are left out so the user's section replaces them.
fn defaults_under(user: &Figment) -> Figment {
    let mut dict: Dict = Figment::from(Toml::string(DEFAULTS)).extract().expect("built-in defaults are valid");
    for section in ["stt", "tts"] {
        let chosen = user.find_value(&format!("{section}.backend")).ok();
        let default = dict.get(section).and_then(|s| s.find_ref("backend")).cloned();
        if chosen.is_some_and(|c| Some(c) != default) {
            dict.remove(section);
        }
    }
    if user.find_value("tts.phonemizer").is_ok()
        && let Some(Value::Dict(_, tts)) = dict.get_mut("tts")
    {
        tts.remove("phonemizer");
    }
    Figment::from(Serialized::defaults(dict))
}

impl Config {
    pub fn load(file: Option<&Path>) -> anyhow::Result<Self> {
        Ok(figment(file).extract()?)
    }
}

/// Extract one section (used by subcommands that don't need the LLM settings).
pub fn load_section<T: serde::de::DeserializeOwned>(
    file: Option<&Path>,
    key: &str,
) -> anyhow::Result<T> {
    Ok(figment(file).extract_inner(key)?)
}

/// Resolve a configured model path against `models_dir` unless it is absolute.
pub fn resolve(models_dir: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() { p.to_path_buf() } else { models_dir.join(p) }
}

/// Lets tests and tools override a single value on top of the normal sources.
pub fn with_override<T: Serialize>(f: Figment, key: &str, value: T) -> Figment {
    f.merge(Serialized::default(key, value))
}

#[cfg(test)]
#[allow(clippy::result_large_err)] // figment::Jail closures return figment::Error
mod tests {
    use super::*;

    fn with_llm(f: Figment) -> Figment {
        let f = with_override(f, "llm.base_url", "http://localhost:9/v1");
        with_override(f, "llm.model", "some-model")
    }

    #[test]
    fn generic_llm_env_vars_fill_the_llm_section() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("LLM_BASE_URL", "http://localhost:9/v1");
            jail.set_env("LLM_MODEL", "m");
            jail.set_env("LLM_API_KEY", "");
            jail.set_env("TINCAN_TTS__SPEAKER_ID", "7");
            let cfg: Config = figment(None).extract()?;
            assert_eq!(cfg.llm.model.as_str(), "m");
            assert!(cfg.llm.api_key.is_none());
            assert!(matches!(cfg.tts, TtsConfig::SherpaKokoro { speaker_id: 7, .. }));
            Ok(())
        });
    }

    #[test]
    fn a_config_file_can_switch_backends_and_phonemizer() {
        figment::Jail::expect_with(|jail| {
            jail.create_file(
                "c.toml",
                r#"
                [llm]
                base_url = "http://localhost:9/v1"
                model = "m"
                [stt]
                backend = "sherpa-whisper"
                encoder = "w/enc.onnx"
                decoder = "w/dec.onnx"
                tokens = "w/tokens.txt"
                num_threads = 2
                [tts]
                phonemizer = { lexicon = { path = "lex.txt", lang = "en-us" } }
                speaker_id = 1
                "#,
            )?;
            let cfg: Config = figment(Some(Path::new("c.toml"))).extract()?;
            assert!(matches!(cfg.stt, SttConfig::SherpaWhisper { language: None, .. }));
            // Same backend: the file's keys merge into the default Kokoro section.
            let TtsConfig::SherpaKokoro { phonemizer, speaker_id, .. } = cfg.tts else { panic!() };
            assert!(matches!(phonemizer, Phonemizer::Lexicon { .. }));
            assert_eq!(speaker_id, 1);
            Ok(())
        });
    }

    #[test]
    fn remote_speech_backends_parse_and_require_url_and_model() {
        figment::Jail::expect_with(|jail| {
            jail.create_file(
                "c.toml",
                r#"
                [llm]
                base_url = "http://localhost:9/v1"
                model = "m"
                [stt]
                backend = "openai-compatible"
                base_url = "http://localhost:9/v1"
                model = "stt-model"
                [tts]
                backend = "openai-compatible"
                base_url = "http://localhost:9/v1"
                model = "tts-model"
                voice = "v"
                api_key = ""
                "#,
            )?;
            let cfg: Config = figment(Some(Path::new("c.toml"))).extract()?;
            assert!(matches!(cfg.stt, SttConfig::OpenaiCompatible(RemoteSpeech { ref model, .. }) if model.as_str() == "stt-model"));
            let TtsConfig::OpenaiCompatible(tts) = cfg.tts else { panic!() };
            assert!(tts.api_key.is_none());
            assert_eq!(tts.timeout, Duration::from_secs(60));

            jail.create_file(
                "missing.toml",
                r#"
                [llm]
                base_url = "http://localhost:9/v1"
                model = "m"
                [tts]
                backend = "openai-compatible"
                base_url = "http://localhost:9/v1"
                voice = "v"
                "#,
            )?;
            let err = figment(Some(Path::new("missing.toml"))).extract::<Config>().unwrap_err().to_string();
            assert!(err.contains("model"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn defaults_parse_once_llm_is_supplied() {
        let cfg: Config = with_llm(defaults()).extract().unwrap();
        assert!(matches!(cfg.stt, SttConfig::SherpaTransducer { .. }));
        assert!(matches!(cfg.tts, TtsConfig::SherpaKokoro { .. }));
        assert!(cfg.llm.api_key.is_none());
    }

    #[test]
    fn llm_model_is_required() {
        let f = with_override(defaults(), "llm.base_url", "http://localhost:9/v1");
        let err = f.extract::<Config>().unwrap_err().to_string();
        assert!(err.contains("model"), "{err}");
    }

    #[test]
    fn empty_llm_model_is_rejected() {
        let f = with_override(with_llm(defaults()), "llm.model", "  ");
        assert!(f.extract::<Config>().is_err());
    }

    #[test]
    fn empty_api_key_means_none() {
        let f = with_override(with_llm(defaults()), "llm.api_key", "");
        assert!(f.extract::<Config>().unwrap().llm.api_key.is_none());
    }

    #[test]
    fn unknown_backend_is_rejected() {
        let f = with_override(with_llm(defaults()), "stt.backend", "carrier-pigeon");
        assert!(f.extract::<Config>().is_err());
    }

    #[test]
    fn fields_of_another_variant_are_rejected() {
        let f = with_override(with_llm(defaults()), "stt.language", "en");
        assert!(f.extract::<Config>().is_err());
    }

    #[cfg(not(feature = "python"))]
    #[test]
    fn python_backend_needs_the_feature() {
        let f = with_override(with_llm(defaults()), "tts.backend", "python");
        let err = f.extract::<Config>().unwrap_err().to_string();
        assert!(err.contains("python"), "{err}");
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        let f = with_override(with_llm(defaults()), "tts.speed", 9.0);
        assert!(f.extract::<Config>().is_err());
        let f = with_override(with_llm(defaults()), "vad.threshold", 1.5);
        assert!(f.extract::<Config>().is_err());
    }
}
