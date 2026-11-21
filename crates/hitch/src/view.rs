//! Drawing. Plain functions of the state; every handler forwards to `App`.

use crate::state::{App, Field, Item, LineKind, Pane, PaletteMode, Resp, RespView, Section};
use crate::theme::Ui;
use hitch_core::keymap::{self, Command};
use hitch_core::model::Kind;
use hitch_core::net::Outcome;
use hitch_core::pane::{Axis, GRID, PaneId};
use rune::{Color, Cursor, Cx, Edge, El, ScrollSpec, Span, Spring, SpringPair, TextStyle, Transition, col, el, row, text, text_input};

/// Panes and splits move on one short, unbouncy spring: present, not showy.
const PANE_SPRING: Spring = Spring::new(0.32, 0.0);

/// How a pane enters and leaves. A pane made by a split slides in from the side it was split
/// toward, on the same spring as its neighbour's edge, so the two move as one sliding divider;
/// other panes (unzooming) fade in.
fn pane_transition(enter: Option<Axis>, place: Option<(Axis, bool)>) -> Transition {
    let insertion = match enter {
        Some(Axis::Row) => Transition::move_edge(Edge::Trailing),
        Some(Axis::Col) => Transition::move_edge(Edge::Bottom),
        None => Transition::opacity(),
    };
    // Leaving is the split played backwards: out through the edge the pane sits against, as
    // the neighbour that takes its space follows it.
    let removal = match place {
        Some((Axis::Row, first)) => Transition::move_edge(if first { Edge::Leading } else { Edge::Trailing }),
        Some((Axis::Col, first)) => Transition::move_edge(if first { Edge::Top } else { Edge::Bottom }),
        None => Transition::opacity(),
    };
    Transition::asymmetric(insertion, removal).springs(SpringPair::new(PANE_SPRING, PANE_SPRING))
}

fn paint(r: std::ops::Range<usize>, c: Color) -> Span {
    Span::new(r.start, r.end).color(c)
}

pub const TITLEBAR: f32 = 38.0;

/// The caret: amber when the field is in a vim mode other than insert.
fn caret(s: &App, p: &Pane, f: Field, ui: &Ui) -> Color {
    caret_in(p, f, !s.doc.vim_off, ui)
}

fn caret_in(p: &Pane, f: Field, vim_on: bool, ui: &Ui) -> Color {
    if vim_on && p.vim_mode(f) != hitch_core::vim::Mode::Insert { ui.clear } else { ui.text }
}

/// Vim's block cursor: a cell one character wide at the caret, drawn over the text while the
/// focused field is in normal mode (the thin caret is hidden then).
fn block_cursor(s: &App, cx: &mut Cx<App>, ui: &Ui) -> Option<El> {
    if s.doc.vim_off || s.palette.is_some() {
        return None;
    }
    let p = s.cur();
    let f = p.focused_field()?;
    if p.vim_mode(f) != hitch_core::vim::Mode::Normal {
        return None;
    }
    let [x, y, _, h] = cx.caret("panes")?;
    // SF Mono's advance is 0.6 em.
    let w = if f == Field::Url { 13.0 } else { 12.5 } * 0.6;
    // It follows the caret on a very short spring: there, not floating behind.
    Some(el().key("vim-block").absolute(x, y).size(w, h).radius(1.5).fill(ui.accent.alpha(0.5)).motion(Spring::new(0.06, 0.0)).inert().a11y_hidden())
}

/// A small down chevron, drawn: "▾" isn't in Inter, and the first frame with a glyph from a
/// fallback font pays ~40 ms to search the system's fonts.
fn chevron(c: Color) -> El {
    rune::canvas(rune::Shape::new().stroke(vec![[1.0, 2.0], [4.0, 5.0], [7.0, 2.0]], 1.3, c)).size(8.0, 7.0)
}

pub fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).mono()
}

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let dark = cx.system_dark();
    let ui = Ui::new(dark);
    cx.caption_color(ui.text);
    let insets = cx.chrome_insets();
    let body = panes_view(s, cx.layout_size("panes"), &ui);
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(ui.bg)
        .child(tab_strip(s, &ui, insets.leading, insets.trailing))
        .child(el().w_full().h(1.0).fill(ui.line))
        .child(body)
        .child(status_bar(s, &ui));
    if let Some(menu) = method_menu(s, &ui) {
        root = root.child(menu);
    }
    if let Some(list) = suggestions_overlay(s, cx, &ui) {
        root = root.child(list);
    }
    if let Some(block) = block_cursor(s, cx, &ui) {
        root = root.child(block);
    }
    if s.palette.is_some() {
        root = root.child(palette_view(s, &ui));
    }
    root
}

// ---- tabs ------------------------------------------------------------------------------------

