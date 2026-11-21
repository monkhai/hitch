//! Keyboard routing: window keys, field keys and the palette's keys all resolve chords through
//! the core keymap, so a shortcut works the same wherever the keyboard is.

use crate::state::{App, Field};
use hitch_core::keymap::{self, Chord, Command};
use hitch_core::pane::PaneId;
use hitch_core::vim::{Buffer, Op, Outcome, VKey};
use rune::{Key, KeyEvent, Tx};

/// The keymap's view of a Rune key event.
pub fn chord(ev: &KeyEvent, base: Option<char>) -> Option<Chord> {
    let m = ev.mods;
    let key = match &ev.key {
        Key::Command(c) => keymap::Key::Char(base.filter(|b| b.is_ascii_graphic()).unwrap_or(*c)),
        Key::Text(t) if m.ctrl || m.cmd => keymap::Key::Char(t.chars().next()?),
        Key::Enter => keymap::Key::Enter,
        Key::Tab => keymap::Key::Tab,
        Key::Escape => keymap::Key::Escape,
        Key::Backspace => keymap::Key::Backspace,
        Key::Left => keymap::Key::Left,
        Key::Right => keymap::Key::Right,
        Key::Up => keymap::Key::Up,
        Key::Down => keymap::Key::Down,
        _ => return None,
    };
    // Off macOS `cmd` comes with `ctrl`; the keymap's "ctrl+" chords mean the Control key
    // only on a Mac.
    let ctrl = m.ctrl && (cfg!(target_os = "macos") || !m.cmd);
    Some(Chord::new(key, m.cmd, m.shift, m.alt, ctrl))
}

/// A move through a list: ↓ or ⌃N is the next row, ↑ or ⌃P the one before (as in Emacs and
/// macOS text fields). Control alone: ⌘ or ⌥ with it is something else.
pub fn list_step(ev: &KeyEvent) -> Option<isize> {
    let m = ev.mods;
    let ctrl_only = m.ctrl && !m.cmd && !m.alt && !m.shift;
    let letter = match &ev.key {
        Key::Up if !m.ctrl && !m.cmd && !m.alt => return Some(-1),
        Key::Down if !m.ctrl && !m.cmd && !m.alt => return Some(1),
        Key::Text(t) if ctrl_only => t.chars().next()?,
        Key::Command(c) if ctrl_only => *c,
        _ => return None,
    };
    match letter.to_ascii_lowercase() {
        'n' => Some(1),
        'p' => Some(-1),
        _ => None,
    }
}

/// The window's keys (nothing focused, or keys a focused control passed on).
pub fn window_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, Key::Escape) && s.palette.is_some() {
        s.close_palette(tx);
        return true;
    }
    if s.method_menu.is_some() && s.method_menu_key(ev, tx) {
        return true;
    }
    if is_tab(ev) && s.palette.is_none() {
        s.tab_cycle(!ev.mods.shift, tx);
        return true;
    }
    let Some(c) = chord(ev, tx.key_base()) else { return false };
    match keymap::lookup(&c) {
        Some(cmd) => {
            s.run(cmd, tx);
            true
        }
        None => false,
    }
}

/// The tab-name field: ↩ keeps (its `on_submit`), esc cancels, Tab keeps; app chords still
/// work and keep the name first.
pub fn rename_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, Key::Escape) {
        s.finish_rename(false, true, tx);
        return true;
    }
    if is_tab(ev) {
        s.finish_rename(true, true, tx);
        return true;
    }
    if (ev.mods.cmd || ev.mods.ctrl) && chord(ev, tx.key_base()).and_then(|c| keymap::lookup(&c)).is_some() {
        s.finish_rename(true, false, tx);
        return window_key(s, ev, tx);
    }
    false
}

