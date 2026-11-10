//! Streaming HTML to readable text: a page's main text, its title, its links and any embedded
//! structured data (JSON-LD), without ever holding the document.
//!
//! A byte-level tokenizer feeds text into blocks (paragraphs, list items, headings, table rows).
//! Chrome is skipped whole: by tag (`nav`, `footer`, `aside`, `form`, ...), by a `role` that names
//! it, and by class or id words that name it ("cookie-banner", "site-nav"). A block mostly made of
//! link text is dropped. A short block is kept only in a run next to a long one, so headings,
//! bylines and ingredient lists beside the article survive while stray labels don't.
//!
//! A page that is mostly links (a news front page, a search result list) has little article
//! text; when the kept text is that short, the link-heavy blocks are returned instead, so such a
//! page reads as its list. Extraction still fails quietly on some pages (a page that builds itself
//! with JavaScript), so [`Stats`] tells "nothing recognised" apart from an empty page.

use std::mem;

/// Limits on one page.
#[derive(Clone, Debug)]
pub struct Config {
    /// Stop reading after this many bytes of HTML.
    pub max_bytes_in: usize,
    /// Stop after this many characters of text.
    pub max_chars_out: usize,
    /// A block shorter than this is kept only next to a longer one.
    pub min_block_chars: usize,
    /// A block whose link text is more than this percentage of its text is dropped.
    pub max_link_density: usize,
    /// A block longer than this (bytes) is cut and continued.
    pub block_max: usize,
    pub max_links: usize,
    /// Bytes of JSON-LD kept, all scripts together.
    pub max_structured: usize,
    /// The page is Latin-1 / Windows-1252 rather than UTF-8.
    pub latin1: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_bytes_in: 256 * 1024,
            max_chars_out: 6000,
            min_block_chars: 40,
            max_link_density: 50,
            block_max: 2048,
            max_links: 30,
            max_structured: 16 * 1024,
            latin1: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub text: String,
    /// As written in the page; resolve it against the page's URL.
    pub href: String,
}

/// Why reading stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    BytesIn,
    CharsOut,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub bytes_in: usize,
    pub blocks_seen: usize,
    pub blocks_kept: usize,
    pub dropped_link_dense: usize,
    pub dropped_short: usize,
    pub stopped: Option<Stop>,
    /// The text is the page's link-heavy blocks: it had too little article text.
    pub link_list: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extract {
    pub title: Option<String>,
    /// Blocks separated by newlines; headings start with `# `, list items with `- `.
    pub text: String,
    pub links: Vec<Link>,
    /// The page's JSON-LD scripts, as written.
    pub structured: Vec<String>,
    pub stats: Stats,
}

/// Kept text shorter than this (characters) gives way to the link-heavy blocks.
const LINK_LIST_BELOW: usize = 300;

/// Elements without content.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];
/// Elements whose content isn't markup.
const RAW: &[&str] = &["script", "style", "title", "textarea", "xmp"];
/// Elements skipped whole.
const SKIP_TAGS: &[&str] = &[
    "nav", "footer", "aside", "form", "svg", "noscript", "template", "iframe", "select", "button", "dialog",
    "menu", "figure", "object", "canvas", "video", "audio", "map",
];
/// Elements that start and end a block.
const BLOCKS: &[&str] = &[
    "p", "div", "section", "article", "main", "li", "ul", "ol", "dl", "dt", "dd", "h1", "h2", "h3", "h4", "h5", "h6",
    "blockquote", "pre", "table", "tr", "caption", "figcaption", "address", "details", "summary", "body", "header",
    "hgroup", "center",
];
/// Class or id words that name chrome.
const CHROME_WORDS: &[&str] = &[
    "nav", "navbar", "navigation", "menu", "footer", "sidebar", "cookie", "cookies", "consent", "banner", "share",
    "sharing", "social", "related", "advert", "advertisement", "ad", "ads", "promo", "newsletter", "subscribe",
    "breadcrumb", "breadcrumbs", "popup", "modal", "signup", "masthead", "skip",
];
/// ARIA roles that name chrome.
const CHROME_ROLES: &[&str] = &[
    "navigation", "banner", "contentinfo", "complementary", "search", "dialog", "menu", "menubar", "alert",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Para,
    Heading,
    Item,
}

