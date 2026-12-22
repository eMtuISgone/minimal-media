#!/usr/bin/env bash
set -euo pipefail

gst-launch-1.0 -q videotestsrc num-buffers=90 pattern=ball ! \
    video/x-raw,format=I420,width=1920,height=1080,framerate=30/1 ! \
    x264enc speed-preset=ultrafast ! mp4mux ! filesink location=probe.mp4
