//! The app driven headlessly through Rune's real runtime: keystrokes go through the same key
//! routing a window uses (focused field, then the window's `on_key`), and the view is built and
//! laid out every frame. The network tests talk to servers on 127.0.0.1.

use crate::state::{App, Field, PaletteMode, Section};
use hitch_core::model::Kind;
use rune::{Env, Key, KeyEvent, Mods, Runtime};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

const DT: f64 = 1.0 / 60.0;

fn rt() -> Runtime<App> {
    let env = Env { system_dark: true, scale: 2.0 };
    let mut rt = Runtime::new(App::load(None), crate::view::view, (1180.0, 760.0), env);
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::keys::window_key);
    rt.frame(0.0);
    rt.frame(DT);
    rt
}

fn mods(cmd: bool, shift: bool, alt: bool, ctrl: bool) -> Mods {
    Mods { shift, cmd, alt, ctrl, logo: cmd }
}

fn chord(rt: &mut Runtime<App>, c: char, shift: bool) {
    rt.key(KeyEvent { key: Key::Command(c), mods: mods(true, shift, false, false) });
    settle(rt);
}

fn key(rt: &mut Runtime<App>, key: Key, m: Mods) {
    rt.key(KeyEvent { key, mods: m });
    settle(rt);
}

fn typ(rt: &mut Runtime<App>, s: &str) {
    for ch in s.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(DT);
    }
    settle(rt);
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..3 {
        rt.frame(DT);
    }
}

fn panes(rt: &Runtime<App>) -> usize {
    rt.state.ws.tab().root.len()
}

#[test]
fn typing_lands_in_the_url_of_the_focused_pane() {
    let mut rt = rt();
    assert!(rt.state.cur().url.focused, "the URL field has the keyboard at launch");
    typ(&mut rt, "localhost:9/x");
    assert_eq!(rt.state.cur().url.text, "localhost:9/x");
}

#[test]
fn cmd_d_splits_right_and_shift_cmd_d_splits_down_and_focus_follows() {
    let mut rt = rt();
    typ(&mut rt, "first");
    chord(&mut rt, 'd', false);
    assert_eq!(panes(&rt), 2);
    assert!(rt.state.cur().url.focused, "the new pane's URL takes the keyboard");
    typ(&mut rt, "second");
    assert_eq!(rt.state.cur().url.text, "second");
    chord(&mut rt, 'd', true);
    assert_eq!(panes(&rt), 3);
    typ(&mut rt, "third");
    // ⌥⌘← goes back to the first pane, and typing goes there.
    key(&mut rt, Key::Left, mods(true, false, true, false));
    assert_eq!(rt.state.cur().url.text, "first");
    assert!(rt.state.cur().url.focused);
    // ⌘] cycles forward through reading order.
    chord(&mut rt, ']', false);
    assert_eq!(rt.state.cur().url.text, "second");
    chord(&mut rt, ']', false);
    assert_eq!(rt.state.cur().url.text, "third");
    // ⌘W closes the focused pane, and focus returns to its neighbour.
    chord(&mut rt, 'w', false);
    assert_eq!(panes(&rt), 2);
    assert_eq!(rt.state.cur().url.text, "second");
    rt.state.ws.check().unwrap();
    assert_eq!(rt.state.panes.len(), 2, "the pane map mirrors the workspace");
}

#[test]
fn tabs_with_cmd_t_braces_and_numbers() {
    let mut rt = rt();
    typ(&mut rt, "one");
    chord(&mut rt, 't', false);
    typ(&mut rt, "two");
    chord(&mut rt, 't', false);
    typ(&mut rt, "three");
    assert_eq!(rt.state.ws.tabs.len(), 3);
    // ⇧⌘[ as the layout reports it: '{' with Shift.
    chord(&mut rt, '{', true);
    assert_eq!(rt.state.cur().url.text, "two");
    chord(&mut rt, '}', true);
    assert_eq!(rt.state.cur().url.text, "three");
    chord(&mut rt, '1', false);
    assert_eq!(rt.state.cur().url.text, "one");
    assert!(rt.state.cur().url.focused, "switching tabs hands the keyboard to that tab's field");
    // ⌃⇥ cycles too.
    key(&mut rt, Key::Tab, mods(false, false, false, true));
    assert_eq!(rt.state.cur().url.text, "two");
    chord(&mut rt, 'W', true); // ⇧⌘W closes the tab
    assert_eq!(rt.state.ws.tabs.len(), 2);
}

