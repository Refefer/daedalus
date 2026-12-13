# w7c-ui

The 7C's user interface: Slint components (`ui/*.slint`) and the controller that fills them
(`App`). The firmware and the desktop simulator (`../../sim`) both run it; they differ only in
the Slint platform and the `Backend` (what the UI asks of the device: backlight, volume,
settings storage, Wi-Fi setup, the web page's access code, talk/stop). The microphone is a
`TalkButton` that reports only press and release; `app.rs` turns them into `Talk::Hold`,
`Tapped` or `Send` (a pure state machine with `TAP_MAX` = 0.4 s, tested), or a stop when it was
tapped while the assistant was active.

- Other threads send `UiEvent`s with `UiHandle::send`; everything else runs on the UI thread.
- `ui/theme.slint` holds the colour tokens (dark and light) and the type scale. Glyphs are
  pre-rendered at build time for the sizes in `build.rs` (`FONT_SIZES`) and the characters in
  `voice_core::display_text::EXTRA_GLYPHS`; keep text at those sizes.
- The canvas is a fixed hierarchy (card → widget) because Slint components can't recurse;
  `src/scene_view.rs` turns a `voice_core::scene::Scene` into its models. Cards are placed at
  the slot rectangles `voice_core::scene::layout` gives them (a 4 × 6 grid a screen, scrolling
  past it), and every widget is drawn at the height the layout measured, so a scene the layout
  accepts fits as drawn. `WidgetProbe` (`ui/canvas.slint`) lays one widget out by itself: the
  simulator's test compares its height with the layout's for every guide example.
- Charts, sparklines and gauges are images drawn in Rust (`src/chart.rs`): Slint 1.18.1's
  no-std `Path` doesn't compile, and Slint's runtime images are 3 or 4 bytes a pixel (no 16-bit
  format), so they're drawn as straight-alpha RGBA one strip at a time and flattened onto their
  card's colour as RGB. A chart's plot (grid, lines, area fill, bars, markers in the
  theme's colours, so the scene is redrawn when the theme changes) is drawn as strips of at most
  64 KB stacked top to bottom: a full-width plot is about 500 KB, more than the largest free block
  of PSRAM after a day, and Slint aborts when an image can't be allocated. So the strips are
  reserved as plain vectors first (`Canvas::try_striped`, which can fail; the chart then shows a
  note), and plots are drawn by `scene_view::plot_charts` 50 ms after their scene's cards
  (`PLOT_AFTER`), when the frame in between has freed the previous scene's plots. Its text (axis numbers,
  x labels under their points, values, legend) is Slint `Text` at the positions
  `voice_core::scene::Chart::geometry` computes, so labels line up with what they label.
- Tables get their column widths from Rust (`Table::column_widths`: each column as wide as its
  longest cell, filling the card, never narrower than its longest word), so every row lines up;
  cells wrap, and each row's height comes from the layout. Figures align to the end by default.
- Chips and a chart's legend wrap into rows in Rust (Slint has no wrapping layout). One-line
  widths (chips, legend names, axis numbers, x labels) come from `voice_core::scene::text_width`:
  Noto Sans's own character widths, each rounded to whole pixels as Slint's renderer does; the
  simulator's test checks them against Slint's. (A width guess of 0.55 em a character cut off
  wide units such as " mm" on the axis.) Wrapped text and the stat's size fitting still estimate
  0.55 em a character.
- Colours: widgets carry a tone index that `Tones.pick` (`ui/theme.slint`) resolves against the
  theme, or a custom colour when the owner allows them (Settings → Display); otherwise
  `#rrggbb` is drawn as the nearest tone.

Widgets (`voice_core::scene::Widget`; the sim's `widgets-*` states show each):

| Widget | What it shows |
|---|---|
| `clock`, `text`, `stat`, `icon` | the time; text (sizes, `align`, `color`); a figure with unit, trend and an optional trend line (`points`); an icon with a label |
| `list`, `table` | items (checkable); key/value rows, or a grid with `columns` (header, per-column `align`), `striped` |
| `chart` | `line`, `area` or `bars`; `points` or up to 5 named `series` (default colours accent, info, warn, danger, good; the legend wraps onto more rows); `labels` under the points; `y_min`/`y_max`/`y_step`/`unit`; `grid`, `values`, `height` |
| `tiles`, `agenda` | equal columns (label, icon, value, detail), e.g. a week, and pads to tap when the widget has an action; events with time, end, detail and past/now/next |
| `gauge`, `progress`, `countdown` | a 270° ring; a bar; a timer counting down |
| `chips`, `divider` | wrapping tags; a line with an optional caption |
| `qr`, `button`, `buttons`, `toggle`, `slider`, `stepper` | a code; controls that say something or call a tool (`buttons`: two to six side by side, each with its own action and `color`; `stepper`: − value +, for a number set exactly) |

Cards take `span` (1–4 columns), `rows` (1–24; unset: as tall as the widgets), `col` and `row`
(unset: the first free spot), `title` and `title_align`.
- Icons are Material Symbols (Apache 2.0); see `ui/icons/README.md`.
- Full screens over the canvas: notes (`ui/notes.slint`, `src/notes_view.rs`) and lists with
  reminders and live programs (`ui/lists.slint`, `src/lists_view.rs`: run now, pause or resume,
  delete with a second tap); the agent's own scenes go over both.
- The canvas shows the agent's scene, else a live program placed as the home screen, else the
  home scene with live programs' cards in the free slots around its own
  (`voice_core::live::on_screen`, `Scene::compose`).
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
screen and the microphone button plays a scripted conversation (on release, when held). `cargo test -p w7c-sim` renders
every state.
