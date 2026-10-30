//! Server-sent events: the `data:` payloads of an event stream fed in arbitrary chunks.

/// Collects `data:` lines into events. Comments (`:`) and other fields are ignored; an empty
/// line ends an event; CRLF line ends are accepted.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    data: String,
    has_data: bool,
}

impl SseParser {
    /// Feeds bytes; calls `on_data` with each complete event's data.
    pub fn feed(&mut self, chunk: &[u8], on_data: &mut impl FnMut(&str)) {
        for &b in chunk {
            if b == b'\n' {
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                let line = std::mem::take(&mut self.line);
                self.process_line(&line, on_data);
            } else {
                self.line.push(b);
            }
        }
    }

    /// Ends the stream: dispatches a final event left without a trailing blank line.
    pub fn finish(&mut self, on_data: &mut impl FnMut(&str)) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.process_line(&line, on_data);
        }
        self.dispatch(on_data);
    }

    fn process_line(&mut self, line: &[u8], on_data: &mut impl FnMut(&str)) {
        if line.is_empty() {
            self.dispatch(on_data);
            return;
        }
        if line[0] == b':' {
            return; // comment or keep-alive
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(i) => (&line[..i], &line[i + 1..]),
            None => (line, &[][..]),
        };
        if field != b"data" {
            return;
        }
        let value = value.strip_prefix(b" ").unwrap_or(value);
        if self.has_data {
            self.data.push('\n');
        }
        self.data.push_str(&String::from_utf8_lossy(value));
        self.has_data = true;
    }

    fn dispatch(&mut self, on_data: &mut impl FnMut(&str)) {
        if self.has_data {
            on_data(&self.data);
        }
        self.data.clear();
        self.has_data = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(chunks: &[&[u8]]) -> Vec<String> {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        for chunk in chunks {
            parser.feed(chunk, &mut |d| out.push(d.to_string()));
        }
        parser.finish(&mut |d| out.push(d.to_string()));
        out
    }

    #[test]
    fn parses_events_across_chunks() {
        assert_eq!(events(&[b"data: {\"a\"", b":1}\n\nda", b"ta: [DONE]\n\n"]), ["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn handles_crlf_comments_and_multiline_data() {
        assert_eq!(events(&[b": keep-alive\r\n\r\nevent: x\r\ndata: one\r\ndata:two\r\n\r\n"]), ["one\ntwo"]);
    }

    #[test]
    fn flushes_an_unterminated_event() {
        assert_eq!(events(&[b"data: last"]), ["last"]);
        assert!(events(&[b"\n\n"]).is_empty());
    }

    #[test]
    fn utf8_split_across_chunks_survives() {
        let text = "data: café\n\n".as_bytes();
        assert_eq!(events(&[&text[..9], &text[9..]]), ["café"]);
    }
}
