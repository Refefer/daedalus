#!/usr/bin/env bash
# Download the default speech models into a directory (default: ./models).
# Idempotent: each model is skipped when its marker file already exists.
set -euo pipefail

dest="${1:-./models}"
checksums="$(cd "$(dirname "$0")" && pwd)/models.sha256"
base="https://github.com/k2-fsa/sherpa-onnx/releases/download"
mkdir -p "$dest"
cd "$dest"

fetch_tarball() { # <release> <name>
    local release="$1" name="$2"
    curl -fSL --retry 3 -o "$name.tar.bz2" "$base/$release/$name.tar.bz2"
    tar xjf "$name.tar.bz2"
    rm "$name.tar.bz2"
}

[ -f silero_vad.onnx ] || curl -fSL --retry 3 -O "$base/asr-models/silero_vad.onnx"

[ -f sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8/encoder.int8.onnx ] ||
    fetch_tarball asr-models sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8

[ -f kokoro-multi-lang-v1_0/model.onnx ] ||
    fetch_tarball tts-models kokoro-multi-lang-v1_0

# Drop sample audio shipped inside the archives
rm -rf ./*/test_wavs

# Verify against the files the server was tested with
sha256sum -c "$checksums"
