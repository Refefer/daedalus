//! A small blocking HTTP/1.1 client: one request per connection (chat requests during a
//! conversation share one: see [`post_kept`]), over TCP or TLS (esp-tls over a
//! socket connected here, checked against the certificate bundle, or for a provider the owner
//! marked, a self-signed certificate pinned by fingerprint), framing from `voice_core::http`.
//!
//! Names are resolved here and the socket connected to a checked address, then TLS runs over it
//! (SNI and the certificate checked against the name). A URL a model chose is held to
//! `voice_core::url_guard` that way: every address the name resolves to is judged, and the
//! connection goes to one of those, so a second lookup can't swap in another.
//!
//! Not `esp_http_client`: its read fills the whole buffer before returning and, on a kept-alive
//! chunked response, waits out the full timeout after the last chunk. Here a read returns as soon
//! as any body bytes are decoded, and a body ends exactly where its framing says.
//!
//! Sockets wait in short slices, checking `cancelled` between them (TLS too: esp-tls returns
//! `WANT_READ` when a slice passes, and the next read resumes), so an interrupted turn lets go of
//! a slow server at once instead of after the whole timeout.
//!
//! A body that arrives while the caller is busy elsewhere (the chat stream, while a sentence's
//! speech downloads) is read by the pump thread (`Response::pump`). Unread packets hold the Wi-Fi
//! driver's few receive buffers, and the other connection's packets are then dropped.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::ffi::CString;
use std::os::fd::IntoRawFd;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use voice_core::http::{BodyDecoder, ResponseHeaders, Url, parse_head, request_head};
use voice_core::url_guard::Policy;

use crate::task::{Stack, spawn};

/// How long one socket wait lasts before checking for cancellation.
const SLICE: Duration = Duration::from_millis(250);

enum Stream {
    Plain(TcpStream),
    Tls(Tls),
}

/// An esp-tls client session over a socket connected here (which it then owns and closes).
/// Driven through the C API rather than `EspTls`, which doesn't expose the session: a pinned
/// certificate needs the one the server presented.
struct Tls {
    raw: *mut sys::esp_tls,
}

impl Tls {
    /// Runs the handshake over `stream`. Checked: against the certificate bundle, with the
    /// name; otherwise nothing is verified here (the caller compares the fingerprint).
    fn connect(stream: TcpStream, host: &str, timeout: Duration, checked: bool) -> Result<Self> {
        // SAFETY: plain C calls; `raw` is owned by `Tls` from here on, and the socket by it.
        let raw = unsafe { sys::esp_tls_init() };
        if raw.is_null() {
            bail!("TLS: out of memory");
        }
        let tls = Tls { raw };
        let fd = stream.into_raw_fd();
        // SAFETY: a fresh session and a connected socket it takes over.
        unsafe {
            sys::esp!(sys::esp_tls_set_conn_sockfd(raw, fd)).context("TLS socket")?;
            sys::esp!(sys::esp_tls_set_conn_state(raw, sys::esp_tls_conn_state_ESP_TLS_CONNECTING)).context("TLS state")?;
        }
        let name = CString::new(host).context("host name")?;
        // SAFETY: an all-zero esp_tls_cfg is its documented default (no options set).
        let mut cfg: sys::esp_tls_cfg = unsafe { std::mem::zeroed() };
        cfg.timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        if checked {
            cfg.common_name = name.as_ptr();
            cfg.crt_bundle_attach = Some(sys::esp_crt_bundle_attach);
        } else {
            // No certificate source: esp-tls doesn't verify (CONFIG_ESP_TLS_SKIP_SERVER_CERT_VERIFY).
            // esp-tls only sends the server's name (SNI) when it isn't skipped, and a server
            // that hosts several names refuses a handshake without it; an address isn't a name.
            cfg.skip_common_name = host.parse::<std::net::IpAddr>().is_ok();
        }
        // SAFETY: `cfg` and `name` outlive the call; `raw` is a fresh session on our socket.
        let ret = unsafe { sys::esp_tls_conn_new_sync(name.as_ptr(), host.len() as i32, 0, &cfg, raw) };
        if ret != 1 {
            bail!("TLS connection failed ({ret})");
        }
        Ok(tls)
    }

