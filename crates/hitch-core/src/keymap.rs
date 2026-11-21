//! Every command the app has, its title for the palette, and its keyboard chord. Pure data so
//! the bindings can be checked for clashes and completeness without a window.
//!
//! Terminal conventions: ⌘T/⌘W tabs and panes, ⌘D / ⇧⌘D split, ⇧⌘[ ⇧⌘] tabs, ⌘[ ⌘] panes,
//! ⌥⌘ arrows to move between panes, ⌘1–⌘9 select tabs, ⌘K / ⇧⌘P the command palette, ⌘P quick open.

/// A key as the keymap sees it: the unshifted character for printable keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Left,
    Right,
    Up,
    Down,
}

/// A key plus modifiers. `cmd` is ⌘ on macOS (Ctrl elsewhere); `ctrl` is the Control key itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Chord {
    pub key: Option<Key>,
    pub cmd: bool,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Chord {
    /// Builds a chord, folding shifted punctuation into Shift plus its base key (`{` is ⇧[), and
    /// letters to lowercase, so a layout that reports either form matches the same binding.
    pub fn new(key: Key, cmd: bool, shift: bool, alt: bool, ctrl: bool) -> Chord {
        let (key, shift) = match key {
            Key::Char(c) => {
                let (base, shifted) = unshift(c);
                (Key::Char(base), shift || shifted)
            }
            k => (k, shift),
        };
        Chord { key: Some(key), cmd, shift, alt, ctrl }
    }

    /// Parses `"cmd+shift+d"`, `"ctrl+tab"`, `"cmd+alt+left"`, `"cmd+enter"`, `"cmd+["`.
    pub fn parse(s: &str) -> Option<Chord> {
        let (mut cmd, mut shift, mut alt, mut ctrl) = (false, false, false, false);
        let mut key = None;
        for part in s.split('+').filter(|p| !p.is_empty()) {
            match part {
                "cmd" => cmd = true,
                "shift" => shift = true,
                "alt" => alt = true,
                "ctrl" => ctrl = true,
                "enter" => key = Some(Key::Enter),
                "tab" => key = Some(Key::Tab),
                "esc" => key = Some(Key::Escape),
                "backspace" => key = Some(Key::Backspace),
                "left" => key = Some(Key::Left),
                "right" => key = Some(Key::Right),
                "up" => key = Some(Key::Up),
                "down" => key = Some(Key::Down),
                c if c.chars().count() == 1 => key = Some(Key::Char(c.chars().next()?)),
                _ => return None,
            }
        }
        // A trailing "+" means the plus key itself.
        if s.ends_with("++") || s == "+" {
            key = Some(Key::Char('+'));
        }
        Some(Chord::new(key?, cmd, shift, alt, ctrl))
    }

    /// The macOS menu-style label: ⌃⌥⇧⌘ then the key.
    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push('⌃');
        }
        if self.alt {
            s.push('⌥');
        }
        if self.shift {
            s.push('⇧');
        }
        if self.cmd {
            s.push('⌘');
        }
        match self.key {
            Some(Key::Char(c)) => s.extend(c.to_uppercase()),
            Some(Key::Enter) => s.push('↩'),
            Some(Key::Tab) => s.push('⇥'),
            Some(Key::Escape) => s.push('⎋'),
            Some(Key::Backspace) => s.push('⌫'),
            Some(Key::Left) => s.push('←'),
            Some(Key::Right) => s.push('→'),
            Some(Key::Up) => s.push('↑'),
            Some(Key::Down) => s.push('↓'),
            None => {}
        }
        s
    }
}

