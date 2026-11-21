//! An incremental Server-Sent Events parser, following the WHATWG HTML "Server-sent events"
//! section (§9.2.5 "Parsing an event stream" and §9.2.6 "Interpreting an event stream").
//!
//! Bytes go in as they arrive, in chunks of any size; complete events come out. Feeding a stream
//! in one push or split at any points yields the same events (checked by property tests and a
//! Kani proof).
//!
//! Lines end with CR, LF or CRLF (a CRLF split across two chunks is still one line end). A UTF-8
//! BOM at the very start of the stream is skipped. Each line is decoded as UTF-8 lossily: CR and
//! LF bytes never occur inside a multi-byte sequence, so splitting on them before decoding is
//! exact.

/// One dispatched event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, or `"message"` if the block set none (or set it empty).
    pub event: String,
    /// The `data:` lines joined with `\n`. Blocks with no `data` line at all are not dispatched;
    /// a bare `data` line dispatches the empty string.
    pub data: String,
    /// The `id:` field if this event's block had a valid one (it may be `Some("")`, which resets
    /// the last event ID). The spec's persistent `lastEventId` is [`SseParser::last_event_id`].
    pub id: Option<String>,
    /// The `retry:` field (reconnection time in ms) if this event's block had a valid one.
    pub retry: Option<u64>,
}

/// The incremental parser. See the module docs.
///
/// Internally everything is bytes; text is decoded (lossily) only when an event is handed out.
/// That is exact: the bytes joined into one string are separated by `\n`, which ends any
/// incomplete UTF-8 sequence, so decoding the parts or the whole gives the same text.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct SseParser {
    /// Bytes of the current, not yet terminated line.
    line: Vec<u8>,
    /// Finds line ends across chunks.
    splitter: LineSplitter,
    /// At least one line was completed, so a BOM can no longer be at the stream start.
    seen_line: bool,
    /// The data buffer: every `data:` value followed by `\n`.
    data: Vec<u8>,
    /// The event type buffer.
    event: Vec<u8>,
    /// The last event ID buffer (persists across events).
    id_buf: Vec<u8>,
    /// The last event ID string (set from the buffer on each dispatch), raw and decoded.
    last_id_raw: Vec<u8>,
    last_id: String,
    /// This block's own `id:` / `retry:`, reported on the event it dispatches.
    block_id: Option<Vec<u8>>,
    block_retry: Option<u64>,
    /// The most recent valid `retry:` value seen anywhere in the stream.
    retry: Option<u64>,
}

/// An event before decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RawEvent {
    event: Vec<u8>,
    data: Vec<u8>,
    id: Option<Vec<u8>>,
    retry: Option<u64>,
}

