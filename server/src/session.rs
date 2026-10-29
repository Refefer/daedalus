//! One device connection: handshake, listening/responding state machine, turn management.

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, interval, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::audio::codec::{UplinkDecoder, is_opus_rate};
use crate::audio::resample::resample;
use crate::audio::{DOWNLINK_RATE, FRAME, STT_RATE};
use crate::outbound::{Outbound, WsOut};
use crate::protocol::{AudioParams, DeviceHello, DeviceMessage, ListenEvent, ListenMode, ServerMessage, TtsState};
use crate::state::AppState;
use crate::turn::{self, TurnCtx, TurnInput, TurnOutcome};
use crate::vad::{Segmenter, VadEvent};

/// The device gives up on the handshake after 10 s; so do we.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Push-to-talk recordings are capped at this length.
const MAX_PUSH_TO_TALK: Duration = Duration::from_secs(60);
/// Push-to-talk recordings shorter than this are ignored.
const MIN_PUSH_TO_TALK: Duration = Duration::from_millis(300);
const CANCEL_GRACE: Duration = Duration::from_secs(1);

pub async fn run(state: Arc<AppState>, socket: WebSocket, device: String) {
    let ticket = state.register_session(&device);
    let (sink, stream) = socket.split();
    let (out_tx, out_rx) = mpsc::channel(256);
    let writer = tokio::spawn(write_loop(sink, out_rx));
    let session_id = uuid::Uuid::new_v4().to_string();
    info!(%device, %session_id, "device connected");

    let segmenter = match (state.engines.segmenter)() {
        Ok(s) => s,
        Err(e) => {
            warn!("creating VAD: {e:#}");
            return;
        }
    };
    let (turn_tx, turn_rx) = mpsc::unbounded_channel();
    let mut session = Session {
        out: Outbound::new(out_tx, session_id.into()),
        device: device.as_str().into(),
        link: Link::AwaitingHello { deadline: Instant::now() + HELLO_TIMEOUT },
        segmenter,
        guard_until: None,
        turn_tx,
        next_turn: 1,
        state: state.clone(),
    };
    session.run(stream, turn_rx, ticket.replaced.clone()).await;
    session.shutdown().await;
    drop(session);
    state.unregister_session(&device, &ticket);
    let _ = writer.await;
    info!(%device, "device disconnected");
}

