//! One response turn: transcribe → ask the LLM → speak the reply sentence by sentence.
//! Every await is cancellable; the session cancels a turn on abort or disconnect.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::audio::codec::DownlinkEncoder;
use crate::audio::pacer::{self, Paced, PacerReport};
use crate::audio::resample::resample;
use crate::audio::{DOWNLINK_RATE, STT_RATE};
use crate::history::Exchange;
use crate::llm::{ChatMessage, Role};
use crate::outbound::Outbound;
use crate::protocol::{Emotion, ServerMessage, TtsState};
use crate::state::{AppState, Clip};
use crate::stt::TranscribeOptions;
use crate::text::{SentenceSplitter, ThinkFilter, clean_for_speech};
use crate::tts::SynthesisOptions;

pub struct TurnCtx {
    pub state: Arc<AppState>,
    pub out: Outbound,
    pub device: Arc<str>,
    pub cancel: CancellationToken,
}

pub enum TurnInput {
    /// A user utterance at [`STT_RATE`].
    Utterance(Vec<f32>),
    /// Acknowledge the wake word.
    Greeting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// Nothing was sent (noise, empty transcript, STT failure).
    Silent,
    /// A response was spoken and `tts stop` sent.
    Spoke,
    /// Cancelled part-way; the session sends `tts stop`.
    Cancelled,
}

pub async fn run(ctx: TurnCtx, input: TurnInput) -> TurnOutcome {
    match input {
        TurnInput::Utterance(pcm) => utterance(&ctx, pcm).await,
        TurnInput::Greeting => match ctx.state.clips.greeting.clone() {
            Some(clip) => clip_turn(&ctx, &clip).await,
            None => TurnOutcome::Silent,
        },
    }
}

async fn clip_turn(ctx: &TurnCtx, clip: &Clip) -> TurnOutcome {
    let Some(mut speaker) = Speaker::start(ctx).await else { return TurnOutcome::Cancelled };
    speaker.clip(clip).await;
    let report = speaker.finish().await;
    finish(ctx, &report).await
}

async fn finish(ctx: &TurnCtx, report: &PacerReport) -> TurnOutcome {
    if report.cancelled || ctx.cancel.is_cancelled() || !ctx.out.send(&ServerMessage::Tts(TtsState::Stop)).await {
        TurnOutcome::Cancelled
    } else {
        TurnOutcome::Spoke
    }
}

async fn utterance(ctx: &TurnCtx, pcm: Vec<f32>) -> TurnOutcome {
    let started = Instant::now();
    let audio_secs = pcm.len() as f32 / STT_RATE as f32;
    let stt = ctx.state.engines.stt.clone();
    let transcript = match ctx.cancel.run_until_cancelled(stt.run(move |e| e.transcribe(&pcm, STT_RATE, &TranscribeOptions::default()))).await {
        None => return TurnOutcome::Cancelled,
        Some(Ok(Ok(text))) => text,
        Some(Ok(Err(e)) | Err(e)) => {
            warn!(device = %ctx.device, "STT failed: {e:#}");
            return TurnOutcome::Silent;
        }
    };
    let stt_time = started.elapsed();
    if ctx.state.is_noise(&transcript) {
        debug!(device = %ctx.device, ?transcript, "ignoring noise");
        return TurnOutcome::Silent;
    }
    info!(device = %ctx.device, "user ({audio_secs:.1}s): {transcript}");

    let out = &ctx.out;
    if !out.send(&ServerMessage::Stt { text: transcript.clone() }).await
        || !out.send(&ServerMessage::llm_emotion(Emotion::Thinking)).await
    {
        return TurnOutcome::Cancelled;
    }
    let Some(mut speaker) = Speaker::start(ctx).await else { return TurnOutcome::Cancelled };

    let mut first_token = None;
    let reply = converse(ctx, &transcript, &mut speaker, &mut first_token).await;
    let llm_sentences = speaker.spoken;
    match &reply {
        Reply::Failed(e) => {
            warn!(device = %ctx.device, "LLM failed: {e:#}");
            if llm_sentences == 0 {
                speaker.clip(&ctx.state.clips.llm_error).await;
            }
        }
        Reply::Empty => speaker.clip(&ctx.state.clips.no_answer).await,
        Reply::Answered | Reply::Cancelled => {}
    }
    let first_audio = speaker.first_audio.map(|t| t - started);
    let report = speaker.finish().await;

    if llm_sentences > 0 {
        let assistant = report.sentences.join(" ");
        if !assistant.is_empty() {
            ctx.state.history.record(&ctx.device, Exchange { user: transcript, assistant: assistant.clone() }, Instant::now());
        }
        info!(device = %ctx.device, "assistant: {assistant}");
    }
    info!(
        device = %ctx.device,
        stt = ?ms(Some(stt_time)), first_token = ?ms(first_token), first_audio = ?ms(first_audio),
        total = ?ms(Some(started.elapsed())), cancelled = report.cancelled,
        "turn timings (ms, from end of speech)"
    );
    finish(ctx, &report).await
}

fn ms(d: Option<Duration>) -> Option<u128> {
    d.map(|d| d.as_millis())
}

enum Reply {
    Answered,
    /// The LLM finished without anything speakable.
    Empty,
    Failed(anyhow::Error),
    Cancelled,
}