impl RawEvent {
    fn decode(self) -> SseEvent {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        SseEvent {
            event: if self.event.is_empty() { "message".to_string() } else { text(&self.event) },
            data: text(&self.data),
            id: self.id.as_deref().map(text),
            retry: self.retry,
        }
    }
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds the next chunk of the stream; returns the events it completed, in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let raw = self.push_raw(chunk);
        if self.last_id.as_bytes() != self.last_id_raw.as_slice() {
            self.last_id = String::from_utf8_lossy(&self.last_id_raw).into_owned();
        }
        raw.into_iter().map(RawEvent::decode).collect()
    }

    fn push_raw(&mut self, chunk: &[u8]) -> Vec<RawEvent> {
        let mut out = Vec::new();
        let mut splitter = self.splitter;
        let mut line = std::mem::take(&mut self.line);
        splitter.feed(chunk, |piece| match piece {
            Piece::Bytes(b) => line.extend_from_slice(b),
            Piece::End => {
                self.process_line(&line, &mut out);
                line.clear();
            }
        });
        self.splitter = splitter;
        self.line = line;
        out
    }

    /// Ends the stream. Per spec, an event without its terminating blank line is discarded, so
    /// this always returns no events; it resets the per-stream state (the last event ID is kept,
    /// as a reconnect would send it).
    pub fn finish(&mut self) -> Vec<SseEvent> {
        *self = SseParser {
            last_id_raw: std::mem::take(&mut self.last_id_raw),
            last_id: std::mem::take(&mut self.last_id),
            id_buf: std::mem::take(&mut self.id_buf),
            retry: self.retry,
            ..SseParser::default()
        };
        Vec::new()
    }

    /// The last event ID string: what a reconnect sends as `Last-Event-ID`.
    pub fn last_event_id(&self) -> &str {
        &self.last_id
    }

    /// The most recent valid `retry:` value seen in the stream, in milliseconds.
    pub fn retry(&self) -> Option<u64> {
        self.retry
    }

    fn process_line(&mut self, mut line: &[u8], out: &mut Vec<RawEvent>) {
        if !self.seen_line {
            self.seen_line = true;
            if let Some(stripped) = line.strip_prefix(BOM) {
                line = stripped;
            }
        }
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line[0] == b':' {
            return;
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(b" ").unwrap_or(v))
            }
            None => (line, &[][..]),
        };
        match field {
            b"event" => {
                self.event.clear();
                self.event.extend_from_slice(value);
            }
            b"data" => {
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            // `iter().any`, not `contains`: `contains` goes through memchr, which Kani can't
            // get through in reasonable time.
            #[allow(clippy::manual_contains)]
            b"id" if !value.iter().any(|&b| b == 0) => {
                self.id_buf.clear();
                self.id_buf.extend_from_slice(value);
                self.block_id = Some(value.to_vec());
            }
            b"retry" if !value.is_empty() && value.iter().all(u8::is_ascii_digit) => {
                // Absurdly long digit strings overflow u64; treat them as invalid.
                if let Some(n) = parse_digits(value) {
                    self.retry = Some(n);
                    self.block_retry = Some(n);
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<RawEvent>) {
        self.last_id_raw.clone_from(&self.id_buf);
        let block_id = self.block_id.take();
        let block_retry = self.block_retry.take();
        if self.data.is_empty() {
            self.event.clear();
            return;
        }
        let mut data = std::mem::take(&mut self.data);
        if data.last() == Some(&b'\n') {
            data.pop();
        }
        out.push(RawEvent { event: std::mem::take(&mut self.event), data, id: block_id, retry: block_retry });
    }
}

/// What the line splitter reports: a run of the current line's bytes, or the line's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'a> {
    Bytes(&'a [u8]),
    End,
}

/// Splits a byte stream into lines at CR, LF or CRLF, across chunk boundaries: a CRLF whose CR
/// ends one chunk and whose LF starts the next is one line end. Its whole state is one bool, and
/// it allocates nothing, which is what lets Kani prove it chunking-invariant (`proofs`); the
/// parser above it only ever sees the sequence of lines.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct LineSplitter {
    /// The previous byte was a CR: a LF right after it belongs to the same line end.
    after_cr: bool,
}

impl LineSplitter {
    fn feed<'a>(&mut self, chunk: &'a [u8], mut emit: impl FnMut(Piece<'a>)) {
        let mut start = 0;
        let mut i = 0;
        while i < chunk.len() {
            let b = chunk[i];
            if self.after_cr {
                self.after_cr = false;
                if b == b'\n' {
                    i += 1;
                    start = i;
                    continue;
                }
            }
            if b == b'\n' || b == b'\r' {
                if i > start {
                    emit(Piece::Bytes(&chunk[start..i]));
                }
                emit(Piece::End);
                self.after_cr = b == b'\r';
                start = i + 1;
            }
            i += 1;
        }
        if start < chunk.len() {
            emit(Piece::Bytes(&chunk[start..]));
        }
    }
}

fn parse_digits(digits: &[u8]) -> Option<u64> {
    let mut n: u64 = 0;
    for &d in digits {
        n = n.checked_mul(10)?.checked_add(u64::from(d - b'0'))?;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: &str, data: &str) -> SseEvent {
        SseEvent { event: event.into(), data: data.into(), id: None, retry: None }
    }

    fn parse(s: &[u8]) -> Vec<SseEvent> {
        SseParser::new().push(s)
    }

    /// Feeds one byte at a time.
    fn parse_bytewise(s: &[u8]) -> Vec<SseEvent> {
        let mut p = SseParser::new();
        s.iter().flat_map(|b| p.push(std::slice::from_ref(b))).collect()
    }

    // --- The examples from the WHATWG spec, §9.2.6 ---

    #[test]
    fn spec_stock_example() {
        // "data: YHOO\ndata: +2\ndata: 10\n\n" → one message "YHOO\n+2\n10".
        let src = b"data: YHOO\ndata: +2\ndata: 10\n\n";
        assert_eq!(parse(src), vec![ev("message", "YHOO\n+2\n10")]);
        assert_eq!(parse_bytewise(src), parse(src));
    }

    #[test]
    fn spec_four_blocks_example() {
        let src = b": test stream\n\ndata: first event\nid: 1\n\ndata:second event\nid\n\ndata:  third event\n";
        let mut p = SseParser::new();
        let got = p.push(src);
        assert_eq!(
            got,
            vec![
                SseEvent { event: "message".into(), data: "first event".into(), id: Some("1".into()), retry: None },
                SseEvent { event: "message".into(), data: "second event".into(), id: Some(String::new()), retry: None },
            ]
        );
        // The second block's bare `id` reset the last event ID.
        assert_eq!(p.last_event_id(), "");
        // The third block never got its blank line, so it is discarded at EOF.
        assert!(p.finish().is_empty());
    }

    #[test]
    fn spec_two_events_example() {
        // The first block's data buffer is "\n" (not empty), so it dispatches the empty string;
        // the second dispatches "\n"; the last block is incomplete and discarded.
        let src = b"data\n\ndata\ndata\n\ndata:";
        let mut p = SseParser::new();
        assert_eq!(p.push(src), vec![ev("message", ""), ev("message", "\n")]);
        assert!(p.finish().is_empty());
    }

    #[test]
    fn spec_space_example() {
        // Both lines are a "test" data line.
        let src = b"data:test\n\ndata: test\n\n";
        assert_eq!(parse(src), vec![ev("message", "test"), ev("message", "test")]);
    }

    #[test]
    fn spec_event_type_example() {
        let src = b"event: add\ndata: 73857293\n\nevent: remove\ndata: 2153\n\nevent: add\ndata: 113411\n\n";
        assert_eq!(parse(src), vec![ev("add", "73857293"), ev("remove", "2153"), ev("add", "113411")]);
    }

    // --- Line endings ---

    #[test]
    fn line_endings_all_three() {
        for src in [&b"data: a\r\n\r\n"[..], b"data: a\r\r", b"data: a\n\n", b"data: a\r\n\n", b"data: a\n\r"] {
            assert_eq!(parse(src), vec![ev("message", "a")], "{src:?}");
            assert_eq!(parse_bytewise(src), vec![ev("message", "a")], "{src:?}");
        }
    }

    #[test]
    fn crlf_split_across_chunks_is_one_line_end() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: a\r").is_empty());
        // If the LF were a second line end, this would dispatch "a" and then "b" alone.
        assert!(p.push(b"\ndata: b\r").is_empty());
        assert_eq!(p.push(b"\n\r\n"), vec![ev("message", "a\nb")]);
    }

    #[test]
    fn cr_cr_is_two_line_ends() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: a\r").is_empty());
        assert_eq!(p.push(b"\r"), vec![ev("message", "a")]);
    }

    // --- Fields ---

    #[test]
    fn bom_stripped_only_at_start() {
        assert_eq!(parse(b"\xEF\xBB\xBFdata: a\n\n"), vec![ev("message", "a")]);
        assert_eq!(parse_bytewise(b"\xEF\xBB\xBFdata: a\n\n"), vec![ev("message", "a")]);
        // A BOM later is part of the field name, so the line is an unknown field.
        assert_eq!(parse(b"data: a\n\n\xEF\xBB\xBFdata: b\n\n"), vec![ev("message", "a")]);
        // Only one BOM is stripped.
        assert_eq!(parse(b"\xEF\xBB\xBF\xEF\xBB\xBFdata: a\n\n"), vec![]);
    }

    #[test]
    fn comments_and_unknown_fields_ignored() {
        assert_eq!(parse(b":hi\nfoo: bar\ndata: x\n:bye\n\n"), vec![ev("message", "x")]);
    }

    #[test]
    fn only_one_leading_space_removed() {
        assert_eq!(parse(b"data:  two\n\n"), vec![ev("message", " two")]);
        assert_eq!(parse(b"data:\tx\n\n"), vec![ev("message", "\tx")]);
        assert_eq!(parse(b"event:  e\ndata: x\n\n"), vec![ev(" e", "x")]);
    }

    #[test]
    fn value_may_contain_colons() {
        assert_eq!(parse(b"data: a: b:c\n\n"), vec![ev("message", "a: b:c")]);
    }

    #[test]
    fn empty_data_not_dispatched_and_event_reset() {
        assert_eq!(parse(b"event: x\n\ndata: y\n\n"), vec![ev("message", "y")]);
        assert_eq!(parse(b"\n\n\n"), vec![]);
    }

    #[test]
    fn empty_event_name_means_message() {
        assert_eq!(parse(b"event:\ndata: y\n\n"), vec![ev("message", "y")]);
    }

    #[test]
    fn id_rules() {
        let mut p = SseParser::new();
        let got = p.push(b"id: 7\ndata: a\n\ndata: b\n\nid: x\0y\ndata: c\n\n");
        assert_eq!(got[0].id.as_deref(), Some("7"));
        assert_eq!(got[1].id, None);
        assert_eq!(got[2].id, None, "id with NUL is ignored");
        assert_eq!(p.last_event_id(), "7");
        // An id-only block (no data) still updates the last event ID on its blank line.
        p.push(b"id: 9\n\n");
        assert_eq!(p.last_event_id(), "9");
        // But not before the blank line.
        p.push(b"id: 10\n");
        assert_eq!(p.last_event_id(), "9");
    }

    #[test]
    fn retry_rules() {
        let mut p = SseParser::new();
        let got = p.push(b"retry: 1500\ndata: a\n\nretry: 15x\ndata: b\n\nretry: -1\ndata: c\n\nretry:\ndata: d\n\n");
        assert_eq!(got.iter().map(|e| e.retry).collect::<Vec<_>>(), vec![Some(1500), None, None, None]);
        assert_eq!(p.retry(), Some(1500));
        let got = p.push(b"retry: 99999999999999999999999\ndata: e\n\nretry:  5\ndata: f\n\n");
        assert_eq!(got[0].retry, None, "overflow ignored");
        assert_eq!(got[1].retry, None, "only one space is removed, leaving ' 5'");
    }

    #[test]
    fn field_without_colon() {
        assert_eq!(parse(b"data\ndata\n\n"), vec![ev("message", "\n")]);
        assert_eq!(parse(b"event\ndata: x\n\n"), vec![ev("message", "x")]);
    }

    #[test]
    fn invalid_utf8_is_lossy() {
        assert_eq!(parse(b"data: a\xFFb\n\n"), vec![ev("message", "a\u{FFFD}b")]);
        // A multi-byte char split across chunks survives.
        let mut p = SseParser::new();
        assert!(p.push(b"data: \xE2\x82").is_empty());
        assert_eq!(p.push(b"\xAC\n\n"), vec![ev("message", "€")]);
    }

    #[test]
    fn incomplete_event_discarded_at_finish() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: a\n").is_empty());
        assert!(p.finish().is_empty());
        // State is reset: the old data does not leak into the next stream.
        assert_eq!(p.push(b"data: b\n\n"), vec![ev("message", "b")]);
    }
}

