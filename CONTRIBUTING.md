# Contributing to Didactum

Thank you for helping build Didactum! Bug fixes, hardware reports, new inference engine backends, Study Kit components, UI polish, translations, and documentation are all welcome — whether it is a 2-line typo fix or a full new backend.

We keep the technical bar clear and the pull-request process relaxed: **you do not need prior permission to open a PR**, small drive-by improvements are always appreciated, and **AI-assisted PRs are explicitly welcome** as long as you understand what changed and verified it works.

## High-Impact Areas Right Now

If you are looking for somewhere to jump in, these are our biggest community priorities:

1. **Hardware & Model Testing (especially MacBook Neo & 8–16 GB Macs):**
   - Try Didactum with Gemma 4 12B, Qwen 3.5 9B, or Inkling on MacBook Neo, M1/M2/M3/M4 Macs, and share memory footprint, tokens/sec, and any rough edges in an issue or discussion.
2. **Additional Local Inference Engines:**
   - Didactum ships with first-class [oMLX](https://github.com/jundot/omlx) support, and the tutor client already speaks standard OpenAI-compatible SSE + tool calling (`crates/tutor/src/client.rs`).
   - We would love PRs adding auto-discovery and model management for **Ollama**, **llama.cpp (`llama-server`)**, **LM Studio**, **MLX-LM**, **vLLM**, or custom OpenAI-compatible endpoints.
3. **Interactive Study Kit & Translations:**
   - New offline-first interactive learning widgets in `runtime/`, syllabus packs, or refinements across our 12 supported languages (`web/src/i18n/locales/`).

## Getting Started

Didactum targets macOS on Apple Silicon (macOS 14.0+, Node.js 20+, stable Rust, and Xcode Command Line Tools).

```bash
git clone https://github.com/<your-username>/didactum-app.git
cd didactum-app
git checkout -b fix/describe-your-change
scripts/dev.sh up        # verify toolchain, install JS deps, build runtime/web assets
npm run dev              # launch Didactum in development
```

> Tip: On 16–24 GB Macs, prefix Cargo builds with `CARGO_BUILD_JOBS=2` to keep the system responsive during full Rust builds.

## Repository Layout

| Path | Responsibility |
| --- | --- |
| `crates/protocol` | Shared types, brand constants, validation, strict offline CSP |
| `crates/content` | Local blob store, loopback content server, bootstrap injection |
| `crates/db` | SQLite knowledge base, FTS5 search, SM-2 spaced repetition, concept graph |
| `crates/omlx` | Hardware probe, model catalog, oMLX installer & supervisor |
| `crates/tutor` | PDFKit / Apple Vision OCR / ImageIO ingestion, OpenAI SSE client, tutor tools, HTML sanitizer |
| `crates/airplay-bridge` | Isolated AirPlay screen-mirroring sidecar (separate Cargo workspace) |
| `runtime/` | Sandboxed Study Kit JS/CSS (`<= 22,250 B` gzip budget) |
| `src-tauri/` | Tauri v2 shell, command dispatcher, LAN Cast receiver/sender, Teacher Sight, Kiosk Mode, updater |
| `web/` | Preact Study Studio UI, i18n catalogs, and Vitest suite |

## Coding Guidelines & Key Invariants

- **Keep changes focused:** One clear fix or coherent feature per PR makes review fast. (For very large architectural rewrites, opening a quick issue first can save you time — though draft PRs are always fine too!)
- **Strict Offline & Privacy First:** Explainers and the Study Kit must never load external CDNs, fonts, or scripts. All telemetry is opt-in and PII-free.
- **Study Kit Size Budget:** `runtime/` builds to a compact bundle (`runtime.js + kit.js + kit.css <= 22,250 B` gzip). Run `npm --prefix runtime test` after editing `runtime/`.
- **Zero-Leak Hygiene Gate:** Run `node scripts/check-hygiene.mjs` before pushing. It guards against accidental hardcoded local paths, private IPs, tokens, or external CDN URLs.
- **Scoped CSS:** Avoid unscoped generic state-class descendant selectors (e.g., `.waiting span`, `.active div`) in `web/src/styles/` so unrelated dialogs never collide. A static test in `web/tests/cast-stage.test.tsx` enforces this automatically.
- **Licensing:** Keep third-party license notices intact. New code in the main workspace is MIT-licensed. (LGPL AirPlay code stays isolated in `crates/airplay-bridge`.)

## Testing Your Change

Run the tests closest to what you changed first:

```bash
# Web UI (Preact + Vitest + TypeScript)
npm --prefix web run typecheck
npm --prefix web test

# Study Kit runtime + gzip budget check
npm --prefix runtime test

# Rust workspace (or target one crate, e.g. -p tutor)
CARGO_BUILD_JOBS=2 cargo test --workspace
CARGO_BUILD_JOBS=2 cargo clippy --workspace --all-targets -- -D warnings

# AirPlay sidecar (when editing crates/airplay-bridge)
CARGO_BUILD_JOBS=2 cargo test --manifest-path crates/airplay-bridge/Cargo.toml

# Hygiene scan
node scripts/check-hygiene.mjs
```

Or run everything CI runs in one shot:

```bash
scripts/dev.sh gate
```

## Opening a Pull Request

We try to make contributing painless:

1. **Describe what changed and why** in plain English (a few bullet points are plenty).
2. **Share what you tested** (commands run, Mac model/RAM if relevant).
3. **Add a screenshot or short clip** if your change is visual — helpful for reviewers, though never a blocker for tiny text or CSS fixes.
4. **Don't stress over perfection** — open a draft or ready PR early and we will happily polish details together.

## Using AI Coding Agents?

Point your agent at [`llms.txt`](llms.txt) for a concise map of the codebase, commands, and invariants.

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE) (or the applicable crate license for `crates/airplay-bridge`).
