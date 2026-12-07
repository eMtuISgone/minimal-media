# Architecture decisions

## Milestone 1 — foundation

- GTK4 is accessed through the stable `gtk4` Rust crate, pinned to `0.11.5`.
  The crate itself documents Rust `1.83`, but its current GTK-rs core dependency
  line (`gdk-pixbuf` 0.22) requires Rust `1.92`; the project therefore declares
  `rust-version = 1.92`. The project uses Rust edition 2021.
- The GTK binding enables the `v4_12` API feature because the verified target
  machine has GTK 4.24.2. This allows use of
  `CssProvider::load_from_string` instead of the deprecated older loader.
- Positional file arguments are routed by `GApplication` through
  `HANDLES_OPEN`. `NON_UNIQUE` makes each launch a separate local instance.
  The open handler logs the `GFile` path or URI; it does not load media yet.
- The dark appearance is supplied by a small application CSS provider. This
  avoids depending on a desktop portal or deprecated dark-theme settings.
  Extend the stylesheet when new application widgets are introduced rather
  than requiring the GTK 4.20 color-scheme API at this stage.
- `tracing` plus `tracing-subscriber` are used so file-argument log messages
  are visible in the terminal. `anyhow` and `thiserror` are deferred until a
  milestone introduces error paths that need them.
- Playback and editing feature gates exist, but their dependencies remain
  absent. GStreamer is not linked or initialized in these milestones.
- The user confirmed that two separate launches create two windows and that
  Sway reports `shell = xdg_shell` with
  `app_id = app.minimalmedia.viewer`. Milestone 1 is accepted.

## Milestone 2 — media library

- The library uses only the Rust standard library. The natural comparator is
  small and tailored to the project's filename-navigation use case; no extra
  sorting crate is justified.
- Directory scanning uses one `read_dir` pass and does not recurse. Type
  detection is extension-only; the scan does not open or decode media content.
- The collection stores a directory path, media paths, media kinds, the
  current index and the optional looping flag. Media items are not loaded into
  memory.
- Supported media is kept in one natural filename order. Numeric runs compare
  by numeric value without integer parsing, so very long digit sequences do
  not overflow. Equal numeric values sort with fewer leading zeroes first.
  ASCII case is ignored for the primary comparison; the original filename is
  used as a deterministic tie-break.
- Filesystem entry errors and entries whose metadata cannot be read are
  skipped. A failure to open the target directory is returned as `io::Error`.
  Symlink entries are skipped because `DirEntry::metadata` does not follow
  symlinks. Corrupt media is still listed when its extension is supported;
  decode errors belong to the playback/image layers.
- Looping is disabled by default. `refresh()` is explicit and preserves the
  selected path and looping preference where possible. No watcher or
  background scan is introduced.
- The library is not connected to GTK in this milestone. The UI integration
  and image decode path belong to Milestone 3.

## Milestone 2 validation — accepted

- The user reported `cargo fmt --check` clean after running `cargo fmt`.
  The uploaded target-machine review records `cargo check`, `cargo test` (9/9
  tests at that point) and Clippy with `-D warnings` as successful.
- The user accepted Milestone 2 after completing the formatting check. The
  M3 branch adds further library edge-case and symlink tests; those are part
  of the current M3 validation gate.

## Milestone 3 — image viewer

- The path explicitly opened by the user is canonicalized before the media
  library scans its parent directory. This makes an opened symlink select its
  real target. Symlink entries encountered while scanning are still skipped;
  the viewer navigates the target's real parent directory.
- The application controller owns the `MediaLibrary`, main window and
  `ImageViewer` for the lifetime of that application process. Both `activate`
  and `open` route through this controller. The project remains `NON_UNIQUE`,
  so separate launches still create separate application windows/processes.
- Image decoding uses GdkPixbuf and Cairo through the existing `gtk4` crate
  re-exports; no image or image-processing dependency was added. The system's
  installed GdkPixbuf loaders determine the actual format coverage.
- One named worker thread performs decoding at a time. It returns only plain
  pixel bytes and dimensions over an MPSC channel. GTK widgets, Cairo image
  surfaces and cache mutations remain on the GTK main thread. The result
  polling timer exists only while a decode is active or queued, rather than
  waking the main loop continuously while the viewer is idle.
