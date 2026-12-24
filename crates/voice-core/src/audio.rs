//! Audio helpers for the speech API: WAV for uploads, multipart bodies, and endpointing (finding
//! where an utterance starts and ends from per-frame voice activity and loudness).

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
    /// This long without any speech, however quiet, is reported ([`Endpoint::Paused`]) before it
    /// is known to be the end.
    pub early_pause_ms: Option<u32>,
    /// Shorter speech is discarded as a blip.
    pub min_speech_ms: u32,
    /// Longer utterances are cut here.
    pub max_ms: u32,
    /// Speech this many dB quieter than the speaker's voice counts as a pause: sound from across
    /// the room shouldn't keep the microphone open after the speaker stops.
    pub quiet_db: f32,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self { preroll_ms: 300, end_silence_ms: 600, early_pause_ms: None, min_speech_ms: 300, max_ms: 30_000, quiet_db: 18.0 }
    }
}

/// How fast the speaker's voice level follows a quieter voice: it halves in this long.
const VOICE_HALF_LIFE_MS: f32 = 3000.0;

/// Where an utterance's samples go, as the endpointer finds them: memory ([`MemorySink`]) or,
/// on the device, the memory card.
pub trait Sink {
    /// Takes the utterance's next samples (`speech`: the VAD's flag for them). False when it can
    /// take no more: the utterance ends here.
    fn take(&mut self, samples: &[i16], speech: bool) -> bool;
}

/// An utterance collected in memory.
#[derive(Debug, Default)]
pub struct MemorySink(Vec<i16>);

impl MemorySink {
    pub fn into_samples(self) -> Vec<i16> {
        self.0
    }
}

impl Sink for MemorySink {
    fn take(&mut self, samples: &[i16], _speech: bool) -> bool {
        // A long utterance is close to 1 MB: when memory has no block that big, it ends here
        // rather than crashing the board.
        let room = self.0.try_reserve(samples.len()).or_else(|_| self.0.try_reserve_exact(samples.len()));
        if room.is_err() {
            return false;
        }
        self.0.extend_from_slice(samples);
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// Voice started: the pre-roll and this frame went to the sink (keeps a session alive).
    SpeechStarted,
    /// The speaker, having said enough to keep, has paused for `early_pause_ms`: perhaps the end.
    /// Once per pause; the utterance goes on.
    Paused,
    /// The utterance is over, its last frame in the sink. `keep` is false for a blip (too little
    /// speech), which is discarded.
    Ended { keep: bool, voice: VoiceStats },
}

/// What the endpointer heard in an utterance, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoiceStats {
    /// Speech at the speaker's level.
    pub voice_ms: u32,
    /// Speech too far below it, counted as pause.
    pub quiet_ms: u32,
    /// The speaker's loudest frame (RMS).
    pub level: u16,
    /// The loudest of the too-quiet speech frames (RMS).
    pub loudest_quiet: u16,
}

#[derive(Debug)]
enum Phase {
    Waiting { preroll: VecDeque<i16> },
    InSpeech {
        samples: usize,
        silence_ms: u32,
        /// How long the VAD has heard nothing (speech too quiet to be the speaker's starts it again).
        hush_ms: u32,
        /// The speaker's voice level (frame RMS), falling slowly from its peaks.
        level: f32,
        voice: VoiceStats,
    },
}

/// A frame's RMS.
fn rms(frame: &[i16]) -> f32 {
    // In integers: the device has no hardware for f64.
    let sum: i64 = frame.iter().map(|&s| i64::from(i32::from(s) * i32::from(s))).sum();
    (sum as f64 / frame.len().max(1) as f64).sqrt() as f32
}

