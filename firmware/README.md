# Daedalus firmware (Rust on ESP-IDF + Slint)

Firmware for Daedalus on the Waveshare ESP32-S3-Touch-LCD-7C: a local voice assistant against your own
OpenAI-compatible endpoint. Rust on ESP-IDF 5.5 (std), with Espressif's C components (RGB panel,
audio codecs, speech front end) through FFI and the UI in Slint's software renderer.

Status: milestone 2 (voice agent) plus the web page (questions, recordings, settings), recording
to the memory card and the note taker. MCP comes next.

## Layout

| Path | What |
|---|---|
| `src/board/` | I2C bus, CH32V003 IO expander (backlight PWM, resets, SD chip select), RGB panel with triple buffering, GT911 touch, ES7210/ES8389 codecs, microSD, bq27220 battery gauge |
| `src/audio/` | Capture (×3 mic gain, 24→16 kHz) → esp-sr AFE (WakeNet "Computer", VAD, AEC) → endpointing (`speech.rs`; `Capture::Held` while the microphone button is held), requests buffered on the card (`spool.rs`); the `Player` (bounded queue, sentence markers, flush) |
| `src/agent/` | The conversation agent: session, turns (transcribe → streamed chat with tools → sentence-by-sentence speech), native tools (`tools.rs`), the OpenAI-compatible API (`api.rs`) over a small HTTP/1.1 client (`http.rs`) |
| `src/timers.rs` | Countdown timers set by the agent |
| `src/capture/` | Recording to the memory card (the audio tap, the recorder thread, the recordings folder) and the note taker (`notes.rs`) |
| `src/alloc.rs` | Global allocator: tasks that opt in (UI, agent, network) allocate from PSRAM |
| `src/net/` | Wi-Fi over saved networks, SNTP, the Wi-Fi setup hotspot (`setup.rs`) |
| `src/settings.rs` | Settings in NVS (see `voice_core::settings`), the home scene, the web page's credentials |
| `src/web/` | The web page over HTTPS: a thin `esp_https_server` wrapper (`httpd.rs`), routes, the page itself (`page/`, vanilla JS) |
| `src/ui/` | The Slint platform (rendering into the panel, touch, event-loop proxy) and the device `Backend` for the shared UI in `../crates/w7c-ui` |
| `components/w7c_shim` | C helpers (Wi-Fi init: esp-idf-svc 0.53 leaves the Wi-Fi task stack size at 0) |

Shared, host-tested code lives in [`../crates/voice-core`](../crates/voice-core/README.md) (settings,
scenes, display text, captive-portal parsing) and [`../crates/w7c-ui`](../crates/w7c-ui/README.md)
(the UI and its controller, also run by the desktop simulator).

### Threads