    /// The SHA-256 of the certificate the server presented.
    fn peer_fingerprint(&self) -> Option<[u8; 32]> {
        // SAFETY: the session is established; mbedTLS keeps the peer's certificate (raw DER in
        // `raw.p`, `raw.len` bytes) while the session lives.
        unsafe {
            let ssl = sys::esp_tls_get_ssl_context(self.raw).cast::<sys::mbedtls_ssl_context>();
            if ssl.is_null() {
                return None;
            }
            let crt = sys::mbedtls_ssl_get_peer_cert(ssl);
            if crt.is_null() || (*crt).raw.p.is_null() {
                return None;
            }
            let mut out = [0u8; 32];
            (sys::mbedtls_sha256((*crt).raw.p, (*crt).raw.len, out.as_mut_ptr(), 0) == 0).then_some(out)
        }
    }

    /// Bytes read, 0 at the end; `Err(code)` for esp-tls's (WANT_READ when a wait slice passes).
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
        // SAFETY: `buf` is valid for `buf.len()` bytes.
        let n = unsafe { sys::esp_tls_conn_read(self.raw, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 { Ok(n as usize) } else { Err(n as i32) }
    }

    fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
        while !buf.is_empty() {
            // SAFETY: as for `read`.
            let n = unsafe { sys::esp_tls_conn_write(self.raw, buf.as_ptr().cast(), buf.len()) };
            if n == sys::ESP_TLS_ERR_SSL_WANT_WRITE as isize || n == sys::ESP_TLS_ERR_SSL_WANT_READ as isize {
                continue;
            }
            if n <= 0 {
                bail!("TLS write failed ({n})");
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }
}

impl Drop for Tls {
    fn drop(&mut self) {
        // SAFETY: owned session; this also closes its socket.
        unsafe { sys::esp_tls_conn_destroy(self.raw) };
    }
}

/// How an `https://` server's certificate is trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Certificate {
    /// Checked against the public authorities (the certificate bundle) and the name.
    Checked,
    /// Self-signed (the owner said so for this server): the one with fingerprint `pinned`, or
    /// whatever it presents when none is trusted yet (the response then carries it, to be
    /// trusted from then on). Only servers the owner configured can be reached this way.
    SelfSigned { pinned: Option<[u8; 32]> },
}

/// A self-signed certificate other than the trusted one (`Certificate::SelfSigned`).
#[derive(Debug)]
pub struct CertificateChanged {
    pub presented: [u8; 32],
}

impl std::fmt::Display for CertificateChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server's certificate isn't the one trusted for it")
    }
}

impl std::error::Error for CertificateChanged {}

/// Which addresses a request may reach.
#[derive(Clone, Copy)]
pub enum Reach<'a> {
    /// An endpoint the owner configured (a provider, an MCP server): any address.
    Configured(Certificate),
    /// A URL a model chose: held to the address floor and the owner's lists.
    Guarded(&'a Policy),
}

// SAFETY: an esp-tls connection (mbedTLS context and socket) has no thread affinity; it only
// must not be used by two threads at once, and a `Stream` is moved between threads, never shared.
unsafe impl Send for Stream {}

/// Stops waiting when this returns true.
pub type Cancel<'a> = &'a dyn Fn() -> bool;

