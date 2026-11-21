//! The app's state and everything that changes it. Views read it; handlers and the native menu
//! call [`App::run`] with a [`Command`].

use hitch_core::keymap::Command;
use hitch_core::model::{self, Kind, KindOrDefault, RequestSpec};
use hitch_core::net::{Engine, NetEvent, Outcome, ReqId, WsDir};
use hitch_core::pane::{Axis, Dir, PaneId};
use hitch_core::store::{self, Doc, RequestDoc, Saver, Session};
use hitch_core::workspace::{Change, Workspace};
use hitch_core::vim::Vim;
use hitch_core::{curl, jsobj};
use rune::{TextEdit, Tx};
use std::collections::HashMap;
use std::time::Duration;

/// Responses longer than this show cut short (copying still takes all of it): laying out
/// megabytes of text would cost every frame that touches it.
pub const DISPLAY_CAP: usize = 256 * 1024;
/// Stream lines kept per pane.
pub const STREAM_CAP: usize = 2000;
/// The response's share of a pane's editing area until it's dragged.
pub const DEFAULT_RESP_SHARE: f32 = 0.6;
pub const MIN_RESP_SHARE: f32 = 0.12;
pub const MAX_RESP_SHARE: f32 = 0.88;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Body,
    Headers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RespView {
    Body,
    Headers,
}

/// Which of a pane's fields had the keyboard last, so focus can return there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Url,
    Body,
    Message,
    /// A header row's name cell.
    HName(u16),
    /// A header row's value cell.
    HValue(u16),
}

impl Field {
    pub fn single_line(self) -> bool {
        self != Field::Body
    }

    pub fn is_header(self) -> bool {
        matches!(self, Field::HName(_) | Field::HValue(_))
    }
}

/// One row of the header table.
pub struct HeaderRow {
    pub on: bool,
    pub name: TextEdit,
    pub value: TextEdit,
}

impl HeaderRow {
    pub fn new(name: &str, value: &str, on: bool) -> HeaderRow {
        HeaderRow { on, name: TextEdit::new(name), value: TextEdit::new(value) }
    }

