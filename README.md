# Waveshare 7C: a fully local voice assistant

A Waveshare ESP32-S3-Touch-LCD-7C made into a voice assistant that works entirely on the local network against your own models.

| Path | What it is |
|---|---|
| [`firmware/`](firmware/README.md) | The device firmware: Rust on ESP-IDF with a Slint UI. The voice agent (wake word, speech, streamed chat with tools, an agent-driven screen) and an HTTPS settings page work; recording, a note taker and MCP come next. |
| [`crates/voice-core`](crates/voice-core/README.md) | Pure, host-tested logic shared by the firmware, its simulator and the server: settings (and their web form), agent scenes, the chat and speech pipeline, HTTP framing, display text, captive-portal parsing. |
| [`crates/w7c-ui`](crates/w7c-ui/README.md) and `sim/` | The UI and its controller, and a desktop simulator that renders it pixel-identically. |
| [`server/`](server/README.md) | TinCan (`tincan`), a Rust server. It serves an OpenAI-compatible gateway on `/v1`: speech-to-text and text-to-speech (sherpa-onnx, swappable), with everything else proxied to your LLM endpoint. It also serves the legacy xiaozhi protocols. Runs in Docker. |
| `xiaozhi-esp32/` | The previous firmware, as a submodule (upstream xiaozhi v2.5.2 plus the `waveshare-7c` branch): a working fallback and a hardware reference. |
| [`docs/security.md`](docs/security.md) | What the new firmware exposes and trusts. |

The xiaozhi branch adds an on-device agent (`main/agent`) with native tools, security hardening of the setup hotspot, OTA and MCP paths, and board fixes for the 7C (touch, microphone gain, battery gauge).

## Build and run

Server: see [`server/README.md`](server/README.md) (`cp .env.example .env`, then `docker compose up -d`).

Firmware: see [`firmware/README.md`](firmware/README.md) (`firmware/scripts/build.sh`, then `firmware/scripts/flash.sh`). Host crates and the simulator: `cargo test` and `cargo run -p w7c-sim -- --screenshots DIR` from the repository root.

Fallback xiaozhi firmware: from `xiaozhi-esp32/`, in Docker:

```sh
docker run --rm -u $(id -u):$(id -g) -e HOME=/tmp -v $PWD:/project -w /project espressif/idf:v6.1 \
  bash -c 'git config --global --add safe.directory "*"; python3 scripts/build.py waveshare/esp32-s3-touch-lcd-7c --name esp32-s3-touch-lcd-7c --wake-word wn9_computer_tts --language en-US'
```

Flash the app at `0x200000`, and the assets at `0xA00000` when models, wake word or fonts change. Address the board by its own serial port (`/dev/serial/by-id/…80:45:6B:62:59:EC-if00`), because other ESP32 boards may be attached.

## Submodule note

The `waveshare-7c` branch exists only in the local firmware clone; its `origin` is upstream xiaozhi. To clone this repository elsewhere, push that branch to a fork and point `.gitmodules` at it.
