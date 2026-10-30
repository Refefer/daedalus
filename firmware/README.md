# 7C firmware (Rust on ESP-IDF + Slint)

Firmware for the Waveshare ESP32-S3-Touch-LCD-7C: a local voice assistant against your own
OpenAI-compatible endpoint. Rust on ESP-IDF 5.5 (std), with Espressif's C components (RGB panel,
audio codecs, speech front end) through FFI and the UI in Slint's software renderer.

Status: milestone 1 (platform and UI shell). The voice agent arrives in M2, MCP in M3, the LAN
settings page in M4. The xiaozhi firmware in `../xiaozhi-esp32` stays as a fallback.

## Layout

| Path | What |
|---|---|
| `src/board/` | I2C bus, CH32V003 IO expander (backlight PWM, resets, SD chip select), RGB panel with triple buffering, GT911 touch, ES7210/ES8389 codecs, microSD, bq27220 battery gauge |
| `src/audio/` | Capture (×3 mic gain, 24→16 kHz) → esp-sr AFE (WakeNet "Computer", VAD, AEC) → listening window; playback |
| `src/net/` | Wi-Fi over saved networks, SNTP, the Wi-Fi setup hotspot (`setup.rs`) |
| `src/settings.rs` | Settings in NVS (see `voice_core::settings`) |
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
| `line-copy` | 0 | 2 | PSRAM | copies rendered lines into the PSRAM framebuffer |
| `capture` | 0 | 8 | internal 6 KB | I2S read, gain, resample, AFE feed (AEC runs here) |
| `speech` | 0 | 7 | internal 6 KB | AFE fetch: wake word, VAD, listening window, mic level |
| `playback` | 1 | 6 | PSRAM | speaker output |
| `net` | 0 | 4 | PSRAM 12 KB | Wi-Fi state machine, setup hotspot |
| `dns` | 0 | 3 | PSRAM 4 KB | captive-portal DNS (only during Wi-Fi setup) |

Other threads reach the UI with `w7c_ui::UiHandle::send(UiEvent)`.

## Build and flash

Everything runs in the `espressif/idf-rust:esp32s3_latest` container:

```sh
scripts/build.sh                          # release build
scripts/build.sh --features scroll-bench  # with the scripted scrolling benchmark
scripts/flash.sh                          # flash the app (and speech models when they change)
```

`flash.sh` addresses the board by its serial number (`W7C_PORT` overrides), because other ESP32
boards may be attached. The speech models go to the `model` partition at `0x910000`.

### Local settings

`firmware/local.env` (gitignored, `KEY=VALUE` lines) seeds the settings on first boot only:
`W7C_WIFI_SSID`, `W7C_WIFI_PASSWORD`, `LLM_BASE_URL` (OpenAI-compatible, including `/v1`),
`LLM_MODEL`, `LLM_API_KEY`. After that the settings live in NVS and change from the device (and,
from M4, the LAN page). Without Wi-Fi settings the device opens the setup hotspot.

## Using it

- **Top bar:** time and date, assistant state, timers, battery, Wi-Fi; the gear opens Settings.
- **Canvas:** the home scene (a clock until the agent pins something else) or whatever the agent
  shows.
- **Conversation line:** the current line of the conversation. Say "Computer" or tap the
  microphone to listen; tap while listening to stop. Swipe up for the whole transcript.
- **Settings:** brightness, theme, screen sleep, volume, time zone and 12/24-hour clock, Wi-Fi
  networks (forget, or add one through the setup hotspot), assistant endpoint (read-only), about.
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

- Rendering: three PSRAM framebuffers, Slint's line renderer into internal RAM with copies on core
  0, buffers retired on the frame-complete interrupt. Idle screens render only when something
  changes (once a minute for the clock).
- Scrolling the full-width transcript renders at about 13 fps (295 kpx per frame at ~72 ms); the
  narrower S2 list reached 30 fps. Bubble style and wrapping don't change it; text density does.
- Under heavy scrolling with every AFE stage on (only while listening), core 0 can be saturated
  for seconds (the task watchdog reports it; audio keeps running). M2 throttles the UI while
  listening.
- The transcript's Slint models live in internal RAM (small allocations): 100 entries cost about
  28 KB, so it is capped at 50.
- Code and read-only data execute from PSRAM, so the embedded fonts (six sizes, Latin-1) cost
  about 2 MB of PSRAM as well as flash.
- Toolchain traps: Slint 1.18.1's no-std `Path` doesn't compile (line charts are drawn in Rust);
  the Xtensa backend fails on some atomic read-modify-write operations (`swap`, `fetch_max`),
  so the code uses compare-exchange.
