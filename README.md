# Minimal Media

Minimal Media is a lightweight personal Linux media viewer written in Rust
with GTK4. This checkout contains the foundation (M1), mixed-media directory
library (M2), image viewer (M3), and the GStreamer playback spike (M4).
Development remains split into gated milestones; M4 v2 has been validated on
the CachyOS/Sway target and the full player UI (M5) is next. Coding agents:
read `AGENTS.md` first.

## Current scope

- GTK4 application window, native Wayland target and application-owned dark CSS.
- One directory scan, natural mixed-media filename order, previous/next
  navigation, and manual refresh through `MediaLibrary`.
- JPEG, PNG, WebP and BMP images via GdkPixbuf, with embedded orientation,
  cursor-centred wheel zoom, drag pan, fit, rotation, and bounded three-image
  cache with one next-image prefetch.
- Image zoom-out now has a fit-relative floor: one tenth of the fit scale with
  a 0.01 absolute floor, capped at the fit scale. Maximum zoom remains 16x.
- Audio/video are played by GStreamer `playbin` (default) or optionally
  `playbin3` for the M4 spike. GStreamer initializes lazily on the first
  audio/video open; image-only use must not call `gst::init`.
- Video frames are displayed through `gtk4paintablesink` and a GTK `Picture`.
  Audio uses GStreamer's automatic audio sink. Minimal Play/Pause and Stop
  controls exist only to validate the playback pipeline.
- The playback spike logs the VA decoder factories present in the GStreamer
  registry and logs the actual decoder element selected for an opened stream.
  Hardware decoding is not assumed. Software-only comparison is opt-in.
- Trim and image annotation remain unimplemented; their Cargo feature gates
  and placeholders remain in place for their later phases.

## 1. Target machine prerequisites

Run the environment report first:

```bash
./scripts/preflight.sh
```

Search the configured CachyOS repositories for the exact package names before
installing. Arch-based repositories may be temporarily out of sync:

```bash
pacman -Ss gtk4
pacman -Ss base-devel
pacman -Ss pkgconf
pacman -Ss rustup
pacman -Ss gstreamer
pacman -Ss gst-plugin-gtk4
pacman -Ss gst-plugin-va
pacman -Ss gst-libav
```

For M1–M3 the project needs GTK4, Rust, a C build toolchain and pkg-config.
For M4 it additionally needs the GStreamer core, plugin sets, libav plugin,
GTK4 paintable sink and VA plugin. If the package search confirms these names
and they are missing, the typical install command is:

```bash
sudo pacman -S --needed \
  gtk4 base-devel pkgconf rustup \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-libav gst-plugin-gtk4 gst-plugin-va
rustup default stable
```

`gst-plugin-gtk4` supplies `gtk4paintablesink`; do not substitute the GTK3
`gst-plugin-gtk` package. `gst-plugin-va` supplies the VA decoder plugin.
The actual available decoders depend on the installed VA driver and hardware.

Verify the runtime:

```bash
pkg-config --modversion gtk4
pkg-config --modversion gstreamer-1.0
gst-inspect-1.0 playbin
gst-inspect-1.0 playbin3
gst-inspect-1.0 gtk4paintablesink
gst-inspect-1.0 va
```

The GTK crate uses the GTK 4.12 API feature. The previously tested target
reported GTK 4.24.2. The GStreamer Rust binding is pinned to 0.25.4 and uses the GLib 0.22 line,
matching the GTK4 binding. Rust 1.92 or newer is required;
the user's previously reported Rust 1.100.1 meets that requirement.

## 2. Build and run

Keep the generated `Cargo.lock` in the project. This M4 archive intentionally
does not replace the lockfile from the previous milestone. When creating a
new M4 folder, copy the M3 `Cargo.lock` into it before building; Cargo will
update it for the newly added GStreamer dependency. Keep the updated M4 lock
file from then on. Do not delete the M3 lockfile in its original folder.

Run formatting, compile, unit tests and Clippy:

```bash
cargo fmt
cargo fmt --check
cargo check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

Also verify that the image-only feature set builds without the optional
GStreamer dependency:

```bash
cargo check --no-default-features
cargo build --no-default-features
```

On Linux, check that the no-default-features binary has no GStreamer library
linkage:

```bash
if ldd target/debug/mm | grep -qi gstreamer; then
  echo 'Unexpected GStreamer linkage in image-only build'
else
  echo 'Image-only build has no GStreamer linkage'
fi
```

Run the default build with no file:

```bash
cargo run
```

Open an image, audio file or video file from the command line:

```bash
cargo run -- "$HOME/Pictures/example.jpg"
cargo run -- "$HOME/Music/example.flac"
cargo run -- "$HOME/Videos/example.mp4"
```

The Open header-bar button and `Ctrl+O` open the GTK file chooser. Audio/video
start automatically when selected. Play/Pause and Stop are shown at the
bottom while an audio/video item is active. Space toggles playback.

## 3. M4 playback spike tests

Use a local 1080p H.264 MP4 or MKV sample for the decoder comparison. Put it
in a dedicated test directory by itself so the image viewer's next-item
prefetch does not add unrelated work to the playback CPU measurements. Use
the same file in both runs, close the first app process before the second, and
run a release build for consistent CPU/RSS observations.

**Automatic decoder selection (hardware-capable run):**

```bash
MINIMAL_MEDIA_PLAYBIN=playbin cargo run --release -- "$HOME/Videos/test-1080p.mp4"
```

**Forced software decoding:**

```bash
MINIMAL_MEDIA_PLAYBIN=playbin MINIMAL_MEDIA_FORCE_SW_DECODERS=1 \
  cargo run --release -- "$HOME/Videos/test-1080p.mp4"
```

The `force-sw-decoders` flag belongs to `playbin`; `playbin3` does not
implement this flag. The optional `playbin3` compatibility check is:

```bash
MINIMAL_MEDIA_PLAYBIN=playbin3 cargo run --release -- "$HOME/Videos/test-1080p.mp4"
```

**M4 v2 flags A/B (same hardware-capable run, two flag sets):**

playbin enables the software video filters `deinterlace` and
`soft-colorbalance` by default. M4 v2 turns both off for video unless told
otherwise. Compare the two on the same file, one process at a time, and take
a 60-second CPU average and `smaps_rollup` memory for each:

```bash
# v2 default: deinterlace and soft-colorbalance removed
cargo run --release -- "$HOME/Videos/test-1080p.mp4"

