//! Property and corpus tests for cURL import/export.
//!
//! Round-trip property (exact equality): for every spec with
//! - `method`: non-empty, uppercase ASCII token, not `SSE`/`WS`;
//! - `url`: `http://` or `https://` followed by arbitrary text (so `kind_for` gives `Http`);
//! - headers: names are RFC 7230 tokens, values arbitrary text with no leading/trailing whitespace;
//! - `body`: `None` or arbitrary bytes (UTF-8 or not);
//! - `insecure`: any; `kind == kind_for(method, url)`,
//!
//! `parse_curl(&to_curl(&spec)) == Ok(spec)`.

use hitch_core::curl::{base64, parse_curl, to_curl};
use hitch_core::model::{Kind, KindOrDefault, RequestSpec, kind_for};
use proptest::prelude::*;

fn method() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec!["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]).prop_map(String::from),
        "[A-Z][A-Z_-]{0,10}".prop_filter("protocol pseudo-methods", |m| m != "SSE" && m != "WS"),
    ]
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![any::<String>(), "[ a-z'\"`$\\\\!#&;|<>(){}*?~=%\n\t\r-]{0,24}",]
}

fn spec() -> impl Strategy<Value = RequestSpec> {
    let header = ("[A-Za-z0-9!#$%&'*+.^_`|~-]{1,16}", text().prop_map(|v| v.trim().to_string()));
    let body = prop_oneof![
        Just(None),
        text().prop_map(|s| Some(s.into_bytes())),
        prop::collection::vec(any::<u8>(), 0..48).prop_map(Some),
    ];
    (method(), prop::sample::select(vec!["http://", "https://", "HTTPS://"]), text(), prop::collection::vec(header, 0..5), body, any::<bool>())
        .prop_map(|(method, scheme, rest, headers, body, insecure)| {
            let url = format!("{scheme}{rest}");
            let kind = KindOrDefault(kind_for(&method, &url));
            RequestSpec { method, url, headers, body, kind, insecure }
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

    #[test]
    fn round_trip(s in spec()) {
        prop_assert_eq!(s.kind(), Kind::Http);
        let cmd = to_curl(&s);
        prop_assert_eq!(parse_curl(&cmd), Ok(s), "command:\n{}", cmd);
    }

    /// Export is deterministic and parse never panics on exports of odd specs (any kind).
    #[test]
    fn export_any_kind_parses(s in spec(), m in prop::sample::select(vec!["SSE", "WS", "GET"]), ws in any::<bool>()) {
        let mut s = s;
        s.method = m.to_string();
        if ws {
            s.url = s.url.replacen("http", "ws", 1);
        }
        s.kind = KindOrDefault(kind_for(&s.method, &s.url));
        let back = parse_curl(&to_curl(&s)).unwrap();
        prop_assert_eq!(&back.url, &s.url);
        prop_assert_eq!(back.insecure, s.insecure);
    }

    #[test]
    fn parse_never_panics(s in any::<String>()) {
        let _ = parse_curl(&s);
        let _ = parse_curl(&format!("curl {s}"));
    }

    #[test]
    fn parse_never_panics_shellish(s in "[ a-zA-Z:/.'\"$\\\\\n#=@&-]{0,40}") {
        let _ = parse_curl(&format!("curl {s}"));
    }

    #[test]
    fn base64_length_and_alphabet(b in prop::collection::vec(any::<u8>(), 0..64)) {
        let e = base64(&b);
        prop_assert_eq!(e.len(), b.len().div_ceil(3) * 4);
        prop_assert!(e.trim_end_matches('=').bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/'));
    }
}

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn chrome_copy_as_curl_bash() {
    let cmd = r#"curl 'https://api.example.com/v1/items?page=2&sort=-created' \
  -H 'accept: application/json, text/plain, */*' \
  -H 'accept-language: en-US,en;q=0.9,he;q=0.8' \
  -H 'authorization: Bearer eyJhbGciOiJIUzI1NiJ9.e30.abc' \
  -H 'content-type: application/json' \
  -b 'session=abc123; theme=dark' \
  -H 'origin: https://app.example.com' \
  -H 'priority: u=1, i' \
  -H 'sec-ch-ua: "Chromium";v="131", "Not_A Brand";v="24"' \
  -H 'sec-ch-ua-mobile: ?0' \
  -H 'user-agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36' \
  --data-raw '{"name":"widget","tags":["a","b"],"note":"it'\''s fine"}'"#;
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.method, "POST");
    assert_eq!(s.url, "https://api.example.com/v1/items?page=2&sort=-created");
    assert_eq!(s.headers.len(), 10);
    assert_eq!(s.headers[4], ("Cookie".to_string(), "session=abc123; theme=dark".to_string()));
    assert_eq!(s.headers[7].1, r#""Chromium";v="131", "Not_A Brand";v="24""#);
    assert_eq!(s.kind(), Kind::Http);
    assert_eq!(s.body.unwrap(), br#"{"name":"widget","tags":["a","b"],"note":"it's fine"}"#);
}

#[test]
fn chrome_ansi_c_quoting() {
    let cmd = r#"curl 'https://x.dev/graphql' \
  -H 'content-type: application/json' \
  -H $'x-note: caf\u00e9 \'quoted\'' \
  --data-raw $'{"query":"query {\\n  me { id }\\n}","variables":{"q":"it\'s"}}' \
  --compressed"#;
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.headers[1], ("x-note".to_string(), "café 'quoted'".to_string()));
    assert_eq!(s.body.unwrap(), br#"{"query":"query {\n  me { id }\n}","variables":{"q":"it's"}}"#);
}

#[test]
fn firefox_style() {
    let cmd = "curl 'https://x.dev/form' -X PUT -H 'User-Agent: Mozilla/5.0' -H 'Accept: */*' --compressed -H 'Content-Type: application/x-www-form-urlencoded' --data-raw 'a=1&b=two%20words'";
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.method, "PUT");
    assert_eq!(s.headers.len(), 3);
    assert_eq!(s.body.unwrap(), b"a=1&b=two%20words");
}

#[test]
fn postman_style() {
    let cmd = "curl --location --request PATCH 'https://x.dev/u/1' \\\n--header 'Content-Type: application/json' \\\n--data '{\n    \"name\": \"Ann\"\n}'";
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.method, "PATCH");
    assert_eq!(s.headers, h(&[("Content-Type", "application/json")]));
    assert_eq!(s.body.unwrap(), b"{\n    \"name\": \"Ann\"\n}");
}

#[test]
fn github_docs_style() {
    let cmd = r#"curl -L \
  -X POST \
  -H "Accept: application/vnd.github+json" \
  -H "Authorization: Bearer <YOUR-TOKEN>" \
  -H "X-GitHub-Api-Version: 2022-11-28" \
  https://api.github.com/repos/OWNER/REPO/issues \
  -d '{"title":"Found a bug","labels":["bug"]}'"#;
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.method, "POST");
    assert_eq!(s.url, "https://api.github.com/repos/OWNER/REPO/issues");
    assert_eq!(s.headers.len(), 3);
}

#[test]
fn stripe_docs_style() {
    let cmd = "curl https://api.stripe.com/v1/charges \\\n  -u sk_test_EXAMPLE: \\\n  -d amount=2000 \\\n  -d currency=usd \\\n  --data-urlencode 'description=My First Test Charge (created for API docs)'";
    let s = parse_curl(cmd).unwrap();
    assert_eq!(s.method, "POST");
    assert_eq!(s.headers, h(&[("Authorization", "Basic c2tfdGVzdF9FWEFNUExFOg==")]));
    assert_eq!(
        String::from_utf8(s.body.unwrap()).unwrap(),
        "amount=2000&currency=usd&description=My%20First%20Test%20Charge%20%28created%20for%20API%20docs%29"
    );
}

#[test]
fn json_and_sse_and_ws() {
    let s = parse_curl(r#"curl -sS --json '{"a":1}' http://localhost:3000/api"#).unwrap();
    assert_eq!(s.method, "POST");
    assert_eq!(s.headers, h(&[("Content-Type", "application/json"), ("Accept", "application/json")]));
    let s = parse_curl("curl -N -H 'Accept: text/event-stream' https://x.dev/stream").unwrap();
    assert_eq!((s.method.as_str(), s.kind()), ("GET", Kind::Http));
    let s = parse_curl("curl --include --no-buffer -H 'Connection: Upgrade' wss://x.dev/socket").unwrap();
    assert_eq!(s.kind(), Kind::WebSocket);
}

#[test]
fn zsh_prompt_and_comments() {
    let s = parse_curl("% curl -X DELETE 'https://x.dev/a/1' # remove it\n").unwrap();
    assert_eq!((s.method.as_str(), s.url.as_str()), ("DELETE", "https://x.dev/a/1"));
}