    pub fn is_blank(&self) -> bool {
        self.name.text.trim().is_empty() && self.value.text.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LineKind {
    In,
    Out,
    Event(String),
    Info,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamLine {
    pub kind: LineKind,
    pub text: String,
    pub at_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Resp {
    pub status: Option<(u16, String)>,
    pub version: String,
    pub headers: Vec<(String, String)>,
    /// The body as received (lossy UTF-8).
    pub raw: String,
    /// What the body view shows: pretty JSON when it is JSON, cut at `DISPLAY_CAP`.
    pub shown: String,
    pub is_json: bool,
    pub cut: bool,
    pub truncated: bool,
    pub head_ms: Option<f64>,
    pub total_ms: Option<f64>,
    pub bytes: u64,
    pub lines: Vec<StreamLine>,
    pub dropped_lines: usize,
    pub outcome: Option<Outcome>,
    /// The request was a stream (SSE or WebSocket), or the response turned into one.
    pub streaming: bool,
    pub kind: Option<Kind>,
}

pub struct Pane {
    pub name: String,
    pub method: String,
    pub url: TextEdit,
    pub body: TextEdit,
    /// The header table; always ends with one blank row to type into.
    pub headers: Vec<HeaderRow>,
    pub message: TextEdit,
    pub section: Section,
    pub resp_view: RespView,
    pub resp: Option<Resp>,
    /// The request in flight, if any.
    pub req: Option<ReqId>,
    pub last_field: Field,
    /// Each field's vim state (mode, pending keys, register).
    pub vim: HashMap<Field, Vim>,
    /// The autocomplete list's highlighted row, and the field it was dismissed in (Escape).
    pub suggest_sel: usize,
    pub suggest_closed: Option<Field>,
    /// The response's share of the pane's height below the request bar (the divider between
    /// them drags).
    pub resp_share: f32,
    /// Stands in for a cell that's gone (a stale edit after a row was removed).
    scratch: TextEdit,
}

impl Pane {
    pub fn new() -> Pane {
        Pane::from_doc(&RequestDoc { method: "GET".into(), ..Default::default() })
    }

    pub fn from_doc(d: &RequestDoc) -> Pane {
        let method = if d.method.is_empty() { "GET".to_string() } else { d.method.clone() };
        Pane {
            name: d.name.clone(),
            method,
            url: TextEdit::new(d.url.clone()),
            body: TextEdit::new(d.body.clone()),
            headers: rows_from_text(&d.headers),
            message: TextEdit::new(""),
            section: Section::Body,
            resp_view: RespView::Body,
            resp: None,
            req: None,
            last_field: Field::Url,
            vim: HashMap::new(),
            suggest_sel: 0,
            suggest_closed: None,
            resp_share: DEFAULT_RESP_SHARE,
            scratch: TextEdit::new(""),
        }
    }

    pub fn doc(&self) -> RequestDoc {
        RequestDoc {
            name: self.name.clone(),
            method: self.method.clone(),
            url: self.url.text.clone(),
            headers: self.headers_text(),
            body: self.body.text.clone(),
        }
    }

    pub fn kind(&self) -> Kind {
        model::kind_for(&self.method, &self.url.text)
    }

    pub fn is_blank(&self) -> bool {
        self.url.text.trim().is_empty() && self.body.text.trim().is_empty() && self.headers.iter().all(HeaderRow::is_blank)
    }

    /// A WebSocket that's open (or opening) in this pane.
    pub fn socket_open(&self) -> bool {
        self.req.is_some() && self.kind() == Kind::WebSocket
    }

    /// The tab strip's title for this pane.
    pub fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let url = self.url.text.trim();
        if url.is_empty() {
            return "New Request".into();
        }
        // Path and query, else host.
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        match rest.find('/') {
            Some(i) if rest.len() > i + 1 => rest[i..].to_string(),
            _ => rest.trim_end_matches('/').to_string(),
        }
    }

    /// The vim mode label of the field that has the keyboard, for the status bar.
    pub fn vim_status(&self) -> Option<String> {
        let f = self.focused_field()?;
        Some(self.vim.get(&f).map_or_else(|| Vim::new().status(), Vim::status))
    }

    pub fn edit_mut(&mut self, f: Field) -> &mut TextEdit {
        match f {
            Field::Url => &mut self.url,
            Field::Body => &mut self.body,
            Field::HName(i) => match self.headers.get_mut(usize::from(i)) {
                Some(r) => &mut r.name,
                None => &mut self.scratch,
            },
            Field::HValue(i) => match self.headers.get_mut(usize::from(i)) {
                Some(r) => &mut r.value,
                None => &mut self.scratch,
            },
            Field::Message => &mut self.message,
        }
    }

    pub fn focused_field(&self) -> Option<Field> {
        if self.url.focused {
            return Some(Field::Url);
        }
        if self.body.focused {
            return Some(Field::Body);
        }
        if self.message.focused {
            return Some(Field::Message);
        }
        self.headers.iter().enumerate().find_map(|(i, r)| {
            let i = i as u16;
            if r.name.focused {
                Some(Field::HName(i))
            } else if r.value.focused {
                Some(Field::HValue(i))
            } else {
                None
            }
        })
    }

    /// Every field this pane has.
    pub fn fields(&self) -> Vec<Field> {
        let mut v = vec![Field::Url, Field::Body, Field::Message];
        for i in 0..self.headers.len() as u16 {
            v.push(Field::HName(i));
            v.push(Field::HValue(i));
        }
        v
    }

    /// A field's text, read-only (headers by row).
    pub fn clone_text(&self, f: Field) -> String {
        match f {
            Field::Url => self.url.text.clone(),
            Field::Body => self.body.text.clone(),
            Field::Message => self.message.text.clone(),
            Field::HName(i) => self.headers.get(usize::from(i)).map(|r| r.name.text.clone()).unwrap_or_default(),
            Field::HValue(i) => self.headers.get(usize::from(i)).map(|r| r.value.text.clone()).unwrap_or_default(),
        }
    }

    pub fn vim_mode(&self, f: Field) -> hitch_core::vim::Mode {
        self.vim.get(&f).map_or_else(Default::default, |v| v.mode)
    }

    /// The header rows in text form, as requests are stored.
    pub fn headers_text(&self) -> String {
        hitch_core::headers::rows_text(&self.header_rows())
    }

    pub fn header_rows(&self) -> Vec<hitch_core::headers::Row> {
        self.headers.iter().map(|r| hitch_core::headers::Row { on: r.on, name: r.name.text.clone(), value: r.value.text.clone() }).collect()
    }

    /// Replaces the table with `rows`, plus the blank row at the end.
    pub fn set_headers(&mut self, rows: &[(String, String)]) {
        self.headers = rows.iter().map(|(k, v)| HeaderRow::new(k, v, true)).collect();
        self.ensure_blank_row();
    }

    /// Keeps exactly one blank row at the end of the table.
    pub fn ensure_blank_row(&mut self) {
        while self.headers.len() > 1 && self.headers[self.headers.len() - 1].is_blank() && self.headers[self.headers.len() - 2].is_blank()
            && !self.headers[self.headers.len() - 1].name.focused && !self.headers[self.headers.len() - 1].value.focused
        {
            self.headers.pop();
        }
        if self.headers.last().is_none_or(|r| !r.is_blank()) {
            self.headers.push(HeaderRow::new("", "", true));
        }
    }

    /// Autocomplete for a header cell: names for a name cell, known values for a value cell.
    pub fn suggestions(&self, f: Field) -> Vec<&'static str> {
        if self.suggest_closed == Some(f) {
            return Vec::new();
        }
        match f {
            Field::HName(i) => self.headers.get(usize::from(i)).map(|r| hitch_core::headers::suggest_names(&r.name.text)).unwrap_or_default(),
            Field::HValue(i) => self.headers.get(usize::from(i)).map(|r| hitch_core::headers::suggest_values(&r.name.text, &r.value.text)).unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

impl Default for Pane {
    fn default() -> Self {
        Pane::new()
    }
}

/// The palettes: commands (⌘K), opening requests (⌘P), and the method picker where no native
/// pop-up menu exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    Open,
    Method,
}

pub struct Palette {
    pub mode: PaletteMode,
    pub query: TextEdit,
    pub selected: usize,
}

/// One row of a palette, as the view lists it and Enter runs it.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Command(Command),
    /// An open pane: (tab index, pane).
    Pane(usize, PaneId),
    Saved(usize),
    History(usize),
    Method(&'static str),
}

/// Renaming a tab: which one, the name being typed, and whether the field has had focus yet
/// (leaving it after that keeps the name).
pub struct Rename {
    pub tab: hitch_core::workspace::TabId,
    pub edit: TextEdit,
    seen_focus: bool,
}

pub const RENAME_KEY: &str = "tab-rename";

pub struct App {
    pub ws: Workspace,
    pub panes: HashMap<PaneId, Pane>,
    pub engine: Option<Engine>,
    pub doc: Doc,
    pub palette: Option<Palette>,
    /// A message along the bottom and when it goes away (app clock seconds).
    pub flash: Option<(String, bool, f64)>,
    pub now: f64,
    /// Panes made by a split, and which way: they slide in from that side.
    pub entering: HashMap<PaneId, Axis>,
    /// The method menu: which pane it's for and its highlighted row.
    pub method_menu: Option<(PaneId, usize)>,
    /// A pane divider's weights when its drag began.
    pub drag_weights: Option<Vec<u32>>,
    /// A tab being renamed in place.
    pub rename: Option<Rename>,
    /// The pane whose method button has the keyboard (a Tab stop before the URL).
    pub method_focus: Option<PaneId>,
    inflight: HashMap<ReqId, PaneId>,
    seq: ReqId,
    saver: Option<Saver>,
    dirty: bool,
    /// Where `on_edit` accessors land when their pane is gone (a stale event after a close).
    scratch: Pane,
}

impl App {
    /// A fresh app from the store at `dir` (`None` keeps nothing on disk: tests and snapshots).
    pub fn load(dir: Option<std::path::PathBuf>) -> App {
        let doc = dir.as_deref().map(store::load).unwrap_or_default();
        let saver = dir.map(|d| Saver::new(d, Duration::from_millis(400)));
        let mut app = App {
            ws: Workspace::new(),
            panes: HashMap::new(),
            engine: None,
            doc,
            palette: None,
            flash: None,
            now: 0.0,
            entering: HashMap::new(),
            method_menu: None,
            drag_weights: None,
            rename: None,
            method_focus: None,
            inflight: HashMap::new(),
            seq: 0,
            saver,
            dirty: false,
            scratch: Pane::new(),
        };
        if let Some(session) = app.doc.session.take() {
            app.ws = Workspace::restore(session.tabs, session.active);
            let docs: HashMap<PaneId, RequestDoc> = session.panes.into_iter().collect();
            let shares: HashMap<PaneId, u16> = session.response_share.into_iter().collect();
            for p in app.ws.all_panes() {
                let mut pane = docs.get(&p).map(Pane::from_doc).unwrap_or_default();
                if let Some(&k) = shares.get(&p) {
                    pane.resp_share = (f32::from(k) / 1000.0).clamp(MIN_RESP_SHARE, MAX_RESP_SHARE);
                }
                app.panes.insert(p, pane);
            }
        }
        app.sync_panes();
        app.focus_field_model(Field::Url);
        app
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.get(&id)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> &mut Pane {
        match self.panes.get_mut(&id) {
            Some(p) => p,
            None => &mut self.scratch,
        }
    }

    pub fn focused(&self) -> PaneId {
        self.ws.focused()
    }

    pub fn cur(&self) -> &Pane {
        self.panes.get(&self.focused()).unwrap_or(&self.scratch)
    }

    fn cur_mut(&mut self) -> &mut Pane {
        let id = self.focused();
        self.pane_mut(id)
    }

    /// Makes the pane map match the workspace exactly.
    fn sync_panes(&mut self) {
        let live = self.ws.all_panes();
        for p in &live {
            self.panes.entry(*p).or_default();
        }
        let dead: Vec<PaneId> = self.panes.keys().filter(|p| !live.contains(p)).copied().collect();
        for p in dead {
            self.drop_pane(p);
        }
    }

    fn drop_pane(&mut self, p: PaneId) {
        if let Some(pane) = self.panes.remove(&p)
            && let (Some(req), Some(engine)) = (pane.req, &self.engine)
        {
            engine.cancel(req);
        }
    }

    fn apply(&mut self, change: Change) {
        match change {
            Change::Added(p) => {
                self.panes.insert(p, Pane::new());
            }
            Change::Removed(ps) => ps.into_iter().for_each(|p| {
                self.entering.remove(&p);
                self.drop_pane(p);
            }),
            Change::Nothing | Change::Moved | Change::LastClosed => {}
        }
        debug_assert_eq!(self.panes.len(), self.ws.all_panes().len());
        self.dirty = true;
    }

    pub fn flash(&mut self, msg: impl Into<String>, error: bool) {
        self.flash = Some((msg.into(), error, self.now + if error { 6.0 } else { 2.5 }));
    }

    // ---- focus -------------------------------------------------------------------------------

    /// The element key of a pane's field.
    pub fn field_key(pane: PaneId, f: Field) -> String {
        match f {
            Field::Url => format!("url-{pane}"),
            Field::Body => format!("body-{pane}"),
            Field::HName(i) => format!("hn-{pane}-{i}"),
            Field::HValue(i) => format!("hv-{pane}-{i}"),
            Field::Message => format!("msg-{pane}"),
        }
    }

    /// Asks for keyboard focus on the focused pane's field `f` through the model, so it holds in
    /// headless runs and on the first frame too.
    fn focus_field_model(&mut self, f: Field) {
        self.method_focus = None;
        // A WebSocket has no body editor: its headers stand in.
        let f = if f == Field::Body && self.cur().kind() == Kind::WebSocket { Field::HName(0) } else { f };
        let focus = self.focused();
        self.cur_mut().ensure_blank_row();
        for (id, pane) in self.panes.iter_mut() {
            for g in pane.fields() {
                pane.edit_mut(g).focused = *id == focus && g == f;
            }
        }
        let pane = self.cur_mut();
        match f {
            Field::Body => pane.section = Section::Body,
            Field::HName(_) | Field::HValue(_) => pane.section = Section::Headers,
            _ => {}
        }
        pane.last_field = f;
    }

    // ---- header table ------------------------------------------------------------------------

    /// Focuses a cell of `pane` with the caret at its end.
    pub fn focus_cell(&mut self, pane: PaneId, f: Field, tx: &mut Tx) {
        self.ws.focus_pane(pane);
        self.cur_mut().ensure_blank_row();
        self.focus_field(f, tx);
        let e = self.pane_mut(pane).edit_mut(f);
        let end = e.text.len();
        e.set_caret(end);
        if f.is_header() {
            tx.scroll_into_view(format!("cell-{}", App::field_key(pane, f)));
        }
    }

    /// After a header cell changes: typing `:` in a name moves to the value, and pasting several
    /// `Name: value` lines makes a row of each.
    pub fn header_changed(&mut self, pane: PaneId, f: Field, tx: &mut Tx) {
        let p = self.pane_mut(pane);
        p.suggest_sel = 0;
        p.suggest_closed = None;
        match f {
            Field::HName(i) => {
                let i = usize::from(i);
                let Some(row) = p.headers.get(i) else { return };
                let text = row.name.text.clone();
                if text.contains('\n') {
                    let parsed = hitch_core::headers::parse_rows(&text);
                    let new: Vec<HeaderRow> = parsed.iter().map(|r| HeaderRow::new(&r.name, &r.value, r.on)).collect();
                    let n = new.len();
                    p.headers.splice(i..=i, new);
                    p.ensure_blank_row();
                    let last = (i + n.max(1) - 1) as u16;
                    self.focus_cell(pane, Field::HValue(last), tx);
                } else if let Some((name, value)) = text.split_once(':') {
                    let (name, value) = (name.trim().to_string(), value.trim_start().to_string());
                    let row = &mut p.headers[i];
                    row.name.replace_text(name);
                    if !value.is_empty() {
                        row.value.replace_text(value);
                    }
                    self.focus_cell(pane, Field::HValue(i as u16), tx);
                }
            }
            Field::HValue(i) => {
                if let Some(row) = p.headers.get_mut(usize::from(i))
                    && row.value.text.contains('\n')
                {
                    let flat = row.value.text.replace(['\r', '\n'], " ");
                    row.value.replace_text(flat);
                }
            }
            _ => {}
        }
        self.pane_mut(pane).ensure_blank_row();
        self.dirty = true;
    }

    /// A paste into a header cell. Several lines, or a `Name: value` line pasted into a name,
    /// become rows (replacing the row pasted into when it was empty). Returns false to let a
    /// plain paste go in as text.
    pub fn paste_headers(&mut self, pane: PaneId, f: Field, text: &str, tx: &mut Tx) -> bool {
        let (Field::HName(i) | Field::HValue(i)) = f else { return false };
        let i = usize::from(i);
        let multi = text.trim().contains('\n');
        if !multi && !(matches!(f, Field::HName(_)) && text.contains(':')) {
            return false;
        }
        let parsed = hitch_core::headers::parse_rows(text);
        if parsed.is_empty() {
            return false;
        }
        let p = self.pane_mut(pane);
        let new: Vec<HeaderRow> = parsed.iter().map(|r| HeaderRow::new(&r.name, &r.value, r.on)).collect();
        let n = new.len();
        let at = i.min(p.headers.len());
        let replace = p.headers.get(at).is_some_and(HeaderRow::is_blank);
        if replace {
            p.headers.splice(at..=at, new);
        } else {
            p.headers.splice(at + 1..at + 1, new);
        }
        p.ensure_blank_row();
        let last = if replace { at + n - 1 } else { at + n };
        self.focus_cell(pane, Field::HValue(last as u16), tx);
        self.dirty = true;
        true
    }

    /// Puts suggestion `n` into the cell: a name moves on to its value.
    pub fn accept_suggestion(&mut self, pane: PaneId, f: Field, n: usize, tx: &mut Tx) -> bool {
        let Some(choice) = self.pane_mut(pane).suggestions(f).get(n).copied() else { return false };
        let p = self.pane_mut(pane);
        let e = p.edit_mut(f);
        e.replace_text(choice);
        e.set_caret(choice.len());
        p.suggest_sel = 0;
        match f {
            Field::HName(i) => self.focus_cell(pane, Field::HValue(i), tx),
            _ => self.pane_mut(pane).suggest_closed = Some(f),
        }
        self.pane_mut(pane).ensure_blank_row();
        self.dirty = true;
        true
    }

    /// Removes header row `i`; focus goes to the row above's value.
    pub fn remove_row(&mut self, pane: PaneId, i: usize, tx: &mut Tx) {
        let p = self.pane_mut(pane);
        if i < p.headers.len() {
            p.headers.remove(i);
        }
        p.ensure_blank_row();
        let to = if i > 0 { Field::HValue((i - 1) as u16) } else { Field::HName(0) };
        self.focus_cell(pane, to, tx);
        self.dirty = true;
    }

    pub fn toggle_row(&mut self, pane: PaneId, i: usize) {
        if let Some(r) = self.pane_mut(pane).headers.get_mut(i) {
            r.on = !r.on;
        }
        self.dirty = true;
    }

    fn focus_field(&mut self, f: Field, tx: &mut Tx) {
        self.focus_field_model(f);
        let f = self.cur().last_field;
        tx.focus(App::field_key(self.focused(), f), true);
    }

    /// After focus moved between panes or tabs: give the keyboard to the field it had there.
    /// The name tab `i` shows: the one it was given, else its focused request's.
    pub fn tab_title(&self, i: usize) -> String {
        let Some(tab) = self.ws.tabs.get(i) else { return String::new() };
        if !tab.name.is_empty() {
            return tab.name.clone();
        }
        self.pane(tab.focus).map_or_else(|| "New Request".to_string(), |p| p.title())
    }

    /// Starts renaming tab `i` in place, its current name selected.
    pub fn start_rename(&mut self, i: usize, tx: &mut Tx) -> bool {
        let Some(tab) = self.ws.tabs.get(i) else { return false };
        let id = tab.id;
        self.palette = None;
        self.method_menu = None;
        let mut edit = TextEdit::new(self.tab_title(i));
        edit.focused = true;
        // All of it selected, so typing replaces it.
        edit.set_selection(0, edit.text.len());
        self.rename = Some(Rename { tab: id, edit, seen_focus: false });
        tx.focus(RENAME_KEY, false);
        true
    }

    /// Keeps the typed name (a blank one, or the automatic one unchanged, leaves the tab named
    /// after its request). `refocus` puts the keys back in the pane.
    pub fn finish_rename(&mut self, keep: bool, refocus: bool, tx: &mut Tx) {
        let Some(r) = self.rename.take() else { return };
        if keep
            && let Some(i) = self.ws.tabs.iter().position(|t| t.id == r.tab)
        {
            let typed = r.edit.text.trim();
            let unchanged = self.ws.tabs[i].name.is_empty() && typed == self.tab_title(i);
            if !unchanged && self.ws.rename_tab(i, typed) {
                self.mark_dirty();
            }
        }
        if refocus {
            self.refocus(tx);
        }
    }

    /// Clicking away from the rename field keeps the name.
    pub fn rename_follow_focus(&mut self, tx: &mut Tx) -> bool {
        let Some(r) = &mut self.rename else { return false };
        if r.edit.focused {
            r.seen_focus = true;
            return false;
        }
        if !r.seen_focus {
            return false;
        }
        self.finish_rename(true, false, tx);
        true
    }

    fn refocus(&mut self, tx: &mut Tx) {
        if self.method_focus == Some(self.focused()) {
            self.focus_method(tx);
            return;
        }
        let f = self.cur().last_field;
        let f = if f == Field::Message && !self.cur().socket_open() { Field::Url } else { f };
        self.focus_field(f, tx);
    }

    /// Follows the keyboard: a click into another pane's field makes that pane the focused one.
    /// Returns true when something changed.
    pub fn follow_text_focus(&mut self) -> bool {
        let tab = self.ws.tab().clone();
        for p in tab.root.leaves() {
            let Some(pane) = self.panes.get_mut(&p) else { continue };
            let Some(f) = pane.focused_field() else { continue };
            self.method_focus = None;
            let mut changed = pane.last_field != f;
            pane.last_field = f;
            if self.ws.focused() != p {
                self.ws.focus_pane(p);
                changed = true;
            }
            return changed;
        }
        false
    }

    // ---- commands ----------------------------------------------------------------------------

    /// Runs `command`. Returns false when it doesn't apply right now.
    pub fn run(&mut self, command: Command, tx: &mut Tx) -> bool {
        use Command as C;
        let before_tab = (self.ws.active, self.ws.focused());
        let before_tab_id = self.ws.tab().id;
        let ok = match command {
            C::CommandPalette => self.open_palette(PaletteMode::Commands, tx),
            C::QuickOpen => self.open_palette(PaletteMode::Open, tx),
            C::NewTab => {
                tx.instant();
                let c = self.ws.new_tab();
                self.apply(c);
                self.focus_field(Field::Url, tx);
                return true;
            }
            C::RenameTab => self.start_rename(self.ws.active, tx),
            C::CloseTab => {
                let c = self.ws.close_tab(self.ws.active);
                self.close_change(c, tx)
            }
            C::ClosePane => {
                let c = self.ws.close_pane();
                self.close_change(c, tx)
            }
            C::NextTab => { let c = self.ws.cycle_tab(true); self.moved(c) },
            C::PrevTab => { let c = self.ws.cycle_tab(false); self.moved(c) },
            C::MoveTabLeft => { let c = self.ws.move_tab(false); self.moved(c) },
            C::MoveTabRight => { let c = self.ws.move_tab(true); self.moved(c) },
            C::SelectTab(n) => {
                let c = self.ws.select_tab(usize::from(n.max(1)) - 1);
                self.moved(c)
            }
            C::LastTab => { let c = self.ws.select_tab(self.ws.tabs.len() - 1); self.moved(c) },
            C::SplitRight | C::SplitDown => {
                let axis = if command == C::SplitRight { Axis::Row } else { Axis::Col };
                let c = self.ws.split(axis);
                if let Change::Added(p) = c {
                    self.entering.insert(p, axis);
                }
                let added = matches!(c, Change::Added(_));
                self.apply(c);
                if added {
                    self.focus_field(Field::Url, tx);
                }
                return added;
            }
            C::NextPane => { let c = self.ws.cycle_pane(true); self.moved(c) },
            C::PrevPane => { let c = self.ws.cycle_pane(false); self.moved(c) },
            C::FocusLeft => { let c = self.ws.focus_dir(Dir::Left); self.moved(c) },
            C::FocusRight => { let c = self.ws.focus_dir(Dir::Right); self.moved(c) },
            C::FocusUp => { let c = self.ws.focus_dir(Dir::Up); self.moved(c) },
            C::FocusDown => { let c = self.ws.focus_dir(Dir::Down); self.moved(c) },
            C::ResizeLeft | C::ResizeRight | C::ResizeUp | C::ResizeDown => {
                let dir = match command {
                    C::ResizeLeft => Dir::Left,
                    C::ResizeRight => Dir::Right,
                    C::ResizeUp => Dir::Up,
                    _ => Dir::Down,
                };
                let c = self.ws.nudge(dir, 0.05);
                self.moved(c)
            }
            C::EqualizePanes => {
                let c = self.ws.equalize();
                for p in self.panes.values_mut() {
                    p.resp_share = DEFAULT_RESP_SHARE;
                }
                self.moved(c)
            }
            C::ToggleZoom => {
                // Panes coming back from a zoom fade in rather than slide.
                self.entering.clear();
                let c = self.ws.toggle_zoom();
                self.moved(c)
            }
            C::Send => {
                self.send(tx);
                true
            }
            C::Cancel => self.cancel(),
            C::FocusUrl => {
                self.focus_field(Field::Url, tx);
                tx.select_all_text(App::field_key(self.focused(), Field::Url));
                true
            }
            C::FocusBody => {
                self.focus_field(Field::Body, tx);
                true
            }
            C::FocusHeaders => {
                // The first empty name cell, else the first row.
                let i = self.cur().headers.iter().position(|r| r.name.text.is_empty()).unwrap_or(0) as u16;
                self.focus_field(Field::HName(i), tx);
                true
            }
            C::FocusResponse => {
                tx.blur();
                tx.focus(format!("resp-{}", self.focused()), true);
                true
            }
            C::ToggleResponseHeaders => {
                let p = self.cur_mut();
                p.resp_view = if p.resp_view == RespView::Body { RespView::Headers } else { RespView::Body };
                true
            }
            C::PickMethod => {
                self.pick_method(tx);
                true
            }
            C::FormatBody => self.format_body(),
            C::CopyAsCurl => match self.spec() {
                Ok(spec) => {
                    tx.copy(curl::to_curl(&spec));
                    self.flash("Copied as cURL", false);
                    true
                }
                Err(e) => {
                    self.flash(e, true);
                    false
                }
            },
            C::CopyResponse => {
                let text = self.cur().resp.as_ref().map(|r| {
                    if r.streaming { r.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n") } else { r.raw.clone() }
                });
                match text {
                    Some(t) => {
                        tx.copy(t);
                        self.flash("Copied response", false);
                        true
                    }
                    None => false,
                }
            }
            C::ClearResponse => {
                self.cur_mut().resp = None;
                true
            }
            C::SaveRequest => {
                self.save_request();
                true
            }
            C::DuplicateRequest => {
                let doc = self.cur().doc();
                let c = self.ws.new_tab();
                self.apply(c);
                *self.cur_mut() = Pane::from_doc(&RequestDoc { name: String::new(), ..doc });
                self.focus_field(Field::Url, tx);
                true
            }
            C::ToggleInsecure => {
                self.doc.insecure = !self.doc.insecure;
                let msg = if self.doc.insecure { "Insecure TLS on: any certificate is accepted" } else { "Insecure TLS off" };
                self.flash(msg, false);
                true
            }
            C::ToggleVim => {
                self.doc.vim_off = !self.doc.vim_off;
                for p in self.panes.values_mut() {
                    p.vim.clear();
                }
                self.flash(if self.doc.vim_off { "Vim keys off" } else { "Vim keys on: Esc for normal mode" }, false);
                true
            }
            C::ClearHistory => {
                self.doc.history.clear();
                self.flash("History cleared", false);
                true
            }
        };
        if self.ws.tab().id != before_tab_id {
            // Switching tabs swaps every pane at once: land it, don't crossfade.
            tx.instant();
        }
        if (self.ws.active, self.ws.focused()) != before_tab {
            self.refocus(tx);
        }
        self.dirty = true;
        ok
    }

    fn moved(&mut self, c: Change) -> bool {
        let moved = c == Change::Moved;
        self.apply(c);
        moved
    }

    fn close_change(&mut self, c: Change, tx: &mut Tx) -> bool {
        match c {
            Change::LastClosed => {
                // The last pane: keep the window, clear the request, as a terminal's last tab
                // would close the window but an empty request is more useful here.
                let id = self.focused();
                if let Some(req) = self.cur().req
                    && let Some(e) = &self.engine
                {
                    e.cancel(req);
                }
                self.panes.insert(id, Pane::new());
                self.focus_field(Field::Url, tx);
                true
            }
            other => {
                let removed = matches!(other, Change::Removed(_));
                self.apply(other);
                removed
            }
        }
    }

    // ---- palette -----------------------------------------------------------------------------

    fn open_palette(&mut self, mode: PaletteMode, tx: &mut Tx) -> bool {
        if self.palette.as_ref().is_some_and(|p| p.mode == mode) {
            self.close_palette(tx);
            return true;
        }
        let mut query = TextEdit::new("");
        query.focused = true;
        self.palette = Some(Palette { mode, query, selected: 0 });
        tx.focus("palette-input", false);
        true
    }

    pub fn close_palette(&mut self, tx: &mut Tx) {
        if self.palette.take().is_some() {
            self.refocus(tx);
        }
    }

    /// The palette's rows for its current query, best first, with the label each shows.
    pub fn palette_items(&self) -> Vec<(Item, String, String, Vec<usize>)> {
        let Some(p) = &self.palette else { return Vec::new() };
        let mut all: Vec<(Item, String, String)> = Vec::new();
        match p.mode {
            PaletteMode::Commands => {
                for info in hitch_core::keymap::COMMANDS {
                    let detail = hitch_core::keymap::shortcut_label(info.command);
                    all.push((Item::Command(info.command), info.title.to_string(), detail));
                }
            }
            PaletteMode::Method => {
                for m in model::METHODS {
                    all.push((Item::Method(m), m.to_string(), String::new()));
                }
            }
            PaletteMode::Open => {
                for (ti, tab) in self.ws.tabs.iter().enumerate() {
                    for p in tab.root.leaves() {
                        if let Some(pane) = self.panes.get(&p)
                            && !pane.is_blank()
                        {
                            all.push((Item::Pane(ti, p), format!("{} {}", pane.method, pane.url.text), if tab.name.is_empty() { format!("Tab {}", ti + 1) } else { tab.name.clone() }));
                        }
                    }
                }
                for (i, s) in self.doc.saved.iter().enumerate() {
                    all.push((Item::Saved(i), s.label(), format!("Saved · {} {}", s.method, s.url)));
                }
                for (i, h) in self.doc.history.iter().enumerate() {
                    let status = h.status.map(|s| s.to_string()).unwrap_or_default();
                    all.push((Item::History(i), format!("{} {}", h.doc.method, h.doc.url), format!("History {status}")));
                }
            }
        }
        let q = &p.query.text;
        let mut ranked: Vec<(usize, (Item, String, String), hitch_core::fuzzy::Match)> = all
            .into_iter()
            .enumerate()
            .filter_map(|(i, it)| hitch_core::fuzzy::score(q, &it.1).or_else(|| hitch_core::fuzzy::score(q, &it.2).map(|m| hitch_core::fuzzy::Match { score: m.score - 20, positions: Vec::new() })).map(|m| (i, it, m)))
            .collect();
        ranked.sort_by(|a, b| b.2.score.cmp(&a.2.score).then(a.0.cmp(&b.0)));
        ranked.into_iter().take(200).map(|(_, (item, title, detail), m)| (item, title, detail, m.positions)).collect()
    }

    /// The palette's query field (the scratch field when it's closed, for stale edits).
    // `if let` here trips the borrow checker (the else arm borrows self again).
    #[allow(clippy::unnecessary_unwrap)]
    pub fn palette_query_mut(&mut self) -> &mut TextEdit {
        if self.palette.is_some() {
            &mut self.palette.as_mut().expect("checked").query
        } else {
            &mut self.scratch.url
        }
    }

    pub fn palette_move(&mut self, by: isize) {
        let n = self.palette_items().len();
        if let Some(p) = &mut self.palette
            && n > 0
        {
            p.selected = (p.selected as isize + by).rem_euclid(n as isize) as usize;
        }
    }

    pub fn palette_choose(&mut self, index: Option<usize>, tx: &mut Tx) {
        let items = self.palette_items();
        let Some(p) = &self.palette else { return };
        let i = index.unwrap_or(p.selected);
        let Some((item, ..)) = items.into_iter().nth(i) else { return };
        self.palette = None;
        match item {
            Item::Command(c) => {
                self.refocus(tx);
                self.run(c, tx);
            }
            Item::Method(m) => {
                self.set_method(m);
                self.refocus(tx);
            }
            Item::Pane(_, pane) => {
                self.ws.focus_pane(pane);
                self.refocus(tx);
            }
            Item::Saved(i) => {
                if let Some(d) = self.doc.saved.get(i).cloned() {
                    self.open_doc(&d, tx);
                }
            }
            Item::History(i) => {
                if let Some(h) = self.doc.history.get(i).cloned() {
                    self.open_doc(&RequestDoc { name: String::new(), ..h.doc }, tx);
                }
            }
        }
        self.dirty = true;
    }

    /// Opens a request: into the focused pane when it's blank, else in a new tab.
    fn open_doc(&mut self, d: &RequestDoc, tx: &mut Tx) {
        if !self.cur().is_blank() {
            let c = self.ws.new_tab();
            self.apply(c);
        }
        *self.cur_mut() = Pane::from_doc(d);
        self.focus_field(Field::Url, tx);
    }

    // ---- method ------------------------------------------------------------------------------

    pub fn set_method(&mut self, m: &str) {
        let pane = self.cur_mut();
        if pane.method != m {
            pane.method = m.to_string();
            // A WebSocket method on an http URL (or the reverse) keeps the URL; the scheme is
            // mapped when connecting.
        }
        self.dirty = true;
    }

    fn pick_method(&mut self, tx: &mut Tx) {
        let pane = self.focused();
        if self.method_menu.is_some_and(|(p, _)| p == pane) {
            self.close_method_menu(tx);
            return;
        }
        let sel = model::METHODS.iter().position(|m| *m == self.cur().method).unwrap_or(0);
        self.method_menu = Some((pane, sel));
        tx.focus("method-menu", false);
    }

    pub fn close_method_menu(&mut self, tx: &mut Tx) {
        if self.method_menu.take().is_some() {
            self.refocus(tx);
        }
    }

    /// Picks row `i` of the method menu.
    pub fn choose_method(&mut self, i: usize, tx: &mut Tx) {
        let Some((pane, _)) = self.method_menu else { return };
        if let Some(m) = model::METHODS.get(i) {
            self.ws.focus_pane(pane);
            self.set_method(m);
        }
        self.close_method_menu(tx);
    }

    /// The method menu's keys: ↑ ↓ move, ↩ or Space picks, ⎋ closes, and a letter jumps to the
    /// next method starting with it (p: POST, PUT, PATCH).
    pub fn method_menu_key(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        let Some((pane, sel)) = self.method_menu else { return false };
        let n = model::METHODS.len();
        if let Some(step) = crate::keys::list_step(ev) {
            self.method_menu = Some((pane, (sel as isize + step).rem_euclid(n as isize) as usize));
            return true;
        }
        match &ev.key {
            rune::Key::Tab => self.method_menu = Some((pane, (sel + 1) % n)),
            rune::Key::Enter => self.choose_method(sel, tx),
            rune::Key::Text(t) if t == " " => self.choose_method(sel, tx),
            rune::Key::Escape => self.close_method_menu(tx),
            rune::Key::Text(t) if !ev.mods.cmd => {
                let Some(c) = t.chars().next().map(|c| c.to_ascii_uppercase()) else { return false };
                let next = (1..=n).map(|k| (sel + k) % n).find(|&i| model::METHODS[i].starts_with(c));
                match next {
                    Some(i) => self.method_menu = Some((pane, i)),
                    None => return true,
                }
            }
            _ => return false,
        }
        true
    }

    /// Gives the keyboard to the focused pane's method button: ↩, Space or ↑↓ open the menu and
    /// a letter picks the next method starting with it.
    pub fn focus_method(&mut self, tx: &mut Tx) {
        let pane = self.focused();
        for g in self.cur().fields() {
            self.cur_mut().edit_mut(g).focused = false;
        }
        self.method_focus = Some(pane);
        tx.focus(format!("method-{pane}"), true);
    }

    /// Keys on the focused method button.
    pub fn method_button_key(&mut self, pane: PaneId, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        if crate::keys::list_step(ev).is_some() {
            self.ws.focus_pane(pane);
            self.method_focus = Some(pane);
            self.pick_method(tx);
            return true;
        }
        if ev.mods.cmd || ev.mods.ctrl {
            return false;
        }
        self.ws.focus_pane(pane);
        self.method_focus = Some(pane);
        match &ev.key {
            rune::Key::Enter | rune::Key::Up | rune::Key::Down => self.pick_method(tx),
            rune::Key::Text(t) if t == " " => self.pick_method(tx),
            rune::Key::Text(t) => {
                let Some(c) = t.chars().next().map(|c| c.to_ascii_uppercase()) else { return false };
                let n = model::METHODS.len();
                let sel = model::METHODS.iter().position(|m| *m == self.cur().method).unwrap_or(0);
                if let Some(i) = (1..=n).map(|k| (sel + k) % n).find(|&i| model::METHODS[i].starts_with(c)) {
                    self.set_method(model::METHODS[i]);
                }
            }
            _ => return false,
        }
        true
    }

    /// Tab and ⇧Tab: the focused pane's fields in order, wrapping, never leaving the pane. The
    /// URL, then the body or every header cell, then a socket's message field.
    pub fn tab_cycle(&mut self, forward: bool, tx: &mut Tx) {
        let p = self.cur();
        let mut stops = vec![Field::Url];
        if p.kind() == Kind::WebSocket || p.section == Section::Headers {
            for i in 0..p.headers.len() as u16 {
                stops.push(Field::HName(i));
                stops.push(Field::HValue(i));
            }
        } else {
            stops.push(Field::Body);
        }
        if p.socket_open() {
            stops.push(Field::Message);
        }
        let n = stops.len();
        let pane = self.focused();
        // The method button sits before the URL.
        if self.method_focus == Some(pane) && p.focused_field().is_none() {
            let next = if forward { stops[0] } else { stops[n - 1] };
            self.focus_cell(pane, next, tx);
            return;
        }
        let at = p.focused_field().and_then(|f| stops.iter().position(|&s| s == f));
        if (forward && at == Some(n - 1)) || (!forward && at == Some(0)) {
            self.focus_method(tx);
            return;
        }
        let next = match at {
            Some(i) if forward => stops[(i + 1) % n],
            Some(i) => stops[(i + n - 1) % n],
            None => p.last_field,
        };
        self.focus_cell(pane, next, tx);
    }

    // ---- URL smarts --------------------------------------------------------------------------

    /// Runs after the URL field changes: a pasted `curl ...` command fills the whole request,
    /// and a leading method (`post ` then the URL) sets the method.
    pub fn url_changed(&mut self, pane: PaneId) {
        let text = self.pane_mut(pane).url.text.clone();
        let trimmed = text.trim_start();
        if trimmed.len() > 5 && trimmed[..5].eq_ignore_ascii_case("curl ") {
            match curl::parse_curl(trimmed) {
                Ok(spec) => {
                    let p = self.pane_mut(pane);
                    p.method = spec_method(&spec);
                    p.url.replace_text(spec.url.clone());
                    p.url.set_caret(spec.url.len());
                    p.set_headers(&spec.headers);
                    let body = spec.body.as_deref().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
                    let pretty = jsobj::pretty_json(&body).unwrap_or(body);
                    p.body.replace_text(pretty);
                    if spec.insecure {
                        self.doc.insecure = true;
                    }
                    self.flash("Imported cURL command", false);
                }
                Err(e) => self.flash(format!("Couldn't import cURL: {e}"), true),
            }
        } else if let Some((word, rest)) = trimmed.split_once(' ') {
            let upper = word.to_ascii_uppercase();
            if model::METHODS.contains(&upper.as_str()) && !word.contains('/') {
                let rest = rest.trim_start().to_string();
                let p = self.pane_mut(pane);
                p.method = upper;
                p.url.replace_text(rest.clone());
                p.url.set_caret(rest.len());
            }
        }
        self.dirty = true;
    }

    // ---- body --------------------------------------------------------------------------------

    /// Rewrites the body as pretty JSON (from JSON or a JS object literal).
    fn format_body(&mut self) -> bool {
        let src = self.cur().body.text.clone();
        if src.trim().is_empty() {
            return false;
        }
        match jsobj::to_json_pretty(&src) {
            Ok(pretty) => {
                let p = self.cur_mut();
                p.body.replace_text(pretty);
                true
            }
            Err(e) => {
                self.flash(format!("Body isn't JSON or a JS object: {e}"), true);
                false
            }
        }
    }

    // ---- sending -----------------------------------------------------------------------------

    /// The focused pane's request as it goes on the wire.
    pub fn spec(&self) -> Result<RequestSpec, String> {
        build_spec(self.cur(), self.doc.insecure)
    }

    pub fn send(&mut self, tx: &mut Tx) {
        let pane_id = self.focused();
        // In an open socket, ⌘↩ from the message field sends the message.
        if self.cur().socket_open() {
            if self.cur().last_field == Field::Message || self.cur().message.focused {
                self.send_ws_message(pane_id);
                return;
            }
            // From elsewhere it disconnects.
            self.cancel();
            return;
        }
        let spec = match self.spec() {
            Ok(s) => s,
            Err(e) => {
                self.flash(e, true);
                return;
            }
        };
        let Some(engine) = &self.engine else {
            self.flash("Network engine isn't running", true);
            return;
        };
        self.seq += 1;
        let id = self.seq;
        let kind = spec.kind();
        if let Some(old) = self.cur().req {
            self.inflight.remove(&old);
            engine.cancel(old);
        }
        engine.send(id, spec);
        self.inflight.insert(id, pane_id);
        let streaming = kind != Kind::Http;
        let doc = self.cur().doc();
        let pane = self.cur_mut();
        pane.req = Some(id);
        pane.resp = Some(Resp { streaming, kind: Some(kind), ..Default::default() });
        if kind == Kind::WebSocket {
            pane.last_field = Field::Message;
            pane.message.focused = true;
            tx.focus(App::field_key(pane_id, Field::Message), false);
        }
        self.doc.push_history(RequestDoc { name: String::new(), ..doc }, None, unix_now());
        self.dirty = true;
    }

    fn send_ws_message(&mut self, pane_id: PaneId) {
        let text = self.pane_mut(pane_id).message.text.clone();
        let (Some(req), Some(engine)) = (self.pane_mut(pane_id).req, &self.engine) else { return };
        if text.is_empty() {
            return;
        }
        // Messages written as JS objects go out as JSON; anything else as typed.
        let out = if looks_structured(&text) { jsobj::to_json(&text).unwrap_or(text) } else { text };
        engine.ws_send(req, out);
        self.pane_mut(pane_id).message.clear();
    }

    pub fn cancel(&mut self) -> bool {
        let Some(req) = self.cur().req else { return false };
        if let Some(e) = &self.engine {
            e.cancel(req);
        }
        true
    }

    /// Takes the network's news. Returns true when anything changed.
    pub fn drain_network(&mut self) -> bool {
        let Some(engine) = &self.engine else { return false };
        let events = engine.drain();
        if events.is_empty() {
            return false;
        }
        for ev in events {
            self.on_net(ev);
        }
        true
    }

    fn on_net(&mut self, ev: NetEvent) {
        let id = match &ev {
            NetEvent::Head { id, .. } | NetEvent::Body { id, .. } | NetEvent::Sse { id, .. } | NetEvent::Ws { id, .. } | NetEvent::Finished { id, .. } => *id,
        };
        let Some(&pane_id) = self.inflight.get(&id) else { return };
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            self.inflight.remove(&id);
            return;
        };
        if pane.req != Some(id) {
            return;
        }
        let resp = pane.resp.get_or_insert_with(Resp::default);
        match ev {
            NetEvent::Head { status, reason, version, headers, elapsed_ms, .. } => {
                let sse = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.to_ascii_lowercase().starts_with("text/event-stream"));
                resp.status = Some((status, reason));
                resp.version = version;
                resp.headers = headers;
                resp.head_ms = Some(elapsed_ms);
                if sse || status == 101 {
                    resp.streaming = true;
                }
                let doc = pane.doc();
                self.doc.set_history_status(&RequestDoc { name: String::new(), ..doc }, status);
            }
            NetEvent::Body { bytes, truncated, .. } => {
                resp.bytes = bytes.len() as u64;
                resp.truncated = truncated;
                set_body(resp, &bytes);
            }
            NetEvent::Sse { event, elapsed_ms, .. } => {
                resp.streaming = true;
                let mut text = event.data;
                if let Some(id) = event.id.filter(|i| !i.is_empty()) {
                    text = format!("{text}\n  id: {id}");
                }
                push_line(resp, StreamLine { kind: LineKind::Event(event.event), text, at_ms: elapsed_ms });
            }
            NetEvent::Ws { dir, text, binary, elapsed_ms, .. } => {
                let kind = if dir == WsDir::In { LineKind::In } else { LineKind::Out };
                let text = if binary { format!("(binary) {text}") } else { text };
                push_line(resp, StreamLine { kind, text, at_ms: elapsed_ms });
            }
            NetEvent::Finished { outcome, elapsed_ms, bytes, .. } => {
                resp.total_ms = Some(elapsed_ms);
                if resp.bytes == 0 {
                    resp.bytes = bytes;
                }
                if resp.streaming {
                    let note = match &outcome {
                        Outcome::Ok => "Stream ended".to_string(),
                        Outcome::Cancelled => "Disconnected".to_string(),
                        Outcome::Error(e) => format!("Error: {e}"),
                        Outcome::Closed { code, reason } => match code {
                            Some(c) if reason.is_empty() => format!("Closed ({c})"),
                            Some(c) => format!("Closed ({c}): {reason}"),
                            None => "Closed".to_string(),
                        },
                    };
                    push_line(resp, StreamLine { kind: LineKind::Info, text: note, at_ms: elapsed_ms });
                }
                resp.outcome = Some(outcome);
                pane.req = None;
                if pane.last_field == Field::Message {
                    pane.last_field = Field::Url;
                }
                self.inflight.remove(&id);
            }
        }
    }

    // ---- persistence -------------------------------------------------------------------------

    fn save_request(&mut self) {
        let mut doc = self.cur().doc();
        if doc.url.trim().is_empty() {
            self.flash("Nothing to save: the URL is empty", true);
            return;
        }
        if doc.name.is_empty() {
            doc.name = format!("{} {}", doc.method, self.cur().title());
            self.cur_mut().name = doc.name.clone();
        }
        let name = doc.name.clone();
        self.doc.save(doc);
        self.flash(format!("Saved “{name}” — ⌘P to open it"), false);
    }

    fn snapshot(&self) -> Doc {
        let mut doc = self.doc.clone();
        doc.version = 1;
        doc.session = Some(Session {
            tabs: self.ws.tabs.clone(),
            active: self.ws.active,
            panes: self.ws.all_panes().into_iter().filter_map(|p| self.panes.get(&p).map(|pane| (p, pane.doc()))).collect(),
            response_share: self
                .ws
                .all_panes()
                .into_iter()
                .filter_map(|p| self.panes.get(&p).filter(|pane| pane.resp_share != DEFAULT_RESP_SHARE).map(|pane| (p, (pane.resp_share * 1000.0).round() as u16)))
                .collect(),
        });
        doc
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Hands the store writer the current state if anything changed since last time.
    pub fn save_if_dirty(&mut self) {
        if self.dirty {
            self.dirty = false;
            if let Some(s) = &self.saver {
                s.save(self.snapshot());
            }
        }
    }

    pub fn flush(&mut self) {
        self.dirty = true;
        self.save_if_dirty();
        if let Some(s) = &mut self.saver {
            s.flush();
        }
        self.saver = None;
    }

    /// Installs the network engine; `wake` pokes the UI when events arrive.
    pub fn start_engine(&mut self, wake: rune::Waker) {
        if self.engine.is_none() {
            self.engine = Some(Engine::new(move || wake()));
        }
    }
}

/// Header rows from their text form, plus the blank row at the end.
fn rows_from_text(src: &str) -> Vec<HeaderRow> {
    let mut rows: Vec<HeaderRow> = hitch_core::headers::parse_rows(src).into_iter().map(|r| HeaderRow::new(&r.name, &r.value, r.on)).collect();
    rows.push(HeaderRow::new("", "", true));
    rows
}

fn spec_method(spec: &RequestSpec) -> String {
    match spec.kind() {
        Kind::WebSocket => "WS".into(),
        Kind::Sse => "SSE".into(),
        Kind::Http => spec.method.clone(),
    }
}

/// Whether text looks like it's meant as a JSON/JS value (so a parse failure is an error, not
/// plain text to send as is).
fn looks_structured(s: &str) -> bool {
    matches!(s.trim_start().chars().next(), Some('{' | '['))
}

/// Builds the request on the wire from a pane: URL normalized, headers parsed, a JS-object body
/// turned into JSON with `Content-Type: application/json` added when absent.
pub fn build_spec(p: &Pane, insecure: bool) -> Result<RequestSpec, String> {
    let url = model::normalize_url(&p.url.text);
    if url.is_empty() {
        return Err("Type a URL first (⌘L)".into());
    }
    let kind = p.kind();
    let mut headers = hitch_core::headers::enabled(&p.header_rows());
    let raw = p.body.text.trim();
    let method = match kind {
        Kind::Http => p.method.to_ascii_uppercase(),
        Kind::Sse | Kind::WebSocket => "GET".to_string(),
    };
    let body = if raw.is_empty() || kind == Kind::WebSocket || method == "HEAD" {
        None
    } else if looks_structured(raw) || jsobj::is_strict_json(raw) {
        let json = jsobj::to_json(raw).map_err(|e| format!("Body: {e}"))?;
        if !model::has_header(&headers, "content-type") {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        Some(json.into_bytes())
    } else {
        Some(p.body.text.clone().into_bytes())
    };
    Ok(RequestSpec { method, url, headers, body, kind: KindOrDefault(kind), insecure })
}

fn set_body(resp: &mut Resp, bytes: &[u8]) {
    resp.raw = String::from_utf8_lossy(bytes).into_owned();
    let ct_json = resp.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.to_ascii_lowercase().contains("json"));
    let pretty = if ct_json || looks_structured(&resp.raw) { jsobj::pretty_json(&resp.raw) } else { None };
    resp.is_json = pretty.is_some();
    let mut shown = pretty.unwrap_or_else(|| resp.raw.clone());
    if shown.len() > DISPLAY_CAP {
        let mut cut = DISPLAY_CAP;
        while !shown.is_char_boundary(cut) {
            cut -= 1;
        }
        shown.truncate(cut);
        resp.cut = true;
    }
    resp.shown = shown;
}

fn push_line(resp: &mut Resp, line: StreamLine) {
    resp.lines.push(line);
    if resp.lines.len() > STREAM_CAP {
        let extra = resp.lines.len() - STREAM_CAP;
        resp.lines.drain(..extra);
        resp.dropped_lines += extra;
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(method: &str, url: &str, headers: &str, body: &str) -> Pane {
        Pane::from_doc(&RequestDoc { name: String::new(), method: method.into(), url: url.into(), headers: headers.into(), body: body.into() })
    }

    #[test]
    fn js_object_body_becomes_json_with_content_type() {
        let s = build_spec(&pane("POST", "localhost:3000/x", "", "{ key: 'value', n: [1, 2,], }"), false).unwrap();
        assert_eq!(s.url, "http://localhost:3000/x");
        assert_eq!(s.body.as_deref(), Some(br#"{"key":"value","n":[1,2]}"#.as_slice()));
        assert_eq!(s.headers, vec![("Content-Type".to_string(), "application/json".to_string())]);
    }

    #[test]
    fn explicit_content_type_wins_and_plain_text_passes_through() {
        let s = build_spec(&pane("POST", "http://x", "content-type: text/plain", "hello"), false).unwrap();
        assert_eq!(s.body.as_deref(), Some(b"hello".as_slice()));
        assert_eq!(s.headers.len(), 1);
    }

    #[test]
    fn broken_js_body_is_an_error_with_position() {
        let e = build_spec(&pane("POST", "http://x", "", "{ a: }"), false).unwrap_err();
        assert!(e.starts_with("Body: line 1"), "{e}");
    }

    #[test]
    fn titles() {
        assert_eq!(pane("GET", "https://api.x.com/v1/users?a=1", "", "").title(), "/v1/users?a=1");
        assert_eq!(pane("GET", "https://api.x.com/", "", "").title(), "api.x.com");
        assert_eq!(pane("GET", "", "", "").title(), "New Request");
    }
}
