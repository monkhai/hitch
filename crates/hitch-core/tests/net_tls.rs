//! HTTPS and WSS against a local server with a self-signed certificate generated at test time.

mod support;

use hitch_core::net::{NetEvent, Outcome, WsDir};
use support::*;

fn outcome(evs: &[NetEvent]) -> Outcome {
    match finished(evs) {
        NetEvent::Finished { outcome, .. } => outcome.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn https_self_signed_rejected_by_default() {
    let srv = tls_server();
    let mut h = Harness::new();
    let evs = h.run(1, get(srv.https_url("/echo")));
    assert_eq!(evs.len(), 1);
    assert_eq!(outcome(&evs), Outcome::Error("certificate not trusted (use Insecure)".into()));
}

#[test]
fn https_insecure_succeeds_over_http2() {
    let srv = tls_server();
    let mut h = Harness::new();
    let mut spec = get(srv.https_url("/echo"));
    spec.insecure = true;
    let evs = h.run(1, spec);
    let (status, version, _) = head(&evs);
    assert_eq!(status, 200);
    assert_eq!(version, "HTTP/2", "ALPN negotiates h2");
    let json = json_body(&evs);
    assert_eq!(json["version"], "HTTP/2.0");
    assert_eq!(outcome(&evs), Outcome::Ok);

    // POST with a body and SSE over h2 too; the cached insecure client is reused.
    let mut spec = get(srv.https_url("/echo"));
    spec.insecure = true;
    spec.method = "POST".into();
    spec.body = Some(b"over h2".to_vec());
    let json = json_body(&h.run(2, spec));
    assert_eq!(json["body"], "over h2");

    let mut spec = sse_spec(srv.https_url("/sse"));
    spec.insecure = true;
    let evs = h.run(3, spec);
    assert_eq!(evs.iter().filter(|e| matches!(e, NetEvent::Sse { .. })).count(), 4);
}

#[test]
fn wss_self_signed_rejected_by_default() {
    let srv = tls_server();
    let mut h = Harness::new();
    let evs = h.run(1, ws_spec(srv.https_url("/ws").replace("https://", "wss://")));
    assert_eq!(outcome(&evs), Outcome::Error("certificate not trusted (use Insecure)".into()));
}

#[test]
fn wss_insecure_echo() {
    let srv = tls_server();
    let mut h = Harness::new();
    let mut spec = ws_spec(srv.https_url("/ws")); // https:// → wss://
    spec.insecure = true;
    h.send(1, spec);
    h.engine.ws_send(1, "secure hi".into());
    h.wait_until("echo", |evs| {
        evs.iter().any(|e| matches!(e, NetEvent::Ws { dir: WsDir::In, text, .. } if text == "echo: secure hi"))
    });
    assert_eq!(head(&h.of(1)).0, 101);
    h.engine.ws_send(1, "close".into());
    h.wait_finished_n(1, 1);
    assert_eq!(outcome(&h.of(1)), Outcome::Closed { code: Some(4000), reason: "bye".into() });
}