| Thread | Core | Priority | Stack | Job |
|---|---|---|---|---|
| main | 0 | 1 | internal 8 KB | init, then the settings writer (flash writes need an internal-RAM stack) |
| `ui` | 1 | 5 | internal 24 KB | Slint event loop, rendering, touch, backlight, battery polling |
| `line-copy` | 0 | 2 | PSRAM | copies rendered lines (and, while the canvas scrolls, the previous frame's lines) into the PSRAM framebuffer |
| `capture` | 0 | 8 | internal 6 KB | I2S read, gain, resample, AFE feed (AEC runs here) |
| `speech` | 0 | 7 | internal 6 KB | AFE fetch: wake word, VAD, listening window, mic level |
| `playback` | 1 | 6 | PSRAM | speaker output |
| `agent` | 0 | 4 | PSRAM 16 KB | conversation turns, HTTP, tools |
| `http-pump` | 1 | 4 | PSRAM 8 KB | reads the chat stream as it arrives (see below) |
| `chat-connect` | 1 | 3 | PSRAM 24 KB | connects to the chat model's server from the wake word on (ends once connected) |
| `chat-tools` | 1 | 3 | PSRAM 32 KB | after start, makes the tools part of the chat request, which is kept; from the wake word on, asks the MCP servers for theirs and makes it again if something changed (`agent/prepare.rs`; ends once done) |
| `chat-log` | 1 | 2 | PSRAM 8 KB | writes saved chats to the card, so a turn never waits for it |
| `timers` | 0 | 3 | PSRAM 4 KB | timer deadlines and alarms |
| `reminders` | 1 | 3 | PSRAM 6 KB | checks reminders against the local clock every 10 s |
| `recorder` | 1 | 3 | PSRAM 8 KB | writes a recording to the card (one per session) |
| `health` | 1 | 2 | PSRAM 24 KB | asks the servers for their models, to warn about ones that don't work |
| `notes` | 1 | 3 | PSRAM 16 KB | the note taker: transcribes pieces, updates the notes (one per session) |
| `ask` | 1 | 3 | PSRAM 16 KB | answers questions typed on the web page (started with the first one) |
| `net` | 0 | 4 | PSRAM 12 KB | Wi-Fi state machine, setup hotspot |
| `dns` | 0 | 3 | PSRAM 4 KB | captive-portal DNS (only during Wi-Fi setup) |
| `httpd` (HTTPS) | 1 | 4 | PSRAM 12 KB | the web page (while Wi-Fi is up) |
| `httpd` (HTTP) | 1 | 3 | PSRAM 4 KB | redirects port 80 to HTTPS |
| `mdns` | any | ESP-IDF's | PSRAM | answers for `w7c-xxxx.local` |

The panel's interrupts, which copy the picture out of PSRAM all the time (about a tenth of a core),
are on core 1 too: `Lcd::new` creates the panel from a passing thread there. Core 0 is for the
speech front end.

Other threads reach the UI with `w7c_ui::UiHandle::send(UiEvent)`.

## Build and flash

Everything runs in the `espressif/idf-rust:esp32s3_latest` container:

```sh
scripts/build.sh                          # release build
scripts/build.sh --features scroll-bench  # with the scripted scrolling benchmark
scripts/build.sh --features perf          # measures processor time and memory after boot
scripts/flash.sh                          # flash the app (and speech models when they change)
```

`flash.sh` addresses the board by its serial number (`W7C_PORT` overrides), because other ESP32
boards may be attached. The speech models go to the `model` partition at `0xD10000`, after the 12 MB app (they
moved from `0x910000` when the app grew, so flash them again once after updating from an older
layout: `W7C_FLASH_MODELS=1 scripts/flash.sh`). esp-sr maps the whole partition, which must end
below 16 MB: it is 2 MB (the models are about 0.6 MB).

Build output (`target`, about 4 GB, and ESP-IDF with its tools in `.embuild`, about 4.5 GB) stays
in `firmware/` unless `W7C_BUILD_DIR` is set, in the environment or in `local.env`: then it goes
to `$W7C_BUILD_DIR/firmware-target` and `$W7C_BUILD_DIR/embuild`, mounted where the container
expects them (`scripts/build-dir.sh`). For host builds of the workspace, a gitignored
`.cargo/config.toml` at the repository root can set `target-dir` the same way.

### Local settings

`firmware/local.env` (gitignored, `KEY=VALUE` lines) seeds the settings. The Wi-Fi network
(`W7C_WIFI_SSID`, `W7C_WIFI_PASSWORD`) only on first boot. The `LLM_*` values make a provider and
models when the device has no providers (at every boot, so adding them and reflashing takes effect
on such a device; once the device has providers, its own settings win):

| Variable | Makes |
|---|---|
| `LLM_BASE_URL`, `LLM_API_KEY`, `LLM_HEADERS`, `LLM_TIMEOUT_S` | provider `default`: OpenAI-compatible base URL with `/v1`, bearer key, extra headers (JSON object; one named there replaces the device's own, so `Authorization` replaces the key), timeout 5–300 s |
| `LLM_MODEL`, `LLM_CONTEXT_WINDOW` (tokens; unset: no limit), `LLM_TEMPERATURE`, `LLM_TOP_P`, `LLM_MAX_TOKENS`, `LLM_STOP` (`\|`-separated), `LLM_CHAT_TEMPLATE_KWARGS`, `LLM_EXTRA_PARAMS` (JSON objects) | language model `chat` on it, used for chat. Whatever your model takes goes in the free fields, e.g. `{"reasoning_effort":"low","top_k":20}`; the device assumes nothing about thinking or effort |
| `LLM_CHECK_PARAMS` | language model `checks`: `chat` with these fields merged into its extra request fields (e.g. whatever makes your model answer without thinking), used for the quick checks |
| (always) | speech models `speech-to-text` and `text-to-speech` on `default`, the server's defaults |
| `LLM_MAX_TOOL_ROUNDS` | model rounds per turn that may call tools, 0–16 (default 6; 0 turns tools off). One more round without tools makes the model answer in words |

Unset options are left out of requests, so the server's defaults apply. Without Wi-Fi settings the
device opens the setup hotspot.

### Testing without speaking

`scripts/build.sh --features dev-console` makes each line typed on the USB serial console a
question to the agent (`/wake` and `/stop` act like the wake word and the stop button; `/token`
prints the web page's access code, for scripted tests of the API; `/say <text>` makes the device
speak the text for its own microphone to hear, which tests recordings and the note taker;
`/renote <session id>` writes a finished session's notes again from its transcript, keeping its
to-dos' places on the To-do list, and `/renote over <KB>` does that for every session whose
transcript is longer than that).

## Using it

- **Top bar:** time and date, assistant state, timers, a running recording, battery, Wi-Fi; the
  lists button, the notes button (take notes or record, without speaking) and the gear
  (Settings). The screen stays at full brightness all day. Night mode (Settings → Display, off
  by default; hours on the web page, default 22:00–07:00) is the only time an idle screen dims
  (still readable, so a pinned home scene stays visible) or turns off, as chosen there, after
  the idle time set there; never while notes are being taken. Touch wakes it, and so do alarms
  and reminders; it comes back by itself when the night hours end.
- **Canvas:** the home scene (a clock until the agent pins something else) or whatever the agent
  shows.
- **Conversation line:** the current line of the conversation. Say "Computer" or tap the
  microphone, then talk, or hold the microphone while you talk and let go to send (pauses don't
  end a held question; it turns red while held). The assistant answers out loud, sentence by sentence. It then
  keeps listening for what you say next (20 s; Settings → Sound → After an answer makes that only
  when it asked you something, or never); after that, say "Computer" or use the microphone again
  (the conversation is remembered). Say "Computer" or
  tap the stop button to interrupt; "goodbye" ends the
  conversation. Swipe up for the whole transcript. An answer comes without the wake word, so a
  quick yes/no request (about 0.2 s) first asks the model whether it was meant for the assistant;
  room talk, a TV or a fragment closes the conversation silently and isn't shown. After three
  answered follow-ups (Settings → Assistant → Follow-ups without the wake word, 0–10) the wake
  word is needed again.
- **Web pages:** "Computer, what's on the front page of Hacker News?" or "read example.com"
  (`web_fetch`, at most 5 pages a question): the device reads the page itself, following up to 3
  redirects (never https → http), and passes the model its title, main text, embedded structured
  data and links, marked as untrusted. Addresses on the device itself, loopback, link-local
  (cloud metadata) and the like are never read, whatever the settings; hosts on the local network
  only when listed under Settings → Web pages → LAN hosts; a block list too. Every address a
  name resolves to is checked, and the connection goes to a checked one (TLS runs over that
  socket). Before the model sees a page, the checker asks whether it carries instructions aimed
  at an assistant; if so (or if the check can't run), the model gets a checked summary of plain
  facts instead (`checker.rs`, a structured answer), without the page's links.
- **MCP servers** (Settings → MCP servers: a Streamable HTTP URL and a bearer token): their
  tools reach the assistant only once approved on the web page's Tools tab (one by one, or all
  after confirming the count), as `<server>__<tool>`, at most 24 tools at a time. Approvals are
  stored apart from the settings and tied to each tool's definition: a tool whose description or
  parameters change is held back until approved again. A tool that may delete or overwrite
  something (`destructiveHint`, true unless the server says otherwise) shows Approve / Cancel on
  the screen each time and does nothing without a tap (45 s). Results are screened like web
  pages. Sessions are kept per server and restarted when they expire; a server that can't be
  reached is skipped for 2 minutes (`mcp.rs`, `confirm.rs`, `web/mcp.rs`).
- **Signing in to an MCP server (OAuth):** give the server an OAuth client ID (and secret and
  scopes, if the provider wants them) instead of a token, then **Sign in** on the Tools tab. The
  device finds the provider from the server (its protected-resource metadata, then the
  provider's metadata) and uses the device grant when the provider offers it: the page shows a
  code to enter on a phone. Otherwise (Google, for Calendar scopes) the page opens the provider's
  sign-in, which ends on `http://localhost:8765/…` in the browser; paste that address back and the
  device finishes the sign-in itself (PKCE). Register `http://localhost:8765/` as the client's
  redirect address. Access tokens are renewed before they expire and when a server refuses one;
  tokens live in NVS, never in the settings or logs (`oauth.rs`).
- **Web search:** "Computer, what's the best way to store fresh basil?" (`web_search`, at most 3 a
  question): DuckDuckGo's results (titles, links, snippets), read like a browser would ask for
  them, then `web_fetch` for a page. When DuckDuckGo answers with its "are you a person" check on
  both its pages, the device waits 5 minutes before searching again; searches are at least 3 s
  apart and cached for 10 minutes. Off under Settings → Web pages.
- **Live programs:** "Computer, keep today's calendar on the screen" — the assistant writes a
  small JavaScript program with you, runs it once as a test round on the screen (asking before it
  uses each tool), and a tap on **Make it the home screen** (or **Save Changes**, for a change to a saved program) keeps it running
  on its schedule: every so many minutes or at times of day, and when the screen wakes if it asked. Programs
  made the home screen are pages you swipe between; Live programs on the browse screen (or "show the headlines", "make the
  weather my home screen") picks which is shown, which comes first and which are cards instead. Its
  buttons, toggles, sliders, steppers, list items and tiles can call back into it (`{"event": ...}`), with tools held to what you
  allowed that program, and it can get your attention (`notify`: a line on screen, and a sound or speech
  only if its approval card said so; never at night or during a recording). The test round's result gives the assistant the map of the screen it shows,
  `live_test` runs the draft through several steps (a time, a reason, stubbed answers, what each must do) without showing or sounding anything,
  and `ui_layout` and the prompt describe the test round while it's up. See `docs/live-programs.md` (`src/live/`, `components/w7c_js`).
- **Quick checks** (Settings → Assistant → Quick checks: a language model, else the chat model):
  quick yes/no checks and structured answers (the follow-up check, page screening). List the
  chat's server model a second time with its own request fields (its thinking off, say) to make
  them fast. A model that reasons first still works (each check leaves room for its reasoning),
  only slower.
  The follow-up check gives up after 5 s (and answers); the others wait like any request. Cases
  and a runner for these checks are in `tools/evals`.
- **Lists:** "Computer, add milk and eggs to my groceries list", "I got the eggs", "what's on my
  to-do list?" (`lists_get`, `list_show`, `list_add`, `list_check`, `list_edit`, `list_remove`,
  `list_delete`), or the browse button (lists, reminders, live programs, saved views, and the way to All notes): tap an item to check it off, ✕ to remove it, hold it to
  edit it on the on-screen keyboard; Add item / New list — tap to say it (one phrase, no model,
  nothing spoken), hold to type it. Kept in `/sdcard/w7c/lists.json`. An item can have a due
  date ("add send the report to my to-do list, due Friday"; `list_edit` changes or clears it):
  the screen shows it under the item ("due Fri Nov 6", red once overdue), and a reminder
  ("Due: …") goes off at 9:00 that day. The reminder is kept in step with the item: done,
  removed or given another date, the old one is cancelled (`src/lists.rs`, every change goes
  through `change`); none is made once 9:00 that day has passed.
- **Reminders:** "Computer, remind me Monday at 9 to call Jessie" or "every weekday at 9:30"
  (`reminder_set`, `reminder_list`, `reminder_cancel`). They survive restarts
  (`/sdcard/w7c/reminders.json`), sound the alarm and wake the screen when due, and show under
  Reminders on the browse screen (✕ cancels). One missed while the device was off goes off once
  when it's back. Timers stay for up to 24 hours (and don't survive a restart).
- **Timers ringing:** a timer that runs out rings: the alarm (about 1.6 s) sounds with 4 s of
  quiet between, and a card with **Dismiss** covers every screen but setup. It rings until
  Dismiss, `timer_cancel` ("stop the alarm": no label silences everything ringing), setting the
  same label again, or `audio.alarm_minutes` (1–60, default 5) runs out, which leaves a notice.
  The alarm holds off while a conversation runs or other audio plays, so it doesn't talk over
  the assistant or get into what the microphone hears (`src/timers.rs`).
- **Agent tools:** volume, brightness, theme, screen off, device status, timers, and the screen
  itself (`ui_show`/`ui_update`/`ui_clear`: cards of lists, numbers, tables, charts with axes
  and labels, tiles, agendas, gauges, chips, countdowns, QR codes, buttons; see
  `../crates/w7c-ui/README.md`). Cards sit on a grid of 4 columns × 6 rows a screen (more rows
  scroll): each has a `span` and `rows`, and a `col`/`row`, or the first free spot that fits.
  The assistant only says which slots a card covers; the device works out the pixels, and a card
  whose widgets need more rows than it was given is made taller, the cards beside it staying
  level and the ones below moving down. An overlap or a card past the grid is refused
  (`voice_core::scene::layout`); with `assistant.auto_place_cards` on, the
  assistant gives only sizes and the device places cards in order. The tool's reply has the map
  of the grid (a letter per card, sizes, free slots) and notes what the device changed (custom
  colours shown as tones, chart labels thinned, empty rows); `ui_layout` gives the same map for
  what's on screen now, live programs' cards included, and the prompt carries it too. What the assistant shows is a
  **view**: one rendering, drawn once and not refreshed (the home screen is where live programs run). One is open at a time and it
  stays open, across questions and after the conversation, until the user closes it with ✕ in the top bar (which also
  declines a test round on screen) or the assistant replaces or clears it. While a view is open the top bar's Home
  button goes between it and the home screen's page behind it. The bookmark beside ✕ (or "save this view",
  `view_save`) keeps the view on the card (`/sdcard/w7c/views/<id>.json`, up to 40) under its title, the name
  said, or one the model makes up from what it shows; **Saved views** on the browse screen lists them (tap to
  open, hold to rename, the bin and then **Delete** to delete), as do `views_list`, `view_open` and
  `view_delete` (which asks for a tap first). A saved view opens as it was: its numbers are as old as the save,
  its countdowns start again from their full length, and its buttons still work; changing one makes a new
  unsaved view and leaves the saved one alone. A scene pinned
  with `keep: home` becomes the idle screen and survives reboots. The prompt names the live programs on screen, so "make the highs red"
  goes to `live_edit`. While a tool runs, the top bar says what it's doing ("Searching for …",
  "Reading example.com", "Testing the program") where it otherwise says "Thinking". Every tool
  also takes a required `description` (`voice_core::chat::NARRATION`; left optional, the model
  filled it about one call in fifteen): a few words the model writes for the user, spoken while
  the tool runs (fetched on a thread of its own, so the tool doesn't wait) and shown in the top
  bar, then taken out of the arguments before the tool runs. Once a round, not for quick
  actions (`agent::tools::QUIET`: volume, timers, list edits…), and not when the round's text
  already said something; a tool whose own schema has a `description` field keeps it. The
  system prompt (default or the owner's) asks for it on every call.
- **Providers and models** (web page, Settings): a provider is an OpenAI-compatible server
  (name, base URL, key, extra headers, timeout); a model is a provider, the model id to ask for
  (empty: its default) and that model's own settings: sampling, template arguments and extra
  request fields for a language model; the voice and extra fields for text to speech. One list
  per kind (language, speech-to-text, text-to-speech models). Settings → Assistant picks the
  models for chat, the quick checks, speech to text and text to speech, so each can use a
  different server, hosted or local, with or without the local server in `../server`. Speech to
  text posts `/audio/transcriptions` (multipart WAV, 16 kHz); text to speech posts
  `/audio/speech` with `response_format: "pcm"` and plays 24 kHz mono s16le. Names must resolve:
  the page refuses a model whose provider doesn't exist, and stored settings with one drop it
  (with a warning in the log) so the device still starts. An `https://` provider on your own
  network with a self-signed certificate: turn on its "Accept a self-signed certificate". The
  device then trusts the certificate the server presents when the provider is saved (or on its
  first request, if the server was down) and from then on only that one (its SHA-256 shows as
  the provider's "Trusted certificate"; `src/certificates.rs`). A different one is refused: the
  device says so, and Settings on the web page shows both fingerprints and **Accept the new
  certificate**. Public servers are always checked against the certificate bundle, and URLs a
  model chooses can never skip that. Settings stored by older firmware
  (version 2) become provider `default` and models `chat`, `checks`, `speech-to-text` and
  `text-to-speech`, sending the same requests as before.
- **Wake word and button:** `assistant.wake_word` (Settings → Sound, or the web page) turns
  "Computer" off, so only the microphone button starts a question; `assistant.after_answer` set to
  `question` listens on only after a reply that asks something, and `wait` never, so after an answer the microphone stays closed until the wake
  word or button (the conversation is still remembered for 10 minutes). Both off, the device only
  hears a question while the button is held or after it's tapped. The button: pressed while idle,
  listening starts at once (`Capture::Held`, no chime) and letting go sends it; let go within
  0.4 s it was a tap, which listens until a pause as before. While the assistant listens, thinks
  or speaks, a tap stops it and a press held past 0.4 s stops it and takes the new question
  (`w7c_ui::Talk`; the UI tells taps from holds, the agent and speech thread act on them).
- **Conversations:** after an answer the device listens for a follow-up without the wake word
  until `assistant.listen_for` seconds pass without speech (default 20; it then says so on screen,
  and out loud with `say_idle`), the user says goodbye, or a check finds the speech wasn't meant
  for it. `follow_ups` can also cap the questions in a row (unset: no cap). What you say ends
  after a pause of `assistant.end_pause_ms` (300–5000, default 1500; it was a fixed 600, which
  cut people off while they thought mid-sentence), read each time listening starts. Speech more
  than 18 dB below the speaker's voice (which falls off slowly from its peaks) counts as pause, so
  sound from across the room doesn't hold the microphone open; the log's `utterance:` line says
  how much speech was heard at the voice's level and how much was quieter. The quiet
  wait doesn't run while someone is speaking (it used to count from the start of speech, so talking
  for 20 s ended the conversation and lost what was said).
- **Long requests:** what you say goes to the memory card as you say it
  (`/sdcard/w7c/utterance.wav`, `src/audio/spool.rs`), so one request can be a monologue of up to
  10 minutes. It is cut at pauses into pieces of 20–30 s, each transcribed while you go on (the
  conversation line shows the end of what's been heard), so only the last piece is left when you
  stop. A pause of 0.4 s might be the end, so what was said since the last piece (up to 12 s) is
  transcribed during the rest of it: if nothing more is said, the text is there when the pause is
  over (the log's `heard … during the pause`); if the speaker goes on, it's dropped and the next
  pause has all of it. A piece that fails is tried again at the end; if some never transcribe, the rest is
  answered and the screen says part couldn't be heard. The file is emptied once the transcript is
  made. Without a card (or after writing to it failed) a request is held in memory, up to 30 s.
  Pieces are read back from a sector boundary into internal RAM (`sdcard::DmaBuffer`), where the
  SD driver reads runs of sectors at once; the log's `speech to text:` line times the read, the
  upload and the answer.
- **Settings page** (web, Settings tab): Assistant (the models it uses, then the conversation
  settings), Providers, Language models, Speech-to-text models, Text-to-speech models, then the
  rest. The page draws it from the schema (`settings_web.rs`: `Kind::Group` is a heading over
  fields of one object, `Kind::Ref` a picker over the names in another list).
- **Settings:** brightness, theme, night mode (whether an idle screen dims or turns off at
  night, and after how long), whether the assistant may use custom colours
  (web page: Display; off, it uses the theme's tones), volume, time zone and 12/24-hour clock, Wi-Fi
  networks (forget, or add one through the setup hotspot), the assistant's models (read-only), the
  web page, about.
- **Recording:** "Computer, record this meeting" (the `recording_start` tool), the notes button in
  the top bar (Record only), or Start on the web page. Audio goes to `/sdcard/recordings/<date-time>/audio.wav` (16 kHz mono, about 115 MB per
  hour) while the assistant keeps working; a red chip in the top bar shows the time, and tapping
  it asks whether to stop. It stops by itself at the limit in settings (4 hours by default) or
  when the card is nearly full. What the wake word does meanwhile is a setting: answer, answer but
  leave the exchange out of the notes, or ignore it (tap the microphone instead). Download or
  delete recordings on the web page. The card must be FAT32 (exFAT isn't supported).
- **Note taker:** "Computer, take notes on this meeting" (`notes_start`), the notes button in the
  top bar (Take notes), or Take notes on the web page. Besides the audio, the device transcribes each stretch of conversation (cut at pauses,
  8–30 s) into `transcript.txt`, reading each stretch back from `audio.wav` and streaming it to
  speech to text (a stretch is a position in the file, never a copy in memory; with audio turned
  off, `audio.wav` is still written as a working file and deleted once everything is
  transcribed). On a second thread, as soon as a few lines are new (at most every 20 s; a lone
  line waits at most 90 s, a setting), the model updates the notes: summary, participants (the people the conversation names as
  taking part; who is speaking isn't known, so someone never named isn't listed), topics,
  decisions, action items with owners, open questions, and a title for the session once it's
  clear (a title the user gave is kept). A slow model never holds up the transcript.
  The live notes replace the home screen while it runs (the assistant's own cards still go over
  them), and are saved as `notes.md`. **Stop taking notes** on the notes screen (or the chip in
  the top bar) ends it: the last pieces are transcribed, then the notes are written again from
  the whole transcript as an outline: one topic per stretch of the conversation, in the order
  they happened, each starting at a transcript line's time (the prompt says how long the
  conversation ran and about how many topics that's worth), with its points, decisions, open
  questions and to-dos (owners when named; a due date only when the words that said it, quoted by
  the model, are in the transcript). The transcript goes in one request unless the language
  model has a **Context window** set (Settings → Language models, in tokens; empty means no
  limit) and the transcript with room for the answer wouldn't fit it. Then it goes in parts that
  do fit, each told the topics found before it, and one more call sets the parts against each
  other: it writes the whole conversation's title and summary and names the decisions and to-dos
  a later part reversed, called off or repeated (dropped) and the open questions a later part
  answered (marked answered); an answer naming more than half of them is ignored. The answer is streamed, so it
  never waits out the timeout, and one cut off is read as far as it goes. If that fails, the live
  notes are finished as before. The model's title names the session in "All notes" (the notes button's **View notes**:
  every session, the one being taken among them, 20 at a time with **Older notes** and **Newer
  notes** to page; a session's bin, then **Delete** within five
  seconds, deletes its audio, transcript and notes, except the one running). On the notes
  screen's left, under the title and ✕ (✕ goes back to All notes when the notes were opened from
  there), three tabs (Summary with the participants and the open questions, To-dos and Decisions, every one with its
  topic, each tab with its count) sit over the outline: each topic with when it starts. The final notes' to-dos stay in the notes: nothing goes on the To-do list by itself. Tick one
  to put it there (the list is made if missing) with its due date, so its reminder follows.
  Each remembers its session, topic and owner (the name as said in the
  conversation: who is speaking isn't known). Untick one in the notes, or take it off the list
  while it's still to do, and the notes remember it's not wanted (`"tracking": "dismissed"` in
  `notes.json`); tick it to put it back. The To-do list keeps them flat and the browse screen
  groups them as a view, the button beside **Add item** turning through By meeting, By topic, By
  owner ("No owner" for the rest), By due date and Not grouped (the choice lasts until a
  restart); what you added by hand is under "Added by you". Tap a to-do from notes (on the list
  or in the notes) or a decision to see its topic, what the notes say there and the transcript
  around the moment it was said, that line marked: a to-do carries the time the model gave it,
  a decision is found within its topic's stretch by the words it shares. Ask "what did we
  decide?" during the meeting and the assistant reads the notes (`notes_get`); afterwards it
  searches every saved session's notes and transcript (`notes_search`; `notes_list`, newest
  first a page at a time, under the 4 KB the assistant reads of a tool's answer, each page giving
  the `offset` of the next; `notes_get` with an id) and reads a stretch of a transcript as it was said (`notes_transcript`,
  from a time, about 6 KB a call). "Desi is actually Jessie" fixes a misheard name in a session's
  transcript and notes (`notes_correct`) and remembers it (Settings → Recording → Transcription
  fixes on the web page) for later transcripts, the notes model and the assistant's own
  speech-to-text. Only the notes
  and the newest lines go to the model each time, so long meetings don't grow the prompt.
  Everything is kept on the card as it goes: each transcript line is appended when it's
  transcribed, and `notes.md` is replaced (written beside, then swapped in) at every update. If
  the server is busy, unreachable or has no such model, pieces wait in order until it's back, for as
  long as the session runs (the notes screen says "Not transcribing"). A piece the server itself
  refuses 5 times, or whatever is left when a session ends with the server still down, is marked
  as not transcribed; `audio.wav` is then kept even if keeping audio is off, and the closing
  message says the notes are incomplete. What such a session still needs is kept on the card
  (`w7c/unfinished-notes.json`, `src/capture/unfinished.rs`): once the models work again and
  nobody is talking to the device or having notes taken, the missed pieces are transcribed into
  their place, the notes are written again, and the audio goes if it wasn't meant to be kept.
  It's tried after a minute, then at doubling waits up to half an hour. Waiting pieces are only positions, so a slow server
  costs no memory.
- **Questions on the web page (Ask):** type a question on the page and the answer streams in
  there: nothing is spoken and the device carries on (a conversation, a recording, the note
  taker). Ask about the notes being taken now, a past recording's notes and transcript, or
  anything. Follow-ups keep the context (10 exchanges, 30 minutes); "Also show it on the device"
  puts the answer on the screen too, silently. One question at a time.
- **Web page:** `https://w7c-xxxx.local` (or the device's IP). Settings → Web page shows the
  address, the access code and a QR code that opens the page signed in. The browser warns about
  the certificate once (it's made by the device; compare the fingerprint shown). The page edits
  every setting, including the assistant's endpoint, models and chat options, Wi-Fi networks
  and MCP servers; secrets show as "saved" and are kept unless replaced. It also starts, stops,
  downloads and deletes recordings, the newest 25 first ("Older recordings" loads the next 25;
  the Ask picker likewise ends in "Older sessions…"). "New code" signs every browser out. API (each with
  `Authorization: Bearer <code>`): `GET /api/status`, `GET /api/schema`, `GET`/`POST
  /api/settings`, `POST /api/token`, `GET /api/recordings` (a page, newest first:
  `?older_than=<id>` for the next, `limit=1–50` (25), `notes=1` for only the finished ones with
  notes or a transcript; the answer's `older` is the next page's `older_than`, null at the
  oldest; no total is counted, so a request reads only its page), `POST /api/recordings/<id>/ticket`,
  `DELETE /api/recordings/<id>`, `POST /api/capture` (`{"action":"start"|"stop", ...}`),
  `POST /api/ask` (`{"question", "context": "live"|"none"|<recording id>, "conversation"?}`) then
  `GET /api/ask/<job>?from=<chars>` until `done`; downloads are `GET /dl/<ticket>/<file>`
  (tickets last 10 minutes; `Range` works).
- **For agents (MCP server):** off by default; Settings → Web page → "Let agents read notes
  (MCP)" (or the web page's settings). The device then serves MCP over Streamable HTTP at
  `https://w7c-xxxx.local/mcp` (or the IP), with `Authorization: Bearer <agents' access code>`:
  a code of its own, shown under the web page's on the same screen, so an agent can't use the
  rest of the API; "New agents' code" replaces it (`GET /api/agents`, with the web page's code,
  gives the address and the agents' code for pasting into a client). Reading only: `notes_list`, `notes_get`,
  `notes_search`, `notes_transcript`, `lists_get`, `list_show`, `reminder_list`, `views_list`,
  the same tools the assistant has (`agent::tools::READ_TOOLS`). Tools only (no resources,
  prompts, sessions or event stream); every answer is one JSON body, up to 16 KB of text a tool,
  one request at a time. The certificate is the web page's self-signed one, so the MCP client
  has to be told to trust it (or not to verify).
- **Debugging over the network** (opening the serial port restarts the board, clearing whatever
  went wrong): `GET /api/log` (the last 48 KB of the log; after a restart it starts with the last 4 KB
  logged before it, kept in RTC memory), `GET /api/screen` (a PNG of the
  screen), `POST /api/scene` (show a scene as `ui_show` would; `{}` clears it), `POST
  /api/touch` (`{"tap": [x, y]}` or `{"drag": [x0, y0, x1, y1], "steps": n}`, one step a
  frame). `/api/status` has `last_restart` (a crash shows here) and `last_panic` (the
  task, place and message of a panic that caused it), the last frame's render and
  copy times, pixels and lines shifted (copied from the frame before while scrolling), and frame totals (`frames`) to time a scripted scroll. The assistant's
  `screen_look` tool sends the same screenshot to the chat model as a picture (offered unless the
  model refuses pictures).
- **Models that don't work** (`src/health.rs`, `voice_core::health`): at start, when the settings
  for them change, and every minute while something is wrong, the device asks each part's server
  for its models (`GET /models`); every real request also reports how it went. A server that
  doesn't answer, refuses the key or has no such model puts a warning in the top bar until it
  works again (a tap opens Settings → Assistant, which says what's wrong and what that breaks);
  the web page's Status tab and `/api/status` (`problems`) have it too. A model that isn't listed
  but answers is fine.
- **Tokens used** (`src/usage.rs`, always on): every answer from a language model adds its
  token counts (the server's `usage`, else the same estimate the saved chats use) to the day's
  total for that model, kept in `/sdcard/w7c/usage.json` for the last 31 days with any. The web
  page's Status tab shows each model's tokens in and out and requests, today and since the
  first day kept (`usage` in `/api/status`); Settings → Assistant on the device shows the three
  most used. What a live program's own runs use (its `ask()` and `agent()`, and the checks made
  for it; not the test rounds while it is written) is counted under the program too
  (`usage-live.json`), and shown with it on the device's Browse screen and the web page's Tools
  tab (`usage` in `/api/live`), until the program is deleted. A model's `price_in` / `price_out` (per million input / output tokens, in whatever
  currency the provider charges; the model listing of an OpenAI-compatible server carries no
  prices, so they're typed in) add the cost, worked out from the current prices when shown.
  Speech-to-text and text-to-speech aren't counted: they aren't billed by the token. Nothing is
  counted before the clock is set.
- **Where a slow answer's time goes**: a turn logs `speech to text`, `request prepared`, `chat request` (its size, the
  connection's setup or `on the open connection`, how long sending it took, and when the answer started), `model replied`
  and `first audio queued`. Chat requests in one conversation share a connection
  (`agent/http.rs`, `post_kept`), opened at the wake word and closed with the conversation.
  The Wi-Fi radio stays awake during a conversation (`net::stay_awake`): asleep between beacons,
  as it otherwise is, it answered pings in 90 ms on average. A connection that takes over a second
  to open is logged.
- **Saved chats** (Settings → Debugging → Save chats, off by default; `src/chatlog.rs`): every
  request to the language models and its answer, as JSON lines in `/sdcard/w7c/chats/`. A
  conversation with the assistant gets its own file (`<date>-<time>-conversation.jsonl`: what was
  heard, each request exactly as sent, each reply with any reasoning, tool calls, finish reason
  and token counts (`usage`: the server's, asked for with `stream_options.include_usage`, or
  when it sends none an estimate at four bytes to a token, marked `"estimated": true`; a server
  that refuses the option takes `{"stream_options": null}` in the model's extra request fields),
  each tool's result, the turn's end); checks, web page questions and live
  programs made outside a conversation go to a file a day each (`<date>-checks.jsonl`, `-ask`,
  `-live`). The note taker's requests aren't saved: it runs for hours on a small stack beside the
  recorder, and keeps its own transcript and notes. The oldest go past 200 files or 64 MB.
  The Status tab lists, downloads and deletes them; `GET /api/chats`, `GET /api/chats/<name>`,
  `DELETE /api/chats[/<name>]`. Replay a request with
  `jq -c 'select(.event=="request") | .body' FILE | head -1 | curl -d @- -H 'Content-Type: application/json' URL/chat/completions`.
- **Wi-Fi setup:** the screen shows a hotspot name and password with a QR code to join, and a
  second QR code for the setup page; pick a network and enter its password there. It closes on
  success or after 10 minutes.

## Hardware notes

Carried over from the xiaozhi board code and confirmed here:

- I2C on GPIO 47 (SDA) / 48 (SCL): expander 0x24, GT911 0x5D, ES8389 0x10, ES7210 0x40, bq27220
  0x55. The gauge NACKs register reads at 400 kHz; it is read at 100 kHz. It only answers with a
  battery fitted.
- GT911 address: drive INT (GPIO 4) low while the expander releases reset to select 0x5D.
- Audio: ES7210 TDM slot 0 is the microphone, slot 1 the DAC loopback (AEC reference); PGA at its
  maximum, plus ×3 digital gain. I2S0 full duplex at 24 kHz.
- microSD: SPI on GPIO 11/12/13 with chip select on expander pin 4.
- Panel: 800×480 RGB565 at 16 MHz pixel clock (~39 Hz).

## Performance and known issues

- Tool arguments and schema order: some model servers hold a tool call's arguments to the order
  of the schema's properties, so an optional field listed before one the model has already
  written is silently dropped (a chart lost its `points`, tiles their icons, agenda events their
  `state`). Schemas are therefore sent in the order they're written (serde_json's
  `preserve_order`), with properties in the order a model writes them: `type` first, data next,
  styling after it (`color` then `height`). The narration parameter goes first. Found and measured
  by replaying saved chats. The same server's streamed tool calls sometimes add junk after a
  correct arguments object, which is cut off (`voice_core::tool_markup`). Arguments that still
  aren't JSON go back to the model as `{}`, because servers refuse a history containing them.

- Rendering: three PSRAM framebuffers, Slint's line renderer into internal RAM with copies on core
  0, buffers retired on the frame-complete interrupt. Idle screens render only when something
  changes (once a minute for the clock).
- Scrolling the canvas copies the lines the previous frame already showed, moved by the scroll
  distance, and renders only the lines scrolled into view; the copy runs on core 0 while Slint
  prepares its scene (which it still does for the whole canvas: ~35–45 ms). Once the canvas
  rests it is redrawn in full, which corrects anything that changed while it moved. Scrolling the
  four-day weather scene went from 115 ms to ~65 ms a frame; four stat cards and a chart, ~70 to
  ~37 ms.
- Scrolling the full-width transcript renders at about 13 fps (295 kpx per frame at ~72 ms); the
  narrower S2 list reached 30 fps. Bubble style and wrapping don't change it; text density does.
- What slows the device down is waiting for PSRAM, more than work: code, constants, the picture
  and most data are there, and both cores and the panel share it. Copying PSRAM on core 1 alone
  can stop the speech front end on core 0. With the panel's interrupts on core 0, scrolling while
  listening left its input ring 16% free and kept a thread of the agent's priority from running
  for 27 s; with them on core 1, 96% and 0.16 s. The cost is a slower scroll while listening
  (about 7 frames/s, from 12). `--features perf` measures this a minute after boot, and logs it
  as `perf:` lines (`src/perf.rs`).
- The panel driver has about half a millisecond to refill each bounce buffer. When it is too late,
  part of a frame is wrong until the driver starts the next (which it does by itself; with
  `CONFIG_LCD_RGB_RESTART_IN_VSYNC` it would stop counting refills, so leave that off). The log
  says so: `the panel showed … frames wrong`. Anything that holds interrupts off that long does it:
  ESP-IDF's `realloc` copies a growing block with them off (so `alloc.rs` grows blocks of 4 KB and
  more itself), and `heap_caps_get_largest_free_block` walks every block of the heap (so not on
  PSRAM while the screen is on, but for a screenshot).
- Internal RAM: the UI, agent and network tasks allocate from PSRAM (`alloc.rs`). Before that,
  one card of widgets cost ~14 KB of internal RAM and 100 transcript entries ~28 KB. The main
  task does too, and once everything has started, `malloc` keeps only blocks of up to 64 bytes in
  internal RAM (`SMALLEST_BLOCKS` in `main.rs`; 1 KB before that, so the drivers and the speech
  front end have theirs there). Together that left 66 KB free once the web page is up, from 23 KB.
- Code and read-only data execute from PSRAM: the whole firmware image is copied there at boot,
  so of the 16 MiB, what the image doesn't take is the heap (an 11.4 MB image left 5.4 MB). Every
  byte of firmware is a byte of PSRAM. The embedded fonts are most of the read-only data: every
  character at every size, in both weights. A 112 px size for the home screen's big clock took
  1.7 MB of it (more than was free after a day); the clock is now 48 px, the largest size there
  is. `GET /api/memory` shows what Rust holds (by allocation size, and each task's allocations
  less its frees) and the heap in use in each region; the rest is C's (speech models, frame
  buffers, TLS, Wi-Fi).
- Recording: the speech thread copies each AFE frame into one of ten preallocated one-second
  blocks and never waits; if the card stalls longer than that, audio is dropped and counted
  (`dropped_ms`). The WAV header and `meta.json` are rewritten and synced every 10 s. Requests to
  the assistant go to the card the same way, through four blocks of their own (`spool.rs`), whose
  memory (about 134 KB) is taken when an utterance starts and given back when the conversation
  closes.
- Memory for one-off work: PSRAM fragments over a day (with charts and a live program's test round
  showing, the largest free block has been 200–600 KB). Work that used to need one big block now
  goes in pieces: a request's audio is streamed to speech to text rather than copied (it needed
  three copies, about 1.3 MB for 14 s, and crashed the board), and a screenshot is copied off the
  screen 48 rows at a time rather than as one 750 KB frame (it failed, so `screen_look` saw
  nothing). A screenshot still needs one 256 KB block for the deflater, and refuses if there isn't
  one. A chart is drawn in strips of 64 KB rather than as one image of up to 500 KB (going back to
  the home screen redrew the weather chart, found no block that big, and crashed the board).
  The strips are reserved fallibly first: without the memory the chart shows "Not enough memory
  to draw this chart" (gauges and trend lines are left blank) instead of the board crashing, as it
  did after 21 hours when a live program's preview redrew a 515 x 237 chart. Plots are drawn 50 ms
  after their scene, once a frame has dropped the previous scene's, so two are never held at once.
  They are RGB on their card's colour (3 bytes a pixel, not 4), drawn a strip at a time through
  one 64 KB scratch strip; one that couldn't be drawn is tried again every second; and they are
  freed after the canvas has been out of sight for 30 s (the screen off, settings or lists open)
  and drawn again when it's back.
- A turn's memory: the conversation history (up to 20 exchanges, tens of KB each while a live
  program is written) is read in place for each request rather than copied, and the request is
  written straight to text, one message at a time, rather than built as a JSON tree first (a
  92 KB request had needed several hundred KB at once, which left 169 KB free mid-turn). The
  history is dropped 10 minutes after the last exchange even when no one speaks again, and the
  timer alarm's clip (about 80 KB) is made when it sounds rather than kept.
- Downloads run at about 540 KB/s (an hour of audio in under 4 minutes). Two things limited them:
  lwIP's 5.7 KB TCP send buffer (now 16 KB, in PSRAM) and reading the card into a PSRAM buffer,
  which makes the SD driver fetch one 512-byte sector per transfer (downloads read through an
  8 KB DMA-capable buffer instead). A download slows the assistant's speech while it runs.
- The web page costs about 7 KB of internal RAM while serving (sockets and task control blocks;
  stacks, TLS buffers and mDNS are in PSRAM).
- `esp_idf_svc::http::server` always answers with chunked bodies (it drops `Content-Length`) and
  its raw connection bypasses TLS, so `src/web/httpd.rs` wraps the C server directly.
- Toolchain traps: Slint 1.18.1's no-std `Path` doesn't compile (line charts are drawn in Rust);
  the Xtensa backend fails on some atomic read-modify-write operations (`swap`, `fetch_max`),
  so the code uses compare-exchange.
- HTTP: `esp_http_client` fills the caller's buffer before returning and waits out its whole
  timeout after the last chunk of a kept-alive chunked response (a 15 s stall per sentence of
  speech), so the agent has its own HTTP/1.1 client. Plain-socket waits are sliced so a
  cancelled turn lets go at once; HTTPS (esp-tls) waits its whole timeout.
- Wi-Fi receive buffers: a packet holds its buffer until the application reads it. While a
  sentence's speech downloaded, the unread chat stream held all of xiaozhi's 6 dynamic buffers
  and speech packets were dropped (long answers played as phonemes and silence). The chat stream
  is now read on the `http-pump` thread, and there are 24 dynamic buffers (in PSRAM).
- Latency is dominated by the chat server: on an idle GPU the first sentence comes about 1 s
  after the question, and each tool call costs another round.