#[test]
fn command_palette_finds_and_runs_a_command() {
    let mut rt = rt();
    chord(&mut rt, 'k', false);
    assert_eq!(rt.state.palette.as_ref().map(|p| p.mode), Some(PaletteMode::Commands));
    typ(&mut rt, "split down");
    let items = rt.state.palette_items();
    assert_eq!(items[0].1, "Split Down", "best match first: {:?}", items.iter().map(|i| &i.1).collect::<Vec<_>>());
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.palette.is_none());
    assert_eq!(panes(&rt), 2);
    // Arrow keys move the selection; Escape closes and returns focus to the URL.
    chord(&mut rt, 'k', false);
    key(&mut rt, Key::Down, Mods::default());
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.palette.as_ref().unwrap().selected, 2);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.palette.is_none());
    assert!(rt.state.cur().url.focused);
}

#[test]
fn save_then_quick_open_loads_it_in_a_new_tab() {
    let mut rt = rt();
    typ(&mut rt, "post api.test/users");
    assert_eq!(rt.state.cur().method, "POST", "a leading method sets the method");
    assert_eq!(rt.state.cur().url.text, "api.test/users");
    chord(&mut rt, 's', false);
    assert_eq!(rt.state.doc.saved.len(), 1);
    chord(&mut rt, 't', false);
    chord(&mut rt, 'p', false);
    typ(&mut rt, "users");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.cur().method, "POST");
    assert_eq!(rt.state.cur().url.text, "api.test/users");
    assert_eq!(rt.state.ws.tabs.len(), 2, "loaded into the blank tab, not another");
}

#[test]
fn pasting_a_curl_command_imports_it() {
    let mut rt = rt();
    rt.paste(r#"curl -X PUT 'https://api.test/items/1' -H 'Authorization: Bearer t' --data-raw '{"a":1}'"#);
    settle(&mut rt);
    let p = rt.state.cur();
    assert_eq!(p.method, "PUT");
    assert_eq!(p.url.text, "https://api.test/items/1");
    assert!(p.headers_text().contains("Authorization: Bearer t"), "{}", p.headers_text());
    assert!(p.body.text.contains("\"a\": 1"), "{}", p.body.text);
}

#[test]
fn body_editor_indents_and_formats_js_as_json() {
    let mut rt = rt();
    chord(&mut rt, 'b', false);
    assert!(rt.state.cur().body.focused);
    assert_eq!(rt.state.cur().section, Section::Body);
    typ(&mut rt, "{"); // pairs: {|}
    key(&mut rt, Key::Enter, Mods::default()); // opens the pair onto its own lines
    typ(&mut rt, "key: 'value',");
    assert_eq!(rt.state.cur().body.text, "{\n  key: 'value',\n}");
    chord(&mut rt, 'F', true); // ⇧⌘F
    assert_eq!(rt.state.cur().body.text, "{\n  \"key\": \"value\"\n}");
    // Headers editor.
    chord(&mut rt, 'H', true);
    assert!(rt.state.cur().headers[0].name.focused);
    assert_eq!(rt.state.cur().section, Section::Headers);
}

#[test]
fn a_websocket_url_switches_the_pane_to_a_socket() {
    let mut rt = rt();
    typ(&mut rt, "ws://localhost:1/s");
    assert_eq!(rt.state.cur().kind(), Kind::WebSocket);
    // ⌘B in a socket pane goes to its handshake headers, the only editor it has.
    chord(&mut rt, 'b', false);
    assert!(rt.state.cur().headers[0].name.focused);
    assert_eq!(rt.state.cur().last_field, Field::HName(0));
}

/// Serves one HTTP request on 127.0.0.1 with `response`, returning the port and the request
/// text it received.
fn one_shot(response: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        // Read the head, then Content-Length bytes of body.
        loop {
            let n = sock.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    break;
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
        sock.write_all(response.as_bytes()).unwrap();
        let _ = sock.flush();
    });
    (port, rx)
}

fn wait_until(rt: &mut Runtime<App>, what: &str, mut done: impl FnMut(&App) -> bool) {
    let start = Instant::now();
    while !done(&rt.state) {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(DT);
    }
    settle(rt);
}

fn with_engine(rt: &mut Runtime<App>) {
    rt.state.start_engine(std::sync::Arc::new(|| {}));
}