/// A focused field's keys: app chords win over the editor (a field never swallows ⌘D); then
/// vim, when it's on; everything else edits.
pub fn field_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if (ev.mods.cmd || ev.mods.ctrl) && window_key(s, ev, tx) {
        return true;
    }
    if ev.mods.cmd {
        return false;
    }
    let pane = s.focused();
    let Some(field) = s.cur().focused_field() else { return false };
    if !s.doc.vim_off && vim_key(s, pane, field, ev, tx) {
        return true;
    }
    // Tab never leaves the pane. (The body and header cells handle their own Tab first:
    // indenting, taking a completion.)
    if is_tab(ev) && matches!(field, Field::Url | Field::Message) {
        s.tab_cycle(!ev.mods.shift, tx);
        return true;
    }
    // The body pairs in its own handler, after its vim check; the message pairs here.
    field == Field::Message && pair_key(s, pane, field, ev)
}

/// Tab or ⇧Tab, with no other modifier.
pub fn is_tab(ev: &KeyEvent) -> bool {
    ev.key == Key::Tab && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt
}

/// The vim engine's view of a key.
fn vkey(ev: &KeyEvent) -> Option<VKey> {
    let m = ev.mods;
    Some(match &ev.key {
        Key::Text(t) if m.ctrl => VKey::Ctrl(t.chars().next()?.to_ascii_lowercase()),
        Key::Command(c) if m.ctrl && !m.logo => VKey::Ctrl(c.to_ascii_lowercase()),
        Key::Text(t) => {
            let mut cs = t.chars();
            let c = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            VKey::Char(c)
        }
        Key::Escape => VKey::Esc,
        Key::Enter => VKey::Enter,
        Key::Backspace => VKey::Backspace,
        Key::Tab => VKey::Tab,
        Key::Left => VKey::Left,
        Key::Right => VKey::Right,
        Key::Up => VKey::Up,
        Key::Down => VKey::Down,
        Key::Home => VKey::Home,
        Key::End => VKey::End,
        _ => return None,
    })
}

/// Runs a key through the field's vim state and applies what it says to the field.
fn vim_key(s: &mut App, pane: PaneId, field: Field, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(key) = vkey(ev) else { return false };
    // Tab outside insert mode moves between fields, as it does everywhere else.
    if key == VKey::Tab && s.pane_mut(pane).vim_mode(field) != hitch_core::vim::Mode::Insert {
        return false;
    }
    let single_line = field.single_line();
    let p = s.pane_mut(pane);
    let edit = p.edit_mut(field);
    let (text, anchor, focus) = (edit.text.clone(), edit.anchor, edit.focus);
    let buf = Buffer { text: &text, anchor, focus, single_line };
    let outcome = p.vim.entry(field).or_default().key(buf, key);
    let Outcome::Handled(ops) = outcome else { return false };
    let mut submit = false;
    let mut changed = false;
    for op in ops {
        let edit = s.pane_mut(pane).edit_mut(field);
        match op {
            Op::Select { anchor, focus } => {
                let len = edit.text.len();
                edit.set_selection(anchor.min(len), focus.min(len));
            }
            Op::Replace { range, text } => {
                let len = edit.text.len();
                let (a, b) = (range.start.min(len), range.end.min(len));
                if a != b || !text.is_empty() {
                    edit.set_selection(a, b);
                    edit.insert(&text);
                    changed = true;
                }
            }
            Op::Undo => tx.send_key(KeyEvent { key: Key::Command('z'), mods: rune::Mods { cmd: true, logo: true, ..Default::default() } }),
            Op::Redo => tx.send_key(KeyEvent { key: Key::Command('z'), mods: rune::Mods { cmd: true, logo: true, shift: true, ..Default::default() } }),
            Op::Copy(t) => tx.copy(t),
            Op::Submit => submit = true,
        }
    }
    if changed {
        s.mark_dirty();
        if field == Field::Url {
            s.url_changed(pane);
        } else if field.is_header() {
            s.header_changed(pane, field, tx);
        }
    }
    if submit {
        s.run(Command::Send, tx);
    }
    true
}

