//! The OpenAI-compatible gateway: speech endpoints against fake engines, the proxy and model list
//! against a stub upstream, auth, and the remote speech backends against a second gateway.

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};

use common::{fake_engines, serve, sse, start_server, start_server_with, tone};
use tincan::audio::container::{decode_upload, wav_bytes};
use tincan::config::{RemoteSpeech, RemoteTts, SttConfig, TtsConfig};
use tincan::{stt, tts};

/// Upstream stub that records the Authorization header it receives.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Option<String>>>>);

async fn stub_upstream(seen: Seen) -> SocketAddr {
    let record = |seen: Seen, headers: &HeaderMap| {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).map(String::from);
        seen.0.lock().unwrap().push(auth);
    };
    let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
    let app = Router::new()
        .route(
            "/v1/models",
            get(move |h: HeaderMap| async move {
                record(s1, &h);
                axum::Json(json!({"object": "list", "data": [{"id": "upstream-model", "object": "model"}]}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |h: HeaderMap| async move {
                record(s2, &h);
                ([("content-type", "text/event-stream")], sse(&["Hi there."])).into_response()
            }),
        )
        .route(
            "/v1/embeddings",
            post(move |h: HeaderMap, body: String| async move {
                record(s3, &h);
                let input: Value = serde_json::from_str(&body).unwrap();
                axum::Json(json!({"data": [{"embedding": [0.5], "index": 0}], "echo": input["input"]}))
            }),
        );
    serve(app).await
}

async fn dead_port() -> SocketAddr {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

fn wav_form(secs: f32) -> Form {
    let wav = wav_bytes(&tone(16_000, secs), 16_000).unwrap();
    Form::new()
        .part("file", Part::bytes(wav).file_name("a.wav").mime_str("audio/wav").unwrap())
        .text("model", "whisper-1")
}

async fn speech(addr: SocketAddr, body: Value) -> reqwest::Response {
    client().post(format!("http://{addr}/v1/audio/speech")).json(&body).send().await.unwrap()
}

/// The status of a request sent as written: a client library would tidy the path first.
async fn raw_status(addr: SocketAddr, request: &str) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response.split(' ').nth(1).unwrap().parse().unwrap()
}

async fn error_of(resp: reqwest::Response) -> (u16, Value) {
    let status = resp.status().as_u16();
    (status, resp.json::<Value>().await.unwrap()["error"].clone())
}

#[tokio::test]
async fn transcriptions_in_each_response_format() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[]).await;
    let url = format!("http://{addr}/v1/audio/transcriptions");

    let v: Value = client().post(&url).multipart(wav_form(1.0)).send().await.unwrap().json().await.unwrap();
    assert_eq!(v, json!({"text": "what time is it"}));

    let resp = client().post(&url).multipart(wav_form(1.0).text("response_format", "text")).send().await.unwrap();
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/plain"));
    assert_eq!(resp.text().await.unwrap(), "what time is it");

    let form = wav_form(2.0).text("response_format", "verbose_json").text("language", "en");
    let v: Value = client().post(&url).multipart(form).send().await.unwrap().json().await.unwrap();
    assert_eq!(v["text"], "what time is it");
    assert_eq!(v["language"], "en");
    assert!((v["duration"].as_f64().unwrap() - 2.0).abs() < 0.01);
}

#[tokio::test]
async fn transcription_errors_are_openai_shaped() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[("gateway.max_upload_mb", json!(1))]).await;
    let url = format!("http://{addr}/v1/audio/transcriptions");

    let (status, err) = error_of(client().post(&url).multipart(Form::new().text("model", "x")).send().await.unwrap()).await;
    assert_eq!((status, err["param"].as_str()), (400, Some("file")));

    let garbage = Form::new().part("file", Part::bytes(b"not audio".to_vec()).file_name("a.wav"));
    let (status, err) = error_of(client().post(&url).multipart(garbage).send().await.unwrap()).await;
    assert_eq!(status, 400);
    assert_eq!(err["type"], "invalid_request_error");

    let (status, _) = error_of(client().post(&url).multipart(wav_form(1.0).text("response_format", "srt")).send().await.unwrap()).await;
    assert_eq!(status, 400);

    // 1 MB limit; 40 s of 16 kHz WAV is ~1.3 MB.
    let resp = client().post(&url).multipart(wav_form(40.0)).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 413);
}

