//! End-to-end session tests: a real server on an ephemeral port with fake speech engines and a
//! stub OpenAI-compatible LLM, driven by a WebSocket client speaking the device protocol.

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use common::{start_server, stub_llm, tone};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(addr: SocketAddr, device: &str) -> Ws {
    let mut req = format!("ws://{addr}/xiaozhi/v1/").into_client_request().unwrap();
    req.headers_mut().insert("Device-Id", device.parse().unwrap());
    req.headers_mut().insert("Protocol-Version", "1".parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    send(&mut ws, json!({
        "type": "hello", "version": 1, "features": {"mcp": true, "aec": true}, "transport": "websocket",
        "audio_params": {"format": "opus", "sample_rate": 16000, "channels": 1, "frame_duration": 60}
    }))
    .await;
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["transport"], "websocket");
    assert_eq!(hello["audio_params"]["sample_rate"], 24000);
    ws
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

/// Send `speech_secs` of tone followed by `silence_secs` of silence, as 16 kHz Opus frames.
async fn speak(ws: &mut Ws, speech_secs: f32, silence_secs: f32) {
    let mut enc = opus::Encoder::new(16_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
    let mut pcm = tone(16_000, speech_secs);
    pcm.extend(std::iter::repeat_n(0.0, (16_000.0 * silence_secs) as usize));
    for frame in pcm.chunks_exact(960) {
        let packet = enc.encode_vec_float(frame, 4000).unwrap();
        ws.send(Message::Binary(packet.into())).await.unwrap();
    }
}

#[derive(Debug, PartialEq)]
enum Ev {
    Json(Value),
    Audio,
    Closed,
}

async fn next_event(ws: &mut Ws, within: Duration) -> Option<Ev> {
    loop {
        let msg = timeout(within, ws.next()).await.ok()?;
        return Some(match msg {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => Ev::Closed,
            Some(Ok(Message::Text(t))) => Ev::Json(serde_json::from_str(&t).unwrap()),
            Some(Ok(Message::Binary(_))) => Ev::Audio,
            Some(Ok(_)) => continue,
        });
    }
}

async fn next_json(ws: &mut Ws) -> Value {
    match next_event(ws, Duration::from_secs(5)).await {
        Some(Ev::Json(v)) => v,
        other => panic!("expected JSON, got {other:?}"),
    }
}

/// Collect events until `tts stop`, compressing runs of audio frames into one `"audio"` entry.
async fn until_tts_stop(ws: &mut Ws) -> (Vec<String>, usize) {
    let mut seq = Vec::new();
    let mut frames = 0;
    loop {
        match next_event(ws, Duration::from_secs(5)).await.expect("timed out waiting for tts stop") {
            Ev::Audio => {
                frames += 1;
                if seq.last().map(String::as_str) != Some("audio") {
                    seq.push("audio".into());
                }
            }
            Ev::Json(v) => {
                let label = match v["type"].as_str().unwrap() {
                    "tts" => format!("tts:{}", v["state"].as_str().unwrap()),
                    "llm" => format!("llm:{}", v["emotion"].as_str().unwrap()),
                    "stt" => format!("stt:{}", v["text"].as_str().unwrap()),
                    other => other.to_string(),
                };
                let done = label == "tts:stop";
                seq.push(label);
                if done {
                    return (seq, frames);
                }
            }
            Ev::Closed => panic!("closed early: {seq:?}"),
        }
    }
}

#[tokio::test]
async fn a_spoken_question_gets_a_paced_spoken_answer() {
    let llm = stub_llm(vec!["It is noon.", "Anything else?"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "realtime"})).await;
    speak(&mut ws, 0.6, 0.5).await;

    let started = Instant::now();
    let (seq, frames) = until_tts_stop(&mut ws).await;
    assert_eq!(
        seq,
        [
            "stt:what time is it", "llm:thinking", "tts:start", "llm:neutral",
            "tts:sentence_start", "audio", "tts:sentence_start", "audio", "tts:stop"
        ]
    );
    assert_eq!(frames, 10); // 2 × 0.3 s at 60 ms
    // Paced in real time: 10 frames with a 6-frame lead take at least 4 × 60 ms.
    assert!(started.elapsed() >= Duration::from_millis(240), "{:?}", started.elapsed());

    // Back in realtime listening without another `listen start`: a follow-up works.
    speak(&mut ws, 0.6, 0.5).await;
    let (seq, _) = until_tts_stop(&mut ws).await;
    assert_eq!(seq[0], "stt:what time is it");
}

#[tokio::test]
async fn abort_stops_speech_promptly() {
    let long: Vec<&'static str> = vec!["This is a long answer."; 30];
    let llm = stub_llm(long).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "realtime"})).await;
    speak(&mut ws, 0.6, 0.5).await;

    while next_event(&mut ws, Duration::from_secs(5)).await != Some(Ev::Audio) {}
    send(&mut ws, json!({"type": "abort"})).await;
    let aborted = Instant::now();
    loop {
        match next_event(&mut ws, Duration::from_secs(2)).await.unwrap() {
            Ev::Json(v) if v["type"] == "tts" && v["state"] == "stop" => break,
            Ev::Closed => panic!("closed"),
            _ => {}
        }
    }
    assert!(aborted.elapsed() < Duration::from_millis(500), "{:?}", aborted.elapsed());
    assert_eq!(next_event(&mut ws, Duration::from_millis(400)).await, None, "nothing after tts stop");
}

