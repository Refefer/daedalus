//! A thin wrapper on ESP-IDF's HTTP(S) server (`esp_http_server`, `esp_https_server`).
//!
//! Not `esp_idf_svc::http::server`: it always answers with chunked bodies (it drops a
//! `Content-Length` header) and its raw connection bypasses TLS, so downloads couldn't show their
//! size or resume. Here a handler can answer normally ([`Request::respond`]) or write the whole
//! response itself through the session ([`Request::start_raw`], [`Request::send_raw`]), with TLS.

use std::ffi::{CStr, CString, c_char};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use anyhow::{Result, anyhow, bail};
use esp_idf_svc::sys;

/// A request handler.
pub type Handler = dyn Fn(&mut Request) -> Result<()> + Send + Sync;

#[derive(Clone, Copy, Debug)]
pub enum Method {
    Get,
    Post,
    Delete,
}

impl Method {
    fn raw(self) -> sys::http_method {
        match self {
            Method::Get => sys::http_method_HTTP_GET,
            Method::Post => sys::http_method_HTTP_POST,
            Method::Delete => sys::http_method_HTTP_DELETE,
        }
    }
}

pub struct Config {
    /// PEM certificate and key (NUL-terminated) for HTTPS; plain HTTP without.
    pub tls: Option<(&'static CStr, &'static CStr)>,
    pub port: u16,
    /// Each server instance needs its own control port.
    pub ctrl_port: u16,
    pub stack_size: usize,
    pub max_sockets: u16,
    pub max_handlers: u16,
    pub priority: u32,
    pub core: i32,
}

/// A running server; stops when dropped.
pub struct Server {
    handle: sys::httpd_handle_t,
    tls: bool,
    handlers: Vec<Box<Box<Handler>>>,
    /// The server's task, once it has handled a request (its allocations go to PSRAM).
    task: Arc<AtomicPtr<core::ffi::c_void>>,
}

// SAFETY: the handle is only used to register handlers and stop the server, which ESP-IDF
// allows from any task.
unsafe impl Send for Server {}

impl Server {
    pub fn start(config: Config) -> Result<Server> {
        let httpd = sys::httpd_config_t {
            task_priority: config.priority,
            stack_size: config.stack_size,
            core_id: config.core,
            // The task's stack in PSRAM: handlers never write flash (settings go through the store).
            task_caps: sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT,
            server_port: config.port,
            ctrl_port: config.ctrl_port,
            max_open_sockets: config.max_sockets,
            max_uri_handlers: config.max_handlers,
            max_resp_headers: 8,
            backlog_conn: 5,
            lru_purge_enable: true,
            recv_wait_timeout: 10,
            send_wait_timeout: 10,
            uri_match_fn: Some(sys::httpd_uri_match_wildcard),
            ..Default::default()
        };
        let mut handle: sys::httpd_handle_t = std::ptr::null_mut();
        match config.tls {
            Some((cert, key)) => {
                let mut ssl = sys::httpd_ssl_config_t {
                    httpd,
                    transport_mode: sys::httpd_ssl_transport_mode_t_HTTPD_SSL_TRANSPORT_SECURE,
                    port_secure: config.port,
                    port_insecure: 0,
                    servercert: cert.as_ptr().cast(),
                    servercert_len: cert.to_bytes_with_nul().len(),
                    prvtkey_pem: key.as_ptr().cast(),
                    prvtkey_len: key.to_bytes_with_nul().len(),
                    session_tickets: false,
                    ..Default::default()
                };
                // SAFETY: the config outlives the call; the server copies the certificate and key.
                sys::esp!(unsafe { sys::httpd_ssl_start(&mut handle, &mut ssl) })?;
            }
            // SAFETY: as above.
            None => sys::esp!(unsafe { sys::httpd_start(&mut handle, &httpd) })?,
        }
        Ok(Server { handle, tls: config.tls.is_some(), handlers: Vec::new(), task: Arc::default() })
    }

