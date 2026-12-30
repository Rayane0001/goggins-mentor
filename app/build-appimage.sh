#!/bin/bash
# Build the desktop AppImage: `distrobox enter tauri-dev -- app/build-appimage.sh`; `bundle` after it repacks the last build.
# Outside the box it uses the machine's own Rust and Tauri CLI.
set -euo pipefail
cd "$(dirname "$0")/src-tauri"
box=~/.local/share/tauri-dev/env.sh
if [ -f "$box" ]; then . "$box"; fi
# The host's sccache and mold do not exist in the box.
export RUSTC_WRAPPER= RUSTFLAGS= CARGO_BUILD_RUSTC_WRAPPER=

command -v patchelf >/dev/null || { echo "patchelf is missing: sudo dnf install patchelf in the box" >&2; exit 1; }

# WebKit plays sound through GStreamer plugins, silent without them. The bundler looks for them where Debian
# keeps them, and would take every codec: give it only what audio needs, from Fedora or Debian.
gst=/usr/lib64/gstreamer-1.0 helpers=/usr/libexec/gstreamer-1.0
[ -d "$gst" ] || { gst=/usr/lib/x86_64-linux-gnu/gstreamer-1.0; helpers=/usr/lib/x86_64-linux-gnu/gstreamer1.0/gstreamer-1.0; }
plugins=$(mktemp -d)
trap 'rm -rf "$plugins"' EXIT
for p in alsa app audioconvert audiofx audiomixer audioparsers audiorate audioresample autodetect coreelements gio \
  interleave playback pulseaudio typefindfunctions volume wavparse; do
  ln -s "$gst/libgst$p.so" "$plugins/"
  [ -f "$plugins/libgst$p.so" ] || { echo "missing GStreamer plugin: $p" >&2; exit 1; }
done
export GSTREAMER_PLUGINS_DIR=$plugins GSTREAMER_HELPERS_DIR=$helpers

cargo tauri "${1:-build}" --bundles appimage "${@:2}"
