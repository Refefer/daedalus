#!/usr/bin/env bash
# Flash the Waveshare 7C by its own USB serial number (other ESP32 boards may be attached).
# The speech models (srmodels.bin, built by esp-sr) go to the `model` partition, but only when
# they changed since the last flash (or with W7C_FLASH_MODELS=1).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FW="$ROOT/firmware"
PORT="${W7C_PORT:-/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_80:45:6B:62:59:EC-if00}"
PROFILE="${PROFILE:-release}"
MODEL_OFFSET=0xD10000   # partitions.csv: model (after the 12 MB app)
[ -e "$PORT" ] || { echo "board not found at $PORT" >&2; exit 1; }
DEV="$(readlink -f "$PORT")"   # e.g. /dev/ttyACM0; espflash only accepts enumerable port names
. "$ROOT/firmware/scripts/build-dir.sh"

# The newest esp-idf-sys build output holds the models for the current sdkconfig.
MODELS="$(ls -t "$TARGET"/xtensa-esp32s3-espidf/"$PROFILE"/build/esp-idf-sys-*/out/build/srmodels/srmodels.bin 2>/dev/null | head -1 || true)"
STAMP="$TARGET/.srmodels-flashed"
WRITE_MODELS=""
if [ -n "$MODELS" ]; then
    SUM="$(sha256sum "$MODELS" | cut -d' ' -f1)"
    if [ "${W7C_FLASH_MODELS:-}" = 1 ] || [ "$(cat "$STAMP" 2>/dev/null)" != "$SUM" ]; then
        # The same file as the container sees it.
        WRITE_MODELS="espflash write-bin --port $DEV $MODEL_OFFSET /project/firmware/target/${MODELS#$TARGET/}"
    fi
fi

docker run --rm $( [ -t 0 ] && echo -it ) \
    -v "$ROOT":/project -w /project/firmware "${BUILD_MOUNTS[@]}" \
    --device "$DEV":"$DEV" --group-add "$(stat -c %g "$DEV")" \
    espressif/idf-rust:esp32s3_latest \
    bash -lc "espflash flash --port $DEV --partition-table partitions.csv $* target/xtensa-esp32s3-espidf/$PROFILE/w7c ${WRITE_MODELS:+&& $WRITE_MODELS}"

[ -n "$WRITE_MODELS" ] && echo "$SUM" > "$STAMP" && echo "speech models flashed"
true
