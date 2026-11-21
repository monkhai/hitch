//! cURL import and export.
//!
//! [`parse_curl`] reads a pasted `curl ...` command (bash/zsh quoting, including `$'...'`) into
//! a [`RequestSpec`]; [`to_curl`] writes one back as a shell-safe command.
//!
//! Round trip: for an HTTP spec whose `kind` is `kind_for(method, url)` (= `Kind::Http`), whose
//! method is non-empty uppercase without whitespace, whose header names are non-empty and free
//! of whitespace and `:`, and whose header values have no leading/trailing whitespace,
//! `parse_curl(&to_curl(&spec)) == Ok(spec)`. Bodies may be arbitrary bytes.

use crate::model::{Kind, RequestSpec, has_header, kind_for};

/// Standard base64 with padding.
pub fn base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        for c in base64_chunk(chunk) {
            out.push(c as char);
        }
    }
    out
}

/// Encodes one group of 1..=3 bytes into 4 base64 chars (padded with `=`).
fn base64_chunk(chunk: &[u8]) -> [u8; 4] {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
    let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
    [
        T[(n >> 18) as usize & 63],
        T[(n >> 12) as usize & 63],
        if chunk.len() > 1 { T[(n >> 6) as usize & 63] } else { b'=' },
        if chunk.len() > 2 { T[n as usize & 63] } else { b'=' },
    ]
}

// ------------------------------------------------------------------------------- tokenizing

