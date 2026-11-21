//! Property, algebraic and bounded-exhaustive tests for the vim engine.
//!
//! A reference "applier" (`Model`) plays the app: it applies `Op`s to a (text, anchor, focus)
//! triple, types `Pass` keys the way a plain text editor would, and models undo/redo as a
//! snapshot stack (every `Replace`, and every typed edit, pushes the state before it).
//!
//! Invariants checked after every key (`Model::press`):
//! - every emitted `Select`/`Replace` offset is within the current text and on a char boundary,
//!   and `Replace` ranges are ordered;
//! - `Pass` only happens in Insert mode;
//! - in Normal mode (unless the key emitted `Undo`/`Redo`, where the app's undo places the caret)
//!   the selection is a caret, not past the last char of its line unless the line is empty.

use hitch_core::vim::{Buffer, Mode, Op, Outcome, VKey, Vim};
use proptest::prelude::*;

type Snap = (String, usize, usize);

#[derive(Clone, Debug)]
struct Model {
    text: String,
    anchor: usize,
    focus: usize,
    single: bool,
    undo: Vec<Snap>,
    redo: Vec<Snap>,
    clipboard: Option<String>,
    submits: usize,
}

fn line_bounds(t: &str, p: usize) -> (usize, usize) {
    let ls = t[..p].rfind('\n').map_or(0, |i| i + 1);
    let le = t[p..].find('\n').map_or(t.len(), |i| p + i);
    (ls, le)
}

/// The Normal-mode caret invariant: on a char, or on an empty line.
fn caret_ok(t: &str, p: usize) -> bool {
    if p > t.len() || !t.is_char_boundary(p) {
        return false;
    }
    let (ls, le) = line_bounds(t, p);
    p < le || ls == le
}

impl Model {
    fn new(text: &str, caret: usize, single: bool) -> Model {
        Model {
            text: text.to_string(),
            anchor: caret,
            focus: caret,
            single,
            undo: vec![],
            redo: vec![],
            clipboard: None,
            submits: 0,
        }
    }

    fn snap(&self) -> Snap {
        (self.text.clone(), self.anchor, self.focus)
    }

    fn boundary(&self, p: usize) -> Result<(), String> {
        if p <= self.text.len() && self.text.is_char_boundary(p) {
            Ok(())
        } else {
            Err(format!("offset {p} not a char boundary of {:?}", self.text))
        }
    }

    fn edit(&mut self, start: usize, end: usize, s: &str) {
        self.undo.push(self.snap());
        self.redo.clear();
        self.text.replace_range(start..end, s);
        self.anchor = start + s.len();
        self.focus = self.anchor;
    }

    fn apply(&mut self, op: &Op) -> Result<(), String> {
        match op {
            Op::Select { anchor, focus } => {
                self.boundary(*anchor)?;
                self.boundary(*focus)?;
                self.anchor = *anchor;
                self.focus = *focus;
            }
            Op::Replace { range, text } => {
                if range.start > range.end {
                    return Err(format!("unordered range {range:?}"));
                }
                self.boundary(range.start)?;
                self.boundary(range.end)?;
                self.edit(range.start, range.end, text);
            }
            Op::Undo => {
                if let Some(s) = self.undo.pop() {
                    self.redo.push(self.snap());
                    (self.text, self.anchor, self.focus) = s;
                }
            }
            Op::Redo => {
                if let Some(s) = self.redo.pop() {
                    self.undo.push(self.snap());
                    (self.text, self.anchor, self.focus) = s;
                }
            }
            Op::Copy(s) => self.clipboard = Some(s.clone()),
            Op::Submit => self.submits += 1,
        }
        Ok(())
    }

    /// What a plain text editor does with a key the engine passed on.
    fn type_key(&mut self, key: &VKey) {
        let (s, e) = (self.anchor.min(self.focus), self.anchor.max(self.focus));
        match key {
            VKey::Char(c) if !(self.single && (*c == '\n' || *c == '\r')) => self.edit(s, e, &c.to_string()),
            VKey::Enter if !self.single => self.edit(s, e, "\n"),
            VKey::Tab => self.edit(s, e, "\t"),
            VKey::Backspace if s < e => self.edit(s, e, ""),
            VKey::Backspace if s > 0 => {
                let p = self.text[..s].chars().next_back().map_or(0, |c| s - c.len_utf8());
                self.edit(p, s, "");
            }
            VKey::Left => {
                let p = self.text[..s].chars().next_back().map_or(0, |c| s - c.len_utf8());
                self.anchor = p;
                self.focus = p;
            }
            VKey::Right => {
                let p = self.text[e..].chars().next().map_or(e, |c| e + c.len_utf8());
                self.anchor = p;
                self.focus = p;
            }
            _ => {}
        }
    }

