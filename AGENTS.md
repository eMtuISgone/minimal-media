# AGENTS.md: Minimal Media

Instructions for the coding agent working in this repository. Read this whole
file before touching code, and re-read the sections "Hard rules" and "Working
method" at the start of every task. These instructions override your defaults.

## 1. What this project is

Minimal Media is a lightweight, personal Linux media viewer written in Rust:

- GUI: GTK4 through the `gtk4` crate (gtk-rs).
- Media: GStreamer through the `gstreamer` and `gstreamer-app` crates. GStreamer
  is the **only** media engine. No FFmpeg executable is ever spawned. The
  `gst-libav` system plugin supplies extra codecs in-process.
- Images: GdkPixbuf and Cairo, reached through the `gtk4` crate re-exports.
- Binary name: `mm`. Library crate: `minimal_media`. App id:
  `app.minimalmedia.viewer`.

It is for one person on one machine, so do not generalise:

- OS: CachyOS (Arch-based). Compositor: Sway. Display: native Wayland
  (`xdg_shell`, not Xwayland). Shell: Fish.
- Laptop: Acer Aspire 3 A315-57G. Treat CPU and RAM as scarce.
- Verified there: GTK 4.24.2, GStreamer 1.28.9, Sway 1.12, Rust 1.92 or newer.
  Hardware H.264 decoding works through `vah264dec`; AAC uses `avdec_aac`.

Goals, in priority order: low RAM/CPU, fast startup (especially for images),
a simple mouse-oriented UI, sequential navigation through mixed media in one
folder, audio/video playback, and minimal editing (audio/video trim, image
annotation).

Non-goals: do not recreate VLC, mpv, GIMP or Audacity. No settings UI and no
config file yet. No animations. No libadwaita, Electron or web UI.

## 2. Hard rules

1. **Small steps.** One task = one small change that compiles, passes the
   checks in section 3, and can be tested by the human. Never build a whole
   milestone in one go.
2. **Do not invent APIs.** If you are unsure about a function, type or
   signature, read the crate source in
   `~/.cargo/registry/src/*/<crate>-<version>/` (or the official docs) and
   copy the exact signature. Guessing wastes the human's time.
