//! A small blocking HTTP/1.1 client: one request per connection, over TCP or TLS (esp-tls with
//! the certificate bundle), framing from `voice_core::http`.
//!
//! Not `esp_http_client`: its read fills the whole buffer before returning and, on a kept-alive
//! chunked response, waits out the full timeout after the last chunk. Here a read returns as soon
//! as any body bytes are decoded, and a body ends exactly where its framing says.
//!
//! Plain sockets wait in short slices, checking `cancelled` between them, so an interrupted turn
//! lets go of a slow server at once instead of after the whole timeout.
//!
//! A body that arrives while the caller is busy elsewhere (the chat stream, while a sentence's
//! speech downloads) is read by the pump thread (`Response::pump`). Unread packets hold the Wi-Fi
//! driver's few receive buffers, and the other connection's packets are then dropped.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::tls::{Config as TlsConfig, EspTls, InternalSocket};
use voice_core::http::{BodyDecoder, Url, parse_head, request_head};

use crate::task::{Stack, spawn};

/// How long one socket wait lasts before checking for cancellation.
const SLICE: Duration = Duration::from_millis(250);

enum Stream {
    Plain(TcpStream),
    Tls(Box<EspTls<InternalSocket>>),
}

// SAFETY: an esp-tls connection (mbedTLS context and socket) has no thread affinity; it only
// must not be used by two threads at once, and a `Stream` is moved between threads, never shared.
unsafe impl Send for Stream {}

/// Stops waiting when this returns true.
pub type Cancel<'a> = &'a dyn Fn() -> bool;

impl Stream {
    fn connect(url: &Url, timeout: Duration) -> Result<Self> {
        if url.tls {
            let mut tls = EspTls::new().context("TLS")?;
            let config = TlsConfig {
                common_name: Some(&url.host),
                use_crt_bundle_attach: true,
                timeout_ms: timeout.as_millis() as u32,
                ..Default::default()
            };
            tls.connect(&url.host, url.port, &config).map_err(|e| anyhow!("TLS connection: {e}"))?;
            return Ok(Self::Tls(Box::new(tls)));
        }
        let address = (url.host.as_str(), url.port)
            .to_socket_addrs()
            .with_context(|| format!("resolving {}", url.host))?
            .next()
            .ok_or_else(|| anyhow!("{} has no address", url.host))?;
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_read_timeout(Some(SLICE))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true).ok();
        Ok(Self::Plain(stream))
    }

    /// Reads what is available, waiting until `deadline` (or cancellation).
    fn read(&mut self, buf: &mut [u8], deadline: Instant, cancelled: Cancel<'_>) -> Result<usize> {
        match self {
            Self::Plain(s) => loop {
                match s.read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        if cancelled() {
                            bail!("cancelled");
                        }
                        if Instant::now() >= deadline {
                            bail!("timed out waiting for the server");
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
            },
            // esp-tls waits for its own (whole) timeout.
            Self::Tls(s) => s.read(buf).map_err(|e| anyhow!("TLS read: {e}")),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        match self {
            Self::Plain(s) => s.write_all(buf).map_err(Into::into),
            Self::Tls(s) => s.write_all(buf).map_err(|e| anyhow!("TLS write: {e}")),
        }
    }
}

/// A response whose body is being read.
pub struct Response {
    pub status: u16,
    /// Longest wait for the next bytes.
    timeout: Duration,
    stream: Stream,
    decoder: BodyDecoder,
    decoded: Vec<u8>,
    pos: usize,
}

/// POSTs `body` to `url` + `path`; returns once the response head has arrived.
pub fn post(
    url: &Url,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
    cancelled: Cancel<'_>,
) -> Result<Response> {
    let mut stream = Stream::connect(url, timeout).with_context(|| format!("can't reach {}", url.host_header()))?;
    stream.write_all(&request_head("POST", url, path, headers, body.len()))?;
    stream.write_all(body)?;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    let deadline = Instant::now() + timeout;
    let (head, used) = loop {
        let n = stream.read(&mut chunk, deadline, cancelled)?;
        if n == 0 {
            bail!("the server closed the connection without answering");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(parsed) = parse_head(&buf).map_err(|e| anyhow!(e))? {
            break parsed;
        }
    };
    let mut response =
        Response { status: head.status, timeout, stream, decoder: head.body, decoded: Vec::new(), pos: 0 };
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
                return Ok(0);
            }
            let mut chunk = [0u8; 1024];
            let n = self.stream.read(&mut chunk, deadline, cancelled)?;
            if n == 0 {
                if self.decoder == BodyDecoder::UntilClose {
                    return Ok(0);
                }
                bail!("the server closed the connection mid-response");
            }
            self.decoder.decode(&chunk[..n], &mut self.decoded).map_err(|e| anyhow!(e))?;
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
