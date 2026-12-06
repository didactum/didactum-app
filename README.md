# Didactum

**An offline-first study studio for macOS on Apple Silicon.** A tutor that runs entirely on your
Mac, turns what you are studying into interactive explainers, and files everything into a
searchable library. No account, no cloud, no data leaving the machine.

## Download & Install (macOS Apple Silicon)

1. **Zero-Quarantine 1-Line Install (Recommended — no Gatekeeper warning):**

   ```bash
   curl -fsSL https://github.com/didactum/didactum-app/releases/latest/download/install.sh | sh
   ```

   Downloads `Didactum.app.tar.gz` without macOS quarantine flags, verifies its SHA-256 checksum and
   code signature, installs to `/Applications/Didactum.app` (or `~/Applications`), and opens
   Didactum.

2. **Installer DMG (Direct Download):**

   Download [**Didactum-Installer.dmg**](https://github.com/didactum/didactum-app/releases/latest/download/Didactum-Installer.dmg),
   open the disk image, and double-click **`Install Didactum.command`** (automatically copies to
   `/Applications`, clears download quarantine, and opens Didactum) — or drag `Didactum.app` to
   Applications.

3. **All Releases & Checksums:**

   Browse all versions, release notes, and SHA-256 manifests on
   [**GitHub Releases**](https://github.com/didactum/didactum-app/releases). Once installed,
   Didactum updates itself silently in the background from GitHub Releases (or from a local/LAN
   distribution folder).

## What it does

- **Local inference.** Didactum installs and supervises [oMLX](https://github.com/jundot/omlx) and
  serves benchmarked MLX models sized to your Mac's memory (Gemma 4 12B, Qwen, and Inkling
  families) — pick a model in the Studio menu and Didactum handles downloading and swapping
  automatically. Strict Offline Mode keeps everything on-device.
- **Study Kit explainers.** Ask a question or drop in a PDF, image, slide deck, Markdown or code,
  and the tutor builds a sandboxed interactive explainer: lessons, quizzes, flashcards, step-by-step
  walkthroughs and plots, with offline math rendering.
- **Cast & Teacher Sight.** Receive AirPlay or browser screen casts from an iPad, iPhone,
  Chromebook, or another Mac — or cast your Mac to another Didactum Mac on LAN. Teacher Sight
  watches the board (with automatic Apple Vision ANE OCR fallback for text-only models) and guides
  without handing over answers.
- **First-run & on-demand Quick Tour.** New learners get a concise 4-step walkthrough on launch,
  replayable anytime from the Studio menu.
- **Syllabus-driven library.** Import a syllabus and every explainer files under canonical subjects
  and topics, linked to its prerequisites and indexed for full-text search (`⌘K`, with facets such
  as `sub:`, `kind:`, `tag:`, `due:today`, `mastery:low`). Flashcards are scheduled with SM-2
  spaced repetition.
- **12 languages, including Arabic RTL.** The studio, menus, and tutor speak twelve languages with
  full right-to-left layout support for Arabic.
- **Multi-learner profiles.** Several learners can share one Mac — including in Kiosk Mode — each
  with their own library, conversations, mastery history, and learner profile (level, goals,
  preferred language, answer length).
- **Kiosk Mode.** A password-locked, full-screen mode that turns a student's Mac into a
  single-purpose learning studio. In classroom mode AirDrop prompts may appear over the lock; exam
  mode allows nothing but Didactum.
- **AirDrop in and out.** Photos (HEIC, PNG, JPEG), PDFs and Word documents saved to Downloads
  appear in a queue at once, even mid-answer, ready to study. "Share Didactum (AirDrop)" sends
  the app itself to a nearby Mac, without any of the sender's chats or library.
- **Silent, transparent self-updates.** Live web updates hot-swap in place with zero restart;
  native updates stage quietly in the background with automatic rollback if a build fails to boot.
- **Opt-in PII-free diagnostics.** Anonymous hardware, inference, and crash reports are off until
  enabled and only sent when Strict Offline Mode is off.
- **Portable.** Any explainer exports as a single self-contained `.html` file.

## Community Requests & Contributing

We'd love your help — PRs (including AI-assisted PRs) are warmly welcomed! See
[**CONTRIBUTING.md**](CONTRIBUTING.md) and [**llms.txt**](llms.txt).

- **Hardware testing:** Reports on **MacBook Neo** and 8–16 GB Apple Silicon Macs.
- **More local inference engines:** Support for Ollama, `llama.cpp`, LM Studio, MLX-LM, vLLM, and
  custom OpenAI-compatible servers alongside oMLX.

## Requirements

- macOS on Apple Silicon (M1 or later), 16 GB of memory or more
- Node.js 20+, Rust (stable), Xcode Command Line Tools

## Quickstart

```bash
scripts/dev.sh up        # check the toolchain, install JS dependencies, build web assets
npm run dev              # run the app in development
npm run build            # release bundle: target/release/bundle/macos/Didactum.app
```

## Verify

```bash
scripts/dev.sh gate
```

The gate runs, in order: the asset build, the hygiene scan (no CDNs, no leaked hosts, paths,
addresses or secrets in the tree or its history), the runtime and web test suites, a web
typecheck, `cargo clippy -D warnings`, and the Rust workspace tests. CI runs the same steps.

## Layout

| Path | What it holds |
| --- | --- |
| `crates/protocol` | Brand constants, shared types, validation, the strict offline CSP |
| `crates/content` | Blob store, the loopback content server, bootstrap injection |
| `crates/db` | SQLite knowledge base: FTS5 search, SM-2 scheduling, prerequisite graph, export |
| `crates/omlx` | Hardware probe, model catalog, oMLX installer and supervisor |
| `crates/tutor` | Native ingestion (PDFKit, Vision OCR, ImageIO), streaming client, tutor tools |
| `runtime/` | The sandboxed explainer SDK and the Study Kit components |
| `src-tauri/` | The Tauri v2 shell, command dispatcher and a headless server for end-to-end tests |
| `web/` | The Study Studio interface (Preact) |

## License

[MIT](LICENSE)
