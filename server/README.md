# TinCan (`tincan`)

A small, fully local server for xiaozhi voice devices (built for the Waveshare
ESP32-S3-Touch-LCD-7C). It replaces the xiaozhi cloud. Speech recognition and synthesis
run inside the server, and replies come from any OpenAI-compatible chat endpoint you point it at.

```
device ──POST /xiaozhi/ota/──▶ tincan: "your WebSocket is ws://<host>/xiaozhi/v1/"
device ══WebSocket════════════▶ tincan
   mic Opus 16 kHz ─▶ decode ─▶ Silero VAD ─▶ utterance ─▶ STT (Parakeet)
                                                             │
                     OpenAI-compatible /chat/completions ◀───┘ (streamed)
                                                             │
   speaker ◀─ paced Opus 24 kHz ◀─ TTS (Kokoro) ◀─ sentences ◀┘
```

## How a conversation works

1. **Startup.** At boot the device asks the OTA endpoint for its config. TinCan answers with only a `websocket` section: no activation, no MQTT, no firmware upgrades.
2. **Wake.** The wake word (or a tap) opens the WebSocket. TinCan answers the wake word with a short greeting ("Yes?").
3. **Listening.** The device streams its mic continuously ("realtime" mode). Silero VAD decides when you've finished speaking, after 600 ms of silence by default.
4. **Responding.**
   - The utterance is transcribed and the transcript is shown on screen.
   - The LLM reply is streamed and split into sentences.
   - Each sentence is synthesized and sent as Opus, paced to real time. The device's playback queue is only 1.2 s long and drops overflow, so pacing is required.
5. **Turn-taking.**
   - After a reply the device keeps listening, so you can just keep talking.
   - A tap during a reply stops it.
   - 30 s without speech closes the session, and the device returns to waiting for the wake word.

History is kept per device in memory: the last 20 exchanges, forgotten after 10 minutes.

## Run it (Docker)

```sh
cp .env.example .env      # set LLM_BASE_URL and LLM_MODEL
mkdir -p models           # models kept here are built in; missing ones are downloaded
docker compose build      # first build downloads ~1 GB of models (checksum-verified)
docker compose run --rm tincan check   # loads models, TTS→STT loopback, probes the LLM
docker compose up -d
docker compose logs -f
```

Notes:
- **Host networking.** The compose file uses host networking, so the device reaches port 8090 directly and LAN hostnames in `/etc/hosts` resolve.
- **CPU only.** Speech runs on the CPU. With the defaults on a 32-core host, Parakeet transcribes in about 0.2–0.4 s and Kokoro synthesizes about 4–5× faster than real time.
- **Start order.** Start the server before booting the device. If the OTA check fails at boot, the device retries.

## Run it (local)

```sh
./scripts/fetch-models.sh ./models
export TINCAN_SERVER__MODELS_DIR=$PWD/models LLM_BASE_URL=http://localhost:PORT/v1 LLM_MODEL=your-model
cargo run --release -- check
cargo run --release -- serve
cargo run --release -- say "Testing one two three" -o /tmp/t.wav   # try voices/speeds
cargo run --release -- transcribe /tmp/t.wav
```

`--features python` enables the Python backend bridge, which needs the Python dev headers.

## Configuration

Settings come from three layers:
1. Built-in defaults: [`config.default.toml`](config.default.toml).
2. An optional `--config file.toml`: see [`config.example.toml`](config.example.toml) for every key.
3. Environment variables:
   - `TINCAN_<SECTION>__<KEY>`, for example `TINCAN_TTS__SPEAKER_ID=5` or `TINCAN_CONVERSATION__IDLE_TIMEOUT=45s`.
   - The LLM settings use the generic `LLM_BASE_URL`, `LLM_MODEL` and `LLM_API_KEY`.

`LLM_BASE_URL` and `LLM_MODEL` have no defaults. Startup fails with a message naming any missing or invalid key. Paths, ranges (speed, VAD threshold, thread counts) and backend fields are all validated before the server binds its port.

### Swapping speech models

Each `[stt]` / `[tts]` section is selected by `backend`, and each backend accepts only its own keys. Setting a different `backend` in your file replaces the default section entirely.