fn tab_strip(s: &App, ui: &Ui, leading: f32, trailing: f32) -> El {
    let mut tabs = row().key("tabs").gap(4.0).center_y().shrink().min_w(0.0);
    let n = s.ws.tabs.len();
    for (i, tab) in s.ws.tabs.iter().enumerate() {
        let active = i == s.ws.active;
        let renaming = s.rename.as_ref().filter(|r| r.tab == tab.id);
        let busy = tab.root.leaves().iter().any(|p| s.pane(*p).is_some_and(|p| p.req.is_some()));
        let count = tab.root.len();
        let title_font = TextStyle::new(12.0, if active { 560.0 } else { 450.0 });
        let title = match renaming {
            Some(r) => text_input(&r.edit, title_font)
                .key(crate::state::RENAME_KEY)
                .single_line()
                .label("Tab name")
                .w(150.0)
                .color(ui.text)
                .caret(ui.accent, ui.selection)
                .placeholder("Tab name", ui.faint)
                .on_edit(|s: &mut App| &mut s.rename.as_mut().expect("renaming").edit)
                .on_input_key(|s: &mut App, ev, tx| crate::keys::rename_key(s, ev, tx))
                .on_submit(|s: &mut App, tx| s.finish_rename(true, true, tx)),
            None => text(s.tab_title(i)).font(title_font).color(if active { ui.text } else { ui.muted }).truncate().shrink().min_w(0.0),
        };
        let mut label = row().gap(6.0).center_y().min_w(0.0).shrink().child(title);
        if count > 1 {
            label = label.child(text(format!("{count}")).font(TextStyle::new(10.0, 600.0)).color(ui.faint));
        }
        if busy {
            label = label.child(el().size(6.0, 6.0).radius(3.0).fill(ui.accent));
        }
        let close = row()
            .key(format!("tab-close-{i}"))
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .role("button")
            .label("Close Tab")
            .tab_index(-1)
            .hover(ui.hover)
            .group_opacity(if active { 0.7 } else { 0.0 }, 1.0)
            .child(text("×").font(TextStyle::new(13.0, 500.0)).color(ui.muted))
            .on_press_tx(move |s: &mut App, tx| {
                s.ws.select_tab(i);
                s.run(Command::CloseTab, tx);
            });
        let mut t = row()
            .key(format!("tab-{i}"))
            .role("tab")
            .checked(active)
            .h(26.0)
            .pl(10.0)
            .pr(6.0)
            .gap(6.0)
            .center_y()
            .radius(7.0)
            .min_w(0.0)
            .shrink()
            .max_w(240.0)
            .hover_group()
            .tab_index(-1)
            .cursor(Cursor::Pointer)
            .child(label)
            .child(close)
            .on_press_tx(move |s: &mut App, tx| {
                if s.ws.select_tab(i) != hitch_core::workspace::Change::Nothing {
                    s.run(Command::SelectTab(i as u8 + 1), tx);
                }
            })
            .on_double_press_tx(move |s: &mut App, tx| {
                s.start_rename(i, tx);
            })
            .on_middle_press(move |s: &mut App, tx| {
                s.ws.select_tab(i);
                s.run(Command::CloseTab, tx);
            });
        if renaming.is_some() {
            t = t.fill(ui.tab_active).border(1.0, ui.accent);
        } else if active {
            t = t.fill(ui.tab_active);
        } else {
            t = t.hover(ui.hover);
        }
        if i < 9 {
            t = t.help(format!("{}   ⌘{}", if n > 1 { "Switch tab" } else { "Tab" }, i + 1));
        }
        tabs = tabs.child(t);
    }
    let plus = row()
        .key("new-tab")
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .role("button")
        .label("New Tab")
        .tab_index(-1)
        .hover(ui.hover)
        .help("New Tab   ⌘T")
        .child(text("+").font(TextStyle::new(15.0, 400.0)).color(ui.muted))
        .on_press_tx(|s: &mut App, tx| {
            s.run(Command::NewTab, tx);
        });
    row()
        .key("titlebar")
        .w_full()
        .h(TITLEBAR)
        .pl(leading + 10.0)
        .pr(trailing + 10.0)
        .gap(6.0)
        .center_y()
        .fill(ui.chrome)
        .window_drag()
        .child(tabs)
        .child(plus)
        .child(el().grow(1.0).min_w(12.0).h_full().window_drag())
}

// ---- panes -----------------------------------------------------------------------------------

/// The active tab's panes. Every pane is a direct, absolutely placed child of one container,
/// at the rect the pane tree's layout gives it, so splitting or closing never re-parents a pane:
/// its rect just springs to the new one, and only the pane that comes or goes fades. The 1 pt
/// gaps between panes show the container's fill as dividers.
fn panes_view(s: &App, size: Option<[f32; 2]>, ui: &Ui) -> El {
    let tab = s.ws.tab();
    let area = col().key("panes").w_full().grow(1.0).min_h(0.0).fill(ui.line).clip_rounded(0.0);
    // The first build has no size yet; Rune builds again once layout knows it.
    let Some([w, h]) = size else { return area };
    let multi = tab.root.len() > 1 && !tab.zoomed;
    let rects: Vec<(PaneId, [u64; 4])> = if tab.zoomed {
        vec![(tab.focus, [0, 0, GRID, GRID])]
    } else {
        tab.root.layout([0, 0, GRID, GRID])
    };
    let mut area = area;
    let fx = |v: u64| (v as f64 / GRID as f64 * f64::from(w)).round() as f32;
    let fy = |v: u64| (v as f64 / GRID as f64 * f64::from(h)).round() as f32;
    for (id, [x, y, rw, rh]) in rects {
        let (l, t, r, b) = (fx(x), fy(y), fx(x + rw), fy(y + rh));
        // One point of gap on the left and top of every pane that isn't at the edge.
        let (l, t) = (if x > 0 { l + 1.0 } else { l }, if y > 0 { t + 1.0 } else { t });
        let (pw, ph) = ((r - l).max(0.0), (b - t).max(0.0));
        area = area.child(pane_view(s, id, ui, id == s.focused(), multi, ph).absolute(l, t).size(pw, ph));
    }
    if multi {
        for d in tab.root.dividers([0, 0, GRID, GRID]) {
            area = area.child(divider_handle(d, ui, fx, fy));
        }
    }
    area
}

/// A drag handle over the boundary between two panes: invisible until hovered, 9 points wide,
/// resizing the two panes beside it as it moves. A double-click shares the split out evenly.
fn divider_handle(d: hitch_core::pane::Divider, ui: &Ui, fx: impl Fn(u64) -> f32, fy: impl Fn(u64) -> f32) -> El {
    let [x, y, lw, lh] = d.line;
    let row_axis = d.axis == Axis::Row;
    let length = if row_axis { fx(d.split[0] + d.split[2]) - fx(d.split[0]) } else { fy(d.split[1] + d.split[3]) - fy(d.split[1]) };
    let key = format!("divider-{}-{}", d.path.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("."), d.index);
    let (path, index) = (d.path.clone(), d.index);
    let line = el().fill(ui.accent).group_opacity(0.0, 1.0).a11y_hidden();
    let handle = if row_axis {
        let (top, bottom) = (fy(y), fy(y + lh));
        row().absolute(fx(x) - 4.0, top).size(9.0, bottom - top).justify_center().cursor(Cursor::ResizeColumn).child(line.w(2.0).h_full())
    } else {
        let (left, right) = (fx(x), fx(x + lw));
        col().absolute(left, fy(y) - 4.0).size(right - left, 9.0).justify_center().cursor(Cursor::ResizeRow).child(line.h(2.0).w_full())
    };
    handle
        .key(key)
        .role("separator")
        .label("Resize panes")
        .hover_group()
        .on_drag(move |s: &mut App, drag, tx| {
            tx.instant();
            match drag.phase {
                rune::Phase::Down => {
                    if drag.clicks == 2 {
                        s.ws.equalize_at(&path);
                        s.drag_weights = None;
                    } else {
                        s.drag_weights = s.ws.tab().root.weights_at(&path);
                    }
                }
                rune::Phase::Move => {
                    if let Some(before) = s.drag_weights.clone() {
                        let moved = if row_axis { drag.dx } else { drag.dy };
                        s.ws.drag_divider(&path, index, &before, f64::from(moved) / f64::from(length.max(1.0)));
                    }
                }
                rune::Phase::Up => {
                    s.drag_weights = None;
                    s.mark_dirty();
                }
            }
        })
}