#[cfg(kani)]
mod proofs {
    //! Bounded proofs over every input within the bounds. No allocation is involved: the
    //! splitter's output is recorded into a fixed array, one byte per content byte and `END` per
    //! line end.
    use super::*;

    const END: u8 = 0xFF;

    const L: usize = 6;

    fn symbolic() -> [u8; L] {
        let a: [u8; L] = kani::any();
        for b in a {
            // Content bytes, both line-end bytes and one byte that's neither.
            kani::assume(b == b'\r' || b == b'\n' || b == b'a' || b == b':');
        }
        a
    }

    /// Feeds `chunks` and records the pieces as bytes with `END` markers.
    fn record(chunks: &[&[u8]]) -> ([u8; 2 * L], usize) {
        let mut out = [0u8; 2 * L];
        let mut n = 0;
        let mut s = LineSplitter::default();
        for c in chunks {
            s.feed(c, |p| match p {
                Piece::Bytes(b) => {
                    for &x in b {
                        out[n] = x;
                        n += 1;
                    }
                }
                Piece::End => {
                    out[n] = END;
                    n += 1;
                }
            });
        }
        (out, n)
    }

    /// Splitting the stream at any point gives exactly the same lines as feeding it whole,
    /// including a CRLF split between the chunks, for every 6-byte stream over {CR, LF, a, :}.
    fn chunking_invariance() {
        let a = symbolic();
        let k: usize = kani::any();
        kani::assume(k <= L);
        let whole = record(&[&a]);
        let split = record(&[&a[..k], &a[k..]]);
        assert!(whole.1 == split.1);
        assert!(whole.0 == split.0);
    }

