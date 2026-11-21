//! Server-Sent Events and WebSockets through the engine, against a real local server.

mod support;

use std::time::Duration;

use hitch_core::net::{NetEvent, Outcome, WsDir};
use hitch_core::sse::SseEvent;
use support::*;

fn sse_events(evs: &[NetEvent]) -> Vec<SseEvent> {
    evs.iter()
        .filter_map(|e| match e {
            NetEvent::Sse { event, .. } => Some(event.clone()),
            _ => None,
        })
        .collect()
}

fn expected_sse() -> Vec<SseEvent> {
    vec![
        SseEvent { event: "message".into(), data: "one".into(), id: None, retry: None },
        SseEvent { event: "greet".into(), data: "line1\nline2".into(), id: Some("7".into()), retry: None },
        SseEvent { event: "message".into(), data: "three".into(), id: None, retry: None },
        SseEvent { event: "message".into(), data: "four".into(), id: None, retry: Some(1000) },
    ]
}

#[test]
fn sse_kind_event_sequence() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, sse_spec(srv.url("/sse")));
    let (status, _, headers) = head(&evs);
    assert_eq!(status, 200);
    assert!(headers.iter().any(|(k, v)| k == "content-type" && v == "text/event-stream"));
    assert_eq!(sse_events(&evs), expected_sse());
    assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Closed { code: None, .. }, .. }));
    // Elapsed times are monotonic.
    let times: Vec<f64> = evs
        .iter()
        .map(|e| match e {
            NetEvent::Head { elapsed_ms, .. } | NetEvent::Sse { elapsed_ms, .. } | NetEvent::Finished { elapsed_ms, .. } => {
                *elapsed_ms
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
}

#[test]
fn sse_kind_sends_accept_header() {
    let srv = server();
    let mut h = Harness::new();
    // /echo answers JSON, which is shown as a body rather than parsed as SSE.
    let json = json_body(&h.run(1, sse_spec(srv.url("/echo"))));
    assert_eq!(json["method"], "GET");
    assert_eq!(echoed(&json, "accept"), vec!["text/event-stream"]);
    // A user-given Accept wins.
    let mut spec = sse_spec(srv.url("/echo"));
    spec.headers.push(("Accept".into(), "*/*".into()));
    let json = json_body(&h.run(2, spec));
    assert_eq!(echoed(&json, "accept"), vec!["*/*"]);
}

#[test]
fn sse_kind_error_status_gives_body() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, sse_spec(srv.url("/status/404")));
    assert_eq!(head(&evs).0, 404);
    assert_eq!(body(&evs).0, b"status 404");
}

#[test]
fn plain_get_of_event_stream_is_sse() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, get(srv.url("/sse")));
    assert_eq!(sse_events(&evs), expected_sse());
    assert!(!evs.iter().any(|e| matches!(e, NetEvent::Body { .. })));
}

fn ws_frames(evs: &[NetEvent]) -> Vec<(WsDir, String, bool)> {
    evs.iter()
        .filter_map(|e| match e {
            NetEvent::Ws { dir, text, binary, .. } => Some((*dir, text.clone(), *binary)),
            _ => None,
        })
        .collect()
}

fn ws_count(evs: &[NetEvent], id: u64) -> usize {
    evs.iter().filter(|e| matches!(e, NetEvent::Ws { id: i, .. } if *i == id)).count()
}

