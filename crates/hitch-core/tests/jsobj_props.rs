//! Property tests for `jsobj`: differential against serde_json and a hand-rolled canonical
//! printer, a JS-literal syntax generator with known expected output, no-panic fuzzing,
//! idempotence and pretty/compact agreement.

use hitch_core::jsobj::{is_strict_json, pretty_json, to_json, to_json_pretty};
use proptest::prelude::*;

/// A JSON value with numbers kept as lexemes (so nothing is lost to f64).
#[derive(Debug, Clone)]
enum V {
    Null,
    Bool(bool),
    /// A valid JSON number lexeme.
    Num(String),
    /// An integer the JS renderer may write in hex/octal/binary.
    Int(u64),
    Str(String),
    Arr(Vec<V>),
    Obj(Vec<(String, V)>),
}

fn json_number() -> impl Strategy<Value = String> {
    "-?(0|[1-9][0-9]{0,25})(\\.[0-9]{1,8})?([eE][+-]?[0-9]{1,2})?"
}

fn key() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z_$][a-zA-Z0-9_$]{0,8}",
        "(0|[1-9][0-9]{0,5})",
        any::<String>(),
        "[ \"'`\\\\$\\{\\}\n\r\t\u{0}\u{1f}é😀\u{2028}a]{0,6}",
    ]
}

fn string() -> impl Strategy<Value = String> {
    prop_oneof![any::<String>(), "[ \"'`\\\\$\\{\\}\n\r\t\u{0}\u{1f}\u{7f}é😀\u{2028}\u{feff}a]{0,12}",]
}

fn value() -> impl Strategy<Value = V> {
    let leaf = prop_oneof![
        Just(V::Null),
        any::<bool>().prop_map(V::Bool),
        json_number().prop_map(V::Num),
        any::<u64>().prop_map(V::Int),
        string().prop_map(V::Str),
    ];
    leaf.prop_recursive(5, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(V::Arr),
            prop::collection::vec((key(), inner), 0..6).prop_map(V::Obj),
        ]
    })
}

/// Canonical (minimal) JSON string escaping, as `to_json` promises.
fn canon_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn canon(v: &V, out: &mut String) {
    match v {
        V::Null => out.push_str("null"),
        V::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        V::Num(n) => out.push_str(n),
        V::Int(n) => out.push_str(&n.to_string()),
        V::Str(s) => canon_str(s, out),
        V::Arr(items) => {
            out.push('[');
            for (k, it) in items.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                canon(it, out);
            }
            out.push(']');
        }
        V::Obj(members) => {
            out.push('{');
            for (k, (key, it)) in members.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                canon_str(key, out);
                out.push(':');
                canon(it, out);
            }
            out.push('}');
        }
    }
}

fn canonical(v: &V) -> String {
    let mut s = String::new();
    canon(v, &mut s);
    s
}

/// Tiny deterministic PRNG driving the syntax choices (seeded by proptest).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn pick(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, one_in: u64) -> bool {
        self.pick(one_in) == 0
    }
}

/// Strict-JSON whitespace between tokens.
fn json_ws(r: &mut Rng, out: &mut String) {
    for _ in 0..r.pick(3) {
        out.push([' ', '\n', '\t', '\r'][r.pick(4) as usize]);
    }
}

/// JS whitespace and comments between tokens.
fn js_ws(r: &mut Rng, out: &mut String) {
    for _ in 0..r.pick(3) {
        out.push_str(["", " ", "\n", "\t", "/* c */", "// line\n", "/**/", "\u{a0}", "\u{feff}"][r.pick(9) as usize]);
    }
}

/// JSON string with random (but valid JSON) escaping.
fn json_str(s: &str, r: &mut Rng, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        let cp = c as u32;
        let must = c == '"' || c == '\\' || cp < 0x20;
        if must || r.chance(4) {
            match (c, r.pick(2)) {
                ('"', 0) => out.push_str("\\\""),
                ('\\', 0) => out.push_str("\\\\"),
                ('/', 0) => out.push_str("\\/"),
                ('\n', 0) => out.push_str("\\n"),
                _ if cp >= 0x10000 => {
                    let v = cp - 0x10000;
                    out.push_str(&format!("\\u{:04X}\\u{:04x}", 0xD800 + (v >> 10), 0xDC00 + (v & 0x3FF)));
                }
                _ => out.push_str(&format!("\\u{cp:04x}")),
            }
        } else {
            out.push(c);
        }
    }
    out.push('"');
}