async fn write_loop(mut sink: SplitSink<WebSocket, Message>, mut rx: mpsc::Receiver<WsOut>) {
    while let Some(item) = rx.recv().await {
        let sent = match item {
            WsOut::Text(text) => sink.send(Message::Text(text.into())).await,
            WsOut::Binary(bytes) => sink.send(Message::Binary(bytes)).await,
            WsOut::Close => {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        };
        if sent.is_err() {
            break;
        }
    }
}

enum Link {
    AwaitingHello { deadline: Instant },
    Open { decoder: UplinkDecoder, phase: Phase },
}

enum Phase {
    /// Connected but not listening (manual mode between turns, or before `listen start`).
    Idle { since: Instant },
    Listening(Listening),
    Responding { turn: TurnHandle, resume: ListenMode },
}

enum Listening {
    /// The VAD decides when an utterance ends (auto and realtime modes).
    Vad { mode: ListenMode, last_activity: Instant },
    /// Push-to-talk: everything until `listen stop` is one utterance.
    PushToTalk { buffer: Vec<f32> },
}

struct TurnHandle {
    id: u64,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

struct Session {
    state: Arc<AppState>,
    out: Outbound,
    device: Arc<str>,
    link: Link,
    segmenter: Box<dyn Segmenter>,
    /// Uplink audio is ignored until then (echo tail after speaking).
    guard_until: Option<Instant>,
    turn_tx: mpsc::UnboundedSender<(u64, TurnOutcome)>,
    next_turn: u64,
}

fn listening_phase(mode: ListenMode) -> Phase {
    let now = Instant::now();
    match mode {
        ListenMode::Manual => Phase::Listening(Listening::PushToTalk { buffer: Vec::new() }),
        mode => Phase::Listening(Listening::Vad { mode, last_activity: now }),
    }
}

/// Where a session goes after a turn: push-to-talk devices go idle until the next press.
fn resume_phase(mode: ListenMode) -> Phase {
    match mode {
        ListenMode::Manual => Phase::Idle { since: Instant::now() },
        mode => listening_phase(mode),
    }
}

impl Session {
    async fn run(
        &mut self,
        mut stream: SplitStream<WebSocket>,
        mut turn_rx: mpsc::UnboundedReceiver<(u64, TurnOutcome)>,
        replaced: CancellationToken,
    ) {
        let mut tick = interval(Duration::from_secs(1));
        loop {
            let flow = tokio::select! {
                _ = replaced.cancelled() => {
                    info!(device = %self.device, "replaced by a newer connection");
                    self.out.close().await;
                    ControlFlow::Break(())
                }
                msg = stream.next() => match msg {
                    Some(Ok(Message::Text(text))) => self.on_text(text.as_str()).await,
                    Some(Ok(Message::Binary(bytes))) => self.on_audio(&bytes).await,
                    Some(Ok(Message::Close(_))) | None => ControlFlow::Break(()),
                    Some(Ok(_)) => ControlFlow::Continue(()),
                    Some(Err(e)) => {
                        debug!(device = %self.device, "socket error: {e}");
                        ControlFlow::Break(())
                    }
                },
                Some((id, outcome)) = turn_rx.recv() => self.on_turn_done(id, outcome),
                _ = tick.tick() => self.on_tick().await,
            };
            if flow.is_break() {
                break;
            }
        }
    }

    async fn shutdown(&mut self) {
        if let Link::Open { phase, .. } = &mut self.link
            && let Phase::Responding { turn, .. } = std::mem::replace(phase, Phase::Idle { since: Instant::now() })
        {
            cancel_turn(turn).await;
        }
    }

    async fn on_text(&mut self, text: &str) -> ControlFlow<()> {
        let msg: DeviceMessage = match serde_json::from_str(text) {
            Ok(m) => m,
            Err(e) => {
                warn!(device = %self.device, "ignoring malformed message ({e}): {text}");
                return ControlFlow::Continue(());
            }
        };
        match (&mut self.link, msg) {
            (Link::AwaitingHello { .. }, DeviceMessage::Hello(hello)) => self.on_hello(hello).await,
            (Link::AwaitingHello { .. }, other) => {
                debug!(device = %self.device, "ignoring {other:?} before hello");
                ControlFlow::Continue(())
            }
            (Link::Open { .. }, DeviceMessage::Hello(_)) => {
                debug!(device = %self.device, "ignoring repeated hello");
                ControlFlow::Continue(())
            }
            (Link::Open { .. }, DeviceMessage::Listen(event)) => {
                self.on_listen(event).await;
                ControlFlow::Continue(())
            }
            (Link::Open { .. }, DeviceMessage::Abort { reason }) => {
                debug!(device = %self.device, ?reason, "abort");
                self.abort_turn().await;
                ControlFlow::Continue(())
            }
            (Link::Open { .. }, DeviceMessage::Mcp { payload }) => {
                debug!(device = %self.device, %payload, "MCP message (not used yet)");
                ControlFlow::Continue(())
            }
            (Link::Open { .. }, DeviceMessage::Other) => {
                debug!(device = %self.device, "ignoring message: {text}");
                ControlFlow::Continue(())
            }
        }
    }

    async fn on_hello(&mut self, hello: DeviceHello) -> ControlFlow<()> {
        let p = &hello.audio_params;
        let problem = if hello.transport != "websocket" {
            Some(format!("transport {:?}", hello.transport))
        } else if hello.version != 1 {
            Some(format!("binary protocol v{} (only v1 is supported)", hello.version))
        } else if p.format != "opus" || p.channels != 1 || !is_opus_rate(p.sample_rate) {
            Some(format!("audio {} {} Hz x{}", p.format, p.sample_rate, p.channels))
        } else {
            None
        };
        if let Some(problem) = problem {
            warn!(device = %self.device, "rejecting hello: unsupported {problem}");
            self.out.close().await;
            return ControlFlow::Break(());
        }
        let decoder = match UplinkDecoder::new(p.sample_rate) {
            Ok(d) => d,
            Err(e) => {
                warn!("creating Opus decoder: {e:#}");
                self.out.close().await;
                return ControlFlow::Break(());
            }
        };
        info!(device = %self.device, features = ?hello.features, "hello ({} Hz uplink)", p.sample_rate);
        let reply = ServerMessage::Hello {
            transport: "websocket",
            audio_params: AudioParams {
                format: "opus".into(),
                sample_rate: DOWNLINK_RATE,
                channels: 1,
                frame_duration: FRAME.as_millis() as u32,
            },
        };
        if !self.out.send(&reply).await {
            return ControlFlow::Break(());
        }
        self.link = Link::Open { decoder, phase: Phase::Idle { since: Instant::now() } };
        ControlFlow::Continue(())
    }

    async fn on_listen(&mut self, event: ListenEvent) {
        let Link::Open { phase, .. } = &mut self.link else { return };
        match event {
            ListenEvent::Start(mode) => {
                debug!(device = %self.device, ?mode, "listen start");
                match phase {
                    // The device re-announces its mode while we answer; keep answering.
                    Phase::Responding { resume, .. } => *resume = mode,
                    _ => {
                        self.segmenter.reset();
                        *phase = listening_phase(mode);
                    }
                }
            }
            ListenEvent::Stop => {
                debug!(device = %self.device, "listen stop");
                if let Phase::Listening(_) = phase
                    && let Phase::Listening(Listening::PushToTalk { buffer }) =
                        std::mem::replace(phase, Phase::Idle { since: Instant::now() })
                    && buffer.len() as f32 >= MIN_PUSH_TO_TALK.as_secs_f32() * STT_RATE as f32
                {
                    self.start_turn(TurnInput::Utterance(buffer), ListenMode::Manual);
                }
            }
            ListenEvent::Detect(word) => {
                info!(device = %self.device, "wake word: {word}");
                self.segmenter.reset();
                let resume = match phase {
                    Phase::Responding { resume, .. } => *resume,
                    Phase::Listening(Listening::Vad { mode, .. }) => *mode,
                    _ => ListenMode::Realtime,
                };
                if self.state.clips.greeting.is_some() {
                    self.abort_turn().await;
                    self.start_turn(TurnInput::Greeting, resume);
                }
            }
        }
    }

    async fn on_audio(&mut self, packet: &[u8]) -> ControlFlow<()> {
        let Link::Open { decoder, phase } = &mut self.link else { return ControlFlow::Continue(()) };
        let listening = matches!(phase, Phase::Listening(_));
        let barge_in = self.state.conversation.barge_in && matches!(phase, Phase::Responding { .. });
        if !listening && !barge_in {
            return ControlFlow::Continue(());
        }
        if self.guard_until.is_some_and(|g| Instant::now() < g) {
            return ControlFlow::Continue(());
        }
        let rate = decoder.rate();
        let pcm = match decoder.decode(packet) {
            Ok(pcm) => resample(pcm, rate, STT_RATE),
            Err(e) => {
                debug!(device = %self.device, "dropping undecodable packet: {e:#}");
                return ControlFlow::Continue(());
            }
        };

        if let Phase::Listening(Listening::PushToTalk { buffer }) = phase {
            if buffer.len() < (MAX_PUSH_TO_TALK.as_secs_f32() * STT_RATE as f32) as usize {
                buffer.extend_from_slice(&pcm);
            }
            return ControlFlow::Continue(());
        }

        for event in self.segmenter.push(&pcm) {
            let Link::Open { phase, .. } = &mut self.link else { break };
            match (event, phase) {
                (VadEvent::SpeechStarted, Phase::Listening(Listening::Vad { last_activity, .. })) => {
                    *last_activity = Instant::now();
                }
                (VadEvent::SpeechStarted, Phase::Responding { .. }) => {
                    info!(device = %self.device, "barge-in");
                    self.abort_turn().await;
                }
                (VadEvent::Utterance(utterance), Phase::Listening(Listening::Vad { mode, .. })) => {
                    let mode = *mode;
                    self.start_turn(TurnInput::Utterance(utterance), mode);
                }
                _ => {}
            }
        }
        ControlFlow::Continue(())
    }

    fn start_turn(&mut self, input: TurnInput, resume: ListenMode) {
        let Link::Open { phase, .. } = &mut self.link else { return };
        let id = self.next_turn;
        self.next_turn += 1;
        let cancel = CancellationToken::new();
        let ctx = TurnCtx {
            state: self.state.clone(),
            out: self.out.clone(),
            device: self.device.clone(),
            cancel: cancel.clone(),
        };
        let done = self.turn_tx.clone();
        let task = tokio::spawn(async move {
            let outcome = turn::run(ctx, input).await;
            let _ = done.send((id, outcome));
        });
        *phase = Phase::Responding { turn: TurnHandle { id, cancel, task }, resume };
    }

    /// Stop the current turn, if any, and tell the device speaking is over.
    async fn abort_turn(&mut self) {
        let Link::Open { phase, .. } = &mut self.link else { return };
        let Phase::Responding { resume, .. } = phase else { return };
        let resume = *resume;
        let Phase::Responding { turn, .. } = std::mem::replace(phase, resume_phase(resume)) else { unreachable!() };
        cancel_turn(turn).await;
        self.segmenter.reset();
        self.out.send(&ServerMessage::Tts(TtsState::Stop)).await;
    }

    fn on_turn_done(&mut self, id: u64, outcome: TurnOutcome) -> ControlFlow<()> {
        let Link::Open { phase, .. } = &mut self.link else { return ControlFlow::Continue(()) };
        let Phase::Responding { turn, resume } = phase else { return ControlFlow::Continue(()) };
        if turn.id != id {
            return ControlFlow::Continue(());
        }
        let resume = *resume;
        *phase = resume_phase(resume);
        if outcome == TurnOutcome::Spoke {
            self.guard_until = Some(Instant::now() + self.state.conversation.post_tts_guard);
        }
        self.segmenter.reset();
        ControlFlow::Continue(())
    }

    async fn on_tick(&mut self) -> ControlFlow<()> {
        let now = Instant::now();
        let idle_limit = self.state.conversation.idle_timeout;
        let expired = match &self.link {
            Link::AwaitingHello { deadline } => {
                if now >= *deadline {
                    warn!(device = %self.device, "no hello received");
                }
                now >= *deadline
            }
            Link::Open { phase: Phase::Listening(Listening::Vad { last_activity, .. }), .. } => {
                now.duration_since(*last_activity) >= idle_limit
            }
            Link::Open { phase: Phase::Idle { since }, .. } => now.duration_since(*since) >= idle_limit,
            Link::Open { .. } => false,
        };
        if expired {
            info!(device = %self.device, "closing idle session");
            self.out.close().await;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

async fn cancel_turn(turn: TurnHandle) {
    turn.cancel.cancel();
    if timeout(CANCEL_GRACE, turn.task).await.is_err() {
        warn!("turn did not stop within {CANCEL_GRACE:?}");
    }
}