#[tokio::test]
async fn speech_in_each_format() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[]).await;
    let input = "First sentence. Second one!";

    let resp = speech(addr, json!({"model": "tts-1", "input": input, "voice": "heart", "response_format": "opus"})).await;
    assert_eq!(resp.headers()["content-type"], "audio/ogg");
    let ogg = resp.bytes().await.unwrap();
    assert!(ogg.starts_with(b"OggS"));
    let decoded = decode_upload(&ogg, None).unwrap();
    assert!((decoded.duration_secs() - 0.6).abs() < 0.1, "{}", decoded.duration_secs());

    let resp = speech(addr, json!({"input": input, "voice": "af_heart", "response_format": "pcm"})).await;
    assert_eq!(resp.bytes().await.unwrap().len(), 2 * 7200 * 2); // 2 sentences × 0.3 s × 24 kHz × 2 bytes

    let wav = speech(addr, json!({"input": input, "voice": "0", "response_format": "wav"})).await.bytes().await.unwrap();
    assert!(wav.starts_with(b"RIFF"));
    assert_eq!(decode_upload(&wav, None).unwrap().samples.len(), 14_400);

    // mp3 is the default format
    let resp = speech(addr, json!({"input": input, "voice": "af_heart"})).await;
    assert_eq!(resp.headers()["content-type"], "audio/mpeg");
    let mp3 = resp.bytes().await.unwrap();
    assert!((decode_upload(&mp3, Some("x.mp3")).unwrap().duration_secs() - 0.6).abs() < 0.1);
}

#[tokio::test]
async fn speech_request_validation() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[]).await;
    let cases = [
        (json!({"input": "Hi.", "voice": "shimmer"}), "voice"),
        (json!({"input": "Hi.", "speed": 9.0}), "speed"),
        (json!({"input": "Hi.", "response_format": "flac"}), "response_format"),
        (json!({"input": "Hi.", "stream_format": "sse"}), "stream_format"),
        (json!({"input": "🎉 ..."}), "input"),
        (json!({"input": "x".repeat(5000)}), "input"),
    ];
    for (body, param) in cases {
        let (status, err) = error_of(speech(addr, body.clone()).await).await;
        assert_eq!((status, err["param"].as_str()), (400, Some(param)), "{body}");
    }
    let (status, _) = error_of(speech(addr, json!({"voice": "af_heart"})).await).await;
    assert_eq!(status, 400, "missing input");
}

#[tokio::test]
async fn speech_streams_before_the_last_sentence_is_ready() {
    let engines = fake_engines(Duration::from_millis(300));
    let addr = start_server_with(format!("http://{}/v1", dead_port().await), &[], engines).await;
    let started = Instant::now();
    let resp = speech(addr, json!({"input": "One. Two. Three. Four.", "response_format": "pcm"})).await;
    let mut body = resp.bytes_stream();
    let first = body.next().await.unwrap().unwrap();
    let first_at = started.elapsed();
    let mut total = first.len();
    while let Some(chunk) = body.next().await {
        total += chunk.unwrap().len();
    }
    let done_at = started.elapsed();
    assert_eq!(total, 4 * 14_400);
    assert!(first_at < Duration::from_millis(700), "first chunk at {first_at:?}");
    assert!(done_at >= Duration::from_millis(1200), "done at {done_at:?}");
}