impl Stream {
    /// Connected, and the fingerprint of a self-signed certificate it accepted.
    fn connect(url: &Url, timeout: Duration, reach: Reach<'_>) -> Result<(Self, Option<[u8; 32]>)> {
        if let Reach::Guarded(policy) = reach {
            policy.check_host(&url.host).map_err(|e| anyhow!(e))?;
        }
        let addresses: Vec<SocketAddr> =
            (url.host.as_str(), url.port).to_socket_addrs().with_context(|| format!("resolving {}", url.host))?.collect();
        if addresses.is_empty() {
            bail!("{} has no address", url.host);
        }
        if let Reach::Guarded(policy) = reach {
            for address in &addresses {
                policy.check_address(&url.host, address.ip()).map_err(|e| anyhow!(e))?;
            }
        }
        let mut last = None;
        let stream = addresses
            .iter()
            .find_map(|address| TcpStream::connect_timeout(address, timeout).map_err(|e| last = Some(e)).ok())
            .ok_or_else(|| anyhow!("connecting: {}", last.map_or_else(|| "no address".into(), |e| e.to_string())))?;
        stream.set_read_timeout(Some(SLICE))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true).ok();
        if !url.tls {
            return Ok((Self::Plain(stream), None));
        }
        let certificate = match reach {
            Reach::Configured(certificate) => certificate,
            Reach::Guarded(_) => Certificate::Checked,
        };
        let checked = certificate == Certificate::Checked;
        let tls = Tls::connect(stream, &url.host, timeout, checked).map_err(|e| {
            if checked {
                anyhow!("{e:#} (if the server has a self-signed certificate, turn on \"Accept a self-signed certificate\" for its provider)")
            } else {
                e
            }
        })?;
        let mut presented = None;
        if let Certificate::SelfSigned { pinned } = certificate {
            let seen = tls.peer_fingerprint().ok_or_else(|| anyhow!("the server presented no certificate"))?;
            if pinned.is_some_and(|p| p != seen) {
                return Err(CertificateChanged { presented: seen }.into());
            }
            presented = Some(seen);
        }
        Ok((Self::Tls(tls), presented))
    }

    /// Reads what is available, waiting until `deadline` (or cancellation).
    fn read(&mut self, buf: &mut [u8], deadline: Instant, cancelled: Cancel<'_>) -> Result<usize> {
        let waited = || -> Result<()> {
            if cancelled() {
                bail!("cancelled");
            }
            if Instant::now() >= deadline {
                bail!("timed out waiting for the server");
            }
            Ok(())
        };
        match self {
            Self::Plain(s) => loop {
                match s.read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => waited()?,
                    Err(e) => return Err(e.into()),
                }
            },
            Self::Tls(s) => loop {
                match s.read(buf) {
                    Ok(n) => return Ok(n),
                    Err(code) if code == sys::ESP_TLS_ERR_SSL_WANT_READ as i32 => waited()?,
                    Err(code) => return Err(anyhow!("TLS read failed ({code})")),
                }
            },
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        match self {
            Self::Plain(s) => s.write_all(buf).map_err(Into::into),
            Self::Tls(s) => s.write_all(buf),
        }
    }
}

/// A response whose body is being read.
pub struct Response {
    pub status: u16,
    pub headers: ResponseHeaders,
    /// A self-signed certificate accepted without a trusted one (`Certificate::SelfSigned`):
    /// its fingerprint, to trust from now on.
    pub certificate: Option<[u8; 32]>,
    /// Longest wait for the next bytes.
    timeout: Duration,
    /// `None` once the body has been read and the connection handed on.
    stream: Option<Stream>,
    /// The server takes another request on this connection.
    reusable: bool,
    /// How long sending the request took (the last of it may still be on its way).
    sent_in: Duration,
    /// Keep the connection for another request to this peer (`post_kept`).
    keep_for: Option<Peer>,
    decoder: BodyDecoder,
    decoded: Vec<u8>,
    pos: usize,
}

/// The fingerprint of the certificate an `https://` server presents (not verified: for
/// trusting a self-signed one the owner configured).
pub fn presented_certificate(url: &Url, timeout: Duration) -> Result<[u8; 32]> {
    let (_, presented) = Stream::connect(url, timeout, Reach::Configured(Certificate::SelfSigned { pinned: None }))?;
    presented.ok_or_else(|| anyhow!("not an https:// server"))
}

/// A request body sent in pieces as it is read (from the memory card), its length known before.
pub trait BodySource {
    /// The body's length in bytes.
    fn bytes(&self) -> usize;
    /// Passes the whole body to `send`, in order, exactly [`bytes`](Self::bytes) of it.
    fn send(&mut self, send: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
}

impl BodySource for &[u8] {
    fn bytes(&self) -> usize {
        self.len()
    }

