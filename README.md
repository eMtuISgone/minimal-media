# Minimal Media

Minimal Media is a lightweight personal Linux media viewer and editor written
in Rust with GTK4, Cairo, PangoCairo, GdkPixbuf, and GStreamer. It targets
native Wayland (`xdg_shell`) with low CPU/RAM usage, fast image startup,
mixed-media folder navigation, audio/video playback and trimming, and
non-destructive image editing. Coding agents: read `AGENTS.md` first.

## Features

- **Native Wayland & compact dark UI:** GTK4 application window with
  application-owned dark CSS (`data/style.css`), compact header bar with custom
  Cairo vector icons, filename and `(index/total)` counter, fullscreen mode
  with auto-hiding chrome, drag-and-drop local file opening, and `Delete` to
  move files to the system trash (with confirmation).
- **Mixed-media directory library (`MediaLibrary`):** Single non-recursive
  folder scan, natural filename ordering across images, audio, and video,
  looping previous/next navigation, and manual refresh on save/export.
- **Image viewer (`src/image/viewer.rs`):**
  - Supports `jpg`, `jpeg`, `png`, `webp`, `bmp`, `gif`, `svg`, `heic`,
    `heif`, `jxl`, `avif`, `tif`, and `tiff` (format coverage depends on
    installed GdkPixbuf/glycin/librsvg loaders; SVGs rasterize crisply up to
    preview bounds).
  - Single coalescing background decode worker, EXIF orientation, `2560×1440`
    preview downscaling with on-demand full-resolution decode at `1.05x` zoom,
    cursor-centered wheel zoom (fit-relative minimum floor, `16x` max), smooth
    drag pan (`Filter::Bilinear` while dragging, `Filter::Good` on release),
    90° clockwise rotation, bounded 3-image cache with 1 next-image prefetch,
    and `Ctrl+C` clipboard copy (including viewer rotation).
- **Audio & video playback (`playback` Cargo feature):**
  - Powered by GStreamer `playbin` (or optional `playbin3`) with lazy one-time
    initialization (`gst::init` is never called while viewing images).
  - Video renders via `gtk4paintablesink` into a GTK `Picture`; audio uses
    GStreamer's automatic audio sink with a centered filename/duration card.
  - Controls: single-click media canvas or `Space` to play/pause, double-click
    for fullscreen without changing playback state, accurate seek bar with
    scrub-pause, cubic volume curve (`v³`, defaults to `70%`, mouse-wheel or
    `Up`/`Down` ±5%), `Mute`/`Unmute` (`M`), and `Tracks` popover for embedded
    audio/subtitle tracks, sidecar auto-discovery, and manual external subtitle
    loading.
- **Audio & video trim editor (`trim` Cargo feature):**
  - Opened via the unified contextual **Edit** button while an audio or video
    file is active.
  - Audio (`mp3`, `flac`, `wav`, `ogg`, `aac`) extracts a streaming Cairo
    waveform on demand (`appsink`, bounded peak memory) and supports
    table-driven **Fast Cut** and **Accurate Cut** preserving tags and cover
    art.
  - Video (`mp4`, `mkv`, `mov`, `avi`) opens a lightweight timeline immediately
    and supports table-driven frame-exact **Accurate Cut** for both
    video+audio and silent clips.
  - Left-click/drag sets the Start handle, right-click/drag sets the End
    handle, with live throttled playback scrubbing for both audio and video,
    sink-synced **Preview Selection**, progress bar, cancel cleanup, and safe
    atomic export (`original_trimmed.ext` with explicit overwrite
    confirmation).
- **Non-destructive image editor (`image-edit` Cargo feature):**
  - Opened via the unified contextual **Edit** button while an image is active
    (hides the main header bar so only one compact top bar is shown).
  - Top bar: **Done**, **Save…**, **Fullscreen** on the left; **Undo**,
    **Redo**, **Reset**, **Rotate**, **Pan**, **Crop**, **Draw** on the right.
  - Collapsible right **Draw** rail with Cairo vector-icon tools (**Freehand**,
    **Rectangle**, **Ellipse**, **Arrow**, **Text** via PangoCairo with full
    Unicode/multi-line support, and in-canvas **Eyedropper**), 2×3 quick color
    palette, 2D HSV + HEX custom color picker popover, and **Stroke** / **Font**
    steppers. Opens unfocused (pan-ready); clicking an active draw tool
    unselects it without closing the rail.
  - Incremental in-place Cairo rendering for drawing operations, `Ctrl+C`
    clipboard copy of the edited canvas, and safe atomic save via GdkPixbuf
    (`original_edited.ext`, automatic `.png` fallback for non-writable formats
    such as WebP, `fsync` + atomic rename, and explicit overwrite
    confirmation).

## 1. Prerequisites

Run the environment check script first:

```bash
./scripts/preflight.sh
```

On Arch / CachyOS, install GTK4, Rust, build tools, and GStreamer plugins:

```bash
sudo pacman -S --needed \
  gtk4 base-devel pkgconf rustup \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-libav gst-plugin-gtk4 gst-plugin-va
rustup default stable
```

`gst-plugin-gtk4` supplies `gtk4paintablesink` (do not substitute the GTK3
`gst-plugin-gtk` package). `gst-plugin-va` supplies VA-API hardware decoders
when supported by the GPU driver.

