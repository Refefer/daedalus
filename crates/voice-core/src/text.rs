//! Turning a streamed LLM reply into speakable sentences: drop `<think>` blocks, split into
//! sentences (the first one early, so speech starts sooner), and clean each for speech.
//! Ported from xzl's `text.rs` (same rules and test cases), without its emoji-to-emotion mapping.

use serde_json::{Map, Value};

use crate::chat::ToolCall;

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

/// Tool calls the model wrote into its reply as text instead of as structured calls (some
/// models do this when the server's tool-call parser misses them): Qwen's
/// `<tool_call>{"name": …, "arguments": {…}}</tool_call>` and
/// `<tool_call><function=name><parameter=key>value</parameter></function></tool_call>`.
/// They're taken out of the text (so they're never spoken) and returned as calls.
#[derive(Debug, Default)]
pub struct TextToolCalls {
    pending: String,
    /// The closing tag of the call being collected.
    inside: Option<&'static str>,
    call: String,
    calls: Vec<ToolCall>,
    /// Calls that didn't parse (the start of each), for the log.
    pub unparsed: Vec<String>,
}

/// Openers and their closers. A `<function=…>` outside a `<tool_call>` counts too, and so does
/// a lone `<parameter=…>` (a piece of a call the server half parsed: dropped, as it won't parse).
const CALL_TAGS: [(&str, &str); 3] =
    [("<tool_call>", "</tool_call>"), ("<function=", "</function>"), ("<parameter=", "</parameter>")];
/// Closers left over from calls the server parsed (or half parsed): never text.
const STRAY_TAGS: [&str; 3] = ["</tool_call>", "</function>", "</parameter>"];
/// A call longer than this is given up on (its text is dropped, not spoken).
const MAX_CALL_TEXT: usize = 16 * 1024;

impl TextToolCalls {
    /// The text with any tool calls taken out.
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            match self.inside {
                Some(close) => {
                    if let Some(i) = self.pending.find(close) {
                        self.call.push_str(&self.pending[..i + close.len()]);
                        self.pending.drain(..i + close.len());
                        self.inside = None;
                        self.end_call();
                        continue;
                    }
                    let keep = partial_suffix_len(&self.pending, close);
                    let cut = self.pending.len() - keep;
                    if self.call.len() < MAX_CALL_TEXT {
                        self.call.push_str(&self.pending[..cut]);
                    }
                    self.pending.drain(..cut);
                    return out;
                }
                None => {
                    let next = CALL_TAGS.iter().filter_map(|&(open, close)| self.pending.find(open).map(|i| (i, open, close))).min();
                    if let Some((i, open, close)) = next {
                        out.push_str(&self.pending[..i]);
                        self.pending.drain(..i);
                        // `<function=` is part of the call; `<tool_call>` is only its wrapper.
                        if open == "<tool_call>" {
                            self.pending.drain(..open.len());
                        }
                        self.inside = Some(close);
                        continue;
                    }
                    let keep = CALL_TAGS
                        .iter()
                        .map(|(open, _)| *open)
                        .chain(STRAY_TAGS)
                        .map(|tag| partial_suffix_len(&self.pending, tag))
                        .max()
                        .unwrap_or(0);
                    let cut = self.pending.len() - keep;
                    out.push_str(&self.pending[..cut]);
                    self.pending.drain(..cut);
                    for tag in STRAY_TAGS {
                        if out.contains(tag) {
                            out = out.replace(tag, "");
                        }
                    }
                    return out;
                }
            }
        }
    }

    /// The rest of the text, and the calls found. An unfinished call is still tried.
    pub fn finish(&mut self) -> (String, Vec<ToolCall>) {
        let mut rest = std::mem::take(&mut self.pending);
        for tag in STRAY_TAGS {
            rest = rest.replace(tag, "");
        }
        let text = if self.inside.take().is_some() {
            self.call.push_str(&rest);
            self.end_call();
            String::new()
        } else {
            rest
        };
        (text, std::mem::take(&mut self.calls))
    }

    fn end_call(&mut self) {
        let call = std::mem::take(&mut self.call);
        let body = call.trim().trim_end_matches("</tool_call>").trim();
        match parse_text_call(body) {
            Some((name, arguments)) => {
                let id = format!("text_call_{}", self.calls.len());
                self.calls.push(ToolCall { id, name, arguments });
            }
            None => self.unparsed.push(body.chars().take(200).collect()),
        }
    }
}

