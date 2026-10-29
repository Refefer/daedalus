//! Turning a streamed LLM reply into speakable sentences.

use crate::protocol::Emotion;

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

/// Removes `<think>…</think>` blocks from a token stream, even when tags are split
/// across chunks.
#[derive(Debug, Default)]
pub struct ThinkFilter {
    pending: String,
    inside: bool,
}

impl ThinkFilter {
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            let tag = if self.inside { THINK_CLOSE } else { THINK_OPEN };
            if let Some(i) = self.pending.find(tag) {
                if !self.inside {
                    out.push_str(&self.pending[..i]);
                }
                self.pending.drain(..i + tag.len());
                self.inside = !self.inside;
                continue;
            }
            // Hold back a trailing fragment that could be the start of the tag.
            let keep = partial_suffix_len(&self.pending, tag);
            let cut = self.pending.len() - keep;
            if !self.inside {
                out.push_str(&self.pending[..cut]);
            }
            self.pending.drain(..cut);
            return out;
        }
    }

    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        if self.inside { String::new() } else { rest }
    }
}

/// Length of the longest suffix of `s` that is a proper prefix of `tag`.
fn partial_suffix_len(s: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&n| s.len() >= n && s.is_char_boundary(s.len() - n) && tag.starts_with(&s[s.len() - n..]))
        .unwrap_or(0)
}

const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "st", "sr", "jr", "vs", "etc", "e.g", "i.e", "prof", "inc", "ltd",
    "co", "no", "approx", "dept", "est", "fig", "mt", "jan", "feb", "mar", "apr", "jun", "jul",
    "aug", "sep", "sept", "oct", "nov", "dec", "a.m", "p.m", "u.s",
];

const FIRST_CHUNK_MIN: usize = 25;
/// The first chunk is cut at a soft break or a space by this length, so speech starts before a
/// long opening sentence is finished.
const FIRST_CHUNK_MAX: usize = 100;
const MAX_CHUNK: usize = 220;

/// Splits streamed text into sentences for TTS.
#[derive(Debug, Default)]
pub struct SentenceSplitter {
    buf: String,
    emitted_any: bool,
}

impl SentenceSplitter {
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.buf.push_str(text);
        let mut out = Vec::new();
        while let Some(end) = self.next_boundary() {
            let sentence: String = self.buf.drain(..end).collect();
            let sentence = sentence.trim();
            if !sentence.is_empty() {
                out.push(sentence.to_string());
                self.emitted_any = true;
            }
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        let rest = rest.trim();
        (!rest.is_empty()).then(|| rest.to_string())
    }

    /// Byte index just past the next complete chunk, if one is available.
    fn next_boundary(&self) -> Option<usize> {
        let chars: Vec<(usize, char)> = self.buf.char_indices().collect();
        let mut soft: Option<usize> = None;
        for (k, &(i, c)) in chars.iter().enumerate() {
            let next = chars.get(k + 1).map(|&(_, n)| n);
            if c == '\n' {
                return Some(i + 1);
            }
            if matches!(c, '.' | '!' | '?' | '…') {
                // Skip closing quotes/brackets right after the punctuation.
                let mut j = k + 1;
                while chars.get(j).is_some_and(|&(_, q)| matches!(q, '"' | '\'' | ')' | '”' | '’' | ']')) {
                    j += 1;
                }
                match chars.get(j) {
                    None => return None, // wait for more text to see what follows
                    Some(&(end, w)) if w.is_whitespace() => {
                        if c == '.' && self.is_abbreviation(i) {
                            continue;
                        }
                        return Some(end);
                    }
                    _ => {}
                }
            }
            // Soft breaks: , ; : and dashes, followed by a space.
            if matches!(c, ',' | ';' | ':' | '—' | '–') && next.is_some_and(char::is_whitespace) {
                soft = Some(i + c.len_utf8());
                if !self.emitted_any && i >= FIRST_CHUNK_MIN {
                    return soft;
                }
            }
            if i >= if self.emitted_any { MAX_CHUNK } else { FIRST_CHUNK_MAX } {
                if let Some(s) = soft {
                    return Some(s);
                }
                return self.buf[..i].rfind(' ').map(|s| s + 1);
            }
        }
        None
    }

