# voice-core

Pure Rust shared by the 7C firmware, its simulator and (later) the `xzl` gateway. No hardware,
UI toolkit or network code, so everything is tested on the host: `cargo test -p voice-core`.

| Module | Contract |
|---|---|
| `settings` | `Settings`: Wi-Fi networks, assistant endpoint and models, MCP servers, display, audio, time, web page, recording (including transcription `Corrections`: whole-word, case-insensitive, idempotent). Every field type validates itself (`Ssid`, `WifiPassword`, `BaseUrl`, `Percent`, `TzString`, …), so a `Settings` is valid however it was built. Stored as versioned JSON; `from_json` loads per section, so one invalid section falls back to its defaults (with a warning) instead of discarding the rest. Secrets are redacted from `Debug`. |
| `settings_web`, `web` | The web page's view of settings: secrets masked (`****`) on the way out and kept when posted back, the schema the page builds its form from (a test checks it covers every field), strict parsing that names the failing path; the access `Token` (constant-time compare), bearer headers, `RecordingId` (safe in paths), `Range` headers. |
| `scene` | (Also `update` by widget id, the `ui_show` JSON Schema with every widget field, and examples for error replies.) What the agent puts on the canvas: cards (spanning 1–4 columns) of widgets from a fixed vocabulary (clock, text, stat, list, table, progress, chart, countdown, icon, QR, button, toggle, slider). `Scene::parse` validates JSON and names the failing path (`cards[1].widgets[0].value: …`); caps: 8 cards, 40 widgets, 4 KB of text. `Scene::rows` packs cards into rows in reading order. |
| `display_text` | `sanitize` keeps text within the glyphs the firmware embeds (`EXTRA_GLYPHS` plus printable ASCII), substituting look-alikes and dropping emoji. The UI build embeds the same constant. |
| `chat`, `sse`, `text` | The agent's text pipeline: SSE parsing, streamed chat assembly (fragmented tool calls), request bodies (streamed, or whole for background work) with the chat options (sampling, thinking, extra parameters; the timeout and tool-round limit stay on the device), capped history; think filter, sentence splitter, speech cleanup (ported from xzl). |
| `audio`, `http` | WAV and multipart bodies, the endpointer (utterances from VAD flags); HTTP/1.1 framing (request heads, response heads, chunked/length/close bodies, incremental). |
| `capture` | Long recordings: `RecordingMeta` (`meta.json`), the WAV header rewritten as a recording grows, titles, and the `Segmenter` that cuts a continuous stream into 8–30 s pieces at pauses for the note taker (excluding the assistant's own conversations when asked). |
| `notes` | The note taker's notes, kept by topic and only ever added to: the update prompt (notes so far, new lines, names to spell as corrected), a lenient reader for the model's JSON, the merge, corrections applied throughout (`Notes::correct`, merging topics that become one), keyword search (`Query`, `Notes::search`), JSON and Markdown. |
| `reminders` | Reminders at a local date and time: `LocalDateTime` (validated, weekdays, day arithmetic), once / daily / weekdays / weekly, next occurrence, firing what's due (missed ones once). |
| `lists` | Lists and items: loose list names (todo / to-do / todos), items by `#id`, text or words (ambiguity names the candidates), caps, JSON. |
| `tool_markup` | Tool calls written into the reply text (`<tool_call>`, `<function=…>`, `<invoke name=…>`, `<parameter=…>`): held out of speech, recovered as calls, or used to fill a call that arrived without arguments (typed by the tool's schema); one nudge when unusable. |
| `prompt` | The default system prompt and the per-turn time line. |
| `portal` | Parsing for the Wi-Fi setup hotspot, which faces untrusted clients: `dns_answer` (bounded, single-question standard queries only), `parse_form` (1 KB, 8 fields), `wifi_qr_payload`. |
