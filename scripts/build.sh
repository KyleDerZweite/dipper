#!/usr/bin/env bash
set -euo pipefail
root_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
source "$root_dir/scripts/dev-env.sh"
"$root_dir/scripts/prepare-pipewire-headers.sh"
if [[ ! -f "$FEDER_WHISPER_DIR/include/whisper.h" || ! -f "$FEDER_WHISPER_DIR/build/bin/libwhisper.so" ]]; then
  printf '%s\n' 'Set FEDER_WHISPER_DIR to the pinned whisper.cpp checkout with matching Vulkan libraries.' >&2
  exit 1
fi
revision="$(git -C "$FEDER_WHISPER_DIR" rev-parse HEAD)"
if [[ "$revision" != 0c7be696371069e0baa2515ed7aa08d5a5473aa6 ]]; then
  printf '%s\n' 'The configured Whisper checkout does not match the pinned runtime.' >&2
  exit 1
fi
cd "$root_dir"
export FEDER_BUILD_REVISION="$(git rev-parse HEAD)"
# tauri-build tracks the frontend directory by mtime; editing files inside it
# does not bump the directory timestamp, so incremental builds can embed a
# stale UI. Touching the config forces the build script (and asset embed) to rerun.
touch apps/desktop/tauri.conf.json
cargo build --locked --workspace "$@"
