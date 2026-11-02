//! Audio helpers for the speech API: WAV for uploads, multipart bodies, and endpointing (finding
//! where an utterance starts and ends from per-frame voice activity).

use std::collections::VecDeque;

/// A mono 16-bit PCM WAV file.
pub fn wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(&crate::capture::wav_header(sample_rate, (samples.len() * 2) as u32));
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// One part of a `multipart/form-data` body.
pub struct FormPart<'a> {
    pub name: &'a str,
    pub value: &'a [u8],
    /// For file parts: the file name and content type.
    pub file: Option<(&'a str, &'a str)>,
}

/// A `multipart/form-data` body with `boundary` (the content type is
/// `multipart/form-data; boundary=<boundary>`).
pub fn multipart(parts: &[FormPart<'_>], boundary: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.value.len() + 160).sum());
    for part in parts {
        part_head(&mut out, part.name, part.file, boundary);
        out.extend_from_slice(part.value);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

/// A part's boundary line and headers.
fn part_head(out: &mut Vec<u8>, name: &str, file: Option<(&str, &str)>, boundary: &str) {
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    match file {
        Some((filename, content_type)) => out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n")
                .as_bytes(),
        ),
        None => out.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes()),
    }
}

/// A `multipart/form-data` body whose first part, `name`, is a WAV file of `samples` 16-bit
/// mono samples the caller sends itself (streamed from the card): the bytes that go before the
/// samples (through the WAV header) and after them. `head`, the samples (little-endian) and
/// `tail` are the body [`multipart`] makes with that WAV first and then `rest`.
pub fn multipart_around_wav(
    name: &str,
    filename: &str,
    samples: usize,
    sample_rate: u32,
    rest: &[FormPart<'_>],
    boundary: &str,
) -> (Vec<u8>, Vec<u8>) {
    let mut head = Vec::with_capacity(256);
    part_head(&mut head, name, Some((filename, "audio/wav")), boundary);
    head.extend_from_slice(&crate::capture::wav_header(sample_rate, (samples * 2) as u32));
    let mut tail = multipart(rest, boundary);
    tail.splice(0..0, *b"\r\n");
    (head, tail)
}

/// Endpointing limits, in milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct EndpointConfig {
    /// Audio kept from before speech starts.
    pub preroll_ms: u32,
    /// Trailing silence that ends an utterance.
    pub end_silence_ms: u32,
    /// Shorter speech is discarded as a blip.
    pub min_speech_ms: u32,
    /// Longer utterances are cut here.
    pub max_ms: u32,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self { preroll_ms: 300, end_silence_ms: 600, min_speech_ms: 300, max_ms: 30_000 }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// Voice started (useful to keep a session alive).
    SpeechStarted,
    /// A complete utterance, pre-roll included.
    Utterance(Vec<i16>),
}

#[derive(Debug)]
enum Phase {
    Waiting { preroll: VecDeque<i16> },
    InSpeech { samples: Vec<i16>, speech_ms: u32, silence_ms: u32 },
}

/// Finds utterances in a stream of frames with voice-activity flags.
#[derive(Debug)]
pub struct Endpointer {
    config: EndpointConfig,
    sample_rate: u32,
    phase: Phase,
}

impl Endpointer {
    pub fn new(config: EndpointConfig, sample_rate: u32) -> Self {
        Self { config, sample_rate, phase: Phase::Waiting { preroll: VecDeque::new() } }
    }

    /// Forgets anything collected so far.
    pub fn reset(&mut self) {
        self.phase = Phase::Waiting { preroll: VecDeque::new() };
    }

    fn ms(&self, samples: usize) -> u32 {
        (samples as u64 * 1000 / u64::from(self.sample_rate)) as u32
    }

    /// Feeds one frame; `speech` is the voice-activity decision for it.
    pub fn push(&mut self, frame: &[i16], speech: bool) -> Option<Endpoint> {
        let frame_ms = self.ms(frame.len());
        let preroll_samples = (u64::from(self.config.preroll_ms) * u64::from(self.sample_rate) / 1000) as usize;
        match &mut self.phase {
            Phase::Waiting { preroll } => {
                // Keep the pre-roll window before this frame, plus the frame itself.
                preroll.extend(frame.iter().copied());
                let excess = preroll.len().saturating_sub(preroll_samples + frame.len());
                preroll.drain(..excess);
                if speech {
                    let samples: Vec<i16> = preroll.drain(..).collect();
                    self.phase = Phase::InSpeech { samples, speech_ms: frame_ms, silence_ms: 0 };
                    return Some(Endpoint::SpeechStarted);
                }
                None
            }
            Phase::InSpeech { samples, speech_ms, silence_ms } => {
                samples.extend_from_slice(frame);
                if speech {
                    *speech_ms += frame_ms;
                    *silence_ms = 0;
                } else {
                    *silence_ms += frame_ms;
                }
                let total_ms = (samples.len() as u64 * 1000 / u64::from(self.sample_rate)) as u32;
                if *silence_ms < self.config.end_silence_ms && total_ms < self.config.max_ms {
                    return None;
                }
                let enough = *speech_ms >= self.config.min_speech_ms;
                let samples = std::mem::take(samples);
                self.reset();
                enough.then_some(Endpoint::Utterance(samples))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_canonical() {
        let w = wav(&[1, -1], 16_000);
        assert_eq!(w.len(), 48);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()), 40);
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 4);
        assert_eq!(&w[44..], &[1, 0, 0xff, 0xff]);
    }

    #[test]
    fn multipart_body() {
        let body = multipart(
            &[
                FormPart { name: "file", value: b"AB", file: Some(("u.wav", "audio/wav")) },
                FormPart { name: "model", value: b"m", file: None },
            ],
            "XYZ",
        );
        assert_eq!(
            String::from_utf8(body).unwrap(),
            "--XYZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"u.wav\"\r\nContent-Type: audio/wav\r\n\r\nAB\r\n\
             --XYZ\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n--XYZ--\r\n"
        );
    }

    #[test]
    fn a_streamed_wav_makes_the_same_body() {
        let samples: Vec<i16> = (-300..300).collect();
        let rest = [FormPart { name: "response_format", value: b"json", file: None }, FormPart { name: "model", value: b"m", file: None }];
        let audio = wav(&samples, 16_000);
        let mut parts = vec![FormPart { name: "file", value: &audio, file: Some(("utterance.wav", "audio/wav")) }];
        parts.extend(rest.iter().map(|p| FormPart { name: p.name, value: p.value, file: None }));
        let whole = multipart(&parts, "B");

        let (head, tail) = multipart_around_wav("file", "utterance.wav", samples.len(), 16_000, &rest, "B");
        let mut streamed = head;
        streamed.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        streamed.extend(tail);
        assert_eq!(streamed, whole);
    }

    /// 20 ms frames at 1 kHz (20 samples), each filled with its index.
    fn run(e: &mut Endpointer, pattern: &str) -> Vec<Endpoint> {
        let mut out = Vec::new();
        for (i, c) in pattern.chars().enumerate() {
            if let Some(ev) = e.push(&[i as i16; 20], c == 'S') {
                out.push(ev);
            }
        }
        out
    }

    fn endpointer() -> Endpointer {
        Endpointer::new(EndpointConfig { preroll_ms: 40, end_silence_ms: 60, min_speech_ms: 60, max_ms: 400 }, 1000)
    }

    #[test]
    fn finds_an_utterance_with_preroll() {
        let mut e = endpointer();
        let events = run(&mut e, "...SSSS...");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], Endpoint::SpeechStarted);
        let Endpoint::Utterance(samples) = &events[1] else { panic!() };
        // Two pre-roll frames (1, 2) with the first speech frame (3), four speech, three silence.
        assert_eq!(samples.len(), (2 + 4 + 3) * 20);
        assert_eq!(samples[0], 1);
    }

    #[test]
    fn drops_blips_and_cuts_long_speech() {
        let mut e = endpointer();
        assert_eq!(run(&mut e, "S..."), [Endpoint::SpeechStarted]);
        let mut e = endpointer();
        let events = run(&mut e, &"S".repeat(25));
        let Endpoint::Utterance(samples) = &events[1] else { panic!("{events:?}") };
        assert_eq!(samples.len(), 20 * 20);
    }
}
