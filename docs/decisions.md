# Decisions

Current accepted decisions, kept as one living document. Update decisions in
place when they are replaced; do not add dated decision records. Linked
documents own the details — this file only records what was decided.

## Independent local-first app

Feder is its own local-first desktop app for voice dictation, built on
established audio and speech-recognition runtimes rather than extending an
existing desktop app. The primary target is the owner's Fedora KDE (Wayland)
desktop. Dictation workflow, journal, and configurable retention define the
app; desktop integration and maintenance are accepted responsibilities.

## Rust core with Tauri desktop

The desktop app uses a Rust core with Tauri 2. Core behavior and platform
integrations stay separate from the UI so validated logic can be reused
without inheriting desktop controls. Mobile UI remains undecided and
deferred: React Native/Expo is an option for later compatible-JS update
requirements, but no mobile bindings are current dependencies. Tauri's
updater and stock shortcut plugin do not by themselves establish mobile OTA
or native Wayland hold-to-record; those need separate platform contracts.

## Journal storage

Journal metadata lives in SQLite; capture audio lives in separate lossless
files. Audio is written during capture and preserved after interruption.
Unfinished recordings are marked interrupted, never completed, and text is
never inserted automatically after a restart. Capture completion is
acknowledged only after the audio is synced and its metadata committed; a
hard crash may still lose an unsynchronized tail. When storage is
insufficient, new recordings are rejected and existing data is preserved —
nothing is purged automatically.

## Pre-rename storage locations (transition)

Feder's canonical locations use the `feder` name (`~/.local/share/feder`,
`~/.local/state/feder`, `FEDER_*` environment variables, and the
`io.github.KyleDerZweite.feder` desktop ID). Until local data has been moved,
the app still reads the pre-rename `DIPPER_*` variables and `dipper/app`
directories when no `feder/app` exists, and it upgrades exact pre-rename
desktop entries. Remove these fallbacks once the move is done.