/// Finds utterances in a stream of frames with voice-activity flags, handing their samples
/// (pre-roll included) to a [`Sink`].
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

    /// Feeds one frame; `speech` is the voice-activity decision for it. Frames of an utterance
    /// go to `sink`.
    pub fn push(&mut self, frame: &[i16], speech: bool, sink: &mut dyn Sink) -> Option<Endpoint> {
        self.step(frame, speech, sink, false)
    }

    /// Feeds one frame while the talk button is held: the utterance starts at once, speech or
    /// not, and a pause doesn't end it; only [`release`](Self::release), a full sink or `max_ms`
    /// do. The voice is measured as usual.
    pub fn push_held(&mut self, frame: &[i16], speech: bool, sink: &mut dyn Sink) -> Option<Endpoint> {
        self.step(frame, speech, sink, true)
    }

    /// The talk button was let go: ends the utterance in progress (kept if it had
    /// `min_speech_ms` of voice).
    pub fn release(&mut self) -> Option<Endpoint> {
        match self.phase {
            Phase::InSpeech { .. } => Some(self.end()),
            Phase::Waiting { .. } => None,
        }
    }

    /// Feeds a frame from just before listening opens: it can only become pre-roll. An answer
    /// given as the assistant stops talking starts before the microphone opens, and without its
    /// first sound a short one ("nope") is transcribed as nothing.
    pub fn push_ahead(&mut self, frame: &[i16]) {
        let preroll_samples = self.preroll_samples();
        if let Phase::Waiting { preroll } = &mut self.phase {
            preroll.extend(frame.iter().copied());
            let excess = preroll.len().saturating_sub(preroll_samples);
            preroll.drain(..excess);
        }
    }

    fn preroll_samples(&self) -> usize {
        (u64::from(self.config.preroll_ms) * u64::from(self.sample_rate) / 1000) as usize
    }

    fn step(&mut self, frame: &[i16], speech: bool, sink: &mut dyn Sink, held: bool) -> Option<Endpoint> {
        let frame_ms = self.ms(frame.len());
        if !speech && !held && matches!(self.phase, Phase::Waiting { .. }) {
            // Keep the pre-roll window.
            self.push_ahead(frame);
            return None;
        }
        match &mut self.phase {
            Phase::Waiting { preroll } => {
                let (a, b) = preroll.as_slices();
                let samples = a.len() + b.len() + frame.len();
                let room = sink.take(a, false) && sink.take(b, false) && sink.take(frame, speech);
                // A hold may start before the speaker does: then the first voice sets the level.
                let level = if speech { rms(frame) } else { 0.0 };
                let voice_ms = if speech { frame_ms } else { 0 };
                let voice = VoiceStats { voice_ms, level: level as u16, ..VoiceStats::default() };
                self.phase = Phase::InSpeech { samples, silence_ms: 0, hush_ms: 0, level, voice };
                if !room {
                    return Some(self.end());
                }
                Some(Endpoint::SpeechStarted)
            }
            Phase::InSpeech { samples, silence_ms, hush_ms, level, voice } => {
                let room = sink.take(frame, speech);
                *samples += frame.len();
                *level *= 0.5f32.powf(frame_ms as f32 / VOICE_HALF_LIFE_MS);
                let loudness = if speech { rms(frame) } else { 0.0 };
                let hushed_ms = if speech { 0 } else { *hush_ms };
                *hush_ms = if speech { 0 } else { *hush_ms + frame_ms };
                if speech && loudness >= *level * 10f32.powf(-self.config.quiet_db / 20.0) {
                    *level = level.max(loudness);
                    voice.level = voice.level.max(loudness as u16);
                    voice.voice_ms += frame_ms;
                    *silence_ms = 0;
                } else {
                    if speech {
                        voice.quiet_ms += frame_ms;
                        voice.loudest_quiet = voice.loudest_quiet.max(loudness as u16);
                    }
                    *silence_ms += frame_ms;
                }
                let total_ms = (*samples as u64 * 1000 / u64::from(self.sample_rate)) as u32;
                let paused = !held && *silence_ms >= self.config.end_silence_ms;
                if room && !paused && total_ms < self.config.max_ms {
                    let early = self.config.early_pause_ms.is_some_and(|ms| (hushed_ms + 1..=*hush_ms).contains(&ms));
                    let enough = voice.voice_ms >= self.config.min_speech_ms;
                    return (early && enough && !held).then_some(Endpoint::Paused);
                }
                Some(self.end())
            }
        }
    }

    /// Ends the utterance in progress.
    fn end(&mut self) -> Endpoint {
        let voice = match self.phase {
            Phase::InSpeech { voice, .. } => voice,
            Phase::Waiting { .. } => VoiceStats::default(),
        };
        self.reset();
        Endpoint::Ended { keep: voice.voice_ms >= self.config.min_speech_ms, voice }
    }
}