    #[kani::proof]
    #[kani::unwind(15)]
    #[kani::solver(kissat)]
    fn chunking_invariance_6() {
        chunking_invariance();
    }

    /// The splitter loses and invents nothing: content bytes come out in order, and the number
    /// of line ends is the number of CRs plus the LFs not right after a CR.
    #[kani::proof]
    #[kani::unwind(9)]
    #[kani::solver(kissat)]
    fn splits_like_the_spec_6() {
        let a = symbolic();
        let (out, n) = record(&[&a]);
        let mut ends = 0;
        let mut content = 0;
        for i in 0..L {
            if a[i] == b'\r' || (a[i] == b'\n' && (i == 0 || a[i - 1] != b'\r')) {
                ends += 1;
            } else if a[i] != b'\n' {
                // Content bytes appear in the output in order.
                let mut seen = 0;
                let mut j = 0;
                while j < n {
                    if out[j] != END {
                        if seen == content {
                            assert!(out[j] == a[i]);
                        }
                        seen += 1;
                    }
                    j += 1;
                }
                content += 1;
            }
        }
        let mut out_ends = 0;
        for j in 0..n {
            if out[j] == END {
                out_ends += 1;
            }
        }
        assert!(out_ends == ends);
        assert!(n == ends + content);
    }

    /// `retry:` digits parse exactly when they fit, for every 3-digit string.
    #[kani::proof]
    fn parse_digits_matches_reference() {
        let d: [u8; 3] = kani::any();
        for b in d {
            kani::assume(b.is_ascii_digit());
        }
        let expect = u64::from(d[0] - b'0') * 100 + u64::from(d[1] - b'0') * 10 + u64::from(d[2] - b'0');
        assert!(parse_digits(&d) == Some(expect));
    }
}
