//! "JS as JSON": request bodies written as JavaScript object literals, sent as JSON.
//!
//! [`to_json`] accepts a superset of JSON (comments, trailing commas, unquoted and numeric
//! keys, single-quoted and backtick strings, hex/octal/binary numbers, numeric separators,
//! `undefined`) and produces compact canonical JSON with key order preserved.
//! [`pretty_json`] pretty-prints strict JSON (response bodies) without touching its lexemes.
//!
//! The parser is iterative (an explicit stack, no recursion), single pass and linear time.
//! Errors carry a 1-based line and column (in chars) pointing at the offending character.

use std::borrow::Cow;
use std::fmt;

/// Error message text. Under Kani the format string itself is used, so the model checker
/// doesn't have to explore `core::fmt` (only the message wording differs).
#[cfg(not(kani))]
macro_rules! msg {
    ($($t:tt)*) => { Cow::<'static, str>::Owned(format!($($t)*)) };
}
#[cfg(kani)]
macro_rules! msg {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        $(let _ = || { let _ = $arg; };)*
        Cow::<'static, str>::Borrowed($fmt)
    }};
}

/// Deepest nesting of objects/arrays accepted before giving up with an error.
pub const MAX_DEPTH: usize = 512;

/// Why a body couldn't be read, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line.
    pub line: usize,
    /// 1-based column, counted in chars.
    pub col: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, col {}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parses a JS object/array/value literal (a superset of JSON) and returns compact JSON.
pub fn to_json(src: &str) -> Result<String, ParseError> {
    run(src, false, false)
}

/// Like [`to_json`], pretty-printed with 2-space indentation.
pub fn to_json_pretty(src: &str) -> Result<String, ParseError> {
    run(src, false, true)
}

/// Whether `src` is valid JSON (RFC 8259; lone surrogate escapes are rejected).
pub fn is_strict_json(src: &str) -> bool {
    run(src, true, false).is_ok()
}

/// Pretty-prints strict JSON with 2-space indentation, keeping every string and number lexeme
/// exactly as written. `None` when `src` isn't valid JSON.
pub fn pretty_json(src: &str) -> Option<String> {
    run(src, true, true).ok()
}

fn run(src: &str, strict: bool, pretty: bool) -> Result<String, ParseError> {
    let mut p = Parser {
        s: src,
        b: src.as_bytes(),
        i: 0,
        out: String::with_capacity(src.len() + src.len() / 8 + 8),
        strict,
        pretty,
    };
    match p.parse() {
        Ok(()) => Ok(p.out),
        Err(e) => {
            let (line, col) = line_col(src, e.pos);
            Err(ParseError { line, col, message: e.msg.into_owned() })
        }
    }
}

/// 1-based line and char column of byte offset `pos`.
fn line_col(s: &str, pos: usize) -> (usize, usize) {
    let mut pos = pos.min(s.len());
    while !s.is_char_boundary(pos) {
        pos -= 1;
    }
    let before = &s.as_bytes()[..pos];
    let line = before.iter().filter(|&&c| c == b'\n').count() + 1;
    let line_start = before.iter().rposition(|&c| c == b'\n').map_or(0, |k| k + 1);
    // Chars = bytes that aren't UTF-8 continuation bytes (0b10xx_xxxx).
    let col = before[line_start..].iter().filter(|&&c| (c & 0xC0) != 0x80).count() + 1;
    (line, col)
}

struct Err {
    pos: usize,
    msg: Cow<'static, str>,
}

type R<T> = Result<T, Err>;

fn err<T>(pos: usize, msg: impl Into<Cow<'static, str>>) -> R<T> {
    Err(Err { pos, msg: msg.into() })
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    out: String,
    /// Strict JSON grammar; strings and numbers are copied verbatim.
    strict: bool,
    pretty: bool,
}

fn closer(is_obj: bool) -> u8 {
    if is_obj { b'}' } else { b']' }
}

/// Unicode property lookups, only ever asked about non-ASCII chars. Kani proofs run on ASCII
/// input, so under Kani these assert they're unreachable instead of dragging the Unicode tables
/// into the model (a reachable call would fail the proof, so this can't hide anything).
mod unicode {
    #[cfg(not(kani))]
    pub fn alphabetic(c: char) -> bool {
        c.is_alphabetic()
    }
    #[cfg(not(kani))]
    pub fn alphanumeric(c: char) -> bool {
        c.is_alphanumeric()
    }
    #[cfg(not(kani))]
    pub fn whitespace(c: char) -> bool {
        c.is_whitespace()
    }
    #[cfg(kani)]
    pub fn alphabetic(_: char) -> bool {
        panic!("non-ASCII path reached under Kani")
    }
    #[cfg(kani)]
    pub fn alphanumeric(_: char) -> bool {
        panic!("non-ASCII path reached under Kani")
    }
    #[cfg(kani)]
    pub fn whitespace(_: char) -> bool {
        panic!("non-ASCII path reached under Kani")
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$' || (!c.is_ascii() && unicode::alphabetic(c))
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || c == '$'
        || (!c.is_ascii() && (unicode::alphanumeric(c) || c == '\u{200C}' || c == '\u{200D}'))
}

/// The code point a UTF-16 surrogate pair stands for (`hi` in D800..=DBFF, `lo` in DC00..=DFFF).
fn combine_surrogates(hi: u32, lo: u32) -> u32 {
    0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
}

/// Writes `v` in decimal at the end of `buf`; returns the index of the first digit.
fn u128_decimal(mut v: u128, buf: &mut [u8; 40]) -> usize {
    let mut k = buf.len();
    loop {
        k -= 1;
        buf[k] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            return k;
        }
    }
}

