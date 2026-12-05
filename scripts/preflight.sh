#!/usr/bin/env bash
set -u

printf '%s\n' '== Rust toolchain =='
if command -v rustc >/dev/null 2>&1; then rustc --version; else echo 'rustc: not found'; fi
if command -v cargo >/dev/null 2>&1; then cargo --version; else echo 'cargo: not found'; fi
if command -v rustup >/dev/null 2>&1; then rustup show active-toolchain 2>/dev/null || true; fi

printf '\n%s\n' '== GTK4 development version =='
if command -v pkg-config >/dev/null 2>&1; then
  pkg-config --modversion gtk4 2>/dev/null || echo 'GTK4 pkg-config metadata: not found'
else
  echo 'pkg-config: not found'
fi

printf '\n%s\n' '== Wayland / Sway session =='
printf 'XDG_SESSION_TYPE=%s\n' "${XDG_SESSION_TYPE:-unset}"
printf 'WAYLAND_DISPLAY=%s\n' "${WAYLAND_DISPLAY:-unset}"
printf 'SWAYSOCK=%s\n' "${SWAYSOCK:-unset}"
if command -v swaymsg >/dev/null 2>&1 && [ -n "${SWAYSOCK:-}" ]; then
  swaymsg -t get_version
else
  echo 'swaymsg unavailable or no active Sway IPC socket'
fi


printf '\n%s\n' '== GStreamer runtime and playback plugins =='
if command -v pkg-config >/dev/null 2>&1; then
  pkg-config --modversion gstreamer-1.0 2>/dev/null || echo 'GStreamer development metadata: not found'
else
  echo 'pkg-config: not found'
fi
if command -v gst-inspect-1.0 >/dev/null 2>&1; then
  for factory in playbin playbin3 gtk4paintablesink va; do
    if gst-inspect-1.0 "$factory" >/dev/null 2>&1; then
      printf '%s: available\n' "$factory"
    else
      printf '%s: not found\n' "$factory"
    fi
  done
else
  echo 'gst-inspect-1.0: not found'
fi
