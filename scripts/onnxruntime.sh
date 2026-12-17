#!/bin/bash
# Fetches the pinned Microsoft ONNX Runtime for Linux (`tts`) and checks it: microsoft/onnxruntime, one build per release.
#   scripts/onnxruntime.sh [x86_64|aarch64] -> prints the folder with lib/libonnxruntime.so, in target/onnxruntime.
# Set FORZAC_ORT=$(scripts/onnxruntime.sh)/lib/libonnxruntime.so when running `forzac-gtk` with TTS enabled.
set -euo pipefail
version=1.22.0
case "${1:-$(uname -m)}" in
  x86_64 | amd64) arch=x64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) echo "no ONNX Runtime for $1" >&2; exit 1 ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
dir=${CARGO_TARGET_DIR:-$root/target}/onnxruntime/$version-$arch
if [ ! -f "$dir/lib/libonnxruntime.so" ]; then
  mkdir -p "$dir"
  url="https://github.com/microsoft/onnxruntime/releases/download/v$version/onnxruntime-linux-$arch-$version.tgz"
  curl -fsSL -o "$dir/ort.tgz" "$url"
  tar -xzf "$dir/ort.tgz" -C "$dir" --strip-components=1
  rm "$dir/ort.tgz"
fi
echo "$dir"
