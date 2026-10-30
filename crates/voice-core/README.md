# voice-core

Pure Rust shared by the 7C firmware, its simulator and (later) the `xzl` gateway. No hardware,
UI toolkit or network code, so everything is tested on the host: `cargo test -p voice-core`.

| Module | Contract |
|---|---|
| `settings` | `Settings`: Wi-Fi networks, assistant endpoint and models, MCP servers, display, audio, time. Every field type validates itself (`Ssid`, `WifiPassword`, `BaseUrl`, `Percent`, `TzString`, …), so a `Settings` is valid however it was built. Stored as versioned JSON; `from_json` loads per section, so one invalid section falls back to its defaults (with a warning) instead of discarding the rest. Secrets are redacted from `Debug`. |
| `scene` | What the agent puts on the canvas: cards (spanning 1–4 columns) of widgets from a fixed vocabulary (clock, text, stat, list, table, progress, chart, countdown, icon, QR, button, toggle, slider). `Scene::parse` validates JSON and names the failing path (`cards[1].widgets[0].value: …`); caps: 8 cards, 40 widgets, 4 KB of text. `Scene::rows` packs cards into rows in reading order. |
| `display_text` | `sanitize` keeps text within the glyphs the firmware embeds (`EXTRA_GLYPHS` plus printable ASCII), substituting look-alikes and dropping emoji. The UI build embeds the same constant. |
| `portal` | Parsing for the Wi-Fi setup hotspot, which faces untrusted clients: `dns_answer` (bounded, single-question standard queries only), `parse_form` (1 KB, 8 fields), `wifi_qr_payload`. |