    /// Routes `method` requests for `uri` (`*` at the end matches any rest) to `handler`.
    pub fn route(
        &mut self,
        method: Method,
        uri: &str,
        handler: impl Fn(&mut Request) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        let task = self.task.clone();
        let handler: Box<Box<Handler>> = Box::new(Box::new(move |req: &mut Request| {
            // SAFETY: plain query of the running task.
            let me = unsafe { sys::xTaskGetCurrentTaskHandle() }.cast();
            if task.load(Ordering::Relaxed) != me {
                task.store(me, Ordering::Relaxed);
                crate::alloc::prefer_psram();
            }
            handler(req)
        }));
        let uri = CString::new(uri)?;
        let descriptor = sys::httpd_uri_t {
            uri: uri.as_ptr(),
            method: method.raw(),
            handler: Some(trampoline),
            user_ctx: (&*handler as *const Box<Handler>).cast_mut().cast(),
            ..Default::default()
        };
        // SAFETY: the server copies the URI; the handler box lives as long as the server.
        sys::esp!(unsafe { sys::httpd_register_uri_handler(self.handle, &descriptor) })?;
        self.handlers.push(handler);
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: stops the server (waiting for its task) before the handlers are freed.
        let result = unsafe { if self.tls { sys::httpd_ssl_stop(self.handle) } else { sys::httpd_stop(self.handle) } };
        if result != sys::ESP_OK {
            log::warn!("stopping a web server: error {result}");
        }
        crate::alloc::release_task(self.task.load(Ordering::Relaxed));
    }
}

