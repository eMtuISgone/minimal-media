#!/usr/bin/env bash
# Exercise the packaged launcher, plugin scanner and GTK sink together.
set -euo pipefail

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
unset GST_PLUGIN_PATH GST_PLUGIN_PATH_1_0 LD_LIBRARY_PATH
export GTK_A11Y=none GST_REGISTRY_1_0="$logs/registry.bin"
export MINIMAL_MEDIA_VIDEO_CAPS=1
export GST_DEBUG_NO_COLOR=1 GST_DEBUG_FILE="$logs/gst.log"
export GST_DEBUG='GST_PLUGIN_LOADING:3,gtk4paintablesink:4,basesink:5'

# At EOS the viewer pauses on the last frame and keeps the window open.
status=0
timeout -k 5s 20s xvfb-run -a "$1" --appimage-extract-and-run "$2" > "$logs/app.log" 2>&1 || status=$?
cat "$logs/app.log"
grep -E 'Setting caps|rendered:|Failed to load plugin' "$logs/gst.log" || true
[[ $status == 124 || $status == 0 ]]
if grep -Eq 'GStreamer playback error|Failed to load plugin .*libgst(libav|openh264|gtk4)\.so' "$logs/"*.log; then
    exit 1
fi
grep -q 'GStreamer playback reached end of stream' "$logs/app.log"
grep -Eq 'Negotiated video caps.*"src"' "$logs/app.log"
grep -Eq 'Negotiated video caps.*"sink"' "$logs/app.log"
grep -Eq 'gtk4paintablesink[0-9]+> rendered: [1-9][0-9]*,' "$logs/gst.log"