fn pane_view(s: &App, id: PaneId, ui: &Ui, focused: bool, multi: bool, height: f32) -> El {
    let Some(p) = s.pane(id) else { return el() };
    // The request editor and the response share what's below the request bar.
    let below_bar = (height - BAR - 9.0).max(1.0);
    let share = p.resp_share;
    let request = col().key(format!("request-{id}")).w_full().grow(1.0 - share).min_h(64.0).child(editor_tabs(id, p, ui)).child(editor(id, p, ui, !s.doc.vim_off));
    let response = col().key(format!("response-{id}")).w_full().grow(share).min_h(64.0).fill(ui.sunken).child(response_bar(id, p, ui)).child(response_view(id, p, ui, !s.doc.vim_off));
    let split = col()
        .key(format!("resp-divider-{id}"))
        .role("separator")
        .label("Resize response")
        .w_full()
        .h(9.0)
        .justify_end()
        .cursor(Cursor::ResizeRow)
        .hover_group()
        .child(el().w_full().h(1.0).fill(ui.line).child(el().absolute(0.0, -1.0).w_full().h(2.0).fill(ui.accent).group_opacity(0.0, 1.0).a11y_hidden()))
        .on_drag(move |s: &mut App, drag, tx| {
            tx.instant();
            let p = s.pane_mut(id);
            match drag.phase {
                rune::Phase::Down if drag.clicks == 2 => p.resp_share = crate::state::DEFAULT_RESP_SHARE,
                rune::Phase::Down => drag.data = p.resp_share,
                rune::Phase::Move => {
                    p.resp_share = (drag.data - drag.dy / below_bar).clamp(crate::state::MIN_RESP_SHARE, crate::state::MAX_RESP_SHARE);
                }
                rune::Phase::Up => s.mark_dirty(),
            }
        });
    // Other panes step back: the one the keys go to is the one at full strength.
    let dim = if multi && !focused { 0.6 } else { 1.0 };
    let mut pane = col()
        .key(format!("pane-{id}"))
        .min_w(0.0)
        .min_h(0.0)
        .fill(ui.bg)
        .clip_rounded(0.5)
        .motion(PANE_SPRING)
        .transition(pane_transition(s.entering.get(&id).copied(), if s.ws.tab().zoomed { None } else { s.ws.tab().root.place(id) }))
        // Tab stays in the pane, whatever has focus in it.
        .on_key(move |s: &mut App, ev, tx| {
            if !crate::keys::is_tab(ev) {
                return false;
            }
            s.ws.focus_pane(id);
            s.tab_cycle(!ev.mods.shift, tx);
            true
        })
        .child(request_bar(s, id, p, ui, focused).opacity(dim))
        .child(request.opacity(dim))
        .child(split)
        .child(response.opacity(dim));
    if multi && focused {
        pane = pane.child(el().key(format!("focus-mark-{id}")).absolute(0.0, 0.0).w_full().h(1.5).fill(ui.accent).a11y_hidden());
    }
    pane
}

fn request_bar(s: &App, id: PaneId, p: &Pane, ui: &Ui, focused: bool) -> El {
    let method = p.method.clone();
    let method_btn = row()
        .key(format!("method-{id}"))
        .role("button")
        .label(format!("Method {method}"))
        .h(22.0)
        .px(6.0)
        .gap(4.0)
        .center_y()
        .radius(5.0)
        .hover(ui.hover)
        .cursor(Cursor::Pointer)
        .help("Change method   ⇧⌘M")
        .tab_index(-1)
        .focusable(true)
        .fill(if focused && s.method_focus == Some(id) { ui.selected } else { ui.clear })
        .on_key(move |s: &mut App, ev, tx| s.method_button_key(id, ev, tx))
        .child(text(method.clone()).font(TextStyle::new(11.5, 650.0).mono()).color(ui.method(&method)))
        .child(chevron(ui.faint.alpha(0.7)))
        .on_press_tx(move |s: &mut App, tx| {
            s.ws.focus_pane(id);
            s.run(Command::PickMethod, tx);
        });
    let url = text_input(&p.url, mono(13.0))
        .key(App::field_key(id, Field::Url))
        .single_line()
        .label("URL")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(ui.text)
        .caret(caret(s, p, Field::Url, ui), ui.selection)
        .placeholder("URL, a curl command, or “post url”", ui.faint)
        .on_edit(move |s: &mut App| &mut s.pane_mut(id).url)
        .on_input_change(move |s: &mut App, _| s.url_changed(id))
        .on_input_key(move |s: &mut App, ev, tx| crate::keys::field_key(s, ev, tx))
        .on_submit(move |s: &mut App, tx| {
            s.ws.focus_pane(id);
            s.run(Command::Send, tx);
        });
    // The method sits inside the address field, as the request's first word.
    let url_box = row()
        .key(format!("url-box-{id}"))
        .h(32.0)
        .pl(4.0)
        .pr(10.0)
        .gap(6.0)
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .radius(7.0)
        .fill(ui.field)
        .border(1.0, if focused && p.url.focused { ui.accent } else if focused { ui.field_border } else { ui.clear })
        .clip_rounded(7.0)
        .child(method_btn)
        // The field stops at the padding, as an <input> cuts its own text.
        .child(row().grow(1.0).shrink().min_w(0.0).h_full().center_y().clip_rounded(0.0).child(url));
    let (label, primary) = match (p.req.is_some(), p.kind()) {
        (true, Kind::WebSocket) => ("Disconnect", false),
        (true, _) => ("Cancel", false),
        (false, Kind::WebSocket) => ("Connect", true),
        (false, Kind::Sse) => ("Listen", true),
        (false, Kind::Http) => ("Send", true),
    };
    let busy = p.req.is_some();
    // Rose only where the keys go: other panes' buttons stay quiet.
    let primary = primary && focused;
    let ink = if primary { ui.on_accent } else { ui.text };
    let mut send = row()
        .key(format!("send-{id}"))
        .role("button")
        .label(label)
        .h(32.0)
        .px(13.0)
        .gap(6.0)
        .center_y()
        .radius(7.0)
        .fill(if primary { ui.accent } else { ui.field })
        .hover(if primary { ui.accent_hover } else { ui.hover })
        .cursor(Cursor::Pointer)
        .help(if busy { "⌘.  Cancel" } else { "⌘↩  Send" })
        .tab_index(-1)
        .child(text(label).font(TextStyle::new(12.5, 600.0)).color(ink));
    if primary {
        send = send.child(return_glyph(ink));
    }
    let send = send
        .on_press_tx(move |s: &mut App, tx| {
            s.ws.focus_pane(id);
            if busy {
                s.run(Command::Cancel, tx);
            } else {
                s.run(Command::Send, tx);
            }
        });
    let _ = s;
    row().key(format!("bar-{id}")).w_full().h(BAR).px(12.0).pt(4.0).gap(8.0).center_y().child(url_box).child(send)
}

