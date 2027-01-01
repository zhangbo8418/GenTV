#!/usr/bin/env bash
# Synology DSM 7.2 Toolkit helpers for GenTVServer.
# Mirrors the KOTV CI toolchain flow (pkgscripts-ng + EnvDeploy + cross gcc/sysroot).
# Source this file from other scripts; do not execute directly.
# shellcheck shell=bash

GENTV_SYNO_DSM_VER="${GENTV_SYNO_DSM_VER:-7.2}"
# DSM 7.2 sysroot glibc; binaries must not require newer symbols than this.
GENTV_SYNO_GLIBC_VER="${GENTV_SYNO_GLIBC_VER:-2.36}"

gentv_syno_repo_root() {
  cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd
}

gentv_syno_toolkit_root() {
  echo "${GENTV_TOOLKIT_ROOT:-$(gentv_syno_repo_root)/.toolkit}"
}

# geminilake|rtd1296 -> "arch_label rust_target"
gentv_syno_plat_meta() {
  case "$1" in
    geminilake) echo "x86_64 x86_64-unknown-linux-gnu" ;;
    rtd1296)    echo "aarch64 aarch64-unknown-linux-gnu" ;;
    *)
      echo "unsupported toolkit platform: $1 (want geminilake|rtd1296)" >&2
      return 1
      ;;
  esac
}

gentv_syno_env_dir() {
  local plat="$1" dsm="${2:-$GENTV_SYNO_DSM_VER}"
  echo "$(gentv_syno_toolkit_root)/build_env/ds.${plat}-${dsm}"
}

# Find the sysroot inside an EnvDeploy directory (x86 often "sys-root", arm "sysroot").
gentv_syno_find_sysroot() {
  local env_dir="$1" d
  for d in \
    "$env_dir/usr/local/x86_64-pc-linux-gnu/x86_64-pc-linux-gnu/sys-root" \
    "$env_dir/usr/local/x86_64-pc-linux-gnu/x86_64-pc-linux-gnu/sysroot" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnu/aarch64-unknown-linux-gnu/sys-root" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnu/aarch64-unknown-linux-gnu/sysroot" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnueabi/aarch64-unknown-linux-gnueabi/sys-root" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnueabi/aarch64-unknown-linux-gnueabi/sysroot"; do
    if [[ -d "$d/usr/include" || -d "$d/usr/lib" || -d "$d/lib" ]]; then
      echo "$d"
      return 0
    fi
  done
  d="$(find "$env_dir/usr/local" \( -type d -name 'sys-root' -o -type d -name 'sysroot' \) 2>/dev/null | head -1 || true)"
  if [[ -n "$d" && ( -d "$d/usr/include" || -d "$d/usr/lib" || -d "$d/lib" ) ]]; then
    echo "$d"
    return 0
  fi
  echo "ERROR: sysroot/sys-root not found under $env_dir/usr/local" >&2
  find "$env_dir/usr/local" -maxdepth 2 -mindepth 1 -type d 2>/dev/null | head -40 >&2 || true
  return 1
}

# Locate the Toolkit cross gcc and export CC/CXX/AR/RANLIB/STRIP/SYSROOT + flags.
gentv_syno_export_toolchain() {
  local env_dir="$1"
  local sysroot cc cxx ar ranlib strip_bin p
  sysroot="$(gentv_syno_find_sysroot "$env_dir")"

  cc=""
  for p in \
    "$env_dir/usr/local/x86_64-pc-linux-gnu/bin/x86_64-pc-linux-gnu-gcc" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnu/bin/aarch64-unknown-linux-gnu-gcc" \
    "$env_dir/usr/local/aarch64-unknown-linux-gnueabi/bin/aarch64-unknown-linux-gnueabi-gcc"; do
    if [[ -x "$p" ]]; then cc="$p"; break; fi
  done
  if [[ -z "$cc" ]]; then
    cc="$(find "$env_dir/usr/local" -type f -name '*-gcc' ! -name '*-gcc-*' 2>/dev/null | head -1 || true)"
  fi
  if [[ -z "$cc" || ! -x "$cc" ]]; then
    echo "ERROR: Toolkit gcc not found under $env_dir" >&2
    find "$env_dir/usr/local" -name '*gcc' 2>/dev/null | head -20 >&2 || true
    return 1
  fi
  cxx="${cc%gcc}g++"
  [[ -x "$cxx" ]] || cxx="${cc%-gcc}-g++"
  [[ -x "$cxx" ]] || cxx="$cc"
  ar="$(find "$(dirname "$cc")" -maxdepth 1 -type f -name '*-ar' 2>/dev/null | head -1 || true)"
  ranlib="$(find "$(dirname "$cc")" -maxdepth 1 -type f -name '*-ranlib' 2>/dev/null | head -1 || true)"
  strip_bin="$(find "$(dirname "$cc")" -maxdepth 1 -type f -name '*-strip' 2>/dev/null | head -1 || true)"

  export SYSROOT="$sysroot"
  export CC="$cc"
  export CXX="$cxx"
  export AR="${ar:-ar}"
  export RANLIB="${ranlib:-ranlib}"
  export STRIP="${strip_bin:-strip}"
  export CFLAGS="--sysroot=${SYSROOT} -O2 -pipe"
  export CXXFLAGS="--sysroot=${SYSROOT} -O2 -pipe"
  export LDFLAGS="--sysroot=${SYSROOT} -Wl,-O1"
  echo "toolchain CC=$CC SYSROOT=$SYSROOT"
}