- The first decode is constrained to a 1600 x 1200 preview. Images already
  smaller than those bounds are decoded at native size rather than enlarged.
  A full-resolution decode is requested after explicit zoom passes the
  preview's approximately 1:1 scale, only when the original is larger than
  the preview. Fit-to-window
  does not upscale small images. Zoom is limited to a fit-relative lower bound
  and 16.0: the lower bound is one tenth of fit scale, with a 0.01 absolute
  floor that is capped at the fit scale so zooming out never jumps in.
- The cache holds at most three image surfaces. A single low-priority prefetch
  may target only the immediately next media item, and only when that item is
  an image. If navigation makes that same in-flight prefetched image current,
  its result may be used; unrelated stale prefetch results are discarded.
  There is no directory-wide prefetch or filesystem watcher.
- GdkPixbuf applies embedded orientation before the viewer reads the pixels.
  Pixel bytes are converted to Cairo ARgb32 on the decode worker; only the
  Cairo surface is created on the GTK main thread. The target CachyOS laptop
  is little-endian x86-64, so conversion uses BGRA ordering with premultiplied
  alpha.
- Audio and video remain navigable but display a placeholder until the
  playback milestone. The image Edit button remains disabled until the image
  annotation milestone.
- The GTK file chooser accepts local paths. Remote GFile/URI selection is
  reported as unsupported in this personal desktop application.

Known M2 sorting and path behavior retained in M3:

- Natural sorting is ASCII case-insensitive only. Non-ASCII characters use
  their UTF-8 byte order; no locale collation is attempted.
- An extension that is not valid UTF-8 is ignored by extension detection.
  Hidden files with supported extensions (for example `.vacation.png`) are
  included; names such as `.bashrc` have no extension and are ignored.
- With a one-item collection, enabling looping does not navigate to the same
  item; previous/next remain disabled.

## Milestone 3 target-machine validation — 2026-12-03

Reported as passing on the target CachyOS/Sway laptop:

- `cargo fmt --check`, `cargo check`, `cargo test` (23 tests), and Clippy with
  `-D warnings` all passed before the minimum-zoom correction.
- Command-line and GTK file-chooser image opening; supported image formats.
- JPEG EXIF orientation, fit, rotation, pointer-centred zoom-in and drag pan.
- Mixed-media navigation; audio/video entries are detected but not playable
  until the playback milestone.
- A 5160 x 2160 WebP displayed after an observed loading interval of about
  0.5 seconds; an empty `.png` file showed an error without crashing.
- During the reported observation, memory use appeared stable at about 1.8%
  of 7707.3 MB (approximately 139 MB), and idle CPU was 0%.

M3 follow-up carried into the M4 branch:

- The fit-relative zoom minimum and its two unit tests are included in this
  M4 source tree. The target-machine confirmation of the new zoom floor is
  deliberately combined with the M4 test pass, as requested by the user.
- Formal cold-start and `/proc/<pid>/status` VmRSS/VmHWM and 20-item navigation
  measurements remain pending; existing partial observations are recorded in
  `docs/PERF.md`.
- The M1 Sway `xdg_shell`/`app_id` check passed. Recheck it once against this
  revision while validating the GStreamer GTK paintable sink.

## Milestone 4 — playback spike

- GStreamer is the only playback engine. The Rust binding is pinned to
  `gstreamer = 0.25.4`; its GLib dependency line is `0.22`, matching the GTK4
  binding already used by this project. No FFmpeg executable is spawned.
  The optional `gst-libav` system plugin may provide additional codec support
  in-process through GStreamer.
- The `playback` Cargo feature enables the optional GStreamer crate. Building
  with `--no-default-features` excludes the playback module and GStreamer
  dependency. Runtime `gst::init()` is guarded by a `OnceLock` and is called
  only when an audio or video file is opened. Opening or navigating images
  does not initialize GStreamer.
- `playbin` is the default playback element. `playbin3` can be selected for a
  comparison with `MINIMAL_MEDIA_PLAYBIN=playbin3`; the normal default remains
  `playbin`, because the `force-sw-decoders` play flag is not implemented by
  `playbin3`.
