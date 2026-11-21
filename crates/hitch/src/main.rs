//! Hitch: a fast, keyboard-first HTTP, WebSocket and SSE client.

mod keys;
mod state;
mod theme;
mod view;

#[cfg(test)]
mod tests;

use hitch_core::keymap::{COMMANDS, Chord};
use rune::{App as RuneApp, AppSpec, MenuItem, Titlebar, Tx};
use state::App;

/// One native-menu action per command (`MenuItem` takes plain fns).
fn act<const N: usize>(s: &mut App, tx: &mut Tx) {
    s.run(COMMANDS[N].command, tx);
}

macro_rules! acts {
    ($($n:literal)*) => { [$(act::<$n> as fn(&mut App, &mut Tx)),*] };
}
const ACTIONS: [fn(&mut App, &mut Tx); 50] = acts!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49);
const _: () = assert!(ACTIONS.len() == COMMANDS.len(), "one action per command");

fn init() -> App {
    // Headless runs (snapshots, scripts) start clean and write nothing.
    let dir = if rune::tooling::headless_run().is_some() { None } else { Some(hitch_core::store::default_dir()) };
    App::load(dir)
}

fn setup(s: &mut App, waker: rune::Waker) {
    s.start_engine(waker);
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    s.now = now;
    let mut changed = s.drain_network();
    changed |= s.follow_text_focus();
    changed |= s.rename_follow_focus(tx);
    if let Some((_, _, until)) = s.flash {
        if now >= until {
            s.flash = None;
            changed = true;
        } else {
            tx.wake_at(until);
        }
    }
    s.save_if_dirty();
    changed
}

pub fn spec() -> AppSpec<App> {
    AppSpec {
        min_size: Some((520.0, 360.0)),
        families: ("Inter", "ui-monospace"),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(keys::window_key),
        scenes: &tests_scenes::SCENES,
        ..AppSpec::new("Hitch", (1180.0, 760.0), init, view::view)
    }
}

/// Named states for headless snapshots (`--scene`).
mod tests_scenes {
    use crate::state::App;
    use hitch_core::keymap::Command;

    fn fill(s: &mut App, method: &str, url: &str, body: &str) {
        let id = s.focused();
        let p = s.pane_mut(id);
        p.method = method.into();
        p.url.replace_text(url);
        p.body.replace_text(body);
    }

    fn with_tx(s: &mut App, f: impl FnOnce(&mut App, &mut rune::Tx)) {
        let mut tx = rune::Tx::default();
        f(s, &mut tx);
    }

    type Scene = (&'static str, fn(&mut App));

    pub static SCENES: [Scene; 4] = [
        ("request", |s| fill(s, "POST", "http://localhost:3000/users", "{\n  name: 'Ada',\n  tags: ['math', 'engines',],\n}")),
        ("split", |s| {
            fill(s, "GET", "https://api.github.com/repos/anomalyco/rune", "");
            with_tx(s, |s, tx| {
                s.run(Command::SplitRight, tx);
            });
            fill(s, "POST", "localhost:8080/events", "{ ok: true }");
            with_tx(s, |s, tx| {
                s.run(Command::SplitDown, tx);
            });
            fill(s, "WS", "ws://localhost:8080/socket", "");
            with_tx(s, |s, tx| {
                s.run(Command::NewTab, tx);
            });
            fill(s, "SSE", "http://localhost:8080/stream", "");
            with_tx(s, |s, tx| {
                s.run(Command::PrevTab, tx);
            });
        }),
        ("rename", |s| {
            fill(s, "GET", "https://api.github.com/repos/anomalyco/rune", "");
            with_tx(s, |s, tx| {
                s.run(Command::NewTab, tx);
            });
            fill(s, "POST", "localhost:8080/events", "");
            with_tx(s, |s, tx| {
                s.run(Command::RenameTab, tx);
            });
        }),
        ("palette", |s| {
            with_tx(s, |s, tx| {
                s.run(Command::CommandPalette, tx);
            });
        }),
    ];
}

/// The Paper Knot icon, for the Dock when Hitch runs outside its bundle (`cargo run`).
const ICON: &[u8] = include_bytes!("../../../styles/Hitch-Paper-Knot.icns");

fn main() {
    rune::prewarm_gpu();
    // A bundle's Info.plist already names the icon.
    let bundled = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"));
    if !bundled && let Err(e) = rune::set_app_icon(ICON) {
        eprintln!("hitch: {e}");
    }
    let mut app = RuneApp::new(spec()).titlebar(Titlebar::new(view::TITLEBAR)).standard_menus().on_close(|s: &mut App, _| s.flush())
        .on_quit(|s: &mut App, _| s.flush());
    for (i, info) in COMMANDS.iter().enumerate() {
        if info.menu.is_empty() {
            continue;
        }
        let mut item = MenuItem::new(info.title, ACTIONS[i]).id(info.title).menu(info.menu).keys_first();
        if let Some(k) = info.keys.first()
            && Chord::parse(k).is_some()
            && let Ok(shortcut) = k.parse()
        {
            item = item.key_equivalent(shortcut);
        }
        app = app.menu_item(item);
    }
    app.run();
}