#[test]
fn sends_a_js_object_body_as_json_and_shows_the_response() {
    let (port, got) = one_shot("HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 25\r\nConnection: close\r\n\r\n{\"id\":7,\"tags\":[\"a\",\"b\"]}");
    let mut rt = rt();
    with_engine(&mut rt);
    typ(&mut rt, &format!("post 127.0.0.1:{port}/users"));
    chord(&mut rt, 'b', false);
    typ(&mut rt, "{ name: 'Ada', n: 1, }");
    key(&mut rt, Key::Enter, mods(true, false, false, false)); // ⌘↩ from the body editor
    wait_until(&mut rt, "a response", |s| s.cur().resp.as_ref().is_some_and(|r| r.outcome.is_some()));
    let req = got.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(req.starts_with("POST /users HTTP/1.1"), "{req}");
    assert!(req.to_ascii_lowercase().contains("content-type: application/json"), "{req}");
    assert!(req.ends_with(r#"{"name":"Ada","n":1}"#), "the JS object went out as JSON: {req}");
    let r = rt.state.cur().resp.as_ref().unwrap();
    assert_eq!(r.status, Some((201, "Created".to_string())));
    assert!(r.is_json);
    assert_eq!(r.shown, "{\n  \"id\": 7,\n  \"tags\": [\n    \"a\",\n    \"b\"\n  ]\n}");
    assert!(rt.state.cur().req.is_none());
    assert_eq!(rt.state.doc.history[0].status, Some(201), "history records the status");
    // The response body is on screen.
    assert!(rt.find(&format!("resp-{}", rt.state.focused())).is_some());
}

#[test]
fn listens_to_server_sent_events() {
    let (port, _got) = one_shot("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: greet\ndata: hello\n\ndata: {\"n\":1}\nid: 2\n\n");
    let mut rt = rt();
    with_engine(&mut rt);
    typ(&mut rt, &format!("sse 127.0.0.1:{port}/stream"));
    assert_eq!(rt.state.cur().method, "SSE");
    chord(&mut rt, 'r', false); // ⌘R sends too
    wait_until(&mut rt, "the stream to end", |s| s.cur().resp.as_ref().is_some_and(|r| r.outcome.is_some()));
    let r = rt.state.cur().resp.as_ref().unwrap();
    assert!(r.streaming);
    let events: Vec<_> = r.lines.iter().map(|l| (format!("{:?}", l.kind), l.text.clone())).collect();
    assert_eq!(events[0], ("Event(\"greet\")".to_string(), "hello".to_string()), "{events:?}");
    assert_eq!(events[1].0, "Event(\"message\")");
    assert!(events[1].1.starts_with("{\"n\":1}"), "{events:?}");
}

#[test]
fn connection_errors_show_in_the_pane() {
    // A port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut rt = rt();
    with_engine(&mut rt);
    typ(&mut rt, &format!("127.0.0.1:{port}"));
    chord(&mut rt, 'r', false);
    wait_until(&mut rt, "the failure", |s| s.cur().resp.as_ref().is_some_and(|r| r.outcome.is_some()));
    let r = rt.state.cur().resp.as_ref().unwrap();
    match &r.outcome {
        Some(hitch_core::net::Outcome::Error(e)) => assert!(e.to_lowercase().contains("refused"), "{e}"),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn every_command_runs_from_any_state_without_breaking_invariants() {
    use hitch_core::keymap::COMMANDS;
    let mut rt = rt();
    typ(&mut rt, "localhost:1/a");
    // Twice through every command (palette commands open and close), checking the workspace and
    // that the app's pane map matches it after each.
    for round in 0..2 {
        for info in COMMANDS {
            if matches!(info.command, hitch_core::keymap::Command::Send) {
                continue; // no engine here; covered by the network tests
            }
            rt.update(|s, tx| {
                s.run(info.command, tx);
            });
            settle(&mut rt);
            rt.state.ws.check().unwrap_or_else(|e| panic!("round {round} after {:?}: {e}", info.command));
            let mut live = rt.state.ws.all_panes();
            live.sort();
            let mut have: Vec<_> = rt.state.panes.keys().copied().collect();
            have.sort();
            assert_eq!(live, have, "pane map drifted after {:?}", info.command);
        }
    }
}

#[test]
fn the_session_survives_a_relaunch() {
    let dir = std::env::temp_dir().join(format!("hitch-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let env = Env { system_dark: true, scale: 2.0 };
        let mut rt = Runtime::new(App::load(Some(dir.clone())), crate::view::view, (1180.0, 760.0), env);
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::keys::window_key);
        rt.frame(0.0);
        typ(&mut rt, "put api.test/a");
        chord(&mut rt, 'd', false);
        typ(&mut rt, "api.test/b");
        chord(&mut rt, 't', false);
        typ(&mut rt, "sse api.test/c");
        rt.state.flush();
    }
    let app = App::load(Some(dir.clone()));
    app.ws.check().unwrap();
    assert_eq!(app.ws.tabs.len(), 2);
    assert_eq!(app.ws.active, 1);
    let urls: Vec<(String, String)> = app.ws.all_panes().iter().map(|p| (app.panes[p].method.clone(), app.panes[p].url.text.clone())).collect();
    assert_eq!(urls, vec![("PUT".into(), "api.test/a".into()), ("GET".into(), "api.test/b".into()), ("SSE".into(), "api.test/c".into())]);
    assert_eq!(app.ws.tabs[0].root.len(), 2, "the split comes back");
    let _ = std::fs::remove_dir_all(&dir);
}

fn esc(rt: &mut Runtime<App>) {
    key(rt, Key::Escape, Mods::default());
}

#[test]
fn vim_normal_mode_in_the_url_field() {
    let mut rt = rt();
    typ(&mut rt, "localhost:1/users");
    esc(&mut rt);
    assert_eq!(rt.state.cur().vim_status().as_deref(), Some("NORMAL"));
    typ(&mut rt, "x"); // deletes the last char instead of typing
    assert_eq!(rt.state.cur().url.text, "localhost:1/user");
    typ(&mut rt, "0dw"); // delete the first word
    assert_eq!(rt.state.cur().url.text, ":1/user");
    typ(&mut rt, "u"); // undo, through the field's own history
    assert_eq!(rt.state.cur().url.text, "localhost:1/user");
    typ(&mut rt, "A");
    assert_eq!(rt.state.cur().vim_status().as_deref(), Some("INSERT"));
    typ(&mut rt, "s");
    assert_eq!(rt.state.cur().url.text, "localhost:1/users");
}

#[test]
fn vim_change_inside_quotes_in_the_body() {
    let mut rt = rt();
    chord(&mut rt, 'b', false);
    typ(&mut rt, "{\"k\": \"old\"}");
    esc(&mut rt);
    typ(&mut rt, "0fo");
    typ(&mut rt, "ci\"");
    assert_eq!(rt.state.cur().vim_status().as_deref(), Some("INSERT"));
    typ(&mut rt, "new");
    esc(&mut rt);
    assert_eq!(rt.state.cur().body.text, "{\"k\": \"new\"}");
    // App chords still work from normal mode.
    chord(&mut rt, 'd', false);
    assert_eq!(panes(&rt), 2);
}

#[test]
fn vim_normal_enter_in_the_url_sends() {
    let mut rt = rt();
    typ(&mut rt, "localhost:1/x");
    esc(&mut rt);
    key(&mut rt, Key::Enter, Mods::default());
    // No engine in this runtime: the send is attempted and says so.
    assert!(rt.state.flash.as_ref().is_some_and(|f| f.0.contains("engine")), "{:?}", rt.state.flash);
}

#[test]
fn vim_can_be_turned_off() {
    let mut rt = rt();
    rt.update(|s, tx| {
        s.run(hitch_core::keymap::Command::ToggleVim, tx);
    });
    settle(&mut rt);
    typ(&mut rt, "ab");
    esc(&mut rt);
    let p = rt.state.cur();
    assert_eq!(p.vim_mode(Field::Url), hitch_core::vim::Mode::Insert, "with vim off, Escape never enters normal mode");
    assert_eq!(p.url.text, "ab");
}

fn tab_key(rt: &mut Runtime<App>) {
    key(rt, Key::Tab, Mods::default());
}

#[test]
fn header_table_completes_names_and_values_from_the_keyboard() {
    let mut rt = rt();
    chord(&mut rt, 'H', true);
    typ(&mut rt, "cont");
    assert_eq!(rt.state.cur().suggestions(Field::HName(0))[0], "Content-Type");
    assert!(rt.find("suggest-1").is_some(), "the list shows");
    tab_key(&mut rt); // takes Content-Type and moves to the value
    let p = rt.state.cur();
    assert_eq!(p.headers[0].name.text, "Content-Type");
    assert!(p.headers[0].value.focused);
    typ(&mut rt, "text");
    tab_key(&mut rt);
    assert_eq!(rt.state.cur().headers[0].value.text, "text/plain");
    // ↩ goes to the next row's name, which the table grew for it.
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.cur().headers[1].name.focused);
    // Typing "Name:" jumps to the value.
    typ(&mut rt, "X-Trace:");
    let p = rt.state.cur();
    assert_eq!(p.headers[1].name.text, "X-Trace");
    assert!(p.headers[1].value.focused);
    typ(&mut rt, "abc");
    assert_eq!(rt.state.cur().headers_text(), "Content-Type: text/plain\nX-Trace: abc");
    assert_eq!(rt.state.cur().headers.len(), 3, "always one blank row at the end");
    // The request sends them.
    rt.state.pane_mut(rt.state.focused()).url.replace_text("localhost:1");
    let spec = rt.state.spec().unwrap();
    assert_eq!(spec.headers, vec![("Content-Type".into(), "text/plain".into()), ("X-Trace".into(), "abc".into())]);
}

#[test]
fn header_rows_switch_off_paste_in_and_delete() {
    let mut rt = rt();
    chord(&mut rt, 'H', true);
    rt.paste("Accept: */*\nX-A: 1\nX-B: 2");
    settle(&mut rt);
    let p = rt.state.cur();
    assert_eq!(p.headers_text(), "Accept: */*\nX-A: 1\nX-B: 2", "pasted lines become rows");
    // Switch the middle row off: it stays in the table, unsent.
    let id = rt.state.focused();
    rt.state.toggle_row(id, 1);
    rt.state.pane_mut(id).url.replace_text("localhost:1");
    assert_eq!(rt.state.spec().unwrap().headers.len(), 2);
    assert!(rt.state.cur().headers_text().contains("# X-A: 1"));
    // ⌫ in an empty row's name removes it and goes up a row.
    rt.update(|s, tx| s.focus_cell(id, Field::HName(3), tx));
    settle(&mut rt);
    key(&mut rt, Key::Backspace, Mods::default());
    let p = rt.state.cur();
    assert_eq!(p.headers.len(), 4, "the blank row comes back");
    assert!(p.headers[2].value.focused);
}

#[test]
fn vim_normal_mode_draws_a_block_cursor() {
    let mut rt = rt();
    typ(&mut rt, "abc");
    assert!(rt.find("vim-block").is_none(), "insert mode: the thin caret");
    esc(&mut rt);
    let block = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("vim-block")).expect("a block cursor in normal mode");
    let [_, _, w, h] = block.rect;
    assert!((w - 7.8).abs() < 0.01 && h > 10.0, "one character wide: {w}x{h}");
    typ(&mut rt, "i");
    assert!(rt.find("vim-block").is_none());
}

#[test]
fn a_click_anywhere_in_the_body_area_focuses_the_editor() {
    let mut rt = rt();
    rt.update(|s, tx| {
        s.run(hitch_core::keymap::Command::FocusBody, tx);
    });
    settle(&mut rt);
    typ(&mut rt, "{ a: 1 }");
    chord(&mut rt, 'l', false);
    assert!(rt.state.cur().url.focused);
    let id = rt.state.focused();
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(format!("editor-{id}").as_str())).unwrap().rect;
    // Well below the one line of text.
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] - 10.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    let p = rt.state.cur();
    assert!(p.body.focused, "the body editor has the keyboard");
    assert_eq!(p.body.focus, p.body.text.len(), "caret at the end");
}

