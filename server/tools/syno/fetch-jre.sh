#!/usr/bin/env bash
# Fetch the Synology-Toolkit-built OpenJDK 21 JRE used by apksigner when baking
# the TV / phone APKs inside the SPK.
#
# The JRE is published as a release asset on the GenTV repo itself (tag
# `syno-rt-jre`, public) so CI can download it with the default token; the
# original KOTV build (private repo) is kept as a fallback for local builds.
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
  x86_64) ASSET="syno-jre-x86_64.tar"; MIN_BYTES=$((60 * 1024 * 1024)) ;;
  aarch64) ASSET="syno-jre-armv8.tar"; MIN_BYTES=$((60 * 1024 * 1024)) ;;
  *) echo "unsupported arch: $ARCH (want x86_64|aarch64)" >&2; exit 1 ;;
esac

JRE_TAG="${GENTV_JRE_TAG:-syno-rt-jre}"
# Ordered sources: public GenTV release first, private KOTV release as fallback.
JRE_REPOS=()
if [[ -n "${GENTV_JRE_REPO:-}" ]]; then
  JRE_REPOS+=("$GENTV_JRE_REPO")
fi
JRE_REPOS+=("zhangbo8418/GenTV" "zhangbo8418/KOTV")

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
OUT="$TMP/$ASSET"

is_valid() {
  [[ -s "$1" ]] || return 1
  local size
  size="$(wc -c <"$1" | tr -d ' ')"
  [[ "$size" -ge "$MIN_BYTES" ]] || return 1
  tar -tf "$1" >/dev/null 2>&1
}

try_direct() {
  local repo="$1" url code
  url="https://github.com/${repo}/releases/download/${JRE_TAG}/${ASSET}"
  code="$(curl -sSL --retry 2 --connect-timeout 20 -o "$OUT.tmp" -w '%{http_code}' "$url" || true)"
  if [[ "$code" == "200" ]] && is_valid "$OUT.tmp"; then
    mv -f "$OUT.tmp" "$OUT"
    echo "==> downloaded $ASSET from $repo (direct)"
    return 0
  fi
  echo "    direct download failed for $repo/$JRE_TAG/$ASSET (http=${code:-err})" >&2
  rm -f "$OUT.tmp"
  return 1
}

try_api() {
  local repo="$1" token="$2" asset_id code listing
  [[ -n "$token" ]] || return 1
  listing="$(curl -fsSL --connect-timeout 20 \
    -H "Authorization: Bearer $token" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/${repo}/releases/tags/${JRE_TAG}" 2>/dev/null || true)"
  [[ -n "$listing" ]] || return 1
  if command -v python3 >/dev/null 2>&1; then
    asset_id="$(printf '%s' "$listing" | python3 -c '
import json, sys
name = sys.argv[1]
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(0)
for a in data.get("assets", []):
    if a.get("name") == name:
        print(a.get("url", ""))
        break
' "$ASSET" || true)"
  else
    asset_id="$(printf '%s' "$listing" | tr '{},' '\n\n\n' | awk -v name="$ASSET" '
      /"name":/ { gsub(/.*"name": *"/, ""); gsub(/".*/, ""); cur=$0 }
      /"url":/ && cur == name { gsub(/.*"url": *"/, ""); gsub(/".*/, ""); print; exit }
    ' || true)"
  fi
  [[ -n "$asset_id" ]] || return 1
  code="$(curl -sSL --retry 2 --connect-timeout 20 \
    -H "Authorization: Bearer $token" \
    -H "Accept: application/octet-stream" \
    -o "$OUT.tmp" -w '%{http_code}' "$asset_id" || true)"
  if [[ "$code" == "200" ]] && is_valid "$OUT.tmp"; then
    mv -f "$OUT.tmp" "$OUT"
    echo "==> downloaded $ASSET from $repo (api)"
    return 0
  fi
  echo "    api download failed for $repo/$JRE_TAG/$ASSET (http=${code:-err})" >&2
  rm -f "$OUT.tmp"
  return 1
}

fetched=0
for repo in "${JRE_REPOS[@]}"; do
  [[ "$fetched" == "1" ]] && break
  echo "==> trying JRE source: $repo"
  if try_direct "$repo"; then fetched=1; break; fi
  if command -v gh >/dev/null 2>&1; then
    rm -f "$TMP/$ASSET"
    if gh release download "$JRE_TAG" --repo "$repo" -p "$ASSET" -D "$TMP" 2>/dev/null \
      && is_valid "$TMP/$ASSET"; then
      mv -f "$TMP/$ASSET" "$OUT"
      echo "==> downloaded $ASSET from $repo (gh)"
      fetched=1
      break
    fi
  fi
  token="${GH_TOKEN:-${GITHUB_TOKEN:-}}"
  if [[ -z "$token" ]] && command -v gh >/dev/null 2>&1; then
    token="$(gh auth token 2>/dev/null || true)"
  fi
  if try_api "$repo" "$token"; then fetched=1; break; fi
done

if [[ "$fetched" != "1" ]]; then
  echo "ERROR: failed to download ${JRE_TAG}/${ASSET} from: ${JRE_REPOS[*]}" >&2
  exit 1
fi

echo "==> extracting $ASSET ($(du -h "$OUT" | awk '{print $1}'))"
mkdir -p "$TMP/x"
tar -xf "$OUT" -C "$TMP/x"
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