/// Same value as strict JSON with random whitespace and escapes.
fn noisy_json(v: &V, r: &mut Rng, out: &mut String) {
    json_ws(r, out);
    match v {
        V::Str(s) => json_str(s, r, out),
        V::Arr(items) => {
            out.push('[');
            json_ws(r, out);
            for (k, it) in items.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                noisy_json(it, r, out);
            }
            out.push(']');
        }
        V::Obj(members) => {
            out.push('{');
            json_ws(r, out);
            for (k, (key, it)) in members.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                json_ws(r, out);
                json_str(key, r, out);
                json_ws(r, out);
                out.push(':');
                noisy_json(it, r, out);
            }
            out.push('}');
        }
        other => canon(other, out),
    }
    json_ws(r, out);
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn is_canonical_uint(s: &str) -> bool {
    s == "0" || (!s.is_empty() && s.len() < 30 && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()))
}

/// JS string literal with a random quote style and random escaping.
fn js_str(s: &str, r: &mut Rng, out: &mut String) {
    let q = ['"', '\'', '`'][r.pick(3) as usize];
    out.push(q);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let cp = c as u32;
        // Backticks keep raw LF; CR would be normalized, quotes can't hold either.
        let must = c == q || c == '\\' || c == '\r' || (c == '\n' && q != '`') || (q == '`' && c == '$');
        if !must && !r.chance(3) {
            out.push(c);
            continue;
        }
        match r.pick(6) {
            0 if c == '\n' => out.push_str("\\n"),
            0 if c == '\r' => out.push_str("\\r"),
            0 if c == '\t' => out.push_str("\\t"),
            0 if cp == 0 && !chars.peek().is_some_and(|d| d.is_ascii_digit()) => out.push_str("\\0"),
            0 if cp == 0xb => out.push_str("\\v"),
            1 if cp < 0x100 => out.push_str(&format!("\\x{cp:02X}")),
            2 => out.push_str(&format!("\\u{{{cp:x}}}")),
            3 if !c.is_ascii_alphanumeric() && c != '\n' && c != '\r' && c != '\u{2028}' && c != '\u{2029}' => {
                // Identity escape: `\'`, `\$`, `\é` ... (not letters/digits, which mean something)
                out.push('\\');
                out.push(c);
            }
            _ if cp >= 0x10000 => {
                let v = cp - 0x10000;
                out.push_str(&format!("\\u{:04x}\\u{:04X}", 0xD800 + (v >> 10), 0xDC00 + (v & 0x3FF)));
            }
            _ => out.push_str(&format!("\\u{cp:04x}")),
        }
        if r.chance(10) {
            out.push_str("\\\n"); // line continuation: contributes nothing
        }
    }
    out.push(q);
}

/// Inserts `_` separators between digits of a digit string.
fn sep(digits: &str, r: &mut Rng) -> String {
    let mut out = String::new();
    for (k, c) in digits.chars().enumerate() {
        if k > 0 && r.chance(5) {
            out.push('_');
        }
        out.push(c);
    }
    out
}

fn js_num(n: &str, r: &mut Rng, out: &mut String) {
    let (neg, rest) = match n.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, n),
    };
    if neg {
        out.push('-');
    } else if r.chance(4) {
        out.push('+');
    }
    // Split into digit runs and separators; separators only inside runs.
    let mut run = String::new();
    for c in rest.chars() {
        if c.is_ascii_digit() {
            run.push(c);
        } else {
            out.push_str(&sep(&run, r));
            run.clear();
            out.push(c);
        }
    }
    out.push_str(&sep(&run, r));
}