    /// Feed one key through the engine, apply the outcome, check the invariants.
    fn press(&mut self, vim: &mut Vim, key: &VKey) -> Result<Outcome, String> {
        let buf = Buffer { text: &self.text, anchor: self.anchor, focus: self.focus, single_line: self.single };
        let before = vim.mode;
        let out = vim.key(buf, key.clone());
        match &out {
            Outcome::Pass => {
                if before != Mode::Insert {
                    return Err(format!("Pass in {before:?}"));
                }
                self.type_key(key);
            }
            Outcome::Handled(ops) => {
                for op in ops {
                    self.apply(op).map_err(|e| format!("{e} (key {key:?}, ops {ops:?})"))?;
                }
            }
        }
        self.boundary(self.anchor)?;
        self.boundary(self.focus)?;
        let undoish = matches!(&out, Outcome::Handled(ops) if ops.iter().any(|o| matches!(o, Op::Undo | Op::Redo)));
        if vim.mode == Mode::Normal && !undoish {
            if self.anchor != self.focus {
                return Err(format!("Normal mode with a selection {}..{} after {key:?}", self.anchor, self.focus));
            }
            if !caret_ok(&self.text, self.focus) {
                return Err(format!("caret {} past line end in {:?} after {key:?}", self.focus, self.text));
            }
        }
        Ok(out)
    }

    fn run(&mut self, vim: &mut Vim, keys: &[VKey]) -> Result<(), String> {
        for k in keys {
            self.press(vim, k)?;
        }
        Ok(())
    }
}

fn normal() -> Vim {
    let mut v = Vim::new();
    v.mode = Mode::Normal;
    v
}

