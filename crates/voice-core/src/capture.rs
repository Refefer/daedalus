//! Long captures (meetings): what a recording's metadata says, and how the note taker cuts a
//! continuous stream into pieces for speech-to-text.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::web::RecordingId;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

/// The order sessions are listed in, from their ids alone (no `meta.json` read): newest first.
/// An id made from the clock (`YYYYMMDD-HHMMSS`, then `-n` for a name already taken) is the local
/// time it started, so these sort by that time and then by `n`, a higher `n` being later. Ids made
/// without a clock (`boot-…`) can't be dated: they come after all the others, in name order.
///
/// The time is local, so across a fall-back hour or a change of time zone the order can differ
/// from the order the sessions really started in.
pub fn newest_first(a: &RecordingId, b: &RecordingId) -> Ordering {
    /// (dated, the time part, the suffix): compared the other way round for newest first.
    fn key(id: &RecordingId) -> (bool, &str, u32) {
        let text = id.as_str();
        let dated = text.len() >= 15
            && text.as_bytes()[..15].iter().enumerate().all(|(i, b)| if i == 8 { *b == b'-' } else { b.is_ascii_digit() });
        if !dated {
            return (false, text, 0);
        }
        let suffix = text[15..].strip_prefix('-').and_then(|n| n.parse().ok()).unwrap_or(0);
        (true, &text[..15], suffix)
    }
    let (a, b) = (key(a), key(b));
    match (a.0, b.0) {
        (true, true) => b.1.cmp(a.1).then(b.2.cmp(&a.2)),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        // Undated: by name, so the order is at least the same every time.
        (false, false) => a.1.cmp(b.1),
    }
}

/// Where a page of sessions starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageFrom {
    /// The newest.
    Newest,
    /// The first session after this one in [`newest_first`] order, whether or not it still
    /// exists, so sessions added or removed meanwhile never shift the pages that follow.
    OlderThan(RecordingId),
    /// After skipping this many of the sessions the page lists (the assistant's `offset`).
    Skip(usize),
}

/// A page of sessions: positions in the sorted ids, and where the next page starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Paged {
    pub indices: Vec<usize>,
    /// The last session listed, when another one after it would be listed too: the next page
    /// is [`PageFrom::OlderThan`] it. `None` when this page reaches the oldest.
    pub older: Option<RecordingId>,
}