/// The request bar's height.
const BAR: f32 = 48.0;

/// ↩, drawn (Inter has no glyph for it).
fn return_glyph(c: Color) -> El {
    let shape = rune::Shape::new().stroke(vec![[9.0, 2.0], [9.0, 6.5], [2.5, 6.5]], 1.4, c).stroke(vec![[5.0, 4.0], [2.5, 6.5], [5.0, 9.0]], 1.4, c);
    rune::canvas(shape).size(11.0, 11.0)
}

fn seg(key: String, label: String, on: bool, ui: &Ui, press: impl Fn(&mut App, &mut rune::Tx) + 'static) -> El {
    row()
        .key(key)
        .role("tab")
        .checked(on)
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(5.0)
        .fill(if on { ui.seg_on } else { ui.clear })
        .hover(ui.hover)
        .tab_index(-1)
        .cursor(Cursor::Pointer)
        .child(text(label).font(TextStyle::new(11.5, if on { 600.0 } else { 500.0 })).color(if on { ui.text } else { ui.muted }))
        .on_press_tx(press)
}

/// The editor section a pane shows: WebSockets have only headers.
fn shown_section(p: &Pane) -> Section {
    if p.kind() == Kind::WebSocket { Section::Headers } else { p.section }
}

fn editor_tabs(id: PaneId, p: &Pane, ui: &Ui) -> El {
    let section = shown_section(p);
    let ws = p.kind() == Kind::WebSocket;
    let n_headers = hitch_core::headers::enabled(&p.header_rows()).len();
    let headers_label = if n_headers > 0 { format!("Headers {n_headers}") } else { "Headers".to_string() };
    let mut r = row()
        .key(format!("etabs-{id}"))
        .w_full()
        .h(28.0)
        .px(12.0)
        .gap(2.0)
        .center_y()
        .children((!ws).then(|| seg(format!("tab-body-{id}"), "Body".into(), section == Section::Body, ui, move |s: &mut App, tx| {
            s.ws.focus_pane(id);
            s.run(Command::FocusBody, tx);
        })))
        .child(seg(format!("tab-headers-{id}"), headers_label, section == Section::Headers, ui, move |s: &mut App, tx| {
            s.ws.focus_pane(id);
            s.run(Command::FocusHeaders, tx);
        }))
        .child(el().grow(1.0));
    if section == Section::Body {
        r = r.child(body_hint(p, ui));
    } else if ws {
        r = r.child(text("Handshake headers").font(TextStyle::new(11.0, 500.0)).color(ui.faint));
    }
    r
}

/// What the body will go out as: JSON from a JS object, JSON, an error, or plain text.
fn body_hint(p: &Pane, ui: &Ui) -> El {
    let b = p.body.text.trim();
    if b.is_empty() || b.len() > 256 * 1024 {
        return el();
    }
    let (label, color) = if hitch_core::jsobj::is_strict_json(b) {
        ("JSON".to_string(), ui.faint)
    } else if matches!(b.chars().next(), Some('{' | '[')) {
        match hitch_core::jsobj::to_json(b) {
            Ok(_) => ("JS → JSON  ⇧⌘F".to_string(), ui.accent),
            Err(e) => (format!("{e}"), ui.danger),
        }
    } else {
        ("Text".to_string(), ui.faint)
    };
    text(label).font(TextStyle::new(11.0, 500.0)).color(color).truncate().shrink().min_w(0.0)
}

