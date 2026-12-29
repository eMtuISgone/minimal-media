# AGENTS.md: Minimal Media

Instructions for coding agents maintaining this repository. Read this file
before touching code, and re-read "Hard rules" and "Working method" at the
start of every task. These instructions override defaults.

## 1. What this project is

Minimal Media is a completed, lightweight personal media viewer and
editor written in Rust:

- GUI: GTK4 through `gtk4` (gtk-rs).
- Media: GStreamer through `gstreamer` and `gstreamer-app`. GStreamer is the
  **only** media engine. No FFmpeg executable is ever spawned. The system
  `gst-libav` plugin supplies extra codecs in-process.
- Images & annotations: GdkPixbuf, Cairo, and PangoCairo (`pangocairo`,
  optional behind `image-edit`).
- Binary name: `mm`. Library crate: `minimal_media`. App id:
  `app.minimalmedia.viewer`.

Primary environment (Windows x86-64 support is experimental via MSYS2 UCRT64):

- OS: CachyOS (Arch-based). Compositor: Sway. Display: native Wayland
  (`xdg_shell`, not Xwayland). Shell: Fish.
- Hardware: Acer Aspire 3 A315-57G. Treat CPU and RAM as scarce.
- Verified stack: GTK 4.24.2, GStreamer 1.28.9, Sway 1.12, Rust 1.92+.
  Hardware H.264 decoding works via `vah264dec`; AAC uses `avdec_aac`.

Core priorities: low RAM/CPU, fast image startup, clean mouse-oriented UI,
looping sequential navigation through mixed media in one folder, reliable
audio/video playback and trimming, and fast non-destructive image editing.

Non-goals: do not turn this into VLC, mpv, GIMP, or Audacity. No settings UI
or config file unless explicitly requested. No animations. No libadwaita,
Electron, or web UI.

## 2. Hard rules

1. **Small steps.** Keep each change focused, compilable, and verifiable with
   the checks in section 3.
2. **Do not invent APIs.** Verify exact crate function/type signatures before
   writing code.
3. **Do not claim what you did not run.** If you cannot execute cargo or run
   the GUI in your environment, state that plainly and provide a concrete test
   checklist for the maintainer.
4. **No new dependencies without asking.** Versions of `gtk4`, `gstreamer`,
   and `gstreamer-app` are pinned with `=`; do not change them without
   approval.
5. **Minimal diffs.** Edit only what the task requires. Do not reformat or
   reorganise unrelated code, and never delete or weaken tests.
6. **No hidden background work.** Timers, threads, and watchers must exist only
   while needed and be torn down on every stop/close/error path. Idle CPU must
   remain 0%.
7. **Never overwrite user media silently.** Exports and saves write to a
   sibling temporary file (`fsync` + atomic rename) and require explicit UI
   confirmation before overwriting an existing path.
8. **No shell strings.** Never spawn a shell; pass arguments explicitly if any
   external command is ever introduced (currently none is used).
9. **Stop and ask** when a task conflicts with this file or a decision in
   section 5.
10. **Branch policy.** Do not commit directly to `main` unless the human
    explicitly instructs you to do so. Never force-push. After merging a work
   branch into main, verify the merge and remove that branch locally and on
   origin. Preserve any commits that have not been merged.

## 3. Verification chain