- Audio-only files enable the audio stream and disable video. Video files
  enable audio and video. Subtitle/text output is disabled in this spike;
  subtitle discovery/selection is deferred until the player milestone.
- Video output uses the `gtk4paintablesink` element from the system
  `gst-plugin-gtk4` package. Its `paintable` property is attached to a GTK
  `Picture`; audio uses playbin's automatic audio sink. The application uses
  only a small playback page and Play/Pause + Stop controls in this spike.
- The VA plugin is discovered through GStreamer's runtime element-factory
  registry by looking for known VA decoder factories such as `vah264dec`,
  `vah265dec`, `vaav1dec`, `vavp8dec` and `vavp9dec`. A `deep-element-added`
  handler logs the decoder factory that playbin actually instantiates; finding
  a VA factory alone is not treated as proof that hardware decode was chosen.
- Set `MINIMAL_MEDIA_FORCE_SW_DECODERS=1` with `playbin` to request software
  decoding. The comparison must use the same 1080p test file in both modes.
  The default hardware-capable run leaves decoder autoplugging to GStreamer;
  no GPU is assumed. If the software result is too CPU-intensive for this
  laptop, stop and report rather than switching media engines.
- Every media change drops the previous session after setting its pipeline
  to `NULL`; the bus watch is removed with its ownership guard. EOS and errors
  are observed from the GLib main context. Seek, volume, speed, subtitles,
  track selection and UI polish are left for the next playback milestone.

## Milestone 4 build follow-up — 2026-12-04

- GTK4 `Picture::set_paintable` accepts `Option<&impl IsA<Paintable>>`. Passing a bare `None` leaves the generic paintable type ambiguous (Rust error E0283). All three paintable-clear calls now use the explicit type `None::<&gtk::gdk::Paintable>`. This changes no runtime behavior; it only makes the intended empty paintable type explicit to the compiler.

## Milestone 4 validation — pending target-machine test

- `cargo fmt --check`, `cargo check`, `cargo test`, Clippy and
  `cargo check --no-default-features` must be run on the target machine.
- Verify that opening only an image produces no GStreamer initialization log.
  Opening an audio or video file should initialize GStreamer exactly once.
- Verify `playbin`, `gtk4paintablesink` and VA decoder factories with
  `gst-inspect-1.0` and the application logs. Record the actual decoder chosen.
- Compare the same 1080p video in automatic/hardware-capable mode and forced
  software mode. Record CPU, RSS, visual smoothness, audio/video sync and
  whether the pipeline can be stopped and released without errors.
- No decision to proceed beyond the spike is made until the target-machine
  results are reviewed.

### Clippy compatibility: optional decoder inspection

The `deep-element-added` callback returns an optional value. Missing signal arguments or elements without a factory now use the `?` operator to return `None` directly, satisfying Clippy's `question_mark` lint without changing runtime behavior.

## Milestone 4 v2 — flags experiment and playback hardening

Written after the M4 review; no new feature, no new dependency.