/// `(name, arguments as JSON text)` from a call's text, in either format.
fn parse_text_call(body: &str) -> Option<(String, String)> {
    if body.starts_with('{') {
        let value: Value = serde_json::from_str(body).ok()?;
        let name = value.get("name")?.as_str()?.trim().to_owned();
        let arguments = match value.get("arguments").or_else(|| value.get("parameters")) {
            Some(Value::String(s)) => s.clone(),
            Some(v @ Value::Object(_)) => v.to_string(),
            _ => "{}".into(),
        };
        return (!name.is_empty()).then_some((name, arguments));
    }
    let rest = body.strip_prefix("<function=")?;
    let end = rest.find('>')?;
    let name = rest[..end].trim().to_owned();
    let mut rest = &rest[end + 1..];
    let mut arguments = Map::new();
    while let Some(start) = rest.find("<parameter=") {
        rest = &rest[start + "<parameter=".len()..];
        let Some(end) = rest.find('>') else { break };
        let key = rest[..end].trim().to_owned();
        rest = &rest[end + 1..];
        let (raw, after) = match rest.find("</parameter>") {
            Some(close) => (&rest[..close], &rest[close + "</parameter>".len()..]),
            // Unclosed: up to the next parameter or the end of the function.
            None => {
                let stop = rest.find("<parameter=").or_else(|| rest.find("</function>")).unwrap_or(rest.len());
                (&rest[..stop], &rest[stop..])
            }
        };
        let raw = raw.strip_prefix('\n').unwrap_or(raw);
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        // Numbers, booleans, lists and objects as JSON; anything else is a string.
        let value = match serde_json::from_str::<Value>(raw.trim()) {
            Ok(v) if !v.is_string() => v,
            _ => Value::String(raw.to_owned()),
        };
        arguments.insert(key, value);
        rest = after;
    }
    (!name.is_empty()).then(|| (name, Value::Object(arguments).to_string()))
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

/// Strips markdown, URLs and emoji. Returns `None` when nothing speakable remains.
pub fn clean_for_speech(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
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

    text.chars().any(char::is_alphanumeric).then_some(text)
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

/// Transcripts that are not worth a turn: fewer than two letters, or a filler sound.
pub fn is_noise(transcript: &str) -> bool {
    let norm = normalize_transcript(transcript);
    norm.chars().filter(|c| !c.is_whitespace()).count() < 2 || matches!(norm.as_str(), "uh" | "um" | "hmm" | "hm" | "mm" | "mhm" | "mmhmm" | "uh huh" | "uhhuh")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `reply` a few characters at a time (tags split across chunks).
    fn text_calls(reply: &str, step: usize) -> (String, Vec<ToolCall>, Vec<String>) {
        let mut f = TextToolCalls::default();
        let chars: Vec<char> = reply.chars().collect();
        let mut text: String = chars.chunks(step).map(|c| f.push(&c.iter().collect::<String>())).collect();
        let (rest, calls) = f.finish();
        text.push_str(&rest);
        (text, calls, f.unparsed)
    }

    #[test]
    fn tool_calls_written_as_text_become_calls() {
        for step in [1, 3, 7, 1000] {
            let reply = "Let me check.\n<tool_call>\n{\"name\": \"notes_search\", \"arguments\": {\"query\": \"launch\"}}\n</tool_call>";
            let (text, calls, _) = text_calls(reply, step);
            assert_eq!(text, "Let me check.\n");
            assert_eq!((calls[0].name.as_str(), calls[0].arguments.as_str()), ("notes_search", r#"{"query":"launch"}"#));

            let reply = "Sure. <tool_call>\n<function=timer_set>\n<parameter=label>\ntea\n</parameter>\n<parameter=seconds>\n180\n</parameter>\n\
                         </function>\n</tool_call> Done";
            let (text, calls, _) = text_calls(reply, step);
            assert_eq!(text, "Sure.  Done");
            assert_eq!(calls[0].name, "timer_set");
            assert_eq!(serde_json::from_str::<Value>(&calls[0].arguments).unwrap(), serde_json::json!({ "label": "tea", "seconds": 180 }));
            assert_eq!(calls[0].id, "text_call_0");
        }
        // Without the wrapper, unclosed, and two in a row.
        let (text, calls, _) = text_calls("<function=notes_list></function><function=notes_get><parameter=id>2026", 4);
        assert_eq!(text, "");
        assert_eq!(calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["notes_list", "notes_get"]);
        assert_eq!(calls[1].arguments, r#"{"id":2026}"#);
        // Garbage is dropped from the text and reported; ordinary text with "<" passes.
        let (text, calls, unparsed) = text_calls("a <tool_call>oops</tool_call> b < c", 2);
        assert_eq!((text.as_str(), calls.len(), unparsed), ("a  b < c", 0, vec!["oops".to_owned()]));
        // Leftovers of a call the server took: stray closers and lone parameters are never text.
        for step in [1, 2, 5, 100] {
            let (text, calls, unparsed) =
                text_calls("Here you go.\n</parameter>\n</function>\n</tool_call> <parameter=cards>\n[{}]\n</parameter> Done.</", step);
            assert_eq!((text.as_str(), calls.len()), ("Here you go.\n\n\n  Done.</", 0));
            assert_eq!(unparsed.len(), 1);
        }
    }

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
        assert_eq!(s, "Sure! See the docs or a link");
        assert_eq!(clean_for_speech("- First item").unwrap(), "First item");
        assert_eq!(clean_for_speech("2. Second item").unwrap(), "Second item");
        assert_eq!(clean_for_speech("1. 5 million").unwrap(), "1. 5 million");
        assert_eq!(clean_for_speech("### Heading").unwrap(), "Heading");
        assert!(clean_for_speech("🎉 ...").is_none());
    }

    #[test]
    fn transcripts_normalize_for_comparison() {
        assert_eq!(normalize_transcript("  Um... "), "um");
        assert_eq!(normalize_transcript("What's the TIME?"), "whats the time");
    }

    #[test]
    fn noise_is_recognised() {
        assert!(is_noise(""));
        assert!(is_noise(" Um. "));
        assert!(is_noise("a"));
        assert!(is_noise("Mm-hmm."));
        assert!(!is_noise("Hi"));
        assert!(!is_noise("What time is it?"));
    }
}
