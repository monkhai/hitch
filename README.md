# Hitch

A fast, keyboard-first replacement for Postman: HTTP, HTTPS, WebSockets and Server-Sent Events,
in tabs of split panes. Native macOS app built on [Rune](https://github.com/anomalyco/rune)
(GPU-rendered Rust UI) with the native menu bar, native pop-up menus and window chrome.

```sh
cargo run --release -p hitch
```

The look follows `styles/README.md`.

## Install

Download `Hitch-<version>.dmg` from [Releases](https://github.com/monkhai/hitch/releases/latest),
open it and drag Hitch to Applications. It needs macOS 13 or later on Apple Silicon.

## Packaging

- `scripts/bundle.sh` builds `target/release/Hitch.app` with the Paper Knot icon.
- `scripts/dmg.sh` turns it into `target/dist/Hitch-<version>.dmg`: the app beside an
  Applications link, with the knot as the volume icon.
- `scripts/release.sh` does both. `scripts/release.sh --publish` also uploads the DMG as
  GitHub release `v<version>`, and refuses unless the DMG is notarized.
- Signing is automatic. With a Developer ID Application certificate in the keychain, the app is
  signed with hardened runtime. With `hitch-notary` credentials stored
  (`xcrun notarytool store-credentials hitch-notary --apple-id … --team-id …`), the DMG is also
  notarized and stapled. Without either, the app is signed ad hoc.

## Requests

- **URL bar**: type a URL (`localhost:3000/users` gets `http://`), or start with a method:
  `post localhost:3000/users` sets POST. Paste a `curl …` command to import the whole request.
- **Method**: ⇧⌘M opens the native method menu. `SSE` listens for Server-Sent Events, `WS` opens a
  WebSocket (`ws://` / `wss://` URLs switch to it on their own). Plain requests whose response is
  `text/event-stream` stream as events too.
- **Body**: JSON, or a JavaScript object literal — `{ key: 'value', list: [1, 2,], // comments }`
  is sent as `{"key":"value","list":[1,2]}` with `Content-Type: application/json` (unless you set
  one). ⇧⌘F rewrites the body as pretty JSON. Anything that isn't `{…}`/`[…]` is sent as typed.
- **Headers**: one `Name: value` per line; `#` comments a line out.
- **WebSocket messages**: type in the composer, ↩ sends; JS objects go out as JSON.
- Insecure TLS (self-signed dev certs): ⌘K → *Toggle Insecure TLS*.

## Keys

| Keys | Does |
| --- | --- |
| ⌘↩ or ⌘R | Send / connect / listen |
| ⌘. | Cancel / disconnect |
| ⌘K, ⇧⌘P | Command palette |
| ⌘P | Open a request: open tabs, saved, history |
| ⌘S | Save request |
| ⌘T / ⌘W / ⇧⌘W | New tab / close pane / close tab |
| ⇧⌘R, or double-click a tab | Rename the tab (↩ keeps, esc cancels, an empty name goes back to the request's) |
| ⇧⌘] ⇧⌘[ (⌃⇥ ⌃⇧⇥) | Next / previous tab |
| ⇥ / ⇧⇥ | Next / previous field in the pane: method, URL, body or header cells, message (wraps; never leaves the pane). On the method: ↩ ␣ ↑↓ open the menu, a letter picks a method |
| ↑ ↓ or ⌃P ⌃N | Move through any list: command palette, quick open, method menu, header completions (on the method button they open its menu) |
| ⌘1 … ⌘8, ⌘9 | Tab n, last tab |
| ⌃⇧⌘← → | Move tab |
| ⌘D / ⇧⌘D | Split right / split down |
| ⌘] ⌘[ | Next / previous pane |
| ⌥⌘ ← → ↑ ↓ | Focus the pane in that direction |
| ⇧⌘↩ | Zoom pane |
| ⌘L / ⌘B / ⇧⌘H / ⌘J | Focus URL / body / headers / response |
| ⇧⌘J | Response body ↔ headers |
| ⇧⌘M | Change method |
| ⇧⌘F | Format body as JSON |
| ⇧⌘C / ⌥⌘C | Copy as cURL / copy response |

Every command is also in the menu bar and the ⌘K palette.

State (open tabs and panes, saved requests, history) lives in
`~/Library/Application Support/Hitch/hitch.json`, written off the UI thread.

## Layout

- `crates/hitch-core` — everything that isn't drawing: the pane tree and tabs
  (`pane.rs`, `workspace.rs`), keymap, fuzzy matching, the JS-object → JSON converter
  (`jsobj.rs`), cURL import/export, the SSE parser, the network engine (`net`, tokio + reqwest +
  tungstenite on a background thread) and the store.
- `crates/hitch` — the Rune app: state and commands (`state.rs`), view, keys, theme.

## Verification

```sh
cargo test --workspace                      # unit, property, model-check, UI and network tests
cd crates/hitch-core && cargo kani --exact --harness pane::proofs::toward_is_sound   # one proof at a time
```

- **Kani proofs** (bounded model checking with CBMC: every input within the bounds, not
  samples), run one at a time with `cargo kani --exact --harness <name>`:
  - pane sizing: split shares sum exactly to the space and differ by at most one, for any
    32-bit size (2, 3, 5 and 7-way splits);
  - ⌥⌘-arrow focus: the direction test is sound (always moves the way pressed) and complete
    (never stuck when a neighbour exists), with no overflow;
  - SSE: the line splitter is chunking-invariant (any split of any 6-byte stream, CRLF across
    chunks included) and matches the spec's line rules; `retry:` digits parse exactly;
  - JSON: string escaping is valid and round-trips for every char, surrogate pairs combine
    correctly, hex digits, decimal rendering (u16), error line/col consistency;
  - base64 matches a bitwise reference.

  Whole-parser and whole-pane-tree harnesses are in the code but too large for CBMC to finish;
  the exhaustive tests below cover those at larger bounds.
- **Exhaustive model check** (`tests/workspace_model.rs`): every reachable tab/pane/focus/zoom
  state up to 3 tabs and 5 panes, through every operation, checking invariants and per-operation
  contracts — all 121 pane-tree shapes.
- **Exhaustive JSON check**: all 3,368,421 strings up to length 5 over a 20-char alphabet.
- **Property tests** (proptest): JS-literal → JSON differentially against serde_json, idempotence
  and never-panic; SSE chunking invariance and agreement with a reference parser; cURL
  round-trips.
- **Integration tests** against real local servers: HTTP/1.1, HTTP/2, gzip, redirects, HTTPS with
  a self-signed cert (rejected by default, accepted when insecure), SSE, WebSocket echo, cancel
  and supersede.
- **UI tests** drive the real Rune runtime with keystrokes: splits, tabs, palette, quick open,
  cURL paste, body editing, and end-to-end sends through the UI to local servers.
