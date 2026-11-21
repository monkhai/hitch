//! Vim-style modal editing for Hitch's text fields.
//!
//! The engine is pure: [`Vim::key`] reads a [`Buffer`] snapshot (the field's text plus its
//! `anchor`/`focus` selection, byte offsets) and returns an [`Outcome`]: either [`Outcome::Pass`]
//! (the text editor handles the key itself, e.g. typing in Insert mode) or a list of [`Op`]s the
//! app applies in order. The engine keeps only modal state (mode, pending keys, counts, the
//! unnamed register, the last `f`/`t` search, the visual anchor and the desired column).
//!
//! Conventions:
//! - In Normal mode the caret is "on" the char starting at `focus`; it never sits on a line's
//!   `\n` (or past the end of the text) unless the line is empty. Every key handled in Normal mode
//!   leaves the caret clamped this way (after `u`/`Ctrl-r` the app's undo places the caret; the
//!   next key re-clamps it).
//! - Every command that edits emits exactly one [`Op::Replace`] (so one `u` undoes it), followed
//!   by an explicit [`Op::Select`] for the resulting caret.
//! - All offsets are on UTF-8 char boundaries; the engine never panics, whatever the input
//!   (offsets out of range or inside a char are clamped down to a boundary first).

use std::ops::Range;

/// Editing mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
    Visual,
    VisualLine,
}

/// A key as the engine sees it. `Ctrl` carries a lowercase letter (or `[`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VKey {
    Char(char),
    Esc,
    Enter,
    Backspace,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Ctrl(char),
}

/// A snapshot of the focused field.
#[derive(Clone, Copy, Debug)]
pub struct Buffer<'a> {
    pub text: &'a str,
    pub anchor: usize,
    pub focus: usize,
    pub single_line: bool,
}

/// An operation for the app to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Set the selection (caret when equal). Byte offsets on char boundaries of the text as it
    /// stands after the ops before this one.
    Select { anchor: usize, focus: usize },
    /// Replace `range` (byte offsets into the current text, after earlier ops) with `text`. The
    /// app applies it as one undoable edit and then leaves the caret at
    /// `range.start + text.len()` unless a later `Select` says otherwise.
    Replace { range: Range<usize>, text: String },
    Undo,
    Redo,
    /// Also put this on the system clipboard (yanks and deletes do this).
    Copy(String),
    /// Normal-mode Enter in a single-line field: send the request.
    Submit,
}

/// What to do with a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not the engine's: let the text editor handle the key normally (typing in Insert mode).
    Pass,
    /// Taken: apply these ops in order (possibly none, to swallow the key).
    Handled(Vec<Op>),
}

/// Counts are capped so a run of digits can't make the engine loop or allocate without bound.
const MAX_COUNT: usize = 9999;
/// Upper bound on the bytes one counted paste inserts.
const MAX_PASTE: usize = 1 << 20;
/// Upper bound on the `Undo`/`Redo` ops one counted `u`/`Ctrl-r` emits.
const MAX_UNDO: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
}

impl Operator {
    fn from_char(c: char) -> Option<Operator> {
        Some(match c {
            'd' => Operator::Delete,
            'c' => Operator::Change,
            'y' => Operator::Yank,
            '>' => Operator::Indent,
            '<' => Operator::Outdent,
            _ => return None,
        })
    }

    fn char(self) -> char {
        match self {
            Operator::Delete => 'd',
            Operator::Change => 'c',
            Operator::Yank => 'y',
            Operator::Indent => '>',
            Operator::Outdent => '<',
        }
    }
}

/// `f`, `F`, `t`, `T`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindKind {
    To,
    BackTo,
    Till,
    BackTill,
}

impl FindKind {
    fn from_char(c: char) -> Option<FindKind> {
        Some(match c {
            'f' => FindKind::To,
            'F' => FindKind::BackTo,
            't' => FindKind::Till,
            'T' => FindKind::BackTill,
            _ => return None,
        })
    }

    fn reversed(self) -> FindKind {
        match self {
            FindKind::To => FindKind::BackTo,
            FindKind::BackTo => FindKind::To,
            FindKind::Till => FindKind::BackTill,
            FindKind::BackTill => FindKind::Till,
        }
    }

    fn forward(self) -> bool {
        matches!(self, FindKind::To | FindKind::Till)
    }

    fn till(self) -> bool {
        matches!(self, FindKind::Till | FindKind::BackTill)
    }
}

/// A key that waits for the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prefix {
    G,
    Find(FindKind),
    Replace,
    Object { inner: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Down,
    Up,
    Word(bool),
    Back(bool),
    WordEnd(bool),
    LineStart,
    FirstNonBlank,
    LineEnd,
    Top,
    Bottom,
    Find(FindKind, char),
    Repeat(bool),
    Match,
    ParaFwd,
    ParaBack,
    NextLine,
    PrevLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Exclusive,
    Inclusive,
    Linewise,
}

enum Parsed {
    Motion(Motion),
    Prefix(Prefix),
    Other,
}

fn parse_motion(key: &VKey) -> Parsed {
    let m = match key {
        VKey::Char('h') | VKey::Left | VKey::Backspace => Motion::Left,
        VKey::Char('l') | VKey::Char(' ') | VKey::Right => Motion::Right,
        VKey::Char('j') | VKey::Down => Motion::Down,
        VKey::Char('k') | VKey::Up => Motion::Up,
        VKey::Char('w') => Motion::Word(false),
        VKey::Char('W') => Motion::Word(true),
        VKey::Char('b') => Motion::Back(false),
        VKey::Char('B') => Motion::Back(true),
        VKey::Char('e') => Motion::WordEnd(false),
        VKey::Char('E') => Motion::WordEnd(true),
        VKey::Char('0') | VKey::Home => Motion::LineStart,
        VKey::Char('^') => Motion::FirstNonBlank,
        VKey::Char('$') | VKey::End => Motion::LineEnd,
        VKey::Char('G') => Motion::Bottom,
        VKey::Char(';') => Motion::Repeat(false),
        VKey::Char(',') => Motion::Repeat(true),
        VKey::Char('%') => Motion::Match,
        VKey::Char('}') => Motion::ParaFwd,
        VKey::Char('{') => Motion::ParaBack,
        VKey::Char('+') | VKey::Enter => Motion::NextLine,
        VKey::Char('-') => Motion::PrevLine,
        VKey::Char('g') => return Parsed::Prefix(Prefix::G),
        VKey::Char(c) => match FindKind::from_char(*c) {
            Some(f) => return Parsed::Prefix(Prefix::Find(f)),
            None => return Parsed::Other,
        },
        _ => return Parsed::Other,
    };
    Parsed::Motion(m)
}

fn is_escape(key: &VKey) -> bool {
    matches!(key, VKey::Esc | VKey::Ctrl('['))
}

