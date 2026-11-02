//! Long captures (meetings): what a recording's metadata says, and how the note taker cuts a
//! continuous stream into pieces for speech-to-text.

use serde::{Deserialize, Serialize};

/// What a capture session does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Audio only.
    Recording,
    /// Transcript and notes (with audio unless turned off).
    Notes,
}

/// `meta.json` in a recording's directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingMeta {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    pub kind: SessionKind,
    /// Local time it started (`2026-10-30 14:05`), when the clock was set.
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub started_unix: Option<i64>,
    pub duration_ms: u64,
    /// Audio lost because the card couldn't keep up.
    #[serde(default)]
    pub dropped_ms: u64,
    /// Whether `audio.wav` exists.
    pub audio: bool,
    /// Stopped cleanly (false while running, or after a crash).
    #[serde(default)]
    pub finished: bool,
}

/// A recording's title as given by the agent or the page: one line, at most 80 characters.
pub fn clean_title(title: &str) -> Option<String> {
    let line: String = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = line.chars().take(80).collect();
    (!line.is_empty()).then_some(line)
}

/// Bytes of [`wav_header`]: where the samples start in a WAV file.
pub const WAV_HEADER_BYTES: usize = 44;

/// A 44-byte WAV header for 16-bit mono PCM with `data_bytes` of samples.
pub fn wav_header(sample_rate: u32, data_bytes: u32) -> [u8; WAV_HEADER_BYTES] {
    let mut h = [0u8; WAV_HEADER_BYTES];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&(sample_rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

#[derive(Clone, Copy, Debug)]
pub struct SegmenterConfig {
    /// A piece ends at a pause once it is this long...
    pub min_ms: u32,
    /// ...and is cut here regardless.
    pub max_ms: u32,
    /// A pause this long ends a piece that is long enough.
    pub pause_ms: u32,
    /// A pause this long ends any piece (someone said one thing, then nothing).
    pub long_pause_ms: u32,
    /// Pieces with less speech than this are dropped (coughs, door slams).
    pub min_speech_ms: u32,
    /// Audio kept before speech starts and after it ends.
    pub margin_ms: u32,
}

impl Default for SegmenterConfig {
    fn default() -> Self {
        Self { min_ms: 8_000, max_ms: 30_000, pause_ms: 700, long_pause_ms: 2_000, min_speech_ms: 400, margin_ms: 300 }
    }
}

/// A piece of conversation to transcribe: a stretch of the capture's audio file, which holds
/// every sample of the stream in order (the samples stay on the card, not in memory).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Where it starts, from the beginning of the capture.
    pub start_ms: u64,
    /// Its first sample, counted from the beginning of the capture.
    pub start: u64,
    /// Its length in samples.
    pub len: usize,
}

/// Cuts a continuous stream (with the VAD's speech flag per frame) into pieces of 8–30 s at
/// pauses, so each speech-to-text request has whole sentences and the transcript keeps up. It
/// only counts samples: a piece is where it lies in the stream.
pub struct Segmenter {
    config: SegmenterConfig,
    rate: u32,
    /// Samples of quiet just before the current position, up to the margin (where a piece that
    /// starts now begins).
    before: usize,
    /// Samples in the current piece (none: no piece).
    piece: usize,
    piece_start: u64,
    speech: usize,
    /// Samples of pause at the end of the piece.
    pause: usize,
    /// Samples seen so far.
    position: u64,
}

impl Segmenter {
    pub fn new(config: SegmenterConfig, rate: u32) -> Self {
        Self {
            config,
            rate,
            before: 0,
            piece: 0,
            piece_start: 0,
            speech: 0,
            pause: 0,
            position: 0,
        }
    }

    fn samples(&self, ms: u32) -> usize {
        (u64::from(ms) * u64::from(self.rate) / 1000) as usize
    }

    fn ms(&self, samples: u64) -> u64 {
        samples * 1000 / u64::from(self.rate)
    }

    /// Adds a frame. `excluded` frames (a conversation with the assistant that shouldn't be
    /// noted) end the current piece and are skipped.
    pub fn push(&mut self, frame: &[i16], speech: bool, excluded: bool) -> Option<Segment> {
        let start = self.position;
        self.position += frame.len() as u64;
        if excluded {
            self.before = 0;
            return self.cut();
        }
        if self.piece == 0 {
            if !speech {
                self.before = (self.before + frame.len()).min(self.samples(self.config.margin_ms));
                return None;
            }
            self.piece_start = start - self.before as u64;
            self.piece = std::mem::take(&mut self.before);
        }
        self.piece += frame.len();
        if speech {
            self.speech += frame.len();
            self.pause = 0;
        } else {
            self.pause += frame.len();
        }
        let long_enough = self.piece >= self.samples(self.config.min_ms);
        if self.piece >= self.samples(self.config.max_ms)
            || (long_enough && self.pause >= self.samples(self.config.pause_ms))
            || self.pause >= self.samples(self.config.long_pause_ms)
        {
            return self.cut();
        }
        None
    }

    /// The piece in progress, if it has speech (at the end of the capture).
    pub fn finish(&mut self) -> Option<Segment> {
        self.cut()
    }

    fn cut(&mut self) -> Option<Segment> {
        let piece = std::mem::take(&mut self.piece);
        let speech = std::mem::take(&mut self.speech);
        let pause = std::mem::take(&mut self.pause);
        if speech < self.samples(self.config.min_speech_ms) {
            return None;
        }
        // Keep a margin of the trailing pause, and start the next piece's margin from the rest.
        let keep = pause.saturating_sub(self.samples(self.config.margin_ms));
        Some(Segment { start_ms: self.ms(self.piece_start), start: self.piece_start, len: piece - keep })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000; // one sample per millisecond keeps the arithmetic readable

    fn run(segmenter: &mut Segmenter, pattern: &[(u32, bool)]) -> Vec<(u64, usize)> {
        let mut out = Vec::new();
        for &(ms, speech) in pattern {
            for _ in 0..ms / 10 {
                if let Some(s) = segmenter.push(&[1; 10], speech, false) {
                    assert_eq!(s.start, s.start_ms, "one sample a millisecond");
                    out.push((s.start_ms, s.len));
                }
            }
        }
        out.extend(segmenter.finish().map(|s| (s.start_ms, s.len)));
        out
    }

    #[test]
    fn cuts_at_pauses_once_long_enough() {
        let mut s = Segmenter::new(SegmenterConfig::default(), RATE);
        // 1 s silence, 5 s speech, 0.5 s pause (too short a piece to cut), 4 s speech, 1 s pause.
        let out = run(&mut s, &[(1000, false), (5000, true), (500, false), (4000, true), (1000, false)]);
        // Starts 300 ms before the speech; ends 300 ms into the final pause.
        assert_eq!(out, vec![(700, 300 + 5000 + 500 + 4000 + 300)]);
    }

    #[test]
    fn a_lone_sentence_is_sent_after_a_long_pause() {
        let mut s = Segmenter::new(SegmenterConfig::default(), RATE);
        let out = run(&mut s, &[(3000, true), (2500, false), (2000, true)]);
        assert_eq!(out, vec![(0, 3000 + 300), (5200, 300 + 2000)]);
    }

    #[test]
    fn long_speech_is_cut_at_the_maximum_and_noise_is_dropped() {
        let mut s = Segmenter::new(SegmenterConfig::default(), RATE);
        let out = run(&mut s, &[(65_000, true)]);
        assert_eq!(out.iter().map(|o| o.1).collect::<Vec<_>>(), vec![30_000, 30_000, 5_000]);
        let mut s = Segmenter::new(SegmenterConfig::default(), RATE);
        assert!(run(&mut s, &[(200, true), (3000, false)]).is_empty(), "a cough isn't a sentence");
    }

    #[test]
    fn excluded_frames_end_the_piece() {
        let mut s = Segmenter::new(SegmenterConfig::default(), RATE);
        let mut out = Vec::new();
        for i in 0..300 {
            if let Some(seg) = s.push(&[1; 10], true, (100..200).contains(&i)) {
                out.push((seg.start_ms, seg.len));
            }
        }
        out.extend(s.finish().map(|seg| (seg.start_ms, seg.len)));
        assert_eq!(out, vec![(0, 1000), (2000, 1000)]);
    }

    #[test]
    fn wav_header_and_titles() {
        let h = wav_header(16_000, 32_000);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 32_000);
        assert_eq!(clean_title("  Team\\nsync \u{7}  "), Some("Team\\nsync".into()));
        assert_eq!(clean_title("a\nb"), Some("a b".into()));
        assert_eq!(clean_title(" \t"), None);
        assert_eq!(clean_title(&"x".repeat(100)).unwrap().len(), 80);
    }
}