/// A stretch of a spooled utterance for speech to text: `len` samples from sample `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub start: u64,
    pub len: usize,
}

/// Cuts an utterance into consecutive pieces for speech to text while it is still being spoken,
/// so a long one is mostly transcribed by the time it ends. A piece ends in the middle of the
/// first pause of [`PIECE_PAUSE_MS`] once it is [`PIECE_MIN_MS`] long, or at [`PIECE_MAX_MS`]
/// regardless. Unlike the note taker's `Segmenter`, every sample belongs to a piece: nothing
/// said is left out (a stretch without speech is passed over rather than transcribed).
#[derive(Debug)]
pub struct PieceCutter {
    rate: u32,
    /// Where the current piece starts.
    start: u64,
    /// Samples seen so far.
    position: u64,
    /// Samples of pause just before `position`.
    quiet: usize,
    /// Whether the current piece has any speech.
    speech: bool,
}

pub const PIECE_MIN_MS: u32 = 20_000;
pub const PIECE_MAX_MS: u32 = 30_000;
pub const PIECE_PAUSE_MS: u32 = 300;

impl PieceCutter {
    pub fn new(rate: u32) -> Self {
        Self { rate, start: 0, position: 0, quiet: 0, speech: false }
    }

    fn samples(&self, ms: u32) -> u64 {
        u64::from(ms) * u64::from(self.rate) / 1000
    }

    /// Feeds the next `len` samples (`speech`: the VAD's flag for them); a piece when one ends.
    pub fn push(&mut self, len: usize, speech: bool) -> Option<Piece> {
        self.position += len as u64;
        if speech {
            self.quiet = 0;
            self.speech = true;
        } else {
            self.quiet += len;
        }
        let long = self.position - self.start;
        if long >= self.samples(PIECE_MAX_MS) {
            return self.cut(self.position);
        }
        if long >= self.samples(PIECE_MIN_MS) && self.quiet as u64 >= self.samples(PIECE_PAUSE_MS) && self.speech {
            // In the middle of the pause: a word is never split at a breath.
            return self.cut(self.position - self.quiet as u64 / 2);
        }
        None
    }

    /// The current piece so far, if it has any speech; it isn't cut.
    pub fn so_far(&self) -> Option<Piece> {
        self.speech.then(|| Piece { start: self.start, len: (self.position - self.start) as usize })
    }

    /// Where the last speech seen ended: what follows is pause.
    pub fn speech_end(&self) -> u64 {
        self.position - self.quiet as u64
    }

    /// The rest, at the end of the utterance.
    pub fn finish(&mut self) -> Option<Piece> {
        self.cut(self.position)
    }

    fn cut(&mut self, at: u64) -> Option<Piece> {
        let piece = Piece { start: self.start, len: (at - self.start) as usize };
        let speech = self.speech;
        self.start = at;
        // What follows the cut is the rest of the pause.
        self.quiet = (self.position - at) as usize;
        self.speech = false;
        (speech && piece.len > 0).then_some(piece)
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

    /// An endpoint event in short: "start", "kept" or "dropped".
    fn short(event: &Endpoint) -> &'static str {
        match event {
            Endpoint::SpeechStarted => "start",
            Endpoint::Paused => "paused",
            Endpoint::Ended { keep: true, .. } => "kept",
            Endpoint::Ended { keep: false, .. } => "dropped",
        }
    }