#[tokio::test]
async fn proxies_chat_and_other_endpoints_with_the_upstream_key() {
    let seen = Seen::default();
    let upstream = stub_upstream(seen.clone()).await;
    let addr = start_server(
        format!("http://{upstream}/v1"),
        &[("llm.api_key", json!("upstream-key")), ("gateway.api_key", json!("client-key"))],
    )
    .await;

    let resp = client()
        .post(format!("http://{addr}/v1/chat/completions"))
        .bearer_auth("client-key")
        .json(&json!({"model": "upstream-model", "messages": [], "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    assert_eq!(resp.text().await.unwrap(), sse(&["Hi there."]));

    let v: Value = client()
        .post(format!("http://{addr}/v1/embeddings?x=1"))
        .bearer_auth("client-key")
        .json(&json!({"model": "e", "input": "hello"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["echo"], "hello");

    // A path that would leave the upstream's base (and take its key along) is refused.
    for path in ["/v1/../admin", "/v1/http://other.example/v1/chat/completions"] {
        let status = raw_status(addr, &format!("GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer client-key\r\nConnection: close\r\n\r\n")).await;
        assert_eq!(status, 400, "{path}");
    }

    // The upstream saw its own key, never the client's.
    let seen = seen.0.lock().unwrap().clone();
    assert_eq!(seen, vec![Some("Bearer upstream-key".to_string()); 2]);
}

#[tokio::test]
async fn unreachable_upstream_is_a_502_but_speech_models_still_list() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[]).await;
    let resp = client()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": []}))
        .send()
        .await
        .unwrap();
    let (status, err) = error_of(resp).await;
    assert_eq!(status, 502);
    assert_eq!(err["type"], "api_error");

    let v: Value = client().get(format!("http://{addr}/v1/models")).send().await.unwrap().json().await.unwrap();
    let ids: Vec<&str> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["parakeet-tdt-0.6b-v2", "kokoro-v1.0"]);
}

#[tokio::test]
async fn models_merge_upstream_and_speech() {
    let upstream = stub_upstream(Seen::default()).await;
    let addr = start_server(format!("http://{upstream}/v1"), &[]).await;
    let v: Value = client().get(format!("http://{addr}/v1/models")).send().await.unwrap().json().await.unwrap();
    let ids: Vec<&str> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["upstream-model", "parakeet-tdt-0.6b-v2", "kokoro-v1.0"]);
}

#[tokio::test]
async fn api_key_guards_v1_only() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[("gateway.api_key", json!("k3y"))]).await;
    let url = format!("http://{addr}/v1/models");
    let (status, err) = error_of(client().get(&url).send().await.unwrap()).await;
    assert_eq!((status, err["type"].as_str()), (401, Some("authentication_error")));
    assert_eq!(client().get(&url).bearer_auth("wrong").send().await.unwrap().status().as_u16(), 401);
    assert_eq!(client().get(&url).bearer_auth("k3y").send().await.unwrap().status().as_u16(), 200);
    // Device routes keep their own (here: no) authentication.
    let ota = client().post(format!("http://{addr}/xiaozhi/ota/")).body("{}").send().await.unwrap();
    assert_eq!(ota.status().as_u16(), 200);
}

#[tokio::test]
async fn gateway_can_be_disabled() {
    let addr = start_server(format!("http://{}/v1", dead_port().await), &[("gateway.enabled", json!(false))]).await;
    let resp = client().get(format!("http://{addr}/v1/models")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 404);
}

#[tokio::test]
async fn remote_backends_round_trip_through_another_gateway() {
    let remote = start_server(format!("http://{}/v1", dead_port().await), &[]).await;
    let base_url: url::Url = format!("http://{remote}/v1").parse().unwrap();
    let model = tincan::config::NonEmptyString::new("remote-model").unwrap();

    let stt_cfg = SttConfig::OpenaiCompatible(RemoteSpeech {
        base_url: base_url.clone(),
        model: model.clone(),
        api_key: None,
        timeout: Duration::from_secs(10),
    });
    let stt_host = stt::spawn(&stt_cfg, "/".as_ref(), 1).unwrap();
    let text = stt_host.run(|e| e.transcribe(&tone(16_000, 1.0), 16_000, &Default::default())).await.unwrap().unwrap();
    assert_eq!(text, "what time is it");

    let tts_cfg = TtsConfig::OpenaiCompatible(RemoteTts {
        base_url,
        model,
        voice: tincan::config::NonEmptyString::new("af_heart").unwrap(),
        api_key: None,
        timeout: Duration::from_secs(10),
    });
    let tts_host = tts::spawn(&tts_cfg, "/".as_ref(), 1).unwrap();
    let speech = tts_host.run(|e| e.synthesize("Hello there.", &Default::default())).await.unwrap().unwrap();
    assert_eq!(speech.sample_rate, 24_000);
    assert_eq!(speech.samples.len(), 7200);

    // A voice the remote rejects is an error, not silence.
    let bad = tts::SynthesisOptions { voice: tts::VoiceChoice::Named("shimmer".into()), speed: None };
    let err = tts_host.run(move |e| e.synthesize("Hi.", &bad)).await.unwrap().unwrap_err();
    assert!(format!("{err:#}").contains("400"), "{err:#}");
}