fn js_int(n: u64, r: &mut Rng, out: &mut String) {
    match r.pick(4) {
        0 => out.push_str(&sep(&n.to_string(), r)),
        1 => {
            out.push_str(if r.chance(2) { "0x" } else { "0X" });
            out.push_str(&sep(&format!("{n:x}"), r));
        }
        2 => {
            out.push_str("0o");
            out.push_str(&sep(&format!("{n:o}"), r));
        }
        _ => {
            out.push_str("0b");
            out.push_str(&sep(&format!("{n:b}"), r));
        }
    }
}

fn js(v: &V, r: &mut Rng, out: &mut String) {
    js_ws(r, out);
    match v {
        V::Null => out.push_str(if r.chance(2) { "null" } else { "undefined" }),
        V::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        V::Num(n) => js_num(n, r, out),
        V::Int(n) => js_int(*n, r, out),
        V::Str(s) => js_str(s, r, out),
        V::Arr(items) => {
            out.push('[');
            for (k, it) in items.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                js(it, r, out);
            }
            if !items.is_empty() && r.chance(2) {
                out.push(',');
            }
            js_ws(r, out);
            out.push(']');
        }
        V::Obj(members) => {
            out.push('{');
            for (k, (key, it)) in members.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                js_ws(r, out);
                if (is_ident(key) || is_canonical_uint(key)) && r.chance(2) {
                    out.push_str(key);
                } else {
                    js_str(key, r, out);
                }
                js_ws(r, out);
                out.push(':');
                js(it, r, out);
            }
            if !members.is_empty() && r.chance(2) {
                out.push(',');
            }
            js_ws(r, out);
            out.push('}');
        }
    }
    js_ws(r, out);
}