/// The char a key types as the argument of `f`, `t`, `r`, a text object, etc.
fn key_char(key: &VKey) -> Option<char> {
    match key {
        VKey::Char(c) => Some(*c),
        VKey::Tab => Some('\t'),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
struct Register {
    text: String,
    linewise: bool,
}

#[derive(Clone, Copy)]
struct Cx<'a> {
    t: &'a str,
    single: bool,
}

/// The modal state machine. One per app (or per field); feed it every key of the focused field.
#[derive(Clone, Debug, Default)]
pub struct Vim {
    pub mode: Mode,
    count: Option<usize>,
    op: Option<Operator>,
    op_count: Option<usize>,
    prefix: Option<Prefix>,
    keys: String,
    register: Register,
    last_find: Option<(FindKind, char)>,
    /// Desired column (in chars) for `j`/`k`; `usize::MAX` after `$`.
    want_col: Option<usize>,
    vanchor: usize,
    vcursor: usize,
    /// The selection last emitted in Visual mode; if the buffer's differs, re-derive from it.
    last_sel: Option<(usize, usize)>,
}

fn select(p: usize) -> Op {
    Op::Select { anchor: p, focus: p }
}

impl Vim {
    /// A fresh engine, in Insert mode.
    pub fn new() -> Vim {
        Vim::default()
    }

    /// Short label for the status bar: "INSERT", "NORMAL", "VISUAL", "V-LINE", plus any pending
    /// keys, e.g. "NORMAL 2d".
    pub fn status(&self) -> String {
        let name = match self.mode {
            Mode::Insert => "INSERT",
            Mode::Normal => "NORMAL",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
        };
        if self.keys.is_empty() { name.to_string() } else { format!("{name} {}", self.keys) }
    }

    /// Called when a field gains focus: resets pending keys, keeps mode as is.
    pub fn reset_pending(&mut self) {
        self.clear_pending();
        self.want_col = None;
        self.last_sel = None;
    }

    /// Handle one key of the focused field.
    pub fn key(&mut self, buf: Buffer, key: VKey) -> Outcome {
        let t = buf.text;
        let anchor = floor_boundary(t, buf.anchor);
        let focus = floor_boundary(t, buf.focus);
        let cx = Cx { t, single: buf.single_line };
        match self.mode {
            Mode::Insert => {
                if !is_escape(&key) {
                    return Outcome::Pass;
                }
                self.clear_pending();
                self.want_col = None;
                self.last_sel = None;
                self.mode = Mode::Normal;
                let p = if focus > line_start(t, focus) { prev(t, focus) } else { focus };
                Outcome::Handled(vec![select(clamp(t, p))])
            }
            Mode::Normal => {
                let pos = clamp(t, focus);
                let mut ops = self.normal(cx, pos, key);
                let moved = ops.iter().any(|o| !matches!(o, Op::Copy(_) | Op::Submit));
                if !moved && (anchor != pos || focus != pos) {
                    ops.push(select(pos));
                }
                Outcome::Handled(ops)
            }
            Mode::Visual | Mode::VisualLine => {
                if self.last_sel != Some((anchor, focus)) {
                    // The selection changed under us (mouse, another field): re-derive.
                    if focus > anchor {
                        self.vanchor = anchor;
                        self.vcursor = prev(t, focus);
                    } else if focus < anchor {
                        self.vanchor = prev(t, anchor);
                        self.vcursor = focus;
                    } else {
                        self.vanchor = focus;
                        self.vcursor = focus;
                    }
                }
                self.vanchor = clamp(t, self.vanchor);
                self.vcursor = clamp(t, self.vcursor);
                let mut ops = self.visual(cx, key);
                if matches!(self.mode, Mode::Visual | Mode::VisualLine) {
                    ops.push(self.visual_select(t));
                } else {
                    self.last_sel = None;
                    let edited = ops.iter().any(|o| matches!(o, Op::Select { .. } | Op::Replace { .. }));
                    if !edited {
                        ops.push(select(clamp(t, self.vanchor.min(self.vcursor))));
                    }
                }
                Outcome::Handled(ops)
            }
        }
    }

    fn clear_pending(&mut self) {
        self.count = None;
        self.op = None;
        self.op_count = None;
        self.prefix = None;
        self.keys.clear();
    }

    /// The effective count: the count before the operator times the one after it.
    fn count(&self) -> Option<usize> {
        match (self.count, self.op_count) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1)).min(MAX_COUNT)),
        }
    }

    /// If `key` is a count digit, record it and return true.
    fn take_digit(&mut self, key: &VKey) -> bool {
        let VKey::Char(c) = *key else { return false };
        let Some(d) = c.to_digit(10) else { return false };
        let slot = if self.op.is_some() { &mut self.op_count } else { &mut self.count };
        if d == 0 && slot.is_none() {
            return false; // `0` is a motion
        }
        *slot = Some(slot.unwrap_or(0).saturating_mul(10).saturating_add(d as usize).min(MAX_COUNT));
        self.keys.push(c);
        true
    }

    fn set_prefix(&mut self, prefix: Prefix, key: &VKey) {
        self.prefix = Some(prefix);
        if let Some(c) = key_char(key) {
            self.keys.push(c);
        }
    }

    fn set_register(&mut self, text: String, linewise: bool) {
        self.register = Register { text, linewise };
    }

    // ---------------------------------------------------------------- Normal mode

    fn normal(&mut self, cx: Cx, pos: usize, key: VKey) -> Vec<Op> {
        let t = cx.t;
        if let Some(prefix) = self.prefix.take() {
            return self.normal_prefix(cx, pos, prefix, key);
        }
        if is_escape(&key) {
            self.clear_pending();
            return vec![];
        }
        if self.take_digit(&key) {
            return vec![];
        }
        if let Some(op) = self.op {
            if key == VKey::Char(op.char()) {
                let n = self.count().unwrap_or(1);
                self.clear_pending();
                let b = down_lines(t, pos, n - 1);
                return self.apply_lines(cx, op, pos, b, pos);
            }
            if let VKey::Char(c @ ('i' | 'a')) = key {
                self.set_prefix(Prefix::Object { inner: c == 'i' }, &key);
                return vec![];
            }
            return match parse_motion(&key) {
                Parsed::Motion(m) => self.motion(cx, pos, m),
                Parsed::Prefix(p) => {
                    self.set_prefix(p, &key);
                    vec![]
                }
                Parsed::Other => {
                    self.clear_pending();
                    vec![]
                }
            };
        }

        let n = self.count().unwrap_or(1);
        let ops = match key {
            VKey::Char(c) if Operator::from_char(c).is_some() => {
                self.op = Operator::from_char(c);
                self.keys.push(c);
                return vec![];
            }
            VKey::Char('x') => {
                let e = right_n(t, pos, n);
                self.apply_chars(cx, Operator::Delete, pos, e)
            }
            VKey::Char('X') => {
                let s = left_n(t, pos, n);
                self.apply_chars(cx, Operator::Delete, s, pos)
            }
            VKey::Char('D') => {
                self.op = Some(Operator::Delete);
                return self.motion(cx, pos, Motion::LineEnd);
            }
            VKey::Char('C') => {
                self.op = Some(Operator::Change);
                return self.motion(cx, pos, Motion::LineEnd);
            }
            VKey::Char('s') => {
                let e = right_n(t, pos, n);
                self.apply_chars(cx, Operator::Change, pos, e)
            }
            VKey::Char('S') => self.apply_lines(cx, Operator::Change, pos, down_lines(t, pos, n - 1), pos),
            VKey::Char('Y') => self.apply_lines(cx, Operator::Yank, pos, down_lines(t, pos, n - 1), pos),
            VKey::Char('r') => {
                self.set_prefix(Prefix::Replace, &key);
                return vec![];
            }
            VKey::Char('~') => self.toggle(cx, pos, n),
            VKey::Char('J') => self.join(cx, line_start(t, pos), n.max(2) - 1),
            VKey::Char('p') => self.paste(cx, pos, true, n),
            VKey::Char('P') => self.paste(cx, pos, false, n),
            VKey::Char('u') => vec![Op::Undo; n.min(MAX_UNDO)],
            VKey::Ctrl('r') => vec![Op::Redo; n.min(MAX_UNDO)],
            VKey::Char('i') => self.insert_at(pos),
            VKey::Char('a') => {
                let p = if ch(t, pos).is_some_and(|c| c != '\n') { next(t, pos) } else { pos };
                self.insert_at(p)
            }
            VKey::Char('I') => self.insert_at(first_non_blank(t, line_start(t, pos))),
            VKey::Char('A') => self.insert_at(line_end(t, pos)),
            VKey::Char('o') if cx.single => self.insert_at(line_end(t, pos)),
            VKey::Char('O') if cx.single => self.insert_at(first_non_blank(t, line_start(t, pos))),
            VKey::Char('o') => {
                let le = line_end(t, pos);
                let indent = leading_blanks(sl(t, line_start(t, pos)..le));
                let text = format!("\n{indent}");
                self.mode = Mode::Insert;
                vec![Op::Replace { range: le..le, text }, select(le + 1 + indent.len())]
            }
            VKey::Char('O') => {
                let ls = line_start(t, pos);
                let indent = leading_blanks(sl(t, ls..line_end(t, pos)));
                let text = format!("{indent}\n");
                self.mode = Mode::Insert;
                vec![Op::Replace { range: ls..ls, text }, select(ls + indent.len())]
            }
            VKey::Char(c @ ('v' | 'V')) => {
                self.mode = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                self.vanchor = pos;
                self.vcursor = pos;
                vec![self.visual_select(t)]
            }
            VKey::Enter if cx.single => vec![Op::Submit],
            _ => match parse_motion(&key) {
                Parsed::Motion(m) => return self.motion(cx, pos, m),
                Parsed::Prefix(p) => {
                    self.set_prefix(p, &key);
                    return vec![];
                }
                Parsed::Other => vec![],
            },
        };
        self.clear_pending();
        ops
    }

    fn normal_prefix(&mut self, cx: Cx, pos: usize, prefix: Prefix, key: VKey) -> Vec<Op> {
        if is_escape(&key) {
            self.clear_pending();
            return vec![];
        }
        match prefix {
            Prefix::G => match key {
                VKey::Char('g') => self.motion(cx, pos, Motion::Top),
                _ => {
                    self.clear_pending();
                    vec![]
                }
            },
            Prefix::Find(f) => match key_char(&key) {
                Some(c) => self.motion(cx, pos, Motion::Find(f, c)),
                None => {
                    self.clear_pending();
                    vec![]
                }
            },
            Prefix::Replace => {
                let n = self.count().unwrap_or(1);
                self.clear_pending();
                match key_char(&key) {
                    Some(c) => self.replace_chars(cx, pos, n, c),
                    None => vec![],
                }
            }
            Prefix::Object { inner } => {
                let count = self.count().unwrap_or(1);
                let op = self.op;
                self.clear_pending();
                let (Some(op), Some(c)) = (op, key_char(&key)) else { return vec![] };
                match text_object(cx.t, pos, c, inner, count) {
                    Some((s, e, true)) => self.apply_lines(cx, op, s, prev(cx.t, e), pos),
                    Some((s, e, false)) => self.apply_chars(cx, op, s, e),
                    None => vec![],
                }
            }
        }
    }

    fn insert_at(&mut self, p: usize) -> Vec<Op> {
        self.mode = Mode::Insert;
        vec![select(p)]
    }

    /// Run a motion: move the caret, or apply the pending operator over it.
    fn motion(&mut self, cx: Cx, pos: usize, m: Motion) -> Vec<Op> {
        let count = self.count();
        let op = self.op;
        self.clear_pending();
        let res = self.eval_motion(cx, pos, m, count, op);
        if !matches!(m, Motion::Down | Motion::Up) {
            self.want_col = if m == Motion::LineEnd { Some(usize::MAX) } else { None };
        }
        let Some((target, kind)) = res else { return vec![] };
        match op {
            Some(op) => {
                self.want_col = None;
                let (s, e) = (pos.min(target), pos.max(target));
                match kind {
                    Kind::Linewise => self.apply_lines(cx, op, s, e, pos),
                    Kind::Exclusive => self.apply_chars(cx, op, s, e),
                    Kind::Inclusive => self.apply_chars(cx, op, s, next(cx.t, e)),
                }
            }
            None => vec![select(clamp(cx.t, target))],
        }
    }

    /// Where a motion lands from `pos`, and how an operator treats the span. `None` if it fails.
    fn eval_motion(
        &mut self,
        cx: Cx,
        pos: usize,
        m: Motion,
        count: Option<usize>,
        op: Option<Operator>,
    ) -> Option<(usize, Kind)> {
        let t = cx.t;
        let n = count.unwrap_or(1).max(1);
        Some(match m {
            Motion::Left => (left_n(t, pos, n), Kind::Exclusive),
            Motion::Right => (right_n(t, pos, n), Kind::Exclusive),
            Motion::Down | Motion::Up | Motion::NextLine | Motion::PrevLine => {
                if cx.single {
                    return None;
                }
                let cur = line_index(t, pos);
                let last = line_count(t) - 1;
                let target = if matches!(m, Motion::Down | Motion::NextLine) {
                    cur.saturating_add(n).min(last)
                } else {
                    cur.saturating_sub(n)
                };
                if target == cur {
                    return None;
                }
                let ls = nth_line_start(t, target);
                if matches!(m, Motion::Down | Motion::Up) {
                    let col = *self.want_col.get_or_insert_with(|| col_of(t, pos));
                    (at_col(t, ls, col), Kind::Linewise)
                } else {
                    (first_non_blank(t, ls), Kind::Linewise)
                }
            }
            Motion::Word(big) => {
                if op == Some(Operator::Change) && ch(t, pos).is_some_and(|c| !c.is_whitespace()) {
                    // `cw` on a word acts like `ce` (without skipping past a one-char word).
                    let mut q = pos;
                    for i in 0..n {
                        if !(i == 0 && at_word_end(t, q, big)) {
                            q = word_end(t, q, big);
                        }
                    }
                    return Some((q, Kind::Inclusive));
                }
                let mut q = pos;
                for i in 0..n {
                    let mut nq = word_fwd(t, q, big);
                    if op.is_some() && i + 1 == n {
                        // `dw` on a line's last word stops at the end of the line.
                        let le = line_end(t, q);
                        if q < le && nq > le {
                            nq = le;
                        }
                    }
                    q = nq;
                }
                (q, Kind::Exclusive)
            }
            Motion::Back(big) => ((0..n).fold(pos, |q, _| word_back(t, q, big)), Kind::Exclusive),
            Motion::WordEnd(big) => ((0..n).fold(pos, |q, _| word_end(t, q, big)), Kind::Inclusive),
            Motion::LineStart => (line_start(t, pos), Kind::Exclusive),
            Motion::FirstNonBlank => (first_non_blank(t, line_start(t, pos)), Kind::Exclusive),
            Motion::LineEnd => {
                let mut ls = line_start(t, pos);
                for _ in 1..n {
                    let le = line_end(t, ls);
                    if le >= t.len() {
                        break;
                    }
                    ls = le + 1;
                }
                (line_end(t, ls), Kind::Exclusive)
            }
            Motion::Top | Motion::Bottom => {
                let last = line_count(t) - 1;
                let idx = match count {
                    Some(c) => c.saturating_sub(1).min(last),
                    None if m == Motion::Top => 0,
                    None => last,
                };
                (first_non_blank(t, nth_line_start(t, idx)), Kind::Linewise)
            }
            Motion::Find(f, c) => {
                self.last_find = Some((f, c));
                return find_char(t, pos, f, c, n, false);
            }
            Motion::Repeat(rev) => {
                let (f, c) = self.last_find?;
                let f = if rev { f.reversed() } else { f };
                return find_char(t, pos, f, c, n, true);
            }
            Motion::Match => (match_pair(t, pos)?, Kind::Inclusive),
            Motion::ParaFwd => ((0..n).fold(pos, |q, _| para_fwd(t, q)), Kind::Exclusive),
            Motion::ParaBack => ((0..n).fold(pos, |q, _| para_back(t, q)), Kind::Exclusive),
        })
    }

    /// Apply an operator to the half-open byte range `s..e`.
    fn apply_chars(&mut self, cx: Cx, op: Operator, s: usize, e: usize) -> Vec<Op> {
        let t = cx.t;
        let (s, e) = (s.min(e), s.max(e));
        match op {
            Operator::Delete => {
                if s == e {
                    return vec![];
                }
                let text = sl(t, s..e).to_string();
                let new = splice(t, s..e, "");
                self.set_register(text.clone(), false);
                vec![Op::Copy(text), Op::Replace { range: s..e, text: String::new() }, select(clamp(&new, s))]
            }
            Operator::Change => {
                let mut ops = Vec::new();
                if s < e {
                    let text = sl(t, s..e).to_string();
                    self.set_register(text.clone(), false);
                    ops.push(Op::Copy(text));
                    ops.push(Op::Replace { range: s..e, text: String::new() });
                }
                self.mode = Mode::Insert;
                ops.push(select(s));
                ops
            }
            Operator::Yank => {
                if s == e {
                    return vec![];
                }
                let text = sl(t, s..e).to_string();
                self.set_register(text.clone(), false);
                vec![Op::Copy(text), select(clamp(t, s))]
            }
            Operator::Indent | Operator::Outdent => {
                let b = if e > s { prev(t, e) } else { s };
                self.shift_lines(cx, s, b, op == Operator::Outdent, 1)
            }
        }
    }

    /// Apply an operator to the whole lines containing `a` through `b`; `pos` is the caret.
    fn apply_lines(&mut self, cx: Cx, op: Operator, a: usize, b: usize, pos: usize) -> Vec<Op> {
        let t = cx.t;
        let (a, b) = (a.min(b), a.max(b));
        let ls = line_start(t, a);
        let le = line_end(t, b);
        let content = sl(t, ls..le);
        match op {
            Operator::Delete => {
                let reg = format!("{content}\n");
                let (ds, de) = if le < t.len() {
                    (ls, le + 1)
                } else if ls > 0 {
                    (ls - 1, t.len())
                } else {
                    (0, t.len())
                };
                self.set_register(reg.clone(), true);
                let mut ops = vec![Op::Copy(reg)];
                if ds < de {
                    ops.push(Op::Replace { range: ds..de, text: String::new() });
                }
                let new = splice(t, ds..de, "");
                let at = line_start(&new, ds.min(new.len()));
                ops.push(select(clamp(&new, first_non_blank(&new, at))));
                ops
            }
            Operator::Change => {
                let reg = format!("{content}\n");
                let indent = leading_blanks(content).to_string();
                self.set_register(reg.clone(), true);
                let mut ops = vec![Op::Copy(reg)];
                if content != indent {
                    ops.push(Op::Replace { range: ls..le, text: indent.clone() });
                }
                self.mode = Mode::Insert;
                ops.push(select(ls + indent.len()));
                ops
            }
            Operator::Yank => {
                let reg = format!("{content}\n");
                self.set_register(reg.clone(), true);
                let caret = if line_index(t, a) < line_index(t, pos) {
                    clamp(t, at_col(t, ls, col_of(t, pos)))
                } else {
                    pos
                };
                vec![Op::Copy(reg), select(caret)]
            }
            Operator::Indent | Operator::Outdent => self.shift_lines(cx, a, b, op == Operator::Outdent, 1),
        }
    }

    /// Indent (two spaces per level) or outdent the lines containing `a` through `b`.
    fn shift_lines(&mut self, cx: Cx, a: usize, b: usize, outdent: bool, levels: usize) -> Vec<Op> {
        let t = cx.t;
        let ls = line_start(t, a.min(b));
        let le = line_end(t, a.max(b));
        let content = sl(t, ls..le);
        let levels = levels.clamp(1, 100);
        let block: Vec<String> = content.split('\n').map(|l| shift_line(l, outdent, levels)).collect();
        let block = block.join("\n");
        self.mode = Mode::Normal;
        let mut ops = Vec::new();
        if block != content {
            ops.push(Op::Replace { range: ls..le, text: block.clone() });
        }
        let new = splice(t, ls..le, &block);
        ops.push(select(clamp(&new, first_non_blank(&new, ls))));
        ops
    }

    fn toggle(&mut self, cx: Cx, pos: usize, n: usize) -> Vec<Op> {
        let t = cx.t;
        let e = right_n(t, pos, n);
        if e == pos {
            return vec![];
        }
        let seg = sl(t, pos..e);
        let new_seg = map_case(seg, '~');
        let mut ops = Vec::new();
        if new_seg != seg {
            ops.push(Op::Replace { range: pos..e, text: new_seg.clone() });
        }
        let new = splice(t, pos..e, &new_seg);
        ops.push(select(clamp(&new, pos + new_seg.len())));
        ops
    }

    fn replace_chars(&mut self, cx: Cx, pos: usize, n: usize, c: char) -> Vec<Op> {
        let t = cx.t;
        if c == '\n' || c == '\r' {
            return vec![];
        }
        let e = right_n(t, pos, n);
        if sl(t, pos..e).chars().count() < n {
            return vec![];
        }
        let text = c.to_string().repeat(n);
        let caret = pos + (n - 1) * c.len_utf8();
        let mut ops = Vec::new();
        if sl(t, pos..e) != text {
            ops.push(Op::Replace { range: pos..e, text });
        }
        ops.push(select(caret));
        ops
    }

    /// Join the line starting at `ls` with the `joins` lines after it.
    fn join(&mut self, cx: Cx, ls: usize, joins: usize) -> Vec<Op> {
        let t = cx.t;
        let mut end = line_end(t, ls);
        let mut result = sl(t, ls..end).to_string();
        let mut caret = None;
        for _ in 0..joins {
            if end >= t.len() {
                break;
            }
            let nls = end + 1;
            let nle = line_end(t, nls);
            let next_line = sl(t, nls..nle).trim_start_matches([' ', '\t']);
            let sep = if next_line.is_empty()
                || result.is_empty()
                || result.ends_with([' ', '\t'])
                || next_line.starts_with(')')
            {
                ""
            } else {
                " "
            };
            caret = Some(ls + result.len());
            result.push_str(sep);
            result.push_str(next_line);
            end = nle;
        }
        self.mode = Mode::Normal;
        let Some(caret) = caret else { return vec![] };
        let new = splice(t, ls..end, &result);
        vec![Op::Replace { range: ls..end, text: result }, select(clamp(&new, caret))]
    }

    fn paste(&mut self, cx: Cx, pos: usize, after: bool, n: usize) -> Vec<Op> {
        let t = cx.t;
        let reg = self.register.clone();
        if reg.text.is_empty() {
            return vec![];
        }
        let n = n.min((MAX_PASTE / reg.text.len()).max(1));
        if reg.linewise && !cx.single {
            let mut body = reg.text.clone();
            if !body.ends_with('\n') {
                body.push('\n');
            }
            let body = body.repeat(n);
            let (at, ins, first) = if after {
                let le = line_end(t, pos);
                if le < t.len() {
                    (le + 1, body, le + 1)
                } else {
                    let trimmed = body.strip_suffix('\n').unwrap_or(&body);
                    (t.len(), format!("\n{trimmed}"), t.len() + 1)
                }
            } else {
                let ls = line_start(t, pos);
                (ls, body, ls)
            };
            let new = splice(t, at..at, &ins);
            let caret = clamp(&new, first_non_blank(&new, first.min(new.len())));
            vec![Op::Replace { range: at..at, text: ins }, select(caret)]
        } else {
            let mut s = reg.text.clone();
            if reg.linewise && s.ends_with('\n') {
                s.pop();
            }
            if cx.single {
                s = s.replace("\r\n", " ").replace('\n', " ");
            }
            if s.is_empty() {
                return vec![];
            }
            let body = s.repeat(n);
            let at = if after && ch(t, pos).is_some_and(|c| c != '\n') { next(t, pos) } else { pos };
            let new = splice(t, at..at, &body);
            let caret = if body.contains('\n') { at } else { prev(&new, at + body.len()) };
            vec![Op::Replace { range: at..at, text: body }, select(clamp(&new, caret))]
        }
    }

    // ---------------------------------------------------------------- Visual mode

    fn visual_select(&mut self, t: &str) -> Op {
        let (va, vc) = (self.vanchor, self.vcursor);
        let (lo, hi) = (va.min(vc), va.max(vc));
        let (s, e) = if self.mode == Mode::VisualLine {
            let le = line_end(t, hi);
            (line_start(t, lo), if le < t.len() { le + 1 } else { le })
        } else {
            (lo, next(t, hi))
        };
        let (anchor, focus) = if vc >= va { (s, e) } else { (e, s) };
        self.last_sel = Some((anchor, focus));
        Op::Select { anchor, focus }
    }

    fn leave_visual(&mut self, t: &str) -> Vec<Op> {
        self.clear_pending();
        self.mode = Mode::Normal;
        vec![select(clamp(t, self.vcursor))]
    }

    fn visual(&mut self, cx: Cx, key: VKey) -> Vec<Op> {
        let t = cx.t;
        if let Some(prefix) = self.prefix.take() {
            return self.visual_prefix(cx, prefix, key);
        }
        if is_escape(&key) {
            return self.leave_visual(t);
        }
        if self.take_digit(&key) {
            return vec![];
        }
        let line = self.mode == Mode::VisualLine;
        let n = self.count().unwrap_or(1);
        let (lo, hi) = (self.vanchor.min(self.vcursor), self.vanchor.max(self.vcursor));
        let (s, e) = if line { (line_start(t, lo), line_end(t, hi)) } else { (lo, next(t, hi)) };
        let ops = match key {
            VKey::Char('v') if !line => return self.leave_visual(t),
            VKey::Char('V') if line => return self.leave_visual(t),
            VKey::Char('v') => {
                self.mode = Mode::Visual;
                vec![]
            }
            VKey::Char('V') => {
                self.mode = Mode::VisualLine;
                vec![]
            }
            VKey::Char('o' | 'O') => {
                std::mem::swap(&mut self.vanchor, &mut self.vcursor);
                self.want_col = None;
                vec![]
            }
            VKey::Char(c @ ('d' | 'x' | 'X' | 'D' | 'y' | 'Y' | 'c' | 's' | 'C' | 'S' | 'R')) => {
                let op = match c {
                    'd' | 'x' | 'X' | 'D' => Operator::Delete,
                    'y' | 'Y' => Operator::Yank,
                    _ => Operator::Change,
                };
                let linewise = line || c.is_ascii_uppercase();
                self.mode = Mode::Normal;
                if linewise {
                    self.apply_lines(cx, op, lo, hi, lo)
                } else {
                    self.apply_chars(cx, op, lo, next(t, hi))
                }
            }
            VKey::Char(c @ ('>' | '<')) => self.shift_lines(cx, lo, hi, c == '<', n),
            VKey::Char(c @ ('~' | 'u' | 'U')) => {
                self.mode = Mode::Normal;
                let seg = sl(t, s..e);
                let new_seg = map_case(seg, c);
                let mut ops = Vec::new();
                if new_seg != seg {
                    ops.push(Op::Replace { range: s..e, text: new_seg.clone() });
                }
                let new = splice(t, s..e, &new_seg);
                ops.push(select(clamp(&new, s)));
                ops
            }
            VKey::Char('J') => {
                let joins = (line_index(t, hi) - line_index(t, lo)).max(1);
                let ops = self.join(cx, line_start(t, lo), joins);
                self.mode = Mode::Normal;
                ops
            }
            VKey::Char('r') => {
                self.set_prefix(Prefix::Replace, &key);
                return vec![];
            }
            VKey::Char(c @ ('p' | 'P')) => self.visual_paste(cx, s, e, line, c == 'p'),
            VKey::Char(c @ ('i' | 'a')) => {
                self.set_prefix(Prefix::Object { inner: c == 'i' }, &key);
                return vec![];
            }
            VKey::Enter if cx.single => vec![],
            _ => match parse_motion(&key) {
                Parsed::Motion(m) => return self.visual_motion(cx, m),
                Parsed::Prefix(p) => {
                    self.set_prefix(p, &key);
                    return vec![];
                }
                Parsed::Other => vec![],
            },
        };
        self.clear_pending();
        ops
    }

    fn visual_motion(&mut self, cx: Cx, m: Motion) -> Vec<Op> {
        let count = self.count();
        self.clear_pending();
        let res = self.eval_motion(cx, self.vcursor, m, count, None);
        if !matches!(m, Motion::Down | Motion::Up) {
            self.want_col = if m == Motion::LineEnd { Some(usize::MAX) } else { None };
        }
        if let Some((target, _)) = res {
            self.vcursor = clamp(cx.t, target);
        }
        vec![]
    }

    fn visual_prefix(&mut self, cx: Cx, prefix: Prefix, key: VKey) -> Vec<Op> {
        let t = cx.t;
        if is_escape(&key) {
            self.clear_pending();
            return vec![];
        }
        match prefix {
            Prefix::G => match key {
                VKey::Char('g') => self.visual_motion(cx, Motion::Top),
                _ => {
                    self.clear_pending();
                    vec![]
                }
            },
            Prefix::Find(f) => match key_char(&key) {
                Some(c) => self.visual_motion(cx, Motion::Find(f, c)),
                None => {
                    self.clear_pending();
                    vec![]
                }
            },
            Prefix::Replace => {
                self.clear_pending();
                let Some(c) = key_char(&key).filter(|c| *c != '\n' && *c != '\r') else { return vec![] };
                let (lo, hi) = (self.vanchor.min(self.vcursor), self.vanchor.max(self.vcursor));
                let (s, e) = if self.mode == Mode::VisualLine {
                    (line_start(t, lo), line_end(t, hi))
                } else {
                    (lo, next(t, hi))
                };
                self.mode = Mode::Normal;
                let seg = sl(t, s..e);
                let new_seg: String = seg.chars().map(|x| if x == '\n' { x } else { c }).collect();
                let mut ops = Vec::new();
                if new_seg != seg {
                    ops.push(Op::Replace { range: s..e, text: new_seg.clone() });
                }
                let new = splice(t, s..e, &new_seg);
                ops.push(select(clamp(&new, s)));
                ops
            }
            Prefix::Object { inner } => {
                let count = self.count().unwrap_or(1);
                self.clear_pending();
                if let Some(c) = key_char(&key)
                    && let Some((s, e, _)) = text_object(t, self.vcursor, c, inner, count)
                    && e > s
                {
                    self.mode = Mode::Visual;
                    self.vanchor = s;
                    self.vcursor = prev(t, e);
                }
                vec![]
            }
        }
    }

    /// Replace the selection `s..e` with the register; `p` also puts the replaced text in the
    /// register, `P` keeps it.
    fn visual_paste(&mut self, cx: Cx, s: usize, e: usize, line: bool, swap: bool) -> Vec<Op> {
        let t = cx.t;
        self.mode = Mode::Normal;
        let reg = self.register.clone();
        if reg.text.is_empty() {
            return vec![];
        }
        let mut ins = reg.text.clone();
        if reg.linewise && ins.ends_with('\n') {
            ins.pop();
        }
        if cx.single {
            ins = ins.replace("\r\n", " ").replace('\n', " ");
        }
        let old = sl(t, s..e).to_string();
        let mut ops = Vec::new();
        if swap && !old.is_empty() {
            let text = if line { format!("{old}\n") } else { old.clone() };
            self.set_register(text.clone(), line);
            ops.push(Op::Copy(text));
        }
        if old != ins {
            ops.push(Op::Replace { range: s..e, text: ins.clone() });
        }
        let new = splice(t, s..e, &ins);
        let caret = if ins.is_empty() || ins.contains('\n') { s } else { prev(&new, s + ins.len()) };
        ops.push(select(clamp(&new, caret)));
        ops
    }
}