| Section | Backend | Models |
|---|---|---|
| `stt` | `sherpa-transducer` | NeMo Parakeet, Zipformer transducers (default: Parakeet-TDT 0.6B v2 int8) |
| `stt` | `sherpa-whisper` | Whisper exports for sherpa-onnx |
| `stt` | `openai-compatible` | any remote OpenAI-compatible `/audio/transcriptions` server |
| `stt` | `python` | anything you can call from Python |
| `tts` | `sherpa-kokoro` | Kokoro (default: v1.0, 54 voices; `speaker_id` picks one) |
| `tts` | `sherpa-vits` | Piper / VITS voices for sherpa-onnx |
| `tts` | `openai-compatible` | any remote OpenAI-compatible `/audio/speech` server |
| `tts` | `python` | anything you can call from Python |

sherpa-onnx publishes ready-made model archives on the k2-fsa/sherpa-onnx GitHub releases page (`asr-models`, `tts-models`). Download one into a directory mounted into the container, and point the paths at it.

The sherpa TTS backends phonemize with espeak-ng by default. espeak-ng handles any word, number or abbreviation; a lexicon file skips unknown words.

Two licences matter if you redistribute binaries:
- The phonemizer comes from the `piper-phonemize` crate, which statically links espeak-ng (GPL-3.0).
- The gateway's MP3 output links LAME (LGPL).

### Python backends

The Docker image is built with `--features python`. A backend is a class, instantiated once per worker with the `options` table as keyword arguments:

```python
class MyStt:
    def __init__(self, **options): ...
    def transcribe(self, pcm: bytes, sample_rate: int, language=None) -> str: ...  # pcm: mono int16 LE

class MyTts:
    sample_rate = 24000
    voices = ["a", "b"]            # optional: lets tincan validate voice names
    def __init__(self, **options): ...
    def synthesize(self, text: str, voice=None, speed=None) -> bytes: ...         # mono int16 LE
```

```toml
[tts]
backend = "python"
module = "my_backends"
class = "MyTts"
python_path = ["/models-extra/python"]
options = { voice = "x" }
```

How it runs:
- **Optional arguments.** `voice`, `speed` and `language` are passed only when a request sets them, so the older one-argument methods keep working.
- **Errors.** Python exceptions are logged with their traceback, and a failed sentence is skipped.
- **Threading.** Each worker thread owns its own instance.
- **Dependencies.** The runtime image has a bare `python3`. To use packages such as numpy or a model library, build a derived image that installs them.
- **Example.** See [`python/tincan_example/backends.py`](python/tincan_example/backends.py).

## OpenAI-compatible gateway (`/v1`)

The same port serves an OpenAI-compatible API. Speech is handled by TinCan's own engines, and everything else is proxied to your LLM endpoint. Any OpenAI-compatible client therefore gets speech in and out, even with a text-only local model. This is also the interface the on-device agent (phase 2) will use.

```
client ──▶ http://<host>:8090/v1
            ├─ POST /audio/transcriptions  → STT engine (sherpa | python | remote)
            ├─ POST /audio/speech          → TTS engine (sherpa | python | remote), streamed
            ├─ GET  /models                → upstream models + the two speech models
            └─ anything else (chat/completions, embeddings, …) → proxied to LLM_BASE_URL
```

```sh
B=http://192.168.8.254:8090/v1
curl $B/audio/speech -H 'Content-Type: application/json' \
     -d '{"input":"Hello there.","voice":"af_heart","response_format":"opus"}' -o hello.ogg
curl $B/audio/transcriptions -F file=@hello.ogg            # → {"text":"Hello there."}
curl $B/chat/completions -H 'Content-Type: application/json' \
     -d '{"model":"<model id>","messages":[{"role":"user","content":"Hi"}],"stream":true}'
```

Point any OpenAI-compatible client at `http://<host>:8090/v1`. Send any non-empty API key unless you set `gateway.api_key`.

**`/audio/transcriptions`** (multipart):
- `file` accepts WAV (any rate or channel count), Ogg/Opus, MP3, FLAC or M4A. Uploads are limited to 25 MB and 10 minutes.
- `response_format` can be `json` (default), `text` or `verbose_json`.
- `language` is passed to backends that use it.
- `model` is accepted but there's one STT engine, so any value works.
- `srt`, `vtt` and `stream=true` are rejected with a 400.