    /// 20 ms frames at 1 kHz (20 samples), each filled with its index: the events, and what
    /// went to the sink.
    fn run(e: &mut Endpointer, pattern: &str) -> (Vec<&'static str>, Vec<i16>) {
        let mut sink = MemorySink::default();
        let mut out = Vec::new();
        for (i, c) in pattern.chars().enumerate() {
            if let Some(ev) = e.push(&[i as i16; 20], c == 'S', &mut sink) {
                out.push(short(&ev));
            }
        }
        (out, sink.into_samples())
    }

    fn endpointer() -> Endpointer {
        Endpointer::new(
            EndpointConfig { preroll_ms: 40, end_silence_ms: 60, early_pause_ms: None, min_speech_ms: 60, max_ms: 400, quiet_db: 18.0 },
            1000,
        )
    }

    #[test]
    fn finds_an_utterance_with_preroll() {
        let mut e = endpointer();
        let (events, samples) = run(&mut e, "...SSSS...");
        assert_eq!(events, ["start", "kept"]);
        // Two pre-roll frames (1, 2) with the first speech frame (3), four speech, three silence.
        assert_eq!(samples.len(), (2 + 4 + 3) * 20);
        assert_eq!(samples[0], 1);
        assert_eq!(samples[samples.len() - 1], 9);
    }

    #[test]
    fn a_pause_is_reported_early_once() {
        let new = || {
            let config = EndpointConfig { end_silence_ms: 120, early_pause_ms: Some(50), ..endpointer().config };
            Endpointer::new(config, 1000)
        };
        // Each pause once (here at its third frame, 60 ms), and the end as ever.
        assert_eq!(run(&mut new(), "SSSS....SS......").0, ["start", "paused", "paused", "kept"]);
        // Not for a blip, nor for a pause that's too short.
        assert_eq!(run(&mut new(), "S......").0, ["start", "dropped"]);
        assert_eq!(run(&mut new(), "SSSS..SS......").0, ["start", "paused", "kept"]);
        // Quiet speech after the voice puts it off: it's transcribed too, so it must be in.
        let mut e = new();
        assert_eq!(speak(&mut e, 5, 4000), Some(Endpoint::SpeechStarted));
        assert_eq!(speak(&mut e, 2, 400), None);
        let events: Vec<_> = (0..4).filter_map(|_| e.push(&[0; 20], false, &mut MemorySink::default())).collect();
        assert_eq!(events.iter().map(short).collect::<Vec<_>>(), ["paused", "kept"]);
        // Nor while the button is held.
        assert_eq!(hold(&mut new(), "SSSS.....").0, ["start"]);
    }

    #[test]
    fn the_piece_so_far_leaves_the_cutter_alone() {
        let mut cutter = PieceCutter::new(1000);
        cutter.push(100, false);
        assert_eq!(cutter.so_far(), None);
        cutter.push(500, true);
        cutter.push(300, false);
        assert_eq!(cutter.so_far(), Some(Piece { start: 0, len: 900 }));
        assert_eq!(cutter.speech_end(), 600);
        cutter.push(200, false);
        assert_eq!(cutter.speech_end(), 600, "more pause isn't speech");
        cutter.push(100, true);
        assert_eq!(cutter.speech_end(), 1200);
        assert_eq!(cutter.finish(), Some(Piece { start: 0, len: 1200 }));
    }

    #[test]
    fn what_came_just_before_listening_is_the_preroll() {
        // Speech from the first frame of listening: the frames from before it opened lead it,
        // speech or not, and only the pre-roll's worth of them.
        let mut e = endpointer();
        for i in 0..5 {
            e.push_ahead(&[100 + i; 20]);
        }
        let (events, samples) = run(&mut e, "SSSS...");
        assert_eq!(events, ["start", "kept"]);
        assert_eq!(samples.len(), (2 + 4 + 3) * 20);
        assert_eq!((samples[0], samples[20], samples[40]), (103, 104, 0));
        // Mid-utterance it changes nothing, and a reset forgets it.
        let mut e = endpointer();
        e.push_ahead(&[7; 20]);
        e.reset();
        assert_eq!(run(&mut e, "SSSS...").1.len(), (4 + 3) * 20);
    }

