//! Property tests for the incremental SSE parser:
//! 1. chunking invariance: any split of a stream into chunks yields the same events (and final
//!    last-event-ID) as one push;
//! 2. reference model: a simple whole-input parser written straight from the WHATWG spec agrees
//!    with the incremental one.

use hitch_core::sse::{SseEvent, SseParser};
use proptest::prelude::*;

// ---------------------------------------------------------------------------------------------
// Reference parser: split the whole input into lines first, then interpret them.
// ---------------------------------------------------------------------------------------------

struct Reference {
    events: Vec<SseEvent>,
    last_event_id: String,
}

fn reference(input: &[u8]) -> Reference {
    // "The stream must then be parsed by reading everything line by line, with a U+000D CR U+000A
    // LF pair, a single U+000A LF, a single U+000D CR as the line ending. Once the end of the file
    // is reached, any pending data must be discarded."
    // Decode the whole stream first (UTF-8, lossy, BOM stripped), then split the text.
    let text = String::from_utf8_lossy(input);
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let chars: Vec<char> = text.chars().collect();
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\r' => {
                lines.push(std::mem::take(&mut cur));
                i += if chars.get(i + 1) == Some(&'\n') { 2 } else { 1 };
            }
            '\n' => {
                lines.push(std::mem::take(&mut cur));
                i += 1;
            }
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    // `cur` is an unterminated line: discarded.

    let mut events = Vec::new();
    let (mut data, mut event_type, mut id_buffer, mut last_event_id) = (String::new(), String::new(), String::new(), String::new());
    let (mut block_id, mut block_retry): (Option<String>, Option<u64>) = (None, None);
    for line in lines {
        if line.is_empty() {
            last_event_id = id_buffer.clone();
            let (bid, bretry) = (block_id.take(), block_retry.take());
            if data.is_empty() {
                event_type.clear();
                continue;
            }
            if data.ends_with('\n') {
                data.pop();
            }
            events.push(SseEvent {
                event: if event_type.is_empty() { "message".into() } else { std::mem::take(&mut event_type) },
                data: std::mem::take(&mut data),
                id: bid,
                retry: bretry,
            });
            event_type.clear();
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.find(':') {
            Some(p) => {
                let v = &line[p + 1..];
                (&line[..p], v.strip_prefix(' ').unwrap_or(v))
            }
            None => (line.as_str(), ""),
        };
        match field {
            "event" => event_type = value.to_string(),
            "data" => {
                data.push_str(value);
                data.push('\n');
            }
            "id" if !value.contains('\0') => {
                id_buffer = value.to_string();
                block_id = Some(value.to_string());
            }
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(n) = value.parse::<u64>() {
                    block_retry = Some(n);
                }
            }
            _ => {}
        }
    }
    Reference { events, last_event_id }
}

// ---------------------------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------------------------

fn eol() -> impl Strategy<Value = &'static [u8]> {
    prop_oneof![Just(&b"\n"[..]), Just(&b"\r"[..]), Just(&b"\r\n"[..])]
}

fn field_name() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => Just(b"data".to_vec()),
        2 => Just(b"event".to_vec()),
        2 => Just(b"id".to_vec()),
        2 => Just(b"retry".to_vec()),
        1 => Just(b"dat".to_vec()),
        1 => Just(b"".to_vec()),
        1 => Just(b"\xEF\xBB\xBFdata".to_vec()),
    ]
}

/// Value bytes: no CR/LF (those end lines), but colons, spaces, NUL, digits, UTF-8 and junk.
fn value() -> impl Strategy<Value = Vec<u8>> {
    let byte = prop_oneof![
        4 => prop::sample::select(b"abc xyz".to_vec()),
        3 => prop::sample::select(b"0123456789".to_vec()),
        1 => Just(b':'),
        1 => Just(0u8),
        1 => Just(0xFFu8),
        1 => Just(0xE2u8),
        1 => Just(0x82u8),
        1 => Just(0xACu8),
    ];
    prop::collection::vec(byte, 0..8)
}

fn line() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // field: value
        6 => (field_name(), prop_oneof![Just(&b""[..]), Just(&b":"[..]), Just(&b": "[..]), Just(&b":  "[..])], value())
            .prop_map(|(f, sep, v)| [f, sep.to_vec(), v].concat()),
        // comment
        1 => value().prop_map(|v| [b":".to_vec(), v].concat()),
        // blank line: dispatch
        3 => Just(Vec::new()),
    ]
}