Run all of these before considering a code change verified:

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --no-default-features
cargo check --no-default-features --features image-edit
```

Notes:

- Tests that require GStreamer must return early when GStreamer or the needed
  plugin factory is unavailable.
- `.github/workflows/ci.yml` runs this verification chain on push and pull
  request (with `cargo fmt --check` informational). Windows CI checks the
  GTK4 video sink, builds mm.exe and runs tests under MSYS2 UCRT64.
  Pushes to windows and main also produce a portable test ZIP using scripts/windows/
  and verify it on a separate runner. Keep bundled fonts private to the app.
  Keep the Windows ICO (16–256 px) in sync with the desktop SVG in data/icons.
  Embed it in both portable executables.
  Keep executable Linux packaging tools pinned and verify their SHA-256 hashes.
  Release tags run CI and package Linux and Windows before publishing.
  Test both portable packages through H.264 playback on fresh runners.
  Require WebP decode and PNG pixel round trips on both clean runners.
  Run scripts/test-install.sh in an isolated prefix. Generate codec fixtures
  and tests/portable.rs on build runners only. Keep test files out of packages. Keep the AppImage scanner
  and its dynamically loaded codecs on the bundled library path.
  Bundle Fira Sans in AppImage and ZIP only. Keep tar.gz on system fonts.

Run `python3 scripts/test_playback.py` for the external process sampler.
The Video playback benchmarks workflow compares native builds on each OS.
Keep experimental GTK sinks isolated from the distribution packages and
keep frame-level tracing out of timed measurements.

The standalone pixel harness imports `src/image/pixels/buffer.rs` directly.
Keep this module independent of GTK. Preserve the runtime AVX2 check and
portable path. Never enable AVX2 globally for releases. Use the Image decode
benchmarks workflow for paired file measurements. Keep the forced portable
override test-only and thread-local. The same workflow compares blur and
output packing and runs a test-only Pixelate sampling experiment. Keep
production Pixelate on Cairo. Preserve per-pass rounding for blur.

## 4. Code map

```text
src/memory.rs                         Linux/glibc process allocator tuning before GTK startup
src/atomic_output.rs                  shared temporary output, sync and no-overwrite publication
src/main.rs                           tracing setup, calls minimal_media::app::run()
src/lib.rs                            crate module declarations (playback/trim behind features)
src/app.rs                            GTK application, compact header bar, Cairo icons, drag-and-drop, trash, shortcuts, AppController
src/app/actions.rs                    Input and GTK action bindings
src/app/editing.rs                    Editor and trim lifecycle, switch confirmation
src/app/fullscreen.rs                 Fullscreen chrome and pointer lifecycle
src/app/header.rs                     Header glyphs and button construction
src/app/navigation.rs                 Folder opening, navigation and playback handoff
src/app/icons.rs                      Shared editor, tracks and trim glyphs
src/app/privacy.rs                    EXIF tag action and EXIF confirmation (image-edit)
src/image/privacy/                    Bounded EXIF inspection, TIFF rewrite and lossless copy
src/app/info.rs                       On-demand media information overlay and shortcut
src/library.rs                        MediaKind, MediaItem, MediaLibrary: scan, natural sort, looping navigation, removal
src/image/mod.rs                      image module exports (`ImageViewer`, feature-gated editor modules)
src/image/viewer.rs                   ImageViewer: coalescing decode worker, SVG scaling, cache, zoom/pan/rotate, clipboard copy
src/image/viewer/decode.rs            Preview and full-resolution decoding, EXIF orientation
src/image/pixels.rs                   Shared Cairo, clipboard and encoder pixel conversions
src/image/edit_model.rs               EditOp, EditDocument (revision-tracked Undo/Redo/Reset/Save), CropRect, EditColor (RGB/HSL/HSV/HEX)
src/image/edit_model/object.rs        Compact annotation geometry and style for object history
src/image/edit_render.rs              Cairo/PangoCairo renderer (incremental in-place drawing), eyedropper sampler
src/image/edit_render/eraser.rs        Restore original pixels through round or square strokes
src/image/edit_render/output.rs       Writable formats and atomic GdkPixbuf encoding
src/image/edit_view/mod.rs            ImageEditor widget, top bar, tool options, undo/redo/reset lifecycle
src/image/edit_view/canvas.rs         Canvas pan/zoom/drag/crop/text/eyedropper controllers & viewport drawing
src/image/edit_view/viewport.rs       Bounded high-quality editor background cache
src/image/edit_view/color_picker.rs   2D HSV Saturation×Value + Hue + HEX Cairo color picker panel
src/image/edit_view/selection.rs      Object hit testing, drag previews, handles and in-place repaint
src/image/edit_view/save.rs           Save dialog, overwrite confirmation, clipboard copy, dirty-close prompt
src/image/edit_view/insert.rs         Asynchronous image insertion with a bounded shared Cairo surface
src/image/edit_view/text.rs           Lazy text sidebar and live preview with font family, size, bold and italic
src/image/edit_view/size_control.rs   Contextual size panels, slider, numeric input and presets
src/image/edit_view/widgets.rs        Toggle helpers and Cairo vector icons
src/playback/mod.rs                   playback module exports (`PlayerView`, crate-internal `initialize_gstreamer`)
src/playback/session.rs               PlaybackSession: playbin pipeline, flags, bus watch, seek/segment, audio & subtitle tracks
src/playback/view.rs                  PlayerView: stack, video picture, audio card, scrub-pause seek bar, scroll/cubic volume (70% default), tracks panel
src/trim/mod.rs                       trim module exports (`TrimPanel`, range model, waveform, audio & video export)
src/trim/model.rs                     TrimRange, TrimMode, output/temp path helpers, extension guard, atomic commit
src/trim/waveform.rs                  Streaming GStreamer appsink waveform extractor with bounded PeakReducer
src/trim/export.rs                    Table-driven audio export engine (Fast Cut / Accurate Cut), shared range probe & export guards
src/trim/pipeline.rs                  Common decoder, file sink, validation and atomic publication
src/trim/video_export.rs              Table-driven video export engine (Accurate Cut for mp4/mkv/mov/avi, A/V & silent clips)
src/trim/view.rs                      TrimPanel: Cairo waveform/video timeline, left/right-click handles, live scrubbing, preview, safe export UI
data/style.css                        application-owned dark CSS
scripts/preflight.sh                  reports toolchain, GTK, Sway, and GStreamer plugin status
docs/DECISIONS.md                     architecture decision log (append-only)
docs/PERF.md                          performance observations and measurement commands
```

Cargo features:

- `default = ["playback", "trim", "image-edit"]`
- `playback = ["dep:gstreamer"]`
- `trim = ["playback", "dep:gstreamer-app"]`
- `image-edit = ["dep:pangocairo"]`

Dependencies: Edition 2021, `rust-version = "1.92"`, `gtk4 = "=0.11.5"`
(`v4_12`), `gstreamer = "=0.25.4"` (optional), `gstreamer-app = "=0.25.2"`
(optional), `pangocairo = "0.22"` (optional), `tracing`, `tracing-subscriber`.

### Library (`src/library.rs`)

- One non-recursive `read_dir` pass; detection is **extension-only** (ASCII
  case-insensitive) without opening media content.
- Images: `jpg`, `jpeg`, `png`, `webp`, `bmp`, `gif`, `svg`, `heic`, `heif`,
  `jxl`, `avif`, `tif`, `tiff`.
  Audio: `mp3`, `flac`, `wav`, `ogg`, `aac`.
  Video: `mp4`, `mkv`, `avi`, `mov`.
- Mixed media share one natural filename order (digit runs by value, ASCII
  case-insensitive, deterministic tie-break).
- Symlink entries and subdirectories are skipped; an explicitly opened symlink
  canonicalizes to its target before scanning.
- `AppController::open_path` runs the initial scan on the GIO worker pool.
  A new open or window close cancels the previous request. Only the latest
  result can update GTK. Successful opens enable looping navigation by default
  (`library.set_looping(true)`). `remove_path_and_select_neighbor` updates the
  in-memory list after moving a file to trash.
- During rapid navigation, skip prefetch and defer intermediate playback
  by 160 ms. Cancel pending starts on reselection, close and teardown.

### Image viewer & editor (`src/image/`)

- `viewer.rs`: Start `image-decode-worker` on the first request. Coalesce requests
  in `WorkerQueue` (1 foreground slot + 1 prefetch slot) and wake the GTK task on
  completion. Clear pending edits when navigation changes. Raster images
  use EXIF orientation and bilinear scaling to fit `2560×1440`. JPEG previews
  at 12 MP and above request a reduced decode first to limit peak memory.
  Full resolution loads at `1.05x` zoom and in the editor. Clear cached
  previews on edit and share immutable native raster pixels when possible. SVGs
  rasterize via `Pixbuf::from_file_at_scale` up to preview bounds. Cache holds
  up to 3 preview surfaces within a 32 MiB pixel budget. Reserve space before
  prefetching during image navigation. Release the current image and previews
  before playback. The worker may briefly retain one foreground WebP pixbuf
  up to 48 MiB for 1.2 seconds. Only reuse matching native dimensions, path,
  generation and modification time. Never deliver a scaled preview to Edit.
  Keep fit-view previews across editing and preserve zoomed native views.
  `invalidate_cache` drops overwritten/trashed paths.
  `copy_to_clipboard` converts the Cairo `ARgb32` surface (applying any active
  viewer rotation) to an un-premultiplied `gdk::MemoryTexture`.
- `edit_model.rs` / `edit_render.rs` / `edit_view/` (`image-edit` feature):
  - Revision-tracked non-destructive `EditDocument` (`Rotate90Cw`, `Crop`,
    `Rect`, `Ellipse`, `Arrow`, `Freehand`, `Text`, `Image`, `Erase`) over the untouched original
    `ImageSurface`. Push and redo apply one operation to the rendered surface.
    Share the source until the first write. Never paint into that shared handle.
    Cache at most 12 MiB of scaled background keyed by revision and transform.
    Use full document pixels for export, sampling and clipboard.
    Undo rebuilds from the original. `Flip H`, `Flip V`, and `Resize` were
    intentionally omitted for a lean UI.
  - Text renders via `pangocairo` for full Unicode/font fallback and multi-line
    support. Use the same font settings in rendering and hit testing. Text
    clicks and idle double-clicks reopen annotations. Reuse the text sidebar
    and record one undo step per accepted change. Show an empty frame on
    placement and keep it out of history and exports.
  - Filter fonts on each keystroke. Enter in the search field chooses the
    first result and returns focus to the current draft.
  - Read clipboard images on Ctrl+V only. File and clipboard insertion share
    cancellation and placement. Retain at most 2048 pixels per edge. Keep one
    shared Cairo surface per insertion. Limit unique, history-only image pixels
    to 128 MiB across undo and redo and preserve contiguous steps near the
    current revision. Resize proportionally with corner handles or right-drag.
  - The editor replaces the viewer header. Group Done, Save and history on
    the left, tools and color in the center, and rotate, privacy and fullscreen
    on the right. Keep Crop and drawing toggles independent. Clicking the
    active tool again returns to pan. Use one optional row for brush styles,
    size, quick colors or eraser settings. Keep the HSV and HEX picker and
    presets accessible for recoloring while idle. Build size panels lazily.
  - With no tool selected, left-drag moves a session annotation or pans on
    empty space. Left-drag on a visible handle resizes the selection.
    Right-drag resizes from the nearest corner or arrow endpoint.
    Keep selection handles out of exported pixels. Store one inverse per drag
    and reuse the rendered surface for object changes. Esc clears selection first.
  - Arrow stays active for repeated strokes. Use the same arrowhead
    geometry for painting and hit testing. The insert icon has no dropdown.
  - Preserve round, highlighter and dashed pen styles during object edits.
    Group Blur and Pixelate under Freehand. Show a zoom-aware diameter ring.
    Pens and shapes start at 10 px with independent settings. Effects share a separate
    width and keep independent strengths.
    Sample earlier edits on a canvas-aligned grid. Cache up to 32 MiB of
    filtered tile pixels for one live stroke. Keep only the path and
    settings in history. Replay filters before subsequent crops.
  - Eraser starts at 96 px and replaces the palette with shape, width and opacity controls. Share
    original pixels across strokes. Restore them once per stroke in the
    coordinate system in which the user erased, including after crops.
  - Save probes `Pixbuf::formats()` (`is_writable()`) at runtime, defaults to
    `original_edited.ext` (`.png` fallback for read-only formats like WebP),
    `fsync`s a sibling temp file, and atomically renames after overwrite
    confirmation. Prepare one output buffer in strips on the GTK thread.
    Encode and publish on a worker, marking only the captured revision saved.
    Insert the saved image into the active folder in natural order.
    Never snapshot during an outstanding insert. Confirm before clearing history.

- The right-hand tag reviews JPEG, PNG and WebP EXIF only on demand.
  For an untouched source, confirm before lossless cleanup and disclose
  remaining metadata. When edits exist, offer only an explicitly confirmed
  private PNG of the rendered canvas. Neither flow may replace an existing file.

### Playback (`src/playback/`)

- `PlaybackSession::open` builds `playbin` (or `playbin3` via
  `MINIMAL_MEDIA_PLAYBIN=playbin3`), attaches `gtk4paintablesink` to a
  `gtk::Picture`, and starts playing. Audio uses playbin's automatic sink with
  a centered filename/duration card.
- GStreamer initializes lazily once via `OnceLock` (`initialize_gstreamer`).
- Video flags unset `deinterlace` and `soft-colorbalance` by default (unless
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1`); `text` is enabled only when a sidecar
  subtitle is auto-loaded or the user selects a subtitle track.