#[test]
fn brackets_and_quotes_pair_in_the_body() {
    let mut rt = rt();
    chord(&mut rt, 'b', false);
    typ(&mut rt, "{\"k\": [1, \"x\"]}"); // typed closers step over the paired ones
    assert_eq!(rt.state.cur().body.text, "{\"k\": [1, \"x\"]}");
    let p = rt.state.cur();
    assert_eq!(p.body.focus, p.body.text.len());
    // ⌫ between an empty pair removes both halves.
    typ(&mut rt, " (");
    assert!(rt.state.cur().body.text.ends_with(" ()"));
    key(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.cur().body.text, "{\"k\": [1, \"x\"]} ");
    // No pairing after a letter: an apostrophe stays one.
    typ(&mut rt, "don't");
    assert!(rt.state.cur().body.text.ends_with("don't"));
}

#[test]
fn tab_moves_focus_out_of_a_normal_mode_field() {
    let mut rt = rt();
    typ(&mut rt, "localhost:1");
    esc(&mut rt);
    assert_eq!(rt.state.cur().vim_status().as_deref(), Some("NORMAL"));
    key(&mut rt, Key::Tab, Mods::default());
    assert!(!rt.state.cur().url.focused, "Tab moved focus on");
    assert_eq!(rt.state.cur().url.text, "localhost:1", "and didn't edit");
}