// -------------------------------------------------------------------- text helpers

fn sl(t: &str, r: Range<usize>) -> &str {
    t.get(r).unwrap_or("")
}

fn splice(t: &str, r: Range<usize>, ins: &str) -> String {
    let mut s = String::with_capacity(t.len() + ins.len());
    s.push_str(sl(t, 0..r.start));
    s.push_str(ins);
    s.push_str(t.get(r.end..).unwrap_or(""));
    s
}

fn floor_boundary(t: &str, p: usize) -> usize {
    let mut p = p.min(t.len());
    while !t.is_char_boundary(p) {
        p -= 1;
    }
    p
}

fn ch(t: &str, p: usize) -> Option<char> {
    t.get(p..).and_then(|s| s.chars().next())
}

fn next(t: &str, p: usize) -> usize {
    match ch(t, p) {
        Some(c) => p + c.len_utf8(),
        None => t.len(),
    }
}

fn prev(t: &str, p: usize) -> usize {
    t.get(..p).and_then(|s| s.chars().next_back()).map_or(0, |c| p - c.len_utf8())
}

fn line_start(t: &str, p: usize) -> usize {
    t.get(..p).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1)
}

fn line_end(t: &str, p: usize) -> usize {
    t.get(p..).and_then(|s| s.find('\n')).map_or(t.len(), |i| p + i)
}