- Subtitles: sidecar auto-discovery (`.srt`, `.ass`, `.ssa`, `.vtt`, `.sub`,
  `.smi`), embedded/external selection via the `Tracks` panel, and non-blocking
  external subtitle restore on `MessageView::AsyncDone`.
- Seeking uses `FLUSH | ACCURATE`. The seek bar uses `EventControllerLegacy`
  in Capture phase for scrub-pause. Volume uses a cubic curve (`v³`), defaults
  to `0.7` (70%), persists across tracks, and supports mouse-wheel scroll over
  the playback view.
- Track callbacks must not own their buttons. Cancel pending subtitle
  selection when the session ends. Trim duration follows playback timing
  notifications. Poll only while waveform or export work is pending.
- Selection preview (`play_segment`) uses a stop-bounded `FLUSH | ACCURATE`
  seek (without `SEGMENT`) so sinks drain cleanly to `end` before `Eos`.
- `Drop` sets the pipeline to `NULL` before releasing the bus watch.

### Trim (`src/trim/`)

- `model.rs`: ordered non-overlapping kept ranges, exact gap inversion, `TrimRange`, `TrimMode`, `default_output_path`
  (`original_trimmed.ext`), extension guard, sibling temp path, atomic commit.
- `waveform.rs`: Audio-only short-lived `uridecodebin -> audioconvert ->
  audioresample -> appsink` (`sync=false`, 4 kHz mono `S16LE`) with
  `no-more-pads` guard and bounded `PeakReducer` (600 buckets).