    /// Whether the '.' at byte `dot` ends an abbreviation or an initial rather than a sentence.
    fn is_abbreviation(&self, dot: usize) -> bool {
        let before = &self.buf[..dot];
        let word = before
            .rsplit(|c: char| c.is_whitespace() || c == '(' || c == '"')
            .next()
            .unwrap_or("");
        let lower = word.to_lowercase();
        if ABBREVIATIONS.contains(&lower.as_str()) {
            return true;
        }
        // Single capital letter initials such as "J. R. R."
        let mut cs = word.chars();
        matches!((cs.next(), cs.next()), (Some(c), None) if c.is_uppercase())
    }
}

/// Text ready for TTS plus an emotion suggested by a leading emoji.
#[derive(Debug, Clone, PartialEq)]
pub struct Speakable {
    pub text: String,
    pub emotion: Option<Emotion>,
}

/// Strip markdown, URLs and emoji. Returns `None` when nothing speakable remains.
pub fn clean_for_speech(raw: &str) -> Option<Speakable> {
    let trimmed = raw.trim_start();
    let emotion = trimmed.chars().next().and_then(emoji_emotion);

    let mut text = strip_markdown_links(trimmed);
    text = text
        .split_whitespace()
        .map(|w| if w.starts_with("http://") || w.starts_with("https://") || w.starts_with("www.") { "a link" } else { w })
        .collect::<Vec<_>>()
        .join(" ");
    let text = strip_line_markers(&text);
    let text: String = text
        .chars()
        .filter(|&c| !is_emoji(c) && !matches!(c, '*' | '_' | '`' | '#' | '~' | '|' | '>'))
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");

    text.chars().any(char::is_alphanumeric).then_some(Speakable { text, emotion })
}

/// `[label](url)` → `label`.
fn strip_markdown_links(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let Some(close_rel) = rest[open..].find("](") else { break };
        let close = open + close_rel;
        let Some(paren_rel) = rest[close..].find(')') else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..close]);
        rest = &rest[close + paren_rel + 1..];
    }
    out.push_str(rest);
    out
}

/// Drop list bullets and numbering at the start of the chunk.
fn strip_line_markers(s: &str) -> String {
    let t = s.trim_start();
    let t = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("• ")).unwrap_or(t);
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && t[digits..].starts_with(". ") && t.len() > digits + 2 {
        // Only a list marker when it's followed by a word, not "1. 5 million".
        let after = &t[digits + 2..];
        if after.chars().next().is_some_and(char::is_alphabetic) {
            return after.to_string();
        }
    }
    t.to_string()
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
}

fn emoji_emotion(c: char) -> Option<Emotion> {
    use Emotion::*;
    Some(match c {
        '😀' | '😃' | '😄' | '😁' | '🙂' | '😊' | '☺' => Happy,
        '😂' | '🤣' => Laughing,
        '😆' | '😹' => Funny,
        '😢' | '😞' | '😔' | '🙁' | '☹' => Sad,
        '😠' | '😡' | '🤬' => Angry,
        '😭' => Crying,
        '😍' | '🥰' | '❤' | '💕' => Loving,
        '😳' => Embarrassed,
        '😮' | '😯' | '😲' => Surprised,
        '😱' => Shocked,
        '🤔' => Thinking,
        '😉' => Winking,
        '😎' => Cool,
        '😌' => Relaxed,
        '😋' => Delicious,
        '😘' | '😚' => Kissy,
        '😏' => Confident,
        '😴' => Sleepy,
        '🤪' | '😜' | '😝' => Silly,
        '😕' | '🤨' => Confused,
        _ => return None,
    })
}