**`/audio/speech`** (JSON):
- `input` takes up to 4096 characters. It's split into sentences and cleaned of markdown, URLs and emoji, as on the device path.
- `voice` accepts:
  - a Kokoro name such as `af_heart` or `bm_george`;
  - a speaker id such as `"3"`;
  - a unique suffix, so the OpenAI names `alloy`, `echo`, `fable`, `nova` and `onyx` work.
- `response_format` is one of:
  - `mp3` (default);
  - `opus`: Ogg/Opus, 24 kHz mono, 60 ms packets;
  - `wav`;
  - `pcm`: 24 kHz s16le.
- `speed` ranges from 0.25 to 4.0.
- Formats other than `wav` stream sentence by sentence; the first audio arrives after the first sentence.

**Proxy:**
- The request body is forwarded, and the response (including SSE) streams through untouched.
- The client's `Authorization` header is dropped and `LLM_API_KEY` is used toward the upstream.
- An unreachable upstream gives a 502. `/models` still lists the speech models when that happens.

Errors use the OpenAI shape: `{"error":{"message","type","param","code"}}`.

**Making speech remote.** Any OpenAI-compatible speech server can stand in for the local engines:

```toml
[stt]
backend = "openai-compatible"
base_url = "http://localhost:PORT/v1"
model = "<stt model id>"

[tts]
backend = "openai-compatible"
base_url = "http://localhost:PORT/v1"
model = "<tts model id>"
voice = "<default voice>"
```

**Auth.** The gateway is open on the LAN by default. Set `TINCAN_GATEWAY__API_KEY` to require `Authorization: Bearer <key>` on `/v1`. Set `TINCAN_GATEWAY__ENABLED=false` to turn the gateway off; the device WebSocket path is unaffected either way.

**On-device agent.** The Daedalus firmware runs the agent itself against this gateway; see [`firmware/README.md`](../firmware/README.md). The contract it relies on:
1. The device cuts each utterance with its own VAD and POSTs it to `/audio/transcriptions` as 16 kHz mono WAV.
2. It streams `/chat/completions` and splits the reply into sentences.
3. For each sentence it requests `/audio/speech` with `response_format=opus`. That's the Ogg/Opus stream its demuxer already plays: OpusHead rate 24000, mono, packets ≤120 ms. The tests check this exact format.

## Pointing the device at the server

The firmware's OTA URL is a build setting. For a board running xiaozhi firmware it's set in that firmware's `main/boards/<maker>/<board>/config.json`:

```json
"CONFIG_OTA_URL=\"http://192.168.8.254:8090/xiaozhi/ota/\""
```

Rebuild with `scripts/build.py` and flash the app at `0x200000`. To roll back to the xiaozhi cloud, flash `backup/xiaozhi-v2.5.2-cloud.bin` at `0x200000`.

## Security

This server is meant for a trusted LAN:
- **No encryption.** Traffic is plain `ws://` and `http://`.
- **Weak token.** `device_token` is handed out by the unauthenticated OTA endpoint, so it only keeps out casual clients.
- **Device allowlist.** `allowed_device_ids` restricts which device MACs may connect. MACs can be spoofed.

Don't expose port 8090 to the internet.

## Development

```sh
cargo test                                   # unit + session integration tests (fake engines, stub LLM)
cargo test --features python                 # + pyo3 bridge tests
MODELS_DIR=./models cargo test --release --test models -- --ignored   # real-model smoke test
cargo clippy --all-targets --features python -- -D warnings
```

Code map:

| Path | Contents |
|---|---|
| `src/session.rs` | Connection state machine: handshake, listening, responding, idle |
| `src/turn.rs` | One response: STT → LLM stream → sentences → TTS → pacer |
| `src/audio/` | Opus codec, resampling, real-time pacer |
| `src/stt`, `src/tts`, `src/vad.rs` | Engine traits and backends |
| `src/engine.rs` | Worker-thread host for engines |
| `src/llm.rs` | OpenAI-compatible streaming client |
| `src/text.rs` | `<think>` stripping, sentence splitting, speech cleanup |
| `src/protocol.rs` | Device protocol messages |
| `src/gateway/` | OpenAI-compatible `/v1`: speech endpoints, model list, proxy |
| `src/audio/container.rs` | Upload decoding (WAV/Ogg/MP3/FLAC/M4A), Ogg/Opus and MP3 writers |
| `src/ota.rs` | OTA endpoint |