- `export.rs`: `AUDIO_EXPORT_TABLE` (`mp3`, `flac`, `wav`, `ogg`, `aac`) with
  Fast Cut / Accurate Cut, pre-seek/range pad probe preserving
  `BufferFlags::HEADER`, progress tracking, and `TagSetter` metadata/cover-art
  preservation.
- `video_export.rs`: `VIDEO_EXPORT_TABLE` (`mp4`, `mkv`, `mov`, `avi`) with
  Accurate Cut for A/V and silent clips. Give each decoded audio stream
  its own branch and verify encoded samples. Use quality-based x264 and
  MPEG-4 settings. Disclose subtitle omission before export.
  Video Fast Cut is intentionally
  disabled (unreliable GStreamer remuxing).
- `join.rs`: multi-range Accurate Cut maps decoded timestamps to stream time
  and removes gaps before encoding. Filter single-cut buffer lists per
  buffer using segment stream time. Preserve unknown VFR durations and round
  cumulative PCM sample times. Clip PCM on sample boundaries. Single
  ranges keep the existing fast/accurate paths. Advance queued preview
  ranges only on SegmentDone, clearing them on user interruption.
- `view.rs`: Collapsible `TrimPanel` with Cairo waveform (audio) or compact
  timeline (video), left-click Start / right-click End handles with live
  throttled scrubbing (100 ms + final seek on release), playhead sync,
  `Preview Selection`, `Reset`, overwrite confirmation, progress bar, and
  `Cancel`.