Verify runtime availability:

```bash
pkg-config --modversion gtk4
pkg-config --modversion gstreamer-1.0
gst-inspect-1.0 playbin
gst-inspect-1.0 gtk4paintablesink
gst-inspect-1.0 va
```

Requirements: Rust `1.92` or newer, GTK `4.12+` (verified on GTK `4.24.2` and
GStreamer `1.28.9`).

## 2. Build and run

Run checks and unit tests:

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
```

Verify feature-gated builds without GStreamer:

```bash
cargo check --no-default-features
cargo check --no-default-features --features image-edit
cargo build --no-default-features
```

Confirm the image-only binary does not link GStreamer:

```bash
if ldd target/debug/mm | grep -qi gstreamer; then
  echo 'Unexpected GStreamer linkage in image-only build'
else
  echo 'Image-only build has no GStreamer linkage'
fi
```

Run the application:

```bash
cargo run
cargo run -- "$HOME/Pictures/example.jpg"
cargo run -- "$HOME/Music/example.flac"
cargo run -- "$HOME/Videos/example.mp4"
```

You can also drag and drop any local media file directly onto the window.

## 3. Playback diagnostics

Optional environment variables for GStreamer troubleshooting and A/B testing:

- `MINIMAL_MEDIA_PLAYBIN=playbin3` — use `playbin3` instead of default `playbin`.
- `MINIMAL_MEDIA_FORCE_SW_DECODERS=1` — force software video decoding (`playbin` only).
- `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` — keep `playbin`'s inherited `deinterlace`
  and `soft-colorbalance` software filters for CPU comparison.

Start `mm` from a terminal to observe `tracing` logs:

- Viewing images never logs `Initializing GStreamer lazily`.
- Opening the first audio/video file logs lazy GStreamer initialization once.
- `GStreamer instantiated decoder` reports the actual decoder chosen (e.g.,
  `vah264dec` or `avdec_h264`).
- Switching media, closing editors, or exiting brings pipelines to `NULL` and
  stops background timers so idle CPU returns to 0%.

## 4. Controls and shortcuts

Images, audio, and video share one naturally sorted looping folder collection.

| Input | Action |
|---|---|
| `Ctrl+O` / Open icon / Drag & Drop | Open a local media file |
| Previous / Next icons, `Alt+Left` / `Alt+Right`, `Page Up` / `Page Down` | Navigate previous/next media in folder (loops at ends) |
| `Left` / `Right` | Previous/next item (images) or seek ±10 s (audio/video) |
| `Up` / `Down` / Mouse wheel over audio/video | Adjust volume ±5% (starts at 70%) |
| `Space` / Click media canvas / Play-Pause button | Pause or resume audio/video |
| `M` / Mute button | Mute or unmute audio |
| Double-click media canvas / Fullscreen button | Toggle fullscreen (`Esc` exits; Sway handles `Mod+F`) |
| Mouse wheel over image | Zoom around pointer |
| Drag over image | Pan image |
| `+` / `=` / `-` / `0` | Zoom in / zoom out / fit to viewport |
| Rotate icon | Rotate image 90° clockwise (viewer) |
| `Ctrl+C` | Copy displayed image (viewer) or edited canvas (image editor) to clipboard |
| `Delete` | Move current media file to system trash (with confirmation) |
| **Edit** button | Open Image Editor (images) or Trim Panel (audio/video) |

### Trim panel controls

- **Left-click / drag on timeline:** Set Start marker and live-scrub playback.
- **Right-click / drag on timeline:** Set End marker and live-scrub playback.
- **Preview Selection / Reset / Export… / Cancel:** Preview `[start, end]`,
  restore full range, or export atomically to `original_trimmed.ext`.
- `Esc`: Close trim panel (when not fullscreen).

### Image editor controls

- `Ctrl+Z`: Undo
- `Ctrl+Shift+Z` / `Ctrl+Y`: Redo
- `Ctrl+C`: Copy edited image to clipboard
- `Ctrl+S`: Save edited image (`original_edited.ext`, automatic `.png` fallback when needed)
- `Esc`: Exit fullscreen, or close editor (prompts if there are unsaved changes)

## 5. Supported formats and library behavior

Media detection is extension-based (ASCII case-insensitive):

- **Images:** `jpg`, `jpeg`, `png`, `webp`, `bmp`, `gif`, `svg`, `heic`,
  `heif`, `jxl`, `avif`, `tif`, `tiff`
- **Audio:** `mp3`, `flac`, `wav`, `ogg`, `aac`
- **Video:** `mp4`, `mkv`, `avi`, `mov`
- **Sidecar subtitles:** `srt`, `ass`, `ssa`, `vtt`, `sub`, `smi`

`MediaLibrary` scans only the opened file's parent directory (non-recursive)
without decoding file contents during scan. Opened symbolic links resolve to
their target before scanning; symlink entries encountered during directory
scans are skipped.

## 6. Native Wayland verification

With the window open in Sway:

```bash
swaymsg -t get_tree | jq '.. | objects | select(.app_id? == "app.minimalmedia.viewer") | {name, shell, app_id}'
```

Expected output reports `shell: "xdg_shell"` and
`app_id: "app.minimalmedia.viewer"`.