#[derive(Debug)]
enum State {
    Text,
    /// After `<`.
    TagStart,
    /// Inside a tag, up to `>` (`quote` while inside a quoted value).
    Tag { quote: Option<u8> },
    /// `<!-- ... -->`; `dashes` counts the `-` just seen.
    Comment { dashes: u8 },
    /// `<!DOCTYPE ...>` or `<?...>`, up to `>`.
    Declaration,
    /// An entity after `&`.
    Entity,
    /// Inside a raw-text element, looking for `</name`; `matched` bytes of it so far.
    Raw { name: &'static str, capture: Capture, matched: usize },
    /// After a raw element's `</name`, up to `>`.
    RawEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capture {
    None,
    Title,
    JsonLd,
}

struct Skip {
    name: String,
    depth: u32,
}

pub struct HtmlText {
    cfg: Config,
    state: State,
    /// Bytes of the tag, entity or raw-text close being read.
    pending: Vec<u8>,
    /// Text bytes not yet decoded (decoded at the next tag or entity, so characters never split).
    raw: Vec<u8>,
    skip: Option<Skip>,
    /// Inside `main` or `article`.
    content_depth: u32,
    block: String,
    block_chars: usize,
    block_link_chars: usize,
    kind: Kind,
    last_space: bool,
    link: Option<Link>,
    /// Short blocks waiting for a long neighbour.
    run: Vec<String>,
    run_bytes: usize,
    prev_long: bool,
    /// Link-heavy blocks, in case the page turns out to be a list of links.
    link_blocks: String,
    title: Option<String>,
    title_buf: Vec<u8>,
    structured_buf: Vec<u8>,
    out: Extract,
    out_chars: usize,
}

impl HtmlText {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            state: State::Text,
            pending: Vec::new(),
            raw: Vec::new(),
            skip: None,
            content_depth: 0,
            block: String::new(),
            block_chars: 0,
            block_link_chars: 0,
            kind: Kind::Para,
            last_space: true,
            link: None,
            run: Vec::new(),
            run_bytes: 0,
            prev_long: false,
            link_blocks: String::new(),
            title: None,
            title_buf: Vec::new(),
            structured_buf: Vec::new(),
            out: Extract::default(),
            out_chars: 0,
        }
    }