#[test]
fn taking_a_header_value_suggestion_stays_in_the_cell() {
    let mut rt = rt();
    chord(&mut rt, 'H', true);
    typ(&mut rt, "Authorization:");
    tab_key(&mut rt); // "Bearer "
    let p = rt.state.cur();
    assert_eq!(p.headers[0].value.text, "Bearer ");
    assert!(p.headers[0].value.focused, "still in the value");
    assert!(p.suggestions(Field::HValue(0)).is_empty(), "the list closed");
    typ(&mut rt, "tok");
    assert_eq!(rt.state.cur().headers[0].value.text, "Bearer tok");
    key(&mut rt, Key::Enter, Mods::default()); // now ↩ moves on
    assert!(rt.state.cur().headers[1].name.focused);
}

#[test]
fn the_method_menu_is_keyboard_driven() {
    let mut rt = rt();
    chord(&mut rt, 'M', true); // ⇧⌘M
    assert!(rt.state.method_menu.is_some());
    assert!(rt.find("method-menu").is_some(), "the menu shows");
    typ(&mut rt, "p"); // POST
    typ(&mut rt, "p"); // PUT
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.method_menu.is_none());
    assert_eq!(rt.state.cur().method, "PUT");
    assert!(rt.state.cur().url.focused, "focus goes back to the field");
    // Arrows and Escape.
    chord(&mut rt, 'M', true);
    key(&mut rt, Key::Down, Mods::default());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.method_menu.is_none());
    assert_eq!(rt.state.cur().method, "PUT", "esc changes nothing");
}