/// Bracket and quote pairing in the body and message fields (insert mode): an opener brings its
/// closer, a typed closer steps over one that's there, ⌫ between an empty pair removes both.
pub fn pair_key(s: &mut App, pane: PaneId, field: Field, ev: &KeyEvent) -> bool {
    if !matches!(field, Field::Body | Field::Message) || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    if !s.doc.vim_off && s.pane_mut(pane).vim_mode(field) != hitch_core::vim::Mode::Insert {
        return false;
    }
    let edit = s.pane_mut(pane).edit_mut(field);
    if edit.is_composing() {
        return false;
    }
    let plan = match &ev.key {
        Key::Text(t) => {
            let mut cs = t.chars();
            let (Some(c), None) = (cs.next(), cs.next()) else { return false };
            hitch_core::pairs::on_char(&edit.text, edit.anchor, edit.focus, c)
        }
        Key::Backspace => hitch_core::pairs::on_backspace(&edit.text, edit.anchor, edit.focus),
        _ => None,
    };
    let Some(e) = plan else { return false };
    if !e.replace.is_empty() || !e.insert.is_empty() {
        edit.set_selection(e.replace.start, e.replace.end);
        edit.insert(&e.insert);
    }
    edit.set_selection(e.select.0, e.select.1);
    s.mark_dirty();
    true
}

/// The body and headers editors: app chords, plus Tab indenting and Return keeping the
/// line's indentation (one level deeper after an opening bracket).
pub fn editor_key(s: &mut App, pane: PaneId, field: Field, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if field_key(s, ev, tx) {
        return true;
    }
    let insert = s.doc.vim_off || s.pane_mut(pane).vim_mode(field) == hitch_core::vim::Mode::Insert;
    if is_tab(ev) && !(insert && !ev.mods.shift && field == Field::Body) {
        s.tab_cycle(!ev.mods.shift, tx);
        return true;
    }
    if !insert {
        return false;
    }
    if pair_key(s, pane, field, ev) {
        return true;
    }
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt {
        return false;
    }
    let edit = s.pane_mut(pane).edit_mut(field);
    match ev.key {
        Key::Tab if !m.shift && field == Field::Body => {
            edit.insert("  ");
            true
        }
        Key::Enter if !m.shift && field == Field::Body => {
            let (start, _) = edit.range();
            let line_start = edit.text[..start].rfind('\n').map_or(0, |i| i + 1);
            let line = &edit.text[line_start..start];
            let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let opens = matches!(line.trim_end().chars().last(), Some('{' | '[' | '('));
            let after = edit.text[start..].chars().next();
            let closes = matches!(after, Some('}' | ']' | ')'));
            let mut ins = format!("\n{indent}");
            if opens {
                ins.push_str("  ");
                if closes {
                    // Between a pair: put the closer on its own line under the opener.
                    let caret = start + ins.len();
                    ins.push_str(&format!("\n{indent}"));
                    edit.insert(&ins);
                    edit.set_caret(caret);
                    s.mark_dirty();
                    return true;
                }
            }
            edit.insert(&ins);
            s.mark_dirty();
            true
        }
        _ => false,
    }
}

/// The palette field: arrows and Ctrl-N/P move, Return picks, Escape closes.
pub fn palette_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    match &ev.key {
        Key::Escape => {
            s.close_palette(tx);
            true
        }
        _ if list_step(ev).is_some() => {
            s.palette_move(list_step(ev).unwrap_or(0));
            true
        }
        Key::Tab => {
            s.palette_move(if m.shift { -1 } else { 1 });
            true
        }
        _ => {
            // ⌘K again closes; other app chords run (closing the palette first).
            if let Some(c) = chord(ev, tx.key_base())
                && let Some(cmd) = keymap::lookup(&c)
            {
                let mode = s.palette.as_ref().map(|p| p.mode);
                if matches!((cmd, mode), (Command::CommandPalette, Some(crate::state::PaletteMode::Commands)) | (Command::QuickOpen, Some(crate::state::PaletteMode::Open))) {
                    s.close_palette(tx);
                } else {
                    s.close_palette(tx);
                    s.run(cmd, tx);
                }
                return true;
            }
            false
        }
    }
}

