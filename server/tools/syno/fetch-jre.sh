#!/usr/bin/env bash
# Fetch the Synology-Toolkit-built OpenJDK 21 JRE (built by KOTV's syno-rt-jre pipeline)
# used by apksigner when baking the TV APK inside the SPK.
#
# Usage: server/tools/syno/fetch-jre.sh <x86_64|aarch64> <dest-dir>
# Result: <dest-dir>/bin/java (plus lib/, conf/, release, ...)
set -euo pipefail

ARCH="${1:?usage: fetch-jre.sh <x86_64|aarch64> <dest-dir>}"
DEST="${2:?usage: fetch-jre.sh <x86_64|aarch64> <dest-dir>}"

if [[ -x "$DEST/bin/java" ]]; then
  echo "==> JRE already present: $DEST"
  exit 0
fi

case "$ARCH" in
  x86_64) ASSET="syno-jre-x86_64.tar" ;;
  aarch64) ASSET="syno-jre-armv8.tar" ;;
  *) echo "unsupported arch: $ARCH (want x86_64|aarch64)" >&2; exit 1 ;;
esac

JRE_REPO="${GENTV_JRE_REPO:-zhangbo8418/KOTV}"
JRE_TAG="${GENTV_JRE_TAG:-syno-rt-jre}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

fetched=0
if command -v gh >/dev/null 2>&1; then
  if gh release download "$JRE_TAG" --repo "$JRE_REPO" -p "$ASSET" -D "$TMP" 2>/dev/null \
    && [[ -f "$TMP/$ASSET" ]]; then
    fetched=1
  fi
fi
if [[ "$fetched" != "1" ]]; then
  echo "==> gh download unavailable, trying direct release URL"
  if curl -fSL --retry 3 -o "$TMP/$ASSET" \
    "https://github.com/${JRE_REPO}/releases/download/${JRE_TAG}/${ASSET}"; then
    fetched=1
  fi
fi
if [[ "$fetched" != "1" || ! -s "$TMP/$ASSET" ]]; then
  echo "ERROR: failed to download $JRE_REPO/$JRE_TAG/$ASSET" >&2
  exit 1
fi

echo "==> extracting $ASSET"
mkdir -p "$TMP/x"
tar -xf "$TMP/$ASSET" -C "$TMP/x"
SRC="$(find "$TMP/x" -maxdepth 3 -type d -name jre | head -1 || true)"
if [[ -z "$SRC" || ! -x "$SRC/bin/java" ]]; then
  echo "ERROR: jre/ directory not found inside $ASSET" >&2
  find "$TMP/x" -maxdepth 3 -type d >&2 || true
  exit 1
fi

rm -rf "$DEST"
mkdir -p "$(dirname "$DEST")"
mv "$SRC" "$DEST"
chmod +x "$DEST/bin/"* 2>/dev/null || true
echo "==> JRE ready: $DEST ($(du -sh "$DEST" | awk '{print $1}'))"