unsafe extern "C" fn trampoline(raw: *mut sys::httpd_req_t) -> sys::esp_err_t {
    // SAFETY: `user_ctx` is the `Box<Handler>` registered in `route`, alive while the server is.
    let handler = unsafe { &*((*raw).user_ctx as *const Box<Handler>) };
    let mut req = Request { raw, kept: Vec::new(), state: State::Fresh };
    let result = handler(&mut req);
    match (result, req.state) {
        (Ok(()), State::Fresh) => req.respond(204, "text/plain", b"").map_or(sys::ESP_FAIL, |_| sys::ESP_OK),
        (Ok(()), _) => sys::ESP_OK,
        (Err(e), State::Fresh) => {
            log::warn!("{} {}: {e:#}", req.method_name(), req.path());
            req.respond(500, "text/plain; charset=utf-8", format!("{e:#}").as_bytes()).ok();
            sys::ESP_OK
        }
        // The response was under way: drop the connection so the client sees it fail.
        (Err(e), _) => {
            log::warn!("{} {} (after responding): {e:#}", req.method_name(), req.path());
            sys::ESP_FAIL
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Fresh,
    Responded,
    Raw,
}

/// One request being handled.
pub struct Request {
    raw: *mut sys::httpd_req_t,
    /// Strings the server holds pointers to until the response is sent.
    kept: Vec<CString>,
    state: State,
}

/// Request bodies are read in pieces of this size.
const RECV_CHUNK: usize = 1024;

impl Request {
    fn method_name(&self) -> &'static str {
        // SAFETY: `raw` is valid for the handler's duration.
        match unsafe { (*self.raw).method } as sys::http_method {
            sys::http_method_HTTP_GET => "GET",
            sys::http_method_HTTP_POST => "POST",
            sys::http_method_HTTP_DELETE => "DELETE",
            _ => "?",
        }
    }

    /// The URI without the query string.
    pub fn path(&self) -> &str {
        let uri = self.uri();
        uri.split('?').next().unwrap_or(uri)
    }

    pub fn uri(&self) -> &str {
        // SAFETY: `uri` is a NUL-terminated array inside the request.
        unsafe { CStr::from_ptr((*self.raw).uri.as_ptr()) }.to_str().unwrap_or("")
    }

    pub fn header(&self, name: &str) -> Option<String> {
        let name = CString::new(name).ok()?;
        // SAFETY: plain queries into a buffer of the reported size.
        unsafe {
            let len = sys::httpd_req_get_hdr_value_len(self.raw, name.as_ptr());
            if len == 0 || len > 1024 {
                return None;
            }
            let mut buf = vec![0u8; len + 1];
            if sys::httpd_req_get_hdr_value_str(self.raw, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) != sys::ESP_OK {
                return None;
            }
            buf.truncate(len);
            String::from_utf8(buf).ok()
        }
    }

    /// A query parameter (`?key=value`), at most 256 bytes, not URL-decoded.
    pub fn query(&self, key: &str) -> Option<String> {
        let query = self.uri().split_once('?')?.1;
        query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (k == key && v.len() <= 256).then(|| v.to_owned())
        })
    }

    /// The request body, refused when longer than `limit`.
    pub fn body(&mut self, limit: usize) -> Result<Vec<u8>> {
        // SAFETY: `raw` is valid for the handler's duration.
        let len = unsafe { (*self.raw).content_len };
        if len > limit {
            bail!("the request body is over {limit} bytes");
        }
        let mut body = vec![0u8; len];
        let mut got = 0;
        let mut timeouts = 0;
        while got < len {
            let want = (len - got).min(RECV_CHUNK);
            // SAFETY: reads into the unfilled part of `body`.
            let n = unsafe { sys::httpd_req_recv(self.raw, body[got..].as_mut_ptr().cast(), want) };
            match n {
                n if n > 0 => got += n as usize,
                sys::HTTPD_SOCK_ERR_TIMEOUT if timeouts < 3 => timeouts += 1,
                _ => bail!("reading the request body failed ({n})"),
            }
        }
        Ok(body)
    }

    fn keep(&mut self, text: &str) -> Result<*const c_char> {
        let c = CString::new(text).map_err(|_| anyhow!("NUL in a header"))?;
        let ptr = c.as_ptr();
        self.kept.push(c);
        Ok(ptr)
    }

    /// Sends a whole response.
    pub fn respond_with(&mut self, status: u16, content_type: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<()> {
        if self.state != State::Fresh {
            bail!("already responded");
        }
        self.state = State::Responded;
        let status_line = self.keep(&format!("{status} {}", reason(status)))?;
        let content_type = self.keep(content_type)?;
        // SAFETY: the strings live in `self.kept` until after `httpd_resp_send`.
        unsafe {
            sys::esp!(sys::httpd_resp_set_status(self.raw, status_line))?;
            sys::esp!(sys::httpd_resp_set_type(self.raw, content_type))?;
        }
        for (name, value) in [("Cache-Control", "no-store")].iter().chain(headers) {
            let (name, value) = (self.keep(name)?, self.keep(value)?);
            // SAFETY: as above.
            sys::esp!(unsafe { sys::httpd_resp_set_hdr(self.raw, name, value) })?;
        }
        // SAFETY: `body` is valid for the call.
        sys::esp!(unsafe { sys::httpd_resp_send(self.raw, body.as_ptr().cast(), body.len() as isize) })?;
        Ok(())
    }

    pub fn respond(&mut self, status: u16, content_type: &str, body: &[u8]) -> Result<()> {
        self.respond_with(status, content_type, &[], body)
    }

    pub fn json(&mut self, status: u16, value: &serde_json::Value) -> Result<()> {
        self.respond(status, "application/json", value.to_string().as_bytes())
    }

    /// Starts a response written by the handler: the status line and headers, with an exact
    /// `Content-Length`; the body follows through [`Request::send_raw`].
    pub fn start_raw(&mut self, status: u16, headers: &[(&str, &str)], content_length: u64) -> Result<()> {
        if self.state != State::Fresh {
            bail!("already responded");
        }
        self.state = State::Raw;
        let mut head = format!("HTTP/1.1 {status} {}\r\nContent-Length: {content_length}\r\n", reason(status));
        for (name, value) in headers {
            if value.contains(['\r', '\n']) {
                bail!("line break in header {name}");
            }
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        self.send_raw(head.as_bytes())
    }

    /// Writes response bytes through the session (TLS included).
    pub fn send_raw(&mut self, mut data: &[u8]) -> Result<()> {
        let mut timeouts = 0;
        while !data.is_empty() {
            // SAFETY: sends from a valid slice.
            let n = unsafe { sys::httpd_send(self.raw, data.as_ptr().cast(), data.len()) };
            match n {
                n if n > 0 => data = &data[n as usize..],
                sys::HTTPD_SOCK_ERR_TIMEOUT if timeouts < 3 => timeouts += 1,
                _ => bail!("the client went away ({n})"),
            }
        }
        Ok(())
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    }
}
