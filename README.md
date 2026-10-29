# Waveshare 7C: a fully local voice assistant

A Waveshare ESP32-S3-Touch-LCD-7C running xiaozhi firmware, made to work entirely on the local network against your own models.

| Path | What it is |
|---|---|
| [`server/`](server/README.md) | `xzl`, a Rust server. It serves an OpenAI-compatible gateway on `/v1`: speech-to-text and text-to-speech (sherpa-onnx, swappable), with everything else proxied to your LLM endpoint. It also serves the device's OTA endpoint and the legacy WebSocket voice protocol. Runs in Docker. |
| `xiaozhi-esp32/` | The firmware, as a submodule: upstream xiaozhi v2.5.2 plus the `waveshare-7c` branch. |

The firmware branch adds:
- an on-device agent (`main/agent`): the conversation loop and tool calls run on the 7C against the `/v1` gateway;
- native tools: volume, brightness, theme, screen sleep/wake, screen cards, timers;
- security hardening of the setup hotspot, OTA and MCP paths;
- board fixes for the 7C (touch, microphone gain, battery gauge).

## Build and run

Server: see [`server/README.md`](server/README.md) (`cp .env.example .env`, then `docker compose up -d`).

Firmware: from `xiaozhi-esp32/`, in Docker:

```sh
docker run --rm -u $(id -u):$(id -g) -e HOME=/tmp -v $PWD:/project -w /project espressif/idf:v6.1 \
  bash -c 'git config --global --add safe.directory "*"; python3 scripts/build.py waveshare/esp32-s3-touch-lcd-7c --name esp32-s3-touch-lcd-7c --wake-word wn9_computer_tts --language en-US'
```

Flash the app at `0x200000`, and the assets at `0xA00000` when models, wake word or fonts change. Address the board by its own serial port (`/dev/serial/by-id/…80:45:6B:62:59:EC-if00`), because other ESP32 boards may be attached.

## Submodule note

The `waveshare-7c` branch exists only in the local firmware clone; its `origin` is upstream xiaozhi. To clone this repository elsewhere, push that branch to a fork and point `.gitmodules` at it.
