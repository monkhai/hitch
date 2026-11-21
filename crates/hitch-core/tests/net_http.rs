//! The network engine against a real local HTTP server: requests, bodies, headers, redirects,
//! compression, errors, cancellation and supersession.

mod support;

use std::time::Duration;

use hitch_core::net::{NetEvent, Outcome};
use support::*;

#[test]
fn get_echo() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, get(srv.url("/echo?x=1")));
    let (status, version, headers) = head(&evs);
    assert_eq!(status, 200);
    assert_eq!(version, "HTTP/1.1");
    assert!(headers.iter().any(|(k, v)| k == "content-type" && v == "application/json"));
    let json = json_body(&evs);
    assert_eq!(json["method"], "GET");
    assert_eq!(echoed(&json, "user-agent"), vec!["hitch/0.1"]);
    assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Ok, bytes, .. } if *bytes > 0));
    assert!(matches!(&evs[0], NetEvent::Head { reason, .. } if reason == "OK"));
}

#[test]
fn url_without_scheme_is_http() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, get(format!("{}/echo", srv.addr)));
    assert_eq!(head(&evs).0, 200);
}

#[test]
fn post_with_body_and_headers_echoed() {
    let srv = server();
    let mut h = Harness::new();
    let spec = hitch_core::model::RequestSpec {
        method: "post".into(),
        url: srv.url("/echo"),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("X-Dup".into(), "a".into()),
            ("X-Dup".into(), "b".into()),
            ("User-Agent".into(), "mine/1".into()),
        ],
        body: Some(br#"{"hello":"world"}"#.to_vec()),
        ..Default::default()
    };
    let evs = h.run(1, spec);
    let json = json_body(&evs);
    assert_eq!(json["method"], "POST");
    assert_eq!(json["body"], r#"{"hello":"world"}"#);
    assert_eq!(echoed(&json, "content-type"), vec!["application/json"]);
    assert_eq!(echoed(&json, "x-dup"), vec!["a", "b"], "duplicates kept, in order");
    assert_eq!(echoed(&json, "user-agent"), vec!["mine/1"], "no default UA when one is given");
}

#[test]
fn body_without_content_type_gets_none() {
    let srv = server();
    let mut h = Harness::new();
    let spec = hitch_core::model::RequestSpec {
        method: "PUT".into(),
        url: srv.url("/echo"),
        body: Some(b"raw".to_vec()),
        ..Default::default()
    };
    let json = json_body(&h.run(1, spec));
    assert_eq!(json["method"], "PUT");
    assert_eq!(json["body"], "raw");
    assert!(echoed(&json, "content-type").is_empty());
}

#[test]
fn status_codes_are_not_errors() {
    let srv = server();
    let mut h = Harness::new();
    for (i, code) in [201u16, 204, 404, 418, 500].into_iter().enumerate() {
        let evs = h.run(i as u64, get(srv.url(&format!("/status/{code}"))));
        assert_eq!(head(&evs).0, code);
        assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Ok, .. }));
    }
    let evs = h.of(3);
    assert!(matches!(&evs[0], NetEvent::Head { reason, .. } if reason == "I'm a teapot"));
}

#[test]
fn gzip_is_decompressed() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, get(srv.url("/gzip")));
    let (bytes, truncated) = body(&evs);
    assert_eq!(String::from_utf8(bytes).unwrap(), GZIP_TEXT);
    assert!(!truncated);
}

#[test]
fn redirect_followed() {
    let srv = server();
    let mut h = Harness::new();
    let evs = h.run(1, get(srv.url("/redirect")));
    assert_eq!(head(&evs).0, 200);
    assert_eq!(json_body(&evs)["method"], "GET");
}

#[test]
fn head_request_has_empty_body() {
    let srv = server();
    let mut h = Harness::new();
    let mut spec = get(srv.url("/echo"));
    spec.method = "HEAD".into();
    let evs = h.run(1, spec);
    assert_eq!(head(&evs).0, 200);
    assert!(body(&evs).0.is_empty());
}

#[test]
fn big_body_is_truncated_at_cap() {
    let srv = server();
    let mut h = Harness::new();
    let cap = hitch_core::net::BODY_CAP;
    let evs = h.run(1, get(srv.url(&format!("/big/{}", cap + 1000))));
    let (bytes, truncated) = body(&evs);
    assert!(truncated);
    assert_eq!(bytes.len(), cap);
    let evs = h.run(2, get(srv.url("/big/1000")));
    let (bytes, truncated) = body(&evs);
    assert!(!truncated);
    assert_eq!(bytes.len(), 1000);
}

#[test]
fn connection_refused() {
    let port = closed_port();
    let mut h = Harness::new();
    let evs = h.run(1, get(format!("http://127.0.0.1:{port}/")));
    assert_eq!(evs.len(), 1, "only Finished: {evs:?}");
    match finished(&evs) {
        NetEvent::Finished { outcome: Outcome::Error(e), .. } => assert_eq!(e, &format!("connection refused (127.0.0.1:{port})")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn dns_failure() {
    let mut h = Harness::new();
    // `.invalid` is reserved (RFC 6761) and never resolves; no traffic leaves the machine
    // beyond the local resolver.
    let evs = h.run(1, get("http://hitch-test.invalid/"));
    match finished(&evs) {
        NetEvent::Finished { outcome: Outcome::Error(e), .. } => assert!(e.starts_with("DNS lookup failed"), "{e}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn invalid_inputs_are_errors() {
    let srv = server();
    let mut h = Harness::new();
    let mut spec = get(srv.url("/echo"));
    spec.headers = vec![("bad name".into(), "x".into())];
    let evs = h.run(1, spec);
    assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Error(e), .. } if e.contains("invalid header name")));

    let evs = h.run(2, get("http://"));
    assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Error(e), .. } if e.contains("invalid URL")), "{evs:?}");

    let mut spec = get(srv.url("/echo"));
    spec.method = "G T".into();
    let evs = h.run(3, spec);
    assert!(matches!(finished(&evs), NetEvent::Finished { outcome: Outcome::Error(e), .. } if e.contains("invalid method")));
}