    /// Reads the next piece of the page; false once reading stopped (a budget ran out), when the
    /// rest needn't be sent.
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.out.stats.stopped.is_some() {
            return false;
        }
        let room = self.cfg.max_bytes_in.saturating_sub(self.out.stats.bytes_in);
        let take = chunk.len().min(room);
        self.out.stats.bytes_in += take;
        for &b in &chunk[..take] {
            self.byte(b);
            if self.out.stats.stopped.is_some() {
                return false;
            }
        }
        if take < chunk.len() {
            self.out.stats.stopped = Some(Stop::BytesIn);
            return false;
        }
        true
    }

    /// Decides what's pending and returns the page's text.
    pub fn finish(mut self) -> Extract {
        self.flush_raw();
        self.flush_block();
        self.end_run(false);
        if self.out_chars < LINK_LIST_BELOW && self.link_blocks.chars().count() > self.out_chars {
            self.out.text = mem::take(&mut self.link_blocks);
            self.out.stats.link_list = true;
        }
        self.out.title = self.title.take();
        self.out
    }

    fn byte(&mut self, b: u8) {
        match &mut self.state {
            State::Text => match b {
                b'<' => {
                    self.flush_raw();
                    self.state = State::TagStart;
                }
                b'&' if self.skip.is_none() => {
                    self.flush_raw();
                    self.pending.clear();
                    self.state = State::Entity;
                }
                _ if self.skip.is_none() => self.raw.push(b),
                _ => {}
            },
            State::TagStart => match b {
                b'!' | b'?' => {
                    self.pending.clear();
                    self.pending.push(b);
                    self.state = State::Declaration;
                }
                b'/' | b'a'..=b'z' | b'A'..=b'Z' => {
                    self.pending.clear();
                    self.pending.push(b);
                    self.state = State::Tag { quote: None };
                }
                _ => {
                    // A lone `<` in text.
                    if self.skip.is_none() {
                        self.raw.push(b'<');
                        self.raw.push(b);
                    }
                    self.state = State::Text;
                }
            },
            State::Declaration => {
                if self.pending.len() < 3 {
                    self.pending.push(b);
                    if self.pending == b"!--" {
                        self.state = State::Comment { dashes: 0 };
                        return;
                    }
                }
                if b == b'>' {
                    self.state = State::Text;
                }
            }
            State::Comment { dashes } => match b {
                b'-' => *dashes = (*dashes + 1).min(2),
                b'>' if *dashes == 2 => self.state = State::Text,
                _ => *dashes = 0,
            },
            State::Tag { quote } => match (*quote, b) {
                (Some(q), _) if b == q => {
                    *quote = None;
                    // Kept, like the opening one: it's where the attribute's value ends.
                    self.push_tag_byte(b);
                }
                (Some(_), _) => self.push_tag_byte(b),
                (None, b'"' | b'\'') => {
                    *quote = Some(b);
                    self.push_tag_byte(b);
                }
                (None, b'>') => {
                    let tag = mem::take(&mut self.pending);
                    self.state = State::Text;
                    self.tag(&tag);
                }
                (None, _) => self.push_tag_byte(b),
            },
            State::Entity => {
                if b == b';' || !(b.is_ascii_alphanumeric() || b == b'#') || self.pending.len() > 10 {
                    let text = decode_entity(&self.pending).unwrap_or_else(|| {
                        let mut s = String::from("&");
                        s.push_str(&String::from_utf8_lossy(&self.pending));
                        if b == b';' {
                            s.push(';');
                        }
                        s
                    });
                    self.pending.clear();
                    self.state = State::Text;
                    self.push_text(&text);
                    if b != b';' {
                        self.byte(b);
                    }
                } else {
                    self.pending.push(b);
                }
            }
            State::Raw { name, capture, matched } => {
                let capture = *capture;
                let close = name.as_bytes();
                let expected = if *matched < 2 { b"</"[*matched] } else { close[*matched - 2] };
                if b.to_ascii_lowercase() == expected {
                    *matched += 1;
                    self.pending.push(b);
                    if *matched == close.len() + 2 {
                        self.pending.clear();
                        self.end_raw(capture);
                        self.state = State::RawEnd;
                    }
                } else {
                    *matched = 0;
                    let held = mem::take(&mut self.pending);
                    self.capture_raw(capture, &held);
                    if b == b'<' {
                        if let State::Raw { matched, .. } = &mut self.state {
                            *matched = 1;
                        }
                        self.pending.push(b);
                    } else {
                        self.capture_raw(capture, &[b]);
                    }
                }
            }
            State::RawEnd => {
                if b == b'>' {
                    self.state = State::Text;
                }
            }
        }
    }

    fn push_tag_byte(&mut self, b: u8) {
        if self.pending.len() < 4096 {
            self.pending.push(b);
        }
    }

    fn capture_raw(&mut self, capture: Capture, bytes: &[u8]) {
        match capture {
            Capture::Title if self.title.is_none() && self.title_buf.len() < 512 => self.title_buf.extend_from_slice(bytes),
            Capture::JsonLd => {
                let used: usize = self.out.structured.iter().map(String::len).sum();
                if used + self.structured_buf.len() + bytes.len() <= self.cfg.max_structured {
                    self.structured_buf.extend_from_slice(bytes);
                }
            }
            _ => {}
        }
    }

    fn end_raw(&mut self, capture: Capture) {
        match capture {
            Capture::Title if self.title.is_none() => {
                let raw = mem::take(&mut self.title_buf);
                let title = collapse(&decode_entities(&self.decode(&raw)));
                if !title.is_empty() {
                    self.title = Some(title);
                }
            }
            Capture::JsonLd => {
                let raw = mem::take(&mut self.structured_buf);
                let json = String::from_utf8_lossy(&raw).trim().to_owned();
                if !json.is_empty() {
                    self.out.structured.push(json);
                }
            }
            _ => {}
        }
    }

    fn decode(&self, bytes: &[u8]) -> String {
        if self.cfg.latin1 { bytes.iter().map(|&b| windows_1252(b)).collect() } else { String::from_utf8_lossy(bytes).into_owned() }
    }

    fn flush_raw(&mut self) {
        if self.raw.is_empty() {
            return;
        }
        let raw = mem::take(&mut self.raw);
        let text = self.decode(&raw);
        self.push_text(&text);
    }

    fn tag(&mut self, bytes: &[u8]) {
        let Some(tag) = Tag::parse(bytes) else { return };
        let void = VOID.contains(&tag.name.as_str());
        if let Some(&raw) = RAW.iter().find(|r| **r == tag.name).filter(|_| !tag.closing && !tag.self_closing) {
            let capture = match raw {
                "title" if self.skip.is_none() => Capture::Title,
                "script" if tag.attr("type").is_some_and(|t| t.to_ascii_lowercase().contains("ld+json")) => Capture::JsonLd,
                _ => Capture::None,
            };
            self.pending.clear();
            self.state = State::Raw { name: raw, capture, matched: 0 };
            return;
        }
        if let Some(skip) = &mut self.skip {
            if tag.name == skip.name && !void {
                if tag.closing {
                    skip.depth -= 1;
                    if skip.depth == 0 {
                        self.skip = None;
                    }
                } else if !tag.self_closing {
                    skip.depth += 1;
                }
            }
            return;
        }
        let name = tag.name.as_str();
        if tag.closing {
            match name {
                "a" => self.end_link(),
                "main" | "article" => self.content_depth = self.content_depth.saturating_sub(1),
                "td" | "th" => self.push_text(" "),
                _ => {}
            }
            if BLOCKS.contains(&name) {
                self.flush_block();
            }
            return;
        }
        if !void && !tag.self_closing && self.is_chrome(&tag) {
            self.flush_block();
            self.end_link();
            self.skip = Some(Skip { name: tag.name.clone(), depth: 1 });
            return;
        }
        match name {
            "main" | "article" => self.content_depth += 1,
            "br" => self.push_break(),
            "td" | "th" => self.push_text(" "),
            "a" => {
                self.end_link();
                if let Some(href) = tag.attr("href") {
                    self.link = Some(Link { text: String::new(), href: href.trim().to_owned() });
                }
            }
            _ => {}
        }
        if BLOCKS.contains(&name) {
            self.flush_block();
            let kind = match name {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Kind::Heading,
                "li" | "dt" | "dd" => Kind::Item,
                _ => Kind::Para,
            };
            // A paragraph inside a list item is still the item.
            if !(kind == Kind::Para && self.kind != Kind::Para && self.block.is_empty()) {
                self.kind = kind;
            }
        }
    }

    fn is_chrome(&self, tag: &Tag) -> bool {
        let name = tag.name.as_str();
        if matches!(name, "html" | "body" | "main" | "article" | "a" | "span" | "p" | "li" | "h1" | "h2" | "h3") {
            return false;
        }
        if SKIP_TAGS.contains(&name) || (name == "header" && self.content_depth == 0) {
            return true;
        }
        if tag.attr("hidden").is_some() || tag.attr("aria-hidden").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            return true;
        }
        if tag.attr("role").is_some_and(|r| CHROME_ROLES.contains(&r.trim().to_ascii_lowercase().as_str())) {
            return true;
        }
        let words = |v: &str| {
            v.to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| CHROME_WORDS.contains(&w))
        };
        tag.attr("class").is_some_and(words) || tag.attr("id").is_some_and(words)
    }

    fn end_link(&mut self) {
        let Some(link) = self.link.take() else { return };
        let text = collapse(&link.text);
        let href = link.href;
        let lower = href.to_ascii_lowercase();
        let useless = href.is_empty()
            || href.starts_with('#')
            || ["javascript:", "mailto:", "tel:", "data:"].iter().any(|p| lower.starts_with(p));
        if text.is_empty() || useless || self.out.links.len() >= self.cfg.max_links || self.out.links.iter().any(|l| l.href == href) {
            return;
        }
        self.out.links.push(Link { text: text.chars().take(120).collect(), href });
    }

    fn push_text(&mut self, text: &str) {
        for c in text.chars() {
            let space = c.is_whitespace() || c == '\u{a0}';
            if space {
                if !self.last_space {
                    self.block.push(' ');
                    self.last_space = true;
                }
            } else {
                self.block.push(c);
                self.last_space = false;
                self.block_chars += 1;
                if let Some(link) = &mut self.link {
                    self.block_link_chars += 1;
                    if link.text.len() < 240 {
                        link.text.push(c);
                    }
                }
            }
            if let Some(link) = self.link.as_mut().filter(|l| space && !l.text.ends_with(' ') && l.text.len() < 240) {
                link.text.push(' ');
            }
        }
        if self.block.len() > self.cfg.block_max {
            self.flush_block();
        }
    }

    fn push_break(&mut self) {
        if !self.block.is_empty() {
            let trimmed = self.block.trim_end().len();
            self.block.truncate(trimmed);
            self.block.push('\n');
            self.last_space = true;
        }
    }

    /// Decides the current block: dropped (mostly links), held (short), or kept.
    fn flush_block(&mut self) {
        let text = self.block.trim().to_owned();
        let (chars, link_chars, kind) = (self.block_chars, self.block_link_chars, self.kind);
        self.block.clear();
        self.block_chars = 0;
        self.block_link_chars = 0;
        self.last_space = true;
        if text.is_empty() {
            return;
        }
        self.kind = Kind::Para;
        self.out.stats.blocks_seen += 1;
        if link_chars * 100 > self.cfg.max_link_density * chars {
            self.out.stats.dropped_link_dense += 1;
            if self.link_blocks.len() + text.len() < self.cfg.max_chars_out {
                if !self.link_blocks.is_empty() {
                    self.link_blocks.push('\n');
                }
                self.link_blocks.push_str(&text);
            }
            self.end_run(false);
            self.prev_long = false;
            return;
        }
        let piece = match kind {
            Kind::Heading => format!("# {text}"),
            Kind::Item => format!("- {text}"),
            Kind::Para => text,
        };
        if chars >= self.cfg.min_block_chars {
            self.end_run(true);
            self.emit(piece);
            self.prev_long = true;
        } else {
            if self.run.len() >= 64 || self.run_bytes > 4096 {
                // A long run of short blocks: keep it if it follows the article.
                let keep = self.prev_long;
                self.end_run(keep);
            }
            self.run_bytes += piece.len();
            self.run.push(piece);
        }
    }

    /// Keeps the short blocks waiting if a long block is next to them.
    fn end_run(&mut self, next_long: bool) {
        let run = mem::take(&mut self.run);
        self.run_bytes = 0;
        if run.is_empty() {
            return;
        }
        if self.prev_long || next_long {
            for piece in run {
                self.emit(piece);
            }
        } else {
            self.out.stats.dropped_short += run.len();
        }
    }

    fn emit(&mut self, piece: String) {
        if self.out.stats.stopped.is_some() {
            return;
        }
        let room = self.cfg.max_chars_out.saturating_sub(self.out_chars);
        let count = piece.chars().count();
        if !self.out.text.is_empty() {
            self.out.text.push('\n');
        }
        if count > room {
            self.out.text.extend(piece.chars().take(room));
            self.out.text.push('…');
            self.out.stats.stopped = Some(Stop::CharsOut);
        } else {
            self.out.text.push_str(&piece);
        }
        self.out_chars += count.min(room) + 1;
        self.out.stats.blocks_kept += 1;
    }
}