/// A header cell's keys: app chords and vim first; then the autocomplete list (↑ ↓ to move,
/// ⇥ or ↩ to take, ⎋ to close), and moving around the table: ↩ goes name → value → next row,
/// ↑ ↓ change rows, ⌫ in an empty row removes it.
pub fn header_key(s: &mut App, pane: PaneId, field: Field, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Completions showing: ↑↓ ⌃P ⌃N choose among them.
    let inserting = s.doc.vim_off || s.pane_mut(pane).vim_mode(field) == hitch_core::vim::Mode::Insert;
    let n_sugg = s.pane_mut(pane).suggestions(field).len();
    if inserting && n_sugg > 0
        && let Some(step) = list_step(ev)
    {
        let p = s.pane_mut(pane);
        p.suggest_sel = (p.suggest_sel.min(n_sugg - 1) as isize + step).rem_euclid(n_sugg as isize) as usize;
        return true;
    }
    if field_key(s, ev, tx) {
        return true;
    }
    if !s.doc.vim_off && s.pane_mut(pane).vim_mode(field) != hitch_core::vim::Mode::Insert {
        if is_tab(ev) {
            s.tab_cycle(!ev.mods.shift, tx);
            return true;
        }
        return false;
    }
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt {
        return false;
    }
    let (row, is_name) = match field {
        Field::HName(i) => (usize::from(i), true),
        Field::HValue(i) => (usize::from(i), false),
        _ => return false,
    };
    let n_sugg = s.pane_mut(pane).suggestions(field).len();
    if n_sugg > 0 {
        let p = s.pane_mut(pane);
        match ev.key {
            Key::Tab | Key::Enter if !m.shift => {
                let sel = p.suggest_sel.min(n_sugg - 1);
                // A value stays put after taking one ("Bearer " wants the token next); ↩ again
                // moves on.
                return s.accept_suggestion(pane, field, sel, tx);
            }
            Key::Escape => {
                p.suggest_closed = Some(field);
                return true;
            }
            _ => {}
        }
    }
    if is_tab(ev) {
        s.tab_cycle(!ev.mods.shift, tx);
        return true;
    }
    let rows = s.pane_mut(pane).headers.len();
    match ev.key {
        Key::Enter => {
            let to = if is_name { Field::HValue(row as u16) } else { Field::HName((row + 1).min(rows.saturating_sub(1)) as u16) };
            if !is_name && row + 1 >= rows {
                // The last row: make the next one.
                s.pane_mut(pane).ensure_blank_row();
            }
            let to = if !is_name { Field::HName((row + 1).min(s.pane_mut(pane).headers.len() - 1) as u16) } else { to };
            s.focus_cell(pane, to, tx);
            true
        }
        Key::Up | Key::Down => {
            let target = if ev.key == Key::Up { row.checked_sub(1) } else { (row + 1 < rows).then_some(row + 1) };
            let Some(t) = target else { return false };
            let t = t as u16;
            s.focus_cell(pane, if is_name { Field::HName(t) } else { Field::HValue(t) }, tx);
            true
        }
        Key::Backspace => {
            let p = s.pane_mut(pane);
            let empty = p.edit_mut(field).text.is_empty();
            if empty && is_name && row > 0 && p.headers[row].is_blank() {
                s.remove_row(pane, row, tx);
                return true;
            }
            if empty && !is_name {
                // Back into the name.
                s.focus_cell(pane, Field::HName(row as u16), tx);
                return true;
            }
            false
        }
        _ => false,
    }
}
