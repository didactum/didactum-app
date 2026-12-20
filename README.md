# Didactum

**An offline-first study studio for macOS on Apple Silicon.** Learn immediately from bundled
interactive lessons, or ask an on-device tutor that keeps everything in a searchable library.

## Install

```bash
curl -fsSL https://github.com/didactum/didactum-app/releases/latest/download/install.sh | sh
```

Verifies the download, installs `Didactum.app` and opens it.

Or download [**Didactum-Installer.dmg**](https://github.com/didactum/didactum-app/releases/latest/download/Didactum-Installer.dmg)
and double-click **Install Didactum.command**. Release notes and checksums are on
[GitHub Releases](https://github.com/didactum/didactum-app/releases). Didactum updates itself.

## What it does

- **First-minute offline studio.** Six bundled lessons — interactive labs, a playable game, a
  16:9 slide deck, and flashcards — run out of the box on any Mac with no model download.
- **Local tutor (8 GB+ Macs).** Pick a model in the Studio menu; Didactum sets up
  [oMLX](https://github.com/jundot/omlx) and matches your RAM (starting with Qwen 3.5 4B at
  3.06 GB on 8 GB Macs). Offline Mode keeps everything on the Mac.
- **Lessons you can use.** Ask a question, or drop in a PDF, photo, slide deck or code. Get lessons,
  quizzes, flashcards, walkthroughs and plots.
- **Cast.** Mirror an iPad, iPhone, Chromebook or Mac. Teacher Sight coaches without giving the
  answer away.
- **Library.** Import your syllabus and lessons file themselves under it. Search with `⌘K`
  (`sub:`, `kind:`, `tag:`, `due:today`, `mastery:low`). Flashcards return when they are due.
- **Learners.** Share one Mac; each learner keeps their own library, chats and progress.
- **Kiosk Mode.** Lock Didactum full screen behind a password. For a device-wide lock, add Screen
  Time or MDM.
- **AirDrop.** Send homework in, or send Didactum to a friend's Mac.
- **12 languages**, with right-to-left Arabic.
- **Export** any explainer as a single `.html` file.
- **Crash reports** are anonymous and off until you turn them on.

## Community Requests & Contributing

Pull requests are welcome, AI-assisted ones included. See
[**CONTRIBUTING.md**](CONTRIBUTING.md) and [**llms.txt**](llms.txt).

- **Hardware testing:** Reports on **MacBook Neo** and 8–16 GB Apple Silicon Macs.
- **More local inference engines:** Support for Ollama, `llama.cpp`, LM Studio, MLX-LM, vLLM, and
  custom OpenAI-compatible servers alongside oMLX.

## Requirements

- **To run Didactum:** macOS 14+ on Apple Silicon (M1 or later), 8 GB of memory or more — bundled
  offline lessons run immediately with no model download; Qwen 3.5 4B (3.06 GB) fits 8 GB Macs,
  and 16 GB+ unlocks larger local models.
- **To build from source:** Node.js 20+, Rust (stable), Xcode Command Line Tools.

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
| `crates/db` | SQLite knowledge base: search, review scheduling, prerequisite graph, export |
| `crates/omlx` | Hardware probe, model catalog, oMLX installer and supervisor |
| `crates/tutor` | Native ingestion (PDFKit, Vision OCR, ImageIO), streaming client, tutor tools |
| `runtime/` | The sandboxed explainer SDK and the Study Kit components |
| `src-tauri/` | The Tauri v2 shell, command dispatcher and a headless server for end-to-end tests |
| `web/` | The Study Studio interface (Preact) |

## License

[MIT](LICENSE)