fn line_index(t: &str, p: usize) -> usize {
    t.as_bytes()[..p.min(t.len())].iter().filter(|&&b| b == b'\n').count()
}

fn line_count(t: &str) -> usize {
    line_index(t, t.len()) + 1
}

fn nth_line_start(t: &str, n: usize) -> usize {
    if n == 0 { 0 } else { t.match_indices('\n').nth(n - 1).map_or(t.len(), |(i, _)| i + 1) }
}

/// The start of the line `k` lines below `p`'s (clamped to the last line).
fn down_lines(t: &str, p: usize, k: usize) -> usize {
    let idx = line_index(t, p).saturating_add(k).min(line_count(t) - 1);
    nth_line_start(t, idx)
}

fn col_of(t: &str, p: usize) -> usize {
    sl(t, line_start(t, p)..p).chars().count()
}

/// The position `col` chars into the line starting at `ls` (or its end).
fn at_col(t: &str, ls: usize, col: usize) -> usize {
    let le = line_end(t, ls);
    let mut p = ls;
    let mut i = 0;
    while p < le && i < col {
        p = next(t, p);
        i += 1;
    }
    p
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn leading_blanks(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn first_non_blank(t: &str, ls: usize) -> usize {
    ls + leading_blanks(sl(t, ls..line_end(t, ls))).len()
}

/// The Normal-mode caret for `p`: on a char boundary, never on a non-empty line's `\n`/end.
fn clamp(t: &str, p: usize) -> usize {
    let p = floor_boundary(t, p);
    let ls = line_start(t, p);
    let le = line_end(t, p);
    if p >= le && le > ls { prev(t, le) } else { p }
}

fn left_n(t: &str, p: usize, n: usize) -> usize {
    let ls = line_start(t, p);
    let mut q = p;
    for _ in 0..n {
        if q <= ls {
            break;
        }
        q = prev(t, q);
    }
    q
}

fn right_n(t: &str, p: usize, n: usize) -> usize {
    let le = line_end(t, p);
    let mut q = p;
    for _ in 0..n {
        if q >= le {
            break;
        }
        q = next(t, q);
    }
    q
}

fn shift_line(line: &str, outdent: bool, levels: usize) -> String {
    if !outdent {
        return if line.is_empty() { String::new() } else { format!("{}{line}", "  ".repeat(levels)) };
    }
    let mut l = line;
    for _ in 0..levels {
        l = if let Some(r) = l.strip_prefix("  ") {
            r
        } else if let Some(r) = l.strip_prefix(' ') {
            r
        } else if let Some(r) = l.strip_prefix('\t') {
            r
        } else {
            l
        };
    }
    l.to_string()
}

/// `~` toggles, `u` lowercases, `U` uppercases.
fn map_case(s: &str, how: char) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match how {
            'u' => out.extend(c.to_lowercase()),
            'U' => out.extend(c.to_uppercase()),
            _ if c.is_lowercase() => out.extend(c.to_uppercase()),
            _ if c.is_uppercase() => out.extend(c.to_lowercase()),
            _ => out.push(c),
        }
    }
    out
}

