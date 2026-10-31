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
- Line charts are alpha masks drawn in Rust (`src/chart.rs`) and tinted by Slint: Slint 1.18.1's
  no-std `Path` doesn't compile.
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