- **Video flags experiment.** playbin's inherited default flags on GStreamer
  1.24 (checked in a test environment) are
  `video+audio+text+soft-volume+deinterlace+soft-colorbalance`
  (`playbin3` additionally has `buffering`). `deinterlace` and
  `soft-colorbalance` are software filters. The hypothesis, not yet measured
  on the target laptop, is that they can force frames out of the VA/GL path
  into system memory and cost CPU. For video, v2 therefore unsets both.
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` restores the M4 behaviour for an A/B
  comparison. The final flag set is logged as `Applied playbin flags`.
  Keep the change only if the 60-second CPU average on the target laptop
  improves, or at least does not regress; the README has the commands.
- **EOS.** On EOS the bus watch sets the pipeline to PAUSED, records
  `finished` and notifies the UI through the new `on_stopped` callback, which
  sets the play button back to "Play". The next play request seeks to 0
  (FLUSH) and resumes. The bus callback holds a weak pipeline reference, so
  there is no reference cycle.
- **Errors.** A bus `Error` sets the pipeline to NULL (decoders and sinks are
  released), shows the message and calls `on_stopped`. A later play request
  starts the pipeline again from NULL.
- **Failed start.** If `set_state(Playing)` fails the pipeline is set to NULL
  before the error is returned, so a half-started pipeline is never dropped.
- **Playing state.** The `paused` bool is gone. `is_playing()` asks the
  pipeline and uses the pending target state while an asynchronous change is
  running.
- **Tests.** Four unit tests cover the flag logic on a real `playbin`
  element (they return early if GStreamer or playbin is not installed).
  Total: 29 tests.
- **Verified where the code was written** (Ubuntu 24.04 container, GTK 4.14,
  GStreamer 1.24, Rust 1.100): `cargo check`, `cargo clippy --all-targets -D
  warnings`, `cargo test` (29/29) and `cargo build --no-default-features`
  passed. Not verified there: Wayland/Sway, VA decoding and any CPU effect of
  the flag change; those need the target laptop.
- **Formatting.** The container's newer rustfmt reports diffs in untouched
  files, so `cargo fmt` was not run over the project. Run `cargo fmt --check`
  on the target machine; if it complains, run `cargo fmt`.

## Milestone 5.0 — playback module split and PlayerView extraction

- `src/playback.rs` was split into `src/playback/mod.rs`,
  `src/playback/session.rs`, and `src/playback/view.rs` without changing
  runtime playback behavior.
- `PlayerView` now owns the playback `gtk::Stack`, video `gtk::Picture`,
  status label, bottom control bar, and `RefCell<Option<PlaybackSession>>`,
  replacing the seven `#[cfg(feature = "playback")]` fields previously spread
  across `AppController`.
