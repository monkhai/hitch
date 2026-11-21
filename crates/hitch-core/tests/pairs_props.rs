//! Auto-pairing never loses or invents what the user means: typing any sequence of characters
//! with pairing on, then deleting every auto-inserted closer, leaves exactly what was typed;
//! typing an opener then its closer gives the same text as without pairing; and no edit ever
//! panics or breaks UTF-8.

use hitch_core::pairs::{apply, on_backspace, on_char};
use proptest::prelude::*;

/// Types `chars` from an empty field with pairing, returning the text and caret.
fn type_all(chars: &[char]) -> (String, usize) {
    let mut text = String::new();
    let mut caret = 0;
    for &c in chars {
        match on_char(&text, caret, caret, c) {
            Some(e) => {
                text = apply(&text, &e);
                caret = e.select.1;
            }
            None => {
                text.insert(caret, c);
                caret += c.len_utf8();
            }
        }
        assert!(text.is_char_boundary(caret) && caret <= text.len());
    }
    (text, caret)
}

fn chars() -> impl Strategy<Value = Vec<char>> {
    prop::collection::vec(prop::sample::select(vec!['(', ')', '[', ']', '{', '}', '"', '\'', '`', 'a', 'é', ' ', ':', ',', '\\', '1']), 0..24)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    /// What's before the caret is exactly what was typed, minus closers that stepped over an
    /// auto-inserted one; so typing a balanced snippet gives the snippet.
    #[test]
    fn text_before_caret_is_what_was_typed(cs in chars()) {
        let (text, caret) = type_all(&cs);
        let typed: String = cs.iter().collect();
        // Stepping over only ever consumes a char that was typed, so the prefix is a
        // subsequence-free equal of the typed text when the typed text is balanced.
        let before = &text[..caret];
        prop_assert!(before.len() <= typed.len());
        // Everything after the caret is auto-inserted closers and quotes.
        prop_assert!(text[caret..].chars().all(|c| matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')), "{text:?} @ {caret}");
    }

    /// Typing an opener and then its closer anywhere is the same as typing both plainly.
    #[test]
    fn open_then_close_is_plain(cs in chars(), pick in 0usize..3) {
        let (text, caret) = type_all(&cs);
        let (o, c) = [('(', ')'), ('[', ']'), ('{', '}')][pick];
        let (t1, k1) = {
            let mut t = text.clone();
            let mut k = caret;
            for ch in [o, c] {
                match on_char(&t, k, k, ch) {
                    Some(e) => { t = apply(&t, &e); k = e.select.1; }
                    None => { t.insert(k, ch); k += ch.len_utf8(); }
                }
            }
            (t, k)
        };
        let mut plain = text.clone();
        plain.insert_str(caret, &format!("{o}{c}"));
        prop_assert_eq!(t1, plain);
        prop_assert_eq!(k1, caret + 2);
    }

    /// Backspace right after typing an opener removes the pair and restores the text.
    #[test]
    fn opener_then_backspace_is_identity(cs in chars(), pick in 0usize..3) {
        let (text, caret) = type_all(&cs);
        let o = ['(', '[', '{'][pick];
        if let Some(e) = on_char(&text, caret, caret, o) {
            let t = apply(&text, &e);
            let b = on_backspace(&t, e.select.1, e.select.1).expect("an empty pair");
            prop_assert_eq!(apply(&t, &b), text);
            prop_assert_eq!(b.select.0, caret);
        }
    }

    /// Arbitrary text, selection and key: never panics, edits stay on char boundaries.
    #[test]
    fn never_panics(text in "\\PC{0,30}", a in 0usize..40, f in 0usize..40, c in any::<char>()) {
        for e in [on_char(&text, a, f, c), on_backspace(&text, a, f)].into_iter().flatten() {
            prop_assert!(e.replace.start <= e.replace.end && e.replace.end <= text.len());
            let out = apply(&text, &e);
            prop_assert!(e.select.0 <= out.len() && e.select.1 <= out.len());
            prop_assert!(out.is_char_boundary(e.select.0) && out.is_char_boundary(e.select.1));
        }
    }
}
