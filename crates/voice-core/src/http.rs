//! HTTP/1.1 framing for the device's client: request heads, response heads and body decoding
//! (content length, chunked, or until close), all incremental. The transport (TCP or TLS) is
//! the caller's; bytes are handed over as soon as they are decoded, so streamed speech and
//! events arrive without waiting for a buffer to fill.

/// An `http://` or `https://` base URL split for connecting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// The path prefix without a trailing slash (may be empty).
    pub path: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Url, String> {
        let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err("the URL must start with http:// or https://".into());
        };
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(']') || authority.starts_with('[') => {
                (host, port.parse::<u16>().map_err(|_| format!("bad port {port:?}"))?)
            }
            _ => (authority, if tls { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err("the URL has no host".into());
        }
        Ok(Url { tls, host: host.to_owned(), port, path: path.trim_end_matches('/').to_owned() })
    }

    /// The `Host` header value.
    pub fn host_header(&self) -> String {
        if self.port == if self.tls { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// A request head; `content_length` is `None` for a request without a body (GET). `keep_alive`
/// asks the server to leave the connection open for another request.
pub fn request_head(
    method: &str,
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    content_length: Option<usize>,
    keep_alive: bool,
) -> Vec<u8> {
    let mut head = format!("{method} {}{path} HTTP/1.1\r\nHost: {}\r\n", url.path, url.host_header());
    if let Some(n) = content_length {
        head.push_str(&format!("Content-Length: {n}\r\n"));
    }
    head.push_str(if keep_alive { "Connection: keep-alive\r\n" } else { "Connection: close\r\n" });
    for (name, value) in headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.into_bytes()
}

/// Largest response head accepted.
pub const MAX_HEAD: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseHead {
    pub status: u16,
    pub headers: ResponseHeaders,
    pub body: BodyDecoder,
    /// Whether the connection takes another request once the body has been read.
    pub reusable: bool,
}

/// The response headers the device acts on. Longer values than [`MAX_HEADER_VALUE`] are dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResponseHeaders {
    pub content_type: Option<String>,
    /// A redirect's target, as written (resolve it against the request URL).
    pub location: Option<String>,
    pub retry_after: Option<String>,
    /// The MCP session a server assigned (Streamable HTTP).
    pub mcp_session_id: Option<String>,
    /// How the server wants the client to authenticate.
    pub www_authenticate: Option<String>,
}

/// Longest header value kept.
pub const MAX_HEADER_VALUE: usize = 2048;

impl ResponseHeaders {
    /// The media type without parameters, lowercased: `text/html` for `text/html; charset=utf-8`.
    pub fn media_type(&self) -> Option<String> {
        let ct = self.content_type.as_deref()?;
        Some(ct.split(';').next().unwrap_or_default().trim().to_ascii_lowercase())
    }

    /// The `charset` parameter of the content type, lowercased.
    pub fn charset(&self) -> Option<String> {
        self.content_type.as_deref()?.split(';').skip(1).find_map(|param| {
            let (name, value) = param.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches('"').to_ascii_lowercase())
        })
    }
}