- Confirmed on the target CachyOS/Sway laptop: `cargo check --all-targets`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test` (29/29), and
  `cargo check --no-default-features` all passed, and interactive image/audio/video
  playback behaved identically.

## Milestone 5.1 & 5.2 — accurate seek, bug fixes, volume/mute, and keyboard controls

- **Exact seeking.** `PlaybackSession::seek` now uses
  `SeekFlags::FLUSH | SeekFlags::ACCURATE` instead of `KEY_UNIT` so timeline
  clicks and drags land on the exact timestamp rather than snapping back to
  an earlier keyframe.
- **Seek-drag stability.** `PlayerViewInner` caches `known_duration`,
  `last_known_position`, and `desired_playing` for the active session so
  transient `None` duration/position queries or async preroll transitions
  during rapid `FLUSH` seeks never disable (`gray out`) the seek scale or
  kill the 250 ms progress timer.
- **Minimal bar.** The redundant `Stop` button was removed from the bottom
  playback bar; pipeline teardown still runs automatically on media change
  and window close.
- **Volume, mute, and shortcuts.** Added `Mute`/`Unmute` (`M`) and a volume
  slider (`Up`/`Down` ±5%) whose state persists across tracks in the same
  session. During active playback, `Left`/`Right` seek ±10 seconds, while
  `Alt+Left`/`Alt+Right`, `Page Up`/`Page Down`, and the header bar buttons
  navigate previous/next files in the folder.

## Milestone 7 — shared trim model, audio waveform, and table-driven audio export

- **Module structure (`src/trim/`).** Replaced the flat `src/trim.rs`
  placeholder with `src/trim/{mod.rs,model.rs,waveform.rs,export.rs,view.rs}`
  behind the `trim` Cargo feature (`trim = ["playback", "dep:gstreamer-app"]`).
  `--no-default-features` continues to compile with no GStreamer linkage.
- **Approved dependency.** Added `gstreamer-app = "=0.25.2"` (latest `0.25.x`
  release matching `gstreamer = "=0.25.4"`) for typed `AppSink` waveform
  extraction. No extra system packages are required (`gst-plugins-base` already
  provides `libgstapp`).
- **Shared trim model (`model.rs`).** `TrimRange`, `TrimMode` (`FastCut` /
  `AccurateCut`), `default_output_path` (`original_trimmed.ext`), sibling
  `temporary_export_path`, and `commit_temporary_export` (atomic rename with
  explicit overwrite guard) are shared between audio trim (M7) and upcoming
  video trim (M8).
- **Segment preview (`playback/session.rs`, `playback/view.rs`).** Added
  `PlaybackSession::play_segment(start, end)` using
  `SeekFlags::FLUSH | ACCURATE | SEGMENT` and `MessageView::SegmentDone`
  handling. Subsequent normal seeks or play/pause clear the segment stop
  boundary so regular playback is never trapped at the preview end.
- **Streaming waveform (`waveform.rs`).** Runs a dedicated short-lived
  `uridecodebin -> audioconvert -> audioresample -> appsink` (`sync=false`,
  mono 4 kHz `S16LE`) pipeline only when the trim panel opens. `PeakReducer`
  folds samples directly into bounded `(min, max)` buckets (default 600 peaks)
  without retaining decoded PCM in RAM; `PipelineGuard` guarantees `NULL`
  teardown on completion, error, or cancellation.
- **Table-driven export (`export.rs`).** `AUDIO_EXPORT_TABLE` defines Fast Cut
  and Accurate Cut pipelines for `mp3`, `flac`, `wav`, `ogg`, and `aac`.
  `probe_audio_export_capabilities` inspects installed GStreamer factories so
  unavailable modes (such as Fast Cut for native FLAC or missing encoder
  plugins) disable cleanly with an explanation. A pad probe on the export tail
  drops pre-seek buffers, `FlushStart`/`FlushStop`, and out-of-range boundary
  frames; collected `TagList` metadata (including embedded cover art) is
  forwarded to `gst::TagSetter` elements; temp files are deleted on cancel or
  failure and atomically renamed only after EOS.
- **Interactive UI (`view.rs`, `app.rs`, `data/style.css`).** Added a
  collapsible `TrimPanel` above the bottom controls with Cairo waveform
  rendering, draggable Start/End handles, live playhead synced via
  `PlayerView::set_on_playback_change`, `Preview Selection`, `Reset`, mode
  toggles, `Export…` with overwrite confirmation `AlertDialog`, progress bar,
  and `Cancel`. All workers and timers stop when closed or paused.
- **Interactive fixes folded into M7.**
  - `src/image.rs`: switched Cairo source filter to `Filter::Bilinear` during
    interactive drag panning and back to `Filter::Good` on drag release,
    eliminating CPU box-convolution lag when panning zoomed-out images below
    0.75 scale.
  - `src/playback/view.rs`: replaced `GestureClick` on `seek_scale` with
    `EventControllerLegacy` in Capture phase so `GtkRange` does not cancel
    scrub-pause; holding/scrubbing the seek bar now cleanly pauses playback and
    commits a single accurate seek on release.
- **Target-machine validation (CachyOS/Sway, 2026-12-06).** Confirmed by user:
  `cargo fmt --check`, `cargo check --all-targets`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test` (55/55, including
  WAV Fast/Accurate Cut and FLAC tag + cover-art preservation tests), and
  `cargo check --no-default-features` all passed; interactive image panning,
  video scrubbing, waveform playhead sync, and Fast/Accurate Cut audio export
  verified with minimal resource usage.

## Milestone 6 (retrospective log) — fullscreen, fit scaling, tracks, and Capture shortcuts

Recorded after PR #2 and PR #3 were merged so the decision history stays complete:

- **Fullscreen mode (`src/app.rs`).** Added a Fullscreen header-bar button,
  `F`/`F11`, double-click, and `Esc` exit with 2.5 s pointer-inactivity chrome
  and cursor auto-hiding.
- **Landscape preview fit scaling (`src/image.rs`).** Preview decode renders
  from `Pixbuf::from_file` downscaled to `2560x1440` and `fit_zoom` allows the
  preview buffer to fill the viewport up to true 1:1 original resolution
  (eliminating excessive margins on large images). Retaining full-file decode
  before downscaling is an intentional maintainer preference for crisp scaling.
- **Audio & subtitle track selection (`src/playback/`).** Added a `Tracks`
  popover with audio stream switching, subtitle stream selection, sidecar
  auto-discovery (`.srt`, `.ass`, `.ssa`, `.vtt`, `.sub`, `.smi`), and manual
  external subtitle loading.