    #[test]
    fn drops_blips_and_cuts_long_speech() {
        let mut e = endpointer();
        let (events, _) = run(&mut e, "S...");
        assert_eq!(events, ["start", "dropped"]);
        let mut e = endpointer();
        let (events, samples) = run(&mut e, &"S".repeat(20));
        assert_eq!(events, ["start", "kept"]);
        assert_eq!(samples.len(), 20 * 20);
    }

    /// Takes at most `room` samples.
    struct Small {
        room: usize,
        took: usize,
    }

    impl Sink for Small {
        fn take(&mut self, samples: &[i16], _speech: bool) -> bool {
            self.took += samples.len();
            self.took <= self.room
        }
    }

    #[test]
    fn a_full_sink_ends_the_utterance() {
        let mut e = endpointer();
        let mut sink = Small { room: 100, took: 0 };
        assert_eq!(e.push(&[0; 20], true, &mut sink), Some(Endpoint::SpeechStarted));
        let ended = (0..20).find_map(|_| e.push(&[0; 20], true, &mut sink));
        assert_eq!(ended.as_ref().map(short), Some("kept"));
        assert_eq!(sink.took, 120);
        // And it listens again: the next speech starts a new utterance.
        assert_eq!(e.push(&[0; 20], true, &mut Small { room: 100, took: 0 }), Some(Endpoint::SpeechStarted));
    }

    /// Speech frames at `amplitude` (20 ms at 1 kHz): the event at the last one, if any.
    fn speak(e: &mut Endpointer, frames: usize, amplitude: i16) -> Option<Endpoint> {
        (0..frames).filter_map(|_| e.push(&[amplitude; 20], true, &mut MemorySink::default())).last()
    }

    #[test]
    fn far_quieter_speech_is_a_pause() {
        // A voice at 4000, then speech 20 dB down (from across the room): over after 60 ms of it.
        let mut e = endpointer();
        assert_eq!(speak(&mut e, 5, 4000), Some(Endpoint::SpeechStarted));
        let ended = speak(&mut e, 3, 400);
        let voice = VoiceStats { voice_ms: 100, quiet_ms: 60, level: 4000, loudest_quiet: 400 };
        assert_eq!(ended, Some(Endpoint::Ended { keep: true, voice }));
    }

    #[test]
    fn a_softer_voice_still_counts() {
        // 12 dB down is within the margin: it keeps the utterance going until a real pause.
        let mut e = endpointer();
        assert_eq!(speak(&mut e, 5, 4000), Some(Endpoint::SpeechStarted));
        assert_eq!(speak(&mut e, 10, 1000), None);
        let ended = (0..3).find_map(|_| e.push(&[0; 20], false, &mut MemorySink::default()));
        let voice = VoiceStats { voice_ms: 300, quiet_ms: 0, level: 4000, loudest_quiet: 0 };
        assert_eq!(ended, Some(Endpoint::Ended { keep: true, voice }));
    }

    /// Frames held (`S` speech at 4000, `.` silence; 20 ms at 1 kHz): the events, and what went
    /// to the sink.
    fn hold(e: &mut Endpointer, pattern: &str) -> (Vec<&'static str>, usize) {
        let mut sink = MemorySink::default();
        let events = pattern
            .chars()
            .filter_map(|c| e.push_held(&[if c == 'S' { 4000 } else { 0 }; 20], c == 'S', &mut sink))
            .map(|event| short(&event))
            .collect();
        (events, sink.into_samples().len())
    }