3. **Do not claim what you did not run.** If you cannot run something (the app
   needs Wayland, a GPU and the human's media files), say so plainly and give
   a test checklist for the human. Never write "tested" or "works" for
   something you only compiled.
4. **No new dependencies without asking.** State the crate, the version, why
   the standard library, GTK or GStreamer cannot do it, and what it costs.
   Versions of `gtk4`, `gstreamer`, and `gstreamer-app` are pinned with `=`;
   do not change them.
5. **Minimal diffs.** Edit only what the task needs. Do not reformat,
   rename, reorganise or "improve" unrelated code. Never delete or weaken a
   test to make something pass.
6. **No hidden background work.** Timers, threads and watchers must exist only
   while they are needed, and be removed when they are not. Idle CPU must stay
   at 0%.
7. **Never overwrite user media.** Any export writes to a temporary file in
   the destination directory and renames it only after success. Overwriting an
   original needs explicit confirmation in the UI.
8. **No shell strings.** If an external program is ever invoked, pass
   arguments as separate `Command` arguments. (Currently none is invoked.)
9. **Stop and ask** when the task conflicts with this file, a decision in
   section 5 would have to change, or you would need more than about 200
   changed lines to finish one step.
10. **Do not commit to `main` directly** unless the human explicitly instructs
    you to do so. Work on a branch named after the milestone (for example
    `m10-desktop`), commit once per step with a short imperative message,
    and never force-push. The human merges after testing.

## 3. Verification chain and definition of done

Run all of these before you say a step is done. They must all succeed:

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --no-default-features     # image-only build: GStreamer must not be needed
cargo check --no-default-features --features image-edit
```

Notes:

- The code is formatted with the maintainer's `cargo fmt`. A newer rustfmt can
  disagree on some files; do not reformat untouched code. In CI, the format
  check is informational only.
- Current test count: 73. A step that adds logic adds tests. Tests that need
  GStreamer must return early when it or the element is missing.
- The CI workflow in `.github/workflows/ci.yml` repeats this chain on push and
  pull request.

A step is **done** only when: the chain passes, behaviour that needs a display
has a clear test checklist for the human, the relevant docs are updated
(section 9), and the human has confirmed the checklist on the laptop.

## 4. Code map (state after M9)

```
src/main.rs             tracing setup, calls minimal_media::app::run()
src/lib.rs              module declarations (playback/trim behind features)
src/app.rs              GTK application, window, header bar, Capture-phase shortcuts, fullscreen chrome, AppController
src/library.rs          MediaKind, MediaItem, MediaLibrary: scan, natural sort, navigation
src/image/mod.rs        image module exports (`ImageViewer`, feature-gated `ImageEditor`, `edit_model`, `edit_render`)
src/image/viewer.rs     ImageViewer widget: coalescing worker queue, cache, zoom/pan/rotate
src/image/edit_model.rs Non-destructive EditOp list, EditDocument (Undo/Redo/Reset), CropRect, safe atomic save-path helpers
src/image/edit_render.rs Cairo operation renderer (Rotate, Crop, Rect, Ellipse, Arrow, Freehand, Text) & GdkPixbuf atomic saver
src/image/edit_view.rs  ImageEditor: single top bar, collapsible Draw right rail with vector icons, floating pills, safe Save UI
src/playback/mod.rs     playback module exports (`PlayerView`, crate-internal `initialize_gstreamer`)
src/playback/session.rs PlaybackSession: playbin pipeline, flags, bus watch, seek/segment, audio & subtitle tracks
src/playback/view.rs    PlayerView: stack, video picture, audio-only view, scrub-pause seek bar, cubic volume, tracks popover
src/trim/mod.rs         trim module exports (`TrimPanel`, range model, waveform, audio & video export)
src/trim/model.rs       TrimRange, TrimMode, output/temp path helpers, extension guard, atomic commit
src/trim/waveform.rs    Streaming GStreamer appsink waveform extractor with bounded PeakReducer
src/trim/export.rs      Table-driven audio export engine (Fast Cut / Accurate Cut), shared range probe & export guards
src/trim/video_export.rs Table-driven video export engine (Accurate Cut for mp4/mkv/mov/avi, video+audio and silent clips)
src/trim/view.rs        TrimPanel: Cairo waveform/video timeline, live frame scrubbing, draggable handles, preview, safe export UI
data/style.css          application-owned dark CSS
scripts/preflight.sh    reports toolchain, GTK, Sway and GStreamer plugin status
docs/DECISIONS.md       decision log per milestone (append, never rewrite history)
docs/PERF.md            performance baselines and measurements
```

Cargo features: `default = ["playback", "trim", "image-edit"]`;
`playback = ["dep:gstreamer"]`; `trim = ["playback", "dep:gstreamer-app"]`;
`image-edit = []`.
Edition 2021, `rust-version = "1.92"`, `gtk4 = "=0.11.5"` with `v4_12`,
`gstreamer = "=0.25.4"` (optional), `gstreamer-app = "=0.25.2"` (optional),
`tracing`, `tracing-subscriber`.

### Library (`src/library.rs`)

- One non-recursive `read_dir` pass; type detection by **extension only**
  (ASCII case-insensitive). Content is never opened during the scan.
- Images: jpg, jpeg, png, webp, bmp. Audio: mp3, flac, wav, ogg, aac.
  Video: mp4, mkv, avi, mov.
- Images, audio and video share one collection in natural filename order
  (numeric runs compare by value, ASCII case-insensitive, deterministic
  tie-break). Never group by type.
- Symlink entries and directories are skipped. The file the user opens is
  canonicalised first, so an opened symlink selects its real target.
- Looping is off by default. `refresh()` is manual. No filesystem watcher.
- Unsupported extension opened directly: no current item, Previous/Next are
  disabled, message "This file type is not in the supported media list.". A
  supported but empty/corrupt file stays in the collection and shows a decode
  error.

### Image viewer & editor (`src/image/`)

- `viewer.rs`: GdkPixbuf decodes on **one** named worker thread
  (`image-decode-worker`) backed by a coalescing `WorkerQueue` (one foreground
  slot + one prefetch slot) so rapid navigation drops superseded requests
  without decoding them. Preview decodes from `Pixbuf::from_file` + EXIF
  orientation and scales down to `2560x1440` with `InterpType::Bilinear`
  (intentional maintainer preference for crisp landscape fit scaling). Full
  resolution is requested at `1.05x` zoom. Cache holds at most 3 preview
  surfaces; `invalidate_cache` drops overwritten files.
- `edit_model.rs` / `edit_render.rs` / `edit_view.rs` (`#[cfg(feature = "image-edit")]`):
  - Non-destructive `EditDocument` operation list (`Rotate90Cw`, `Crop`,
    `Rect`, `Ellipse`, `Arrow`, `Freehand`, `Text`) over the untouched
    full-resolution `ImageSurface`. `Flip H`, `Flip V`, and `Resize` were
    intentionally removed per maintainer preference for a lean UI.
  - Compact single-bar UI (hides the main `HeaderBar` while editing):
    `Pan | Crop | Draw | Rotate | Undo | Redo | Reset | Fullscreen | Save… | Done`.
  - Selecting `Draw` opens a compact right rail with custom Cairo vector icons
    (`Freehand`, `Rect`, `Ellipse`, `Arrow`, `Text`), 2×3 color palette, and
    `Stroke` / `Font` steppers. Tool buttons are ungrouped: Draw starts with no
    tool selected (panning works like `Pan` mode), and clicking an active draw
    tool unselects it back to pan behavior without closing the rail.
  - Saving queries `Pixbuf::formats()` (`is_writable()`) at runtime, defaults
    to `original_edited.ext` (falling back to `.png` for non-writable formats
    such as WebP), writes to a sibling temp file, and atomically renames after
    explicit overwrite confirmation when needed.

### Playback (`src/playback/`)

- `PlaybackSession::open` builds a `playbin` (or `playbin3` with
  `MINIMAL_MEDIA_PLAYBIN=playbin3`), attaches `gtk4paintablesink` to a
  `gtk::Picture`, and starts playing. Audio uses playbin's automatic sink and
  renders an audio-only card with file name and duration.
- GStreamer initialises lazily, once, through `OnceLock` (`initialize_gstreamer`)
  only when audio/video playback or trim runs. Image-only use never calls
  `gst::init`.
- Flags are set explicitly. Audio: audio on, video/text off. Video: audio and
  video on, `deinterlace` and `soft-colorbalance` off (unless
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1`), and `text` on only when a sidecar
  subtitle is auto-loaded or the user picks a subtitle track.
- Subtitles: sidecar auto-discovery (`.srt`, `.ass`, `.ssa`, `.vtt`, `.sub`,
  `.smi`), embedded/external track selection via `Tracks` popover, and
  non-blocking external subtitle loading restored on `MessageView::AsyncDone`.
  Selecting `Off` unsets playbin's `text` flag.
- Seeking uses `FLUSH | ACCURATE`. Seek bar uses `EventControllerLegacy` in
  Capture phase for scrub-pause (pauses while dragging, commits one seek on
  release). Volume uses a cubic curve (`v^3`) persisted across tracks.
- Selection preview (`play_segment`) uses a stop-bounded `FLUSH | ACCURATE`
  seek (without `SEGMENT`) so sinks finish rendering right up to `end` before
  emitting `Eos` and pausing; normal seeks or play/pause clear the stop
  boundary.
- `Drop` sets the pipeline to NULL before the bus watch guard is released.

### Trim (`src/trim/`)

- Shared `TrimRange`, `TrimMode` (`FastCut` / `AccurateCut`), `default_output_path`
  (`original_trimmed.ext`), extension validation, sibling temp file creation,
  and guarded atomic `commit_temporary_export` live in `src/trim/model.rs`.
- `src/trim/waveform.rs`: short-lived `uridecodebin -> audioconvert ->
  audioresample -> appsink` (`sync=false`, 4 kHz mono `S16LE`) pipeline with
  `no-more-pads` guard and bounded `PeakReducer` (600 buckets default). Used
  for audio files only.
- `src/trim/export.rs`: declarative `AUDIO_EXPORT_TABLE` (`mp3`, `flac`, `wav`,
  `ogg`, `aac`) probed against installed GStreamer factories. Pad probe drops
  pre-seek buffers/flush events and out-of-range frames while waiting for the
  post-seek `Segment` event, preserving `BufferFlags::HEADER` buffers, and
  tracking progress accurately from accepted buffers. `TagSetter` preserves
  tags and embedded cover art.
- `src/trim/video_export.rs`: declarative `VIDEO_EXPORT_TABLE` (`mp4`, `mkv`,
  `mov`, `avi`) supporting Accurate Cut for both video+audio and silent video
  clips via `uridecodebin` + per-stream `queue` branches + `muxer` + `filesink`.
  Video Fast Cut is intentionally disabled after the M8.3 GStreamer spike
  proved unreliable; the maintainer confirmed Accurate Cut is sufficient and
  no `ffmpeg-export` fallback is needed.
- `src/trim/view.rs`: collapsible `TrimPanel` with Cairo waveform (audio) or
  lightweight timeline with live throttled frame scrubbing (video), draggable
  Start/End handles, live playhead sync, `Preview Selection`, `Reset`, mode
  toggles, overwrite confirmation `AlertDialog`, progress bar, and `Cancel`.

### App shell (`src/app.rs`)

- `NON_UNIQUE | HANDLES_OPEN`: each launch is its own process/window.
- Header bar: Open, Previous, Next, Zoom In, Zoom Out, Fit, Rotate, Fullscreen,
  Trim (audio & video files), Edit (image files). Hidden while `ImageEditor` is
  open so only one top bar appears.
- Fullscreen (button / double-click; `Esc` exits; no `F`/`F11` app shortcut so
  Sway's `Mod+F` and text inputs never conflict) auto-hides the header bar,
  trim panel, playback controls, and cursor after 2.5 s of pointer inactivity
  (disabled while `ImageEditor` is active).
- Shortcuts run in `PropagationPhase::Capture` (skipped when `gtk::Text`,
  `Entry`, `TextView`, `SearchEntry`, or `SpinButton` has focus, or when a
  popover is open). Active trim exports and unsaved image edits ask
  confirmation before switching media.

## 5. Decisions already made (do not revisit without asking)

- GStreamer only, no FFmpeg binary. Video Fast Cut (GStreamer stream copy) was
  spiked in M8.3, proved unreliable (pipeline stalls in `parsebin` + muxer
  remuxing), and was disabled by maintainer decision; Accurate Cut is
  sufficient for video trim and `ffmpeg-export` is not added.
- Five top-level modules: `app`, `library`, `image`, `playback`, `trim`.
- Compile-time modularity through Cargo features, not a runtime plugin system.
- No `image` or `imageproc` crate; GdkPixbuf and Cairo only. No serde/TOML
  until a real setting exists. `anyhow`/`thiserror` only when error paths need
  them (errors are `String` today).
- Dark theme is application CSS (`data/style.css`), not a portal or the
  deprecated GTK dark-theme setting. Extend the stylesheet for new widgets.
- Extension-only media detection; natural sort as described above.
- Automatic decoder selection stays the default; software decoding is a fallback.
- Full-file decode before downscaling to `2560x1440` preview in `src/image/viewer.rs`
  is an intentional maintainer preference for crisp landscape fit scaling.
- No `F`/`F11` fullscreen keyboard shortcut (Sway `Mod+F` and the Fullscreen
  button handle fullscreen).
- Pixelation in dark-to-bright transitions was also reproduced in mpv on the
  same file, so it comes from the source video. Do not change the colour
  pipeline for it.

## 6. Milestone history

| Milestone | State | Notes |
|---|---|---|
| M1 foundation | done | Window, dark CSS, native Wayland (`xdg_shell`, app id checked in Sway), file arguments, feature gates |
| M2 library | done | Scan, natural sort, navigation, looping, refresh; std only |
| M3 image viewer | done | Worker decode, cache, EXIF, zoom/pan/rotate; about 139 MB observed in `top`, idle CPU 0% |
| M4 playback spike | done | Lazy GStreamer init, `playbin` + `gtk4paintablesink`, VA decode verified, A/B decision |
| M4 v2 | done | Flag experiment (CPU halved), EOS/error/start hardening |
| M5 player UI | done | `PlayerView` split, accurate seek bar with scrub-pause, cubic volume, mute, keyboard shortcuts, audio-only card |
| M6 polish & tracks | done | Fullscreen mode with auto-hiding chrome, landscape fit scaling, audio & subtitle track selection, Capture-phase shortcuts |
| M7 audio trim | done | Shared trim model, streaming Cairo waveform, segment preview, table-driven Fast/Accurate Cut export with tag & cover-art preservation, post-M7 stabilization |
| M8 video trim | done | Table-driven video Accurate Cut (`mp4`, `mkv`, `mov`, `avi`) for A/V & silent clips, lightweight video timeline with live frame scrubbing, sink-synced Preview Selection; GStreamer Fast Cut spiked and disabled by maintainer decision |
| M9 image edit | done | Non-destructive Cairo/GdkPixbuf editor (`image-edit` feature): single top bar, collapsible Draw right rail with Cairo vector icons and unfocused pan-ready toggle state, Rotate/Crop/Freehand/Rect/Ellipse/Arrow/Text, Undo/Redo/Reset, runtime-probed atomic Save |

Still pending from earlier milestones: formal cold-start timing,
`VmRSS`/`VmHWM`/`smaps_rollup` numbers, and the 200-media-switch RSS stability
test in `docs/PERF.md`.

## 7. Backlog and known issues

- Optional (small): opening an unsupported file directly leaves Previous/Next
  disabled. Better: still scan the folder, locate where the file would sort, and
  let Previous/Next go to the nearest supported neighbours. About 20 lines plus
  tests in `library.rs`. Do only if the human asks.
- Optional: playback speed selector (`0.5x`–`2x`) if requested by the human.
- Errors are `String`. Consider typed error enums (`thiserror`) only if error
  handling warrants it; ask first.
- `top` `RES` includes shared pages. For memory comparisons use
  `grep -E '^(Rss|Pss|Pss_Anon)' /proc/$pid/smaps_rollup`.

## 8. Remaining roadmap

### Finish

**M10:** `.desktop` file and MIME associations, README, final measurements
(including `docs/PERF.md` cold-start, `smaps_rollup`, and 200-media-switch RSS
stability test).

## 9. Working method for every task

1. Restate the step in 2-5 lines and name the files you will change.
2. Make the smallest change that completes the step, following the existing
   style (4-space indent, `tracing` for logs, no `unwrap` outside tests,
   explicit error strings).
3. Run the verification chain (section 3) and paste the real results.
4. Give the human a **test checklist** for anything needing the laptop, with
   exact commands (start from a terminal so `tracing` logs are visible).
5. After the human confirms, update the docs:
   - `docs/DECISIONS.md`: append a section (what, why, evidence).
   - `docs/PERF.md`: add measurements only as the human reports them; leave
     unknown values as "pending", never infer them.
   - `README.md`: keep "Current scope" and the test sections accurate.
6. Commit on the milestone branch (or `main` when instructed). Do not start the
   next step before the human confirms the current one.

When you report, separate three things clearly: what you verified here, what
you could not verify, and what the human must test.

## 10. GTK4 and GStreamer cheat sheet for this codebase

- `Picture::set_paintable(None)` needs a typed `None`:
  `None::<&gtk::gdk::Paintable>` (otherwise error E0283).
- In GTK4, `gtk::Entry` delegates focus to its internal `gtk::Text` widget;
  always check `focus.is::<gtk::Text>()` in Capture-phase key handlers.
- Bus watch closures must capture a **weak** pipeline reference
  (`pipeline.downgrade()`), never a strong one.
- Always set a pipeline to `NULL` before dropping it, including on error paths.
- Never poll in the idle loop. Create a timer when work starts and store its
  `SourceId`; remove it on every stop path.
- GTK widgets and Cairo surfaces live on the main thread only; workers pass
  plain data over channels.
- Do not call `gst::init()` anywhere except the lazy `initialize_gstreamer()`.
- Keep `#[cfg(feature = "playback")]`, `#[cfg(feature = "trim")]`, and
  `#[cfg(feature = "image-edit")]` code behind their features and make sure
  `cargo check --no-default-features` still passes.
- Test environment variables: `MINIMAL_MEDIA_PLAYBIN` (`playbin` or
  `playbin3`), `MINIMAL_MEDIA_FORCE_SW_DECODERS=1`,
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1`.
- CPU measurement: use a 60-second average, not a single `top` sample:
  `top -b -d 1 -n 61 -p "$pid" | awk -v p="$pid" '$1==p {if(c++>0){s+=$9;n++}} END{printf "%.1f%%\n", s/n}'`
