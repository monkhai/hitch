//! The network engine: HTTP(S) (HTTP/1.1 and HTTP/2 via ALPN), Server-Sent Events and
//! WebSockets, run on a small tokio runtime that lives on a background thread owned by the
//! [`Engine`]. The UI thread only ever touches a mutex-guarded queue: [`Engine::send`],
//! [`Engine::cancel`], [`Engine::ws_send`] and [`Engine::drain`] never wait on the network.
//!
//! Every `send` gets a generation number. Events are queued only while their request is still the
//! current one for its id, so once a request is cancelled or superseded (and its `Finished` is
//! queued) nothing more from it can appear, even if its task is still winding down.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot};

use crate::model::{self, Kind, RequestSpec};
use crate::sse::{SseEvent, SseParser};

pub type ReqId = u64;

/// Non-streaming bodies are kept up to this size; the rest is dropped and `truncated` is set.
pub const BODY_CAP: usize = 64 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const USER_AGENT: &str = "hitch/0.1";
/// How long a closing WebSocket gets to write its close frame before it is dropped.
const WS_CLOSE_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub enum NetEvent {
    /// Response head arrived (HTTP/SSE), or the WebSocket handshake completed (status 101).
    Head { id: ReqId, status: u16, reason: String, version: String, headers: Vec<(String, String)>, elapsed_ms: f64 },
    /// Whole HTTP body (non-streaming responses). Decompressed. Capped at 64 MiB: truncated=true past that.
    Body { id: ReqId, bytes: Vec<u8>, truncated: bool },
    /// One SSE event (Kind::Sse, or any HTTP response whose content-type is text/event-stream).
    Sse { id: ReqId, event: SseEvent, elapsed_ms: f64 },
    /// A WebSocket frame in or out. Binary frames: text = lossy/hex preview, binary=true.
    Ws { id: ReqId, dir: WsDir, text: String, binary: bool, elapsed_ms: f64 },
    /// The request is over. Exactly one Finished per send() (also for cancel/supersede/error).
    Finished { id: ReqId, outcome: Outcome, elapsed_ms: f64, bytes: u64 },
}

