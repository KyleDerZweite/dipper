# Desktop delivery and update policy

Status, verified 2026-10-28: Kyle authorized local installation and manual Alpha
publication on 2026-10-15. [0.0.1-alpha.1](https://github.com/KyleDerZweite/feder/releases/tag/v0.0.1-alpha.1)
is a published GitHub pre-release for Fedora 43 x86_64, built from source
`94be0956673c1617f49b11d8fd5542d43dcbaef4`. Its assets are the platform archive,
adjacent SHA-256 checksum and `release.json` source/runtime manifest.
[Issue #30's publication record](https://github.com/KyleDerZweite/feder/issues/30#issuecomment-6196474661)
records a fresh download, checksum match, local installation and preserved
settings/Journal evidence. These are historical target checks, not fresh runtime
acceptance of current `main`. Signed delivery and automatic updates remain open
in #30. This follows the existing Rust/Tauri/worker/Journal boundaries.

## Local installation contract

Feder keeps the existing Feder desktop ID, executable names, and storage paths.
The installer uses the release manifest's `product_name` for the launcher.
Rolling back to a release without that field restores the Feder name.
GTK uses the full desktop ID for Wayland windows. The installer registers a
matching hicolor icon pointing to the active release, preserving a pre-existing
custom icon and using the direct logo path in that case.

Build optimized release binaries for the build host's Fedora x86_64 release;
the release ID and `release.json` record that Fedora version.
Package the app, sibling worker and clipboard helper, pinned Whisper/Vulkan
shared libraries, icon, source/runtime provenance and SHA-256 file manifest.
Models, settings, recordings and diagnostics never enter the distributable.
System WebKitGTK/GTK, PipeWire, Vulkan driver, KWin, portal and ydotool remain
host prerequisites; do not bundle drivers or restart system services.

Install for the current user under `~/.local/opt/feder/releases/<release-id>`.
A stable `current` link selects the app; `previous` retains the last installation.
The start menu and `~/.local/bin/feder` use the installed launcher. No checkout,
Cargo, development wrapper or prototype runtime directory is required at launch.
The installer verifies and stages immutable release files before activation. It
holds the same session lock as the app throughout every installation mutation
and refuses to install while the app is running. Never stop an active dictation to upgrade.
A private, durable transaction records prior settings, launchers, desktop entries
and links before changes. Handled failures restore them. After interruption,
recover that transaction under the lock before another operation. Both launcher
and direct installed app startup refuse a pending transaction. Switch current
atomically; reject release-ID collisions with different content. Test injected
failure and interrupted-transaction recovery, not only successful installation.

Keep existing private data paths and model choice. Back up settings before
changing only `native_lib_dir` to the stable installed bundled-runtime path.
The same path follows `current` on later upgrades and rollback. New setups get
the bundled runtime through the launch environment. The model is not copied,
downloaded or changed. The UI retains explicit runtime configuration.
Desktop entries are backed up before replacement. No login startup is enabled.

Packaging/install scripts own files and links. The desktop host retains app
identity, native window, portal and single-instance ownership. Core Settings,
Capture, Recognition and Journal remain unchanged. The worker build gains a
release-relative library search path, keeping the development path in debug
builds only. No Journal migration is introduced. The installer supports an
explicit rollback to a verified previous release. Same-schema binary rollback
is not permission to open a future incompatible Journal schema.

## Acceptance

Build and verify a complete local release. Test manifest corruption rejection,
install/update/rollback with disposable prefixes and stores, running-app lock
refusal, preservation of unrelated settings and data, and launcher independence
from the source checkout. Install while the normal app is idle, retain a private
metadata backup, start the installed app and verify tray/UI and actual synthetic
Hold/Turbo/Paste. Keep target drafts/clipboard intact and remove owned fixtures.
Record installed source revision and exact native libraries actually loaded.
Previously verified crash/storage-full behavior remains core evidence; do not
claim a fresh installed recovery exercise unless it was executed.

## Proposed release cycle

Use semantic pre-release versions while core workflow and delivery mature.
`main` should contain reviewed, passing slices. Cut an `alpha` pre-release after
a useful tested group of changes, rather than publishing every commit. A weekly
candidate is a useful ceiling for routine batches; urgent fixes can ship sooner.
Only promote a candidate after target-machine installation and recovery checks.

Future GitHub Releases should retain the Alpha's platform-specific artifact,
checksums and source/runtime manifest, with release notes and compatibility/rollback
limits. The Alpha uses manual download and explicit installation. Keep models
independent from app releases. Build Linux artifacts on a declared compatibility
baseline; this Fedora 43 build does not establish support for older distributions.

Before automatic updates, choose RPM versus AppImage as the public channel,
settle signing-key custody and the supported updater version, and test interrupted
downloads, signature rejection and rollback. Signed updates should be offered to
the user and applied only while idle. Do not use updater configuration or pretend
signatures without real protected signing keys. Mobile updates remain separate.

## Build and installation commands

On the declared Fedora build host, build from a clean committed checkout. The
packager rebuilds the pinned native runtime and complete Rust workspace before
copying artifacts, so a desktop-only build cannot mix stale helpers into a release:

```sh
python3 scripts/package-release.py --sign
```

`--sign` uses `minisign` (`sudo dnf install minisign`) with `~/.config/feder/signing.key`
(or `FEDER_SIGNING_KEY` / `--signing-key <path>`) to sign both `release.json`
inside the bundle (`release.json.minisig`) and the release tarball (`feder-*.tar.gz.minisig`).
Omit `--sign` for unsigned local development builds.

Verify a downloaded tarball before extraction using the pinned Feder public key:

```sh
minisign -Vm feder-*.tar.gz -P RWTbM+4u4H1qO7AqbNdvpq4kXm9xecdNXEiVCGZUm/2GBg6QKv4Nvz4x
sha256sum -c feder-*.tar.gz.sha256
```

Extract the generated `target/dist/feder-*.tar.gz`, quit Feder while idle, then
run the bundle's installer (`install.py` always verifies `release.json.minisig`
against the pinned public key when present; pass `--require-signature` to refuse
unsigned bundles):

```sh
python3 /absolute/path/to/extracted-bundle/install.py --require-signature
~/.local/bin/feder --version
~/.local/bin/feder --show
```

The installer records the exact source revision and private metadata backup path.
It does not require sudo. Subsequent bundles use the same installer. To undo the
last same-schema upgrade, quit Feder while idle and run:

```sh
python3 ~/.local/opt/feder/current/install.py --rollback
```

After an interrupted installer, recover its private transaction before launching:

```sh
python3 ~/.local/opt/feder/current/install.py --recover
```

For a first installation interrupted before current exists, use `install.py` from
the extracted bundle with `--recover` instead. Checksums detect corruption;
`minisign` signatures authenticate the release against the pinned Feder public
key (`RWTbM+4u4H1qO7AqbNdvpq4kXm9xecdNXEiVCGZUm/2GBg6QKv4Nvz4x`). This local
channel still has no unattended downloader or automatic updater. The
[release research](desktop-delivery-research.md) records current Tauri RPM
support and its privilege/dependency-resolution tradeoffs.