/// At most `limit` (at least 1) of `sorted` (in [`newest_first`] order) that `matches` takes,
/// from `from`. `matches` is asked only about the ids walked over: the ones skipped, the ones
/// listed, and one more to know whether the page is the last.
pub fn page(sorted: &[RecordingId], from: &PageFrom, limit: usize, mut matches: impl FnMut(&RecordingId) -> bool) -> Paged {
    let limit = limit.max(1);
    let (start, mut skip) = match from {
        PageFrom::Newest => (0, 0),
        PageFrom::OlderThan(id) => (sorted.partition_point(|s| newest_first(s, id) != Ordering::Greater), 0),
        PageFrom::Skip(n) => (0, *n),
    };
    let mut out = Paged::default();
    for (i, id) in sorted.iter().enumerate().skip(start) {
        if !matches(id) {
            continue;
        }
        if skip > 0 {
            skip -= 1;
        } else if out.indices.len() < limit {
            out.indices.push(i);
        } else {
            out.older = out.indices.last().map(|&last| sorted[last].clone());
            break;
        }
    }
    out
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

    fn ids(names: &[&str]) -> Vec<RecordingId> {
        names.iter().map(|n| RecordingId::parse(n).unwrap()).collect()
    }

    #[test]
    fn ids_sort_newest_first() {
        let mut sorted = ids(&[
            "20261101-090000",
            "boot-12-340",
            "20261210-140000",
            "20261210-140000-10",
            "boot-3-9",
            "20261120-160000",
            "20261210-140000-2",
            "20261210-140000-9",
        ]);
        sorted.sort_by(newest_first);
        let names: Vec<&str> = sorted.iter().map(RecordingId::as_str).collect();
        assert_eq!(
            names,
            [
                "20261210-140000-10",
                "20261210-140000-9",
                "20261210-140000-2",
                "20261210-140000",
                "20261120-160000",
                "20261101-090000",
                "boot-12-340",
                "boot-3-9"
            ],
            "by time, then by suffix as a number; undated after, by name"
        );
    }

    /// Ten sessions, newest first; the odd ones have notes.
    fn ten() -> Vec<RecordingId> {
        let mut all: Vec<RecordingId> = (0..10).map(|i| RecordingId::from_time(2026, 12, 10 + i, 9, 0, 0)).collect();
        all.sort_by(newest_first);
        all
    }

    fn day(id: &RecordingId) -> u32 {
        id.as_str()[6..8].parse().unwrap()
    }

    fn days(all: &[RecordingId], p: &Paged) -> Vec<u32> {
        p.indices.iter().map(|&i| day(&all[i])).collect()
    }

    #[test]
    fn pages_follow_on_from_the_last_one() {
        let all = ten();
        let first = page(&all, &PageFrom::Newest, 4, |_| true);
        assert_eq!(days(&all, &first), [19, 18, 17, 16]);
        let second = page(&all, &PageFrom::OlderThan(first.older.clone().unwrap()), 4, |_| true);
        assert_eq!(days(&all, &second), [15, 14, 13, 12]);
        let last = page(&all, &PageFrom::OlderThan(second.older.clone().unwrap()), 4, |_| true);
        assert_eq!(days(&all, &last), [11, 10]);
        assert_eq!(last.older, None, "the oldest page says so");
        // Exactly at the end: no page after it.
        let exact = page(&all, &PageFrom::OlderThan(all[5].clone()), 4, |_| true);
        assert_eq!((days(&all, &exact), exact.older), (vec![13, 12, 11, 10], None));
    }

    #[test]
    fn a_page_skips_what_the_filter_leaves_out() {
        let all = ten();
        let odd = |id: &RecordingId| day(id) % 2 == 1;
        let first = page(&all, &PageFrom::Newest, 2, odd);
        assert_eq!(days(&all, &first), [19, 17]);
        let next = page(&all, &PageFrom::OlderThan(first.older.unwrap()), 2, odd);
        assert_eq!(days(&all, &next), [15, 13]);
        let last = page(&all, &PageFrom::OlderThan(next.older.unwrap()), 2, odd);
        assert_eq!((days(&all, &last), last.older), (vec![11], None));
        // Skipping counts only what the filter takes.
        assert_eq!(days(&all, &page(&all, &PageFrom::Skip(2), 2, odd)), [15, 13]);
        assert_eq!(page(&all, &PageFrom::Skip(9), 2, odd), Paged::default());
    }

    #[test]
    fn a_cursor_that_is_gone_still_finds_its_place() {
        let mut all = ten();
        let cursor = all.remove(3); // day 16, deleted after the first page was shown
        let next = page(&all, &PageFrom::OlderThan(cursor), 3, |_| true);
        assert_eq!(days(&all, &next), [15, 14, 13]);
        // A session added meanwhile, newer than everything, doesn't shift the older pages.
        all.insert(0, RecordingId::from_time(2026, 12, 25, 9, 0, 0));
        let again = page(&all, &PageFrom::OlderThan(RecordingId::from_time(2026, 12, 16, 9, 0, 0)), 3, |_| true);
        assert_eq!(days(&all, &again), [15, 14, 13]);
    }

    #[test]
    fn empty_and_odd_requests() {
        assert_eq!(page(&[], &PageFrom::Newest, 5, |_| true), Paged::default());
        let all = ten();
        assert_eq!(page(&all, &PageFrom::Newest, 0, |_| true).indices.len(), 1, "a page lists at least one");
        assert_eq!(page(&all, &PageFrom::Newest, 5, |_| false), Paged::default());
        let mut asked = 0;
        page(&all, &PageFrom::Newest, 3, |_| {
            asked += 1;
            true
        });
        assert_eq!(asked, 4, "the page's sessions and one more, never the rest");
    }
}