fn keys(s: &str) -> Vec<VKey> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix("<Esc>") {
            out.push(VKey::Esc);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("<C-r>") {
            out.push(VKey::Ctrl('r'));
            rest = r;
        } else {
            out.push(VKey::Char(c));
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Run `ks` from Normal mode at `caret`; panics (with context) if an invariant breaks.
fn run(text: &str, caret: usize, ks: &str) -> (Model, Vim) {
    let mut m = Model::new(text, caret, false);
    let mut v = normal();
    if let Err(e) = m.run(&mut v, &keys(ks)) {
        panic!("{e}\ntext {text:?} caret {caret} keys {ks:?}");
    }
    (m, v)
}

fn snap_to_boundary(t: &str, i: usize) -> usize {
    let mut p = if t.is_empty() { 0 } else { i % (t.len() + 1) };
    while !t.is_char_boundary(p) {
        p -= 1;
    }
    p
}

// ------------------------------------------------------------------ strategies

const TEXT_CHARS: &[char] = &[
    'a', 'b', 'c', 'x', 'Z', '_', '1', ' ', ' ', '\t', '\n', '\n', '"', '"', '\'', '\\', '{', '}', '(', ')', '[', ']',
    ':', ',', '.', 'é', 'ß', '𝄞', '😀',
];

fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        8 => prop::collection::vec(prop::sample::select(TEXT_CHARS), 0..40).prop_map(|v| v.into_iter().collect()),
        1 => any::<String>(),
        1 => Just(r#"{"k": "v", "arr": [1, 2, {"x": "y"}]}"#.to_string()),
        1 => Just("{\n  \"a\": \"b\",\n  \"c\": [1, 2]\n}\n".to_string()),
    ]
}

const VIM_KEYS: &str = "hjklwbeWBE0^$G%;,{}+-xXdcyDCsSrJ~pPuiaIAoOvV><gftFT123\"'()[]bBwW .";

fn any_key() -> impl Strategy<Value = VKey> {
    prop_oneof![
        12 => prop::sample::select(VIM_KEYS.chars().collect::<Vec<_>>()).prop_map(VKey::Char),
        2 => Just(VKey::Esc),
        1 => prop::sample::select(vec![
            VKey::Enter, VKey::Backspace, VKey::Tab, VKey::Left, VKey::Right, VKey::Up, VKey::Down,
            VKey::Home, VKey::End, VKey::Ctrl('r'), VKey::Ctrl('['), VKey::Ctrl('a'),
        ]),
        1 => prop::sample::select(TEXT_CHARS).prop_map(VKey::Char),
        1 => any::<char>().prop_map(VKey::Char),
    ]
}

/// Lines of plain words (no quotes/brackets), for the algebraic properties.
fn plain_lines() -> impl Strategy<Value = Vec<String>> {
    let chars = vec!['a', 'b', 'é', '𝄞', '_', '.', ' ', ' ', '\t'];
    let line = prop::collection::vec(prop::sample::select(chars), 0..12)
        .prop_map(|v| v.into_iter().collect::<String>());
    prop::collection::vec(line, 1..6)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 20_000, ..ProptestConfig::default() })]

    /// Arbitrary texts × arbitrary key sequences: no panics, every offset valid, caret invariant.
    #[test]
    fn never_panics_and_keeps_invariants(
        text in any_text(),
        caret in any::<usize>(),
        single in any::<bool>(),
        start_normal in any::<bool>(),
        ks in prop::collection::vec(any_key(), 0..40),
    ) {
        let caret = snap_to_boundary(&text, caret);
        let mut m = Model::new(&text, caret, single);
        let mut v = if start_normal { normal() } else { Vim::new() };
        for k in &ks {
            let r = m.press(&mut v, k);
            prop_assert!(r.is_ok(), "{}\ntext {:?} caret {} keys {:?}", r.unwrap_err(), text, caret, ks);
            let _ = v.status();
        }
    }

}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    /// Raw offsets from the app (out of range, inside a char) never panic.
    #[test]
    fn garbage_offsets_never_panic(
        text in any_text(), a in any::<usize>(), f in any::<usize>(), k in any_key(), mode in 0..4u8,
    ) {
        let mut v = Vim::new();
        v.mode = [Mode::Insert, Mode::Normal, Mode::Visual, Mode::VisualLine][mode as usize];
        let a = a % (text.len() + 3);
        let f = f % (text.len() + 3);
        let _ = v.key(Buffer { text: &text, anchor: a, focus: f, single_line: false }, k);
    }

    /// `x` then `P` restores the text (when the caret isn't on the line's last char).
    #[test]
    fn x_then_p_restores(lines in plain_lines(), i in any::<usize>()) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let (_, le) = line_bounds(&text, caret);
        let next = text[caret..].chars().next().map_or(caret, |c| caret + c.len_utf8());
        prop_assume!(caret < le && next < le);
        let (m, _) = run(&text, caret, "xP");
        prop_assert_eq!(m.text, text);
    }

    /// `dd` then `P` restores the text when the line isn't the last; `dd` then `p` when it is.
    #[test]
    fn dd_then_put_restores(lines in plain_lines(), i in any::<usize>()) {
        prop_assume!(lines.len() >= 2);
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let (_, le) = line_bounds(&text, caret);
        let ks = if le < text.len() { "ddP" } else { "ddp" };
        let (m, _) = run(&text, caret, ks);
        prop_assert_eq!(m.text, text);
    }

    /// `yy` then `p` duplicates the caret's line below it.
    #[test]
    fn yy_p_duplicates_line(lines in plain_lines(), i in any::<usize>()) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let idx = text[..caret].matches('\n').count();
        let (m, _) = run(&text, caret, "yyp");
        let mut want = lines.clone();
        want.insert(idx + 1, lines[idx].clone());
        prop_assert_eq!(m.text, want.join("\n"));
    }

    /// `diw` then `P` restores the text whenever the caret lands where the word was.
    #[test]
    fn diw_then_p_restores(lines in plain_lines(), i in any::<usize>()) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let (m1, _) = run(&text, caret, "diw");
        let (m2, _) = run(&text, caret, "diwP");
        if m1.text == text {
            return Ok(()); // nothing to delete (empty line)
        }
        // The deleted text went to the register/clipboard.
        let w = m1.clipboard.clone().expect("diw copies");
        prop_assert_eq!(m1.text.len() + w.len(), text.len());
        // If the caret sits at the deletion point (always, unless the word ended its line,
        // where the caret clamps left), P puts it back.
        let f = m1.focus;
        let at_caret = format!("{}{w}{}", &m1.text[..f], &m1.text[f..]);
        let (ls, le) = line_bounds(&m1.text, f);
        prop_assert!(at_caret == text || (le > ls && f + m1.text[f..].chars().next().unwrap().len_utf8() == le),
            "diw moved the caret off the deletion point: {:?} -> {:?} at {}", text, m1.text, f);
        if at_caret == text {
            prop_assert_eq!(m2.text, text);
        }
    }

    /// `ci"` replaces exactly the inside of the quotes, from anywhere on the line.
    #[test]
    fn ci_quote_replaces_inside(
        pre in "[a-z :{,]{0,8}", inner in "[a-zé𝄞 ,:{}]{0,8}", post in "[a-z ,}]{0,8}", i in any::<usize>(),
    ) {
        let text = format!("{pre}\"{inner}\"{post}");
        let caret = snap_to_boundary(&text, i);
        let caret = if caret == text.len() && !text.is_empty() { text.len() - 1 } else { caret };
        prop_assume!(caret <= pre.len() + inner.len() + 1);
        let (m, v) = run(&text, caret, "ci\"Q<Esc>");
        prop_assert_eq!(v.mode, Mode::Normal);
        prop_assert_eq!(m.text, format!("{pre}\"Q\"{post}"));
    }

    /// Visual-line `>` then `<` over the same lines is the identity.
    #[test]
    fn indent_outdent_identity(lines in plain_lines(), i in any::<usize>(), down in 0..4usize) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let js = "j".repeat(down);
        let (m, _) = run(&text, caret, &format!("V{js}>V{js}<"));
        prop_assert_eq!(m.text, text);
    }

    /// `u` right after any single edit command restores the text before it.
    #[test]
    fn undo_after_edit_restores(lines in plain_lines(), i in any::<usize>(), cmd in prop::sample::select(vec![
        "x", "X", "3x", "dd", "2dd", "dw", "d2w", "de", "db", "D", "d$", "d0", "dj", "dk", "dG", "J", "3J", "~", "5~",
        "p", "P", "3p", "rZ", ">>", "<<", ">j", "diw", "daw", "di\"", "S<Esc>", "cc<Esc>", "cw<Esc>", "ciw<Esc>",
        "C<Esc>", "s<Esc>", "o<Esc>", "O<Esc>", "vjd", "Vd", "vj>", "vlU", "vlrQ", "vjJ", "Vp",
    ])) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let (mut m, mut v) = run(&text, caret, "yiw");
        let before = m.text.clone();
        let depth = m.undo.len();
        m.run(&mut v, &keys(cmd)).unwrap();
        prop_assert!(m.undo.len() <= depth + 1, "{} made {} undo steps", cmd, m.undo.len() - depth);
        m.run(&mut v, &keys("u")).unwrap();
        prop_assert_eq!(m.text, before, "cmd {}", cmd);
    }

    /// Counts: `3x` == `xxx` (with three chars left on the line), `2w` == `ww`, `d2w` == `2dw`.
    #[test]
    fn counts_match_repetition(lines in plain_lines(), i in any::<usize>()) {
        let text = lines.join("\n");
        let caret = snap_to_boundary(&text, i);
        let (_, le) = line_bounds(&text, caret);
        if text[caret..le].chars().count() >= 3 {
            let (a, _) = run(&text, caret, "3x");
            let (b, _) = run(&text, caret, "xxx");
            prop_assert_eq!((a.text, a.focus), (b.text, b.focus));
        }
        let (a, _) = run(&text, caret, "2w");
        let (b, _) = run(&text, caret, "ww");
        prop_assert_eq!(a.focus, b.focus);
        let (a, _) = run(&text, caret, "3j");
        let (b, _) = run(&text, caret, "jjj");
        prop_assert_eq!(a.focus, b.focus);
        let (a, _) = run(&text, caret, "d2w");
        let (b, _) = run(&text, caret, "2dw");
        prop_assert_eq!(a.text, b.text);
    }
}