/// Parses a response head from the start of `buf`: `Ok(None)` until it is complete, then the
/// head and how many bytes it took.
pub fn parse_head(buf: &[u8]) -> Result<Option<(ResponseHead, usize)>, String> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() > MAX_HEAD { Err("response head too large".into()) } else { Ok(None) };
    };
    let text = std::str::from_utf8(&buf[..end]).map_err(|_| "response head is not text".to_string())?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let (version, code) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    if !version.starts_with("HTTP/1.") {
        return Err(format!("not an HTTP/1 response: {status_line:.60}"));
    }
    let status = code.parse::<u16>().map_err(|_| format!("bad status line: {status_line:.60}"))?;
    let mut chunked = false;
    let mut length = None;
    // HTTP/1.1 keeps connections open unless told otherwise; 1.0 is taken to close them.
    let mut open = version != "HTTP/1.0";
    let mut headers = ResponseHeaders::default();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let keep = || (value.len() <= MAX_HEADER_VALUE).then(|| value.to_owned());
        if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().split(',').any(|v| v.trim() == "chunked");
        } else if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.parse::<u64>().map_err(|_| "bad content-length".to_string())?);
        } else if name.eq_ignore_ascii_case("connection") {
            open &= !value.split(',').any(|v| v.trim().eq_ignore_ascii_case("close"));
        } else if name.eq_ignore_ascii_case("content-type") {
            headers.content_type = keep();
        } else if name.eq_ignore_ascii_case("location") {
            headers.location = keep();
        } else if name.eq_ignore_ascii_case("retry-after") {
            headers.retry_after = keep();
        } else if name.eq_ignore_ascii_case("mcp-session-id") {
            headers.mcp_session_id = keep();
        } else if name.eq_ignore_ascii_case("www-authenticate") {
            headers.www_authenticate = keep();
        }
    }
    let body = if status == 204 || status == 304 || (100..200).contains(&status) {
        BodyDecoder::Length(0)
    } else if chunked {
        BodyDecoder::Chunked(Chunked::Size { size: 0, digits: 0 })
    } else if let Some(n) = length {
        BodyDecoder::Length(n)
    } else {
        BodyDecoder::UntilClose
    };
    let reusable = open && body != BodyDecoder::UntilClose;
    Ok(Some((ResponseHead { status, headers, body, reusable }, end + 4)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chunked {
    /// Reading the hex size (`digits` so far).
    Size { size: u64, digits: u8 },
    /// Skipping chunk extensions to the end of the size line.
    Extension { size: u64 },
    Data { left: u64 },
    /// The CRLF after a chunk's data (`seen` bytes of it).
    DataEnd { seen: u8 },
    /// Trailer lines after the last chunk; `line_len` of the current line.
    Trailer { line_len: usize },
    Done,
}

/// How the body is framed, and how much is left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyDecoder {
    Length(u64),
    Chunked(Chunked),
    /// Until the server closes the connection.
    UntilClose,
}

impl BodyDecoder {
    /// Whether the whole body has been decoded (a body until close ends at end of stream).
    pub fn is_done(&self) -> bool {
        matches!(self, Self::Length(0) | Self::Chunked(Chunked::Done))
    }

    /// Decodes `input`, appending body bytes to `out`.
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Self::UntilClose => out.extend_from_slice(input),
            Self::Length(left) => {
                let take = (*left).min(input.len() as u64) as usize;
                out.extend_from_slice(&input[..take]);
                *left -= take as u64;
            }
            Self::Chunked(state) => {
                let mut i = 0;
                while i < input.len() {
                    let b = input[i];
                    match state {
                        Chunked::Size { size, digits } => {
                            match (b as char).to_digit(16) {
                                Some(d) if *digits < 15 => {
                                    *size = *size * 16 + u64::from(d);
                                    *digits += 1;
                                }
                                Some(_) => return Err("chunk size too large".into()),
                                None if *digits == 0 => return Err("bad chunk size".into()),
                                None => *state = Chunked::Extension { size: *size },
                            }
                            if b == b'\n' {
                                continue; // reprocessed by Extension
                            }
                            i += 1;
                        }
                        Chunked::Extension { size } => {
                            if b == b'\n' {
                                *state = if *size == 0 { Chunked::Trailer { line_len: 0 } } else { Chunked::Data { left: *size } };
                            }
                            i += 1;
                        }
                        Chunked::Data { left } => {
                            let take = (*left).min((input.len() - i) as u64) as usize;
                            out.extend_from_slice(&input[i..i + take]);
                            i += take;
                            *left -= take as u64;
                            if *left == 0 {
                                *state = Chunked::DataEnd { seen: 0 };
                            }
                        }
                        Chunked::DataEnd { seen } => {
                            match (*seen, b) {
                                (0, b'\r') => *seen = 1,
                                (0 | 1, b'\n') => *state = Chunked::Size { size: 0, digits: 0 },
                                _ => return Err("missing CRLF after a chunk".into()),
                            }
                            i += 1;
                        }
                        Chunked::Trailer { line_len } => {
                            match b {
                                b'\n' if *line_len == 0 => *state = Chunked::Done,
                                b'\n' => *line_len = 0,
                                b'\r' => {}
                                _ => *line_len += 1,
                            }
                            i += 1;
                        }
                        Chunked::Done => break,
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls() {
        let u = Url::parse("http://192.168.8.254:8090/v1/").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (false, "192.168.8.254", 8090, "/v1"));
        assert_eq!(u.host_header(), "192.168.8.254:8090");
        let u = Url::parse("https://api.example.com/v1").unwrap();
        assert_eq!((u.tls, u.port, u.host_header().as_str()), (true, 443, "api.example.com"));
        assert_eq!(Url::parse("http://host").unwrap().path, "");
        assert!(Url::parse("ftp://x").is_err());
        assert!(Url::parse("http://:80/").is_err());
    }

    #[test]
    fn builds_request_heads() {
        let u = Url::parse("http://h:1/v1").unwrap();
        let head = request_head("POST", &u, "/chat", &[("Content-Type", "application/json")], Some(5), false);
        assert_eq!(
            String::from_utf8(head).unwrap(),
            "POST /v1/chat HTTP/1.1\r\nHost: h:1\r\nContent-Length: 5\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n"
        );
        let head = request_head("GET", &Url::parse("https://example.com").unwrap(), "/a?b=1", &[], None, false);
        assert_eq!(
            String::from_utf8(head).unwrap(),
            "GET /a?b=1 HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn knows_which_connections_take_another_request() {
        let head = request_head("POST", &Url::parse("http://h/v1").unwrap(), "/chat", &[], Some(5), true);
        assert!(String::from_utf8(head).unwrap().contains("\r\nConnection: keep-alive\r\n"));
        let reusable = |raw: &str| parse_head(raw.as_bytes()).unwrap().unwrap().0.reusable;
        assert!(reusable("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"));
        assert!(reusable("HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 3\r\n\r\n"));
        assert!(!reusable("HTTP/1.1 200 OK\r\nconnection: Close\r\nContent-Length: 3\r\n\r\n"));
        assert!(!reusable("HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\n"));
        assert!(!reusable("HTTP/1.1 200 OK\r\n\r\n"), "a body that ends with the connection");
    }

    #[test]
    fn keeps_the_headers_the_device_acts_on() {
        let raw = b"HTTP/1.1 302 Found\r\nContent-Type: text/html; Charset=\"UTF-8\"\r\nlocation: /next\r\n\
            Retry-After: 30\r\nMcp-Session-Id: abc\r\nWWW-Authenticate: Bearer realm=x\r\nContent-Length: 0\r\n\r\n";
        let (head, _) = parse_head(raw).unwrap().unwrap();
        let h = &head.headers;
        assert_eq!(h.media_type().as_deref(), Some("text/html"));
        assert_eq!(h.charset().as_deref(), Some("utf-8"));
        assert_eq!(h.location.as_deref(), Some("/next"));
        assert_eq!(h.retry_after.as_deref(), Some("30"));
        assert_eq!(h.mcp_session_id.as_deref(), Some("abc"));
        assert_eq!(h.www_authenticate.as_deref(), Some("Bearer realm=x"));
        let long = format!("HTTP/1.1 200 OK\r\nLocation: /{}\r\n\r\n", "a".repeat(MAX_HEADER_VALUE));
        let (head, _) = parse_head(long.as_bytes()).unwrap().unwrap();
        assert_eq!(head.headers.location, None);
    }

    #[test]
    fn parses_heads() {
        let raw = b"HTTP/1.1 200 OK\r\ncontent-type: audio/pcm\r\nTransfer-Encoding: chunked\r\n\r\nrest";
        let (head, used) = parse_head(raw).unwrap().unwrap();
        assert_eq!(head.status, 200);
        assert!(matches!(head.body, BodyDecoder::Chunked(_)));
        assert_eq!(&raw[used..], b"rest");
        assert_eq!(parse_head(b"HTTP/1.1 200 OK\r\n").unwrap(), None);
        let (head, _) = parse_head(b"HTTP/1.0 404 Not Found\r\nContent-Length: 3\r\n\r\n").unwrap().unwrap();
        assert_eq!((head.status, head.body), (404, BodyDecoder::Length(3)));
        assert!(parse_head(b"SSH-2.0\r\n\r\n").is_err());
        assert!(parse_head(&vec![b'a'; MAX_HEAD + 1]).is_err());
    }

    fn decode_all(decoder: &mut BodyDecoder, pieces: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for piece in pieces {
            decoder.decode(piece, &mut out).unwrap();
        }
        out
    }

    #[test]
    fn decodes_chunked_bodies_split_anywhere() {
        let body = b"5;ext=1\r\nhello\r\n7\r\n, world\r\n0\r\nX-Trailer: 1\r\n\r\n";
        for split in 0..body.len() {
            let mut d = BodyDecoder::Chunked(Chunked::Size { size: 0, digits: 0 });
            let out = decode_all(&mut d, &[&body[..split], &body[split..]]);
            assert_eq!(out, b"hello, world", "split at {split}");
            assert!(d.is_done(), "split at {split}");
        }
        let mut d = BodyDecoder::Chunked(Chunked::Size { size: 0, digits: 0 });
        assert_eq!(decode_all(&mut d, &[b"A\r\n0123456789\r\n0\r\n\r\n"]), b"0123456789");
        assert!(d.is_done());
    }

    #[test]
    fn rejects_bad_chunks_and_counts_lengths() {
        let mut d = BodyDecoder::Chunked(Chunked::Size { size: 0, digits: 0 });
        assert!(d.decode(b"zz\r\n", &mut Vec::new()).is_err());
        let mut d = BodyDecoder::Chunked(Chunked::Size { size: 0, digits: 0 });
        assert!(d.decode(b"1\r\nab", &mut Vec::new()).is_err());
        let mut d = BodyDecoder::Length(4);
        assert_eq!(decode_all(&mut d, &[b"ab", b"cdef"]), b"abcd");
        assert!(d.is_done());
        let mut d = BodyDecoder::UntilClose;
        assert_eq!(decode_all(&mut d, &[b"x", b"y"]), b"xy");
        assert!(!d.is_done());
    }
}
