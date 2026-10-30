//! Pieces of the device's web server that face untrusted requests: the access token, the
//! `Authorization` header, recording names used in paths, and `Range` headers.

use std::fmt;

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The web page's access token: 20 base32 characters (100 random bits). Shown on the device;
/// compared in constant time.
#[derive(Clone, PartialEq, Eq)]
pub struct Token([u8; Token::LEN]);

impl Token {
    pub const LEN: usize = 20;

    /// A token from 13 random bytes (the last 4 bits are unused).
    pub fn from_random(bytes: [u8; 13]) -> Token {
        let mut bits: u128 = 0;
        for b in bytes {
            bits = bits << 8 | u128::from(b);
        }
        bits >>= 4; // 100 bits
        let mut out = [0u8; Self::LEN];
        for (i, c) in out.iter_mut().enumerate() {
            *c = BASE32[((bits >> (5 * (Self::LEN - 1 - i))) & 31) as usize];
        }
        Token(out)
    }

    /// Reads a token as typed or stored: case-insensitive, dashes and spaces ignored.
    pub fn parse(text: &str) -> Option<Token> {
        let mut out = [0u8; Self::LEN];
        let mut n = 0;
        for c in text.bytes().filter(|c| !matches!(c, b'-' | b' ')) {
            let c = c.to_ascii_uppercase();
            if n == Self::LEN || !BASE32.contains(&c) {
                return None;
            }
            out[n] = c;
            n += 1;
        }
        (n == Self::LEN).then_some(Token(out))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("base32 is ASCII")
    }

    /// Groups of four for reading off the screen: `ABCD-EFGH-…`.
    pub fn grouped(&self) -> String {
        self.0.chunks(4).map(|g| std::str::from_utf8(g).expect("ASCII")).collect::<Vec<_>>().join("-")
    }

    /// Whether `presented` is this token, in time independent of where they differ.
    pub fn matches(&self, presented: &str) -> bool {
        let Some(other) = Token::parse(presented) else { return false };
        self.0.iter().zip(other.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

/// The credentials of an `Authorization: Bearer …` header.
pub fn bearer(header: &str) -> Option<&str> {
    let (scheme, credentials) = header.trim().split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| credentials.trim())
}

/// A recording's name, which is also its directory: 1–40 characters of `0-9 A-Z a-z -`, not
/// starting with `-`. Nothing else can reach a file path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordingId(String);

impl RecordingId {
    pub fn parse(text: &str) -> Option<RecordingId> {
        let ok = (1..=40).contains(&text.len())
            && !text.starts_with('-')
            && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        ok.then(|| RecordingId(text.to_owned()))
    }

    /// `YYYYMMDD-HHMMSS` from local time.
    pub fn from_time(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> RecordingId {
        RecordingId(format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"))
    }

    /// For when the clock isn't set: `boot-<boot count>-<seconds since boot>`.
    pub fn from_uptime(boot: u32, seconds: u64) -> RecordingId {
        RecordingId(format!("boot-{boot}-{seconds}"))
    }

    /// The same id with `-<n>` appended, for a name already taken.
    pub fn with_suffix(&self, n: u32) -> RecordingId {
        RecordingId(format!("{}-{n}", self.0))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a `Range` header asks of a body of `len` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeRequest {
    /// No (usable) range: the whole body.
    Full,
    /// Bytes `start..=end`.
    Part { start: u64, end: u64 },
    /// A range that lies outside the body (416).
    Unsatisfiable,
}

/// Parses a single-range `Range` header (`bytes=a-b`, `bytes=a-`, `bytes=-n`); anything else,
/// including multiple ranges, gets the whole body.
pub fn parse_range(header: Option<&str>, len: u64) -> RangeRequest {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else { return RangeRequest::Full };
    if spec.contains(',') {
        return RangeRequest::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return RangeRequest::Full };
    let number = |s: &str| s.trim().parse::<u64>().ok();
    let (start, end) = match (a.trim().is_empty(), b.trim().is_empty()) {
        (false, true) => match number(a) {
            Some(start) => (start, len.saturating_sub(1)),
            None => return RangeRequest::Full,
        },
        (false, false) => match (number(a), number(b)) {
            (Some(start), Some(end)) if start <= end => (start, end.min(len.saturating_sub(1))),
            _ => return RangeRequest::Full,
        },
        (true, false) => match number(b) {
            Some(0) => return RangeRequest::Unsatisfiable,
            Some(n) => (len.saturating_sub(n), len.saturating_sub(1)),
            None => return RangeRequest::Full,
        },
        (true, true) => return RangeRequest::Full,
    };
    if len == 0 || start >= len { RangeRequest::Unsatisfiable } else { RangeRequest::Part { start, end } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_and_compare() {
        let t = Token::from_random([0xff; 13]);
        assert_eq!(t.as_str(), "77777777777777777777");
        let t = Token::from_random([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
        assert_eq!(t.as_str().len(), 20);
        assert_eq!(Token::parse(&t.grouped()).unwrap(), t);
        assert!(t.matches(&t.as_str().to_lowercase()));
        assert!(!t.matches("AAAAAAAAAAAAAAAAAAAA"));
        assert!(!t.matches(&t.as_str()[..19]));
        assert!(Token::parse("AAAAAAAAAAAAAAAAAAA1").is_none(), "1 isn't base32");
        assert!(Token::parse("AAAAAAAAAAAAAAAAAAAAA").is_none(), "too long");
        assert_eq!(format!("{t:?}"), "Token(***)");
    }

    #[test]
    fn reads_bearer_headers() {
        assert_eq!(bearer("Bearer abc"), Some("abc"));
        assert_eq!(bearer("bearer  abc "), Some("abc"));
        assert_eq!(bearer("Basic abc"), None);
        assert_eq!(bearer("Bearer"), None);
    }

    #[test]
    fn recording_ids_cannot_reach_other_paths() {
        assert!(RecordingId::parse("20261030-142000").is_some());
        assert!(RecordingId::parse("boot-3-1200-2").is_some());
        for bad in ["", "../x", "a/b", "-x", "a.b", "a b", &"x".repeat(41)] {
            assert!(RecordingId::parse(bad).is_none(), "{bad:?}");
        }
        assert_eq!(RecordingId::from_time(2026, 10, 30, 14, 5, 9).as_str(), "20261030-140509");
        assert_eq!(RecordingId::from_uptime(3, 1200).with_suffix(2).as_str(), "boot-3-1200-2");
    }

    #[test]
    fn parses_ranges() {
        use RangeRequest::*;
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Part { start: 0, end: 9 });
        assert_eq!(parse_range(Some("bytes=90-"), 100), Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=-10"), 100), Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=-500"), 100), Part { start: 0, end: 99 });
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-1"), 100), Full);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Full);
        assert_eq!(parse_range(Some("items=0-1"), 100), Full);
    }
}
