#!/usr/bin/env bash
# Atomic self-deployment helper for Kamimusuhi on agent-laptop / workstation nodes.
# Safe to call from Mio via host_exec: avoids ETXTBSY on running binaries by staging
# to a temporary sibling file and atomically renaming, saves timestamped rollback
# copies, and runs `kamimusuhi check-config` before returning.
set -euo pipefail

REPO_DIR="${KAMIMUSUHI_REPO:-/home/eightman/src/kamimusuhi-git}"
BIN_DIR="${KAMIMUSUHI_BIN_DIR:-/srv/kamimusuhi/runtime/bin}"
BACKUP_BASE="${KAMIMUSUHI_BACKUP_DIR:-/srv/kamimusuhi/backups/bin}"
CONFIG_PATH="${KAMIMUSUHI_CONFIG:-/srv/kamimusuhi/config/resident.json}"
PROFILE="${KAMIMUSUHI_PROFILE:-release}"
CARGO_BIN="${CARGO_BIN:-$HOME/.cargo/bin/cargo}"

if ! command -v "$CARGO_BIN" >/dev/null 2>&1; then
  CARGO_BIN="cargo"
fi

# Binaries to build & install (override with args, e.g. `deploy-self.sh kamimusuhi kamimusuhi-runtime`)
if [ "$#" -gt 0 ]; then
  TARGETS=("$@")
else
  TARGETS=("kamimusuhi" "kamimusuhi-runtime")
fi

cd "$REPO_DIR"

PKG_ARGS=()
for bin in "${TARGETS[@]}"; do
  case "$bin" in
    kamimusuhi)         PKG_ARGS+=("-p" "kamimusuhi-resident" "--bin" "kamimusuhi") ;;
    kamimusuhi-runtime) PKG_ARGS+=("-p" "kamimusuhi-runtime" "--bin" "kamimusuhi-runtime") ;;
    k-core)             PKG_ARGS+=("-p" "kamimusuhi-kcore" "--bin" "k-core") ;;
    kamimusuhi-discord) PKG_ARGS+=("-p" "kamimusuhi-discord" "--bin" "kamimusuhi-discord") ;;
    kamimusuhi-slack)   PKG_ARGS+=("-p" "kamimusuhi-slack" "--bin" "kamimusuhi-slack") ;;
    *)
      echo "unsupported target binary: $bin" >&2
      exit 2
      ;;
  esac
done

BUILD_FLAGS=()
TARGET_SUBDIR="debug"
if [ "$PROFILE" = "release" ]; then
  BUILD_FLAGS+=("--release")
  TARGET_SUBDIR="release"
fi

echo "==> Building ${TARGETS[*]} ($PROFILE) in $REPO_DIR"
CARGO_INCREMENTAL=0 "$CARGO_BIN" build "${BUILD_FLAGS[@]}" "${PKG_ARGS[@]}"

TS="$(date -u +%Y%m%dT%H%M%SZ)"
ROLLBACK_DIR="$BACKUP_BASE/rollback-$TS"
mkdir -p "$ROLLBACK_DIR" "$BIN_DIR"

for bin in "${TARGETS[@]}"; do
  SRC="$REPO_DIR/target/$TARGET_SUBDIR/$bin"
  DST="$BIN_DIR/$bin"
  if [ ! -x "$SRC" ]; then
    echo "built binary missing or not executable: $SRC" >&2
    exit 1
  fi
  if [ -f "$DST" ]; then
    cp -p "$DST" "$ROLLBACK_DIR/$bin"
  fi
  TMP="$BIN_DIR/.${bin}.new.$$"
  install -m 755 "$SRC" "$TMP"
  mv -f "$TMP" "$DST"
  echo "installed $DST (backup in $ROLLBACK_DIR/$bin)"
done

if [ -x "$BIN_DIR/kamimusuhi" ] && [ -f "$CONFIG_PATH" ]; then
  echo "==> Verifying config with $BIN_DIR/kamimusuhi check-config"
  "$BIN_DIR/kamimusuhi" check-config --config "$CONFIG_PATH"
fi

echo "==> Atomic deploy complete. Next: call self_inspect(action='restart', accept_identity=true) to activate."