### App shell (`src/app.rs`)

- `NON_UNIQUE | HANDLES_OPEN`: each launch is its own process/window.
- Compact `#201f29` header bar with Cairo vector icons (`Open`, `Previous`,
  `Next`, `Zoom Out`, `Zoom In`, `Fit`, `Rotate`), ellipsized `filename (i/n)`
  title, `Fullscreen`, and one contextual `Edit` button (`ImageEditor` for
  images, `TrimPanel` for audio/video). Hidden while `ImageEditor` is open.
- Keep the modal dialog guard until completion. Release it before starting
  a chained confirmation and distinguish cancellation from picker errors.
- Confirm before abandoning image edits or exports, including window close,
  trim close and Escape. Wait for the worker before switching or exiting.
  Require primary media samples and nonempty output before publication.
  Cancellation and publication are mutually exclusive after data sync.
  Insert exported clips in the current library without rescanning.
- Media canvas interactions: drag-and-drop local files, single-click play/pause
  on active audio/video, double-click fullscreen (restoring prior play/pause
  state on media playback).
- Fullscreen (button / double-click; `Esc` exits; no `F`/`F11` app shortcut so
  Sway's `Mod+F` never conflicts) auto-hides chrome and cursor after 3 s of
  pointer inactivity (disabled while `ImageEditor` is open).
  Track motion in window coordinates. Suspend auto-hide for Info and Tracks,
  then start a fresh delay on dismissal. Keep both media pages covered during
  side-button grabs. Run the ignored fullscreen_chrome_lifecycle test under Xvfb.
- `I` or the circled `i` button toggles an in-window overlay below the button.
  Keep it visible across focus changes. Dismiss on outside clicks within the
  app. Use one selectable label for all fields and route Ctrl+A/C to it. Reuse
  viewer dimensions and current playback streams. Never decode or start
  GStreamer just to show file information.
- Middle-click on either image canvas resets zoom and pan only. Editor Delete
  removes only the selection and never falls through to file deletion. Restore
  the original operation index on undo, even when the canvas is now empty.
- Mouse Back/Forward (GDK buttons 8/9 on Linux) share the toolbar navigation actions.
- Capture-phase shortcuts skip when `gtk::Text`, `Entry`, `TextView`,
  `SearchEntry`, or `SpinButton` has focus or when any popover is open.
  Unsaved image edits and active trim exports require confirmation before
  switching media or trashing the active file.

## 5. Decisions already made (do not revisit without asking)

- GStreamer only, no FFmpeg binary or `ffmpeg-export` fallback; Accurate Cut is
  used for video trim.
- Five top-level modules: `app`, `library`, `image`, `playback`, `trim`.
- Compile-time modularity through Cargo features, not a runtime plugin system.
- No `image` or `imageproc` crate; GdkPixbuf, Cairo, and PangoCairo only.
- Dark theme is application CSS (`data/style.css`), not a desktop portal or
  deprecated GTK dark-theme setting.
- Extension-only media detection; natural mixed-media sort.
- Automatic GStreamer decoder selection stays default; software decode is an
  env-var fallback.
- Prefer full decode before bilinear preview downscaling for small JPEGs
  and other raster formats. For JPEGs of 12 MP or more, prioritize lower
  preview memory use even if sharpness differs slightly.
- No `F`/`F11` fullscreen shortcut (Sway `Mod+F` and the Fullscreen button
  handle fullscreen).
- Dark-to-bright video pixelation reproduced identically in mpv comes from the
  source video; do not alter the GStreamer color pipeline for it.

## 6. Working method for maintenance tasks

1. Restate the change concisely and list the exact files to edit.
2. Make the smallest clean fix matching existing style (4-space indent,
   `tracing` logs, no `unwrap` outside tests, explicit `String` errors).
3. Run the verification chain (section 3) when a toolchain is available, or
   clearly separate what was verified vs. what requires testing on the target
   laptop.
4. Keep `README.md`, `AGENTS.md`, and `docs/DECISIONS.md` (append-only) aligned
   with any behavioral changes.

## 7. GTK4 and GStreamer cheat sheet

- `Picture::set_paintable(None)` needs a typed `None`:
  `None::<&gtk::gdk::Paintable>` (avoids E0283).
- In GTK4, `gtk::Entry` delegates focus to its internal `gtk::Text` widget;
  always include `focus.is::<gtk::Text>()` in Capture-phase key guards.
- Bus watch closures must capture a **weak** pipeline reference
  (`pipeline.downgrade()`), never a strong one.
- Always set a GStreamer pipeline to `NULL` before dropping it, including on
  error paths.
- Never poll in the idle loop. Store every active timer's `SourceId` and remove
  it on every stop/close/drop path.
- GTK widgets and Cairo surfaces live on the main thread only; workers exchange
  plain buffers over channels.
- Never call `gst::init()` outside the lazy `initialize_gstreamer()`.
- Keep `playback`, `trim`, and `image-edit` code behind their `#[cfg]` gates so
  `--no-default-features` and `--no-default-features --features image-edit`
  always build cleanly.
- Diagnostic environment variables: `MINIMAL_MEDIA_PLAYBIN` (`playbin` or
  `playbin3`), `MINIMAL_MEDIA_FORCE_SW_DECODERS=1`,
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1`, `MINIMAL_MEDIA_VIDEO_CAPS=1`
  (log negotiated video memory and formats on caps changes without mapping frames).

## Regression checks for 1.5.0

- Validate file versions on cache reuse and before replacing a confirmed destination.
  Preserve editor state if an explicitly opened image fails preview decoding.
  Test pending crops, immediate edit and preview recovery on a private display.
- Keep the single-stream Ogg guard common to both cut modes and joins. Test
  multiple audio streams and audio plus video on both portable runners.
- Keep the installer tests isolated. Never adopt an unrelated mm executable.

## Regression checks for 1.5.1

- Exercise misnamed Ogg input and count decoded samples after a short Vorbis
  Fast Cut on both portable runners. Keep audio typefinding out of navigation.
- Cover transient duration changes, completely clipped selections and a
  changed selection while an export dialog is open.
- Compare the editor version with the open EXIF input. Keep the final symlink
  guard when resolving destination aliases. Check corrupt neighbors before
  discarding edits. Test installer conflicts during the build in a private prefix.