async fn converse(
    ctx: &TurnCtx,
    user: &str,
    speaker: &mut Speaker<'_>,
    first_token: &mut Option<Duration>,
) -> Reply {
    let started = Instant::now();
    let llm = &ctx.state.llm;
    let mut messages = vec![ChatMessage::new(Role::System, system_prompt(llm.system_prompt()))];
    messages.extend(ctx.state.history.messages(&ctx.device, Instant::now()));
    messages.push(ChatMessage::new(Role::User, user));

    let limit = llm.token_timeout();
    let mut stream = match ctx.cancel.run_until_cancelled(timeout(limit, llm.stream_chat(&messages))).await {
        None => return Reply::Cancelled,
        Some(Err(_)) => return Reply::Failed(anyhow!("no response within {limit:?}")),
        Some(Ok(Err(e))) => return Reply::Failed(e),
        Some(Ok(Ok(stream))) => stream,
    };

    let mut think = ThinkFilter::default();
    let mut splitter = SentenceSplitter::default();
    loop {
        let delta = match ctx.cancel.run_until_cancelled(timeout(limit, stream.next_delta())).await {
            None => return Reply::Cancelled,
            Some(Err(_)) => return Reply::Failed(anyhow!("LLM stalled for {limit:?}")),
            Some(Ok(None)) => break,
            Some(Ok(Some(Err(e)))) => return Reply::Failed(e),
            Some(Ok(Some(Ok(delta)))) => delta,
        };
        first_token.get_or_insert_with(|| started.elapsed());
        for sentence in splitter.push(&think.push(&delta)) {
            if speaker.say(&sentence).await == Said::Cancelled {
                return Reply::Cancelled;
            }
        }
    }
    let mut rest = splitter.push(&think.finish());
    rest.extend(splitter.finish());
    for sentence in rest {
        if speaker.say(&sentence).await == Said::Cancelled {
            return Reply::Cancelled;
        }
    }
    if speaker.spoken > 0 { Reply::Answered } else { Reply::Empty }
}

fn system_prompt(base: &str) -> String {
    let now = chrono::Local::now().format("%A, %B %-d, %Y, %-I:%M %p");
    format!("{base}\n\nCurrent local date and time: {now}.")
}

#[derive(Debug, PartialEq, Eq)]
enum Said {
    Spoken,
    Skipped,
    Cancelled,
}

/// Pacer queue capacity in items (60 ms frames): several minutes of audio.
const PACER_QUEUE: usize = 4096;

/// The audio side of a turn: sends `tts start`, synthesizes sentences and feeds the pacer.
struct Speaker<'a> {
    ctx: &'a TurnCtx,
    encoder: DownlinkEncoder,
    tx: mpsc::Sender<Paced>,
    pacer: JoinHandle<PacerReport>,
    emotion_sent: bool,
    /// LLM sentences synthesized (canned clips excluded).
    spoken: usize,
    first_audio: Option<Instant>,
}

impl<'a> Speaker<'a> {
    /// Sends `tts start` right away so the device is in its speaking state before audio arrives.
    async fn start(ctx: &'a TurnCtx) -> Option<Self> {
        if !ctx.out.send(&ServerMessage::Tts(TtsState::Start)).await {
            return None;
        }
        let encoder = match DownlinkEncoder::new() {
            Ok(e) => e,
            Err(e) => {
                warn!("creating Opus encoder: {e:#}");
                return None;
            }
        };
        let (tx, rx) = mpsc::channel(PACER_QUEUE);
        let pacer = tokio::spawn(pacer::run(rx, ctx.out.clone(), ctx.cancel.clone()));
        Some(Self { ctx, encoder, tx, pacer, emotion_sent: false, spoken: 0, first_audio: None })
    }

    async fn push(&mut self, item: Paced) -> bool {
        self.tx.send(item).await.is_ok()
    }

    async fn clip(&mut self, clip: &Clip) {
        if !self.push(Paced::Text(ServerMessage::Tts(TtsState::SentenceStart { text: clip.text.clone() }))).await {
            return;
        }
        self.first_audio.get_or_insert_with(Instant::now);
        for frame in clip.frames.iter() {
            if !self.push(Paced::Audio(frame.clone())).await {
                return;
            }
        }
    }

    async fn say(&mut self, sentence: &str) -> Said {
        let Some(speakable) = clean_for_speech(sentence) else { return Said::Skipped };
        if !self.emotion_sent || speakable.emotion.is_some() {
            self.emotion_sent = true;
            let emotion = speakable.emotion.unwrap_or(Emotion::Neutral);
            if !self.push(Paced::Text(ServerMessage::llm_emotion(emotion))).await {
                return Said::Cancelled;
            }
        }

        let tts = self.ctx.state.engines.tts.clone();
        let text = speakable.text.clone();
        let speech = match self.ctx.cancel.run_until_cancelled(tts.run(move |e| e.synthesize(&text, &SynthesisOptions::default()))).await {
            None => return Said::Cancelled,
            Some(Ok(Ok(speech))) => speech,
            Some(Ok(Err(e)) | Err(e)) => {
                warn!("TTS failed for {:?}: {e:#}", speakable.text);
                return Said::Skipped;
            }
        };
        let pcm = resample(&speech.samples, speech.sample_rate, DOWNLINK_RATE);
        let frames = match self.encoder.encode(&pcm) {
            Ok(frames) => frames,
            Err(e) => {
                warn!("encoding speech: {e:#}");
                return Said::Skipped;
            }
        };

        if !self.push(Paced::Text(ServerMessage::Tts(TtsState::SentenceStart { text: speakable.text }))).await {
            return Said::Cancelled;
        }
        self.first_audio.get_or_insert_with(Instant::now);
        for frame in frames {
            if !self.push(Paced::Audio(frame)).await {
                return Said::Cancelled;
            }
        }
        self.spoken += 1;
        Said::Spoken
    }

    /// Close the queue and wait until the device has played everything (or cancellation).
    async fn finish(self) -> PacerReport {
        drop(self.tx);
        self.pacer.await.unwrap_or_else(|_| PacerReport { cancelled: true, ..Default::default() })
    }
}