# M4 behaviour: keep playbin's inherited default flags
MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1 cargo run --release -- "$HOME/Videos/test-1080p.mp4"
```

The log line `Applied playbin flags` shows the exact flag set of each run.

```bash
pid=$(pgrep -n -x mm)
top -b -d 1 -n 61 -p "$pid" | awk -v p="$pid" '$1==p {if(c++>0){s+=$9;n++}} END{printf "%.1f%% avg (%d samples)\n", s/n, n}'
grep -E '^(Rss|Pss|Pss_Anon)' "/proc/$pid/smaps_rollup"
```

Start the process from a terminal so the GStreamer `tracing` messages remain
visible. Expected log behavior:

- Opening an image does not print `Initializing GStreamer lazily`.
- Opening an audio/video item prints that message once per process.
- The app logs registered VA factories, or warns if none of the known VA
  decoder factories are available.
- A `GStreamer instantiated decoder` message identifies the decoder that
  the running pipeline actually created (for example a VA decoder such as
  `vah264dec`, or a software decoder such as `avdec_h264`).
- Switching media and Stop must bring the previous pipeline to `NULL` and
  release its bus watch.

The default video sink is the audio backend selected by GStreamer's
`autoaudiosink`; verify that audio output works on the current PipeWire/ALSA
session. If the video sink cannot be created, check `gst-inspect-1.0 gtk4paintablesink`
and the package's Wayland/GL build support.

### CPU and memory observations

While a sample is playing, find the process and inspect it from a second
terminal:

```bash
pgrep -a -x mm
pid=$(pgrep -n -x mm)
grep -E 'VmRSS|VmHWM' "/proc/$pid/status"
top -p "$pid"
```

Record CPU after the first 10 seconds of playback and again after at least
60 seconds. Record current RSS and peak RSS. Repeat in automatic and forced
software modes. Fill the M4 table in `docs/PERF.md` with the decoder factory
from the terminal log, the video codec/resolution/frame rate, CPU, RSS,
smoothness and audio/video synchronization observations.

**Stop condition:** if forced software decoding creates unacceptable CPU use
or the target laptop cannot play the test clip smoothly, stop at M4 and report
the exact measurements. Do not change media engines or add an FFmpeg fallback
without a separate explicit approval.

## 4. Navigation and image controls

Images, audio and video remain in one natural filename order. Previous/next
buttons are disabled at collection boundaries.

| Input | Action |
|---|---|
| Previous / Next buttons | Move through the mixed-media directory |
| `Left` / `Right` | Previous / next item |
| Mouse wheel over image | Zoom around the pointer, with a fit-relative minimum |
| Drag | Pan image |
| `+` / `=` | Zoom in |
| `-` | Zoom out |
| `0` / Fit button | Fit image to viewport |
| Rotate button | Rotate image 90 degrees clockwise |
| Play/Pause button or `Space` | Pause or resume audio/video |
| Stop button | Stop and release the current playback pipeline |
| `Ctrl+O` / Open button | Choose another local file |

The Edit button remains disabled until the image annotation milestone. Seek,
volume, playback speed, subtitle selection, audio track selection and other
player controls are deliberately not part of the M4 spike.

## 5. Supported formats and library behavior

The directory library recognizes these extensions:

- Images: `jpg`, `jpeg`, `png`, `webp`, `bmp`
- Audio: `mp3`, `flac`, `wav`, `ogg`, `aac`
- Video: `mp4`, `mkv`, `avi`, `mov`

Actual playback depends on the GStreamer plugins and system codecs installed.
A recognized extension does not guarantee that a file is valid or playable.
Missing plugins, unsupported codecs and corrupt content must report a readable
error rather than crashing the application.

The library scans only the selected file's parent directory (no recursion),
uses filename natural sorting and stores paths plus media kinds rather than
loading media content into memory. `MediaLibrary::from_file(path)` resolves an
opened symbolic link to its target before scanning the target's directory.
Symbolic-link entries encountered during the scan are skipped.

## 6. Native Wayland verification

With the application window open in Sway:

```bash
swaymsg -t get_tree | jq '.. | objects | select(.app_id? == "app.minimalmedia.viewer") | {name, shell, app_id}'
```

Expected values include `shell: "xdg_shell"` and
`app_id: "app.minimalmedia.viewer"`.

## 7. M4 acceptance checklist

- [ ] `cargo fmt --check`, `cargo check`, `cargo test` and Clippy pass (25 unit tests expected).
- [ ] `cargo check --no-default-features` and the image-only binary build pass.
- [ ] Opening images does not initialize GStreamer.
- [ ] First audio/video open initializes GStreamer once.
- [ ] Audio-only file plays and video is disabled for that stream.
- [ ] Video displays via `gtk4paintablesink` on native Sway/Wayland.
- [ ] Play/Pause and Stop work; navigating away tears down the old pipeline.
- [ ] The actual VA or software decoder factory is captured from application logs.
- [ ] The same 1080p file is compared in automatic and forced-software modes.
- [ ] CPU, RSS, smoothness and audio/video sync are recorded in `docs/PERF.md`.
- [ ] Sway still reports `xdg_shell` and the expected `app_id`.
- [ ] M3's new minimum zoom floor stops repeated zoom-out at a visible scale.

Do not proceed to the full playback UI milestone until these tests and the
M4 performance comparison have been reviewed on the target CachyOS/Sway laptop.
