//! Bracket and quote pairing while typing, as code editors do: an opener brings its closer, a
//! closer that's already there is stepped over, Backspace between an empty pair removes both,
//! and an opener typed over a selection wraps it.
//!
//! Pure: it reads the text and selection and says what to do; the app applies it.

/// What a keystroke becomes. `replace` is a byte range of the text to replace with `insert`,
/// then the selection is set to `select` (byte offsets in the new text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub replace: std::ops::Range<usize>,
    pub insert: String,
    pub select: (usize, usize),
}

const PAIRS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\''), ('`', '`')];

fn closer_of(c: char) -> Option<char> {
    PAIRS.iter().find(|(o, _)| *o == c).map(|(_, cl)| *cl)
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}')
}

/// Whether a closer may be added before `next`: at the end, before space, a closer or
/// punctuation that ends a value. Before a word it would be in the way.
fn room_before(next: Option<char>) -> bool {
    match next {
        None => true,
        Some(c) => c.is_whitespace() || is_closer(c) || matches!(c, ',' | ';' | ':' | '.'),
    }
}

/// Typing `c` with the selection `anchor..focus` in `text`. `None`: type it as usual.
pub fn on_char(text: &str, anchor: usize, focus: usize, c: char) -> Option<Edit> {
    if anchor > text.len() || focus > text.len() || !text.is_char_boundary(anchor) || !text.is_char_boundary(focus) {
        return None;
    }
    let (start, end) = (anchor.min(focus), anchor.max(focus));
    let next = text[end..].chars().next();
    let prev = text[..start].chars().next_back();
    let len = c.len_utf8();
    // Wrap a selection.
    if start != end {
        let close = closer_of(c)?;
        let inner = &text[start..end];
        let insert = format!("{c}{inner}{close}");
        return Some(Edit { replace: start..end, insert, select: (start + len, end + len) });
    }
    // Step over a closer (or closing quote) that's already there.
    if (is_closer(c) || is_quote(c)) && next == Some(c) {
        return Some(Edit { replace: start..start, insert: String::new(), select: (start + len, start + len) });
    }
    let close = closer_of(c)?;
    if is_quote(c) {
        // Not after a word character (an apostrophe in "don't") or a backslash (an escape).
        if prev.is_some_and(|p| p.is_alphanumeric() || p == '\\' || p == '_') {
            return None;
        }
    }
    if !room_before(next) {
        return None;
    }
    Some(Edit { replace: start..start, insert: format!("{c}{close}"), select: (start + len, start + len) })
}

/// Backspace at a caret between an empty pair (`(|)`, `"|"`) removes both. `None`: delete as
/// usual.
pub fn on_backspace(text: &str, anchor: usize, focus: usize) -> Option<Edit> {
    if anchor != focus || focus > text.len() || !text.is_char_boundary(focus) {
        return None;
    }
    let prev = text[..focus].chars().next_back()?;
    let next = text[focus..].chars().next()?;
    if closer_of(prev) != Some(next) {
        return None;
    }
    let start = focus - prev.len_utf8();
    Some(Edit { replace: start..focus + next.len_utf8(), insert: String::new(), select: (start, start) })
}

/// Applies an edit to a string (for callers and tests that keep plain text).
pub fn apply(text: &str, e: &Edit) -> String {
    let mut s = String::with_capacity(text.len() + e.insert.len());
    s.push_str(&text[..e.replace.start]);
    s.push_str(&e.insert);
    s.push_str(&text[e.replace.end..]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typ(text: &str, caret: usize, c: char) -> (String, usize) {
        match on_char(text, caret, caret, c) {
            Some(e) => (apply(text, &e), e.select.1),
            None => {
                let mut s = text.to_string();
                s.insert(caret, c);
                (s, caret + c.len_utf8())
            }
        }
    }

    #[test]
    fn openers_pair_and_closers_step_over() {
        assert_eq!(typ("", 0, '{'), ("{}".into(), 1));
        assert_eq!(typ("{}", 1, '}'), ("{}".into(), 2));
        assert_eq!(typ("", 0, '"'), ("\"\"".into(), 1));
        assert_eq!(typ("\"\"", 1, '"'), ("\"\"".into(), 2));
        assert_eq!(typ("a: ", 3, '['), ("a: []".into(), 4));
    }

    #[test]
    fn no_pair_before_a_word_or_after_one() {
        assert_eq!(typ("abc", 0, '('), ("(abc".into(), 1));
        assert_eq!(typ("don", 3, '\''), ("don'".into(), 4));
        assert_eq!(typ("\\", 1, '"'), ("\\\"".into(), 2));
    }

    #[test]
    fn selection_wraps() {
        let e = on_char("say hi", 4, 6, '"').unwrap();
        assert_eq!(apply("say hi", &e), "say \"hi\"");
        assert_eq!(e.select, (5, 7));
    }

    #[test]
    fn backspace_removes_an_empty_pair() {
        let e = on_backspace("x()", 2, 2).unwrap();
        assert_eq!(apply("x()", &e), "x");
        assert!(on_backspace("(a)", 2, 2).is_none());
        assert!(on_backspace("", 0, 0).is_none());
    }
}
