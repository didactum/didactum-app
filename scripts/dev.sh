#!/usr/bin/env bash
# Developer entry point.
#   up          check the toolchain and the JS dependencies
#   gate        the same checks CI runs, in the same order
#   app [name]  build and run a local desktop instance on an isolated library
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

app() {
  local name="${1:-}"
  local data_dir
  if [[ -n "$name" ]]; then
    data_dir="$PWD/.dev-library/$name"
  elif [[ -n "${DIDACTUM_DATA_DIR:-}" ]]; then
    data_dir="$DIDACTUM_DATA_DIR"
  else
    data_dir="$PWD/.dev-library/default"
  fi

  local platform_data_dir
  if [[ -n "${DIDACTUM_PLATFORM_DATA_DIR:-}" ]]; then
    platform_data_dir="$DIDACTUM_PLATFORM_DATA_DIR"
  elif [[ "$(uname -s)" == Darwin ]]; then
    platform_data_dir="${HOME:?HOME must be set}/Library/Application Support/didactum"
  else
    platform_data_dir="${XDG_DATA_HOME:-${HOME:?HOME must be set}/.local/share}/didactum"
  fi

  # Guard: never allow dev launch to resolve to or inside the learner's platform data folder.
  data_dir="$(node -e '
    const fs = require("node:fs");
    const path = require("node:path");
    const realpath = fs.realpathSync.native || fs.realpathSync;
    function canonical(target) {
      let cur = path.resolve(target);
      const tail = [];
      while (!fs.existsSync(cur)) {
        const parent = path.dirname(cur);
        if (parent === cur) break;
        tail.unshift(path.basename(cur));
        cur = parent;
      }
      const base = fs.existsSync(cur) ? realpath(cur) : cur;
      return path.join(base, ...tail);
    }
    const resolvedData = canonical(process.argv[1]);
    const resolvedPlatform = canonical(process.argv[2]);
    const fold = process.platform === "darwin" || process.platform === "win32"
      ? (p) => p.toLowerCase()
      : (p) => p;
    const rel = path.relative(fold(resolvedPlatform), fold(resolvedData));
    let sameOrInside = rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
    if (!sameOrInside && fs.existsSync(resolvedData) && fs.existsSync(resolvedPlatform)) {
      const sd = fs.statSync(resolvedData);
      const sp = fs.statSync(resolvedPlatform);
      if (sd.dev === sp.dev && sd.ino === sp.ino) sameOrInside = true;
    }
    if (sameOrInside) {
      console.error(`refusing to launch dev app against platform data dir: ${resolvedData}`);
      process.exit(1);
    }
    process.stdout.write(resolvedData);
  ' "$data_dir" "$platform_data_dir")"

  if [[ ! -f assets/runtime.js || ! -f assets/kit.js || ! -f assets/kit.css || ! -f web/dist/index.html ]]; then
    node scripts/build-assets.mjs
  fi

  cargo build \
    -p didactum-desktop --bin didactum-desktop --features tauri/custom-protocol \
    -p didactum-mcp --bin didactum-mcp \
    --locked

  local inbox_dir="$data_dir/inbox"
  local sock_path="$data_dir/control.sock"
  mkdir -p "$inbox_dir"

  echo "socket: $sock_path"
  echo "attach: didactum-mcp --stdio --socket $sock_path"

  export DIDACTUM_DATA_DIR="$data_dir"
  export DIDACTUM_AIRDROP_DIR="$inbox_dir"
  export DIDACTUM_CONTROL="full"
  export DIDACTUM_UPDATE_URL="http://127.0.0.1:9/none"
  export DIDACTUM_TELEMETRY_URL="${DIDACTUM_TELEMETRY_URL:-off}"
  if [[ -n "${DIDACTUM_OMLX_URL:-}" ]]; then
    export DIDACTUM_OMLX_URL
  else
    unset DIDACTUM_OMLX_URL
  fi
  if [[ -n "${DIDACTUM_OMLX_API_KEY:-}" ]]; then
    export DIDACTUM_OMLX_API_KEY
  else
    unset DIDACTUM_OMLX_API_KEY
  fi

  exec "$PWD/target/debug/didactum-desktop"
}

verify_mcp() {
  local step
  run() { step="$1"; shift; echo "==> $step"; "$@"; }
  trap 'echo "VERIFY-MCP FAILED at: $step" >&2' ERR
  if [[ ! -f assets/runtime.js || ! -f assets/kit.js || ! -f assets/kit.css || ! -f web/dist/index.html ]]; then
    run "build assets" node scripts/build-assets.mjs
  fi
  run "build didactum_headless + didactum-mcp" \
    cargo build -p didactum-desktop --bin didactum_headless -p didactum-mcp --bin didactum-mcp --locked
  run "live MCP harness" node scripts/verify-live-mcp.mjs "$@"
  run "lesson through MCP" node scripts/lesson-through-mcp.mjs
  echo "VERIFY-MCP PASSED"
}

case "${1:-}" in
  up) up ;;
  gate) gate ;;
  app) shift; app "$@" ;;
  verify-mcp) shift; verify_mcp "$@" ;;
  *) echo "usage: scripts/dev.sh up|gate|app [name]|verify-mcp" >&2; exit 2 ;;
esac
