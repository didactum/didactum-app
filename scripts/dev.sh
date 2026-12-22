#!/usr/bin/env bash
# Developer entry point.
#   up          check the toolchain and the JS dependencies
#   gate        the same checks CI runs, in the same order
#   verify-mcp  build headless + MCP binaries and run live MCP verification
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
  # One test thread per core, each with its own library: macOS's default of 256 open files is too few.
  ulimit -n 10240 2>/dev/null || true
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

verify_mcp() {
  local step
  run() { step="$1"; shift; echo "==> $step"; "$@"; }
  trap 'echo "VERIFY-MCP FAILED at: $step" >&2' ERR
  if [[ ! -f assets/runtime.js || ! -f assets/kit.js || ! -f assets/kit.css ]]; then
    run "build assets" node scripts/build-assets.mjs
  fi
  run "build didactum_headless + didactum-mcp" \
    cargo build -p didactum-desktop --bin didactum_headless -p didactum-mcp --bin didactum-mcp --locked
  run "live MCP harness" node scripts/verify-live-mcp.mjs "$@"
  echo "VERIFY-MCP PASSED"
}

case "${1:-}" in
  up) up ;;
  gate) gate ;;
  verify-mcp) shift; verify_mcp "$@" ;;
  *) echo "usage: scripts/dev.sh up|gate|verify-mcp" >&2; exit 2 ;;
esac