- **Capture-phase shortcuts & cubic volume (PR #3).** Moved window key handling
  to `PropagationPhase::Capture` so focused buttons/scales cannot hijack `Space`
  or arrows, mapped UI volume to playbin amplitude with `v^3`, and retained the
  previous preview surface in the 3-item cache on navigation.

## Post-M7 stabilization — code review bug fixes and hardening (2026-12-06)

Applied directly on `main` per maintainer instruction before starting M8:

- **Coalescing image decode queue & safe pixel conversion (`src/image.rs`).**
  Replaced the unbounded request `mpsc::channel` with a single-foreground /
  single-prefetch `WorkerQueue` (`Mutex + Condvar`) so rapid navigation never
  builds up stale background decodes, and restored checked arithmetic plus
  `try_reserve_exact` in `to_cairo_pixels` (while intentionally keeping
  `Pixbuf::from_file` + `scale_simple` to `2560x1440`).
- **Subtitle `text` flag & non-blocking `AsyncDone` restores (`src/playback/session.rs`).**
  Unsetting subtitles (`None`) now clears playbin's `text` flag (previously
  setting `current-text = -1` left playbin in auto-select mode), embedded
  subtitles default to off unless a sidecar file is found, and external
  subtitle position/track restoration plus `Null`/`Ready` segment preview
  preroll now run asynchronously on `MessageView::AsyncDone` instead of
  blocking the GTK main thread for up to 500 ms.
- **Audio-only view & seek-range deduplication (`src/playback/view.rs`, `data/style.css`).**
  Added a centered audio card showing filename and duration during audio
  playback and avoided redundant `seek_scale.set_range` calls on every 250 ms
  tick when duration has not changed.
- **Trim export progress, header preservation, extension guard, and waveform EOF (`src/trim/`, `src/app.rs`).**
  - Export progress is now measured from accepted buffers in the tail pad probe
    (using both PTS offset and accumulated duration), preventing stuck 0% bars
    when muxers reset output timestamps to 0 after seek.
  - `install_trim_range_probe` now always preserves `gst::BufferFlags::HEADER`
    buffers and inspects `PadProbeData::BufferList` as well as single buffers.
  - Added `validate_export_extension` so mismatched extensions (e.g. saving MP3
    data as `.wav`) are rejected in both the dialog and export engine.
  - Added `no-more-pads` detection in `src/trim/waveform.rs` so files without
    an audio stream fail promptly instead of polling indefinitely.
  - Synced `TrimPanel` visibility with fullscreen chrome hiding, deferred
    `on_exported` via `idle_add_local_once` to avoid removing an active GLib
    timer source, reloaded the active audio item automatically if the user
    overwrites the open source file, and added an `AlertDialog` confirmation
    before switching media while an export is running.
- **Target-machine validation (CachyOS/Sway, 2026-12-06).** Confirmed by user:
  all build, Clippy, 61/61 unit tests, `--no-default-features`, and interactive
  checks passed with no issues.

## Milestone 8 — video trim (Accurate Cut) and Fast Cut spike decision (2026-12-07)

- **Table-driven video Accurate Cut (`src/trim/video_export.rs`).** Added
  `VIDEO_EXPORT_TABLE` for `mp4` (`x264enc`/`openh264enc`/`vah264enc` +
  `h264parse`, `avenc_aac`/`fdkaacenc`/`faac` + `aacparse`, `mp4mux`), `mkv`
  (`matroskamux`, `opusenc`/`vorbisenc`/`lamemp3enc`), `mov` (`qtmux`), and
  `avi` (`avenc_mpeg4`, `lamemp3enc`, `avimux`). Both video+audio and silent
  (video-only) clips are supported via `uridecodebin` + per-stream `queue`
  branches. Installing `install_trim_range_probe` on the upstream `src` pad
  and gating buffers until the post-seek `Segment` event eliminated
  `Got data flow before segment event` warnings cleanly.
- **Lightweight video timeline & live frame scrubbing (`src/trim/view.rs`, `src/playback/view.rs`, `src/app.rs`).**
  Enabled the header-bar `Trim` button for `MediaKind::Video`. Video trim
  opens immediately without running a waveform decode pipeline, rendering a
  compact 64 px timeline bar and throttling accurate seeks (100 ms + final seek
  on drag release) so dragging Start/End handles previews exact frames live.
