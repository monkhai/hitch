//! Shared test support for the network engine: a real local HTTP/HTTPS/WebSocket server and a
//! harness that drives an `Engine` and checks the per-request event-order invariant on every
//! event it ever sees.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{self, any};
use hitch_core::model::{Kind, KindOrDefault, RequestSpec};
use hitch_core::net::{Engine, NetEvent, ReqId};

// ---------------------------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------------------------

pub struct Server {
    pub addr: SocketAddr,
}

impl Server {
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
    pub fn https_url(&self, path: &str) -> String {
        format!("https://localhost:{}{}", self.addr.port(), path)
    }
}

async fn echo(req: Request) -> Response {
    let method = req.method().to_string();
    let version = format!("{:?}", req.version());
    let headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    let body = axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::json!({
        "method": method,
        "version": version,
        "headers": headers,
        "body": String::from_utf8_lossy(&body),
    });
    ([(header::CONTENT_TYPE, "application/json")], json.to_string()).into_response()
}

async fn status(Path(code): Path<u16>) -> Response {
    (StatusCode::from_u16(code).unwrap(), format!("status {code}")).into_response()
}

pub const GZIP_TEXT: &str = "hello gzip world, hello gzip world, hello gzip world";

async fn gzip() -> Response {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(GZIP_TEXT.as_bytes()).unwrap();
    let bytes = enc.finish().unwrap();
    ([(header::CONTENT_ENCODING, "gzip"), (header::CONTENT_TYPE, "text/plain")], bytes).into_response()
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_secs(30)).await;
    "finally"
}

/// The SSE stream the `/sse` route sends, split into awkward chunks (CRLF split across chunks).
pub const SSE_CHUNKS: &[&str] = &[
    ": hello\r\n\r\n",
    "data: one\r\n\r",
    "\nevent: greet\nid: 7\ndata: line1\ndata: line2\n\n",
    "data: thr",
    "ee\n\nretry: 1000\ndata: four\n\n",
    "data: never dispatched\n",
];

fn sse_response(chunks: Vec<Bytes>, gap: Duration) -> Response {
    let stream = futures_util::stream::unfold(chunks.into_iter(), move |mut it| async move {
        let next = it.next()?;
        tokio::time::sleep(gap).await;
        Some((Ok::<_, std::io::Error>(next), it))
    });
    ([(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-cache")], Body::from_stream(stream))
        .into_response()
}

async fn sse() -> Response {
    sse_response(SSE_CHUNKS.iter().map(|s| Bytes::from_static(s.as_bytes())).collect(), Duration::from_millis(5))
}

async fn sse_forever() -> Response {
    let stream = futures_util::stream::unfold(0u64, |n| async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Some((Ok::<_, std::io::Error>(Bytes::from(format!("data: tick {n}\n\n"))), n + 1))
    });
    ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(stream)).into_response()
}

async fn big(Path(n): Path<usize>) -> Response {
    ([(header::CONTENT_TYPE, "application/octet-stream")], vec![b'x'; n]).into_response()
}

async fn ws(upgrade: WebSocketUpgrade, headers: HeaderMap) -> Response {
    let token = headers.get("x-token").map(|v| v.to_str().unwrap().to_string());
    upgrade.on_upgrade(move |socket| ws_echo(socket, token)).into_response()
}

/// Echoes text and binary frames. `"close"` makes the server close with 4000 "bye"; `"token"`
/// replies with the `X-Token` handshake header; `"binary"` sends a binary frame.
async fn ws_echo(mut socket: WebSocket, token: Option<String>) {
    while let Some(Ok(msg)) = socket.recv().await {
        let reply = match msg {
            Message::Text(t) if t.as_str() == "close" => {
                let _ = socket.send(Message::Close(Some(CloseFrame { code: 4000, reason: "bye".into() }))).await;
                // Wait for the client's close reply.
                while let Some(Ok(_)) = socket.recv().await {}
                return;
            }
            Message::Text(t) if t.as_str() == "token" => Message::Text(token.clone().unwrap_or_default().into()),
            Message::Text(t) if t.as_str() == "binary" => Message::Binary(Bytes::from_static(&[0, 1, 2, 0xff])),
            Message::Text(t) => Message::Text(format!("echo: {}", t.as_str()).into()),
            Message::Binary(b) => Message::Binary(b),
            Message::Close(_) => return,
            _ => continue,
        };
        if socket.send(reply).await.is_err() {
            return;
        }
    }
}

fn app() -> Router {
    Router::new()
        .route("/echo", any(echo))
        .route("/status/{code}", any(status))
        .route("/gzip", routing::get(gzip))
        .route("/slow", routing::get(slow))
        .route("/redirect", routing::get(|| async { Redirect::temporary("/echo") }))
        .route("/sse", routing::get(sse))
        .route("/sse-forever", routing::get(sse_forever))
        .route("/big/{n}", routing::get(big))
        .route("/ws", routing::get(ws))
}

/// Starts the plain HTTP server on its own runtime thread (lives until the process exits).
pub fn server() -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app()).await.unwrap();
        });
    });
    Server { addr }
}

