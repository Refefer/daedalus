#!/usr/bin/env bash
# Flash the Waveshare 7C by its own USB serial number (other ESP32 boards may be attached) and
# optionally open the monitor.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PORT="${W7C_PORT:-/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_80:45:6B:62:59:EC-if00}"
PROFILE="${PROFILE:-release}"
[ -e "$PORT" ] || { echo "board not found at $PORT" >&2; exit 1; }
DEV="$(readlink -f "$PORT")"   # e.g. /dev/ttyACM0; espflash only accepts enumerable port names
docker run --rm $( [ -t 0 ] && echo -it ) \
    -v "$ROOT":/project -w /project/firmware \
    --device "$DEV":"$DEV" --group-add "$(stat -c %g "$DEV")" \
    espressif/idf-rust:esp32s3_latest \
    bash -lc "espflash flash --port $DEV --partition-table partitions.csv $* target/xtensa-esp32s3-espidf/$PROFILE/w7c"
