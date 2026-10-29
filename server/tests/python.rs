//! The pyo3 bridge, exercised with the reference backends in `python/xzl_example`.
#![cfg(feature = "python")]

use std::path::PathBuf;

use serde_json::json;
use xiaozhi_local_server::config::{SttConfig, TtsConfig};
use xiaozhi_local_server::{stt, tts};

fn python_dir() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python").to_string_lossy().into_owned()
}

fn section<T: serde::de::DeserializeOwned>(key: &str, class: &str, options: serde_json::Value) -> T {
    let backend = json!({
        "backend": "python", "module": "xzl_example.backends", "class": class,
        "python_path": [python_dir()], "options": options,
    });
    figment::Figment::from(figment::providers::Serialized::default(key, backend)).extract_inner(key).unwrap()
}

#[tokio::test]
async fn python_stt_and_tts_run_through_the_engine_host() {
    let stt_cfg: SttConfig = section("stt", "LengthStt", json!({}));
    let host = stt::spawn(&stt_cfg, "/".as_ref(), 2).unwrap();
    let text = host.run(|e| e.transcribe(&vec![0.0; 16_000], 16_000, &Default::default())).await.unwrap().unwrap();
    assert_eq!(text, "heard 1.0 seconds");

    let tts_cfg: TtsConfig = section("tts", "ToneTts", json!({"sample_rate": 22050}));
    let host = tts::spawn(&tts_cfg, "/".as_ref(), 1).unwrap();
    let speech = host.run(|e| e.synthesize("Hello there.", &Default::default())).await.unwrap().unwrap();
    assert_eq!(speech.sample_rate, 22050);
    assert!(speech.samples.iter().any(|s| s.abs() > 0.1));
}

#[tokio::test]
async fn python_backends_receive_options_and_expose_voices() {
    use xiaozhi_local_server::stt::TranscribeOptions;
    use xiaozhi_local_server::tts::{SynthesisOptions, VoiceCatalog, VoiceChoice};

    let stt_cfg: SttConfig = section("stt", "LengthStt", json!({}));
    let host = stt::spawn(&stt_cfg, "/".as_ref(), 1).unwrap();
    let options = TranscribeOptions { language: Some("en".into()) };
    let text = host.run(move |e| e.transcribe(&vec![0.0; 16_000], 16_000, &options)).await.unwrap().unwrap();
    assert_eq!(text, "heard 1.0 seconds (en)");

    let tts_cfg: TtsConfig = section("tts", "ToneTts", json!({}));
    let host = tts::spawn(&tts_cfg, "/".as_ref(), 1).unwrap();
    let voices = host.run(|e| e.voices()).await.unwrap();
    assert_eq!(voices, VoiceCatalog::Known(vec!["low".into(), "mid".into(), "high".into()]));
    // 12 characters at 0.03 s/char = 0.36 s; speed 2 halves it.
    let fast = SynthesisOptions {
        voice: VoiceChoice::Named("high".into()),
        speed: xiaozhi_local_server::config::Speed::new(2.0),
    };
    let speech = host.run(move |e| e.synthesize("Hello there.", &fast)).await.unwrap().unwrap();
    assert_eq!(speech.samples.len(), (24_000.0 * 0.36 / 2.0) as usize);
}

#[tokio::test]
async fn python_exceptions_surface_with_their_traceback() {
    let tts_cfg: TtsConfig = section("tts", "ToneTts", json!({"fail_on": "boom"}));
    let host = tts::spawn(&tts_cfg, "/".as_ref(), 1).unwrap();
    let err = host.run(|e| e.synthesize("boom", &Default::default())).await.unwrap().unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("ValueError") && msg.contains("Traceback"), "{msg}");
    // The engine survives and keeps serving.
    assert!(host.run(|e| e.synthesize("fine", &Default::default())).await.unwrap().is_ok());
}

#[test]
fn a_missing_module_fails_at_startup() {
    let cfg: SttConfig = figment::Figment::new()
        .merge(figment::providers::Serialized::default("stt", json!({
            "backend": "python", "module": "no_such_module", "class": "X",
        })))
        .extract_inner("stt")
        .unwrap();
    let err = stt::spawn(&cfg, "/".as_ref(), 1).err().unwrap();
    assert!(format!("{err:#}").contains("ModuleNotFoundError"), "{err:#}");
}