/// Splits a shell command line into words the way bash would (no expansion of `$VAR`).
fn shell_words(cmd: &str) -> Result<Vec<Vec<u8>>, String> {
    let b = cmd.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    let mut cur: Vec<u8> = Vec::new();
    let mut in_word = false;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                i += 1;
            }
            b'#' if !in_word => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'\\' => {
                match b.get(i + 1) {
                    Some(b'\n') => i += 2,
                    Some(b'\r') if b.get(i + 2) == Some(&b'\n') => i += 3,
                    Some(_) => {
                        // Escaped char (may be multi-byte: copy its whole UTF-8 sequence).
                        let len = utf8_len(b[i + 1]);
                        cur.extend_from_slice(&b[i + 1..(i + 1 + len).min(b.len())]);
                        in_word = true;
                        i += 1 + len;
                    }
                    None => i += 1,
                }
            }
            b'\'' => {
                in_word = true;
                let Some(end) = b[i + 1..].iter().position(|&x| x == b'\'') else {
                    return Err("unterminated single quote".into());
                };
                cur.extend_from_slice(&b[i + 1..i + 1 + end]);
                i += end + 2;
            }
            b'"' => {
                in_word = true;
                i += 1;
                loop {
                    match b.get(i) {
                        None => return Err("unterminated double quote".into()),
                        Some(b'"') => {
                            i += 1;
                            break;
                        }
                        Some(b'\\') => match b.get(i + 1) {
                            Some(b'\n') => i += 2,
                            Some(&e @ (b'"' | b'\\' | b'$' | b'`')) => {
                                cur.push(e);
                                i += 2;
                            }
                            _ => {
                                cur.push(b'\\');
                                i += 1;
                            }
                        },
                        Some(&x) => {
                            cur.push(x);
                            i += 1;
                        }
                    }
                }
            }
            b'$' if b.get(i + 1) == Some(&b'\'') => {
                in_word = true;
                i = ansi_c(b, i + 2, &mut cur)?;
            }
            b'$' if b.get(i + 1) == Some(&b'"') => i += 1, // locale string: same as "..."
            _ => {
                in_word = true;
                cur.push(c);
                i += 1;
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xF0..=0xFF => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

fn push_char(out: &mut Vec<u8>, cp: u32) {
    let c = char::from_u32(cp).unwrap_or('\u{FFFD}');
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

/// Reads the body of `$'...'` starting after the opening quote; returns the index after the
/// closing quote.
fn ansi_c(b: &[u8], mut i: usize, out: &mut Vec<u8>) -> Result<usize, String> {
    let hex = |c: u8| (c as char).to_digit(16);
    loop {
        let Some(&c) = b.get(i) else {
            return Err("unterminated $'...' string".into());
        };
        i += 1;
        if c == b'\'' {
            return Ok(i);
        }
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(&e) = b.get(i) else {
            return Err("unterminated $'...' string".into());
        };
        i += 1;
        match e {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'e' | b'E' => out.push(27),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'\\' | b'\'' | b'"' | b'?' => out.push(e),
            b'x' | b'u' | b'U' => {
                let max = match e {
                    b'x' => 2,
                    b'u' => 4,
                    _ => 8,
                };
                let mut v: u32 = 0;
                let mut n = 0;
                while n < max {
                    match b.get(i).and_then(|&c| hex(c)) {
                        Some(d) => {
                            v = v * 16 + d;
                            i += 1;
                            n += 1;
                        }
                        None => break,
                    }
                }
                if n == 0 {
                    out.push(b'\\');
                    out.push(e);
                } else if e == b'x' {
                    out.push(v as u8);
                } else {
                    push_char(out, v);
                }
            }
            b'0'..=b'7' => {
                let mut v = (e - b'0') as u32;
                let mut n = 1;
                while n < 3 {
                    match b.get(i) {
                        Some(&d @ b'0'..=b'7') => {
                            v = v * 8 + (d - b'0') as u32;
                            i += 1;
                            n += 1;
                        }
                        _ => break,
                    }
                }
                out.push(v as u8);
            }
            b'c' => {
                if let Some(&x) = b.get(i) {
                    out.push(x & 0x1f);
                    i += 1;
                }
            }
            _ => {
                out.push(b'\\');
                out.push(e);
            }
        }
    }
}

// ---------------------------------------------------------------------------------- parsing

/// Short flags that take an argument (the rest are switches).
const SHORT_WITH_ARG: &[u8] = b"AbcCdDeEFHKmoPQrtTuUwxXyYz";

/// Long flags (without `--`) that take an argument we don't use.
const LONG_IGNORED_WITH_ARG: &[&str] = &[
    "output", "max-time", "connect-timeout", "write-out", "proxy", "retry", "retry-delay",
    "retry-max-time", "cookie-jar", "dump-header", "upload-file", "cacert", "capath", "cert",
    "cert-type", "key", "key-type", "pass", "resolve", "connect-to", "limit-rate", "range",
    "speed-limit", "speed-time", "time-cond", "continue-at", "config", "proxy-user", "quote",
    "ftp-port", "telnet-option", "max-redirs", "max-filesize", "interface", "dns-servers",
    "local-port", "keepalive-time", "expect100-timeout", "request-target", "trace", "trace-ascii",
    "stderr", "proto", "proto-redir", "proto-default", "unix-socket", "abstract-unix-socket",
    "output-dir", "ciphers", "tls-max", "pinnedpubkey", "hostpubmd5", "pubkey", "netrc-file",
    "socks4", "socks4a", "socks5", "socks5-hostname", "preproxy", "proxy-header", "noproxy",
    "aws-sigv4", "happy-eyeballs-timeout-ms", "variable", "expand-url", "parallel-max",
    "retry-all-errors-delay", "sasl-authzid", "login-options", "mail-from", "mail-rcpt",
    "mail-auth", "service-name", "doh-url", "dns-interface", "dns-ipv4-addr", "dns-ipv6-addr",
    "delegation", "krb", "ftp-account", "ftp-alternative-to-user", "ftp-method", "ftp-ssl-ccc-mode",
    "random-file", "egd-file", "engine", "crlfile", "curves", "etag-save", "etag-compare",
    "form-string", "header-file", "ip-tos", "vlan-priority", "rate", "write-out-file",
];

/// Percent-encodes everything but RFC 3986 unreserved characters.
fn url_encode(s: &[u8], out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &c in s {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~') {
            out.push(c);
        } else {
            out.extend_from_slice(&[b'%', HEX[(c >> 4) as usize], HEX[(c & 15) as usize]]);
        }
    }
}

fn header_from(line: &str) -> Option<(String, String)> {
    if let Some((name, value)) = line.split_once(':') {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        return Some((name.to_string(), value.trim().to_string()));
    }
    // `Name;` is curl's way to send a header with an empty value.
    let name = line.trim().strip_suffix(';')?.trim();
    (!name.is_empty()).then(|| (name.to_string(), String::new()))
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Parses a pasted `curl ...` command into a request.
pub fn parse_curl(cmd: &str) -> Result<RequestSpec, String> {
    let words = shell_words(cmd)?;
    // Skip a prompt or anything before the `curl` word; without one, treat everything as args.
    let is_curl = |w: &Vec<u8>| {
        let w = w.as_slice();
        w == b"curl" || w == b"curl.exe" || w.ends_with(b"/curl")
    };
    let args = match words.iter().position(is_curl) {
        Some(k) => &words[k + 1..],
        None => &words[..],
    };

    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut data: Vec<Vec<u8>> = Vec::new();
    let mut json = false;
    let mut head = false;
    let mut get = false;
    let mut insecure = false;

    let mut it = args.iter();
    let mut only_positional = false;
    while let Some(word) = it.next() {
        let w = word.as_slice();
        if only_positional || !w.starts_with(b"-") || w == b"-" {
            if url.is_none() {
                url = Some(lossy(w));
            }
            continue;
        }
        if w == b"--" {
            only_positional = true;
            continue;
        }
        // Normalize to (flag name, attached argument).
        let mut pending: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        if let Some(long) = w.strip_prefix(b"--") {
            pending.push((lossy(long), None));
        } else {
            let shorts = &w[1..];
            for (k, &c) in shorts.iter().enumerate() {
                if SHORT_WITH_ARG.contains(&c) {
                    let rest = &shorts[k + 1..];
                    pending.push(((c as char).to_string(), (!rest.is_empty()).then(|| rest.to_vec())));
                    break;
                }
                pending.push(((c as char).to_string(), None));
            }
        }
        for (flag, attached) in pending {
            let takes_arg = (flag.len() == 1 && SHORT_WITH_ARG.contains(&flag.as_bytes()[0]))
                || matches!(
                    flag.as_str(),
                    "request" | "header" | "data" | "data-raw" | "data-binary" | "data-ascii"
                        | "data-urlencode" | "json" | "user" | "user-agent" | "referer" | "cookie"
                        | "url" | "form" | "oauth2-bearer"
                )
                || LONG_IGNORED_WITH_ARG.contains(&flag.as_str());
            let arg: Vec<u8> = if takes_arg {
                match attached.or_else(|| it.next().cloned()) {
                    Some(a) => a,
                    None => return Err(format!("option {} needs an argument", display_flag(&flag))),
                }
            } else {
                Vec::new()
            };
            match flag.as_str() {
                "X" | "request" => method = Some(lossy(&arg).trim().to_ascii_uppercase()),
                "H" | "header" => {
                    if let Some(h) = header_from(&lossy(&arg)) {
                        headers.push(h);
                    }
                }
                "d" | "data" | "data-raw" | "data-binary" | "data-ascii" => data.push(arg),
                "data-urlencode" => {
                    let mut enc = Vec::new();
                    if arg.first() == Some(&b'@') || (!arg.contains(&b'=') && arg.contains(&b'@')) {
                        enc = arg; // file reference: kept literally
                    } else if let Some(eq) = arg.iter().position(|&c| c == b'=') {
                        enc.extend_from_slice(&arg[..eq]);
                        if eq > 0 {
                            enc.push(b'=');
                        }
                        url_encode(&arg[eq + 1..], &mut enc);
                    } else {
                        url_encode(&arg, &mut enc);
                    }
                    data.push(enc);
                }
                "json" => {
                    json = true;
                    data.push(arg);
                }
                "u" | "user" => {
                    let mut cred = arg;
                    if !cred.contains(&b':') {
                        cred.push(b':');
                    }
                    headers.push(("Authorization".into(), format!("Basic {}", base64(&cred))));
                }
                "oauth2-bearer" => headers.push(("Authorization".into(), format!("Bearer {}", lossy(&arg)))),
                "A" | "user-agent" => headers.push(("User-Agent".into(), lossy(&arg))),
                "e" | "referer" => headers.push(("Referer".into(), lossy(&arg))),
                "b" | "cookie" => {
                    // Without `=` the argument is a cookie file, which we can't read.
                    if arg.contains(&b'=') {
                        headers.push(("Cookie".into(), lossy(&arg)));
                    }
                }
                "url" => {
                    if url.is_none() {
                        url = Some(lossy(&arg));
                    }
                }
                "F" | "form" => return Err("multipart forms (-F/--form) aren't supported yet".into()),
                "k" | "insecure" => insecure = true,
                "I" | "head" => head = true,
                "G" | "get" => get = true,
                _ => {} // ignored switch or ignored option (argument already consumed)
            }
        }
    }

    let Some(mut url) = url.filter(|u| !u.is_empty()) else {
        return Err("no URL found in the curl command".into());
    };
    let body = if data.is_empty() { None } else { Some(data.join(&b'&')) };
    if json {
        if !has_header(&headers, "Content-Type") {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        if !has_header(&headers, "Accept") {
            headers.push(("Accept".into(), "application/json".into()));
        }
    }
    let body = if get {
        if let Some(q) = body {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&lossy(&q));
        }
        None
    } else {
        body
    };
    let method = method.filter(|m| !m.is_empty()).unwrap_or_else(|| {
        if head {
            "HEAD".into()
        } else if body.is_some() {
            "POST".into()
        } else {
            "GET".into()
        }
    });
    let kind = kind_for(&method, &url);
    Ok(RequestSpec { method, url, headers, body, kind: crate::model::KindOrDefault(kind), insecure })
}

fn display_flag(flag: &str) -> String {
    if flag.len() == 1 { format!("-{flag}") } else { format!("--{flag}") }
}

// -------------------------------------------------------------------------------- exporting

/// Quotes `s` for a POSIX shell: `'...'` with `'\''` for quotes; bare when obviously safe.
fn sh_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&c))
        && !s.starts_with('-')
        && !s.starts_with('='); // zsh expands a leading `=`
    if safe {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Quotes arbitrary bytes as `$'...'` (used for bodies that aren't UTF-8).
fn ansi_c_quote(b: &[u8]) -> String {
    let mut out = String::from("$'");
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\'' => out.push_str("\\'"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7e => out.push(c as char),
            _ => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push('\'');
    out
}

/// Writes `spec` as a shell-safe curl command, one argument per line after the URL.
pub fn to_curl(spec: &RequestSpec) -> String {
    let mut args: Vec<String> = Vec::new();
    let url = if spec.url.starts_with('-') {
        format!("--url {}", sh_quote(&spec.url))
    } else {
        sh_quote(&spec.url)
    };
    args.push(format!("curl {url}"));
    let kind = spec.kind();
    let method = spec.method.trim();
    match kind {
        Kind::WebSocket => {}
        Kind::Sse => {
            args.push("-N".into());
            if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("SSE") && !method.is_empty() {
                args.push(format!("-X {}", sh_quote(method)));
            }
        }
        Kind::Http => {
            // GET is curl's default, but with a body curl would switch to POST.
            if !method.is_empty() && (method != "GET" || spec.body.is_some()) {
                args.push(format!("-X {}", sh_quote(method)));
            }
        }
    }
    for (name, value) in &spec.headers {
        let line = if value.is_empty() { format!("{name};") } else { format!("{name}: {value}") };
        args.push(format!("-H {}", sh_quote(&line)));
    }
    if kind == Kind::Sse && !has_header(&spec.headers, "Accept") {
        args.push("-H 'Accept: text/event-stream'".into());
    }
    if kind != Kind::WebSocket
        && let Some(body) = &spec.body
    {
        let quoted = match std::str::from_utf8(body) {
            Ok(s) => sh_quote(s),
            Err(_) => ansi_c_quote(body),
        };
        args.push(format!("--data-raw {quoted}"));
    }
    if spec.insecure {
        args.push("-k".into());
    }
    args.join(" \\\n  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::KindOrDefault;

    fn spec(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> RequestSpec {
        RequestSpec {
            method: method.into(),
            url: url.into(),
            headers: headers.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            body: body.map(|b| b.as_bytes().to_vec()),
            kind: KindOrDefault(kind_for(method, url)),
            insecure: false,
        }
    }

    #[test]
    fn base64_vectors() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
        assert_eq!(base64(&[0xff, 0xfe]), "//4=");
    }

    #[test]
    fn simple_get() {
        assert_eq!(parse_curl("curl https://x.dev/a").unwrap(), spec("GET", "https://x.dev/a", &[], None));
        assert_eq!(parse_curl("$ curl 'https://x.dev/a?b=1&c=2'").unwrap().url, "https://x.dev/a?b=1&c=2");
    }

    #[test]
    fn post_with_headers_and_data() {
        let s = parse_curl("curl -XPOST -HFoo:bar -H 'X-A: 1' https://x -d a=1 --data b=2").unwrap();
        assert_eq!(s, spec("POST", "https://x", &[("Foo", "bar"), ("X-A", "1")], Some("a=1&b=2")));
        let s = parse_curl("curl https://x -d '{\"a\":1}'").unwrap();
        assert_eq!(s.method, "POST");
        let s = parse_curl("curl -X put https://x").unwrap();
        assert_eq!(s.method, "PUT");
    }

    #[test]
    fn combined_switches_and_ignored_options() {
        let s = parse_curl("curl -sSLk -o /dev/null -m 5 --max-time 3 -w '%{http_code}' --compressed -v https://x").unwrap();
        assert_eq!(s.url, "https://x");
        assert!(s.insecure);
        assert_eq!(s.method, "GET");
        let s = parse_curl("curl -sX DELETE https://x --unknown-switch").unwrap();
        assert_eq!(s.method, "DELETE");
    }

    #[test]
    fn auth_agent_referer_cookie() {
        let s = parse_curl("curl -u user:pass -A ua -e https://r -b 'a=1; b=2' -b jar.txt https://x").unwrap();
        assert_eq!(
            s.headers,
            vec![
                ("Authorization".into(), "Basic dXNlcjpwYXNz".into()),
                ("User-Agent".into(), "ua".into()),
                ("Referer".into(), "https://r".into()),
                ("Cookie".into(), "a=1; b=2".into()),
            ]
        );
    }

    #[test]
    fn json_flag() {
        let s = parse_curl(r#"curl --json '{"a":1}' https://x"#).unwrap();
        assert_eq!(s.method, "POST");
        assert_eq!(s.body.as_deref(), Some(&br#"{"a":1}"#[..]));
        assert_eq!(s.headers, vec![("Content-Type".into(), "application/json".into()), ("Accept".into(), "application/json".into())]);
        let s = parse_curl(r#"curl --json '{}' -H 'accept: text/plain' https://x"#).unwrap();
        assert_eq!(s.headers.len(), 2);
    }

    #[test]
    fn get_and_head() {
        let s = parse_curl("curl -G -d a=1 --data-urlencode 'q=hello world&x' https://x/s?z=0").unwrap();
        assert_eq!(s.url, "https://x/s?z=0&a=1&q=hello%20world%26x");
        assert_eq!(s.body, None);
        assert_eq!(s.method, "GET");
        assert_eq!(parse_curl("curl -I https://x").unwrap().method, "HEAD");
    }

    #[test]
    fn quoting() {
        let s = parse_curl("curl $'https://x/\\x41\\u00e9' -H \"A: \\\"q\\\" \\$HOME\" \\\n  --data-raw 'it'\\''s'").unwrap();
        assert_eq!(s.url, "https://x/Aé");
        assert_eq!(s.headers, vec![("A".into(), "\"q\" $HOME".into())]);
        assert_eq!(s.body.as_deref(), Some(&b"it's"[..]));
        assert_eq!(parse_curl("curl 'https://x").unwrap_err(), "unterminated single quote");
    }

    #[test]
    fn errors() {
        assert!(parse_curl("curl -s").unwrap_err().contains("no URL"));
        assert!(parse_curl("curl -H").unwrap_err().contains("needs an argument"));
        assert!(parse_curl("curl -F a=b https://x").unwrap_err().contains("multipart"));
    }

    #[test]
    fn kinds() {
        assert_eq!(parse_curl("curl wss://x/ws").unwrap().kind(), Kind::WebSocket);
    }

    #[test]
    fn export() {
        assert_eq!(to_curl(&spec("GET", "https://x/a", &[], None)), "curl https://x/a");
        let s = spec("POST", "https://x/a?b=1&c", &[("Content-Type", "application/json"), ("X-Empty", "")], Some("{\"it's\":1}"));
        let c = to_curl(&s);
        assert_eq!(
            c,
            "curl 'https://x/a?b=1&c' \\\n  -X POST \\\n  -H 'Content-Type: application/json' \\\n  -H 'X-Empty;' \\\n  --data-raw '{\"it'\\''s\":1}'"
        );
        assert_eq!(parse_curl(&c).unwrap(), s);
        let sse = spec("SSE", "https://x/events", &[], None);
        assert_eq!(to_curl(&sse), "curl https://x/events \\\n  -N \\\n  -H 'Accept: text/event-stream'");
        let ws = spec("WS", "wss://x/ws", &[("A", "b")], Some("ignored"));
        assert_eq!(to_curl(&ws), "curl wss://x/ws \\\n  -H 'A: b'");
        let mut get_body = spec("GET", "https://x", &[], None);
        get_body.body = Some(vec![0xff, b'\'', 0]);
        get_body.insecure = true;
        assert_eq!(to_curl(&get_body), "curl https://x \\\n  -X GET \\\n  --data-raw $'\\xff\\'\\x00' \\\n  -k");
        assert_eq!(parse_curl(&to_curl(&get_body)).unwrap(), get_body);
        let dash = spec("GET", "-x", &[], None);
        assert_eq!(parse_curl(&to_curl(&dash)).unwrap(), dash);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Bit-by-bit reference for one group: cut the input's bits into 6-bit groups (zero-padding
    /// the last), map through the alphabet, then pad with `=` to 4 chars. No arithmetic shared
    /// with the implementation beyond the alphabet.
    fn reference(input: &[u8]) -> [u8; 4] {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let nbits = input.len() * 8;
        let mut out = [b'='; 4];
        let mut g = 0;
        while g * 6 < nbits {
            let mut v = 0usize;
            for k in 0..6 {
                let bit = g * 6 + k;
                let set = bit < nbits && (input[bit / 8] >> (7 - bit % 8)) & 1 == 1;
                v = v << 1 | set as usize;
            }
            out[g] = T[v];
            g += 1;
        }
        out
    }

    /// Every 1-, 2- and 3-byte group encodes exactly like the bitwise reference. Since
    /// `base64` is the concatenation of `base64_chunk` over `chunks(3)`, this covers all inputs.
    #[kani::proof]
    #[kani::unwind(7)]
    fn base64_chunk_matches_reference() {
        let bytes: [u8; 3] = kani::any();
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 3);
        let input = &bytes[..len];
        assert!(base64_chunk(input) == reference(input));
    }
}
