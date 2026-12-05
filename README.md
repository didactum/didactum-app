# Didactum

**An offline-first study studio for macOS on Apple Silicon.** A tutor that runs entirely on your
Mac, turns what you are studying into interactive explainers, and files everything into a
searchable library. No account, no cloud, no data leaving the machine.

## What it does

- **Local inference.** Didactum installs and supervises [oMLX](https://github.com/jundot/omlx) and
  serves an MLX model sized to your Mac's memory (Qwen4 and Inkling families). Strict Offline Mode
  is on by default: nothing is fetched behind the learner's back.
- **Study Kit explainers.** Ask a question or drop in a PDF, image, slide deck, Markdown or code,
  and the tutor builds a sandboxed interactive explainer: lessons, quizzes, flashcards, step-by-step
  walkthroughs and plots, with offline math rendering.
- **A library that organizes itself.** Every explainer is categorized, linked to its prerequisites
  and indexed for full-text search (`⌘K`, with facets such as `sub:`, `kind:`, `tag:`, `due:today`,
  `mastery:low`). Flashcards are scheduled with SM-2 spaced repetition.
- **Kiosk Mode.** A password-locked, full-screen mode for classrooms and younger learners. In
  classroom mode AirDrop prompts may appear over the lock; exam mode allows nothing but Didactum.
- **AirDrop in and out.** Photos (HEIC, PNG, JPEG), PDFs and Word documents saved to Downloads
  appear in a queue at once, even mid-answer, ready to study. "Share Didactum (AirDrop)" sends
  the app itself to a nearby Mac, without any of the sender's chats or library.
- **A tutor that knows the learner.** A short profile (level, goals, preferred language, answer
  length) shapes every answer; the tutor can answer in the learner's language.
- **Portable.** Any explainer exports as a single self-contained `.html` file.

On the way: right-to-left layouts and an opt-in update channel.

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
