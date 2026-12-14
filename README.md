<p align="center">
  <img src="Logo.png" alt="Feder logo" width="112" height="112">
</p>

<h1 align="center">Feder</h1>

<p align="center">
  A personal, local-first voice dictation tool for Linux desktop.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/target-Fedora_KDE_(Wayland)-2563eb?style=flat-square" alt="Target: Fedora KDE (Wayland)">
  <img src="https://img.shields.io/badge/stack-Rust_+_Tauri_2-64748b?style=flat-square" alt="Stack: Rust + Tauri 2">
  <img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="License: MIT">
</p>

<p align="center">
  <img src="docs/assets/feder-preview.png" alt="Feder desktop app showing dictation status, latest transcript, and setup readiness" width="840">
</p>

## What it does

Hold a key, speak, and release. Feder records audio locally, transcribes it with [whisper.cpp](https://github.com/ggml-org/whisper.cpp) on Vulkan, and pastes the result into the window you were focused on.

- **Local-first & private**: Speech recognition runs on your machine. Recordings and transcripts stay in a local Journal with no cloud dependency.
- **Push-to-talk**: Configured via KDE Global Shortcuts; focus-loss and cancellation suppress pasting.
- **Multilingual**: Automatic language detection without translation (built around German + English technical speech).
- **Tray-resident**: Runs quietly in the system tray alongside a compact desktop UI for status, Journal history, and settings.

## Dictionary

Open **Dictionary**, choose a suggestion or add a word, then try a sentence
before saving. Rules start inactive. Add short phrases containing the word
as Feder hears it, separated by semicolons. For example, to correct `Soul`
to `Sol`, add `GPT 6.2 Soul` under **Change in** and `Yuna Soul` under
**Keep in**. A keep example wins when both match. An isolated “Soul” stays
unchanged.

Matching ignores capitalization, treats dotted versions alike, and accepts
hyphens between words. Each example can include up to five words on either
side. **Save dictionary** activates the examples locally. Remove a row and
save again to stop using it.

New dictations and Journal retries use the saved rules. Copy uses the result
stored with that attempt. Expand **Original before dictionary** in Journal
to see the unmodified transcript. Editing rules never rewrites older attempts.

## About this project

Feder is a small, single-purpose tool I built and maintain for my own daily use on Fedora KDE. The entire codebase is AI-generated.

It is open source in case anyone wants to build something similar, borrow ideas, or fork it—take whatever is useful to you.

## Documentation

- [Development guide](docs/development.md) — native dependencies, build/run commands, and local setup
- [Desktop installation](docs/desktop-delivery.md) — Fedora packaging, installation, and rollback
- [App design](docs/app-design.md) — architecture, module boundaries, and insertion contract ([cross-app insertion](docs/cross-app-insertion.md))
- [Product & Journal](docs/product.md) — workflow, priorities, and [Journal requirements](docs/journal.md)
- [Research notes](docs/) — model evaluations and research notes (benchmarks, datasets, and training live in `federfine`)
- [Hex comparison](docs/hex-research.md) — replacements, processing fallback, Linux portals, and isolated Fedora KDE trial prerequisites
- [Glossary](GLOSSARY.md) — shared domain terminology

## License

Released under the [MIT License](LICENSE). Do whatever you want with it, keeping the copyright notice.