/// A stream of lines with mixed line endings, maybe a BOM, maybe an unterminated tail.
fn stream() -> impl Strategy<Value = Vec<u8>> {
    (
        any::<bool>(),
        prop::collection::vec((line(), eol()), 0..30),
        prop::option::of(line()),
    )
        .prop_map(|(bom, lines, tail)| {
            let mut out = Vec::new();
            if bom {
                out.extend_from_slice(b"\xEF\xBB\xBF");
            }
            for (l, e) in lines {
                out.extend(l);
                out.extend_from_slice(e);
            }
            if let Some(t) = tail {
                out.extend(t);
            }
            out
        })
}

/// Unstructured streams: random sequences of tokens (field names, separators, line-end bytes,
/// stray bytes), so lines are malformed in every way the structured generator doesn't think of.
fn raw_stream() -> impl Strategy<Value = Vec<u8>> {
    const TOKENS: &[&[u8]] = &[
        b"data", b"data", b"event", b"id", b"retry", b":", b":", b" ", b"\r", b"\r", b"\n", b"\n", b"x", b"1",
        b"\0", b"\xEF\xBB\xBF", b"\xEF", b"\xFF",
    ];
    prop::collection::vec(prop::sample::select(TOKENS), 0..48).prop_map(|t| t.concat())
}

/// Splits `input` at the given (unsorted, possibly duplicate) cut points and feeds each piece.
fn feed_chunked(input: &[u8], cuts: &[usize]) -> (Vec<SseEvent>, String) {
    let mut cuts: Vec<usize> = cuts.iter().map(|c| c % (input.len() + 1)).collect();
    cuts.sort();
    let mut p = SseParser::new();
    let mut out = Vec::new();
    let mut prev = 0;
    for c in cuts.into_iter().chain([input.len()]) {
        out.extend(p.push(&input[prev..c]));
        prev = c;
    }
    assert!(p.finish().is_empty());
    (out, p.last_event_id().to_string())
}

fn feed_whole(input: &[u8]) -> (Vec<SseEvent>, String) {
    let mut p = SseParser::new();
    let out = p.push(input);
    assert!(p.finish().is_empty());
    (out, p.last_event_id().to_string())
}

fn feed_bytewise(input: &[u8]) -> (Vec<SseEvent>, String) {
    let mut p = SseParser::new();
    let out = input.iter().flat_map(|b| p.push(std::slice::from_ref(b))).collect();
    (out, p.last_event_id().to_string())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, ..ProptestConfig::default() })]

    #[test]
    fn chunking_invariance(input in stream(), cuts in prop::collection::vec(any::<usize>(), 0..12)) {
        let whole = feed_whole(&input);
        prop_assert_eq!(&feed_chunked(&input, &cuts), &whole);
        prop_assert_eq!(&feed_bytewise(&input), &whole);
    }

    #[test]
    fn chunking_invariance_raw(input in raw_stream(), cuts in prop::collection::vec(any::<usize>(), 0..12)) {
        let whole = feed_whole(&input);
        prop_assert_eq!(&feed_chunked(&input, &cuts), &whole);
        prop_assert_eq!(&feed_bytewise(&input), &whole);
    }

    #[test]
    fn matches_reference(input in stream(), cuts in prop::collection::vec(any::<usize>(), 0..6)) {
        let r = reference(&input);
        let (events, last_id) = feed_chunked(&input, &cuts);
        prop_assert_eq!(events, r.events);
        prop_assert_eq!(last_id, r.last_event_id);
    }

    #[test]
    fn matches_reference_raw(input in raw_stream()) {
        let r = reference(&input);
        let (events, last_id) = feed_whole(&input);
        prop_assert_eq!(events, r.events);
        prop_assert_eq!(last_id, r.last_event_id);
    }

    /// Events never have an empty type and never contain a CR or LF that was a line end.
    #[test]
    fn events_are_well_formed(input in stream()) {
        for e in feed_whole(&input).0 {
            prop_assert!(!e.event.is_empty());
            prop_assert!(!e.event.contains(['\r', '\n']));
            prop_assert!(!e.data.contains('\r'));
            prop_assert!(e.id.as_deref().is_none_or(|i| !i.contains(['\0', '\r', '\n'])));
        }
    }
}

#[test]
fn generator_sanity() {
    // The generator really produces dispatching streams (so the properties aren't vacuous).
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let mut with_events = 0;
    let mut with_cr_lf_split = 0;
    for _ in 0..500 {
        let input = stream().new_tree(&mut runner).unwrap().current();
        if !feed_whole(&input).0.is_empty() {
            with_events += 1;
        }
        if input.windows(2).any(|w| w == b"\r\n") {
            with_cr_lf_split += 1;
        }
    }
    assert!(with_events > 200, "{with_events}");
    assert!(with_cr_lf_split > 200, "{with_cr_lf_split}");
}