#[test]
fn panes_resize_from_the_keyboard_and_by_dragging() {
    let mut rt = rt();
    chord(&mut rt, 'd', false);
    let w = |rt: &Runtime<App>| rt.state.ws.tab().root.weights_at(&[]).unwrap();
    assert_eq!(w(&rt)[0], w(&rt)[1]);
    // ⌃⌘← on the right pane moves the divider left: it grows.
    key(&mut rt, Key::Left, mods(true, false, false, true));
    assert!(w(&rt)[1] > w(&rt)[0], "{:?}", w(&rt));
    key(&mut rt, Key::Text("=".into()), mods(true, false, false, true));
    rt.update(|s, tx| {
        s.run(hitch_core::keymap::Command::EqualizePanes, tx);
    });
    settle(&mut rt);
    assert_eq!(w(&rt)[0], w(&rt)[1]);
    // Drag the divider 118 points right (a tenth of the window).
    let (x, y) = rt.find("divider--0").expect("a divider handle");
    rt.pointer_down(x, y);
    for i in 1..=10 {
        rt.pointer_move(x + 11.8 * i as f32, y);
        rt.frame(DT);
    }
    rt.pointer_up(x + 118.0, y);
    settle(&mut rt);
    let ws = w(&rt);
    let left = f64::from(ws[0]) / f64::from(ws[0] + ws[1]);
    assert!((left - 0.6).abs() < 0.01, "left pane now about 60%: {left}");
    rt.state.ws.check().unwrap();
}

#[test]
fn the_response_section_resizes() {
    let mut rt = rt();
    let id = rt.state.focused();
    let before = rt.state.cur().resp_share;
    let (x, y) = rt.find(&format!("resp-divider-{id}")).unwrap();
    rt.pointer_down(x, y);
    for i in 1..=8 {
        rt.pointer_move(x, y - 10.0 * i as f32);
        rt.frame(DT);
    }
    rt.pointer_up(x, y - 80.0);
    settle(&mut rt);
    let after = rt.state.cur().resp_share;
    assert!(after > before + 0.05, "dragging up grows the response: {before} → {after}");
    let h = |k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).unwrap().rect[3];
    assert!(h(&format!("response-{id}")) > h(&format!("request-{id}")));
}

