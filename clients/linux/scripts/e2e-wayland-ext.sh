#!/usr/bin/env bash
# Private mode over ext-image-copy-capture on the Wayland desktop you run it
# from (COSMIC, Sway 1.12+, labwc 0.20+): two GTK fixture windows, the target
# and another app fullscreen on top of it, for a few seconds. Only the
# fixtures' windows are captured, and the frames stay in the test; nothing is
# typed or clicked. Needs at-spi2-core and PyGObject with GTK 3.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
FIXTURE_PYTHON=${FIXTURE_PYTHON:-/usr/bin/python3}

if [ -z "${WAYLAND_DISPLAY:-}" ]; then
  echo "e2e-wayland-ext.sh runs from a Wayland session" >&2
  exit 2
fi
mkdir -p "$ROOT/.scratch"
SCRATCH=$(mktemp -d "$ROOT/.scratch/wayland-ext.XXXXXXXX")
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  rm -rf -- "$SCRATCH"
}
trap cleanup EXIT

start_fixture() { # status name color [flags]
  local status=$1 name=$2 color=$3
  shift 3
  GDK_BACKEND=wayland NO_AT_BRIDGE=0 "$FIXTURE_PYTHON" "$ROOT/clients/linux/fixtures/gtk_fixture.py" \
    "$status" --name "$name" --color "$color" "$@" >"$status.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 200); do
    [ -s "$status" ] && return 0
    sleep 0.05
  done
  echo "fixture $name did not start:" >&2
  cat "$status.log" >&2
  exit 1
}

start_fixture "$SCRATCH/target.json" freefall-fixture '#2050c0'
start_fixture "$SCRATCH/other.json" freefall-other '#e02020' --fullscreen
sleep 1

export FREEFALL_WAYLAND_EXT_LIVE=1
export FREEFALL_FIXTURE_STATUS="$SCRATCH/target.json"
export FREEFALL_OTHER_STATUS="$SCRATCH/other.json"
unset FREEFALL_WAYLAND_CAPTURE
cargo test --locked --manifest-path "$ROOT/clients/Cargo.toml" -p freefall-linux --test wayland_ext_live -- --nocapture