impl NetEvent {
    pub fn id(&self) -> ReqId {
        match self {
            NetEvent::Head { id, .. }
            | NetEvent::Body { id, .. }
            | NetEvent::Sse { id, .. }
            | NetEvent::Ws { id, .. }
            | NetEvent::Finished { id, .. } => *id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsDir {
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Ok,
    Cancelled,
    /// Human readable: "connection refused (localhost:9)", "certificate not trusted (use Insecure)", "timeout", ...
    Error(String),
    /// The WebSocket or SSE stream was closed by the peer.
    Closed { code: Option<u16>, reason: String },
}

// ---------------------------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------------------------

/// A request that has not finished yet.
struct Inflight {
    generation: u64,
    start: Instant,
    bytes: Arc<AtomicU64>,
    /// Dropping this tells the task it was cancelled.
    _cancel: oneshot::Sender<()>,
    /// Text frames for a WebSocket.
    ws_tx: mpsc::UnboundedSender<String>,
}

#[derive(Default)]
struct State {
    queue: Vec<NetEvent>,
    inflight: HashMap<ReqId, Inflight>,
    next_generation: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Box<dyn Fn() + Send + Sync>,
    /// One HTTP client per `insecure` flag, so connections are reused.
    clients: Mutex<[Option<reqwest::Client>; 2]>,
    /// One rustls config per `insecure` flag for WebSockets.
    ws_tls: Mutex<[Option<Arc<rustls::ClientConfig>>; 2]>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Queues an event; calls `wake` (outside the lock) if the queue was empty.
    fn push_locked(st: &mut State, ev: NetEvent) -> bool {
        let was_empty = st.queue.is_empty();
        st.queue.push(ev);
        was_empty
    }

    fn client(&self, insecure: bool) -> Result<reqwest::Client, String> {
        let mut clients = lock(&self.clients);
        if let Some(c) = &clients[insecure as usize] {
            return Ok(c.clone());
        }
        let c = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .danger_accept_invalid_certs(insecure)
            .build()
            .map_err(|e| format!("could not set up HTTP client: {}", describe(&e, "")))?;
        clients[insecure as usize] = Some(c.clone());
        Ok(c)
    }

    fn ws_tls(&self, insecure: bool) -> Result<Arc<rustls::ClientConfig>, String> {
        let mut cfgs = lock(&self.ws_tls);
        if let Some(c) = &cfgs[insecure as usize] {
            return Ok(c.clone());
        }
        let c = Arc::new(tls::client_config(insecure).map_err(|e| format!("could not set up TLS: {e}"))?);
        cfgs[insecure as usize] = Some(c.clone());
        Ok(c)
    }
}

/// A task's handle for reporting events about its own request.
#[derive(Clone)]
struct Ticket {
    shared: Arc<Shared>,
    id: ReqId,
    generation: u64,
    start: Instant,
    bytes: Arc<AtomicU64>,
}

impl Ticket {
    fn elapsed_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    fn add_bytes(&self, n: usize) {
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }

    fn is_current(&self, st: &State) -> bool {
        st.inflight.get(&self.id).is_some_and(|f| f.generation == self.generation)
    }

    /// Queues `ev` if this request is still current.
    fn emit(&self, ev: NetEvent) {
        let wake = {
            let mut st = lock(&self.shared.state);
            self.is_current(&st) && Shared::push_locked(&mut st, ev)
        };
        if wake {
            (self.shared.wake)();
        }
    }

    /// Queues `Finished` and retires the request, if it is still current.
    fn finish(&self, outcome: Outcome) {
        let wake = {
            let mut st = lock(&self.shared.state);
            if self.is_current(&st) {
                st.inflight.remove(&self.id);
                let ev = NetEvent::Finished {
                    id: self.id,
                    outcome,
                    elapsed_ms: self.elapsed_ms(),
                    bytes: self.bytes.load(Ordering::Relaxed),
                };
                Shared::push_locked(&mut st, ev)
            } else {
                false
            }
        };
        if wake {
            (self.shared.wake)();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------------------------

/// The runtime thread: holds the tokio runtime until told to stop.
struct RtHost {
    handle: tokio::runtime::Handle,
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RtHost {
    fn start() -> RtHost {
        let (handle_tx, handle_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("hitch-net".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("hitch-net-worker")
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let _ = handle_tx.send(rt.handle().clone());
                // Returns when the sender is dropped.
                let _ = stop_rx.recv();
                rt.shutdown_timeout(Duration::from_millis(500));
            })
            .expect("spawn hitch-net thread");
        let handle = handle_rx.recv().expect("tokio runtime handle");
        RtHost { handle, stop: Some(stop_tx), thread: Some(thread) }
    }
}

impl Drop for RtHost {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    rt: OnceLock<RtHost>,
}

impl Engine {
    /// `wake` is called (from any thread) whenever new events are queued, so the UI can poll.
    /// It is called only when the queue goes from empty to non-empty.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Engine {
        Engine {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake: Box::new(wake),
                clients: Mutex::new([None, None]),
                ws_tls: Mutex::new([None, None]),
            }),
            rt: OnceLock::new(),
        }
    }

    fn handle(&self) -> &tokio::runtime::Handle {
        &self.rt.get_or_init(RtHost::start).handle
    }

    /// Starts a request. A second send with the same id cancels the first.
    pub fn send(&self, id: ReqId, spec: RequestSpec) {
        let start = Instant::now();
        let handle = self.handle().clone();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (ws_tx, ws_rx) = mpsc::unbounded_channel();
        let bytes = Arc::new(AtomicU64::new(0));
        let (ticket, wake) = {
            let mut st = lock(&self.shared.state);
            let wake = match st.inflight.remove(&id) {
                Some(old) => Shared::push_locked(&mut st, cancelled_event(id, &old)),
                None => false,
            };
            st.next_generation += 1;
            let generation = st.next_generation;
            st.inflight.insert(id, Inflight { generation, start, bytes: bytes.clone(), _cancel: cancel_tx, ws_tx });
            (Ticket { shared: self.shared.clone(), id, generation, start, bytes }, wake)
        };
        if wake {
            (self.shared.wake)();
        }
        handle.spawn(run(ticket, spec, cancel_rx, ws_rx));
    }

    /// Cancels an in-flight request/stream/socket (WebSocket: close frame then drop). Emits
    /// `Finished{outcome: Cancelled}`. Does nothing if `id` is not in flight.
    pub fn cancel(&self, id: ReqId) {
        let wake = {
            let mut st = lock(&self.shared.state);
            match st.inflight.remove(&id) {
                Some(old) => Shared::push_locked(&mut st, cancelled_event(id, &old)),
                None => false,
            }
        };
        if wake {
            (self.shared.wake)();
        }
    }

    /// Sends a text frame on an open WebSocket (queued until the handshake completes). Emits
    /// `Ws{dir: Out}` once written. Ignored if `id` is not in flight.
    pub fn ws_send(&self, id: ReqId, text: String) {
        let st = lock(&self.shared.state);
        if let Some(f) = st.inflight.get(&id) {
            let _ = f.ws_tx.send(text);
        }
    }

    /// Takes every queued event, oldest first. Non-blocking.
    pub fn drain(&self) -> Vec<NetEvent> {
        std::mem::take(&mut lock(&self.shared.state).queue)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Cancel everything (dropping the cancel senders), then stop the runtime thread.
        lock(&self.shared.state).inflight.clear();
        self.rt.take();
    }
}

fn cancelled_event(id: ReqId, f: &Inflight) -> NetEvent {
    NetEvent::Finished {
        id,
        outcome: Outcome::Cancelled,
        elapsed_ms: f.start.elapsed().as_secs_f64() * 1000.0,
        bytes: f.bytes.load(Ordering::Relaxed),
    }
}

// ---------------------------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------------------------

async fn run(t: Ticket, spec: RequestSpec, mut cancel: oneshot::Receiver<()>, ws_rx: mpsc::UnboundedReceiver<String>) {
    match spec.kind() {
        Kind::WebSocket => ws::run(&t, spec, cancel, ws_rx).await,
        kind => {
            tokio::select! {
                biased;
                _ = &mut cancel => {}
                outcome = http::run(&t, spec, kind) => t.finish(outcome),
            }
        }
    }
}

fn version_str(v: http_ver::Version) -> &'static str {
    match v {
        http_ver::Version::HTTP_09 => "HTTP/0.9",
        http_ver::Version::HTTP_10 => "HTTP/1.0",
        http_ver::Version::HTTP_11 => "HTTP/1.1",
        http_ver::Version::HTTP_2 => "HTTP/2",
        http_ver::Version::HTTP_3 => "HTTP/3",
        _ => "HTTP/?",
    }
}

/// reqwest and tungstenite share the `http` crate's types.
use reqwest::header as http_header;
mod http_ver {
    pub use reqwest::Version;
}

fn header_pairs(h: &http_header::HeaderMap) -> Vec<(String, String)> {
    h.iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect()
}

/// `host:port` for error messages.
fn authority(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => match (u.host_str(), u.port_or_known_default()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_string(),
            _ => url.to_string(),
        },
        Err(_) => url.to_string(),
    }
}

/// Parses the user's headers. Names are trimmed; invalid ones are an error.
fn build_headers(spec: &RequestSpec, skip: &[&str]) -> Result<http_header::HeaderMap, String> {
    let mut map = http_header::HeaderMap::new();
    for (n, v) in &spec.headers {
        let n = n.trim();
        if skip.iter().any(|s| n.eq_ignore_ascii_case(s)) {
            continue;
        }
        let name = http_header::HeaderName::from_bytes(n.as_bytes()).map_err(|_| format!("invalid header name \"{n}\""))?;
        let value = http_header::HeaderValue::from_str(v.trim()).map_err(|_| format!("invalid value for header \"{n}\""))?;
        map.append(name, value);
    }
    if !model::has_header(&spec.headers, "user-agent") {
        map.insert(http_header::USER_AGENT, http_header::HeaderValue::from_static(USER_AGENT));
    }
    Ok(map)
}

mod http {
    use super::*;

    pub(super) async fn run(t: &Ticket, spec: RequestSpec, kind: Kind) -> Outcome {
        match run_inner(t, spec, kind).await {
            Ok(o) => o,
            Err(e) => Outcome::Error(e),
        }
    }

    async fn run_inner(t: &Ticket, spec: RequestSpec, kind: Kind) -> Result<Outcome, String> {
        let url = model::normalize_url(&spec.url);
        let host = authority(&url);
        let client = t.shared.client(spec.insecure)?;

        let method = spec.method.trim().to_ascii_uppercase();
        let method = match method.as_str() {
            "" | "SSE" | "WS" => "GET",
            m => m,
        };
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| format!("invalid method \"{method}\""))?;
        let mut headers = build_headers(&spec, &[])?;
        if kind == Kind::Sse && !model::has_header(&spec.headers, "accept") {
            headers.insert(http_header::ACCEPT, http_header::HeaderValue::from_static("text/event-stream"));
        }
        let mut req = client.request(method, &url).headers(headers);
        if let Some(body) = spec.body {
            req = req.body(body);
        }
        let mut resp = req.send().await.map_err(|e| describe(&e, &host))?;

        let status = resp.status();
        let content_type = resp.headers().get(http_header::CONTENT_TYPE).map(|v| String::from_utf8_lossy(v.as_bytes()).to_ascii_lowercase());
        // Stream as SSE when the server says so, or when an SSE request's success response has no
        // content type. Anything else (an error page, JSON) is more useful shown as a body.
        let as_sse = match &content_type {
            Some(ct) => ct.trim_start().starts_with("text/event-stream"),
            None => kind == Kind::Sse && status.is_success(),
        };
        t.emit(NetEvent::Head {
            id: t.id,
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or("").to_string(),
            version: version_str(resp.version()).to_string(),
            headers: header_pairs(resp.headers()),
            elapsed_ms: t.elapsed_ms(),
        });

        if as_sse {
            let mut parser = SseParser::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| describe(&e, &host))? {
                t.add_bytes(chunk.len());
                for event in parser.push(&chunk) {
                    t.emit(NetEvent::Sse { id: t.id, event, elapsed_ms: t.elapsed_ms() });
                }
            }
            parser.finish();
            return Ok(Outcome::Closed { code: None, reason: "stream ended".into() });
        }

        let mut body = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = resp.chunk().await.map_err(|e| describe(&e, &host))? {
            t.add_bytes(chunk.len());
            let room = BODY_CAP - body.len();
            if chunk.len() > room {
                body.extend_from_slice(&chunk[..room]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        t.emit(NetEvent::Body { id: t.id, bytes: body, truncated });
        Ok(Outcome::Ok)
    }
}

mod ws {
    use super::*;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
    use tokio_tungstenite::tungstenite::{self, Message};

    /// Headers tungstenite writes itself.
    const MANAGED: &[&str] =
        &["host", "connection", "upgrade", "sec-websocket-key", "sec-websocket-version", "sec-websocket-extensions"];

    /// `http(s)://` → `ws(s)://`.
    pub(super) fn ws_url(url: &str) -> String {
        let url = model::normalize_url(url);
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("http://") {
            format!("ws://{}", &url["http://".len()..])
        } else if lower.starts_with("https://") {
            format!("wss://{}", &url["https://".len()..])
        } else {
            url
        }
    }

    pub(super) async fn run(
        t: &Ticket,
        spec: RequestSpec,
        mut cancel: oneshot::Receiver<()>,
        mut ws_rx: mpsc::UnboundedReceiver<String>,
    ) {
        let url = ws_url(&spec.url);
        let host = authority(&url);
        let setup = || -> Result<_, String> {
            let mut req = url.as_str().into_client_request().map_err(|e| describe_ws(&e, &host))?;
            for (name, value) in &build_headers(&spec, MANAGED)? {
                req.headers_mut().append(name, value.clone());
            }
            let tls = t.shared.ws_tls(spec.insecure)?;
            Ok((req, tokio_tungstenite::Connector::Rustls(tls)))
        };
        let (req, connector) = match setup() {
            Ok(x) => x,
            Err(e) => return t.finish(Outcome::Error(e)),
        };

        let connect = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_tls_with_config(req, None, true, Some(connector)),
        );
        let (socket, resp) = tokio::select! {
            biased;
            _ = &mut cancel => return,
            r = connect => match r {
                Err(_) => return t.finish(Outcome::Error("timeout".into())),
                Ok(Err(e)) => return t.finish(Outcome::Error(describe_ws(&e, &host))),
                Ok(Ok(x)) => x,
            },
        };
        t.emit(NetEvent::Head {
            id: t.id,
            status: resp.status().as_u16(),
            reason: resp.status().canonical_reason().unwrap_or("").to_string(),
            version: version_str(resp.version()).to_string(),
            headers: header_pairs(resp.headers()),
            elapsed_ms: t.elapsed_ms(),
        });

        let (mut sink, mut stream) = socket.split();
        loop {
            tokio::select! {
                biased;
                _ = &mut cancel => {
                    // Finished{Cancelled} is already queued; say goodbye politely, then drop.
                    let close = Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }));
                    let _ = tokio::time::timeout(WS_CLOSE_GRACE, async {
                        if sink.send(close).await.is_ok() {
                            while let Some(Ok(_)) = stream.next().await {}
                        }
                    })
                    .await;
                    return;
                }
                Some(text) = ws_rx.recv() => {
                    let len = text.len();
                    match sink.send(Message::text(text.clone())).await {
                        Ok(()) => {
                            t.add_bytes(len);
                            t.emit(NetEvent::Ws { id: t.id, dir: WsDir::Out, text, binary: false, elapsed_ms: t.elapsed_ms() });
                        }
                        Err(e) => return t.finish(Outcome::Error(describe_ws(&e, &host))),
                    }
                }
                msg = stream.next() => match msg {
                    Some(Ok(Message::Text(s))) => {
                        t.add_bytes(s.len());
                        t.emit(NetEvent::Ws { id: t.id, dir: WsDir::In, text: s.as_str().to_string(), binary: false, elapsed_ms: t.elapsed_ms() });
                    }
                    Some(Ok(Message::Binary(b))) => {
                        t.add_bytes(b.len());
                        t.emit(NetEvent::Ws { id: t.id, dir: WsDir::In, text: binary_preview(&b), binary: true, elapsed_ms: t.elapsed_ms() });
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = match frame {
                            Some(f) => (Some(u16::from(f.code)), f.reason.as_str().to_string()),
                            None => (None, String::new()),
                        };
                        t.finish(Outcome::Closed { code, reason });
                        // Keep reading briefly so tungstenite can send its close reply.
                        let _ = tokio::time::timeout(WS_CLOSE_GRACE, async { while let Some(Ok(_)) = stream.next().await {} }).await;
                        return;
                    }
                    Some(Err(e)) => return t.finish(Outcome::Error(describe_ws(&e, &host))),
                    None => return t.finish(Outcome::Closed { code: None, reason: "connection closed without a close frame".into() }),
                },
            }
        }
    }

    fn describe_ws(e: &tungstenite::Error, host: &str) -> String {
        match e {
            tungstenite::Error::Http(resp) => {
                let s = resp.status();
                format!("handshake rejected: HTTP {} {}", s.as_u16(), s.canonical_reason().unwrap_or("")).trim_end().to_string()
            }
            tungstenite::Error::Url(u) => format!("invalid URL: {u}"),
            tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => "connection closed".into(),
            other => describe(other, host),
        }
    }

    /// Valid, printable UTF-8 as is; anything else as a hex dump of the first 256 bytes.
    pub(super) fn binary_preview(b: &[u8]) -> String {
        if let Ok(s) = std::str::from_utf8(b)
            && !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return s.to_string();
        }
        let mut out = String::with_capacity(b.len().min(256) * 3 + 24);
        for (i, byte) in b.iter().take(256).enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(&format!("{byte:02x}"));
        }
        if b.len() > 256 {
            out.push_str(&format!(" … ({} bytes)", b.len()));
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

/// A short human-readable description of a network error, found by walking its source chain.
fn describe(e: &(dyn StdError + 'static), host: &str) -> String {
    let mut deepest = e.to_string();
    let mut cur: Option<&(dyn StdError + 'static)> = Some(e);
    while let Some(err) = cur {
        if let Some(r) = err.downcast_ref::<rustls::Error>() {
            return tls_message(r);
        }
        if let Some(r) = err.downcast_ref::<reqwest::Error>() {
            if r.is_timeout() {
                return "timeout".into();
            }
            if r.is_builder()
                && let Some(src) = r.source()
            {
                return format!("invalid URL: {src}");
            }
        }
        if err.downcast_ref::<tokio::time::error::Elapsed>().is_some() {
            return "timeout".into();
        }
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind as K;
            match io.kind() {
                K::ConnectionRefused => return format!("connection refused ({host})"),
                K::TimedOut => return "timeout".into(),
                K::ConnectionReset => return "connection reset by peer".into(),
                K::ConnectionAborted => return "connection aborted".into(),
                K::HostUnreachable => return format!("host unreachable ({host})"),
                K::NetworkUnreachable => return "network unreachable".into(),
                _ => {}
            }
            // io::Error::source() skips the wrapped error itself; look inside.
            if let Some(inner) = io.get_ref() {
                let inner: &(dyn StdError + 'static) = inner;
                deepest = inner.to_string();
                cur = Some(inner);
                continue;
            }
        }
        let msg = err.to_string();
        if msg.contains("dns error") || msg.contains("failed to lookup address") || msg.contains("nodename nor servname") {
            return format!("DNS lookup failed ({})", host.rsplit_once(':').map_or(host, |(h, _)| h));
        }
        if msg.contains("invalid URL") || msg.contains("relative URL without a base") || msg.contains("empty host") {
            return format!("invalid URL: {msg}");
        }
        deepest = msg;
        cur = err.source();
    }
    deepest
}

fn tls_message(e: &rustls::Error) -> String {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(c) => match c {
            C::Expired | C::ExpiredContext { .. } => "certificate expired (use Insecure)".into(),
            C::NotValidYet | C::NotValidYetContext { .. } => "certificate not valid yet (use Insecure)".into(),
            C::NotValidForName | C::NotValidForNameContext { .. } => {
                "certificate is for a different host (use Insecure)".into()
            }
            C::Revoked => "certificate revoked".into(),
            _ => "certificate not trusted (use Insecure)".into(),
        },
        rustls::Error::AlertReceived(a) => format!("TLS handshake failed: server sent {a:?}"),
        other => format!("TLS error: {other}"),
    }
}

mod tls {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use std::sync::Arc;

    /// A rustls client config (aws-lc-rs) verifying with the OS trust store, or not at all.
    pub(super) fn client_config(insecure: bool) -> Result<rustls::ClientConfig, rustls::Error> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions()?;
        let cfg = if insecure {
            builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider))).with_no_client_auth()
        } else {
            use rustls_platform_verifier::BuilderVerifierExt;
            builder.with_platform_verifier()?.with_no_client_auth()
        };
        Ok(cfg)
    }

    /// Accepts any certificate (the user asked for Insecure).
    #[derive(Debug)]
    struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for NoVerify {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_mapping() {
        assert_eq!(ws::ws_url("http://a/b"), "ws://a/b");
        assert_eq!(ws::ws_url("HTTPS://a/b"), "wss://a/b");
        assert_eq!(ws::ws_url("localhost:1/x"), "ws://localhost:1/x");
        assert_eq!(ws::ws_url("wss://a"), "wss://a");
    }

    #[test]
    fn binary_preview_forms() {
        assert_eq!(ws::binary_preview(b"hello"), "hello");
        assert_eq!(ws::binary_preview(&[0, 1, 255]), "00 01 ff");
        let big = vec![0u8; 300];
        assert!(ws::binary_preview(&big).ends_with(" … (300 bytes)"));
    }

    #[test]
    fn authority_formats() {
        assert_eq!(authority("http://localhost:9/x"), "localhost:9");
        assert_eq!(authority("https://example.com"), "example.com:443");
        assert_eq!(authority("wss://example.com"), "example.com:443");
    }

    #[test]
    fn invalid_headers_are_errors() {
        let spec = RequestSpec { headers: vec![("bad name".into(), "x".into())], ..Default::default() };
        assert!(build_headers(&spec, &[]).is_err());
        let spec = RequestSpec { headers: vec![("A".into(), "1".into()), ("a".into(), "2".into())], ..Default::default() };
        let h = build_headers(&spec, &[]).unwrap();
        assert_eq!(h.get_all("a").iter().count(), 2);
        assert_eq!(h.get("user-agent").unwrap(), USER_AGENT);
    }
}