#[test]
fn websocket_echo_and_server_close() {
    let srv = server();
    let mut h = Harness::new();
    let mut spec = ws_spec(srv.url("/ws")); // http:// is upgraded to ws://
    spec.headers.push(("X-Token".into(), "secret".into()));
    spec.headers.push(("Sec-WebSocket-Key".into(), "ignored".into()));
    h.send(1, spec);
    // Sent before the handshake completes: queued, not lost.
    h.engine.ws_send(1, "hello".into());
    h.wait_until("Head", |evs| evs.iter().any(|e| matches!(e, NetEvent::Head { .. })));
    let (status, version, headers) = head(&h.of(1));
    assert_eq!(status, 101);
    assert_eq!(version, "HTTP/1.1");
    assert!(headers.iter().any(|(k, v)| k == "upgrade" && v.eq_ignore_ascii_case("websocket")));

    h.engine.ws_send(1, "token".into());
    h.engine.ws_send(1, "binary".into());
    h.wait_until("echoes", |evs| ws_count(evs, 1) >= 6);
    let frames = ws_frames(&h.of(1));
    let ins: Vec<_> = frames.iter().filter(|f| f.0 == WsDir::In).cloned().collect();
    let outs: Vec<_> = frames.iter().filter(|f| f.0 == WsDir::Out).map(|f| f.1.clone()).collect();
    assert_eq!(outs, vec!["hello", "token", "binary"]);
    assert_eq!(
        ins,
        vec![
            (WsDir::In, "echo: hello".to_string(), false),
            (WsDir::In, "secret".to_string(), false),
            (WsDir::In, "00 01 02 ff".to_string(), true),
        ]
    );
    // Each Out comes before the echo it caused.
    let pos = |dir: WsDir, text: &str| frames.iter().position(|f| f.0 == dir && f.1 == text).unwrap();
    assert!(pos(WsDir::Out, "hello") < pos(WsDir::In, "echo: hello"));

    h.engine.ws_send(1, "close".into());
    h.wait_finished_n(1, 1);
    let evs = h.of(1);
    assert_eq!(finished_outcome(&evs), Outcome::Closed { code: Some(4000), reason: "bye".into() });
    assert!(matches!(finished(&evs), NetEvent::Finished { bytes, .. } if *bytes > 0));
}

fn finished_outcome(evs: &[NetEvent]) -> Outcome {
    match finished(evs) {
        NetEvent::Finished { outcome, .. } => outcome.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn websocket_cancel_sends_close_and_stops() {
    let srv = server();
    let mut h = Harness::new();
    h.send(1, ws_spec(srv.url("/ws").replace("http://", "ws://")));
    h.engine.ws_send(1, "a".into());
    h.wait_until("echo", |evs| ws_count(evs, 1) >= 2);
    h.engine.cancel(1);
    // A send after cancel is ignored.
    h.engine.ws_send(1, "late".into());
    h.wait_finished_n(1, 1);
    let n = h.of(1).len();
    h.settle(Duration::from_millis(300));
    let evs = h.of(1);
    assert_eq!(evs.len(), n);
    assert_eq!(finished_outcome(&evs), Outcome::Cancelled);
}

#[test]
fn websocket_supersede() {
    let srv = server();
    let mut h = Harness::new();
    h.send(1, ws_spec(srv.url("/ws")));
    h.wait_until("Head", |evs| evs.iter().any(|e| matches!(e, NetEvent::Head { .. })));
    h.send(1, ws_spec(srv.url("/ws")));
    h.engine.ws_send(1, "second".into());
    h.wait_until("echo on second", |evs| {
        evs.iter().any(|e| matches!(e, NetEvent::Ws { text, .. } if text == "echo: second"))
    });
    h.engine.cancel(1);
    h.wait_finished_n(1, 2);
}

#[test]
fn websocket_connection_refused_and_bad_handshake() {
    let srv = server();
    let mut h = Harness::new();
    let port = closed_port();
    let evs = h.run(1, ws_spec(format!("ws://127.0.0.1:{port}/")));
    assert_eq!(finished_outcome(&evs), Outcome::Error(format!("connection refused (127.0.0.1:{port})")));
    let evs = h.run(2, ws_spec(srv.url("/status/404")));
    assert_eq!(finished_outcome(&evs), Outcome::Error("handshake rejected: HTTP 404 Not Found".into()));
}

#[test]
fn websocket_cancel_during_handshake() {
    // A listener that accepts but never answers: the handshake hangs until cancelled.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let mut h = Harness::new();
    h.send(1, ws_spec(format!("ws://127.0.0.1:{port}/")));
    h.engine.ws_send(1, "queued".into());
    h.settle(Duration::from_millis(100));
    h.engine.cancel(1);
    h.wait_finished_n(1, 1);
    h.settle(Duration::from_millis(200));
    assert_eq!(h.of(1).len(), 1);
    drop(l);
}