    #[test]
    fn a_held_utterance_ignores_pauses() {
        let mut e = endpointer();
        let (events, samples) = hold(&mut e, "SSS.........SSS");
        assert_eq!(events, ["start"], "a pause five times end_silence_ms didn't end it");
        assert_eq!(samples, 15 * 20, "every frame went to the sink");
        assert_eq!(e.release().as_ref().map(short), Some("kept"));
        assert_eq!(e.release(), None, "nothing left to release");
    }

    #[test]
    fn a_hold_starts_without_speech() {
        let mut e = endpointer();
        let (events, _) = hold(&mut e, "....SSSS");
        assert_eq!(events, ["start"]);
        let voice = VoiceStats { voice_ms: 80, quiet_ms: 0, level: 4000, loudest_quiet: 0 };
        assert_eq!(e.release(), Some(Endpoint::Ended { keep: true, voice }));
    }

    #[test]
    fn releasing_with_nothing_said_drops_it() {
        let mut e = endpointer();
        assert_eq!(hold(&mut e, "......").0, ["start"]);
        assert_eq!(e.release().as_ref().map(short), Some("dropped"));
    }

    #[test]
    fn a_hold_still_ends_at_max() {
        // max_ms is 400: the 20th frame ends it (the device then stops listening: half duplex).
        let mut e = endpointer();
        let (events, _) = hold(&mut e, &"S".repeat(20));
        assert_eq!(events, ["start", "kept"]);
    }

    #[test]
    fn release_while_waiting_is_nothing() {
        let mut e = endpointer();
        assert_eq!(e.release(), None);
        run(&mut e, "...");
        assert_eq!(e.release(), None);
    }

    /// Feeds the cutter frames of 100 samples at 1 kHz (100 ms) from a pattern ('S' speech,
    /// '.' pause): the pieces, the last from `finish`.
    fn cut(pattern: &str) -> Vec<Piece> {
        let mut cutter = PieceCutter::new(1000);
        let mut pieces: Vec<Piece> = pattern.chars().filter_map(|c| cutter.push(100, c == 'S')).collect();
        pieces.extend(cutter.finish());
        pieces
    }

    #[test]
    fn a_short_utterance_is_one_piece() {
        assert_eq!(cut(&"S".repeat(100)), [Piece { start: 0, len: 10_000 }]);
    }

    #[test]
    fn pieces_end_in_the_middle_of_a_pause_once_long_enough() {
        // 21 s of speech, a 400 ms pause, 5 s more: cut once the pause is 300 ms, in its middle.
        let pattern = format!("{}....{}", "S".repeat(210), "S".repeat(50));
        assert_eq!(cut(&pattern), [Piece { start: 0, len: 21_150 }, Piece { start: 21_150, len: 5_250 }]);
        // A pause before 20 s doesn't cut.
        let pattern = format!("{}....{}", "S".repeat(100), "S".repeat(50));
        assert_eq!(cut(&pattern), [Piece { start: 0, len: 15_400 }]);
    }

    #[test]
    fn pieces_are_cut_at_the_longest_and_cover_everything() {
        let pieces = cut(&"S".repeat(700));
        assert_eq!(pieces, [Piece { start: 0, len: 30_000 }, Piece { start: 30_000, len: 30_000 }, Piece { start: 60_000, len: 10_000 }]);
        // Each piece starts where the last ended.
        let pattern = format!("{}...{}.....{}", "S".repeat(230), "S".repeat(290), "S".repeat(40));
        let pieces = cut(&pattern);
        for pair in pieces.windows(2) {
            assert_eq!(pair[0].start + pair[0].len as u64, pair[1].start);
        }
        let last = pieces[pieces.len() - 1];
        assert_eq!(last.start + last.len as u64, pattern.len() as u64 * 100);
    }

    #[test]
    fn a_tail_without_speech_is_passed_over() {
        // 25 s of speech, then 2 s of quiet: one piece, cut in the pause; the quiet rest is no piece.
        let pattern = format!("{}{}", "S".repeat(250), ".".repeat(20));
        assert_eq!(cut(&pattern), [Piece { start: 0, len: 25_150 }]);
    }
}