/// Normalized form used to compare transcripts against the ignore list.
pub fn normalize_transcript(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn think(chunks: &[&str]) -> String {
        let mut f = ThinkFilter::default();
        let mut out: String = chunks.iter().map(|c| f.push(c)).collect();
        out.push_str(&f.finish());
        out
    }

    #[test]
    fn think_blocks_are_removed_across_chunks() {
        assert_eq!(think(&["Hello"]), "Hello");
        assert_eq!(think(&["<think>plan</think>Hi there"]), "Hi there");
        assert_eq!(think(&["<thi", "nk>pl", "an</th", "ink>", "Answer"]), "Answer");
        assert_eq!(think(&["a <", "b"]), "a <b");
        assert_eq!(think(&["<think>never closed"]), "");
        assert_eq!(think(&["x<think>y</think>z<think>w</think>!"]), "xz!");
    }

    fn split(chunks: &[&str]) -> Vec<String> {
        let mut s = SentenceSplitter::default();
        let mut out: Vec<String> = chunks.iter().flat_map(|c| s.push(c)).collect();
        out.extend(s.finish());
        out
    }

    #[test]
    fn splits_on_sentence_punctuation() {
        assert_eq!(split(&["Hi. How are", " you? Fine!"]), ["Hi.", "How are you?", "Fine!"]);
    }

    #[test]
    fn decimals_abbreviations_and_initials_do_not_split() {
        assert_eq!(
            split(&["It costs 3.50 dollars. Dr. Smith and J. R. R. Tolkien met on Oct. 5th. Done"]),
            ["It costs 3.50 dollars.", "Dr. Smith and J. R. R. Tolkien met on Oct. 5th.", "Done"]
        );
    }

    #[test]
    fn waits_for_what_follows_the_punctuation() {
        let mut s = SentenceSplitter::default();
        assert!(s.push("Version 2.").is_empty());
        assert!(s.push("5 is out").is_empty());
        assert_eq!(s.finish().unwrap(), "Version 2.5 is out");
    }

    #[test]
    fn quotes_after_punctuation_stay_with_the_sentence() {
        assert_eq!(split(&["He said \"stop.\" Then left."]), ["He said \"stop.\"", "Then left."]);
    }

    #[test]
    fn first_chunk_may_split_early_at_a_comma() {
        let out = split(&["Well, that depends on a number of things, mostly the weather, honestly."]);
        assert_eq!(out[0], "Well, that depends on a number of things,");
        assert_eq!(out[1], "mostly the weather, honestly.");
    }

    #[test]
    fn the_first_chunk_is_cut_early() {
        let dashed = split(&["I wrote that one from my own knowledge — it's a classic method. Enjoy."]);
        assert_eq!(dashed[0], "I wrote that one from my own knowledge —");
        let run_on = split(&[
            "I wrote that one from my own knowledge rather than pulling it from a specific website because it is a classic method that most cooks know well. Next.",
        ]);
        assert!(run_on.len() >= 3, "{run_on:?}");
        assert!(run_on[0].len() <= 100, "{run_on:?}");
        assert!(run_on[1].len() > 30, "{run_on:?}");
    }

    #[test]
    fn newlines_split_and_long_runs_are_capped() {
        assert_eq!(split(&["One\nTwo"]), ["One", "Two"]);
        let long = "word ".repeat(80);
        let out = split(&[long.as_str()]);
        assert!(out.len() > 1);
        assert!(out.iter().all(|s| s.len() <= MAX_CHUNK + 1), "{out:?}");
    }

    #[test]
    fn cleanup_removes_markdown_urls_and_emoji() {
        let s = clean_for_speech("😀 **Sure!** See [the docs](https://x.y) or https://example.com 🎉").unwrap();
        assert_eq!(s.text, "Sure! See the docs or a link");
        assert_eq!(s.emotion, Some(Emotion::Happy));
        assert_eq!(clean_for_speech("- First item").unwrap().text, "First item");
        assert_eq!(clean_for_speech("2. Second item").unwrap().text, "Second item");
        assert_eq!(clean_for_speech("1. 5 million").unwrap().text, "1. 5 million");
        assert_eq!(clean_for_speech("### Heading").unwrap().text, "Heading");
        assert!(clean_for_speech("🎉 ...").is_none());
        assert_eq!(clean_for_speech("Plain.").unwrap().emotion, None);
    }

    #[test]
    fn transcripts_normalize_for_comparison() {
        assert_eq!(normalize_transcript("  Um... "), "um");
        assert_eq!(normalize_transcript("What's the TIME?"), "whats the time");
    }
}