/// Starts an HTTPS server (HTTP/1.1 + HTTP/2 via ALPN) with a self-signed certificate for
/// `localhost` generated now.
pub fn tls_server() -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
    let cert_pem = cert.cert.pem().into_bytes();
    let key_pem = cert.signing_key.serialize_pem().into_bytes();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async move {
            let config = axum_server::tls_rustls::RustlsConfig::from_pem(cert_pem, key_pem).await.unwrap();
            axum_server::tls_rustls::from_tcp_rustls(listener, config)
                .unwrap()
                .serve(app().into_make_service())
                .await
                .unwrap();
        });
    });
    Server { addr }
}

/// A port with nothing listening on it.
pub fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

// ---------------------------------------------------------------------------------------------
// Specs
// ---------------------------------------------------------------------------------------------

pub fn get(url: impl Into<String>) -> RequestSpec {
    RequestSpec { method: "GET".into(), url: url.into(), ..Default::default() }
}

pub fn sse_spec(url: impl Into<String>) -> RequestSpec {
    RequestSpec { method: "SSE".into(), url: url.into(), kind: KindOrDefault(Kind::Sse), ..Default::default() }
}

pub fn ws_spec(url: impl Into<String>) -> RequestSpec {
    RequestSpec { method: "WS".into(), url: url.into(), kind: KindOrDefault(Kind::WebSocket), ..Default::default() }
}

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Drives an engine and records every event. On drop it checks, for every id, that each `send`
/// produced exactly one `Finished`, that `Finished` is the last event of its request, and that
/// a `Head` (if any) comes first and a `Body` (if any) is the only payload event.
pub struct Harness {
    pub engine: Engine,
    woken: Receiver<()>,
    pub events: Vec<NetEvent>,
    sends: HashMap<ReqId, usize>,
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness {
    pub fn new() -> Harness {
        let (tx, woken) = channel();
        let tx = std::sync::Mutex::new(tx);
        let engine = Engine::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        Harness { engine, woken, events: Vec::new(), sends: HashMap::new() }
    }

    pub fn send(&mut self, id: ReqId, spec: RequestSpec) {
        *self.sends.entry(id).or_default() += 1;
        self.engine.send(id, spec);
    }

    /// Moves queued events into `self.events`, waiting up to `wait` for a wake.
    pub fn pump(&mut self, wait: Duration) -> usize {
        let mut got = self.engine.drain();
        if got.is_empty() {
            let _ = self.woken.recv_timeout(wait);
            got = self.engine.drain();
        }
        let n = got.len();
        self.events.extend(got);
        n
    }

    /// Pumps until `cond(events)` holds; panics after `TIMEOUT`.
    pub fn wait_until(&mut self, what: &str, cond: impl Fn(&[NetEvent]) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !cond(&self.events) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}; events: {:#?}", self.events);
            self.pump(Duration::from_millis(50));
        }
    }

    /// Number of `Finished` events seen for `id`.
    pub fn finished_count(&self, id: ReqId) -> usize {
        self.events.iter().filter(|e| matches!(e, NetEvent::Finished { id: i, .. } if *i == id)).count()
    }