#[test]
fn tab_never_leaves_the_pane() {
    let mut rt = rt();
    chord(&mut rt, 'd', false); // two panes; the right one has focus
    let right = rt.state.focused();
    typ(&mut rt, "a");
    for _ in 0..6 {
        key(&mut rt, Key::Tab, Mods::default());
        assert_eq!(rt.state.focused(), right, "Tab stayed in the pane");
        assert!(rt.state.cur().focused_field().is_some() || rt.state.method_focus == Some(right), "and on a field or the method");
    }
    // URL ⇥ body; in the body (insert mode) ⇥ indents; ⇧⇥ goes back.
    chord(&mut rt, 'l', false);
    key(&mut rt, Key::Tab, Mods::default());
    assert!(rt.state.cur().body.focused);
    let before = rt.state.cur().body.text.len();
    key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(rt.state.cur().body.text.len(), before + 2, "Tab indents in the body");
    key(&mut rt, Key::Tab, mods(false, true, false, false));
    assert!(rt.state.cur().url.focused);
    // In headers, Tab walks the cells and wraps to the URL.
    chord(&mut rt, 'H', true);
    key(&mut rt, Key::Tab, Mods::default());
    assert!(rt.state.cur().headers[0].value.focused);
    key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(rt.state.method_focus, Some(right), "wraps to the method, within the pane");
    key(&mut rt, Key::Tab, Mods::default());
    assert!(rt.state.cur().url.focused);
    assert_eq!(rt.state.focused(), right);
}

#[test]
fn tab_reaches_the_method_button_and_its_keys_work() {
    let mut rt = rt();
    let id = rt.state.focused();
    // ⇧⇥ from the URL lands on the method button.
    key(&mut rt, Key::Tab, mods(false, true, false, false));
    assert_eq!(rt.state.method_focus, Some(id));
    assert!(rt.state.cur().focused_field().is_none(), "no text field has the keys");
    // Typing doesn't go into the URL; a letter picks the next method with it.
    typ(&mut rt, "p");
    assert_eq!(rt.state.cur().method, "POST");
    typ(&mut rt, "p");
    assert_eq!(rt.state.cur().method, "PUT");
    assert_eq!(rt.state.cur().url.text, "");
    // ↩ opens the menu; picking returns the keys to the button.
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.method_menu.is_some());
    key(&mut rt, Key::Down, Mods::default());
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.method_menu.is_none());
    assert_eq!(rt.state.cur().method, "PATCH");
    assert_eq!(rt.state.method_focus, Some(id), "back on the button");
    // ⇥ goes on to the URL.
    key(&mut rt, Key::Tab, Mods::default());
    assert!(rt.state.cur().url.focused);
    assert_eq!(rt.state.method_focus, None);
    typ(&mut rt, "x");
    assert_eq!(rt.state.cur().url.text, "x");
}

fn tab_label(rt: &Runtime<App>, i: usize) -> String {
    rt.state.tab_title(i)
}

#[test]
fn shift_cmd_r_renames_the_tab_and_enter_keeps_it() {
    let mut rt = rt();
    typ(&mut rt, "https://api.x.dev/users");
    assert_eq!(tab_label(&rt, 0), "/users", "named after the request until renamed");
    chord(&mut rt, 'R', true);
    assert!(rt.state.rename.is_some());
    assert!(rt.state.rename.as_ref().unwrap().edit.focused, "the name field has the keys");
    // The old name is selected, so typing replaces it.
    typ(&mut rt, "Users API");
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.rename.is_none());
    assert_eq!(rt.state.ws.tab().name, "Users API");
    assert_eq!(tab_label(&rt, 0), "Users API");
    assert!(rt.state.cur().url.focused, "the keys go back to the pane");
    assert_eq!(rt.state.cur().url.text, "https://api.x.dev/users", "nothing typed into the URL");
    // The name stays when the request changes.
    typ(&mut rt, "/v2");
    assert_eq!(tab_label(&rt, 0), "Users API");
}