/// The unshifted key behind a shifted character on a US layout, and whether it was shifted.
fn unshift(c: char) -> (char, bool) {
    const PAIRS: &[(char, char)] = &[
        ('{', '['), ('}', ']'), ('<', ','), ('>', '.'), ('?', '/'), (':', ';'), ('"', '\''),
        ('|', '\\'), ('_', '-'), ('+', '='), ('~', '`'), ('!', '1'), ('@', '2'), ('#', '3'),
        ('$', '4'), ('%', '5'), ('^', '6'), ('&', '7'), ('*', '8'), ('(', '9'), (')', '0'),
    ];
    if let Some(&(_, base)) = PAIRS.iter().find(|(s, _)| *s == c) {
        return (base, true);
    }
    if c.is_ascii_uppercase() {
        return (c.to_ascii_lowercase(), true);
    }
    (c, false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    // Palettes
    CommandPalette,
    QuickOpen,
    // Tabs
    NewTab,
    CloseTab,
    RenameTab,
    NextTab,
    PrevTab,
    MoveTabLeft,
    MoveTabRight,
    SelectTab(u8),
    LastTab,
    // Panes
    SplitRight,
    SplitDown,
    ClosePane,
    NextPane,
    PrevPane,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ToggleZoom,
    ResizeLeft,
    ResizeRight,
    ResizeUp,
    ResizeDown,
    EqualizePanes,
    // Request
    Send,
    Cancel,
    FocusUrl,
    FocusBody,
    FocusHeaders,
    FocusResponse,
    ToggleResponseHeaders,
    PickMethod,
    FormatBody,
    CopyAsCurl,
    CopyResponse,
    ClearResponse,
    SaveRequest,
    DuplicateRequest,
    ToggleInsecure,
    ToggleVim,
    ClearHistory,
}

pub struct CommandInfo {
    pub command: Command,
    pub title: &'static str,
    /// Chords, first one shown.
    pub keys: &'static [&'static str],
    /// The native menu it goes in.
    pub menu: &'static str,
}

const fn c(command: Command, title: &'static str, keys: &'static [&'static str], menu: &'static str) -> CommandInfo {
    CommandInfo { command, title, keys, menu }
}

/// Every command, in palette and menu order.
pub const COMMANDS: &[CommandInfo] = &[
    c(Command::Send, "Send Request", &["cmd+enter", "cmd+r"], "Request"),
    c(Command::Cancel, "Cancel Request", &["cmd+."], "Request"),
    c(Command::PickMethod, "Change Method…", &["cmd+shift+m"], "Request"),
    c(Command::FocusUrl, "Focus URL", &["cmd+l"], "Request"),
    c(Command::FocusBody, "Focus Body", &["cmd+b"], "Request"),
    c(Command::FocusHeaders, "Focus Headers", &["cmd+shift+h"], "Request"),
    c(Command::FocusResponse, "Focus Response", &["cmd+j"], "Request"),
    c(Command::ToggleResponseHeaders, "Toggle Response Headers", &["cmd+shift+j"], "Request"),
    c(Command::FormatBody, "Format Body as JSON", &["cmd+shift+f"], "Request"),
    c(Command::CopyAsCurl, "Copy as cURL", &["cmd+shift+c"], "Request"),
    c(Command::CopyResponse, "Copy Response Body", &["cmd+alt+c"], "Request"),
    c(Command::ClearResponse, "Clear Response", &[], "Request"),
    c(Command::SaveRequest, "Save Request", &["cmd+s"], "Request"),
    c(Command::DuplicateRequest, "Duplicate Request in New Tab", &[], "Request"),
    c(Command::ToggleInsecure, "Toggle Insecure TLS (Accept Any Certificate)", &[], "Request"),
    c(Command::ToggleVim, "Toggle Vim Keys in Text Fields", &[], "Request"),
    c(Command::ClearHistory, "Clear History", &[], "Request"),
    c(Command::CommandPalette, "Command Palette…", &["cmd+k", "cmd+shift+p"], "Go"),
    c(Command::QuickOpen, "Open Request…", &["cmd+p"], "Go"),
    c(Command::NewTab, "New Tab", &["cmd+t"], "File"),
    c(Command::ClosePane, "Close Pane", &["cmd+w"], "File"),
    c(Command::CloseTab, "Close Tab", &["cmd+shift+w"], "File"),
    c(Command::RenameTab, "Rename Tab…", &["cmd+shift+r"], "File"),
    c(Command::SplitRight, "Split Right", &["cmd+d"], "View"),
    c(Command::SplitDown, "Split Down", &["cmd+shift+d"], "View"),
    c(Command::ToggleZoom, "Zoom Pane", &["cmd+shift+enter"], "View"),
    c(Command::ResizeLeft, "Move Divider Left", &["ctrl+cmd+left"], "View"),
    c(Command::ResizeRight, "Move Divider Right", &["ctrl+cmd+right"], "View"),
    c(Command::ResizeUp, "Move Divider Up", &["ctrl+cmd+up"], "View"),
    c(Command::ResizeDown, "Move Divider Down", &["ctrl+cmd+down"], "View"),
    c(Command::EqualizePanes, "Equalize Panes", &["ctrl+cmd+="], "View"),
    c(Command::NextTab, "Next Tab", &["cmd+shift+]", "ctrl+tab"], "Go"),
    c(Command::PrevTab, "Previous Tab", &["cmd+shift+[", "ctrl+shift+tab"], "Go"),
    c(Command::MoveTabLeft, "Move Tab Left", &["ctrl+shift+cmd+left"], "Go"),
    c(Command::MoveTabRight, "Move Tab Right", &["ctrl+shift+cmd+right"], "Go"),
    c(Command::NextPane, "Next Pane", &["cmd+]"], "Go"),
    c(Command::PrevPane, "Previous Pane", &["cmd+["], "Go"),
    c(Command::FocusLeft, "Focus Pane Left", &["cmd+alt+left"], "Go"),
    c(Command::FocusRight, "Focus Pane Right", &["cmd+alt+right"], "Go"),
    c(Command::FocusUp, "Focus Pane Above", &["cmd+alt+up"], "Go"),
    c(Command::FocusDown, "Focus Pane Below", &["cmd+alt+down"], "Go"),
    c(Command::SelectTab(1), "Tab 1", &["cmd+1"], ""),
    c(Command::SelectTab(2), "Tab 2", &["cmd+2"], ""),
    c(Command::SelectTab(3), "Tab 3", &["cmd+3"], ""),
    c(Command::SelectTab(4), "Tab 4", &["cmd+4"], ""),
    c(Command::SelectTab(5), "Tab 5", &["cmd+5"], ""),
    c(Command::SelectTab(6), "Tab 6", &["cmd+6"], ""),
    c(Command::SelectTab(7), "Tab 7", &["cmd+7"], ""),
    c(Command::SelectTab(8), "Tab 8", &["cmd+8"], ""),
    c(Command::LastTab, "Last Tab", &["cmd+9"], ""),
];

/// The command bound to `chord`, if any.
pub fn lookup(chord: &Chord) -> Option<Command> {
    COMMANDS.iter().find(|info| info.keys.iter().any(|k| Chord::parse(k).as_ref() == Some(chord))).map(|i| i.command)
}

pub fn info(command: Command) -> Option<&'static CommandInfo> {
    COMMANDS.iter().find(|i| i.command == command)
}