/// Vim char classes: 0 whitespace, 1 punctuation (or any non-blank for WORDs), 2 keyword.
fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big {
        1
    } else if c.is_alphanumeric() || c == '_' {
        2
    } else {
        1
    }
}

fn class_at(t: &str, p: usize, big: bool) -> Option<u8> {
    ch(t, p).map(|c| class(c, big))
}

fn at_word_end(t: &str, p: usize, big: bool) -> bool {
    match class_at(t, p, big) {
        None | Some(0) => false,
        Some(k) => class_at(t, next(t, p), big) != Some(k),
    }
}

/// `w`: start of the next word (an empty line counts as a word); the text's end if none.
fn word_fwd(t: &str, p: usize, big: bool) -> usize {
    let Some(k) = class_at(t, p, big) else { return t.len() };
    let mut q = p;
    if k != 0 {
        while class_at(t, q, big) == Some(k) {
            q = next(t, q);
        }
    }
    while let Some(c) = ch(t, q) {
        if c == '\n' {
            q = next(t, q);
            if ch(t, q) == Some('\n') {
                break;
            }
        } else if c.is_whitespace() {
            q = next(t, q);
        } else {
            break;
        }
    }
    q
}

/// `e`: end of the current/next word; stays put if there is none.
fn word_end(t: &str, p: usize, big: bool) -> usize {
    let mut q = next(t, p);
    while ch(t, q).is_some_and(char::is_whitespace) {
        q = next(t, q);
    }
    let Some(k) = class_at(t, q, big) else { return p };
    while class_at(t, next(t, q), big) == Some(k) {
        q = next(t, q);
    }
    q
}

/// `b`: start of the current/previous word (an empty line counts as a word).
fn word_back(t: &str, p: usize, big: bool) -> usize {
    if p == 0 {
        return 0;
    }
    let mut q = prev(t, p);
    loop {
        let Some(c) = ch(t, q) else { return q };
        if !c.is_whitespace() {
            break;
        }
        if c == '\n' && (q == 0 || ch(t, prev(t, q)) == Some('\n')) {
            return q;
        }
        if q == 0 {
            return 0;
        }
        q = prev(t, q);
    }
    let k = class_at(t, q, big);
    while q > 0 && class_at(t, prev(t, q), big) == k {
        q = prev(t, q);
    }
    q
}

fn line_is_empty(t: &str, ls: usize) -> bool {
    line_end(t, ls) == ls
}

/// `}`: the next empty line after the current paragraph, or the end of the text.
fn para_fwd(t: &str, p: usize) -> usize {
    let mut cur = line_start(t, p);
    let mut seen = !line_is_empty(t, cur);
    loop {
        let le = line_end(t, cur);
        if le >= t.len() {
            return t.len();
        }
        cur = le + 1;
        if line_is_empty(t, cur) {
            if seen {
                return cur;
            }
        } else {
            seen = true;
        }
    }
}

/// `{`: the previous empty line before the current paragraph, or the start of the text.
fn para_back(t: &str, p: usize) -> usize {
    let mut cur = line_start(t, p);
    let mut seen = !line_is_empty(t, cur);
    loop {
        if cur == 0 {
            return 0;
        }
        cur = line_start(t, cur - 1);
        if line_is_empty(t, cur) {
            if seen {
                return cur;
            }
        } else {
            seen = true;
        }
    }
}

fn find_char(t: &str, pos: usize, f: FindKind, c: char, n: usize, repeat: bool) -> Option<(usize, Kind)> {
    let ls = line_start(t, pos);
    let le = line_end(t, pos);
    if f.forward() {
        let mut start = next(t, pos);
        if repeat && f.till() {
            start = next(t, start);
        }
        if start > le {
            return None;
        }
        let found = sl(t, start..le).match_indices(c).nth(n - 1).map(|(i, _)| start + i)?;
        Some((if f.till() { prev(t, found) } else { found }, Kind::Inclusive))
    } else {
        let mut end = pos;
        if repeat && f.till() && end > ls {
            end = prev(t, end);
        }
        let found = sl(t, ls..end).rmatch_indices(c).nth(n - 1).map(|(i, _)| ls + i)?;
        Some((if f.till() { next(t, found) } else { found }, Kind::Exclusive))
    }
}

fn bracket_pair(b: u8) -> Option<(u8, u8, bool)> {
    Some(match b {
        b'(' => (b'(', b')', true),
        b'[' => (b'[', b']', true),
        b'{' => (b'{', b'}', true),
        b')' => (b'(', b')', false),
        b']' => (b'[', b']', false),
        b'}' => (b'{', b'}', false),
        _ => return None,
    })
}