/// A start or end tag with the attributes the extractor reads.
struct Tag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(String, String)>,
}

impl Tag {
    /// `bytes` is everything between `<` and `>`.
    fn parse(bytes: &[u8]) -> Option<Tag> {
        let text = String::from_utf8_lossy(bytes);
        let (closing, rest) = match text.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, &text[..]),
        };
        let name_end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
        let name = rest[..name_end].to_ascii_lowercase();
        if name.is_empty() {
            return None;
        }
        let self_closing = rest.trim_end().ends_with('/');
        let mut attrs = Vec::new();
        if !closing {
            let mut chars = rest[name_end..].char_indices().peekable();
            let body = &rest[name_end..];
            while let Some((start, c)) = chars.next() {
                if c.is_whitespace() || c == '/' {
                    continue;
                }
                let mut end = start + c.len_utf8();
                while let Some(&(i, c)) = chars.peek() {
                    if c.is_whitespace() || c == '=' || c == '/' {
                        break;
                    }
                    end = i + c.len_utf8();
                    chars.next();
                }
                let key = body[start..end].to_ascii_lowercase();
                while chars.peek().is_some_and(|&(_, c)| c.is_whitespace()) {
                    chars.next();
                }
                let mut value = String::new();
                if chars.peek().is_some_and(|&(_, c)| c == '=') {
                    chars.next();
                    while chars.peek().is_some_and(|&(_, c)| c.is_whitespace()) {
                        chars.next();
                    }
                    match chars.peek().map(|&(_, c)| c) {
                        Some(q @ ('"' | '\'')) => {
                            chars.next();
                            for (_, c) in chars.by_ref() {
                                if c == q {
                                    break;
                                }
                                value.push(c);
                            }
                        }
                        _ => {
                            while let Some(&(_, c)) = chars.peek() {
                                if c.is_whitespace() {
                                    break;
                                }
                                value.push(c);
                                chars.next();
                            }
                        }
                    }
                }
                if matches!(key.as_str(), "href" | "class" | "id" | "role" | "hidden" | "aria-hidden" | "type") {
                    attrs.push((key, decode_entities(&value)));
                }
            }
        }
        Some(Tag { name, closing, self_closing, attrs })
    }

    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Whitespace collapsed to single spaces, trimmed.
