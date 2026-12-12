#!/usr/bin/env bash
# Source this file before Cargo commands for the local native development build.
export FEDER_PIPEWIRE_PREFIX="${FEDER_PIPEWIRE_PREFIX:-${XDG_CACHE_HOME:-$HOME/.cache}/feder-build/sysroot}"
export FEDER_WHISPER_DIR="${FEDER_WHISPER_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/feder/prototype-tools/whisper.cpp}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
unset LD_LIBRARY_PATH APPDIR APPIMAGE NO_AT_BRIDGE
