#!/usr/bin/env bash
# Laedt das offizielle aria2-Android-Build (arm64) und legt es als
# android-libs/arm64-v8a/libaria2c.so ab. Android fuehrt nur Dateien aus dem
# nativeLibraryDir aus (W^X ab Android 10) - deshalb der .so-Name.
set -euo pipefail
VER="${ARIA2_VERSION:-1.37.0}"
URL="https://github.com/aria2/aria2/releases/download/release-${VER}/aria2-${VER}-aarch64-linux-android-build1.zip"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
echo "Lade $URL"
curl -fsSL -o "$TMP/aria2.zip" "$URL"
unzip -q "$TMP/aria2.zip" -d "$TMP"
BIN="$(find "$TMP" -type f -name aria2c | head -1)"
mkdir -p "$ROOT/android-libs/arm64-v8a"
install -m 0755 "$BIN" "$ROOT/android-libs/arm64-v8a/libaria2c.so"
echo "OK: android-libs/arm64-v8a/libaria2c.so ($(du -h "$BIN" | cut -f1))"
