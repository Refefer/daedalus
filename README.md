<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
    <img src="docs/images/logo-light.svg" alt="Daedalus" width="120">
  </picture>
</p>

# Daedalus: a fully local voice assistant you build on

Daedalus is a Waveshare ESP32-S3-Touch-LCD-7C made into a voice assistant that works entirely on the local network against your own models.

<p align="center"><img src="docs/images/screen-answer.png" alt="An answer spoken and drawn on the screen" width="640"></p>

## What it does

- **Answers out loud and on screen.** Say the wake word and ask; the reply is spoken and drawn as cards: text, stats, charts, tables, lists, gauges, buttons.
- **Keeps what's worth keeping.** A view the assistant drew can be saved to the memory card and opened again later.
- **Runs small programs it writes with you.** "Keep today's calendar on the screen" becomes a live program that refreshes its own page of the home screen.
- **Takes notes.** It records a meeting to the card and writes a summary, topics, decisions and to-dos, which land on your lists.
- **Uses your models.** Chat, speech-to-text and text-to-speech each point at any OpenAI-compatible endpoint you choose, and the device counts the tokens.
- **Is set up from a web page** on the device, which also serves its notes and lists to your other agents over MCP.

| | |
|---|---|
| ![The home screen](docs/images/screen-home.png) The home screen: clock, weather, what's next, timers | ![A weather view](docs/images/screen-weather.png) A view the assistant laid out on the grid |
| ![Charts](docs/images/screen-charts.png) Bars, lines and areas | ![A live program](docs/images/screen-live-program.png) A live program with its own controls |
| ![Live programs](docs/images/screen-live-list.png) Live programs: run, pause, show, delete | ![Saved views](docs/images/screen-saved-views.png) Saved views on the Browse screen |
| ![Meeting notes](docs/images/screen-notes.png) The note taker's final notes | ![The web page's Status tab](docs/images/web-status.png) The web page: status and tokens used |

<p align="center"><img src="docs/images/web-settings.png" alt="The web page's Settings tab" width="480"><br>Settings on the web page: models, conversation, providers</p>

The device screens are rendered by the simulator, which draws the UI pixel for pixel as the device does; all of the data shown is sample data.

## What's in the repository

| Path | What it is |
|---|---|
| [`firmware/`](firmware/README.md) | The device firmware: Rust on ESP-IDF with a Slint UI. The voice agent (wake word, speech, streamed chat with tools, an agent-driven screen) and an HTTPS settings page work; recording, a note taker and MCP come next. |
| [`crates/voice-core`](crates/voice-core/README.md) | Pure, host-tested logic shared by the firmware, its simulator and the server: settings (and their web form), agent scenes, the chat and speech pipeline, HTTP framing, display text, captive-portal parsing. |
| [`crates/w7c-ui`](crates/w7c-ui/README.md) and `sim/` | The UI and its controller, and a desktop simulator that renders it pixel-identically. |
| [`server/`](server/README.md) | TinCan (`tincan`), a Rust server. It serves an OpenAI-compatible gateway on `/v1`: speech-to-text and text-to-speech (sherpa-onnx, swappable), with everything else proxied to your LLM endpoint. It also serves the legacy xiaozhi protocols. Runs in Docker. |
| [`docs/security.md`](docs/security.md) | What the new firmware exposes and trusts. |

## Build and run

Server: see [`server/README.md`](server/README.md) (`cp .env.example .env`, then `docker compose up -d`).

Firmware: see [`firmware/README.md`](firmware/README.md) (`firmware/scripts/build.sh`, then `firmware/scripts/flash.sh`). Host crates and the simulator: `cargo test` and `cargo run -p w7c-sim -- --screenshots DIR` from the repository root.

Address the board by its own serial port (`/dev/serial/by-id/…80:45:6B:62:59:EC-if00`), because other ESP32 boards may be attached.

## Inspiration

Daedalus began on [xiaozhi-esp32](https://github.com/78/xiaozhi-esp32), the open-source voice assistant firmware for ESP32 boards: this board first ran xiaozhi, and the pin assignments and start-up sequences in `firmware/src/board` were worked out from its Waveshare ESP32-S3-Touch-LCD-7C board support. The firmware here is a separate program written in Rust and shares no code with it. TinCan still speaks xiaozhi's device protocols, so a board running xiaozhi can use the same server.
