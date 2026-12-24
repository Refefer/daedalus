//! Settings as the device's web page sees them: secrets masked on the way out and kept when the
//! mask comes back, and a schema the page renders its form from.
//!
//! The schema is a hand-written table next to the types it describes; a test checks that it
//! covers exactly the fields `Settings` serialises, so adding a field without describing it
//! fails the build's tests.

use serde_json::{Value, json};

use crate::settings::{
    McpAuth,
    AlarmMinutes, ContextWindow, Corrections, EndPause, FollowUps, ListenSecs, NotesInterval, RecordingHours, SleepAfter, Settings, TurnPages, TIME_ZONES, TimeoutSecs, ToolRounds, WifiNetworks,
};

/// What a set secret looks like on the page; posting it back keeps the stored value.
pub const MASK: &str = "****";

/// The settings with every secret replaced by [`MASK`] (or left empty/null when unset).
pub fn redacted(settings: &Settings) -> Value {
    let mut value: Value = serde_json::from_str(&settings.to_json()).expect("settings serialise to JSON");
    let mask = |v: &mut Value| {
        if v.as_str().is_some_and(|s| !s.is_empty()) {
            *v = MASK.into();
        }
    };
    for provider in value.get_mut("providers").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(key) = provider.get_mut("api_key") {
            mask(key);
        }
        // Header values often carry a gateway's key.
        for header in provider.get_mut("headers").and_then(Value::as_object_mut).into_iter().flat_map(|h| h.values_mut()) {
            mask(header);
        }
    }
    for (list, key) in [("wifi", "password"), ("mcp", "token"), ("mcp", "oauth_client_secret")] {
        for item in value.get_mut(list).and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(secret) = item.get_mut(key) {
                mask(secret);
            }
        }
    }
    value
}

/// Restores secrets in a posted settings document: [`MASK`] keeps the stored value (Wi-Fi
/// passwords matched by SSID, MCP tokens by server name), an empty key or token clears it, and
/// anything else is the new value. Runs before validation, so the mask never meets it.
pub fn merge_secrets(posted: &mut Value, current: &Settings) -> Result<(), String> {
    if !posted.is_object() {
        return Err("settings must be a JSON object".into());
    }
    // Providers' keys and header values by provider name; a renamed one needs them again.
    if let Some(providers) = posted.get_mut("providers").and_then(Value::as_array_mut) {
        for (i, provider) in providers.iter_mut().enumerate() {
            let name = provider["name"].as_str().unwrap_or_default().to_owned();
            let saved = current.providers.iter().find(|p| p.name.as_str() == name);
            if let Some(api_key) = provider.get_mut("api_key") {
                if api_key.as_str() == Some(MASK) {
                    let Some(key) = saved.and_then(|p| p.api_key.as_ref()) else {
                        return Err(format!("providers[{i}].api_key: enter it again for {name:?}"));
                    };
                    *api_key = key.as_str().into();
                } else if api_key.as_str() == Some("") {
                    *api_key = Value::Null;
                }
            }
            if let Some(headers) = provider.get_mut("headers").and_then(Value::as_object_mut) {
                for (header, value) in headers.iter_mut() {
                    if value.as_str() == Some(MASK) {
                        let Some(kept) = saved.and_then(|p| p.headers.get(header)) else {
                            return Err(format!("providers[{i}].headers.{header}: enter its value again"));
                        };
                        *value = kept.into();
                    }
                }
            }
        }
    }
    if let Some(wifi) = posted.get_mut("wifi").and_then(Value::as_array_mut) {
        for (i, network) in wifi.iter_mut().enumerate() {
            if network["password"].as_str() != Some(MASK) {
                continue;
            }
            let ssid = network["ssid"].as_str().unwrap_or_default();
            let saved = current.wifi.iter().find(|n| n.ssid.as_str() == ssid);
            let Some(saved) = saved else {
                return Err(format!("wifi[{i}].password: enter the password for {ssid:?}"));
            };
            network["password"] = saved.password.as_str().into(); // an object: it has "password"
        }
    }
    if let Some(servers) = posted.get_mut("mcp").and_then(Value::as_array_mut) {
        for (i, server) in servers.iter_mut().enumerate() {
            let name = server["name"].as_str().unwrap_or_default().to_owned();
            let saved = current.mcp.iter().find(|s| s.name.as_str() == name);
            for key in ["token", "oauth_client_secret"] {
                let Some(secret) = server.get_mut(key) else { continue };
                if secret.as_str() == Some("") {
                    *secret = Value::Null;
                } else if secret.as_str() == Some(MASK) {
                    let kept = saved.and_then(|s| match (&s.auth, key) {
                        (McpAuth::Bearer(token), "token") => Some(token),
                        (McpAuth::OAuth(client), "oauth_client_secret") => client.client_secret.as_ref(),
                        _ => None,
                    });
                    let Some(kept) = kept else {
                        return Err(format!("mcp[{i}].{key}: enter it again for {name:?}"));
                    };
                    *secret = kept.as_str().into();
                }
            }
        }
    }
    Ok(())
}

