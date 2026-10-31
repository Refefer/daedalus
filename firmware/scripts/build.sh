#!/usr/bin/env bash
# Build the firmware in the espressif/idf-rust container. The whole monorepo is mounted so
# path dependencies (crates/voice-core) resolve; ESP-IDF itself is cached under firmware/.embuild
# (or W7C_BUILD_DIR, see build-dir.sh).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PROFILE="${PROFILE:-release}"
# Local, untracked settings (Wi-Fi credentials etc.): firmware/local.env, KEY=VALUE lines.
ENV_FILE="$ROOT/firmware/local.env"
. "$ROOT/firmware/scripts/build-dir.sh"
docker run --rm $( [ -f "$ENV_FILE" ] && echo --env-file "$ENV_FILE" ) \
    -v "$ROOT":/project -w /project/firmware "${BUILD_MOUNTS[@]}" \
    -v w7c-cargo-registry:/home/esp/.cargo/registry \
    espressif/idf-rust:esp32s3_latest \
    bash -lc ". ~/export-esp.sh && cargo build $( [ "$PROFILE" = release ] && echo --release ) $*"
