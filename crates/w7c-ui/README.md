# w7c-ui

The 7C's user interface: Slint components (`ui/*.slint`) and the controller that fills them
(`App`). The firmware and the desktop simulator (`../../sim`) both run it; they differ only in
the Slint platform and the `Backend` (what the UI asks of the device: backlight, volume,
settings storage, Wi-Fi setup, the web page's access code, talk/stop).

- Other threads send `UiEvent`s with `UiHandle::send`; everything else runs on the UI thread.
- `ui/theme.slint` holds the colour tokens (dark and light) and the type scale. Glyphs are
  pre-rendered at build time for the sizes in `build.rs` (`FONT_SIZES`) and the characters in
  `voice_core::display_text::EXTRA_GLYPHS`; keep text at those sizes.
- The canvas is a fixed hierarchy (row → card → widget) because Slint components can't recurse;
  `src/scene_view.rs` turns a `voice_core::scene::Scene` into its models.
- Charts, sparklines and gauges are RGBA images drawn in Rust (`src/chart.rs`): Slint 1.18.1's
  no-std `Path` doesn't compile. A chart is one image (grid, lines, area fill, bars, markers in
  the theme's colours, so the scene is redrawn when the theme changes); its text (axis numbers,
  x labels under their points, values, legend) is Slint `Text` at the positions
  `voice_core::scene::Chart::geometry` computes, so labels line up with what they label.
- Tables get their column widths from Rust (`scene_view::table_data`: each column as wide as its
  longest cell, filling the card), so every row lines up; figures align to the end by default.
- Chips wrap into rows in Rust (Slint has no wrapping layout). Text widths are estimated at
  0.55 em a character, as the stat's size fitting does.
- Colours: widgets carry a tone index that `Tones.pick` (`ui/theme.slint`) resolves against the
  theme, or a custom colour when the owner allows them (Settings → Display); otherwise
  `#rrggbb` is drawn as the nearest tone.

Widgets (`voice_core::scene::Widget`; the sim's `widgets-*` states show each):

| Widget | What it shows |
|---|---|
| `clock`, `text`, `stat`, `icon` | the time; text (sizes, `align`, `color`); a figure with unit, trend and an optional trend line (`points`); an icon with a label |
| `list`, `table` | items (checkable); key/value rows, or a grid with `columns` (header, per-column `align`), `striped` |
| `chart` | `line`, `area` or `bars`; `points` or up to 3 named `series`; `labels` under the points; `y_min`/`y_max`/`unit`; `grid`, `values`, `height` |
| `tiles`, `agenda` | equal columns (label, icon, value, detail), e.g. a week; events with time, end, detail and past/now/next |
| `gauge`, `progress`, `countdown` | a 270° ring; a bar; a timer counting down |
| `chips`, `divider` | wrapping tags; a line with an optional caption |
| `qr`, `button`, `toggle`, `slider` | a code; controls that say something or call a tool |

Cards take `span` (1–4 columns), `title` and `title_align`.
- Icons are Material Symbols (Apache 2.0); see `ui/icons/README.md`.
- Full screens over the canvas: notes (`ui/notes.slint`, `src/notes_view.rs`) and lists with
  reminders and live programs (`ui/lists.slint`, `src/lists_view.rs`: run now, pause or resume,
  delete with a second tap); the agent's own scenes go over both.
- The canvas shows the agent's scene, else a live program placed as the home screen, else the
  home scene with live programs' cards after its own (`UiEvent::LiveScene`, `Scene::compose`).
  Live scenes are never stored; taps resolve against what is shown.
  `ui/keyboard.slint` is an on-screen keyboard for list items and names (printable ASCII; Slint
  has no substrings, so backspace asks the controller). Long presses are a `TouchArea` plus a
  `Timer` (`HoldButton`).

Features: `mcu` (Slint without std, as on the device) or `desktop` (std and a winit window).

## Simulator

```sh
cargo run -p w7c-sim -- --list                     # named states
cargo run -p w7c-sim -- --screenshots /tmp/shots   # every state to PNG (headless)
cargo run -p w7c-sim -- --screenshots /tmp/shots home demo
cargo run -p w7c-sim --features window -- demo     # interactive window (needs libfontconfig-dev)
```

Screenshots go through the device's configuration (no-std Slint, software renderer, embedded
fonts, RGB565), so they match the panel pixel for pixel. In the window, the mouse is the touch
screen and the microphone button plays a scripted conversation. `cargo test -p w7c-sim` renders
every state.