#[test]
fn cancel_before_response() {
    let srv = server();
    let mut h = Harness::new();
    h.send(1, get(srv.url("/slow")));
    h.settle(Duration::from_millis(100));
    h.engine.cancel(1);
    h.wait_finished_n(1, 1);
    let evs = h.of(1);
    assert_eq!(evs.len(), 1);
    assert!(matches!(&evs[0], NetEvent::Finished { outcome: Outcome::Cancelled, elapsed_ms, .. } if *elapsed_ms >= 100.0));
    // Cancelling again (or an unknown id) is a no-op.
    h.engine.cancel(1);
    h.engine.cancel(99);
    h.settle(Duration::from_millis(200));
    assert_eq!(h.of(1).len(), 1);
}

#[test]
fn cancel_mid_stream_stops_events() {
    let srv = server();
    let mut h = Harness::new();
    h.send(1, get(srv.url("/sse-forever")));
    h.wait_until("3 ticks", |evs| evs.iter().filter(|e| matches!(e, NetEvent::Sse { .. })).count() >= 3);
    h.engine.cancel(1);
    h.wait_finished_n(1, 1);
    let n = h.of(1).len();
    h.settle(Duration::from_millis(300));
    let evs = h.of(1);
    assert_eq!(evs.len(), n, "no events after cancel");
    assert!(matches!(evs.last(), Some(NetEvent::Finished { outcome: Outcome::Cancelled, bytes, .. }) if *bytes > 0));
}

#[test]
fn supersede_same_id() {
    let srv = server();
    let mut h = Harness::new();
    h.send(1, get(srv.url("/sse-forever")));
    h.wait_until("a tick", |evs| evs.iter().any(|e| matches!(e, NetEvent::Sse { .. })));
    h.send(1, get(srv.url("/echo")));
    h.wait_finished_n(1, 2);
    h.settle(Duration::from_millis(200));
    let evs = h.of(1);
    let fin: Vec<_> = evs
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            NetEvent::Finished { outcome, .. } => Some((i, outcome.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(fin.len(), 2);
    assert_eq!(fin[0].1, Outcome::Cancelled);
    assert_eq!(fin[1].1, Outcome::Ok);
    // After the first Finished, only the second request's events: Head, Body, Finished.
    let second = &evs[fin[0].0 + 1..];
    assert!(matches!(second, [NetEvent::Head { .. }, NetEvent::Body { .. }, NetEvent::Finished { .. }]), "{second:#?}");
}

#[test]
fn rapid_supersede_many_times() {
    let srv = server();
    let mut h = Harness::new();
    for _ in 0..20 {
        h.send(7, get(srv.url("/slow")));
    }
    h.send(7, get(srv.url("/echo")));
    h.wait_finished_n(7, 21);
    let evs = h.of(7);
    let cancelled = evs.iter().filter(|e| matches!(e, NetEvent::Finished { outcome: Outcome::Cancelled, .. })).count();
    assert_eq!(cancelled, 20);
    assert!(matches!(evs.last(), Some(NetEvent::Finished { outcome: Outcome::Ok, .. })));
}

#[test]
fn many_parallel_requests() {
    let srv = server();
    let mut h = Harness::new();
    for id in 0..50 {
        h.send(id, get(srv.url(&format!("/status/{}", 200 + (id % 5)))));
    }
    h.wait_until("all 50", |evs| evs.iter().filter(|e| matches!(e, NetEvent::Finished { .. })).count() == 50);
    for id in 0..50 {
        assert_eq!(head(&h.of(id)).0, 200 + (id as u16 % 5));
    }
}

#[test]
fn drop_engine_with_requests_in_flight() {
    let srv = server();
    let engine = hitch_core::net::Engine::new(|| {});
    engine.send(1, get(srv.url("/slow")));
    engine.send(2, get(srv.url("/sse-forever")));
    std::thread::sleep(Duration::from_millis(100));
    let t = std::time::Instant::now();
    drop(engine);
    assert!(t.elapsed() < Duration::from_secs(2), "drop took {:?}", t.elapsed());
}

#[test]
fn engine_calls_never_block() {
    // Sending to a black-holed request and then hammering the API stays fast.
    let srv = server();
    let mut h = Harness::new();
    let t = std::time::Instant::now();
    for id in 0..100 {
        h.send(id, get(srv.url("/slow")));
        h.engine.ws_send(id, "x".into());
        h.pump(Duration::ZERO);
    }
    for id in 0..100 {
        h.engine.cancel(id);
    }
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    h.wait_until("100 cancels", |evs| evs.iter().filter(|e| matches!(e, NetEvent::Finished { .. })).count() == 100);
}