/// The label of a command's first chord (`⇧⌘D`), or "".
pub fn shortcut_label(command: Command) -> String {
    info(command).and_then(|i| i.keys.first()).and_then(|k| Chord::parse(k)).map(|c| c.label()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_binding_parses_and_none_clash() {
        let mut seen = std::collections::HashMap::new();
        for info in COMMANDS {
            for k in info.keys {
                let chord = Chord::parse(k).unwrap_or_else(|| panic!("{k} does not parse"));
                if let Some(other) = seen.insert(chord, info.command) {
                    panic!("{k} bound to {other:?} and {:?}", info.command);
                }
                assert_eq!(lookup(&chord), Some(info.command), "{k}");
            }
        }
    }

    #[test]
    fn shifted_brackets_fold() {
        let brace = Chord::new(Key::Char('}'), true, true, false, false);
        assert_eq!(lookup(&brace), Some(Command::NextTab));
        let brace_no_shift_flag = Chord::new(Key::Char('}'), true, false, false, false);
        assert_eq!(lookup(&brace_no_shift_flag), Some(Command::NextTab));
        assert_eq!(lookup(&Chord::new(Key::Char(']'), true, false, false, false)), Some(Command::NextPane));
        assert_eq!(lookup(&Chord::new(Key::Char('D'), true, false, false, false)), Some(Command::SplitDown));
        assert_eq!(lookup(&Chord::new(Key::Char('d'), true, false, false, false)), Some(Command::SplitRight));
    }

    #[test]
    fn labels() {
        assert_eq!(shortcut_label(Command::SplitDown), "⇧⌘D");
        assert_eq!(shortcut_label(Command::Send), "⌘↩");
        assert_eq!(shortcut_label(Command::FocusLeft), "⌥⌘←");
        assert_eq!(shortcut_label(Command::NextTab), "⇧⌘]");
    }

    #[test]
    fn requested_terminal_bindings() {
        let k = |s| lookup(&Chord::parse(s).unwrap());
        assert_eq!(k("cmd+p"), Some(Command::QuickOpen));
        assert_eq!(k("cmd+k"), Some(Command::CommandPalette));
        assert_eq!(k("cmd+d"), Some(Command::SplitRight));
        assert_eq!(k("cmd+shift+d"), Some(Command::SplitDown));
        assert_eq!(k("cmd+shift+["), Some(Command::PrevTab));
        assert_eq!(k("cmd+shift+]"), Some(Command::NextTab));
    }
}