/// Bounded exhaustive check: every key sequence of length ≤ 3 over an alphabet of important
/// keys, from every caret position of a handful of small texts (multi-line, and single-line
/// for texts without newlines). Depth-first, cloning the (engine, model) state per prefix.
#[test]
fn exhaustive_short_sequences() {
    let texts = ["", "a", "ab c", "{\"k\": 1}", "x\ny", "é𝄞", "a\n\n(b)", " \t\n"];
    let mut alphabet: Vec<VKey> =
        "hljkwbeWE0^$xXDCsSrdcypPuUiaIAoOvVft;\"'%J~><G{}g2".chars().map(VKey::Char).collect();
    alphabet.extend([VKey::Esc, VKey::Enter, VKey::Ctrl('r'), VKey::Backspace, VKey::Up]);
    let mut sequences = 0usize;

    fn dfs(m: &Model, v: &Vim, depth: usize, alphabet: &[VKey], path: &mut Vec<VKey>, count: &mut usize) {
        if depth == 0 {
            return;
        }
        for k in alphabet {
            let mut m2 = m.clone();
            let mut v2 = v.clone();
            path.push(k.clone());
            if let Err(e) = m2.press(&mut v2, k) {
                panic!("{e}\nstart text {:?}, keys {path:?}", m.text);
            }
            *count += 1;
            dfs(&m2, &v2, depth - 1, alphabet, path, count);
            path.pop();
        }
    }

    let started = std::time::Instant::now();
    for text in texts {
        let carets: Vec<usize> = (0..=text.len()).filter(|&p| text.is_char_boundary(p)).collect();
        let singles: &[bool] = if text.contains('\n') { &[false] } else { &[false, true] };
        for &single in singles {
            for &caret in &carets {
                let m = Model::new(text, caret, single);
                dfs(&m, &normal(), 3, &alphabet, &mut Vec::new(), &mut sequences);
            }
        }
    }
    eprintln!("exhaustive: {sequences} sequences in {:?}", started.elapsed());
}
