#!/usr/bin/env bash
# Developer entry point.
#   up          check the toolchain and the JS dependencies
#   gate        the same checks CI runs, in the same order
#   app [name]  build and run a local desktop instance on an isolated library
#   verify-mcp  build headless + MCP binaries and run live MCP verification
set -euo pipefail
cd "$(dirname "$0")/.."
# sccache cannot cache incremental builds, so the two are switched together.
# RUSTC_WRAPPER='' opts out.
if [[ -z "${RUSTC_WRAPPER+x}" ]] && command -v sccache >/dev/null 2>&1; then
  export RUSTC_WRAPPER=sccache
fi
if [[ "${RUSTC_WRAPPER:-}" == *sccache ]]; then
  export CARGO_INCREMENTAL=0
fi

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
  run "release script tests" node --test scripts/distribute-local.test.mjs
  run "runtime typecheck" bash -c 'cd runtime && npm run typecheck'
  run "runtime tests"  bash -c 'cd runtime && npm test'
  run "web typecheck"  bash -c 'cd web && npm run typecheck'
  run "web tests"      bash -c 'cd web && npm test'
  run "clippy"         cargo clippy --workspace --all-targets --locked -- -D warnings
  if cargo nextest --version >/dev/null 2>&1; then
    run "tests"        cargo nextest run --cargo-profile ci --profile ci --workspace --no-fail-fast --locked
    run "native control selftest" cargo test --workspace --profile ci --test control_native --locked
    run "doc tests"    cargo test --doc --workspace --profile ci --locked
  else
    run "cargo test"   cargo test --workspace --profile ci --locked
  fi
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
    const sameFile = (a, b) => a.dev === b.dev && a.ino === b.ino;
    function splitExisting(target) {
      let cur = path.resolve(target);
      const tail = [];
      while (!fs.existsSync(cur)) {
        const parent = path.dirname(cur);
        if (parent === cur) break;
        tail.unshift(path.basename(cur));
        cur = parent;
      }
      return { base: cur, stat: fs.existsSync(cur) ? fs.statSync(cur) : null, tail };
    }
    function ancestorStats(dir) {
      const out = [];
      let cur = dir;
      while (true) {
        if (fs.existsSync(cur)) out.push(fs.statSync(cur));
        const parent = path.dirname(cur);
        if (parent === cur) break;
        cur = parent;
      }
      return out;
    }
    const data = splitExisting(process.argv[1]);
    const plat = splitExisting(process.argv[2]);
    let blocked = false;
    if (plat.tail.length === 0 && plat.stat) {
      // Platform data dir exists: compare by (dev, ino) across data_dir and all existing ancestors.
      blocked = ancestorStats((fs.realpathSync.native || fs.realpathSync)(data.base)).some((st) => sameFile(st, plat.stat));
    } else if (plat.stat && data.stat && sameFile(data.stat, plat.stat)) {
      // Platform data dir does not exist yet under a real parent: check remaining segments under it.
      const norm = process.platform === "darwin" || process.platform === "win32"
        ? (s) => s.toLowerCase()
        : (s) => s;
      if (data.tail.length >= plat.tail.length) {
        blocked = plat.tail.every((seg, i) => norm(data.tail[i]) === norm(seg));
      }
    }
    if (blocked) {
      console.error(`refusing to launch dev app against platform data dir: ${path.resolve(process.argv[1])}`);
      process.exit(1);
    }
    const realpath = fs.realpathSync.native || fs.realpathSync;
    const out = data.stat ? path.join(realpath(data.base), ...data.tail) : path.resolve(process.argv[1]);
    process.stdout.write(out);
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
  if [[ -n "${DIDACTUM_LOCAL_ENGINE_URL:-}" ]]; then
    export DIDACTUM_LOCAL_ENGINE_URL
  else
    unset DIDACTUM_LOCAL_ENGINE_URL
  fi
  if [[ -n "${DIDACTUM_LOCAL_ENGINE_API_KEY:-}" ]]; then
    export DIDACTUM_LOCAL_ENGINE_API_KEY
  else
    unset DIDACTUM_LOCAL_ENGINE_API_KEY
  fi

  local target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
  if [[ "$target_dir" != /* ]]; then
    target_dir="$PWD/$target_dir"
  fi
  exec "$target_dir/debug/didactum-desktop"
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
  if [[ $# -eq 0 ]]; then
    run "lesson through MCP" node scripts/lesson-through-mcp.mjs
  fi
  echo "VERIFY-MCP PASSED"
}

case "${1:-}" in
  up) up ;;
  gate) gate ;;
  app) shift; app "$@" ;;
  verify-mcp) shift; verify_mcp "$@" ;;
  *) echo "usage: scripts/dev.sh up|gate|app [name]|verify-mcp" >&2; exit 2 ;;
esac