#[tokio::test]
async fn wake_word_gets_the_greeting() {
    let llm = stub_llm(vec!["unused"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "detect", "text": "computer"})).await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "realtime"})).await;
    let (seq, frames) = until_tts_stop(&mut ws).await;
    assert_eq!(seq, ["tts:start", "tts:sentence_start", "audio", "tts:stop"]);
    assert!(frames > 0);
}

#[tokio::test]
async fn unreachable_llm_speaks_the_error_line() {
    // Nothing listens on this port.
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let addr = start_server(format!("http://{dead}/v1"), &[]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "realtime"})).await;
    speak(&mut ws, 0.6, 0.5).await;
    let mut texts = Vec::new();
    loop {
        match next_event(&mut ws, Duration::from_secs(5)).await.unwrap() {
            Ev::Json(v) if v["state"] == "sentence_start" => texts.push(v["text"].as_str().unwrap().to_string()),
            Ev::Json(v) if v["state"] == "stop" => break,
            _ => {}
        }
    }
    assert_eq!(texts, ["Sorry, I can't reach the language model right now."]);
}

#[tokio::test]
async fn idle_sessions_are_closed() {
    let llm = stub_llm(vec!["unused"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[("conversation.idle_timeout", json!("1s"))]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "realtime"})).await;
    assert_eq!(next_event(&mut ws, Duration::from_secs(4)).await, Some(Ev::Closed));
}

#[tokio::test]
async fn a_new_connection_replaces_the_old_one() {
    let llm = stub_llm(vec!["unused"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let mut first = connect(addr, "aa:bb").await;
    let _second = connect(addr, "aa:bb").await;
    assert_eq!(next_event(&mut first, Duration::from_secs(2)).await, Some(Ev::Closed));
}

#[tokio::test]
async fn push_to_talk_transcribes_on_stop_and_goes_idle() {
    let llm = stub_llm(vec!["Sure."]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let mut ws = connect(addr, "aa:bb").await;
    send(&mut ws, json!({"type": "listen", "state": "start", "mode": "manual"})).await;
    speak(&mut ws, 0.6, 0.0).await;
    send(&mut ws, json!({"type": "listen", "state": "stop"})).await;
    let (seq, _) = until_tts_stop(&mut ws).await;
    assert_eq!(seq[0], "stt:what time is it");
    // Idle afterwards: more audio is ignored.
    speak(&mut ws, 0.6, 0.5).await;
    assert_eq!(next_event(&mut ws, Duration::from_millis(500)).await, None);
}

#[tokio::test]
async fn token_is_enforced_when_configured() {
    let llm = stub_llm(vec!["unused"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[("server.device_token", json!("s3cret"))]).await;
    let req = format!("ws://{addr}/xiaozhi/v1/").into_client_request().unwrap();
    assert!(tokio_tungstenite::connect_async(req).await.is_err());

    let mut req = format!("ws://{addr}/xiaozhi/v1/").into_client_request().unwrap();
    req.headers_mut().insert("Authorization", "Bearer s3cret".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(req).await.is_ok());
}

#[tokio::test]
async fn ota_points_devices_at_the_websocket() {
    let llm = stub_llm(vec!["unused"]).await;
    let addr = start_server(format!("http://{llm}/v1"), &[]).await;
    let v: Value = reqwest::Client::new()
        .post(format!("http://{addr}/xiaozhi/ota/"))
        .header("Device-Id", "aa:bb")
        .body("{}")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["websocket"]["url"], format!("ws://{addr}/xiaozhi/v1/"));
    assert_eq!(v["websocket"]["version"], 1);
    assert!(v.get("activation").is_none() && v.get("mqtt").is_none() && v.get("firmware").is_none());
}