/// The close bracket matching the open one at `o`. Brackets are ASCII, so byte scanning only
/// ever lands on char boundaries.
fn match_fwd(t: &str, o: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &b) in t.as_bytes().iter().enumerate().skip(o) {
        if b == open {
            depth += 1;
        } else if b == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// The open bracket matching the close one at `c`.
fn match_back(t: &str, c: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..=c.min(t.len().checked_sub(1)?)).rev() {
        let b = t.as_bytes()[i];
        if b == close {
            depth += 1;
        } else if b == open {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// The nearest unmatched `open` strictly before `end`.
fn open_before(t: &str, end: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..end.min(t.len())).rev() {
        let b = t.as_bytes()[i];
        if b == close {
            depth += 1;
        } else if b == open {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// `%`: from the first bracket at or after the caret on its line, to its match.
fn match_pair(t: &str, pos: usize) -> Option<usize> {
    let le = line_end(t, pos);
    let bytes = t.as_bytes();
    (pos..le).find_map(|i| {
        let (open, close, is_open) = bracket_pair(bytes[i])?;
        if is_open { match_fwd(t, i, open, close) } else { match_back(t, i, open, close) }
    })
}

/// A text object around `pos`: `(start, end, linewise)`, half-open.
fn text_object(t: &str, pos: usize, c: char, inner: bool, count: usize) -> Option<(usize, usize, bool)> {
    let flat = |r: Option<(usize, usize)>| r.map(|(s, e)| (s, e, false));
    match c {
        'w' => flat(word_object(t, pos, false, inner)),
        'W' => flat(word_object(t, pos, true, inner)),
        '"' | '\'' | '`' => flat(quote_object(t, pos, c as u8, inner)),
        '(' | ')' | 'b' => bracket_object(t, pos, b'(', b')', inner, count),
        '[' | ']' => bracket_object(t, pos, b'[', b']', inner, count),
        '{' | '}' | 'B' => bracket_object(t, pos, b'{', b'}', inner, count),
        '<' | '>' => bracket_object(t, pos, b'<', b'>', inner, count),
        _ => None,
    }
}

fn word_object(t: &str, pos: usize, big: bool, inner: bool) -> Option<(usize, usize)> {
    let c = ch(t, pos)?;
    if c == '\n' {
        return None;
    }
    let ls = line_start(t, pos);
    let le = line_end(t, pos);
    let k = class(c, big);
    let mut s = pos;
    while s > ls && class_at(t, prev(t, s), big) == Some(k) {
        s = prev(t, s);
    }
    let run_end = |from: usize, k: u8| {
        let mut e = from;
        while e < le && class_at(t, e, big) == Some(k) {
            e = next(t, e);
        }
        e
    };
    let e = run_end(pos, k);
    if inner {
        return Some((s, e));
    }
    if k == 0 {
        let e2 = match class_at(t, e, big) {
            Some(k2) if e < le => run_end(e, k2),
            _ => e,
        };
        return Some((s, e2));
    }
    let e2 = run_end(e, 0);
    if e2 > e {
        return Some((s, e2));
    }
    let mut s2 = s;
    while s2 > ls && class_at(t, prev(t, s2), big) == Some(0) {
        s2 = prev(t, s2);
    }
    Some((s2, e))
}

/// `i"`/`a"`: quotes pair up left to right on the caret's line (backslash escapes skipped); the
/// pair containing the caret, else the first pair after it, else the nearest quotes around it.
fn quote_object(t: &str, pos: usize, q: u8, inner: bool) -> Option<(usize, usize)> {
    let ls = line_start(t, pos);
    let le = line_end(t, pos);
    let bytes = t.as_bytes();
    let mut quotes = Vec::new();
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().take(le).skip(ls) {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == q {
            quotes.push(i);
        }
    }
    let pairs = || quotes.as_chunks::<2>().0.iter().map(|&[a, b]| (a, b));
    // Fallback (an apostrophe threw the pairing off): the nearest quotes around the caret.
    let around = || {
        let a = *quotes.iter().rev().find(|&&q| q <= pos)?;
        let b = *quotes.iter().find(|&&q| q > a && q >= pos)?;
        Some((a, b))
    };
    let (a, b) = pairs()
        .find(|&(a, b)| a <= pos && pos <= b)
        .or_else(|| pairs().find(|&(a, _)| a > pos))
        .or_else(around)?;
    if inner {
        return Some((a + 1, b));
    }
    let mut e = b + 1;
    while e < le && is_blank(bytes[e] as char) {
        e += 1;
    }
    let mut s = a;
    if e == b + 1 {
        while s > ls && is_blank(bytes[s - 1] as char) {
            s -= 1;
        }
    }
    Some((s, e))
}

fn bracket_object(t: &str, pos: usize, open: u8, close: u8, inner: bool, count: usize) -> Option<(usize, usize, bool)> {
    let b = *t.as_bytes().get(pos).unwrap_or(&0);
    let mut o = if b == open {
        pos
    } else if b == close {
        match_back(t, pos, open, close)?
    } else if let Some(o) = open_before(t, pos, open, close) {
        o
    } else {
        // Not inside a pair: the first one opening after the caret on its line.
        pos + sl(t, pos..line_end(t, pos)).bytes().position(|b| b == open)?
    };
    for _ in 1..count.min(1000) {
        o = open_before(t, o, open, close)?;
    }
    let c = match_fwd(t, o, open, close)?;
    if !inner {
        return Some((o, c + 1, false));
    }
    let mut s = o + 1;
    let mut e = c;
    let lsc = line_start(t, c);
    let starts_nl = t.as_bytes().get(s) == Some(&b'\n');
    let close_alone = lsc > o && sl(t, lsc..c).bytes().all(|b| b == b' ' || b == b'\t');
    if starts_nl && close_alone && s < lsc {
        s += 1;
        e = lsc;
        return Some((s, e, s < e));
    }
    Some((s, e.max(s), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal editor model: applies ops, types Pass keys, keeps an undo stack.
    struct Ed {
        text: String,
        anchor: usize,
        focus: usize,
        single: bool,
        undo: Vec<(String, usize, usize)>,
        redo: Vec<(String, usize, usize)>,
        clip: Option<String>,
        submits: usize,
        vim: Vim,
    }

    impl Ed {
        fn new(marked: &str, single: bool) -> Ed {
            let caret = marked.find('|').expect("caret marker");
            let text = marked.replacen('|', "", 1);
            let mut vim = Vim::new();
            vim.mode = Mode::Normal;
            Ed { text, anchor: caret, focus: caret, single, undo: vec![], redo: vec![], clip: None, submits: 0, vim }
        }

        fn snap(&self) -> (String, usize, usize) {
            (self.text.clone(), self.anchor, self.focus)
        }

        fn edit(&mut self, r: Range<usize>, s: &str) {
            self.undo.push(self.snap());
            self.redo.clear();
            self.text.replace_range(r.clone(), s);
            self.anchor = r.start + s.len();
            self.focus = self.anchor;
        }

        fn apply(&mut self, op: &Op) {
            match op {
                Op::Select { anchor, focus } => {
                    assert!(self.text.is_char_boundary(*anchor) && self.text.is_char_boundary(*focus));
                    self.anchor = *anchor;
                    self.focus = *focus;
                }
                Op::Replace { range, text } => self.edit(range.clone(), text),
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
                Op::Copy(s) => self.clip = Some(s.clone()),
                Op::Submit => self.submits += 1,
            }
        }

        fn press(&mut self, key: VKey) -> Outcome {
            let buf = Buffer { text: &self.text, anchor: self.anchor, focus: self.focus, single_line: self.single };
            let out = self.vim.key(buf, key.clone());
            match &out {
                Outcome::Pass => {
                    let (s, e) = (self.anchor.min(self.focus), self.anchor.max(self.focus));
                    match key {
                        VKey::Char(c) => self.edit(s..e, &c.to_string()),
                        VKey::Enter => self.edit(s..e, "\n"),
                        VKey::Tab => self.edit(s..e, "\t"),
                        VKey::Backspace if s < e => self.edit(s..e, ""),
                        VKey::Backspace if s > 0 => {
                            let p = prev(&self.text, s);
                            self.edit(p..s, "");
                        }
                        _ => {}
                    }
                }
                Outcome::Handled(ops) => ops.iter().for_each(|op| self.apply(op)),
            }
            out
        }

        fn keys(&mut self, keys: &str) -> &mut Ed {
            for k in parse_keys(keys) {
                self.press(k);
            }
            self
        }

        /// The text with `|` at the caret (focus).
        fn shown(&self) -> String {
            let mut s = self.text.clone();
            s.insert(self.focus, '|');
            s
        }
    }

    fn parse_keys(s: &str) -> Vec<VKey> {
        let mut out = Vec::new();
        let mut rest = s;
        while let Some(c) = rest.chars().next() {
            if c == '<'
                && let Some(end) = rest.find('>')
                && end > 1
            {
                let name = &rest[1..end];
                let key = match name {
                    "Esc" => Some(VKey::Esc),
                    "CR" => Some(VKey::Enter),
                    "BS" => Some(VKey::Backspace),
                    "Tab" => Some(VKey::Tab),
                    "Left" => Some(VKey::Left),
                    "Right" => Some(VKey::Right),
                    "Up" => Some(VKey::Up),
                    "Down" => Some(VKey::Down),
                    "Home" => Some(VKey::Home),
                    "End" => Some(VKey::End),
                    "lt" => Some(VKey::Char('<')),
                    n if n.starts_with("C-") => n[2..].chars().next().map(VKey::Ctrl),
                    _ => None,
                };
                if let Some(k) = key {
                    out.push(k);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
            out.push(VKey::Char(c));
            rest = &rest[c.len_utf8()..];
        }
        out
    }

    /// Run `keys` from Normal mode on `before` (`|` marks the caret); check text+caret and mode.
    #[track_caller]
    fn check_mode(before: &str, keys: &str, after: &str, mode: Mode) {
        let mut ed = Ed::new(before, false);
        ed.keys(keys);
        assert_eq!(ed.shown(), after, "{before:?} + {keys:?}");
        assert_eq!(ed.vim.mode, mode, "{before:?} + {keys:?}");
    }

    #[track_caller]
    fn check(before: &str, keys: &str, after: &str) {
        check_mode(before, keys, after, Mode::Normal);
    }

    #[test]
    fn insert_mode_passes_and_escape_moves_left() {
        let mut v = Vim::new();
        assert_eq!(v.mode, Mode::Insert);
        let buf = Buffer { text: "abc", anchor: 2, focus: 2, single_line: false };
        assert_eq!(v.key(buf, VKey::Char('x')), Outcome::Pass);
        assert_eq!(v.key(buf, VKey::Enter), Outcome::Pass);
        assert_eq!(v.key(buf, VKey::Ctrl('a')), Outcome::Pass);
        assert_eq!(v.key(buf, VKey::Esc), Outcome::Handled(vec![select(1)]));
        assert_eq!(v.mode, Mode::Normal);
        // At line start: stays.
        let mut v = Vim::new();
        let buf = Buffer { text: "ab\ncd", anchor: 3, focus: 3, single_line: false };
        assert_eq!(v.key(buf, VKey::Ctrl('[')), Outcome::Handled(vec![select(3)]));
        // Multibyte.
        let mut v = Vim::new();
        let buf = Buffer { text: "é𝄞", anchor: 6, focus: 6, single_line: false };
        assert_eq!(v.key(buf, VKey::Esc), Outcome::Handled(vec![select(2)]));
    }

    #[test]
    fn insert_commands() {
        check_mode("ab|c", "i", "ab|c", Mode::Insert);
        check_mode("ab|c", "a", "abc|", Mode::Insert);
        check_mode("  ab|c", "I", "  |abc", Mode::Insert);
        check_mode("|abc\nd", "A", "abc|\nd", Mode::Insert);
        check_mode("  a|b\nc", "o", "  ab\n  |\nc", Mode::Insert);
        check_mode("x\n  a|b", "O", "x\n  |\n  ab", Mode::Insert);
        check("ab|c", "iXY<Esc>", "abX|Yc");
        check("ab|c", "aXY<Esc>", "abcX|Y");
        check_mode("|", "a", "|", Mode::Insert);
    }

    #[test]
    fn single_line_o_and_enter() {
        let mut ed = Ed::new("ab|c", true);
        ed.keys("o");
        assert_eq!(ed.shown(), "abc|");
        assert_eq!(ed.vim.mode, Mode::Insert);
        let mut ed = Ed::new("  ab|c", true);
        ed.keys("O");
        assert_eq!(ed.shown(), "  |abc");
        let mut ed = Ed::new("ab|c", true);
        ed.keys("<CR>jk");
        assert_eq!(ed.submits, 1);
        assert_eq!(ed.shown(), "ab|c");
        let mut ed = Ed::new("a|b\ncd", false);
        ed.keys("<CR>");
        assert_eq!(ed.submits, 0);
        assert_eq!(ed.shown(), "ab\n|cd");
    }

    #[test]
    fn horizontal_motions() {
        check("ab|c", "l", "ab|c");
        check("a|bc", "l", "ab|c");
        check("|abc", "h", "|abc");
        check("abc|d", "3h", "|abcd");
        check("|abcd", "2l", "ab|cd");
        check("  ab|c", "0", "|  abc");
        check("  ab|c", "^", "  |abc");
        check("|abc\nde", "$", "ab|c\nde");
        check("|abc\nde", "<End>", "ab|c\nde");
        check("ab|c", "<Home>", "|abc");
        check("é|𝄞x", "l", "é𝄞|x");
        check("é𝄞|x", "h", "é|𝄞x");
    }

    #[test]
    fn word_motions() {
        check("|foo bar", "w", "foo |bar");
        check("|foo.bar baz", "w", "foo|.bar baz");
        check("|foo.bar baz", "W", "foo.bar |baz");
        check("|foo bar baz", "2w", "foo bar |baz");
        check("|a\n\nb", "w", "a\n|\nb");
        check("a\n\n|b", "b", "a\n|\nb");
        check("foo ba|r", "b", "foo |bar");
        check("foo.ba|r", "B", "|foo.bar");
        check("|foo bar", "e", "fo|o bar");
        check("fo|o bar", "e", "foo ba|r");
        check("|a.b c", "E", "a.|b c");
        check("|héllo wörld", "w", "héllo |wörld");
        check("|héllo wörld", "e", "héll|o wörld");
        check("foo|", "w", "fo|o");
        check("|x 𝄞𝄞 y", "w", "x |𝄞𝄞 y");
    }

    #[test]
    fn vertical_motions_keep_column() {
        check("abc|d\nx\nabcdef", "j", "abcd\n|x\nabcdef");
        check("abc|d\nx\nabcdef", "jj", "abcd\nx\nabc|def");
        check("abcd\nx\nabc|def", "kk", "abc|d\nx\nabcdef");
        check("a|b\ncd", "k", "a|b\ncd");
        check("a|bcd\nxy\nlonger", "$jj", "abcd\nxy\nlonge|r");
        check("|a\nb\nc\nd", "G", "a\nb\nc\n|d");
        check("a\nb\nc\n|  d", "gg", "|a\nb\nc\n  d");
        check("|a\nb\n  c\nd", "3G", "a\nb\n  |c\nd");
        check("|a\nb\nc", "<Down><Down>", "a\nb\n|c");
        check("a\n  b|b", "-", "|a\n  bb");
        check("|a\n  bb", "+", "a\n  |bb");
    }

    #[test]
    fn find_and_repeat() {
        check("|a,b,c,d", "f,", "a|,b,c,d");
        check("|a,b,c,d", "2f,", "a,b|,c,d");
        check("|a,b,c,d", "f,;", "a,b|,c,d");
        check("|a,b,c,d", "f,;,", "a|,b,c,d");
        check("|a,b,c,d", "t,", "|a,b,c,d");
        check("|a,b,c,d", "t,;", "a,|b,c,d");
        check("a,b,c,|d", "F,", "a,b,c|,d");
        check("a,b,c,|d", "T,", "a,b,c,|d");
        check("a,b,c,|d", "T,;", "a,b,|c,d");
        check("|abc", "fz", "|abc");
        check("|a\tb", "f<Tab>", "a|\tb");
    }

    #[test]
    fn percent_and_paragraphs() {
        check("|{\"a\": [1, 2]}", "%", "{\"a\": [1, 2]|}");
        check("{\"a\": [1, 2]|}", "%", "|{\"a\": [1, 2]}");
        check("{\"a\": |[1, 2]}", "%", "{\"a\": [1, 2|]}");
        check("x |= (a)", "%", "x = (a|)");
        check("{\n  |\"a\": 1\n}", "%", "{\n  |\"a\": 1\n}"); // no bracket after the caret on its line
        check("|a\nb\n\nc\n\nd", "}", "a\nb\n|\nc\n\nd");
        check("|a\nb\n\nc\n\nd", "2}", "a\nb\n\nc\n|\nd");
        check("a\nb\n\nc\n\n|d", "{", "a\nb\n\nc\n|\nd");
    }

    #[test]
    fn x_and_friends() {
        check("a|bc", "x", "a|c");
        check("ab|c", "x", "a|b");
        check("a|bcdef", "3x", "a|ef");
        check("a|bc", "5x", "|a");
        check("abc|d", "2X", "a|d");
        check("|é𝄞x", "x", "|𝄞x");
        check("|", "x", "|");
        check("a|bc\nd", "D", "|a\nd");
        check_mode("a|bc", "s", "a|c", Mode::Insert);
        check_mode("a|bc\nd", "C", "a|\nd", Mode::Insert);
        check("a|b", "rX", "a|X");
        check("a|bcd", "3rX", "aXX|X");
        check("a|bc", "5rX", "a|bc");
        check("a|b", "r𝄞", "a|𝄞");
        check("a|bC", "~~", "aB|c");
        check("|ßa", "~", "SS|a");
    }

    #[test]
    fn join_lines() {
        check("a|b\n  cd\ne", "J", "ab| cd\ne");
        check("a|b\ncd\ne", "3J", "ab cd| e");
        check("ab|\n\ncd", "J", "a|b\ncd");
        check("|ab", "J", "|ab");
        check("|f(\n)", "J", "f(|)");
    }

    #[test]
    fn delete_motions() {
        check("|foo bar baz", "dw", "|bar baz");
        check("|foo bar baz", "d2w", "|baz");
        check("|foo bar baz", "2dw", "|baz");
        check("foo |bar\nbaz", "dw", "foo| \nbaz");
        check("|foo bar", "de", "| bar");
        check("foo b|ar", "db", "foo |ar");
        check("a|bc", "d$", "|a");
        check("ab|c", "d0", "|c");
        check("|a(b)c", "df)", "|c");
        check("|a(b)c", "dt)", "|)c");
        check("x |(a (b) c) y", "d%", "x | y");
        check("|a\nb\nc", "dj", "|c");
        check("a\nb\n|c", "dk", "|a");
        check("a\n|b\nc", "dG", "|a");
        check("a\n|b\nc", "dgg", "|c");
        check("ab|c", "d<Esc>x", "a|b");
    }

    #[test]
    fn linewise_delete_yank_put() {
        check("a\n|b\nc", "dd", "a\n|c");
        check("a\nb\n|c", "dd", "a\n|b");
        check("|only", "dd", "|");
        check("|a\nb\nc", "2dd", "|c");
        check("a\n  |b\nc", "ddP", "a\n  |b\nc");
        check("a\nb\n|c", "ddp", "a\nb\n|c");
        check("|a\nb", "yyp", "a\n|a\nb");
        check("a\n|b", "yyp", "a\nb\n|b");
        check("a\n|b", "yyP", "a\n|b\nb");
        check("|a\nb", "yj", "|a\nb");
        check("a\n|b", "yk", "|a\nb");
        check("|a\nb", "Yjp", "a\nb\n|a");
        check("|a\nb", "yy3p", "a\n|a\na\na\nb");
    }

    #[test]
    fn change_and_yank_motions() {
        check_mode("|foo bar", "cw", "| bar", Mode::Insert);
        check("|foo bar", "cwX<Esc>", "|X bar");
        check("|f bar", "cwX<Esc>", "|X bar");
        check("|foo bar baz", "c2wX<Esc>", "|X baz");
        check("  a|b\nc", "ccX<Esc>", "  |X\nc");
        check("  a|b\nc", "SX<Esc>", "  |X\nc");
        check("|foo bar", "ywP", "foo| foo bar");
        check("foo |bar", "yb$p", "foo barfoo| ");
        check("|abc", "yl$p", "abc|a");
        check("a|bc", "xp", "ac|b");
        check("a|bc", "xP", "a|bc");
        check("|ab", "y$P", "a|bab");
    }

    #[test]
    fn text_objects() {
        check("foo b|ar baz", "diw", "foo | baz");
        check("foo b|ar baz", "daw", "foo |baz");
        check("foo b|ar", "daw", "fo|o");
        check("foo|  bar", "diw", "foo|bar");
        check("foo |  bar", "daw", "fo|o");
        check("foo.b|ar", "ciwX<Esc>", "foo.|X");
        check("{\"k\": \"va|l\"}", "ci\"X<Esc>", "{\"k\": \"|X\"}");
        check("|{\"k\": \"val\"}", "ci\"X<Esc>", "{\"|X\": \"val\"}");
        check("{\"k\":| \"val\"}", "ci\"X<Esc>", "{\"k\": \"|X\"}");
        check("{\"k\": \"v|al\", \"z\": 1}", "da\"", "{\"k\":|, \"z\": 1}");
        check("x = \"a\\\"|b\" y", "di\"", "x = \"|\" y");
        check("it's '|ok'", "di'", "it's '|'");
        check("f(a, |b)", "ci(X<Esc>", "f(|X)");
        check("f(a, |b)", "dib", "f(|)");
        check("f(a, |b)", "da(", "|f");
        check("f(a, (|b))", "d2i(", "f(|)");
        check("[1, |2]", "di]", "[|]");
        check("{|a}", "diB", "{|}");
        check("{\n  \"a\": 1,\n  |\"b\": 2\n}", "di{", "{\n|}");
        check("{\n  \"a\": 1,\n  |\"b\": 2\n}", "ci{X<Esc>", "{\n  |X\n}");
        check("{\n  |\"a\": 1\n  }", "di{", "{\n  |}");
        check("{\n}|", "di{", "{\n|}");
        check("|a(b)", "di(", "a(|)");
        check("|abc", "di(", "|abc");
        check("|abc", "di\"", "|abc");
        check("é \"𝄞|x\"", "di\"", "é \"|\"");
    }

    #[test]
    fn paste_charwise_and_linewise() {
        check("|ab", "p", "|ab"); // empty register
        check("|ab\ncd", "yiwjp", "ab\nca|bd");
        check("|ab\ncd", "yiwjP", "ab\na|bcd");
        check("|ab\n\ncd", "yiwjp", "ab\na|b\ncd");
        check("|a b", "yiw$3p", "a baa|a");
    }

    #[test]
    fn undo_redo() {
        check("a|bc", "xu", "a|bc");
        check("a|bc", "xu<C-r>", "a|c");
        check("a|bcd", "xxx2u", "a|cd");
        let mut ed = Ed::new("|a", false);
        let out = ed.press(VKey::Char('u'));
        assert_eq!(out, Outcome::Handled(vec![Op::Undo]));
    }

    #[test]
    fn indent_outdent() {
        check("|a\n  b\nc", ">>", "  |a\n  b\nc");
        check("|a\n  b\nc", "2>>", "  |a\n    b\nc");
        check("a\n  |b\nc", "<<", "a\n|b\nc");
        check("a\n\t|b", "<<", "a\n|b");
        check("|a\n\nb", ">j", "  |a\n\nb");
        check("|a\n\nb", ">2j", "  |a\n\n  b");
    }

    #[test]
    fn visual_char() {
        let mut ed = Ed::new("a|bcd", false);
        ed.keys("v");
        assert_eq!((ed.anchor, ed.focus), (1, 2));
        assert_eq!(ed.vim.mode, Mode::Visual);
        ed.keys("l");
        assert_eq!((ed.anchor, ed.focus), (1, 3));
        ed.keys("hh");
        assert_eq!((ed.anchor, ed.focus), (2, 0), "backwards: cursor end is focus");
        ed.keys("o");
        assert_eq!((ed.anchor, ed.focus), (0, 2));
        ed.keys("d");
        assert_eq!(ed.shown(), "|cd");
        assert_eq!(ed.vim.mode, Mode::Normal);
        assert_eq!(ed.clip.as_deref(), Some("ab"));

        check("a|bcd", "vly$p", "abcdb|c");
        check("a|bcd", "vlx", "a|d");
        check("a|bcd", "vl<Esc>", "ab|cd");
        check("a|bcd", "vlv", "ab|cd");
        check_mode("a|bcd", "vlcX<Esc>", "a|Xd", Mode::Normal);
        check("a|bcd", "vlU", "a|BCd");
        check("A|BCd", "vlu", "A|bcd");
        check("a|bcd", "vl~", "a|BCd");
        check("a|bcd", "vlrx", "a|xxd");
        check("{\"k\": \"v|al\"}", "vi\"d", "{\"k\": \"|\"}");
        check("a|bc\nde", "vjd", "|a");
        check("|ab cd", "yiwwvep", "ab a|b");
        check("|ab cd", "yiwwveP$p", "ab aba|b");
        check("|ab\ncd", "vjJ", "ab| cd");
        check("é|𝄞x", "vld", "|é");
    }

    #[test]
    fn visual_line() {
        let mut ed = Ed::new("a\n|bc\nd", false);
        ed.keys("V");
        assert_eq!((ed.anchor, ed.focus), (2, 5));
        assert_eq!(ed.vim.mode, Mode::VisualLine);
        ed.keys("k");
        assert_eq!((ed.anchor, ed.focus), (5, 0));
        ed.keys("d");
        assert_eq!(ed.shown(), "|d");
        assert_eq!(ed.clip.as_deref(), Some("a\nbc\n"));

        check("a\n|b\nc", "Vjy", "a\n|b\nc");
        check("a\n|b\nc", "VjyP", "a\n|b\nc\nb\nc");
        check("|a\n  b\nc", "Vj>", "  |a\n    b\nc");
        check("|a\n  b\nc", "Vj>Vj<", "|a\n  b\nc");
        check("|a\nb", "V2>", "    |a\nb");
        check_mode("  |a\nb", "VcX<Esc>", "  |X\nb", Mode::Normal);
        check("|a\nb", "Vv<Esc>", "|a\nb");
        check("|ab", "VvlV<Esc>", "a|b");
        check("a|b\ncd", "vVd", "|cd");
    }

    #[test]
    fn counts_and_status() {
        let mut ed = Ed::new("|a b c d e", false);
        ed.keys("2");
        assert_eq!(ed.vim.status(), "NORMAL 2");
        ed.keys("d");
        assert_eq!(ed.vim.status(), "NORMAL 2d");
        ed.keys("2");
        assert_eq!(ed.vim.status(), "NORMAL 2d2");
        ed.keys("w");
        assert_eq!(ed.vim.status(), "NORMAL");
        assert_eq!(ed.shown(), "|e");
        ed.keys("v");
        assert_eq!(ed.vim.status(), "VISUAL");
        ed.keys("V");
        assert_eq!(ed.vim.status(), "V-LINE");
        ed.keys("<Esc>i");
        assert_eq!(ed.vim.status(), "INSERT");
        let mut ed = Ed::new("|abc", false);
        ed.keys("d");
        ed.vim.reset_pending();
        assert_eq!(ed.vim.status(), "NORMAL");
        ed.keys("l");
        assert_eq!(ed.shown(), "a|bc");
        check("|a b c d", "10w", "a b c |d");
        check("|abc", "0x", "|bc");
        check("|abcdefghijkl", "10l", "abcdefghij|kl");
    }

    #[test]
    fn unknown_keys_are_swallowed_and_caret_clamped() {
        let mut v = Vim { mode: Mode::Normal, ..Vim::default() };
        let buf = Buffer { text: "abc", anchor: 1, focus: 1, single_line: false };
        assert_eq!(v.key(buf, VKey::Char('Q')), Outcome::Handled(vec![]));
        assert_eq!(v.key(buf, VKey::Tab), Outcome::Handled(vec![]));
        assert_eq!(v.key(buf, VKey::Ctrl('x')), Outcome::Handled(vec![]));
        // Caret past the end of a line gets clamped even by a swallowed key.
        let buf = Buffer { text: "abc\nd", anchor: 3, focus: 3, single_line: false };
        assert_eq!(v.key(buf, VKey::Char('Q')), Outcome::Handled(vec![select(2)]));
        // Offsets inside a char or out of range never panic.
        let buf = Buffer { text: "é𝄞", anchor: 99, focus: 3, single_line: false };
        assert_eq!(v.key(buf, VKey::Char('x')), Outcome::Handled(vec![
            Op::Copy("𝄞".into()),
            Op::Replace { range: 2..6, text: String::new() },
            select(0),
        ]));
    }

    #[test]
    fn visual_resyncs_after_external_selection_change() {
        let mut ed = Ed::new("|abcdef", false);
        ed.keys("vl");
        // The user drags with the mouse: selection now 3..5 (cursor char 4).
        ed.anchor = 3;
        ed.focus = 5;
        ed.keys("d");
        assert_eq!(ed.shown(), "abc|f");
    }
}