fn check_all_entry_points(s: &str) {
    let compact = to_json(s);
    let pretty = to_json_pretty(s);
    assert_eq!(compact.is_ok(), pretty.is_ok());
    if let (Ok(c), Ok(p)) = (&compact, &pretty) {
        assert!(is_strict_json(c), "output not strict JSON: {c:?}");
        assert_eq!(&to_json(p).unwrap(), c);
        assert_eq!(to_json(c).as_ref(), Ok(c), "not idempotent");
    }
    if let Err(e) = &compact {
        assert!(e.line >= 1 && e.col >= 1);
        assert!(e.line <= s.split('\n').count());
        assert!(!e.message.is_empty());
    }
    let strict = is_strict_json(s);
    assert_eq!(pretty_json(s).is_some(), strict);
    if strict {
        assert!(compact.is_ok(), "strict JSON rejected: {s:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

    /// (a) Differential: canonical JSON in → byte-identical out; serde_json agrees on noisy input.
    #[test]
    fn json_differential(v in value(), seed in any::<u64>()) {
        let c = canonical(&v);
        prop_assert_eq!(to_json(&c).unwrap(), c.clone());
        prop_assert!(is_strict_json(&c));
        let mut noisy = String::new();
        noisy_json(&v, &mut Rng(seed), &mut noisy);
        prop_assert!(is_strict_json(&noisy), "{:?}", noisy);
        let out = to_json(&noisy).unwrap();
        prop_assert_eq!(&out, &c);
        let ours: serde_json::Value = serde_json::from_str(&out).unwrap();
        let theirs: serde_json::Value = serde_json::from_str(&noisy).unwrap();
        prop_assert_eq!(ours, theirs);
        // (e) pretty_json re-compacts to the same thing, and keeps strict-JSON lexemes.
        let p = pretty_json(&noisy).unwrap();
        prop_assert_eq!(to_json(&p).unwrap(), c.clone());
        prop_assert_eq!(pretty_json(&c).unwrap(), to_json_pretty(&c).unwrap());
    }

    /// (b) JS-literal syntax with random keys/quotes/comments/trailing commas/radixes.
    #[test]
    fn js_syntax(v in value(), seed in any::<u64>()) {
        let mut src = String::new();
        js(&v, &mut Rng(seed), &mut src);
        let expected = canonical(&v);
        match to_json(&src) {
            Ok(out) => prop_assert_eq!(out, expected, "src: {:?}", src),
            Err(e) => prop_assert!(false, "src {:?} failed: {}", src, e),
        }
        // (d) + (e)
        check_all_entry_points(&src);
    }

    /// (c) Never panics, on arbitrary text.
    #[test]
    fn no_panic_any_string(s in any::<String>()) {
        check_all_entry_points(&s);
    }

    /// (c) Never panics, on JSON-ish noise (much more likely to get deep into the grammar).
    #[test]
    fn no_panic_jsonish(s in "[{}\\[\\]:,\"'`a-zA-Z0-9 \n/*\\\\.+\\-_$xuobeE]{0,48}") {
        check_all_entry_points(&s);
    }

    /// (c) Never panics, on arbitrary bytes (lossily decoded).
    #[test]
    fn no_panic_bytes(b in prop::collection::vec(any::<u8>(), 0..64)) {
        check_all_entry_points(&String::from_utf8_lossy(&b));
    }

    /// Mutations of valid JS literals: delete/insert/duplicate a char anywhere.
    #[test]
    fn no_panic_mutated(v in value(), seed in any::<u64>(), at in any::<usize>(), what in 0u8..3, c in any::<char>()) {
        let mut src = String::new();
        js(&v, &mut Rng(seed), &mut src);
        let chars: Vec<char> = src.chars().collect();
        let k = if chars.is_empty() { 0 } else { at % chars.len() };
        let mut m: Vec<char> = chars.clone();
        match what {
            0 if !m.is_empty() => { m.remove(k); }
            1 => m.insert(k, c),
            _ => if !m.is_empty() { let d = m[k]; m.insert(k, d); },
        }
        check_all_entry_points(&m.into_iter().collect::<String>());
    }
}

/// Exhaustive bounded check: every string of length <= 5 over a JSON/JS-heavy alphabet
/// (20^5 + 20^4 + ... = 3,368,421 inputs) satisfies all the entry-point invariants. This is the same kind of
/// guarantee a Kani proof gives for a bounded input, just enumerated concretely (whole-parser
/// Kani harnesses only finish for length <= 2; see the `proofs` module in jsobj.rs).
#[test]
fn exhaustive_small_inputs() {
    const ALPHABET: &[u8] = b"{}[]:,\"'`a1 /*\\\n.-x_";
    let max_len = 5;
    let mut buf = Vec::with_capacity(max_len);
    let mut count = 0usize;
    fn go(buf: &mut Vec<u8>, max_len: usize, count: &mut usize) {
        let s = std::str::from_utf8(buf).unwrap();
        check_all_entry_points(s);
        if let Ok(out) = to_json(s) {
            let first = out.as_bytes()[0];
            assert!(b"{[\"tfn-0123456789".contains(&first), "{s:?} -> {out:?}");
        }
        *count += 1;
        if buf.len() == max_len {
            return;
        }
        for &c in ALPHABET {
            buf.push(c);
            go(buf, max_len, count);
            buf.pop();
        }
    }
    go(&mut buf, max_len, &mut count);
    let n = ALPHABET.len();
    assert_eq!(count, (0..=max_len as u32).map(|k| n.pow(k)).sum::<usize>());
}

#[test]
fn deep_nesting_does_not_overflow() {
    for open in ["[", "{a:", "{\"a\":"] {
        let s = open.repeat(200_000);
        assert!(to_json(&s).is_err());
        assert!(pretty_json(&s).is_none());
    }
}

#[test]
fn five_megabytes_is_fast() {
    let item = r#"{"id": 12345, "name": "some name \"quoted\" é", "tags": ["a", "b"], "v": 1.25e3, "ok": true},"#;
    let mut s = String::from("[");
    while s.len() < 5_000_000 {
        s.push_str(item);
    }
    s.push_str("null]");
    let t = std::time::Instant::now();
    let compact = to_json(&s).unwrap();
    let t_compact = t.elapsed();
    let t = std::time::Instant::now();
    let pretty = pretty_json(&s).unwrap();
    let t_pretty = t.elapsed();
    assert_eq!(to_json(&pretty).unwrap(), compact);
    eprintln!("5 MB: to_json {t_compact:?}, pretty_json {t_pretty:?}");
    // Debug builds are ~10-20x slower than release; keep the bound loose here.
    assert!(t_compact.as_millis() < if cfg!(debug_assertions) { 3000 } else { 100 });
}
