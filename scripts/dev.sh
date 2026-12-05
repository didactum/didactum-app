#!/usr/bin/env bash
# Developer entry point.
#   up    check the toolchain and the JS dependencies
#   gate  the same checks CI runs, in the same order
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

need() { command -v "$1" >/dev/null 2>&1 || { echo "missing: $1 ($2)" >&2; exit 1; }; }

up() {
  [[ "$(uname -s)" == Darwin ]] || echo "warning: Didactum targets macOS on Apple Silicon" >&2
  need node "https://nodejs.org"
  need npm "ships with node"
  need cargo "https://rustup.rs"
  node -e 'if (+process.versions.node.split(".")[0] < 20) { console.error("node >= 20 required"); process.exit(1) }'
  for dir in . runtime web; do
    if [[ ! -d "$dir/node_modules" ]]; then
      echo "installing JS dependencies in $dir"
      (cd "$dir" && npm ci)
    fi
  done
  node scripts/build-assets.mjs
  echo "ready: node $(node -v), $(cargo --version)"
}

gate() {
  local step
  run() { step="$1"; shift; echo "==> $step"; "$@"; }
  trap 'echo "GATE FAILED at: $step" >&2' ERR
  run "build assets"   node scripts/build-assets.mjs
  run "hygiene"        node scripts/check-hygiene.mjs
  run "runtime tests"  bash -c 'cd runtime && npm test'
  run "web typecheck"  bash -c 'cd web && npm run typecheck'
  run "web tests"      bash -c 'cd web && npm test'
  run "clippy"         cargo clippy --workspace --all-targets --locked -- -D warnings
  run "cargo test"     cargo test --workspace --locked
  echo "GATE PASSED"
}

case "${1:-}" in
  up) up ;;
  gate) gate ;;
  *) echo "usage: scripts/dev.sh up|gate" >&2; exit 2 ;;
esac