fn editor(id: PaneId, p: &Pane, ui: &Ui, vim_on: bool) -> El {
    if shown_section(p) == Section::Headers {
        return col()
            .key(format!("editor-{id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(12.0)
            .pt(4.0)
            .pb(10.0)
            .child(col().key(format!("editor-scroll-{id}")).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(header_table(id, p, ui, vim_on)));
    }
    let field = Field::Body;
    let edit = &p.body;
    let mut input = text_input(edit, mono(12.5))
        .key(App::field_key(id, field))
        .label("Body")
        .w_full()
        .color(ui.text)
        .caret(caret_in(p, field, vim_on, ui), ui.selection)
        .placeholder("{ key: 'value' }", ui.faint)
        .animate_edit_layout()
        .on_edit(move |s: &mut App| &mut s.pane_mut(id).body)
        .on_input_change(|s: &mut App, _| s.mark_dirty())
        .on_input_key(move |s: &mut App, ev, tx| crate::keys::editor_key(s, id, field, ev, tx));
    if edit.text.len() < 128 * 1024 && !edit.text.is_empty() {
        input = input.decorations(highlight("javascript", &edit.text, ui));
    }
    // The whole area is the editor: a click below the text puts the caret at its end.
    col()
        .key(format!("editor-{id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(12.0)
        .pt(4.0)
        .pb(10.0)
        .cursor(Cursor::Text)
        .on_press_tx(move |s: &mut App, tx| s.focus_cell(id, Field::Body, tx))
        .child(col().key(format!("editor-scroll-{id}")).w_full().grow(1.0).min_h(0.0).pt(6.0).scroll(ScrollSpec { stick_bottom: false }).child(input))
}

/// The header table: a switch, a name and a value per row, the last row blank for the next
/// header. A focused cell offers completions under its row.
fn header_table(id: PaneId, p: &Pane, ui: &Ui, vim_on: bool) -> El {
    let focused = p.focused_field();
    let mut table = col().key(format!("htable-{id}")).w_full().gap(3.0).pt(2.0);
    let n = p.headers.len();
    for (i, r) in p.headers.iter().enumerate() {
        let i16 = i as u16;
        let tail = i == n - 1 && r.is_blank();
        let ink = if r.on { ui.text } else { ui.faint };
        let cell = |f: Field, edit: &rune::TextEdit, placeholder: &str, grow: f32| -> El {
            let input = text_input(edit, mono(12.5))
                .key(App::field_key(id, f))
                .single_line()
                .label(if matches!(f, Field::HName(_)) { "Header name" } else { "Header value" })
                .grow(1.0)
                .min_w(0.0)
                .color(if matches!(f, Field::HValue(_)) && r.on { ui.sage } else { ink })
                .caret(caret_in(p, f, vim_on, ui), ui.selection)
                .placeholder(placeholder.to_string(), ui.faint)
                .on_edit(move |s: &mut App| s.pane_mut(id).edit_mut(f))
                .on_input_change(move |s: &mut App, tx| s.header_changed(id, f, tx))
                .on_input_paste(move |s: &mut App, content, tx| s.paste_headers(id, f, content.text(), tx))
                .on_input_key(move |s: &mut App, ev, tx| crate::keys::header_key(s, id, f, ev, tx));
            row()
                .key(format!("cell-{}", App::field_key(id, f)))
                .h(26.0)
                .px(8.0)
                .grow(grow)
                .min_w(0.0)
                .center_y()
                .radius(5.0)
                .fill(ui.field)
                .hover(ui.field.mix(ui.text, 0.04))
                .border(1.0, if focused == Some(f) { ui.accent.alpha(0.6) } else { ui.clear })
                .clip_rounded(5.0)
                .cursor(Cursor::Text)
                .child(row().grow(1.0).min_w(0.0).h_full().center_y().clip_rounded(0.0).child(input))
        };
        let check = el()
            .key(format!("hon-{id}-{i}"))
            .role("checkbox")
            .label("Send this header")
            .checked(r.on)
            .size(18.0, 18.0)
            .radius(4.0)
            .center()
            .hover(ui.hover)
            .tab_index(-1)
            .cursor(Cursor::Pointer)
            .opacity(if tail { 0.0 } else { 1.0 })
            .child(canvas_check(if r.on { ui.text } else { ui.faint.alpha(0.3) }))
            .on_press(move |s: &mut App| s.toggle_row(id, i));
        let remove = row()
            .key(format!("hdel-{id}-{i}"))
            .role("button")
            .label("Remove header")
            .size(20.0, 20.0)
            .radius(4.0)
            .center()
            .tab_index(-1)
            .hover(ui.hover)
            .group_opacity(0.0, if tail { 0.0 } else { 1.0 })
            .cursor(Cursor::Pointer)
            .child(text("×").font(TextStyle::new(13.0, 500.0)).color(ui.muted))
            .on_press_tx(move |s: &mut App, tx| s.remove_row(id, i, tx));
        table = table.child(
            row()
                .key(format!("hrow-{id}-{i}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .hover_group()
                .child(check)
                .child(cell(Field::HName(i16), &r.name, if tail { "Name" } else { "" }, 2.0))
                .child(cell(Field::HValue(i16), &r.value, if tail { "Value" } else { "" }, 3.0))
                .child(remove),
        );
    }
    table
}

/// The method picker: a small list under the method button, in the app's own look. Keys: ↑ ↓,
/// a letter to jump (p cycles POST, PUT, PATCH), ↩ to pick, esc to close.
fn method_menu(s: &App, ui: &Ui) -> Option<El> {
    let (pane, sel) = s.method_menu?;
    let current = s.pane(pane).map(|p| p.method.clone()).unwrap_or_default();
    let mut card = col()
        .key("method-menu")
        .role("listbox")
        .label("Method")
        .w(220.0)
        .padding(4.0)
        .gap(1.0)
        .radius(9.0)
        .fill(ui.popover)
        .border(1.0, ui.line)
        .shadow(8.0, 24.0, ui.shadow.alpha(0.45))
        .focusable(true)
        .no_focus_ring()
        .modal(true, |s: &mut App| s.method_menu = None)
        .on_key(|s: &mut App, ev, tx| s.method_menu_key(ev, tx))
        .anchored(format!("method-{pane}"), rune::Side::Bottom, rune::Align::Start, 4.0)
        .transition(Transition::opacity().combined(Transition::offset(0.0, -4.0)));
    for (i, m) in hitch_core::model::METHODS.iter().enumerate() {
        let what = match *m {
            "SSE" => "Server-Sent Events",
            "WS" => "WebSocket",
            _ => "",
        };
        let mut r = row()
            .key(format!("method-opt-{m}"))
            .role("option")
            .checked(i == sel)
            .h(26.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if i == sel { ui.selected } else { ui.clear })
            .hover(ui.hover)
            .tab_index(-1)
            .cursor(Cursor::Pointer)
            .child(text(m.to_string()).font(TextStyle::new(12.0, 700.0).mono()).color(ui.method(m)).w(58.0))
            .child(text(what).font(TextStyle::new(11.0, 450.0)).color(ui.faint).grow(1.0).shrink().min_w(0.0).truncate())
            .on_press_tx(move |s: &mut App, tx| s.choose_method(i, tx));
        if *m == current {
            r = r.child(canvas_check(ui.accent));
        }
        // HTTP methods, then the streaming kinds.
        if *m == "SSE" {
            card = card.child(el().h(1.0).w_full().my(3.0).fill(ui.line));
        }
        card = card.child(r);
    }
    Some(card)
}

/// Header completions for the focused cell, as an overlay under it at the cell's width (above
/// it when there's no room below), drawn over everything so no scroll view cuts it off.
fn suggestions_overlay(s: &App, cx: &mut Cx<App>, ui: &Ui) -> Option<El> {
    let id = s.focused();
    let p = s.cur();
    let f = p.focused_field().filter(|f| f.is_header())?;
    if !s.doc.vim_off && p.vim_mode(f) != hitch_core::vim::Mode::Insert {
        return None;
    }
    let list = p.suggestions(f);
    if list.is_empty() {
        return None;
    }
    let cell = format!("cell-{}", App::field_key(id, f));
    let width = cx.layout_size(&cell).map_or(240.0, |[w, _]| w);
    let typed = p.clone_text(f).to_ascii_lowercase();
    let sel = p.suggest_sel.min(list.len() - 1);
    let mut card = col()
        .key(format!("suggest-{id}"))
        .role("listbox")
        .w(width)
        .gap(1.0)
        .padding(3.0)
        .radius(7.0)
        .fill(ui.popover)
        .border(1.0, ui.line)
        .shadow(6.0, 18.0, ui.shadow.alpha(0.4))
        .anchored(cell, rune::Side::Bottom, rune::Align::Start, 4.0)
        .transition(Transition::opacity().combined(Transition::offset(0.0, -3.0)));
    for (n, item) in list.iter().enumerate() {
        // The part already typed, when it's a prefix, in the accent colour.
        let matched = if item.to_ascii_lowercase().starts_with(&typed) { typed.len().min(item.len()) } else { 0 };
        card = card.child(
            row()
                .key(format!("sugg-{id}-{n}"))
                .role("option")
                .checked(n == sel)
                .h(24.0)
                .px(8.0)
                .center_y()
                .radius(5.0)
                .fill(if n == sel { ui.selected } else { ui.clear })
                .hover(ui.hover)
                .cursor(Cursor::Pointer)
                .child(text(item.to_string()).font(mono(12.0)).color(ui.text).truncate().spans(vec![paint(0..matched, ui.accent)]))
                .on_press_tx(move |s: &mut App, tx| {
                    s.accept_suggestion(id, f, n, tx);
                }),
        );
    }
    Some(card.child(text("⇥ accept   ↑↓ ⌃N ⌃P choose   esc close").font(TextStyle::new(10.5, 500.0)).color(ui.faint).px(8.0).py(2.0)))
}

/// A check mark, drawn (no font has to supply it).
fn canvas_check(c: Color) -> El {
    rune::canvas(rune::Shape::new().stroke(vec![[3.0, 7.2], [5.8, 10.0], [11.0, 4.0]], 1.6, c)).size(14.0, 14.0)
}

pub fn highlight(lang: &str, src: &str, ui: &Ui) -> Vec<Span> {
    let ranges = rune_kit::syntax::highlight(Some(lang), src);
    ui.syntax().spans(&crate::theme::literals_apart(src, &ranges), 0)
}

// ---- response --------------------------------------------------------------------------------

fn fmt_ms(ms: f64) -> String {
    if ms < 1000.0 { format!("{ms:.0} ms") } else { format!("{:.2} s", ms / 1000.0) }
}

fn fmt_bytes(b: u64) -> String {
    match b {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

fn response_bar(id: PaneId, p: &Pane, ui: &Ui) -> El {
    let mut r = row().key(format!("rbar-{id}")).w_full().h(32.0).px(12.0).gap(10.0).center_y()
        .child(text("Response").font(TextStyle::new(12.5, 650.0)).color(ui.text))
        .child(el().grow(1.0));
    let meta = TextStyle::new(11.5, 500.0).mono();
    let stream = matches!(p.kind(), Kind::WebSocket | Kind::Sse);
    // Streams always say where they stand.
    let state = |word: &str, c: Color| text(word.to_string()).key(format!("conn-{id}")).font(meta).color(c);
    let Some(resp) = &p.resp else {
        return match p.kind() {
            Kind::WebSocket => r.child(state("Disconnected", ui.muted)),
            Kind::Sse => r.child(state("Not listening", ui.muted)),
            Kind::Http => r,
        };
    };
    if resp.streaming || (stream && p.req.is_some()) {
        let (word, c) = match (p.req.is_some(), resp.status.is_some(), resp.kind) {
            (true, false, Some(Kind::WebSocket)) => ("Connecting…", ui.muted),
            (true, false, _) => ("Connecting…", ui.muted),
            (true, true, Some(Kind::WebSocket)) => ("Connected", ui.sea),
            (true, true, _) => ("Listening", ui.sea),
            (false, _, _) if matches!(resp.outcome, Some(Outcome::Error(_))) => ("Failed", ui.danger),
            (false, _, _) => ("Disconnected", ui.muted),
        };
        let n = resp.lines.iter().filter(|l| l.kind != LineKind::Info).count() + resp.dropped_lines;
        if n > 0 {
            r = r.child(text(format!("{n} messages")).font(meta).color(ui.muted));
        }
        if c == ui.sea {
            r = r.child(el().size(6.0, 6.0).radius(3.0).fill(ui.sea));
        }
        r = r.child(state(word, c));
    } else if let Some((code, reason)) = &resp.status {
        r = r.child(text(format!("{code} {reason}")).key(format!("status-{id}")).font(TextStyle::new(11.5, 650.0).mono()).color(ui.status(*code)));
    } else if p.req.is_some() {
        r = r.child(text("Sending…").font(meta).color(ui.accent));
    } else if let Some(Outcome::Error(_)) = &resp.outcome {
        r = r.child(text("Failed").font(TextStyle::new(11.5, 650.0).mono()).color(ui.danger));
    } else if let Some(Outcome::Cancelled) = &resp.outcome {
        r = r.child(text("Cancelled").font(meta).color(ui.muted));
    }
    if !resp.streaming {
        if let Some(ms) = resp.total_ms.or(resp.head_ms) {
            r = r.child(text(fmt_ms(ms)).font(meta).color(ui.muted));
        }
        if resp.bytes > 0 {
            r = r.child(text(fmt_bytes(resp.bytes)).font(meta).color(ui.muted));
        }
    }
    if resp.status.is_some() {
        let view = p.resp_view;
        r = r
            .child(el().w(4.0))
            .child(seg(format!("rtab-body-{id}"), if resp.streaming { "Messages".into() } else { "Body".into() }, view == RespView::Body, ui, move |s: &mut App, _| {
                s.pane_mut(id).resp_view = RespView::Body;
            }))
            .child(seg(format!("rtab-headers-{id}"), format!("Headers {}", resp.headers.len()), view == RespView::Headers, ui, move |s: &mut App, _| {
                s.pane_mut(id).resp_view = RespView::Headers;
            }));
    }
    r
}

fn response_view(id: PaneId, p: &Pane, ui: &Ui, vim_on: bool) -> El {
    let area = col().key(format!("resp-area-{id}")).w_full().grow(1.0).min_h(0.0).pt(2.0);
    let Some(resp) = &p.resp else {
        return area.child(empty_state(p, ui));
    };
    if let Some(Outcome::Error(e)) = &resp.outcome
        && resp.status.is_none()
    {
        return area.px(12.0).py(8.0).child(
            col().gap(6.0)
                .child(text("Request failed").font(TextStyle::new(13.0, 600.0)).color(ui.danger))
                .child(text(e.clone()).font(mono(12.5)).color(ui.text).wrap().selectable(true)),
        );
    }
    if p.resp_view == RespView::Headers && resp.status.is_some() {
        let mut list = col().key(format!("resp-{id}")).w_full().px(12.0).py(4.0).gap(3.0).focusable(true).tab_index(-1);
        for (name, value) in &resp.headers {
            list = list.child(
                text(format!("{name}: {value}")).font(mono(12.0)).color(ui.text).wrap_anywhere().selectable(true)
                    .spans(vec![paint(0..name.len() + 1, ui.accent)]),
            );
        }
        return area.child(col().key(format!("resp-scroll-{id}")).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list));
    }
    if resp.streaming {
        return area.child(stream_view(id, p, resp, ui, vim_on));
    }
    if resp.raw.is_empty() && resp.outcome.is_some() {
        return area.px(12.0).child(text("Empty body").font(TextStyle::new(12.0, 450.0)).color(ui.faint));
    }
    let mut body = text(resp.shown.clone()).key(format!("resp-{id}")).font(mono(12.5)).color(ui.text).w_full().wrap_anywhere().selectable(true).focusable(true).tab_index(-1);
    if resp.is_json && resp.shown.len() < 512 * 1024 {
        body = body.spans(highlight("json", &resp.shown, ui));
    }
    let mut c = col().w_full().px(12.0).pb(10.0).gap(6.0).child(body);
    if resp.cut || resp.truncated {
        c = c.child(text(format!("Showing the first {} — ⌥⌘C copies all of it", fmt_bytes(resp.shown.len() as u64))).font(TextStyle::new(11.5, 500.0)).color(ui.warning));
    }
    area.child(col().key(format!("resp-scroll-{id}")).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(c))
}

fn stream_view(id: PaneId, p: &Pane, resp: &Resp, ui: &Ui, vim_on: bool) -> El {
    let mut list = col().key(format!("resp-{id}")).w_full().px(12.0).py(4.0).gap(4.0).focusable(true).tab_index(-1);
    if resp.dropped_lines > 0 {
        list = list.child(text(format!("{} older messages not shown", resp.dropped_lines)).font(TextStyle::new(11.0, 500.0)).color(ui.faint));
    }
    for (i, line) in resp.lines.iter().enumerate() {
        let (tag, color) = match &line.kind {
            LineKind::In => ("↓".to_string(), ui.success),
            LineKind::Out => ("↑".to_string(), ui.accent),
            LineKind::Event(name) => (name.clone(), ui.lilac),
            LineKind::Info => ("•".to_string(), ui.faint),
        };
        let shown = if line.kind == LineKind::Info { line.text.clone() } else { hitch_core::jsobj::pretty_json(&line.text).unwrap_or_else(|| line.text.clone()) };
        list = list.child(
            row().key(format!("line-{i}")).w_full().gap(8.0).items_start()
                .child(text(fmt_ms(line.at_ms)).font(TextStyle::new(10.5, 450.0).mono()).color(ui.faint).w(58.0))
                .child(text(tag).font(TextStyle::new(11.0, 650.0).mono()).color(color).min_w(14.0))
                .child(text(shown).font(mono(12.5)).color(if line.kind == LineKind::Info { ui.muted } else { ui.text }).grow(1.0).shrink().min_w(0.0).wrap_anywhere().selectable(true)),
        );
    }
    let mut c = col().w_full().grow(1.0).min_h(0.0).child(
        col().key(format!("resp-scroll-{id}")).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: true }).child(list),
    );
    if p.socket_open() {
        let msg = text_input(&p.message, mono(12.5))
            .key(App::field_key(id, Field::Message))
            .single_line()
            .label("Message")
            .grow(1.0)
            .min_w(0.0)
            .color(ui.text)
            .caret(caret_in(p, Field::Message, vim_on, ui), ui.selection)
            .placeholder("Message — ↩ sends ({ js: 'objects' } go as JSON)", ui.faint)
            .on_edit(move |s: &mut App| &mut s.pane_mut(id).message)
            .on_input_key(move |s: &mut App, ev, tx| crate::keys::field_key(s, ev, tx))
            .on_submit(move |s: &mut App, tx| {
                s.ws.focus_pane(id);
                s.pane_mut(id).last_field = Field::Message;
                s.run(Command::Send, tx);
            });
        c = c.child(
            row().key(format!("composer-{id}")).w_full().h(40.0).px(10.0).gap(6.0).center_y()
                .child(row().h(30.0).px(10.0).grow(1.0).min_w(0.0).center_y().radius(6.0).fill(ui.bg).border(1.0, if p.message.focused { ui.accent } else { ui.field_border }).child(msg)),
        );
    }
    c
}

fn empty_state(p: &Pane, ui: &Ui) -> El {
    let (keys, what) = match p.kind() {
        Kind::WebSocket => ("⌘↩", "to connect. Messages will appear here."),
        Kind::Sse => ("⌘↩", "to listen. Events will appear here."),
        Kind::Http => ("⌘↩", "to send. The response will appear here."),
    };
    row().key(format!("empty-{}", p.method)).w_full().px(12.0).pt(6.0).gap(6.0)
        .child(text(keys).font(TextStyle::new(12.0, 650.0)).color(ui.muted))
        .child(text(what).font(TextStyle::new(12.0, 450.0)).color(ui.faint).truncate().shrink().min_w(0.0))
}

// ---- status bar ------------------------------------------------------------------------------

fn status_bar(s: &App, ui: &Ui) -> El {
    let mut r = row().key("statusbar").w_full().h(24.0).px(12.0).gap(14.0).center_y().fill(ui.chrome);
    let style = TextStyle::new(11.0, 500.0);
    if let Some((msg, error, _)) = &s.flash {
        r = r.child(text(msg.clone()).key("flash").font(style).color(if *error { ui.danger } else { ui.text }).truncate().shrink().min_w(0.0));
    } else {
        for (cmd, label) in [(Command::CommandPalette, "Commands"), (Command::QuickOpen, "Open request"), (Command::SplitRight, "Split"), (Command::Send, "Send")] {
            r = r.child(
                row().gap(4.0).center_y()
                    .child(text(keymap::shortcut_label(cmd)).font(TextStyle::new(11.0, 650.0)).color(ui.text))
                    .child(text(label).font(style).color(ui.muted)),
            );
        }
    }
    r = r.child(el().grow(1.0));
    if !s.doc.vim_off
        && let Some(mode) = s.cur().vim_status()
    {
        let normal = !mode.starts_with("INSERT");
        r = r.child(
            row().key("vim-mode").h(17.0).px(6.0).center_y().radius(4.0)
                .fill(if normal { ui.accent.alpha(0.18) } else { ui.clear })
                .child(text(mode).font(TextStyle::new(10.5, 650.0).mono()).color(if normal { ui.accent } else { ui.faint })),
        );
    }
    if s.doc.insecure {
        r = r.child(text("Insecure TLS").key("insecure").font(TextStyle::new(11.0, 650.0)).color(ui.warning).help("Any TLS certificate is accepted. ⌘K → Toggle Insecure TLS"));
    }
    let tab = s.ws.tab();
    if tab.zoomed {
        r = r.child(text("Zoomed  ⇧⌘↩").font(style).color(ui.accent));
    }
    r
}

// ---- palette ---------------------------------------------------------------------------------

fn palette_view(s: &App, ui: &Ui) -> El {
    let Some(p) = &s.palette else { return el() };
    let items = s.palette_items();
    let placeholder = match p.mode {
        PaletteMode::Commands => "Type a command",
        PaletteMode::Open => "Open a request: tabs, saved, history",
        PaletteMode::Method => "Method",
    };
    let input = text_input(&p.query, TextStyle::new(14.0, 450.0))
        .key("palette-input")
        .single_line()
        .label(placeholder)
        .w_full()
        .color(ui.text)
        .caret(ui.text, ui.selection)
        .placeholder(placeholder, ui.faint)
        .on_edit(|s: &mut App| s.palette_query_mut())
        .on_input_change(|s: &mut App, _| {
            if let Some(p) = &mut s.palette {
                p.selected = 0;
            }
        })
        .on_input_key(|s: &mut App, ev, tx| crate::keys::palette_key(s, ev, tx))
        .on_submit(|s: &mut App, tx| s.palette_choose(None, tx));
    let selected = p.selected.min(items.len().saturating_sub(1));
    let mut list = col().key("palette-list").w_full().gap(1.0).role("listbox");
    if items.is_empty() {
        let empty = match p.mode {
            PaletteMode::Open if s.doc.saved.is_empty() && s.doc.history.is_empty() => "Nothing yet. Requests you send or save (⌘S) show up here.",
            _ => "No matches",
        };
        list = list.child(text(empty).font(TextStyle::new(12.5, 450.0)).color(ui.faint).px(10.0).py(8.0));
    }
    for (i, (item, title, detail, positions)) in items.iter().enumerate() {
        let on = i == selected;
        let spans: Vec<Span> = char_ranges(title, positions).into_iter().map(|r| paint(r, ui.accent)).collect();
        let lead = match item {
            Item::Pane(..) | Item::Saved(_) | Item::History(_) | Item::Method(_) => {
                let m = title.split(' ').next().unwrap_or("");
                Some(m.to_string())
            }
            Item::Command(_) => None,
        };
        let mut title_el = text(title.clone()).font(TextStyle::new(13.0, 500.0)).color(ui.text).truncate().shrink().min_w(0.0).spans(spans);
        if let Some(m) = &lead
            && hitch_core::model::METHODS.contains(&m.as_str())
        {
            let mut sp = vec![paint(0..m.len(), ui.method(m))];
            sp.extend(char_ranges(title, positions).into_iter().filter(|r| r.start >= m.len()).map(|r| paint(r, ui.accent)));
            title_el = text(title.clone()).font(TextStyle::new(13.0, 500.0).mono()).color(ui.text).truncate().shrink().min_w(0.0).spans(sp);
        }
        list = list.child(
            row()
                .key(format!("pal-{i}"))
                .role("option")
                .checked(on)
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(10.0)
                .center_y()
                .radius(6.0)
                .fill(if on { ui.selected } else { ui.clear })
                .hover(ui.hover)
                .cursor(Cursor::Pointer)
                .child(title_el)
                .child(el().grow(1.0))
                .child(text(detail.clone()).font(TextStyle::new(11.5, 500.0)).color(ui.faint).truncate().shrink().min_w(0.0).max_w(260.0))
                .on_press_tx(move |s: &mut App, tx| s.palette_choose(Some(i), tx)),
        );
    }
    let card = col()
        .key("palette")
        .role("dialog")
        .label("Command Palette")
        .w(600.0)
        .max_h(440.0)
        .mt(56.0)
        .padding(8.0)
        .gap(6.0)
        .radius(12.0)
        .fill(ui.popover)
        .border(1.0, ui.line)
        .shadow(12.0, 40.0, ui.shadow.alpha(0.45))
        .modal(true, |s: &mut App| s.palette = None)
        .child(row().h(36.0).px(8.0).center_y().radius(8.0).fill(ui.field).child(input))
        .child(col().key("palette-scroll").w_full().shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list));
    col().key("scrim").absolute(0.0, 0.0).w_full().h_full().items_center().fill(ui.scrim).child(card)
}

/// Turns char indices into byte ranges of `s`, merging runs.
fn char_ranges(s: &str, positions: &[usize]) -> Vec<std::ops::Range<usize>> {
    let offsets: Vec<(usize, char)> = s.char_indices().collect();
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for &p in positions {
        let Some(&(b, c)) = offsets.get(p) else { continue };
        let r = b..b + c.len_utf8();
        match out.last_mut() {
            Some(last) if last.end == r.start => last.end = r.end,
            _ => out.push(r),
        }
    }
    out
}