#[test]
fn esc_cancels_a_rename_and_a_blank_name_gives_back_the_automatic_one() {
    let mut rt = rt();
    typ(&mut rt, "localhost:9/a");
    chord(&mut rt, 'R', true);
    typ(&mut rt, "Nope");
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.rename.is_none());
    assert_eq!(tab_label(&rt, 0), "/a");
    chord(&mut rt, 'R', true);
    typ(&mut rt, "Named");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(tab_label(&rt, 0), "Named");
    chord(&mut rt, 'R', true);
    key(&mut rt, Key::Backspace, Mods::default());
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.ws.tab().name, "");
    assert_eq!(tab_label(&rt, 0), "/a");
}

#[test]
fn double_clicking_a_tab_renames_it_and_clicking_away_keeps_the_name() {
    let mut rt = rt();
    chord(&mut rt, 't', false);
    let (x, y) = rt.find("tab-0").expect("first tab");
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(DT);
    }
    settle(&mut rt);
    let r = rt.state.rename.as_ref().expect("renaming");
    assert_eq!(r.tab, rt.state.ws.tabs[0].id, "the tab that was double-clicked");
    typ(&mut rt, "Auth");
    // Click into the body: the name is kept.
    let (bx, by) = rt.find(&format!("editor-{}", rt.state.focused())).expect("editor");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    settle(&mut rt);
    assert!(rt.state.rename.is_none());
    assert_eq!(rt.state.ws.tabs[0].name, "Auth");
}

#[test]
fn cmd_chords_while_renaming_keep_the_name_then_run() {
    let mut rt = rt();
    chord(&mut rt, 'R', true);
    typ(&mut rt, "First");
    chord(&mut rt, 't', false);
    assert_eq!(rt.state.ws.tabs.len(), 2);
    assert_eq!(rt.state.ws.tabs[0].name, "First");
    assert!(rt.state.rename.is_none());
}

/// ⌃`c`, as macOS may deliver it: typed text with Control, or a command key.
fn ctrl(rt: &mut Runtime<App>, c: char, as_command: bool) {
    let key = if as_command { Key::Command(c) } else { Key::Text(c.to_string()) };
    rt.key(KeyEvent { key, mods: mods(false, false, false, true) });
    settle(rt);
}

#[test]
fn ctrl_n_and_ctrl_p_move_through_every_list() {
    for as_command in [false, true] {
        let mut rt = rt();
        // The command palette.
        chord(&mut rt, 'k', false);
        ctrl(&mut rt, 'n', as_command);
        ctrl(&mut rt, 'n', as_command);
        ctrl(&mut rt, 'p', as_command);
        assert_eq!(rt.state.palette.as_ref().unwrap().selected, 1, "palette (command form: {as_command})");
        key(&mut rt, Key::Escape, Mods::default());
        assert_eq!(rt.state.cur().url.text, "", "nothing typed into the URL");

        // The method menu: GET is row 0; ⌃P wraps to the last row.
        chord(&mut rt, 'M', true);
        let menu_sel = |rt: &Runtime<App>| rt.state.method_menu.map(|(_, i)| i);
        assert_eq!(menu_sel(&rt), Some(0));
        ctrl(&mut rt, 'n', as_command);
        assert_eq!(menu_sel(&rt), Some(1));
        ctrl(&mut rt, 'p', as_command);
        ctrl(&mut rt, 'p', as_command);
        assert_eq!(menu_sel(&rt), Some(hitch_core::model::METHODS.len() - 1));
        key(&mut rt, Key::Escape, Mods::default());

        // The method button: ⌃N opens its menu.
        key(&mut rt, Key::Tab, mods(false, true, false, false));
        assert!(rt.state.method_focus.is_some());
        ctrl(&mut rt, 'n', as_command);
        assert!(rt.state.method_menu.is_some(), "⌃N on the method button opens the menu");
        key(&mut rt, Key::Escape, Mods::default());

        // Header completions.
        chord(&mut rt, 'H', true);
        typ(&mut rt, "a");
        let n = rt.state.cur().suggestions(Field::HName(0)).len();
        assert!(n > 2, "a few completions for 'a'");
        ctrl(&mut rt, 'n', as_command);
        ctrl(&mut rt, 'n', as_command);
        assert_eq!(rt.state.cur().suggest_sel, 2);
        ctrl(&mut rt, 'p', as_command);
        assert_eq!(rt.state.cur().suggest_sel, 1);
        let want = rt.state.cur().suggestions(Field::HName(0))[1].to_string();
        key(&mut rt, Key::Enter, Mods::default());
        assert_eq!(rt.state.cur().headers[0].name.text, want);
    }
}
