//! Device ⇄ server JSON messages of the xiaozhi WebSocket protocol (binary protocol v1:
//! Opus frames travel as raw binary WebSocket messages).

use serde::{Deserialize, Serialize};

/// Text messages the device sends. Unknown `type`s parse as `Other` and are ignored.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DeviceMessage {
    Hello(DeviceHello),
    Listen(ListenEvent),
    Abort {
        #[serde(default)]
        reason: Option<String>,
    },
    Mcp {
        payload: serde_json::Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DeviceHello {
    #[serde(default = "default_version")]
    pub version: u8,
    pub transport: String,
    #[serde(default)]
    pub features: serde_json::Map<String, serde_json::Value>,
    pub audio_params: AudioParams,
}

fn default_version() -> u8 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioParams {
    pub format: String,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_duration: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListenMode {
    /// Device stops on its own after each turn (no device-side AEC).
    Auto,
    /// Push-to-talk: audio between `start` and `stop` is one utterance.
    Manual,
    /// Full duplex: the device streams continuously; the server finds turn boundaries.
    Realtime,
}

/// A `listen` message, validated so each state carries only what it needs.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "RawListen")]
pub enum ListenEvent {
    Start(ListenMode),
    Stop,
    /// Wake word detected; `text` is the wake word.
    Detect(String),
}

#[derive(Deserialize)]
struct RawListen {
    state: String,
    mode: Option<ListenMode>,
    text: Option<String>,
}

impl TryFrom<RawListen> for ListenEvent {
    type Error = String;

    fn try_from(raw: RawListen) -> Result<Self, Self::Error> {
        match raw.state.as_str() {
            "start" => Ok(Self::Start(raw.mode.unwrap_or(ListenMode::Auto))),
            "stop" => Ok(Self::Stop),
            "detect" => Ok(Self::Detect(raw.text.unwrap_or_default())),
            other => Err(format!("unknown listen state {other:?}")),
        }
    }
}

/// Messages the server sends; wrapped in [`Envelope`] to add the session id.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ServerMessage {
    Hello {
        transport: &'static str,
        audio_params: AudioParams,
    },
    Stt {
        text: String,
    },
    Llm {
        emotion: Emotion,
        text: String,
    },
    Tts(TtsState),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TtsState {
    Start,
    Stop,
    SentenceStart { text: String },
}

/// Facial expressions the device's emoji set can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Emotion {
    Neutral,
    Happy,
    Laughing,
    Funny,
    Sad,
    Angry,
    Crying,
    Loving,
    Embarrassed,
    Surprised,
    Shocked,
    Thinking,
    Winking,
    Cool,
    Relaxed,
    Delicious,
    Kissy,
    Confident,
    Sleepy,
    Silly,
    Confused,
}

#[derive(Serialize)]
pub struct Envelope<'a> {
    pub session_id: &'a str,
    #[serde(flatten)]
    pub message: &'a ServerMessage,
}

impl ServerMessage {
    pub fn to_json(&self, session_id: &str) -> String {
        serde_json::to_string(&Envelope {
            session_id,
            message: self,
        })
        .expect("server messages always serialize")
    }

    pub fn llm_emotion(emotion: Emotion) -> Self {
        Self::Llm {
            emotion,
            text: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: serde_json::Value) -> DeviceMessage {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn device_hello_from_docs() {
        let msg = parse(json!({
            "type": "hello", "version": 1,
            "features": {"mcp": true, "aec": true},
            "transport": "websocket",
            "audio_params": {"format": "opus", "sample_rate": 16000, "channels": 1, "frame_duration": 60}
        }));
        let DeviceMessage::Hello(h) = msg else { panic!() };
        assert_eq!(h.version, 1);
        assert_eq!(h.audio_params.sample_rate, 16000);
        assert_eq!(h.features.get("mcp"), Some(&json!(true)));
    }

    #[test]
    fn listen_variants() {
        let start = parse(json!({"session_id": "x", "type": "listen", "state": "start", "mode": "realtime"}));
        assert_eq!(start, DeviceMessage::Listen(ListenEvent::Start(ListenMode::Realtime)));
        let stop = parse(json!({"session_id": "x", "type": "listen", "state": "stop"}));
        assert_eq!(stop, DeviceMessage::Listen(ListenEvent::Stop));
        let detect = parse(json!({"type": "listen", "state": "detect", "text": "computer"}));
        assert_eq!(detect, DeviceMessage::Listen(ListenEvent::Detect("computer".into())));
        assert!(serde_json::from_value::<DeviceMessage>(json!({"type": "listen", "state": "dance"})).is_err());
    }

    #[test]
    fn abort_mcp_and_unknown() {
        let abort = parse(json!({"session_id": "x", "type": "abort", "reason": "wake_word_detected"}));
        assert_eq!(abort, DeviceMessage::Abort { reason: Some("wake_word_detected".into()) });
        assert_eq!(parse(json!({"type": "abort"})), DeviceMessage::Abort { reason: None });
        assert!(matches!(parse(json!({"type": "mcp", "payload": {"jsonrpc": "2.0"}})), DeviceMessage::Mcp { .. }));
        assert_eq!(parse(json!({"type": "goodbye", "x": 1})), DeviceMessage::Other);
    }

    #[test]
    fn server_messages_serialize_like_the_docs() {
        let hello = ServerMessage::Hello {
            transport: "websocket",
            audio_params: AudioParams { format: "opus".into(), sample_rate: 24000, channels: 1, frame_duration: 60 },
        };
        let v: serde_json::Value = serde_json::from_str(&hello.to_json("s1")).unwrap();
        assert_eq!(v, json!({"type": "hello", "session_id": "s1", "transport": "websocket",
            "audio_params": {"format": "opus", "sample_rate": 24000, "channels": 1, "frame_duration": 60}}));

        let cases = [
            (ServerMessage::Tts(TtsState::Start), json!({"type": "tts", "state": "start", "session_id": "s1"})),
            (ServerMessage::Tts(TtsState::Stop), json!({"type": "tts", "state": "stop", "session_id": "s1"})),
            (ServerMessage::Tts(TtsState::SentenceStart { text: "Hi.".into() }),
                json!({"type": "tts", "state": "sentence_start", "text": "Hi.", "session_id": "s1"})),
            (ServerMessage::Stt { text: "hello".into() }, json!({"type": "stt", "text": "hello", "session_id": "s1"})),
            (ServerMessage::llm_emotion(Emotion::Thinking),
                json!({"type": "llm", "emotion": "thinking", "text": "", "session_id": "s1"})),
        ];
        for (msg, expected) in cases {
            let v: serde_json::Value = serde_json::from_str(&msg.to_json("s1")).unwrap();
            assert_eq!(v, expected);
        }
    }
}
