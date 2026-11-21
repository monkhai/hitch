//! Header rows for the header table: the catalog of well-known headers and values that
//! autocomplete offers, and the rows' text form (how a request stores them).
//!
//! Text form: one `Name: value` per line; a row that is switched off is written `# Name: value`.

use crate::fuzzy;

/// Well-known request headers, with values worth suggesting for each.
pub const KNOWN: &[(&str, &[&str])] = &[
    ("Accept", &["application/json", "*/*", "text/event-stream", "text/html", "text/plain", "application/xml"]),
    ("Accept-Encoding", &["gzip, deflate, br", "gzip", "identity"]),
    ("Accept-Language", &["en-US,en;q=0.9", "en"]),
    ("Authorization", &["Bearer ", "Basic "]),
    ("Cache-Control", &["no-cache", "no-store", "max-age=0"]),
    ("Connection", &["keep-alive", "close"]),
    ("Content-Encoding", &["gzip", "br", "deflate"]),
    ("Content-Length", &[]),
    ("Content-Type", &["application/json", "application/x-www-form-urlencoded", "multipart/form-data", "text/plain", "application/xml", "application/octet-stream"]),
    ("Cookie", &[]),
    ("DNT", &["1"]),
    ("Host", &[]),
    ("Idempotency-Key", &[]),
    ("If-Match", &[]),
    ("If-Modified-Since", &[]),
    ("If-None-Match", &[]),
    ("Last-Event-ID", &[]),
    ("Origin", &[]),
    ("Pragma", &["no-cache"]),
    ("Range", &["bytes=0-"]),
    ("Referer", &[]),
    ("Sec-WebSocket-Protocol", &[]),
    ("Upgrade", &["websocket"]),
    ("User-Agent", &["hitch/0.1"]),
    ("X-API-Key", &[]),
    ("X-Correlation-ID", &[]),
    ("X-Forwarded-For", &[]),
    ("X-Request-ID", &[]),
    ("X-Requested-With", &["XMLHttpRequest"]),
];

/// The headers people set most, most first: ties in completion go to these.
const POPULAR: &[&str] = &["Content-Type", "Authorization", "Accept", "User-Agent", "Cache-Control", "Cookie", "Accept-Encoding", "X-API-Key", "Origin", "Referer"];

/// Header names matching what's typed, best first. Nothing for an empty prefix or an exact
/// (case-insensitive) match, since there is nothing left to complete.
pub fn suggest_names(typed: &str) -> Vec<&'static str> {
    let typed = typed.trim();
    if typed.is_empty() || KNOWN.iter().any(|(n, _)| n.eq_ignore_ascii_case(typed)) {
        return Vec::new();
    }
    let lower = typed.to_ascii_lowercase();
    let popularity = |n: &str| POPULAR.iter().position(|p| *p == n).unwrap_or(POPULAR.len());
    // Prefix matches first, most used first; then scattered matches by score.
    let mut ranked: Vec<(bool, i32, usize, &'static str)> = KNOWN
        .iter()
        .filter_map(|(n, _)| {
            let m = fuzzy::score(typed, n)?;
            let prefix = n.to_ascii_lowercase().starts_with(&lower);
            Some((prefix, if prefix { 0 } else { m.score }, popularity(n), *n))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    ranked.into_iter().map(|(.., n)| n).take(6).collect()
}

/// Values worth suggesting for header `name`, filtered by what's typed. Empty when the value
/// already equals one of them.
pub fn suggest_values(name: &str, typed: &str) -> Vec<&'static str> {
    let Some((_, values)) = KNOWN.iter().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())) else { return Vec::new() };
    let typed = typed.trim_start();
    if values.contains(&typed) {
        return Vec::new();
    }
    values.iter().filter(|v| v.to_ascii_lowercase().starts_with(&typed.to_ascii_lowercase())).copied().collect()
}

/// One row of the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub on: bool,
    pub name: String,
    pub value: String,
}

/// Reads rows from text form. Blank lines are skipped; `# Name: value` is a row switched off;
/// other `#` or `//` lines without a colon are dropped; a line without a colon is a name with
/// an empty value.
pub fn parse_rows(src: &str) -> Vec<Row> {
    src.lines()
        .filter_map(|line| {
            let mut line = line.trim();
            let mut on = true;
            if let Some(rest) = line.strip_prefix('#').or_else(|| line.strip_prefix("//")) {
                on = false;
                line = rest.trim_start();
                if !line.contains(':') {
                    return None;
                }
            }
            if line.is_empty() {
                return None;
            }
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            let (name, value) = (name.trim(), value.trim());
            // A row with neither name nor value is no row (and `rows_text` wouldn't write it).
            if name.is_empty() && value.is_empty() {
                return None;
            }
            Some(Row { on, name: name.to_string(), value: value.to_string() })
        })
        .collect()
}

/// Writes rows to text form, skipping rows with neither name nor value.
pub fn rows_text(rows: &[Row]) -> String {
    rows.iter()
        .filter(|r| !r.name.trim().is_empty() || !r.value.trim().is_empty())
        .map(|r| format!("{}{}: {}", if r.on { "" } else { "# " }, r.name.trim(), r.value.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The headers a request sends: rows that are on and named.
pub fn enabled(rows: &[Row]) -> Vec<(String, String)> {
    rows.iter().filter(|r| r.on && !r.name.trim().is_empty()).map(|r| (r.name.trim().to_string(), r.value.trim().to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_complete_by_prefix_first() {
        assert_eq!(suggest_names("cont")[0], "Content-Type");
        assert!(suggest_names("auth").contains(&"Authorization"));
        assert_eq!(suggest_names("ct").first(), Some(&"Content-Type"), "{:?}", suggest_names("ct"));
        assert!(suggest_names("").is_empty());
        assert!(suggest_names("content-type").is_empty(), "nothing to complete on an exact match");
    }

    #[test]
    fn values_follow_the_name() {
        assert_eq!(suggest_values("content-type", "")[0], "application/json");
        assert_eq!(suggest_values("Content-Type", "text"), vec!["text/plain"]);
        assert!(suggest_values("Content-Type", "application/json").is_empty());
        assert!(suggest_values("X-Unknown", "").is_empty());
    }

    #[test]
    fn rows_round_trip_and_disabled_rows() {
        let rows = parse_rows("Accept: */*\n# X-Debug: 1\n\n// note\nNoColon\n  Auth :  Bearer x:y ");
        assert_eq!(rows, vec![
            Row { on: true, name: "Accept".into(), value: "*/*".into() },
            Row { on: false, name: "X-Debug".into(), value: "1".into() },
            Row { on: true, name: "NoColon".into(), value: "".into() },
            Row { on: true, name: "Auth".into(), value: "Bearer x:y".into() },
        ]);
        assert_eq!(parse_rows(&rows_text(&rows)), rows);
        assert_eq!(enabled(&rows).len(), 3);
    }
}