fn hex_val(c: u8) -> Option<u32> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as u32),
        b'a'..=b'f' => Some((c - b'a' + 10) as u32),
        b'A'..=b'F' => Some((c - b'A' + 10) as u32),
        _ => None,
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<u8> {
        self.b.get(self.i + k).copied()
    }

    /// The char at byte offset `at` (which must be a char boundary).
    fn char_at(&self, at: usize) -> Option<char> {
        match self.b.get(at) {
            Some(&c) if c < 0x80 => Some(c as char),
            Some(_) => self.s.get(at..).and_then(|t| t.chars().next()),
            None => None,
        }
    }

    fn found(&self) -> Cow<'static, str> {
        match self.char_at(self.i) {
            None => Cow::Borrowed("end of input"),
            Some(c) => msg!("{c:?}"),
        }
    }

    fn newline_indent(&mut self, level: usize) {
        if self.pretty {
            self.out.push('\n');
            for _ in 0..level {
                self.out.push_str("  ");
            }
        }
    }

    fn skip_ws(&mut self) -> R<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.i += 1,
                _ if self.strict => return Ok(()),
                Some(0x0B | 0x0C) => self.i += 1,
                Some(b'/') => match self.peek_at(1) {
                    Some(b'/') => {
                        let rest = &self.b[self.i..];
                        match rest.iter().position(|&c| c == b'\n' || c == b'\r') {
                            Some(k) => self.i += k,
                            None => self.i = self.b.len(),
                        }
                    }
                    Some(b'*') => match self.b[self.i + 2..].windows(2).position(|w| w == b"*/") {
                        Some(k) => self.i += k + 4,
                        None => return err(self.i, "unterminated comment (missing */)"),
                    },
                    _ => return Ok(()),
                },
                Some(c) if c >= 0x80 => match self.char_at(self.i) {
                    Some(ch) if unicode::whitespace(ch) || ch == '\u{FEFF}' => self.i += ch.len_utf8(),
                    _ => return Ok(()),
                },
                _ => return Ok(()),
            }
        }
    }

    fn parse(&mut self) -> R<()> {
        // true = object, false = array.
        let mut stack: Vec<bool> = Vec::new();
        let mut need_value = true;
        loop {
            if need_value {
                self.skip_ws()?;
                match self.peek() {
                    Some(c @ (b'{' | b'[')) => {
                        let is_obj = c == b'{';
                        if stack.len() >= MAX_DEPTH {
                            return err(self.i, msg!("nesting too deep (more than {MAX_DEPTH} levels)"));
                        }
                        self.i += 1;
                        self.out.push(c as char);
                        stack.push(is_obj);
                        self.skip_ws()?;
                        if self.peek() == Some(closer(is_obj)) {
                            self.i += 1;
                            self.out.push(closer(is_obj) as char);
                            stack.pop();
                            need_value = false;
                        } else {
                            self.newline_indent(stack.len());
                            if is_obj {
                                self.member_key()?;
                            }
                        }
                        continue;
                    }
                    _ => {
                        self.scalar()?;
                        need_value = false;
                    }
                }
            }
            // A value just ended.
            let Some(&is_obj) = stack.last() else { break };
            let close = closer(is_obj);
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.skip_ws()?;
                    if self.peek() == Some(close) {
                        if self.strict {
                            return err(self.i, "trailing comma is not allowed in JSON");
                        }
                        self.i += 1;
                        stack.pop();
                        self.newline_indent(stack.len());
                        self.out.push(close as char);
                    } else {
                        self.out.push(',');
                        self.newline_indent(stack.len());
                        if is_obj {
                            self.member_key()?;
                        }
                        need_value = true;
                    }
                }
                Some(c) if c == close => {
                    self.i += 1;
                    stack.pop();
                    self.newline_indent(stack.len());
                    self.out.push(close as char);
                }
                _ => {
                    let msg = if is_obj { "expected ',' or '}'" } else { "expected ',' or ']'" };
                    return err(self.i, msg!("{msg}, found {}", self.found()));
                }
            }
        }
        self.skip_ws()?;
        if self.i < self.b.len() {
            return err(self.i, msg!("unexpected {} after the value", self.found()));
        }
        Ok(())
    }

    /// Parses `key :` (whitespace already skipped) and emits `"key":`.
    fn member_key(&mut self) -> R<()> {
        match self.peek() {
            Some(b'"') => self.string()?,
            Some(b'\'' | b'`') if !self.strict => self.string()?,
            Some(b'0'..=b'9' | b'.') if !self.strict => {
                self.out.push('"');
                self.number()?;
                self.out.push('"');
            }
            Some(_) if !self.strict && self.char_at(self.i).is_some_and(is_ident_start) => {
                let start = self.i;
                self.i = self.ident_end(start);
                self.out.push('"');
                self.out.push_str(&self.s[start..self.i]);
                self.out.push('"');
            }
            _ => {
                let msg = if self.strict {
                    "expected a property name in double quotes"
                } else {
                    "expected a property name"
                };
                return err(self.i, msg!("{msg}, found {}", self.found()));
            }
        }
        self.skip_ws()?;
        if self.peek() != Some(b':') {
            return err(self.i, msg!("expected ':' after property name, found {}", self.found()));
        }
        self.i += 1;
        self.out.push(':');
        if self.pretty {
            self.out.push(' ');
        }
        self.skip_ws()
    }

    fn ident_end(&self, start: usize) -> usize {
        let mut end = start;
        while let Some(c) = self.char_at(end) {
            let ok = if end == start { is_ident_start(c) } else { is_ident_continue(c) };
            if !ok {
                break;
            }
            end += c.len_utf8();
        }
        end
    }

    fn scalar(&mut self) -> R<()> {
        let Some(c) = self.peek() else {
            return err(self.i, "unexpected end of input, expected a value");
        };
        match c {
            b'"' => self.string(),
            b'\'' | b'`' if !self.strict => self.string(),
            b'-' | b'0'..=b'9' => self.number(),
            b'+' | b'.' if !self.strict => self.number(),
            _ if self.strict => {
                for w in ["true", "false", "null"] {
                    if self.s[self.i..].starts_with(w) {
                        self.i += w.len();
                        self.out.push_str(w);
                        return Ok(());
                    }
                }
                err(self.i, msg!("expected a value, found {}", self.found()))
            }
            _ if self.char_at(self.i).is_some_and(is_ident_start) => {
                let start = self.i;
                let end = self.ident_end(start);
                let word = &self.s[start..end];
                let out = match word {
                    "true" | "false" | "null" => word,
                    "undefined" => "null",
                    "NaN" | "Infinity" => {
                        return err(start, msg!("{word} is not valid JSON (use null or a string)"));
                    }
                    _ => {
                        return err(start, msg!("unexpected identifier '{word}' (strings need quotes)"));
                    }
                };
                self.i = end;
                self.out.push_str(out);
                Ok(())
            }
            _ => err(self.i, msg!("expected a value, found {}", self.found())),
        }
    }

    // ---------------------------------------------------------------- strings

    fn string(&mut self) -> R<()> {
        if self.strict { self.strict_string() } else { self.js_string() }
    }

    /// Reads `\u` + 4 hex digits (or `\u{...}` outside strict mode) with `self.i` at the `u`.
    fn read_u(&mut self, esc_start: usize) -> R<u32> {
        self.i += 1;
        if !self.strict && self.peek() == Some(b'{') {
            self.i += 1;
            let mut v: u32 = 0;
            let mut n = 0;
            while let Some(d) = self.peek().and_then(hex_val) {
                v = v.saturating_mul(16).saturating_add(d);
                n += 1;
                self.i += 1;
            }
            if n == 0 || self.peek() != Some(b'}') {
                return err(esc_start, "invalid \\u{...} escape");
            }
            self.i += 1;
            if v > 0x10FFFF {
                return err(esc_start, "\\u{...} escape is beyond U+10FFFF");
            }
            return Ok(v);
        }
        let mut v = 0;
        for _ in 0..4 {
            match self.peek().and_then(hex_val) {
                Some(d) => {
                    v = v * 16 + d;
                    self.i += 1;
                }
                None => return err(esc_start, "invalid \\u escape (expected 4 hex digits)"),
            }
        }
        Ok(v)
    }

    /// `\u` escape with `self.i` at the `u`; pairs surrogates. Returns the char.
    fn unicode_escape(&mut self, esc_start: usize) -> R<char> {
        let v = self.read_u(esc_start)?;
        let cp = match v {
            0xD800..=0xDBFF => {
                if self.peek() == Some(b'\\') && self.peek_at(1) == Some(b'u') {
                    let low_start = self.i;
                    self.i += 1;
                    let lo = self.read_u(low_start)?;
                    if !(0xDC00..=0xDFFF).contains(&lo) {
                        return err(esc_start, msg!("unpaired surrogate \\u{v:04X}"));
                    }
                    combine_surrogates(v, lo)
                } else {
                    return err(esc_start, msg!("unpaired surrogate \\u{v:04X}"));
                }
            }
            0xDC00..=0xDFFF => return err(esc_start, msg!("unpaired surrogate \\u{v:04X}")),
            _ => v,
        };
        match char::from_u32(cp) {
            Some(c) => Ok(c),
            None => err(esc_start, "invalid unicode escape"),
        }
    }

    fn strict_string(&mut self) -> R<()> {
        let start = self.i;
        self.i += 1;
        loop {
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            match self.peek() {
                None => return err(start, "unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    self.out.push_str(&self.s[start..self.i]);
                    return Ok(());
                }
                Some(b'\\') => {
                    let esc = self.i;
                    self.i += 1;
                    match self.peek() {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.i += 1,
                        Some(b'u') => {
                            self.unicode_escape(esc)?;
                        }
                        None => return err(start, "unterminated string"),
                        Some(_) => return err(esc, msg!("invalid escape '\\{}' in JSON string", self.found_char())),
                    }
                }
                Some(_) => return err(self.i, "control character in string must be escaped"),
            }
        }
    }

    fn found_char(&self) -> String {
        self.char_at(self.i).map(String::from).unwrap_or_default()
    }

    fn push_char_escaped(&mut self, c: char) {
        match c {
            '"' => self.out.push_str("\\\""),
            '\\' => self.out.push_str("\\\\"),
            '\n' => self.out.push_str("\\n"),
            '\t' => self.out.push_str("\\t"),
            '\r' => self.out.push_str("\\r"),
            '\u{8}' => self.out.push_str("\\b"),
            '\u{c}' => self.out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let v = c as usize;
                self.out.push_str("\\u00");
                self.out.push(HEX[v >> 4] as char);
                self.out.push(HEX[v & 15] as char);
            }
            c => self.out.push(c),
        }
    }

    fn js_string(&mut self) -> R<()> {
        let q = self.b[self.i];
        let start = self.i;
        self.i += 1;
        self.out.push('"');
        loop {
            let run = self.i;
            while let Some(c) = self.peek() {
                if c == q || c == b'\\' || c == b'"' || c < 0x20 || (q == b'`' && c == b'$') {
                    break;
                }
                self.i += 1;
            }
            self.out.push_str(&self.s[run..self.i]);
            let Some(c) = self.peek() else {
                return err(start, "unterminated string");
            };
            if c == q {
                self.i += 1;
                self.out.push('"');
                return Ok(());
            }
            match c {
                b'"' => {
                    self.i += 1;
                    self.out.push_str("\\\"");
                }
                b'$' => {
                    if self.peek_at(1) == Some(b'{') {
                        return err(self.i, "template substitutions (${...}) aren't supported; use a plain string");
                    }
                    self.i += 1;
                    self.out.push('$');
                }
                b'\n' | b'\r' => {
                    if q != b'`' {
                        return err(start, "unterminated string (line break inside quotes; use \\n or backticks)");
                    }
                    // Template literals normalize CRLF and CR to LF.
                    self.i += 1;
                    if c == b'\r' && self.peek() == Some(b'\n') {
                        self.i += 1;
                    }
                    self.out.push_str("\\n");
                }
                b'\\' => self.js_escape(start)?,
                _ => {
                    self.i += 1;
                    self.push_char_escaped(c as char);
                }
            }
        }
    }

    /// `self.i` at the backslash.
    fn js_escape(&mut self, str_start: usize) -> R<()> {
        let esc = self.i;
        self.i += 1;
        let Some(e) = self.peek() else {
            return err(str_start, "unterminated string");
        };
        match e {
            b'n' => self.out.push_str("\\n"),
            b't' => self.out.push_str("\\t"),
            b'r' => self.out.push_str("\\r"),
            b'b' => self.out.push_str("\\b"),
            b'f' => self.out.push_str("\\f"),
            b'v' => self.out.push_str("\\u000b"),
            b'"' => self.out.push_str("\\\""),
            b'\\' => self.out.push_str("\\\\"),
            b'0' if !self.peek_at(1).is_some_and(|d| d.is_ascii_digit()) => self.out.push_str("\\u0000"),
            b'0'..=b'9' => return err(esc, "octal escape sequences aren't allowed; use \\x or \\u"),
            b'x' => {
                let hi = self.peek_at(1).and_then(hex_val);
                let lo = self.peek_at(2).and_then(hex_val);
                let (Some(hi), Some(lo)) = (hi, lo) else {
                    return err(esc, "invalid \\x escape (expected 2 hex digits)");
                };
                self.i += 3;
                self.push_char_escaped(char::from((hi * 16 + lo) as u8));
                return Ok(());
            }
            b'u' => {
                let c = self.unicode_escape(esc)?;
                self.push_char_escaped(c);
                return Ok(());
            }
            b'\n' => {}
            b'\r' => {
                if self.peek_at(1) == Some(b'\n') {
                    self.i += 1;
                }
            }
            c if c < 0x80 => self.push_char_escaped(c as char),
            _ => {
                // Non-ASCII: U+2028/U+2029 are line continuations, anything else stands for itself.
                let ch = self.char_at(self.i).unwrap_or('\u{FFFD}');
                self.i += ch.len_utf8();
                if ch != '\u{2028}' && ch != '\u{2029}' {
                    self.out.push(ch);
                }
                return Ok(());
            }
        }
        self.i += 1;
        Ok(())
    }

    // ---------------------------------------------------------------- numbers

    fn number(&mut self) -> R<()> {
        if self.strict { self.strict_number() } else { self.js_number() }
    }

    fn strict_number(&mut self) -> R<()> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.i += 1;
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return err(self.i - 1, "leading zeros are not allowed in numbers");
                }
            }
            Some(b'1'..=b'9') => self.skip_ascii_digits(),
            _ => return err(self.i, msg!("invalid number: expected a digit, found {}", self.found())),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return err(self.i, msg!("expected a digit after '.', found {}", self.found()));
            }
            self.skip_ascii_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return err(self.i, msg!("expected exponent digits, found {}", self.found()));
            }
            self.skip_ascii_digits();
        }
        self.out.push_str(&self.s[start..self.i]);
        Ok(())
    }

    fn skip_ascii_digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
    }

    /// Decimal digits with `_` separators; emits them without separators. Returns the count.
    fn js_digits(&mut self) -> R<usize> {
        let mut n = 0;
        loop {
            match self.peek() {
                Some(c @ b'0'..=b'9') => {
                    self.out.push(c as char);
                    n += 1;
                    self.i += 1;
                }
                Some(b'_') if n > 0 && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => self.i += 1,
                Some(b'_') => return err(self.i, "numeric separator '_' must sit between digits"),
                _ => return Ok(n),
            }
        }
    }

    fn js_number(&mut self) -> R<()> {
        let start = self.i;
        let neg = match self.peek() {
            Some(b'-') => {
                self.i += 1;
                true
            }
            Some(b'+') => {
                self.i += 1;
                false
            }
            _ => false,
        };
        if self.char_at(self.i).is_some_and(is_ident_start) {
            let end = self.ident_end(self.i);
            let word = &self.s[self.i..end];
            if word == "Infinity" || word == "NaN" {
                return err(start, msg!("{word} is not valid JSON (use null or a string)"));
            }
            return err(self.i, msg!("invalid number: unexpected '{word}'"));
        }
        if neg {
            self.out.push('-');
        }
        if self.peek() == Some(b'0') {
            let radix = match self.peek_at(1) {
                Some(b'x' | b'X') => Some(16),
                Some(b'o' | b'O') => Some(8),
                Some(b'b' | b'B') => Some(2),
                _ => None,
            };
            if let Some(radix) = radix {
                return self.radix_number(radix);
            }
            if self.peek_at(1).is_some_and(|c| c.is_ascii_digit() || c == b'_') {
                return err(self.i, "leading zeros are not allowed in numbers (use 0o for octal)");
            }
        }
        let int_digits = self.js_digits()?;
        let mut plain_int = true;
        if self.peek() == Some(b'.') {
            let dot = self.i;
            self.i += 1;
            if int_digits == 0 {
                if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return err(dot, "invalid number: expected a digit");
                }
                self.out.push('0');
            }
            self.out.push('.');
            if self.js_digits()? == 0 {
                self.out.push('0');
            }
            plain_int = false;
        } else if int_digits == 0 {
            return err(self.i, msg!("invalid number: expected a digit, found {}", self.found()));
        }
        if let Some(e @ (b'e' | b'E')) = self.peek() {
            self.i += 1;
            self.out.push(e as char);
            if let Some(sign @ (b'+' | b'-')) = self.peek() {
                self.i += 1;
                self.out.push(sign as char);
            }
            if self.js_digits()? == 0 {
                return err(self.i, msg!("expected exponent digits, found {}", self.found()));
            }
            plain_int = false;
        }
        if plain_int && self.peek() == Some(b'n') {
            self.i += 1; // BigInt suffix
        }
        self.check_number_end()
    }

    fn check_number_end(&self) -> R<()> {
        match self.char_at(self.i) {
            Some(c) if is_ident_continue(c) => err(self.i, msg!("invalid character {c:?} in number")),
            _ => Ok(()),
        }
    }

    /// `0x` / `0o` / `0b` literal with `self.i` at the `0`; the sign is already emitted.
    fn radix_number(&mut self, radix: u32) -> R<()> {
        // The whole-parser Kani harnesses use an alphabet without `0`, so this is unreachable
        // there; failing loudly keeps that honest while sparing CBMC the symbolic u128 math
        // (which `decimal_rendering_round_trips` covers on its own).
        if cfg!(kani) {
            panic!("radix literal reached under Kani");
        }
        let start = self.i;
        self.i += 2;
        let mut v: u128 = 0;
        let mut n = 0;
        loop {
            match self.peek() {
                Some(b'_') if n > 0 && self.peek_at(1).and_then(hex_val).is_some_and(|d| d < radix) => self.i += 1,
                Some(b'_') => return err(self.i, "numeric separator '_' must sit between digits"),
                Some(c) => match hex_val(c) {
                    Some(d) if d < radix => {
                        v = match v.checked_mul(radix as u128).and_then(|v| v.checked_add(d as u128)) {
                            Some(v) => v,
                            None => return err(start, "number is too large (more than 128 bits)"),
                        };
                        n += 1;
                        self.i += 1;
                    }
                    _ => break,
                },
                None => break,
            }
        }
        if n == 0 {
            return err(self.i, "expected digits after the radix prefix");
        }
        if self.peek() == Some(b'n') {
            self.i += 1;
        }
        self.check_number_end()?;
        let mut buf = [0u8; 40];
        let k = u128_decimal(v, &mut buf);
        for &d in &buf[k..] {
            self.out.push(d as char);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> String {
        to_json(s).unwrap_or_else(|e| panic!("{s:?}: {e}"))
    }

    fn e(s: &str) -> ParseError {
        to_json(s).expect_err(s)
    }

    #[test]
    fn example_from_the_brief() {
        assert_eq!(
            j("{ key: \"value\", 'n': 0x1F, list: [1, 2,], // comment\n }"),
            r#"{"key":"value","n":31,"list":[1,2]}"#
        );
    }

    #[test]
    fn scalars_and_top_level() {
        assert_eq!(j("  true "), "true");
        assert_eq!(j("undefined"), "null");
        assert_eq!(j("'hi'"), r#""hi""#);
        assert_eq!(j("[]"), "[]");
        assert_eq!(j("{ }"), "{}");
    }

    #[test]
    fn keys() {
        assert_eq!(j("{1: 'a', $x_1: 2, `b`: 3, ключ: 4, 0x10: 5, .5: 6}"), r#"{"1":"a","$x_1":2,"b":3,"ключ":4,"16":5,"0.5":6}"#);
        assert_eq!(j("{a:1,a:2}"), r#"{"a":1,"a":2}"#);
        assert_eq!(j("{true: 1, null: 2}"), r#"{"true":1,"null":2}"#);
    }

    #[test]
    fn numbers() {
        assert_eq!(j("[1.0, 1e5, 1E+5, -0, 12345678901234567890123456789]"), "[1.0,1e5,1E+5,-0,12345678901234567890123456789]");
        assert_eq!(j("[.5, 5., +1, -.5, 5.e3]"), "[0.5,5.0,1,-0.5,5.0e3]");
        assert_eq!(j("[0x1F, 0XfF, 0o17, 0b101, -0x10, 1_000, 0x1_0]"), "[31,255,15,5,-16,1000,16]");
        assert_eq!(j("0xffffffffffffffffffffffffffffffff"), u128::MAX.to_string());
        assert_eq!(j("10n"), "10");
        assert!(e("0x100000000000000000000000000000000").message.contains("too large"));
        assert!(e("NaN").message.contains("NaN is not valid JSON"));
        assert!(e("-Infinity").message.contains("Infinity"));
        assert!(e("1__0").message.contains("separator"));
        assert!(e("1_").message.contains("separator"));
        assert!(e("0x_1").message.contains("separator"));
        assert!(e("007").message.contains("leading zeros"));
        assert!(e("1e").message.contains("exponent"));
        assert!(e("0b2").message.contains("expected digits"));
        assert!(e("1a").message.contains("in number"));
        assert!(e(".").message.contains("invalid number"));
    }

    #[test]
    fn strings() {
        assert_eq!(j(r#"'a"b'"#), r#""a\"b""#);
        assert_eq!(j(r#""it\'s""#), r#""it's""#);
        assert_eq!(j(r"'\x41\u0042\u{43}\u{1F600}\uD83D\uDE00\v\0\/\`'"), "\"ABC😀😀\\u000b\\u0000/`\"");
        assert_eq!(j("'a\\\nb'"), r#""ab""#);
        assert_eq!(j("`line1\r\nline2`"), r#""line1\nline2""#);
        assert_eq!(j("'tab\there'"), r#""tab\there""#);
        assert_eq!(j("'\u{1}'"), r#""\u0001""#);
        assert_eq!(j("'é \\é'"), "\"é é\"");
        assert_eq!(j("`cost: $5`"), r#""cost: $5""#);
        assert!(e("`${x}`").message.contains("${"));
        assert!(e(r"'\uD83D'").message.contains("unpaired surrogate"));
        assert!(e(r"'\uDE00'").message.contains("unpaired surrogate"));
        assert!(e(r"'\u{110000}'").message.contains("beyond"));
        assert!(e(r"'\1'").message.contains("octal"));
        assert!(e("'abc").message.contains("unterminated string"));
        assert!(e("'a\nb'").message.contains("line break"));
    }

    #[test]
    fn comments_and_trailing_commas() {
        assert_eq!(j("/* a */ [ /* b */ 1 // c\n , // d\n ] // e"), "[1]");
        assert_eq!(j("{a:{b:[1,],},}"), r#"{"a":{"b":[1]}}"#);
        assert!(e("[1 /* x").message.contains("unterminated comment"));
        assert!(e("[,]").message.contains("expected a value"));
        assert!(e("[1,,]").message.contains("expected a value"));
    }

    #[test]
    fn error_positions() {
        let err = e("{\n  a: 1\n  b: 2\n}");
        assert_eq!((err.line, err.col), (3, 3));
        assert!(err.message.starts_with("expected ',' or '}'"), "{}", err.message);
        assert_eq!(err.to_string(), format!("line 3, col 3: {}", err.message));
        let err = e("['é', x]");
        assert_eq!((err.line, err.col), (1, 7));
        assert!(err.message.contains("unexpected identifier 'x'"));
        let err = e("{a: 1");
        assert_eq!((err.line, err.col), (1, 6));
        assert!(err.message.contains("end of input"));
        let err = e("\n  'abc");
        assert_eq!((err.line, err.col), (2, 3));
        let err = e("");
        assert_eq!((err.line, err.col), (1, 1));
        assert!(e("1 2").message.contains("after the value"));
        assert!(e("{a 1}").message.contains("expected ':'"));
    }

    #[test]
    fn depth_limit() {
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(to_json(&ok).is_ok());
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert!(e(&deep).message.contains("nesting too deep"));
        let huge = "{a:".repeat(100_000);
        assert!(to_json(&huge).is_err());
    }

    #[test]
    fn pretty() {
        assert_eq!(to_json_pretty("{a:[1,{},[]],b:{c:null}}").unwrap(), "{\n  \"a\": [\n    1,\n    {},\n    []\n  ],\n  \"b\": {\n    \"c\": null\n  }\n}");
        assert_eq!(pretty_json(r#"{"a":"\u0041","n":1.50e+3}"#).unwrap(), "{\n  \"a\": \"\\u0041\",\n  \"n\": 1.50e+3\n}");
        assert_eq!(pretty_json("[]").unwrap(), "[]");
        assert_eq!(pretty_json("{a:1}"), None);
    }

    #[test]
    fn strictness() {
        for ok in ["0", "-0.5e-7", r#""\u00e9\/""#, " [ 1 , { \"a\" : [ ] } ] ", "\"\u{7f}\""] {
            assert!(is_strict_json(ok), "{ok}");
        }
        for bad in ["", "01", "1.", ".5", "+1", "[1,]", "{\"a\":1,}", "'a'", "{a:1}", "\"\t\"", "// c\n1", "\u{feff}1", "\"\\x41\"", "\"\\uD800\"", "nul", "1 2"] {
            assert!(!is_strict_json(bad), "{bad:?}");
        }
    }

    #[test]
    fn large_input_is_linear() {
        let item = r#"{"id":12345,"name":"some name \"quoted\" é","tags":["a","b"],"v":1.25e3},"#;
        let mut s = String::from("[");
        while s.len() < 5_000_000 {
            s.push_str(item);
        }
        s.push_str("null]");
        let t = std::time::Instant::now();
        let out = to_json(&s).unwrap();
        assert_eq!(out, s);
        assert!(pretty_json(&s).is_some());
        // Generous bound for debug builds; release is far faster.
        assert!(t.elapsed().as_secs() < 10);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    const ALPHABET: &[u8] = b"{}[]:,\"'a1 /";

    /// A symbolic ASCII string of length `<= N` over `ALPHABET`.
    fn symbolic_input<const N: usize>() -> ([u8; N], usize) {
        let bytes: [u8; N] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= N);
        for b in bytes.iter() {
            kani::assume(ALPHABET.contains(b));
        }
        (bytes, len)
    }

    /// `to_json` never panics; on success its output is ASCII and starts like a JSON value.
    #[kani::proof]
    #[kani::unwind(4)]
    fn to_json_no_panic_and_well_formed_start() {
        let (bytes, len) = symbolic_input::<2>();
        let s = std::str::from_utf8(&bytes[..len]).unwrap();
        if let Ok(out) = to_json(s) {
            assert!(out.is_ascii());
            let first = out.as_bytes()[0];
            assert!(b"{[\"tfn-0123456789".contains(&first));
        }
    }

    /// Strict JSON is a subset of the JS dialect, and `pretty_json` agrees with `is_strict_json`.
    #[kani::proof]
    #[kani::unwind(4)]
    fn strict_json_is_accepted_by_to_json() {
        let (bytes, len) = symbolic_input::<2>();
        let s = std::str::from_utf8(&bytes[..len]).unwrap();
        let strict = is_strict_json(s);
        assert_eq!(pretty_json(s).is_some(), strict);
        if strict {
            assert!(to_json(s).is_ok());
        }
    }

    /// Errors always point inside the input (or one past its end).
    #[kani::proof]
    #[kani::unwind(4)]
    fn error_positions_in_range() {
        let (bytes, len) = symbolic_input::<2>();
        let s = std::str::from_utf8(&bytes[..len]).unwrap();
        if let Err(e) = to_json(s) {
            assert!(e.line == 1);
            assert!(e.col >= 1 && e.col <= len + 1);
        }
    }
    fn empty_parser() -> Parser<'static> {
        Parser { s: "", b: b"", i: 0, out: String::with_capacity(8), strict: false, pretty: false }
    }

    /// For every char: the escaped form is valid JSON string content that decodes back to it.
    #[kani::proof]
    #[kani::unwind(8)]
    fn escaping_any_char_is_valid_json() {
        let c: char = kani::any();
        let mut p = empty_parser();
        p.push_char_escaped(c);
        let out = p.out.as_bytes();
        let cp = c as u32;
        if cp >= 0x20 && c != '"' && c != '\\' {
            // Passed through untouched (UTF-8, never escaped).
            let mut buf = [0u8; 4];
            assert!(out == c.encode_utf8(&mut buf).as_bytes());
        } else {
            assert!(out[0] == b'\\');
            assert!(out.iter().all(|&b| (0x20..0x7f).contains(&b)));
            let decoded = match out[1] {
                b'"' => '"' as u32,
                b'\\' => '\\' as u32,
                b'n' => 10,
                b't' => 9,
                b'r' => 13,
                b'b' => 8,
                b'f' => 12,
                b'u' => {
                    assert!(out.len() == 6);
                    out[2..].iter().fold(0, |acc, &h| acc * 16 + hex_val(h).unwrap())
                }
                _ => panic!("unexpected escape"),
            };
            assert!(out.len() == 2 || out[1] == b'u');
            assert!(decoded == cp);
        }
    }

    /// Any valid surrogate pair combines to a supplementary-plane scalar value, and the
    /// combination is injective.
    #[kani::proof]
    fn surrogate_pairs_combine_to_valid_chars() {
        let hi: u32 = kani::any();
        let lo: u32 = kani::any();
        kani::assume((0xD800..=0xDBFF).contains(&hi) && (0xDC00..=0xDFFF).contains(&lo));
        let cp = combine_surrogates(hi, lo);
        assert!((0x10000..=0x10FFFF).contains(&cp));
        assert!(char::from_u32(cp).is_some());
        // Inverse (UTF-16 encoding) recovers the pair.
        assert!(0xD800 + ((cp - 0x10000) >> 10) == hi);
        assert!(0xDC00 + ((cp - 0x10000) & 0x3FF) == lo);
    }

    /// `hex_val` agrees with `char::to_digit(16)` on every byte.
    #[kani::proof]
    fn hex_val_matches_to_digit() {
        let b: u8 = kani::any();
        assert!(hex_val(b) == (b as char).to_digit(16));
    }

    /// Decimal rendering of radix literals: digits only, no leading zero, and they read back to
    /// the same value (checked on u16 inputs: symbolic u128 division is what CBMC chokes on).
    #[kani::proof]
    #[kani::unwind(7)]
    fn decimal_rendering_round_trips() {
        let v: u16 = kani::any();
        let mut buf = [0u8; 40];
        let k = u128_decimal(v as u128, &mut buf);
        let digits = &buf[k..];
        assert!(!digits.is_empty() && digits.len() <= 5);
        assert!(digits.len() == 1 || digits[0] != b'0');
        let mut back: u128 = 0;
        for &d in digits {
            assert!(d.is_ascii_digit());
            back = back * 10 + (d - b'0') as u128;
        }
        assert!(back == v as u128);
    }

    /// Error positions: line = 1 + newlines before the offset, col is 1-based and in range.
    #[kani::proof]
    #[kani::unwind(5)]
    fn line_col_is_consistent() {
        let bytes: [u8; 3] = kani::any();
        let len: usize = kani::any();
        let pos: usize = kani::any();
        kani::assume(len <= 3 && pos <= len + 1);
        for b in bytes.iter() {
            kani::assume(*b == b'\n' || *b == b'a');
        }
        let s = std::str::from_utf8(&bytes[..len]).unwrap();
        let (line, col) = line_col(s, pos);
        let p = pos.min(len);
        let newlines = bytes[..p].iter().filter(|&&b| b == b'\n').count();
        assert!(line == newlines + 1);
        assert!(col >= 1 && col <= p + 1);
        if p > 0 && bytes[p - 1] == b'\n' {
            assert!(col == 1);
        }
    }
}
