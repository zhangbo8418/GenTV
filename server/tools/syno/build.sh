#!/usr/bin/env bash
# Build GenTVServer for Synology DSM 7.2 using the official Synology Toolkit
# (cross gcc + DSM sysroot), exactly like the KOTV CI:
#   - Rust server binary  (x86_64/aarch64-unknown-linux-gnu, linked with Toolkit gcc + sysroot)
#   - DSM webman CGI      (index.cgi / proxy.cgi, compiled with Toolkit gcc + sysroot)
#   - JRE for APK signing (OpenJDK 21 built with the same Toolkit, from KOTV syno-rt-jre cache)
#
# Usage:
#   server/tools/syno/build.sh <geminilake|rtd1296> <out-dir>
#
# Outputs:
#   <out-dir>/gentv-server
#   <out-dir>/ui/index.cgi, <out-dir>/ui/proxy.cgi
#   <out-dir>/jre/ (bin/java, lib/, ...)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
# shellcheck source=toolkit.sh
source "$ROOT/server/tools/syno/toolkit.sh"

PLATFORM="${1:?usage: build.sh <geminilake|rtd1296> <out-dir>}"
OUT="${2:?usage: build.sh <geminilake|rtd1296> <out-dir>}"
read -r ARCH RUST_TARGET <<<"$(gentv_syno_plat_meta "$PLATFORM")"
mkdir -p "$OUT"

echo "==> GenTVServer Synology Toolkit build: platform=$PLATFORM arch=$ARCH target=$RUST_TARGET"

# 1) Toolkit (pkgscripts-ng + EnvDeploy) ------------------------------------
ENV_DIR="$(gentv_syno_env_dir "$PLATFORM")"
if [[ ! -d "$ENV_DIR/usr/local" ]]; then
  "$ROOT/server/tools/syno/deploy-toolkit.sh" "$PLATFORM" >/dev/null
fi
gentv_syno_export_toolchain "$ENV_DIR"
echo "    CC=$CC"
echo "    SYSROOT=$SYSROOT"

# 2) Rust server binary (Toolkit gcc + DSM sysroot) -------------------------
TARGET_UPPER="$(echo "$RUST_TARGET" | tr '[:lower:]-' '[:upper:]_')"
TARGET_UNDER="$(echo "$RUST_TARGET" | tr '-' '_')"

if command -v rustup >/dev/null 2>&1 \
  && ! rustup target list --installed 2>/dev/null | grep -qx "$RUST_TARGET"; then
  echo "==> rustup target add $RUST_TARGET"
  rustup target add "$RUST_TARGET"
fi

# Target-specific C toolchain for crates with C/asm (sqlite3, ring, ...).
export "CARGO_TARGET_${TARGET_UPPER}_LINKER=$CC"
export "CARGO_TARGET_${TARGET_UPPER}_AR=$AR"
export "CC_${TARGET_UNDER}=$CC"
export "CXX_${TARGET_UNDER}=$CXX"
export "AR_${TARGET_UNDER}=$AR"
export "CFLAGS_${TARGET_UNDER}=--sysroot=${SYSROOT} -O2 -pipe"
export "CXXFLAGS_${TARGET_UNDER}=--sysroot=${SYSROOT} -O2 -pipe"
export "RUSTFLAGS=${RUSTFLAGS:-} -C link-arg=--sysroot=${SYSROOT} -C link-arg=-Wl,-O1 -C link-arg=-static-libgcc"
export CARGO_INCREMENTAL=0

echo "==> cargo build --release --target $RUST_TARGET"
cargo build --release --locked --manifest-path "$ROOT/server/Cargo.toml" --target "$RUST_TARGET"
cp -f "$ROOT/server/target/$RUST_TARGET/release/gentv-server" "$OUT/gentv-server"
chmod 755 "$OUT/gentv-server"
echo "    binary: $OUT/gentv-server ($(du -h "$OUT/gentv-server" | awk '{print $1}'))"

# 3) DSM CGI (Toolkit gcc + sysroot, dynamic against DSM glibc) --------------
echo "==> building CGI with Toolkit gcc"
GENTV_CGI_STATIC=0 CFLAGS="--sysroot=${SYSROOT} -O2 -pipe" LDFLAGS="--sysroot=${SYSROOT} -Wl,-O1 -static-libgcc" \
  CC="$CC" "$ROOT/server/tools/build_ui_cgi.sh" "$ARCH" "$OUT/ui"
chmod 755 "$OUT/ui/index.cgi" "$OUT/ui/proxy.cgi"

# 4) Toolkit-built JRE for APK signing --------------------------------------
"$ROOT/server/tools/syno/fetch-jre.sh" "$ARCH" "$OUT/jre"

# 5) Sanity report -----------------------------------------------------------
echo "==> build report"
file "$OUT/gentv-server" "$OUT/ui/index.cgi" "$OUT/ui/proxy.cgi" "$OUT/jre/bin/java" || true
if command -v readelf >/dev/null 2>&1; then
  echo "--- gentv-server NEEDED ---"
  readelf -d "$OUT/gentv-server" | grep -E 'NEEDED|RPATH|RUNPATH' || true
  echo "--- highest GLIBC symbol versions (must be <= ${GENTV_SYNO_GLIBC_VER}) ---"
  {
    readelf -V "$OUT/gentv-server" 2>/dev/null || true
    readelf -V "$OUT/ui/index.cgi" 2>/dev/null || true
    readelf -V "$OUT/ui/proxy.cgi" 2>/dev/null || true
  } | grep -oE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' | sort -uV | tail -5 || true
fi
echo "==> done: $OUT"
