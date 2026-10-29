//! A lean local server for xiaozhi voice devices: OTA config endpoint, WebSocket session,
//! VAD + STT, an OpenAI-compatible LLM, and TTS streamed back as paced Opus.

pub mod audio;
pub mod config;
pub mod engine;
pub mod gateway;
mod engine_files;
pub mod history;
pub mod http;
pub mod llm;
pub mod ota;
pub mod outbound;
pub mod protocol;
mod remote;
pub mod session;
pub mod state;
pub mod stt;
pub mod text;
pub mod tts;
pub mod turn;
pub mod vad;

#[cfg(feature = "python")]
pub mod python;