/// One setting (or group of settings) in the schema.
#[derive(Debug)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    /// May be left empty (stored as null; the server's or device's default applies).
    pub optional: bool,
    pub help: &'static str,
}

#[derive(Debug)]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64, unit: &'static str },
    Number { min: f64, max: f64, step: f64 },
    /// One of these (value, label) pairs.
    Choice(&'static [(&'static str, &'static str)]),
    /// Free text; `suggestions` are (label, value) pairs offered alongside.
    Text { max: usize, multiline: bool, suggestions: &'static [(&'static str, &'static str)] },
    /// Shown masked; see [`MASK`].
    Secret,
    Strings { max_items: usize },
    /// A JSON object, edited as text.
    Json,
    Object(&'static [Field]),
    /// A nested object whose fields show in the surrounding group, without a box of their own.
    Inline(&'static [Field]),
    /// Fields of the same object shown together under a heading (no key of its own).
    Group(&'static [Field]),
    /// The name of an entry in the top-level list `list` (picked from the names there).
    Ref { list: &'static str },
    /// Shown, not edited (the device sets it); posted back as it came.
    ReadOnly,
    List { max_items: usize, fields: &'static [Field] },
}

const fn field(key: &'static str, label: &'static str, kind: Kind) -> Field {
    Field { key, label, kind, optional: false, help: "" }
}

const fn optional(key: &'static str, label: &'static str, kind: Kind, help: &'static str) -> Field {
    Field { key, label, kind, optional: true, help }
}

const fn helped(key: &'static str, label: &'static str, kind: Kind, help: &'static str) -> Field {
    Field { key, label, kind, optional: false, help }
}

const fn group(label: &'static str, fields: &'static [Field]) -> Field {
    Field { key: "", label, kind: Kind::Group(fields), optional: false, help: "" }
}

const fn text(max: usize) -> Kind {
    Kind::Text { max, multiline: false, suggestions: &[] }
}

const fn int(min: i64, max: i64, unit: &'static str) -> Kind {
    Kind::Int { min, max, unit }
}

const fn reference(key: &'static str, label: &'static str, list: &'static str, help: &'static str) -> Field {
    Field { key, label, kind: Kind::Ref { list }, optional: false, help }
}

const fn optional_reference(key: &'static str, label: &'static str, list: &'static str, help: &'static str) -> Field {
    Field { key, label, kind: Kind::Ref { list }, optional: true, help }
}

const NAME_HELP: &str = "What the assistant's settings call it: a-z, 0-9, _ and -";

/// Every setting, section by section, in the order the page shows them.
pub const SCHEMA: &[Field] = &[
    field(
        "assistant",
        "Assistant",
        Kind::Object(&[
            group(
                "Models",
                &[
                    optional_reference("chat", "Chat", "language_models", "The language model that answers and uses tools"),
                    optional_reference(
                        "checks",
                        "Quick checks",
                        "language_models",
                        "Yes/no checks (was that meant for me? is this page trying to instruct me?) and structured answers. Not set: the chat model",
                    ),
                    optional_reference("speech_to_text", "Speech to text", "speech_to_text_models", ""),
                    optional_reference("text_to_speech", "Text to speech", "text_to_speech_models", ""),
                ],
            ),
            group(
                "Conversation",
                &[
                    optional(
                        "system_prompt",
                        "System prompt",
                        Kind::Text { max: 4096, multiline: true, suggestions: &[] },
                        "Empty: the built-in prompt",
                    ),
                    helped(
                        "max_tool_rounds",
                        "Tool rounds per turn",
                        int(ToolRounds::MIN as i64, ToolRounds::MAX as i64, ""),
                        "0 turns tools off",
                    ),
                    helped(
                        "listen_for",
                        "Stop listening after",
                        int(ListenSecs::MIN as i64, ListenSecs::MAX as i64, "s"),
                        "Seconds without speech before the device stops listening and says so on screen (when it listens after an answer)",
                    ),
                    helped(
                        "end_pause_ms",
                        "Pause that ends your turn",
                        int(EndPause::MIN as i64, EndPause::MAX as i64, "ms"),
                        "How long you can pause mid-sentence before the device takes what you said and answers. Longer leaves time to think; shorter answers sooner",
                    ),
                    helped(
                        "wake_word",
                        "Wake word",
                        Kind::Choice(&[("on", "Say \"Computer\""), ("off", "Button only")]),
                        "Off: hold (or tap) the microphone on the screen to ask something",
                    ),
                    helped(
                        "after_answer",
                        "After an answer",
                        Kind::Choice(&[
                            ("listen", "Keeps listening"),
                            ("question", "Listens only if it asked you something"),
                            ("wait", "Waits for the wake word or button"),
                        ]),
                        "Listening lasts for the seconds above, no wake word needed",
                    ),
                    helped("say_idle", "Say when it stops listening", Kind::Bool, "Also say it out loud"),
                    helped(
                        "auto_place_cards",
                        "Place cards automatically",
                        Kind::Bool,
                        "On: the assistant gives only each card's size, and the device puts the cards in order in the first free slots. Off: the assistant places each card itself",
                    ),
                    optional(
                        "follow_ups",
                        "Follow-ups without the wake word",
                        int(FollowUps::MIN as i64, FollowUps::MAX as i64, ""),
                        "Empty: no limit (it stops after the listening time, on goodbye, or when speech wasn't meant for it). A number: questions answered in a row before the wake word is needed again (0: every time)",
                    ),
                ],
            ),
        ]),
    ),
    helped(
        "providers",
        "Providers",
        Kind::List {
            max_items: 8,
            fields: &[
                helped("name", "Name", text(32), NAME_HELP),
                helped("base_url", "Server", text(256), "OpenAI-compatible base URL, including /v1"),
                optional("api_key", "API key", Kind::Secret, "Sent as a bearer token; leave empty for none"),
                optional(
                    "headers",
                    "Extra headers",
                    Kind::Json,
                    "Sent with every request to this server, e.g. {\"X-Api-Key\": \"…\"}. One named here replaces the device's own (Authorization replaces the API key). Values show as **** once saved",
                ),
                field("timeout_s", "Timeout", int(TimeoutSecs::MIN as i64, TimeoutSecs::MAX as i64, "s")),
                helped(
                    "accept_self_signed",
                    "Accept a self-signed certificate",
                    Kind::Bool,
                    "For an https:// server on your own network whose certificate no public authority signed. The device trusts the certificate it sees when you save, and refuses a different one until you accept it",
                ),
                optional(
                    "certificate",
                    "Trusted certificate",
                    Kind::ReadOnly,
                    "Set by the device. When the server's certificate changes, Settings shows it to accept",
                ),
            ],
        },
        "The servers models run on",
    ),
    helped(
        "language_models",
        "Language models",
        Kind::List {
            max_items: 8,
            fields: &[
                helped("name", "Name", text(32), NAME_HELP),
                reference("provider", "Provider", "providers", ""),
                optional("model", "Model", text(128), "The id to ask the server for. Empty: its default"),
                optional("temperature", "Temperature", Kind::Number { min: 0.0, max: 2.0, step: 0.01 }, ""),
                optional("top_p", "Top-p", Kind::Number { min: 0.0, max: 1.0, step: 0.01 }, ""),
                optional("max_tokens", "Max tokens", int(1, u32::MAX as i64, ""), ""),
                optional(
                    "context_window",
                    "Context window",
                    int(ContextWindow::MIN as i64, u32::MAX as i64, "tokens"),
                    "How many tokens the model takes in one request, its answer included. Long meeting transcripts are noted in parts to fit it. Empty: no limit, so a transcript always goes whole",
                ),
                helped("stop", "Stop sequences", Kind::Strings { max_items: 4 }, ""),
                optional(
                    "chat_template_kwargs",
                    "Chat template arguments",
                    Kind::Json,
                    "Sent as chat_template_kwargs, for servers whose chat templates take arguments",
                ),
                optional(
                    "extra_params",
                    "Extra request fields",
                    Kind::Json,
                    "Merged into every request last: whatever this model takes that isn't above, e.g. {\"top_k\": 20} or {\"reasoning_effort\": \"low\"}. Objects merge into the device's own",
                ),
                optional(
                    "price_in",
                    "Price per million input tokens",
                    Kind::Number { min: 0.0, max: 10000.0, step: 0.001 },
                    "What the provider charges, for the cost shown on the Status tab. Empty: no cost is shown",
                ),
                optional("price_out", "Price per million output tokens", Kind::Number { min: 0.0, max: 10000.0, step: 0.001 }, ""),
            ],
        },
        "A model on a provider with its own settings. The same server model can be listed twice, e.g. a quick one for the checks with its thinking turned off",
    ),
    field(
        "speech_to_text_models",
        "Speech-to-text models",
        Kind::List {
            max_items: 4,
            fields: &[
                helped("name", "Name", text(32), NAME_HELP),
                reference("provider", "Provider", "providers", ""),
                optional("model", "Model", text(128), "Empty: the server's default"),
            ],
        },
    ),
    field(
        "text_to_speech_models",
        "Text-to-speech models",
        Kind::List {
            max_items: 4,
            fields: &[
                helped("name", "Name", text(32), NAME_HELP),
                reference("provider", "Provider", "providers", ""),
                optional("model", "Model", text(128), "Empty: the server's default"),
                optional("voice", "Voice", text(128), "Empty: the server's default"),
                optional("extra_params", "Extra request fields", Kind::Json, "Merged into each speech request last"),
            ],
        },
    ),
    field(
        "display",
        "Display",
        Kind::Object(&[
            field("brightness", "Brightness", int(0, 100, "%")),
            field("theme", "Theme", Kind::Choice(&[("dark", "Dark"), ("light", "Light")])),
            helped(
                "sleep_after",
                "At night, dim after",
                int(0, SleepAfter::MAX_MINUTES as i64, "min"),
                "Idle minutes at night before the screen dims or turns off (0: never). During the day it stays bright",
            ),
            helped(
                "turn_pages",
                "Turn the home screen's pages every",
                int(0, TurnPages::MAX_SECONDS as i64, "s"),
                "With several pages (live programs), the next one shows after this many seconds while nobody is using the device (0: off; else at least 5)",
            ),
            helped(
                "custom_colors",
                "Let the assistant use any colour",
                Kind::Bool,
                "Off: widgets use the theme's colours (accent, good, warn, danger, info, neutral), which read well in both themes",
            ),
            helped(
                "night",
                "Night mode",
                Kind::Object(&[
                    field("enabled", "Night mode", Kind::Bool),
                    helped("from", "From", text(5), "24-hour, e.g. 22:00"),
                    helped("to", "Until", text(5), "e.g. 07:00"),
                    field("screen", "Idle screen", Kind::Choice(&[("dim", "Dims"), ("off", "Turns off")])),
                ]),
                "Only during these hours does an idle screen dim or turn off; a touch wakes it, and it comes back when they end. Live programs pause too",
            ),
        ]),
    ),
    field(
        "audio",
        "Audio",
        Kind::Object(&[
            field("volume", "Volume", int(0, 100, "%")),
            helped(
                "alarm_minutes",
                "Timer alarm rings for",
                int(AlarmMinutes::MIN as i64, AlarmMinutes::MAX as i64, "min"),
                "How long a finished timer keeps sounding, every few seconds, until you tap Dismiss",
            ),
        ]),
    ),
    field(
        "time",
        "Time",
        Kind::Object(&[
            helped(
                "tz",
                "Time zone",
                Kind::Text { max: 64, multiline: false, suggestions: TIME_ZONES },
                "A POSIX TZ string",
            ),
            helped("ntp_server", "Time server", text(253), "Used alongside the one your router announces"),
            field("clock_24h", "24-hour clock", Kind::Bool),
        ]),
    ),
    field(
        "recording",
        "Recording and notes",
        Kind::Object(&[
            helped(
                "wake_word",
                "Wake word while recording",
                Kind::Choice(&[
                    ("answer", "Answer"),
                    ("answer_unnoted", "Answer, leave it out of the notes"),
                    ("ignore", "Ignore"),
                ]),
                "When the wake word is on (Assistant)",
            ),
            field(
                "max_hours",
                "Longest recording",
                int(RecordingHours::MIN as i64, RecordingHours::MAX as i64, "h"),
            ),
            helped(
                "notes_every_s",
                "Longest wait for the notes",
                int(NotesInterval::MIN as i64, NotesInterval::MAX as i64, "s"),
                "The notes update once a few new lines are in (at most every 20 s); a lone new line waits at most this long",
            ),
            helped(
                "corrections",
                "Transcription fixes",
                Kind::List {
                    max_items: Corrections::MAX,
                    fields: &[
                        helped("heard", "Heard as", text(40), "What speech-to-text writes, e.g. Desi"),
                        helped("correct", "Should be", text(40), "e.g. Jessie"),
                    ],
                },
                "Names and words to fix in transcripts and notes (also when you tell the assistant)",
            ),
        ]),
    ),
    field(
        "wifi",
        "Wi-Fi networks",
        Kind::List {
            max_items: WifiNetworks::MAX,
            fields: &[
                field("ssid", "Network name", text(32)),
                helped("password", "Password", Kind::Secret, "Empty for an open network"),
            ],
        },
    ),
    helped(
        "mcp",
        "MCP servers",
        Kind::List {
            max_items: 8,
            fields: &[
                helped("name", "Name", text(32), "a-z, 0-9, _ and -"),
                field("url", "URL", text(256)),
                optional("token", "Token", Kind::Secret, "A fixed bearer token; or leave it empty and use OAuth below"),
                optional("oauth_client_id", "OAuth client ID", text(256), "To sign in on the Tools tab instead of a token"),
                optional("oauth_client_secret", "OAuth client secret", Kind::Secret, ""),
                optional("oauth_scopes", "OAuth scopes", text(1024), "Separated by spaces; empty: what the server asks for"),
                field("enabled", "Enabled", Kind::Bool),
            ],
        },
        "Streamable HTTP endpoints; approve the tools the assistant may use on the Tools tab",
    ),
    helped(
        "fetch",
        "Web pages",
        Kind::Object(&[
            field("enabled", "The assistant can read web pages", Kind::Bool),
            helped("search", "The assistant can search the web", Kind::Bool, "With DuckDuckGo"),
            helped(
                "lan_hosts",
                "LAN hosts",
                Kind::Strings { max_items: 16 },
                "Hosts on your network it may read too, e.g. homeassistant.local",
            ),
            helped("blocked_hosts", "Blocked hosts", Kind::Strings { max_items: 32 }, "Never read, with their subdomains"),
        ]),
        "The device itself, loopback and link-local addresses are never read",
    ),
    field(
        "web",
        "Web page",
        Kind::Object(&[
            helped(
                "enabled",
                "Serve this page",
                Kind::Bool,
                "Turning it off closes this page; turn it back on in Settings on the device",
            ),
            helped(
                "mcp",
                "Let agents read what's kept here (MCP)",
                Kind::Bool,
                "An MCP server at /mcp on this address: notes, transcripts, lists, reminders and saved views, to read only. It has an access code of its own, shown in Settings → Web page on the device",
            ),
        ]),
    ),
    field(
        "debug",
        "Debugging",
        Kind::Object(&[helped(
            "save_chats",
            "Save chats to the memory card",
            Kind::Bool,
            "Every request to the language models and its answer, with what was heard and what tools returned; download them on the Status tab",
        )]),
    ),
];

impl Field {
    fn to_json(&self) -> Value {
        let mut out = json!({ "key": self.key, "label": self.label });
        if self.optional {
            out["optional"] = true.into();
        }
        if !self.help.is_empty() {
            out["help"] = self.help.into();
        }
        let pairs = |pairs: &[(&str, &str)], value_first: bool| -> Value {
            pairs
                .iter()
                .map(|(a, b)| if value_first { json!({"value": a, "label": b}) } else { json!({"label": a, "value": b}) })
                .collect()
        };
        match &self.kind {
            Kind::Bool => out["type"] = "bool".into(),
            Kind::Int { min, max, unit } => {
                out["type"] = "int".into();
                out["min"] = (*min).into();
                out["max"] = (*max).into();
                if !unit.is_empty() {
                    out["unit"] = (*unit).into();
                }
            }
            Kind::Number { min, max, step } => {
                out["type"] = "number".into();
                out["min"] = (*min).into();
                out["max"] = (*max).into();
                out["step"] = (*step).into();
            }
            Kind::Choice(options) => {
                out["type"] = "choice".into();
                out["options"] = pairs(options, true);
            }
            Kind::Text { max, multiline, suggestions } => {
                out["type"] = if *multiline { "textarea" } else { "text" }.into();
                out["max"] = (*max).into();
                if !suggestions.is_empty() {
                    out["suggestions"] = pairs(suggestions, false);
                }
            }
            Kind::Secret => out["type"] = "secret".into(),
            Kind::Strings { max_items } => {
                out["type"] = "strings".into();
                out["max_items"] = (*max_items).into();
            }
            Kind::Json => out["type"] = "json".into(),
            Kind::Object(fields) => {
                out["type"] = "object".into();
                out["fields"] = fields.iter().map(Field::to_json).collect();
            }
            Kind::Inline(fields) => {
                out["type"] = "inline".into();
                out["fields"] = fields.iter().map(Field::to_json).collect();
            }
            Kind::Group(fields) => {
                out["type"] = "group".into();
                out["fields"] = fields.iter().map(Field::to_json).collect();
            }
            Kind::ReadOnly => out["type"] = "readonly".into(),
            Kind::Ref { list } => {
                out["type"] = "ref".into();
                out["source"] = (*list).into();
            }
            Kind::List { max_items, fields } => {
                out["type"] = "list".into();
                out["max_items"] = (*max_items).into();
                out["fields"] = fields.iter().map(Field::to_json).collect();
            }
        }
        out
    }
}

/// The schema as JSON for the page: `{ "mask": "****", "sections": [field, ...] }`.
pub fn schema() -> Value {
    json!({ "mask": MASK, "sections": SCHEMA.iter().map(Field::to_json).collect::<Vec<_>>() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{McpServer, Secret, WifiNetwork};

    fn sample() -> Settings {
        let mut s = Settings::default();
        s.wifi.add(WifiNetwork { ssid: "home".try_into().unwrap(), password: "correct horse".try_into().unwrap() });
        s.wifi.add(WifiNetwork { ssid: "cafe".try_into().unwrap(), password: "".try_into().unwrap() });
        s.providers = serde_json::from_value(json!([
            { "name": "lan", "base_url": "http://192.168.1.2:8090/v1", "api_key": "sk-123", "headers": { "X-Gateway-Key": "gw-secret" } },
            { "name": "hosted", "base_url": "https://speech.example.com/v1", "api_key": "sk-tts", "headers": { "X-Org": "org-secret" } },
        ]))
        .unwrap();
        s.language_models = serde_json::from_value(json!([{ "name": "chat", "provider": "lan", "model": "m", "temperature": 0.7 }])).unwrap();
        s.speech_to_text_models = serde_json::from_value(json!([{ "name": "stt", "provider": "lan" }])).unwrap();
        s.text_to_speech_models = serde_json::from_value(json!([{ "name": "tts", "provider": "hosted", "voice": "alloy" }])).unwrap();
        s.assistant.chat = Some("chat".try_into().unwrap());
        s.assistant.speech_to_text = Some("stt".try_into().unwrap());
        s.assistant.text_to_speech = Some("tts".try_into().unwrap());
        s.mcp = vec![McpServer {
            name: "home".try_into().unwrap(),
            url: "http://h:1".try_into().unwrap(),
            auth: crate::settings::McpAuth::Bearer("tok".try_into().unwrap()),
            enabled: true,
        }]
        .try_into()
        .unwrap();
        s.recording.corrections = vec![crate::settings::Correction {
            heard: "Desi".try_into().unwrap(),
            correct: "Jessie".try_into().unwrap(),
        }]
        .try_into()
        .unwrap();
        s
    }

    #[test]
    fn redaction_hides_secrets_and_keeps_shape() {
        let v = redacted(&sample());
        let text = v.to_string();
        assert!(!text.contains("correct horse") && !text.contains("sk-123") && !text.contains("\"tok\""));
        assert!(!text.contains("gw-secret") && !text.contains("sk-tts") && !text.contains("org-secret"));
        assert_eq!((&v["providers"][0]["api_key"], &v["providers"][1]["api_key"]), (&json!(MASK), &json!(MASK)));
        assert_eq!(v["providers"][0]["headers"]["X-Gateway-Key"], MASK);
        assert_eq!(v["wifi"][1]["password"], MASK);
        assert_eq!(v["wifi"][0]["password"], "", "open network stays empty");
        assert_eq!(v["mcp"][0]["token"], MASK);
        // Round trip: posting the redacted document back changes nothing.
        let mut posted = v.clone();
        merge_secrets(&mut posted, &sample()).unwrap();
        let back = Settings::from_json_strict(posted.to_string().as_bytes()).unwrap();
        assert_eq!(back, sample());
    }

    #[test]
    fn merge_replaces_clears_and_requires_new_passwords() {
        let current = sample();
        let mut v = redacted(&current);
        v["providers"][0]["api_key"] = "".into();
        v["mcp"][0]["token"] = "new-token".into();
        v["wifi"][1]["password"] = "a new password".into();
        merge_secrets(&mut v, &current).unwrap();
        let s = Settings::from_json_strict(v.to_string().as_bytes()).unwrap();
        assert_eq!(s.providers.iter().next().unwrap().api_key, None);
        assert!(matches!(&s.mcp.iter().next().unwrap().auth, McpAuth::Bearer(t) if t.as_str() == "new-token"));
        assert_eq!(s.wifi.iter().nth(1).unwrap().password.as_str(), "a new password");

        // A masked token for a server that has none (it used OAuth) must be typed in.
        let mut v = redacted(&current);
        v["mcp"][0]["name"] = "renamed".into();
        assert_eq!(merge_secrets(&mut v, &current).unwrap_err(), "mcp[0].token: enter it again for \"renamed\"");

        // A provider's key and header values are kept by its name; a renamed one needs them again.
        let mut v = redacted(&current);
        v["providers"][0]["headers"]["X-Tenant"] = "home".into();
        merge_secrets(&mut v, &current).unwrap();
        let s = Settings::from_json_strict(v.to_string().as_bytes()).unwrap();
        let lan = s.providers.iter().next().unwrap();
        assert_eq!((lan.headers.get("x-gateway-key"), lan.headers.get("X-Tenant")), (Some("gw-secret"), Some("home")));
        assert_eq!(lan.api_key.as_ref().map(Secret::as_str), Some("sk-123"));
        let mut v = redacted(&current);
        v["providers"][0]["headers"] = json!({ "X-Other": MASK });
        assert_eq!(merge_secrets(&mut v, &current).unwrap_err(), "providers[0].headers.X-Other: enter its value again");
        let mut v = redacted(&current);
        v["providers"][1]["name"] = "elsewhere".into();
        v["text_to_speech_models"][0]["provider"] = "elsewhere".into();
        assert_eq!(merge_secrets(&mut v, &current).unwrap_err(), "providers[1].api_key: enter it again for \"elsewhere\"");

        let mut v = redacted(&current);
        v["wifi"][1]["ssid"] = "elsewhere".into();
        assert_eq!(merge_secrets(&mut v, &current).unwrap_err(), "wifi[1].password: enter the password for \"elsewhere\"");
    }

    #[test]
    fn strict_parse_names_the_path() {
        let err = Settings::from_json_strict(br#"{"providers":[{"name":"x","base_url":"ftp://x"}]}"#).unwrap_err();
        assert!(err.starts_with("providers"), "{err}");
        assert!(err.contains("a URL must start with http:// or https://"), "{err}");
        let err = Settings::from_json_strict(br#"{"display":{"brightness":120}}"#).unwrap_err();
        assert!(err.starts_with("display.brightness: "), "{err}");
        let err = Settings::from_json_strict(br#"{"display":{"colour":1}}"#).unwrap_err();
        assert!(err.starts_with("display.colour: unknown field `colour`"), "{err}");
        assert!(Settings::from_json_strict(br#"{"version":99}"#).is_err());
        assert!(merge_secrets(&mut json!([1]), &Settings::default()).is_err());
        assert_eq!(Settings::from_json_strict(b"{}").unwrap(), Settings::default());
    }

    /// The schema describes exactly the fields `Settings` serialises.
    #[test]
    fn schema_covers_every_setting() {
        /// The fields an object shows: groups are only headings, their fields belong to it.
        fn flat(fields: &'static [Field]) -> Vec<&'static Field> {
            fields.iter().flat_map(|f| match &f.kind { Kind::Group(inner) => flat(inner), _ => vec![f] }).collect()
        }
        fn check(path: &str, value: &Value, fields: &'static [Field]) {
            let object = value.as_object().unwrap_or_else(|| panic!("{path} is not an object"));
            let fields = flat(fields);
            let mut keys: Vec<&str> = object.keys().map(String::as_str).filter(|k| *k != "version").collect();
            let mut described: Vec<&str> = fields.iter().map(|f| f.key).collect();
            keys.sort_unstable();
            described.sort_unstable();
            assert_eq!(keys, described, "fields of {path}");
            for f in fields {
                let child = &object[f.key];
                match &f.kind {
                    Kind::Object(inner) | Kind::Inline(inner) => check(&format!("{path}.{}", f.key), child, inner),
                    Kind::List { fields: inner, .. } => {
                        let items = child.as_array().unwrap();
                        assert!(!items.is_empty(), "sample has no {path}.{}", f.key);
                        for item in items {
                            check(&format!("{path}.{}[]", f.key), item, inner);
                        }
                    }
                    _ => {}
                }
            }
        }
        let value: Value = serde_json::from_str(&sample().to_json()).unwrap();
        check("settings", &value, SCHEMA);
        assert_eq!(schema()["sections"].as_array().unwrap().len(), SCHEMA.len());
    }
}