    /// Waits for the `n`th `Finished` of `id`.
    pub fn wait_finished_n(&mut self, id: ReqId, n: usize) {
        self.wait_until(&format!("Finished #{n} of {id}"), |evs| {
            evs.iter().filter(|e| matches!(e, NetEvent::Finished { id: i, .. } if *i == id)).count() >= n
        });
    }

    /// Runs `spec` to completion and returns its events.
    pub fn run(&mut self, id: ReqId, spec: RequestSpec) -> Vec<NetEvent> {
        let before = self.finished_count(id);
        self.send(id, spec);
        self.wait_finished_n(id, before + 1);
        self.of(id)
    }

    /// Every event of `id` seen so far.
    pub fn of(&self, id: ReqId) -> Vec<NetEvent> {
        self.events.iter().filter(|e| e.id() == id).cloned().collect()
    }

    /// Lets the engine run for `d`, collecting anything that shows up.
    pub fn settle(&mut self, d: Duration) {
        let deadline = Instant::now() + d;
        while Instant::now() < deadline {
            self.pump(Duration::from_millis(20));
        }
    }

    pub fn check_invariants(&self) {
        let mut ids: Vec<ReqId> = self.sends.keys().copied().collect();
        for e in &self.events {
            assert!(self.sends.contains_key(&e.id()), "event for an id never sent: {e:?}");
        }
        ids.sort();
        for id in ids {
            let evs = self.of(id);
            let sends = self.sends[&id];
            let finished = evs.iter().filter(|e| matches!(e, NetEvent::Finished { .. })).count();
            assert_eq!(finished, sends, "id {id}: {sends} sends but {finished} Finished; events {evs:#?}");
            assert!(matches!(evs.last(), Some(NetEvent::Finished { .. })), "id {id}: Finished is not last: {evs:#?}");
            // Each request's run is a segment ending in Finished.
            for seg in evs.split_inclusive(|e| matches!(e, NetEvent::Finished { .. })) {
                let body = &seg[..seg.len() - 1];
                for (i, e) in body.iter().enumerate() {
                    match e {
                        NetEvent::Head { .. } => assert_eq!(i, 0, "id {id}: Head not first in {seg:#?}"),
                        NetEvent::Body { .. } => {
                            assert_eq!(i, body.len() - 1, "id {id}: Body not last before Finished in {seg:#?}")
                        }
                        NetEvent::Sse { .. } | NetEvent::Ws { .. } => {
                            assert!(matches!(body[0], NetEvent::Head { .. }), "id {id}: payload before Head {seg:#?}")
                        }
                        NetEvent::Finished { .. } => unreachable!(),
                    }
                }
                let kinds: Vec<_> = body.iter().map(std::mem::discriminant).collect();
                let has_body = body.iter().any(|e| matches!(e, NetEvent::Body { .. }));
                let has_stream = body.iter().any(|e| matches!(e, NetEvent::Sse { .. } | NetEvent::Ws { .. }));
                assert!(!(has_body && has_stream), "id {id}: Body mixed with stream events {kinds:?}");
            }
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        // Anything late (which would break the invariant) has a moment to show up.
        self.settle(Duration::from_millis(100));
        self.check_invariants();
    }
}

/// Splits a request's events into (head, payload, finished).
pub fn finished(evs: &[NetEvent]) -> &NetEvent {
    evs.last().expect("no events")
}

pub fn head(evs: &[NetEvent]) -> (u16, String, Vec<(String, String)>) {
    match &evs[0] {
        NetEvent::Head { status, version, headers, .. } => (*status, version.clone(), headers.clone()),
        other => panic!("expected Head first, got {other:?}"),
    }
}

pub fn body(evs: &[NetEvent]) -> (Vec<u8>, bool) {
    evs.iter()
        .find_map(|e| match e {
            NetEvent::Body { bytes, truncated, .. } => Some((bytes.clone(), *truncated)),
            _ => None,
        })
        .expect("no Body event")
}

pub fn json_body(evs: &[NetEvent]) -> serde_json::Value {
    serde_json::from_slice(&body(evs).0).expect("JSON body")
}

/// The echoed request headers named `name` (lowercase), in order.
pub fn echoed(json: &serde_json::Value, name: &str) -> Vec<String> {
    json["headers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p[0] == name)
        .map(|p| p[1].as_str().unwrap().to_string())
        .collect()
}
