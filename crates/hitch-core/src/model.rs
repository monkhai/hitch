//! The request a pane describes, as the network engine and cURL import/export see it.

/// Which protocol a request speaks. Picked from the method picker, or from the URL scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Plain HTTP(S). If the response turns out to be `text/event-stream`, it streams as SSE.
    Http,
    /// HTTP GET with `Accept: text/event-stream`, read as Server-Sent Events.
    Sse,
    /// A WebSocket (`ws://` or `wss://`; `http(s)://` is upgraded to the matching scheme).
    WebSocket,
}

/// A fully resolved request: what goes on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RequestSpec {
    /// Uppercase HTTP method (`GET`, `POST`, ...). Ignored for WebSocket.
    pub method: String,
    pub url: String,
    /// In the order the user wrote them; duplicates allowed.
    pub headers: Vec<(String, String)>,
    /// `None` sends no body.
    pub body: Option<Vec<u8>>,
    pub kind: KindOrDefault,
    /// Accept invalid TLS certificates (self-signed dev servers).
    pub insecure: bool,
}

/// `Kind` with a `Default` (Http), kept separate so `Kind` itself has no default to forget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KindOrDefault(pub Kind);

impl Default for KindOrDefault {
    fn default() -> Self {
        KindOrDefault(Kind::Http)
    }
}

impl RequestSpec {
    pub fn kind(&self) -> Kind {
        self.kind.0
    }
}

/// The methods the picker offers, in order. `SSE` and `WS` pick the protocol.
pub const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "SSE", "WS"];

/// The protocol a method/URL pair means: `WS` or a `ws(s)://` URL is a WebSocket, `SSE` is SSE.
pub fn kind_for(method: &str, url: &str) -> Kind {
    let lower = url.trim_start().to_ascii_lowercase();
    if method.eq_ignore_ascii_case("WS") || lower.starts_with("ws://") || lower.starts_with("wss://") {
        Kind::WebSocket
    } else if method.eq_ignore_ascii_case("SSE") {
        Kind::Sse
    } else {
        Kind::Http
    }
}

/// Parses the header editor's text: one `Name: value` per line. Blank lines and lines starting
/// with `#` or `//` are skipped, as are lines without a colon or with an empty name. Names and
/// values are trimmed.
pub fn parse_headers(src: &str) -> Vec<(String, String)> {
    src.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                return None;
            }
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect()
}

/// Whether `headers` has `name` (ASCII case-insensitive).
pub fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
}

/// Puts `http://` in front of a URL with no scheme (`localhost:3000/x` → `http://localhost:3000/x`).
pub fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() || url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_parse_and_skip_noise() {
        let h = parse_headers("Accept: application/json\n\n# off: x\nX-Thing:  a:b  \nbad line\n: novalue\n");
        assert_eq!(h, vec![("Accept".into(), "application/json".into()), ("X-Thing".into(), "a:b".into())]);
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_for("GET", "ws://x"), Kind::WebSocket);
        assert_eq!(kind_for("WS", "http://x"), Kind::WebSocket);
        assert_eq!(kind_for("SSE", "http://x"), Kind::Sse);
        assert_eq!(kind_for("POST", "https://x"), Kind::Http);
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_url(" localhost:3000/a "), "http://localhost:3000/a");
        assert_eq!(normalize_url("https://x"), "https://x");
    }
}
