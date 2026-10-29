//! Sends a response to the device in real time.
//!
//! The device's playback queue holds only 20 frames (1.2 s) and silently drops frames beyond
//! that, so audio is released against a wall-clock playhead, at most [`LEAD_FRAMES`] ahead.
//! Text events (subtitles, emotions) keep their position relative to the audio.

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::FRAME;
use crate::outbound::Outbound;
use crate::protocol::{ServerMessage, TtsState};

/// How far audio may run ahead of playback.
pub const LEAD_FRAMES: u32 = 6;

#[derive(Debug)]
pub enum Paced {
    Text(ServerMessage),
    Audio(Bytes),
}

#[derive(Debug, Default, PartialEq)]
pub struct PacerReport {
    /// Sentences whose `sentence_start` reached the device.
    pub sentences: Vec<String>,
    pub frames: u32,
    pub cancelled: bool,
}

struct Playhead {
    start: Instant,
    sent: u32,
}

impl Playhead {
    fn end(&self) -> Instant {
        self.start + FRAME * self.sent
    }

    /// When the next frame (or event) may be released.
    fn next_due(&self) -> Instant {
        self.start + FRAME * self.sent.saturating_sub(LEAD_FRAMES)
    }
}

/// Runs until `rx` closes and the device has had time to play everything, or until cancelled.
pub async fn run(mut rx: mpsc::Receiver<Paced>, out: Outbound, cancel: CancellationToken) -> PacerReport {
    let mut report = PacerReport::default();
    let mut playhead: Option<Playhead> = None;

    loop {
        let item = tokio::select! {
            biased;
            _ = cancel.cancelled() => { report.cancelled = true; return report; }
            item = rx.recv() => item,
        };
        let Some(item) = item else { break };

        let now = Instant::now();
        // When the device ran dry (slow TTS), playback restarts from now.
        if playhead.as_ref().is_some_and(|p| p.end() < now) {
            playhead = None;
        }
        if let Some(p) = &playhead {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => { report.cancelled = true; return report; }
                _ = sleep_until(p.next_due()) => {}
            }
        }

        let delivered = match item {
            Paced::Text(msg) => {
                if let ServerMessage::Tts(TtsState::SentenceStart { text }) = &msg {
                    report.sentences.push(text.clone());
                }
                out.send(&msg).await
            }
            Paced::Audio(frame) => {
                let p = playhead.get_or_insert(Playhead { start: Instant::now(), sent: 0 });
                p.sent += 1;
                report.frames += 1;
                out.audio(frame).await
            }
        };
        if !delivered {
            report.cancelled = true;
            return report;
        }
    }

    if let Some(p) = playhead {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => report.cancelled = true,
            _ = sleep_until(p.end()) => {}
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::WsOut;
    use std::time::Duration;

    fn setup() -> (mpsc::Sender<Paced>, mpsc::Receiver<WsOut>, tokio::task::JoinHandle<PacerReport>, CancellationToken) {
        let (tx, rx) = mpsc::channel(100);
        let (out_tx, out_rx) = mpsc::channel(100);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(rx, Outbound::new(out_tx, "s".into()), cancel.clone()));
        (tx, out_rx, task, cancel)
    }

    #[tokio::test(start_paused = true)]
    async fn audio_never_runs_more_than_the_lead_ahead() {
        let t0 = Instant::now();
        let (tx, mut out, task, _) = setup();
        tx.send(Paced::Text(ServerMessage::Tts(TtsState::SentenceStart { text: "Hi.".into() }))).await.unwrap();
        for _ in 0..20 {
            tx.send(Paced::Audio(Bytes::from_static(b"x"))).await.unwrap();
        }
        drop(tx);

        let mut frame_times = Vec::new();
        let mut first = None;
        while let Some(m) = out.recv().await {
            match m {
                WsOut::Text(t) => first = Some(t),
                WsOut::Binary(_) => frame_times.push(Instant::now() - t0),
                WsOut::Close => unreachable!(),
            }
        }
        assert!(first.unwrap().contains("sentence_start"));
        assert_eq!(frame_times.len(), 20);
        for (k, t) in frame_times.iter().enumerate() {
            let expected = FRAME * (k as u32).saturating_sub(LEAD_FRAMES);
            assert_eq!(*t, expected, "frame {k}");
        }
        let report = task.await.unwrap();
        assert_eq!(report.frames, 20);
        assert_eq!(report.sentences, ["Hi."]);
        assert!(!report.cancelled);
        // The pacer waits for playback to finish before returning.
        assert_eq!(Instant::now() - t0, FRAME * 20);
    }

    #[tokio::test(start_paused = true)]
    async fn restarts_the_playhead_after_an_underrun() {
        let t0 = Instant::now();
        let (tx, mut out, task, _) = setup();
        tx.send(Paced::Audio(Bytes::from_static(b"a"))).await.unwrap();
        let mut times = Vec::new();
        assert!(matches!(out.recv().await, Some(WsOut::Binary(_))));
        times.push(Instant::now() - t0);
        tokio::time::sleep(Duration::from_secs(2)).await;
        tx.send(Paced::Audio(Bytes::from_static(b"b"))).await.unwrap();
        drop(tx);
        while let Some(WsOut::Binary(_)) = out.recv().await {
            times.push(Instant::now() - t0);
        }
        assert_eq!(times, [Duration::ZERO, Duration::from_secs(2)]);
        task.await.unwrap();
        assert_eq!(Instant::now() - t0, Duration::from_secs(2) + FRAME);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_stops_immediately() {
        let (tx, mut out, task, cancel) = setup();
        for _ in 0..30 {
            tx.send(Paced::Audio(Bytes::from_static(b"x"))).await.unwrap();
        }
        tokio::time::sleep(FRAME * 3).await;
        cancel.cancel();
        let report = task.await.unwrap();
        assert!(report.cancelled);
        let mut n = 0;
        while let Ok(WsOut::Binary(_)) = out.try_recv() {
            n += 1;
        }
        assert_eq!(n, report.frames as usize);
        assert!(n < 12, "{n}");
    }
}
