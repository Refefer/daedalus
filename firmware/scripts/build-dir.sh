# Sourced by build.sh and flash.sh. Where the firmware's build output lives: firmware/target and
# firmware/.embuild in the repo, or under W7C_BUILD_DIR (from the environment or firmware/local.env)
# when the repo's disk is short of space. Either way the container sees them at
# /project/firmware/{target,.embuild}, so the paths cached in them stay valid.
BUILD_DIR="${W7C_BUILD_DIR:-$(sed -n 's/^W7C_BUILD_DIR=//p' "$ROOT/firmware/local.env" 2>/dev/null | tail -1)}"
TARGET="$ROOT/firmware/target"
BUILD_MOUNTS=()
if [ -n "$BUILD_DIR" ]; then
    TARGET="$BUILD_DIR/firmware-target"
    mkdir -p "$TARGET" "$BUILD_DIR/embuild"
    BUILD_MOUNTS=(-v "$TARGET":/project/firmware/target -v "$BUILD_DIR/embuild":/project/firmware/.embuild)
fi
# A host-only target-dir (the repo's .cargo/config.toml) must not apply inside the container.
BUILD_MOUNTS+=(-e CARGO_TARGET_DIR=/project/firmware/target)
