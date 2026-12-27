#!/usr/bin/env bash
# Build only on the packaging runner. Never ship generators or test executables.
set -euo pipefail
mkdir -p target fixtures
cargo test --locked --test portable --no-run --message-format=json "$@" > target/portable-build.json
python_bin=python3
if [[ -n ${RUNNER_PYTHON:-} ]]; then python_bin=$(cygpath -u "$RUNNER_PYTHON"); fi
"$python_bin" - <<'PY'
import json, shutil
from pathlib import Path
with open("target/portable-build.json", encoding="utf8") as log:
    (binary,) = [Path(row["executable"]) for row in map(json.loads, log)
                 if row.get("executable") and row["target"]["name"] == "portable"]
shutil.copyfile(binary, Path("fixtures") / ("check" + binary.suffix))
PY
for ext in jpg png webp; do
    encoder="${ext}enc"
    if [[ $ext == jpg ]]; then encoder=jpegenc; fi
    gst-launch-1.0 -q videotestsrc num-buffers=1 ! video/x-raw,width=160,height=96 ! \
        videoconvert ! "$encoder" ! filesink location="fixtures/input.$ext"
done
audio() {
    local ext=$1
    shift
    gst-launch-1.0 -q audiotestsrc wave=silence samplesperbuffer=480 num-buffers=200 ! \
        audio/x-raw,rate=48000,channels=1 ! audioconvert ! "$@" ! filesink location="fixtures/input.$ext"
}
audio wav wavenc
audio flac flacenc
audio mp3 lamemp3enc
audio ogg vorbisenc ! oggmux
audio aac avenc_aac ! aacparse ! audio/mpeg,mpegversion=4,stream-format=adts
video() {
    local name=$1
    shift
    gst-launch-1.0 -q videotestsrc num-buffers=50 ! video/x-raw,format=I420,width=160,height=96,framerate=25/1 ! \
        "$@" ! filesink location="fixtures/$name"
}
video h264.mp4 x264enc speed-preset=ultrafast ! mp4mux
video vp9.mkv vp9enc deadline=1 ! matroskamux
if gst-inspect-1.0 x265enc >/dev/null; then
    video hevc.mkv x265enc speed-preset=ultrafast ! h265parse ! matroskamux
fi
if gst-inspect-1.0 av1enc >/dev/null; then
    video av1.mkv av1enc cpu-used=8 ! av1parse ! matroskamux
fi
# Separate logical streams, not two channels in one audio stream.
gst-launch-1.0 -q oggmux name=m ! filesink location=fixtures/two.ogg \
    audiotestsrc wave=silence num-buffers=90 ! vorbisenc ! queue ! m. \
    audiotestsrc wave=silence num-buffers=90 ! vorbisenc ! queue ! m.
gst-launch-1.0 -q oggmux name=m ! filesink location=fixtures/av.ogg \
    audiotestsrc wave=silence num-buffers=90 ! vorbisenc ! queue ! m. \
    videotestsrc num-buffers=50 ! video/x-raw,width=160,height=96 ! theoraenc ! queue ! m.