pub(crate) fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replaces the entities in `s` (used for titles and attribute values).
pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).unwrap_or(rest.len());
        match decode_entity(&rest.as_bytes()[..end]) {
            Some(text) if end <= 10 => {
                out.push_str(&text);
                rest = &rest[end..];
                rest = rest.strip_prefix(';').unwrap_or(rest);
            }
            _ => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

/// The text of an entity's name (`amp`, `#39`, `#x2019`), if known.
fn decode_entity(name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(name).ok()?;
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        let c = match code {
            0x80..=0x9f => windows_1252(code as u8),
            _ => char::from_u32(code).filter(|c| *c != '\0').unwrap_or('\u{fffd}'),
        };
        return Some(c.to_string());
    }
    let text = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" | "ensp" | "emsp" | "thinsp" => " ",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "laquo" => "«",
        "raquo" => "»",
        "bull" => "•",
        "middot" => "·",
        "deg" => "°",
        "frac12" => "½",
        "frac14" => "¼",
        "frac34" => "¾",
        "times" => "×",
        "divide" => "÷",
        "euro" => "€",
        "pound" => "£",
        "cent" => "¢",
        "sect" => "§",
        "para" => "¶",
        "eacute" => "é",
        "egrave" => "è",
        "aacute" => "á",
        "agrave" => "à",
        "iacute" => "í",
        "oacute" => "ó",
        "uacute" => "ú",
        "ntilde" => "ñ",
        "ccedil" => "ç",
        "uuml" => "ü",
        "ouml" => "ö",
        "auml" => "ä",
        "szlig" => "ß",
        _ => return None,
    };
    Some(text.to_owned())
}

