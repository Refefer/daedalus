//! Smoke tests against the real default models. Run with:
//!   MODELS_DIR=./models cargo test --release --test models -- --ignored

use std::path::PathBuf;

use xiaozhi_local_server::audio::STT_RATE;
use xiaozhi_local_server::audio::resample::resample;
use xiaozhi_local_server::config::{Config, defaults, with_override};
use xiaozhi_local_server::vad::{self, VadEvent};
use xiaozhi_local_server::{stt, tts};

fn setup() -> (Config, PathBuf) {
    let dir = PathBuf::from(std::env::var("MODELS_DIR").expect("set MODELS_DIR"));
    let f = with_override(defaults(), "llm.base_url", "http://unused.invalid/v1");
    let cfg: Config = with_override(f, "llm.model", "unused").extract().unwrap();
    (cfg, dir)
}

#[test]
#[ignore = "needs MODELS_DIR with the default models"]
fn speech_round_trips_through_vad_and_stt() {
    let (cfg, dir) = setup();
    let mut tts = tts::build(&cfg.tts, &dir).unwrap();
    let mut stt = stt::build(&cfg.stt, &dir).unwrap();
    let segmenter = vad::silero_factory(&cfg.vad, &dir).unwrap();

    let speech = tts.synthesize("Hello world. What is the weather like today?", &Default::default()).unwrap();
    let mut pcm = vec![0.0f32; STT_RATE as usize / 2];
    pcm.extend(resample(&speech.samples, speech.sample_rate, STT_RATE));
    pcm.extend(vec![0.0f32; STT_RATE as usize * 3 / 2]);

    let mut seg = segmenter().unwrap();
    let events: Vec<VadEvent> = pcm.chunks(960).flat_map(|c| seg.push(c)).collect();
    assert!(matches!(events.first(), Some(VadEvent::SpeechStarted)), "{events:?}");
    let utterances: Vec<&Vec<f32>> = events
        .iter()
        .filter_map(|e| if let VadEvent::Utterance(u) = e { Some(u) } else { None })
        .collect();
    assert_eq!(utterances.len(), 1, "one utterance expected");

    let text = stt.transcribe(utterances[0], STT_RATE, &Default::default()).unwrap().to_lowercase();
    assert!(text.contains("hello world") && text.contains("weather"), "{text}");
}

#[tokio::test]
#[ignore = "needs MODELS_DIR with the default models"]
async fn gateway_speech_round_trips_with_real_models() {
    use xiaozhi_local_server::state::{AppState, Engines};

    let (cfg, dir) = setup();
    let engines = Engines {
        stt: stt::spawn(&cfg.stt, &dir, 1).unwrap(),
        tts: tts::spawn(&cfg.tts, &dir, 1).unwrap(),
        segmenter: vad::silero_factory(&cfg.vad, &dir).unwrap(),
    };
    let state = AppState::new(cfg.server, cfg.conversation, cfg.llm, cfg.gateway, engines).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, xiaozhi_local_server::http::router(state)).await.unwrap() });

    let client = reqwest::Client::new();
    let ogg = client
        .post(format!("http://{addr}/v1/audio/speech"))
        .json(&serde_json::json!({"input": "The quick brown fox jumps over the lazy dog.", "voice": "af_heart", "response_format": "opus"}))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let form = reqwest::multipart::Form::new()
        .part("file", reqwest::multipart::Part::bytes(ogg.to_vec()).file_name("speech.ogg"));
    let v: serde_json::Value = client
        .post(format!("http://{addr}/v1/audio/transcriptions"))
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let text = v["text"].as_str().unwrap().to_lowercase();
    assert!(text.contains("quick brown fox") && text.contains("lazy dog"), "{text}");
}
