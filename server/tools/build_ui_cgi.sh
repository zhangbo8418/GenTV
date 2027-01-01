#!/bin/sh
# Build static DSM CGI binaries (index.cgi + proxy.cgi) for one architecture.
#
# Usage:
#   server/tools/build_ui_cgi.sh <x86_64|aarch64> <out-dir>
#
# Compiler selection:
#   - env CC overrides everything (e.g. Synology Toolkit gcc, or "zig cc -target ...")
#   - env CFLAGS / LDFLAGS are forwarded to the compiler (used for --sysroot)
#   - env GENTV_CGI_STATIC=0 links dynamically against the toolchain sysroot
#     (default is -static for musl/zig builds)
#   - otherwise x86_64 -> x86_64-linux-musl-gcc (musl-tools)
#               aarch64 -> aarch64-linux-musl-gcc
#   - falls back to zig cc when available, then host gcc for x86_64.
set -eu

ARCH="${1:?usage: $0 <x86_64|aarch64> <out-dir>}"
OUT="${2:?usage: $0 <x86_64|aarch64> <out-dir>}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SRC="${ROOT}/server/ui"

mkdir -p "${OUT}"

EXTRA_CFLAGS="${CFLAGS:-}"
EXTRA_LDFLAGS="${LDFLAGS:-}"
STATIC_FLAG="-static"
if [ "${GENTV_CGI_STATIC:-1}" = "0" ]; then
    STATIC_FLAG=""
fi

compile() {
    name="$1"
    src="$2"
    dst="${OUT}/${name}"
    if [ -n "${CC:-}" ]; then
        # shellcheck disable=SC2086
        ${CC} ${EXTRA_CFLAGS} -O2 -Wall ${STATIC_FLAG} -s -o "${dst}" "${src}" ${EXTRA_LDFLAGS}
    elif [ "${ARCH}" = "x86_64" ] && command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then
        x86_64-linux-musl-gcc -O2 -Wall -static -s -o "${dst}" "${src}"
    elif [ "${ARCH}" = "x86_64" ] && command -v musl-gcc >/dev/null 2>&1; then
        musl-gcc -O2 -Wall -static -s -o "${dst}" "${src}"
    elif [ "${ARCH}" = "aarch64" ] && command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
        aarch64-linux-musl-gcc -O2 -Wall -static -s -o "${dst}" "${src}"
    elif command -v zig >/dev/null 2>&1; then
        zig cc -target "${ARCH}-linux-musl" -O2 -Wall -static -s -o "${dst}" "${src}"
    elif [ "${ARCH}" = "x86_64" ] && command -v gcc >/dev/null 2>&1; then
        gcc -O2 -Wall -static -s -o "${dst}" "${src}"
    else
        echo "no C compiler for ${ARCH} (set CC or install musl cross gcc / zig)" >&2
        exit 1
    fi
    chmod 755 "${dst}"
}

compile index.cgi "${SRC}/index.c"
compile proxy.cgi "${SRC}/proxy.c"
echo "built CGI for ${ARCH} -> ${OUT}"