    fn send(&mut self, send: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        send(self)
    }
}

/// POSTs `body` to `url` + `path` (an endpoint the owner configured); returns once the response
/// head has arrived.
pub fn post(
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
    certificate: Certificate,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    post_from(url, path, headers, &mut { body }, timeout, certificate, cancelled)
}

/// As [`post`], with a body sent as it is read.
pub fn post_from(
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    body: &mut dyn BodySource,
    timeout: Duration,
    certificate: Certificate,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    request("POST", url, path, headers, Some(body), timeout, Reach::Configured(certificate), cancelled)
}

/// GETs `url` + `path`; returns once the response head has arrived. Redirects aren't followed.
pub fn get(
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
    reach: Reach<'_>,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    request("GET", url, path, headers, None, timeout, reach, cancelled)
}

/// A connection that takes longer is logged: the network's part in a slow answer.
const SLOW_CONNECT: Duration = Duration::from_millis(1000);
/// How long an unused connection is trusted to still be open (servers close them after a minute
/// or so).
const IDLE_LIMIT: Duration = Duration::from_secs(45);
/// The longest wait for a connection made ahead of time ([`warm`]).
const WARM_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a connection goes and how its server is trusted: only an equal one can stand in for it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Peer {
    host: String,
    port: u16,
    tls: bool,
    certificate: Certificate,
}

impl Peer {
    fn new(url: &Url, certificate: Certificate) -> Self {
        Self { host: url.host.clone(), port: url.port, tls: url.tls, certificate }
    }
}

struct Idle {
    peer: Peer,
    stream: Stream,
    since: Instant,
}

/// The one connection kept open between chat requests. [`warm`] holds the lock while it
/// connects, so a request that comes meanwhile waits for that connection.
static IDLE: Mutex<Option<Idle>> = Mutex::new(None);
/// Whether a conversation is on, so that connections are worth keeping.
static KEEPING: AtomicBool = AtomicBool::new(false);

/// Starts keeping the chat connection open between requests (a conversation is on), or stops,
/// closing it.
pub fn keep_connection(on: bool) {
    KEEPING.store(on, Ordering::Release);
    if !on && let Ok(mut idle) = IDLE.try_lock() {
        // Held by `warm` otherwise, which looks at KEEPING once it has connected.
        *idle = None;
    }
}

/// The open connection to `peer`, if there is a recent one. One to another peer stays.
fn take_idle(peer: &Peer) -> Option<Stream> {
    let idle = IDLE.lock().unwrap_or_else(|e| e.into_inner()).take_if(|idle| idle.peer == *peer)?;
    (idle.since.elapsed() < IDLE_LIMIT).then_some(idle.stream)
}

/// Connects to an endpoint the owner configured ahead of the request (while the question is
/// still being asked), unless a connection to it is open. Errors are left to the request itself.
pub fn warm(url: Url, certificate: Certificate) {
    if certificate == (Certificate::SelfSigned { pinned: None }) {
        return; // the first request's response carries the certificate to trust
    }
    keep_connection(true);
    let spawned = spawn(c"chat-connect", Core::Core1, 3, Stack::Psram(24 * 1024), move || {
        crate::alloc::prefer_psram();
        log::info!("connecting ahead of the question");
        let peer = Peer::new(&url, certificate);
        {
            let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
            if !idle.as_ref().is_some_and(|i| i.peer == peer && i.since.elapsed() < IDLE_LIMIT / 2) {
                *idle = None;
                let started = Instant::now();
                match Stream::connect(&url, WARM_TIMEOUT, Reach::Configured(certificate)) {
                    Ok((stream, _)) => {
                        log::info!("connected to {} ahead of the question in {} ms", peer.host, started.elapsed().as_millis());
                        if KEEPING.load(Ordering::Acquire) {
                            *idle = Some(Idle { peer, stream, since: Instant::now() });
                        }
                    }
                    Err(e) => log::warn!("connecting ahead of the question: {e:#}"),
                }
            }
        }
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        log::warn!("connecting ahead of the question: {e:#}");
    }
}

/// As [`post`], over the connection left open by the last such request or by [`warm`] when there
/// is one; the connection is kept for the next once the body has been read to its end (while
/// [`keep_connection`] is on). A TLS handshake takes the device a good part of a second.
pub fn post_kept(
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    mut body: &[u8],
    timeout: Duration,
    certificate: Certificate,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    let peer = Peer::new(url, certificate);
    let head = request_head("POST", url, path, headers, Some(body.len()), true);
    let started = Instant::now();
    if let Some(stream) = take_idle(&peer) {
        let mut answered = false;
        match exchange(stream, &head, Some(&mut body), timeout, cancelled, &mut answered) {
            Ok(mut response) => {
                log::info!(
                    "chat request: {} KB on the open connection, sent in {} ms, answering after {} ms",
                    body.len() / 1024,
                    response.sent_in.as_millis(),
                    started.elapsed().as_millis()
                );
                response.keep_for = Some(peer);
                return Ok(response);
            }
            // The server had closed it, most likely: once more on a new one.
            Err(e) if !answered && !cancelled() && started.elapsed() < timeout => {
                log::info!("the open connection was closed ({e:#}); connecting again");
            }
            Err(e) => return Err(e),
        }
    }
    let connecting = Instant::now();
    let (stream, presented) = connect(url, timeout, Reach::Configured(certificate))?;
    let connected = connecting.elapsed();
    let mut response = exchange(stream, &head, Some(&mut body), timeout, cancelled, &mut false)?;
    log::info!(
        "chat request: {} KB, connected in {} ms, sent in {} ms, answering after {} ms",
        body.len() / 1024,
        connected.as_millis(),
        response.sent_in.as_millis(),
        started.elapsed().as_millis()
    );
    response.certificate = presented;
    response.keep_for = Some(peer);
    Ok(response)
}

fn connect(url: &Url, timeout: Duration, reach: Reach<'_>) -> Result<(Stream, Option<[u8; 32]>)> {
    Stream::connect(url, timeout, reach).map_err(|e| {
        // Kept as is, so the caller can tell (and offer to trust the new one).
        if e.is::<CertificateChanged>() { e } else { e.context(format!("can't reach {}", url.host_header())) }
    })
}

#[allow(clippy::too_many_arguments)]
fn request(
    method: &str,
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&mut dyn BodySource>,
    timeout: Duration,
    reach: Reach<'_>,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    let connecting = Instant::now();
    let (stream, certificate) = connect(url, timeout, reach)?;
    if connecting.elapsed() > SLOW_CONNECT {
        log::warn!("connecting to {} took {} ms", url.host_header(), connecting.elapsed().as_millis());
    }
    let head = request_head(method, url, path, headers, body.as_ref().map(|b| b.bytes()), false);
    let mut response = exchange(stream, &head, body, timeout, cancelled, &mut false)?;
    response.certificate = certificate;
    Ok(response)
}

/// Sends a request over `stream` and reads the response's head. `answered` is set once any of
/// the response has arrived.
fn exchange(
    mut stream: Stream,
    head: &[u8],
    body: Option<&mut dyn BodySource>,
    timeout: Duration,
    cancelled: Cancel<'_>,
    answered: &mut bool,
) -> Result<Response> {
    let sending = Instant::now();
    stream.write_all(head)?;
    if let Some(body) = body {
        body.send(&mut |piece| stream.write_all(piece))?;
    }
    let sent_in = sending.elapsed();
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    let deadline = Instant::now() + timeout;
    let (head, used) = loop {
        let n = stream.read(&mut chunk, deadline, cancelled)?;
        if n == 0 {
            bail!("the server closed the connection without answering");
        }
        *answered = true;
        buf.extend_from_slice(&chunk[..n]);
        if let Some(parsed) = parse_head(&buf).map_err(|e| anyhow!(e))? {
            break parsed;
        }
    };
    let mut response = Response {
        status: head.status,
        headers: head.headers,
        certificate: None,
        timeout,
        stream: Some(stream),
        reusable: head.reusable,
        sent_in,
        keep_for: None,
        decoder: head.body,
        decoded: Vec::new(),
        pos: 0,
    };
    response.decoder.decode(&buf[used..], &mut response.decoded).map_err(|e| anyhow!(e))?;
    Ok(response)
}

impl Response {
    /// Reads body bytes as soon as any are available; 0 at the end of the body.
    pub fn read(&mut self, out: &mut [u8], cancelled: Cancel<'_>) -> Result<usize> {
        let deadline = Instant::now() + self.timeout;
        loop {
            if self.pos < self.decoded.len() {
                let n = out.len().min(self.decoded.len() - self.pos);
                out[..n].copy_from_slice(&self.decoded[self.pos..self.pos + n]);
                self.pos += n;
                if self.pos == self.decoded.len() {
                    self.decoded.clear();
                    self.pos = 0;
                }
                return Ok(n);
            }
            if self.decoder.is_done() {
                self.hand_on();
                return Ok(0);
            }
            let Some(stream) = self.stream.as_mut() else { return Ok(0) };
            let mut chunk = [0u8; 1024];
            let n = stream.read(&mut chunk, deadline, cancelled)?;
            if n == 0 {
                if self.decoder == BodyDecoder::UntilClose {
                    return Ok(0);
                }
                bail!("the server closed the connection mid-response");
            }
            self.decoder.decode(&chunk[..n], &mut self.decoded).map_err(|e| anyhow!(e))?;
        }
    }

    /// The body is over: keeps the connection for the next request, or closes it.
    fn hand_on(&mut self) {
        let (Some(stream), Some(peer)) = (self.stream.take(), self.keep_for.take()) else { return };
        if self.reusable && KEEPING.load(Ordering::Acquire) {
            let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
            // The checks may ask another server than the chat model's, between the wake word and
            // the question's request: the connection made ahead for that isn't theirs to replace.
            if !idle.as_ref().is_some_and(|other| other.peer != peer && other.since.elapsed() < IDLE_LIMIT) {
                *idle = Some(Idle { peer, stream, since: Instant::now() });
            }
        }
    }

    /// The rest of the body as text, up to `limit` bytes.
    pub fn text(&mut self, limit: usize, cancelled: Cancel<'_>) -> Result<String> {
        let mut out = Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let n = self.read(&mut buf, cancelled)?;
            if n == 0 || out.len() + n > limit {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Reads the rest of the body on the pump thread, as fast as it arrives, into a queue that
    /// `Pumped::read` takes from. At most `limit` bytes.
    pub fn pump(self, limit: usize, cancelled: fn() -> bool) -> Result<Pumped> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let job = PumpJob { response: self, tx, stop: stop.clone(), limit, cancelled };
        let pump = match PUMP.get() {
            Some(pump) => pump,
            None => {
                let (jobs, queue) = mpsc::channel::<PumpJob>();
                spawn(c"http-pump", Core::Core1, 4, Stack::Psram(8 * 1024), move || {
                    crate::alloc::prefer_psram();
                    for job in queue {
                        job.run();
                    }
                })?;
                PUMP.get_or_init(|| Mutex::new(jobs))
            }
        };
        pump.lock().unwrap().send(job).map_err(|_| anyhow!("the pump thread stopped"))?;
        Ok(Pumped { rx, stop, pending: Vec::new(), pos: 0 })
    }
}

type Chunk = std::result::Result<Vec<u8>, String>;

/// The pump thread's queue of bodies to read.
static PUMP: OnceLock<Mutex<mpsc::Sender<PumpJob>>> = OnceLock::new();

struct PumpJob {
    response: Response,
    tx: mpsc::Sender<Chunk>,
    stop: Arc<AtomicBool>,
    limit: usize,
    cancelled: fn() -> bool,
}

impl PumpJob {
    fn run(mut self) {
        let cancel = || (self.cancelled)() || self.stop.load(Ordering::Relaxed);
        let mut total = 0;
        loop {
            let mut buf = vec![0u8; 1024];
            let chunk = match self.response.read(&mut buf, &cancel) {
                Ok(0) => break,
                Ok(n) if total + n > self.limit => Err(format!("response longer than {} bytes", self.limit)),
                Ok(n) => {
                    total += n;
                    buf.truncate(n);
                    Ok(buf)
                }
                Err(e) => Err(format!("{e:#}")),
            };
            let failed = chunk.is_err();
            if self.tx.send(chunk).is_err() || failed {
                break;
            }
        }
    }
}

/// A body read by the pump thread (see `Response::pump`). Dropping it stops the reading.
pub struct Pumped {
    rx: Receiver<Chunk>,
    stop: Arc<AtomicBool>,
    pending: Vec<u8>,
    pos: usize,
}

impl Pumped {
    /// Lets the pump read to the end of the body, for up to `wait`, so the connection can take the
    /// next request. For when everything wanted has been read but the framing's last bytes.
    pub fn finish(self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(Ok(_)) => {}
                Ok(Err(_)) | Err(_) => return,
            }
        }
    }

    /// Body bytes as soon as any are available; 0 at the end of the body.
    pub fn read(&mut self, out: &mut [u8], cancelled: Cancel<'_>) -> Result<usize> {
        while self.pos == self.pending.len() {
            match self.rx.recv_timeout(SLICE) {
                Ok(Ok(chunk)) => {
                    self.pending = chunk;
                    self.pos = 0;
                }
                Ok(Err(e)) => bail!(e),
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Err(RecvTimeoutError::Timeout) if cancelled() => bail!("cancelled"),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        let n = out.len().min(self.pending.len() - self.pos);
        out[..n].copy_from_slice(&self.pending[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Drop for Pumped {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