- **Exact Preview Selection stop (`src/playback/session.rs`).** Replaced
  `SeekFlags::SEGMENT` with a stop-bounded `FLUSH | ACCURATE` seek handled via
  `MessageView::Eos` when `segment_active` is set, fixing the ~1 s early cutoff
  caused by `SegmentDone` firing before buffered audio/video sinks finished
  draining.
- **Video Fast Cut spike decision (M8.3 -> disabled).** Stream-copy remuxing
  with `filesrc -> parsebin -> queue -> muxer -> filesink` and
  `KEY_UNIT | SNAP_BEFORE` seeking stalled in `matroskamux` / `mp4mux` after
  header initialization on the target machine. Per the M8 spike stop-condition,
  video Fast Cut was removed and left disabled with a clear UI message; the
  maintainer confirmed Accurate Cut is sufficient for personal use and no
  `ffmpeg-export` fallback is needed. Audio Fast Cut remains unchanged.
- **Target-machine validation (CachyOS/Sway, 2026-12-07).** Confirmed by user:
  clean build, Clippy, 64/64 unit tests, `--no-default-features`, exact
  Preview Selection stop, and video Accurate Cut export all passed.

## Milestone 9 — non-destructive Cairo/GdkPixbuf image editor (2026-12-07)

- **Module structure (`src/image/`).** Split `src/image.rs` into
  `src/image/{mod.rs,viewer.rs,edit_model.rs,edit_render.rs,edit_view.rs}` with
  all editor code gated behind `#[cfg(feature = "image-edit")]` and zero new
  crate dependencies (Cairo & GdkPixbuf only).
- **Non-destructive operation list (`edit_model.rs`, `edit_render.rs`).**
  `EditDocument` layers `Rotate90Cw`, `Crop`, `Rect`, `Ellipse`, `Arrow`,
  `Freehand`, and `Text` over the untouched full-resolution `ImageSurface`,
  providing exact Undo/Redo/Reset and live preview. `Flip H`, `Flip V`, and
  `Resize` were removed per maintainer preference for a minimal UI.
- **Runtime format probing & safe atomic save (`edit_render.rs`).**
  `writable_image_formats` queries `Pixbuf::formats()` (`is_writable()`) at
  runtime (handling modern GdkPixbuf/glycin setups where
  `gdk-pixbuf-query-loaders` only lists extra external modules). Default save
  path is `original_edited.ext`, automatically falling back to `.png` when the
  source extension is not writable (such as WebP), writing to a sibling temp
  file and atomically renaming only after explicit overwrite confirmation.
- **Compact single-bar & collapsible Draw rail (`edit_view.rs`, `app.rs`, `data/style.css`).**
  Entering Edit mode hides the main `HeaderBar` so only one top bar appears
  (`Pan | Crop | Draw | Rotate | Undo | Redo | Reset | Fullscreen | Save… | Done`).
  Selecting `Draw` opens an 82 px right sidebar with custom 18×18 Cairo vector
  icons (`Freehand`, `Rect`, `Ellipse`, `Arrow`, `Text`), 2×3 color palette,
  and compact `Stroke`/`Font` steppers. Draw tool buttons are ungrouped so the
  rail starts unfocused (panning like `Pan` mode) and clicking an active tool
  returns to pan behavior without closing the rail. Crop confirmation and Text
  entry appear as floating bottom overlays over the canvas.
- **Input focus & fullscreen shortcut fix (`src/app.rs`).** Added
  `focus.is::<gtk::Text>()` to the Capture-phase key guard (GTK4 `Entry`
  focuses its internal `gtk::Text` child) and removed the `F`/`F11` fullscreen
  keyboard shortcuts per maintainer request (Sway's `Mod+F` and the Fullscreen
  button handle fullscreen without conflicting with typing).
- **Verification status.** Core M9.0–M9.4 builds and interactive tests passed
  on the CachyOS/Sway laptop; final verification of the `F`/`F11` removal,
  `gtk::Text` focus guard, unfocused Draw rail toggle state, and M9.5 docs
  (73 tests) is pending on the laptop.
