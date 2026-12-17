#!/usr/bin/env bash
# Run baseline shaped-upload scenarios from any checkout.
#
# Each scenario drives the real TUS upload engine over a simulated link
# (shared token bucket bandwidth + RTT latency), with and without a fake
# Cloudflare edge. Extra args are forwarded to the selected script.
#
# Usage:
#   scripts/run-upload-sim.sh [baseline|cf|congested|all]
#
# Examples:
#   scripts/run-upload-sim.sh            # baseline + cf
#   scripts/run-upload-sim.sh congested  # slow 3G-ish link, 2 MiB file
#
# Set JS_ROOT=/path/to/js to test a patched copy of the upload engine.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="${1:-all}"
shift || true

run() {
  echo "==> $*"
  "$@"
}

baseline() {
  run node "$ROOT/scripts/shaped-upload-test.mjs" 1048576 125000 300 "$@"
}

cf() {
  run node "$ROOT/scripts/shaped-cf-upload-test.mjs" 1048576 125000 300 125000 104857600 "$@"
}

congested() {
  run node "$ROOT/scripts/shaped-upload-test.mjs" 2097152 50000 600 "$@"
}

case "$MODE" in
  baseline) baseline "$@" ;;
  cf) cf "$@" ;;
  congested) congested "$@" ;;
  all)
    baseline "$@"
    cf "$@"
    ;;
  *)
    echo "unknown mode: $MODE (expected baseline|cf|congested|all)" >&2
    exit 2
    ;;
esac
