# Minimal Media

Minimal Media is a lightweight personal Linux media viewer written in Rust
with GTK4. This checkout includes the foundation (M1), mixed-media directory
library (M2), image viewer (M3), GStreamer playback engine (M4), player UI
(M5), fullscreen mode and audio/subtitle track selection (M6), the audio trim
editor (M7), and the video trim editor (M8). Coding agents: read `AGENTS.md`
first.

## Current scope

- GTK4 application window, native Wayland target and application-owned dark CSS.
- One directory scan, natural mixed-media filename order, previous/next
  navigation, and manual refresh through `MediaLibrary`.
- JPEG, PNG, WebP and BMP images via GdkPixbuf, with embedded orientation,
  cursor-centred wheel zoom, smooth drag pan (`Filter::Bilinear` while
  dragging, `Filter::Good` on release), fit scaling, rotation, and bounded
  three-image cache with one next-image prefetch.
- Image zoom-out has a fit-relative floor: one tenth of the fit scale with a
  0.01 absolute floor, capped at the fit scale. Maximum zoom is 16x.
- Audio/video playback via GStreamer `playbin` (default) or optional `playbin3`
  with lazy one-time initialization (`gst::init` is never called for images).
- Video displays through `gtk4paintablesink` and a GTK `Picture`; audio uses
  GStreamer's automatic audio sink with a centered filename/duration card.
  Player controls include Play/Pause, accurate seek bar with scrub-pause,
  cubic volume slider, Mute/Unmute, fullscreen mode with auto-hiding chrome,
  and audio/subtitle track selection (including sidecar and manually loaded
  external subtitles).
- Audio & video trim editor (`trim` Cargo feature):
  - **Audio (`mp3`, `flac`, `wav`, `ogg`, `aac`):** collapsible panel with
    streaming Cairo waveform (low-rate mono `appsink`, bounded peak memory),
    draggable Start/End markers, exact stop-bounded selection preview, and
    table-driven **Fast Cut** / **Accurate Cut** export preserving tags and
    cover art.
  - **Video (`mp4`, `mkv`, `mov`, `avi`):** lightweight instant-open timeline
    with live frame scrubbing while dragging handles, exact selection preview,
    and table-driven **Accurate Cut** export (both video+audio and silent
    clips). Video Fast Cut is disabled because GStreamer stream-copy remuxing
    proved unreliable in the M8.3 spike.
  - Safe export defaults to `original_trimmed.ext`, writes to a sibling temp
    file, atomically renames only after EOS, asks confirmation before
    overwriting, and cleans up on cancel.
- Image annotation (M9) and desktop integration (M10) remain planned for
  upcoming milestones.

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
For M4–M8 it additionally needs the GStreamer core, plugin sets, libav plugin,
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

The GTK crate uses the GTK 4.12 API feature. The verified target reported
GTK 4.24.2. The GStreamer Rust bindings are pinned to `gstreamer = 0.25.4`
and `gstreamer-app = 0.25.2` (optional, behind the `trim` feature) on the
GLib 0.22 line, matching the GTK4 binding. Rust 1.92 or newer is required.

## 2. Build and run

Run formatting, compile, unit tests and Clippy:

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
```

Also verify that the image-only feature set builds without GStreamer:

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
start automatically when selected.

## 3. Playback diagnostics and A/B flags

Optional environment variables for GStreamer diagnostics:

- `MINIMAL_MEDIA_PLAYBIN=playbin3` — compare `playbin3` against default `playbin`.
- `MINIMAL_MEDIA_FORCE_SW_DECODERS=1` — force software video decoding (`playbin` only).
- `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` — keep `playbin`'s inherited `deinterlace` and
  `soft-colorbalance` software video filters for A/B CPU comparison.

Start the process from a terminal so `tracing` messages remain visible:

- Opening an image does not print `Initializing GStreamer lazily`.
- Opening an audio/video item prints that message once per process.
- A `GStreamer instantiated decoder` log identifies the actual decoder element
  (for example `vah264dec` or `avdec_h264`).
- Switching media, closing the trim panel, or exiting tears down pipelines to
  `NULL` and removes active timers so idle CPU returns to 0%.

## 4. Controls and shortcuts

Images, audio and video remain in one natural filename order. Previous/next
buttons are disabled at collection boundaries.

| Input | Action |
|---|---|
| `Ctrl+O` / Open button | Choose another local file |
| Previous / Next buttons or `Alt+Left` / `Alt+Right` / `Page Up` / `Page Down` | Move through the mixed-media directory |
| `Left` / `Right` | Previous/next item (images) or seek ±10 s (audio/video) |
| `Up` / `Down` | Adjust volume ±5% (audio/video) |
| `Space` / Play-Pause button | Pause or resume audio/video |
| `M` / Mute button | Mute or unmute audio |
| `F` / `F11` / Double-click / Fullscreen button | Toggle fullscreen (`Esc` exits) |
| Mouse wheel over image | Zoom around the pointer, with a fit-relative minimum |
| Drag over image | Pan image |
| `+` / `=` / `-` | Zoom in / zoom out |
| `0` / Fit button | Fit image to viewport |
| Rotate button | Rotate image 90 degrees clockwise |
| Trim button (audio/video files) | Open/close the trim editor (`Esc` closes when not fullscreen) |

The Edit button remains disabled until the Phase 3 image annotation milestone (M9).

## 5. Audio and video trim editor (M7 & M8)

When an audio (`mp3`, `flac`, `wav`, `ogg`, `aac`) or video (`mp4`, `mkv`,
`mov`, `avi`) file is open, click **Trim** in the header bar:

- **Timeline:** Audio files extract a streaming Cairo waveform on demand;
  video files open a lightweight timeline immediately and scrub the video
  frame live as you drag the green (start) and amber (end) handles. Click
  **Reset** to restore full duration.
- **Preview Selection:** Plays only the `[start, end]` range and pauses cleanly
  at the end marker.
- **Fast Cut vs. Accurate Cut:** Selected from declarative format/codec tables
  probed against installed GStreamer plugins. Audio supports Fast Cut and
  Accurate Cut where available (native FLAC uses lossless Accurate Cut); video
  uses frame-exact Accurate Cut (Fast Cut is disabled).
- **Safe export:** Defaults to `original_trimmed.ext` in the source folder.
  Writes to a sibling temporary file and atomically renames only after EOS
  succeeds. Overwriting an existing file requires explicit confirmation.
  Clicking **Cancel** stops the pipeline and deletes the temporary file.

## 6. Supported formats and library behavior

The directory library recognizes these extensions:

- Images: `jpg`, `jpeg`, `png`, `webp`, `bmp`
- Audio: `mp3`, `flac`, `wav`, `ogg`, `aac`
- Video: `mp4`, `mkv`, `avi`, `mov`

Actual playback and export depend on the GStreamer plugins and system codecs
installed. Missing plugins, unsupported codecs and corrupt content report a
readable error rather than crashing the application.

The library scans only the selected file's parent directory (no recursion),
uses filename natural sorting and stores paths plus media kinds rather than
loading media content into memory. `MediaLibrary::from_file(path)` resolves an
opened symbolic link to its target before scanning the target's directory.
Symbolic-link entries encountered during the scan are skipped.

## 7. Native Wayland verification

With the application window open in Sway:

```bash
swaymsg -t get_tree | jq '.. | objects | select(.app_id? == "app.minimalmedia.viewer") | {name, shell, app_id}'
```

Expected values include `shell: "xdg_shell"` and
`app_id: "app.minimalmedia.viewer"`.
