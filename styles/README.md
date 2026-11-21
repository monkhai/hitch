# Hitch · Paper Knot

Hitch is a keyboard-first macOS client for HTTP, SSE, and WebSocket requests. The Paper Knot icon sets the tone: playful folded paper, quiet color, and one sharp flick. The workspace uses pine and warm paper as its base, with rose reserved for action and focus.

![Hitch workspace palette](Hitch-Workspace-Palette.png)

The preview is a design reference based on the split-pane workspace. Keep Hitch’s existing Rune layout and interactions, including top tabs, request and response panes, the status bar, and the keyboard-driven request picker.

## Icon

- [Hitch-Paper-Knot.png](Hitch-Paper-Knot.png) is the transparent 1024 × 1024 source image. Preserve its outer padding.
- [Hitch-Paper-Knot.icns](Hitch-Paper-Knot.icns) is the macOS bundle icon.

## Workspace colors

| Rune token or role | Dark | Light | Intent |
| --- | --- | --- | --- |
| `chrome`, `bg_dim` | `#10271F` | `#EEE8E0` | Ground the tab strip, status bar, and inactive split panes. |
| `bg` | `#172F26` | `#FAF6EF` | Give the active request and response workspace a clearer reading surface. |
| `tab_active`, `field`, `popover` | `#203A30` | `#E5DED4` | Lift the selected tab, inputs, code wells, and menus above the workspace. |
| `line`, `field_border` | `#3C584B` | `#CEC5B9` | Define split boundaries and field edges with quiet separation. |
| `text` | `#F7EEE7` | `#182C23` | Readable request content, labels, and editor punctuation. |
| `muted`, `faint` | `#B4C2B9` | `#4E6257` | Metadata, shortcuts, comments, and empty states. Use hierarchy through font size and weight where needed. |
| `accent` | `#E9A0A8` | `#9C3956` | Primary action, focused field border, caret, and active split-pane marker. |
| `accent_hover` | `#F2AFB7` | `#862D47` | Clear pointer feedback on a filled primary action. |
| `on_accent` | `#24161B` | `#FFF8F4` | Legible text and icons on filled rose controls. |
| Selected row | `#48333B` | `#F3DDE1` | Identify the highlighted result in the command palette, method menu, and autocomplete. |
| `hover`, `seg_on` | `#F7EEE7` at 7% / 11% | `#182C23` at 6% / 9% | Give hover and selected segments a local surface lift. |
| Text selection | `#E9A0A8` at 24% | `#9C3956` at 16% | Highlight selected text while keeping syntax colors readable. |
| `shadow`, `scrim`, `clear` | Black at 50% / 25% / 0% | Black at 18% / 8% / 0% | Ground overlays, dim the workspace behind them, and preserve transparent fills. |

## Protocol, status, and syntax

| Role | Dark | Light | Intent |
| --- | --- | --- | --- |
| GET · JSON keys · 3xx | `#A8C6E1` | `#285B83` | Rain blue for lookup, routing, and the structure of a payload. |
| POST · strings · 2xx | `#A9D4B2` | `#28643E` | Sage for successful responses and string values. |
| PUT · numbers · 4xx · warning | `#E7C58E` | `#7A520F` | Honey for numeric values and client-side attention. |
| PATCH · WS · booleans and null | `#CDBAF0` | `#644698` | Lilac for partial edits, WebSockets, and literal values. |
| DELETE · 5xx · errors | `#F2A288` | `#9A3C26` | Clay for destructive methods and failures. |
| SSE · 1xx · live stream accents | `#9DCFC8` | `#24625C` | Sea glass for streams and informational responses. |
| HEAD · OPTIONS · other methods | `#B4C2B9` | `#4E6257` | Neutral fallback for methods outside the main set. |

Keep method labels and status codes visible alongside their colors. Connecting, listening, disconnected, and failed states should have explicit labels. Preserve incoming and outgoing stream indicators.

## Applying the style in Rune

- In `crates/hitch/src/theme.rs`, map the workspace tokens into `Ui::new` and update `method_color` and `status_color`. Use the listed hex values as sRGB targets. Keep automatic light and dark appearance through `cx.system_dark()`.
- In `crates/hitch/src/view.rs`, keep rose on the focused pane marker, field focus, and primary Send, Listen, or Connect control. Give inactive panes quieter controls. Keep Vim caret and block cursor states visible.
- Give text selection and selected menu rows separate tokens. The current `ui.selection` is shared by both.
- Apply the syntax roles to JavaScript request bodies and JSON responses. The current `highlight` function derives its palette from Rune Kit’s neutral theme. Reuse its tokenization.
- Check both appearances in Hitch’s headless scenes. Inspect a focused split, the smallest supported window, the keyboard picker, header autocomplete, a successful JSON response, and WS/SSE states. Check focus, muted text, and syntax contrast on both their normal and selected surfaces.