/// A Windows-1252 byte as a character (Latin-1, with the 0x80–0x9F punctuation).
fn windows_1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{fffd}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{fffd}', 'Ž', '\u{fffd}',
        '\u{fffd}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{fffd}', 'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9f => HIGH[usize::from(b - 0x80)],
        _ => char::from(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(html: &str) -> Extract {
        let mut h = HtmlText::new(Config::default());
        h.feed(html.as_bytes());
        h.finish()
    }

    const ARTICLE: &str = r#"<!DOCTYPE html><html><head><title>Best Bread &amp; Butter</title>
<script>var x = "<p>not text</p>"; if (a < b) {}</script><style>p { color: red }</style>
<script type="application/ld+json">{"@type":"Recipe","name":"Bread"}</script></head>
<body><nav><a href="/">Home</a> <a href="/recipes">Recipes</a></nav>
<div class="cookie-banner">We use cookies to improve your experience on this site, accept?</div>
<header><a href="/">Logo</a></header>
<main><article><h1>Best Bread</h1><p class="byline">By Sam</p>
<p>This bread is wonderfully simple and needs only four ingredients and some patience.</p>
<h2>Ingredients</h2><ul><li>500 g flour</li><li>10 g salt</li><li>7 g yeast</li><li>350 ml water</li></ul>
<h2>Directions</h2><ol><li><p>Mix everything in a large bowl until a shaggy dough forms, then rest it.</p></li>
<li>Knead for ten minutes, shape, and bake at 230&deg;C for 35&nbsp;minutes.</li></ol>
<p>Read <a href="https://example.com/more">more breads</a> or see <a href="/b">our sourdough guide</a> later, and enjoy baking at home this week.</p>
</article></main>
<footer><p>Copyright 2026 Example Recipes, all rights reserved, privacy policy and terms.</p></footer>
<div class="related-posts"><a href="/x">Another recipe you might like a lot</a></div>
</body></html>"#;

    #[test]
    fn keeps_the_article_and_drops_chrome() {
        let e = extract(ARTICLE);
        assert_eq!(e.title.as_deref(), Some("Best Bread & Butter"));
        let expected = "# Best Bread\nBy Sam\n\
            This bread is wonderfully simple and needs only four ingredients and some patience.\n\
            # Ingredients\n- 500 g flour\n- 10 g salt\n- 7 g yeast\n- 350 ml water\n# Directions\n\
            - Mix everything in a large bowl until a shaggy dough forms, then rest it.\n\
            - Knead for ten minutes, shape, and bake at 230°C for 35 minutes.\n\
            Read more breads or see our sourdough guide later, and enjoy baking at home this week.";
        assert_eq!(e.text, expected);
        assert!(!e.text.contains("cookies") && !e.text.contains("Copyright") && !e.text.contains("not text"));
        assert_eq!(e.structured, vec![r#"{"@type":"Recipe","name":"Bread"}"#.to_owned()]);
        let hrefs: Vec<&str> = e.links.iter().map(|l| l.href.as_str()).collect();
        assert_eq!(hrefs, ["https://example.com/more", "/b"]);
        assert_eq!(e.links[1].text, "our sourdough guide");
        assert_eq!(e.stats.stopped, None);
    }

    #[test]
    fn chunk_boundaries_are_invisible() {
        let whole = extract(ARTICLE);
        for size in [1, 2, 3, 7, 64] {
            let mut h = HtmlText::new(Config::default());
            for chunk in ARTICLE.as_bytes().chunks(size) {
                h.feed(chunk);
            }
            assert_eq!(h.finish(), whole, "chunks of {size}");
        }
    }

    #[test]
    fn drops_link_lists_and_lone_short_text() {
        let e = extract(
            "<div><a href=/a>One</a> <a href=/b>Two</a> <a href=/c>Three</a> and</div><div>Short label</div>\
             <div><a href=/d>Four</a></div>",
        );
        assert_eq!(e.text, "One Two Three and\nFour");
        assert!(e.stats.link_list);
        assert_eq!(e.stats.dropped_link_dense, 2);
        assert_eq!(e.stats.dropped_short, 1);
        let e = extract("<div>Short label</div><div>another</div>");
        assert_eq!((e.text.as_str(), e.stats.link_list), ("", false));
        assert!(e.stats.blocks_seen > 0, "something was read, nothing recognised");
    }

    #[test]
    fn a_page_of_links_reads_as_its_list() {
        let rows: String = (1..=5)
            .map(|i| {
                format!(
                    "<tr><td>{i}.</td><td><a href=\"https://s{i}.example/a\">Story number {i} about something</a> \
                     (s{i}.example)</td></tr><tr><td>{i}0 points by <a href=/u>user</a> | <a href=/c{i}>{i} comments</a></td></tr>"
                )
            })
            .collect();
        let e = extract(&format!("<table>{rows}</table>"));
        assert!(e.stats.link_list);
        assert!(e.text.starts_with("1. Story number 1 about something (s1.example)\n10 points by user | 1 comments"), "{}", e.text);
        assert_eq!(e.links.len(), 11);
    }

    #[test]
    fn decodes_entities_and_windows_1252() {
        let e = extract("<p>Caf&eacute; &#233; &#x2019; &#147;q&#148; &bogus; a &lt;b&gt; &amp c fish &amp; chips here today</p>");
        assert_eq!(e.text, "Café é ’ “q” &bogus; a <b> & c fish & chips here today");
        let mut h = HtmlText::new(Config { latin1: true, ..Config::default() });
        h.feed(b"<p>Caf\xe9 au lait \x93quoted\x94, a long enough paragraph to keep it.</p>");
        assert_eq!(h.finish().text, "Café au lait “quoted”, a long enough paragraph to keep it.");
    }

    #[test]
    fn stops_at_the_budgets() {
        let para = format!("<p>{}</p>", "word ".repeat(100));
        let mut h = HtmlText::new(Config { max_chars_out: 50, ..Config::default() });
        assert!(!h.feed(para.as_bytes()) || !h.feed(para.as_bytes()));
        let e = h.finish();
        assert_eq!(e.stats.stopped, Some(Stop::CharsOut));
        assert!(e.text.chars().count() <= 51 && e.text.ends_with('…'));
        let mut h = HtmlText::new(Config { max_bytes_in: 10, ..Config::default() });
        assert!(!h.feed(para.as_bytes()));
        assert_eq!(h.finish().stats.stopped, Some(Stop::BytesIn));
    }

    #[test]
    fn skips_hidden_and_role_chrome_with_nesting() {
        let long = "a sentence that is clearly long enough to count as article text";
        let html = format!(
            "<div role=navigation><div><p>{long}</p></div><p>{long}</p></div><div hidden><p>{long}</p></div>\
             <section aria-hidden=\"true\"><p>{long}</p></section><p>kept: {long}</p><!-- <p>{long}</p> -->\
             <div class=\"a\"hidden><p>{long}</p></div><nav class=\"b\" id=\"c\"><p>{long}</p></nav>"
        );
        assert_eq!(extract(&html).text, format!("kept: {long}"));
    }

    #[test]
    fn line_breaks_and_table_cells() {
        let e = extract("<p>1 cup flour<br>2 eggs<br/>and a pinch of salt for the batter</p><table><tr><td>Prep</td><td>10 min</td></tr></table>");
        assert_eq!(e.text, "1 cup flour\n2 eggs\nand a pinch of salt for the batter\nPrep 10 min");
    }
}
