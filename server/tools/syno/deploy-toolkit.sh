#!/usr/bin/env bash
# Deploy the Synology DSM 7.2 Toolkit (pkgscripts-ng + EnvDeploy) for GenTVServer.
# Usage: server/tools/syno/deploy-toolkit.sh <geminilake|rtd1296>
# Cache dir: $GENTV_TOOLKIT_ROOT (default: <repo>/.toolkit)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
# shellcheck source=toolkit.sh
source "$ROOT/server/tools/syno/toolkit.sh"

PLATFORM="${1:?usage: deploy-toolkit.sh <geminilake|rtd1296>}"
gentv_syno_plat_meta "$PLATFORM" >/dev/null

TOOLKIT_ROOT="$(gentv_syno_toolkit_root)"
PKGSCRIPT="$TOOLKIT_ROOT/pkgscripts-ng"
DSM_VER="${GENTV_SYNO_DSM_VER}"
ENV_DIR="$(gentv_syno_env_dir "$PLATFORM")"
mkdir -p "$TOOLKIT_ROOT/toolkit_tarballs" "$TOOLKIT_ROOT/build_env"

if [[ ! -d "$PKGSCRIPT/.git" ]]; then
  echo "==> clone pkgscripts-ng → $PKGSCRIPT"
  rm -rf "$PKGSCRIPT"
  git clone --depth 1 --branch "DSM${DSM_VER}" \
    https://github.com/SynologyOpenSource/pkgscripts-ng.git "$PKGSCRIPT"
else
  echo "==> pkgscripts-ng present (DSM${DSM_VER})"
fi

if [[ "${GENTV_SYNO_FORCE_DEPLOY:-}" != "1" ]] \
  && [[ -d "$ENV_DIR/usr/local" ]] \
  && find "$ENV_DIR/usr/local" -type f -name '*-gcc' 2>/dev/null | head -1 | grep -q .; then
  echo "==> toolkit env already deployed: $ENV_DIR"
  echo "$ENV_DIR"
  exit 0
fi

if [[ -d "$ENV_DIR" ]]; then
  echo "==> removing incomplete toolkit env: $ENV_DIR"
  rm -rf "$ENV_DIR"
fi

DEPLOY_FLAGS=(-v "$DSM_VER" -p "$PLATFORM")
if ls "$TOOLKIT_ROOT/toolkit_tarballs"/base_env-"${DSM_VER}"*.txz >/dev/null 2>&1 \
  && ls "$TOOLKIT_ROOT/toolkit_tarballs"/ds."${PLATFORM}"-"${DSM_VER}"*.txz >/dev/null 2>&1; then
  DEPLOY_FLAGS+=(-D)
  echo "==> using cached toolkit_tarballs (-D)"
fi

ln -sfn "$TOOLKIT_ROOT/toolkit_tarballs" "$PKGSCRIPT/../toolkit_tarballs" 2>/dev/null || true

use_docker_deploy() {
  if [[ "${GENTV_SYNO_DOCKER_DEPLOY:-}" == "1" ]]; then return 0; fi
  if [[ -n "${GITHUB_ACTIONS:-}" ]] && command -v docker >/dev/null 2>&1; then return 0; fi
  return 1
}

run_envdeploy_host() {
  echo "==> EnvDeploy on host: -v ${DSM_VER} -p ${PLATFORM}"
  (
    cd "$PKGSCRIPT"
    export TOOLKIT_ROOT
    ./EnvDeploy "${DEPLOY_FLAGS[@]}"
  )
}

run_envdeploy_docker() {
  local img="${GENTV_SYNO_DEPLOY_IMAGE:-ubuntu:22.04}"
  local flags_str
  flags_str="$(printf '%q ' "${DEPLOY_FLAGS[@]}")"
  echo "==> EnvDeploy in privileged Docker ($img): -v ${DSM_VER} -p ${PLATFORM}"
  # shellcheck disable=SC2086
  docker run --rm --privileged \
    -v "$TOOLKIT_ROOT:/toolkit" \
    -w /toolkit/pkgscripts-ng \
    -e TOOLKIT_ROOT=/toolkit \
    "$img" \
    bash -lc "
      set -euo pipefail
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq
      apt-get install -y -qq python3 python3-pip git xz-utils ca-certificates >/dev/null
      ./EnvDeploy ${flags_str}
    "
}

if use_docker_deploy; then
  run_envdeploy_docker
else
  if ! run_envdeploy_host; then
    echo "WARN: host EnvDeploy failed; retry in privileged Docker" >&2
    if ! command -v docker >/dev/null 2>&1; then
      echo "ERROR: EnvDeploy failed and docker unavailable" >&2
      exit 1
    fi
    rm -rf "$ENV_DIR"
    run_envdeploy_docker
  fi
fi

if [[ ! -d "$ENV_DIR" ]]; then
  ALT="$(cd "$PKGSCRIPT/.." && pwd)/build_env/ds.${PLATFORM}-${DSM_VER}"
  if [[ -d "$ALT" && "$ALT" != "$ENV_DIR" ]]; then
    mkdir -p "$(dirname "$ENV_DIR")"
    ln -sfn "$ALT" "$ENV_DIR"
  fi
fi

if [[ ! -d "$ENV_DIR" ]]; then
  echo "ERROR: EnvDeploy finished but missing $ENV_DIR" >&2
  ls -la "$TOOLKIT_ROOT/build_env" 2>/dev/null || true
  exit 1
fi

if ! gentv_syno_export_toolchain "$ENV_DIR" >/dev/null; then
  echo "ERROR: toolkit deployed but gcc/sysroot unusable: $ENV_DIR" >&2
  ls -la "$ENV_DIR/usr/local" 2>/dev/null | head -40 >&2 || true
  exit 1
fi

echo "==> deployed: $ENV_DIR"
echo "$ENV_DIR"
