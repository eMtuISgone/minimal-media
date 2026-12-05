# AGENTS.md: Minimal Media

Instructions for the coding agent working in this repository. Read this whole
file before touching code, and re-read the sections "Hard rules" and "Working
method" at the start of every task. These instructions override your defaults.

## 1. What this project is

Minimal Media is a lightweight, personal Linux media viewer written in Rust:

- GUI: GTK4 through the `gtk4` crate (gtk-rs).
- Media: GStreamer through the `gstreamer` crate. GStreamer is the **only**
  media engine. No FFmpeg executable is ever spawned. The `gst-libav` system
  plugin supplies extra codecs in-process.
- Images: GdkPixbuf and Cairo, reached through the `gtk4` crate re-exports.
- Binary name: `mm`. Library crate: `minimal_media`. App id:
  `app.minimalmedia.viewer`.

It is for one person on one machine, so do not generalise:

- OS: CachyOS (Arch-based). Compositor: Sway. Display: native Wayland
  (`xdg_shell`, not Xwayland).
- Laptop: Acer Aspire 3 A315-57G. Treat CPU and RAM as scarce.
- Verified there: GTK 4.24.2, GStreamer 1.28.9, Sway 1.12, Rust 1.92 or newer.
  Hardware H.264 decoding works through `vah264dec`; AAC uses `avdec_aac`.

Goals, in priority order: low RAM/CPU, fast startup (especially for images),
a simple mouse-oriented UI, sequential navigation through mixed media in one
folder, audio/video playback, and minimal editing (audio/video trim, image
annotation).

Non-goals: do not recreate VLC, mpv, GIMP or Audacity. No fullscreen
button or shortcut (Sway handles that). No settings UI and no config file
yet. No animations. No libadwaita, Electron or web UI.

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
   Versions of `gtk4` and `gstreamer` are pinned with `=`; do not change them.
5. **Minimal diffs.** Edit only what the task needs. Do not reformat,
   rename, reorganise or "improve" unrelated code. Never delete or weaken a
   test to make something pass.
6. **No hidden background work.** Timers, threads and watchers must exist only
   while they are needed, and be removed when they are not. Idle CPU must stay
   at 0%.
7. **Never overwrite user media.** Any future export writes to a temporary file
   in the destination directory and renames it only after success. Overwriting
   an original needs explicit confirmation in the UI.
8. **No shell strings.** If an external program is ever invoked, pass
   arguments as separate `Command` arguments. (Currently none is invoked.)
9. **Stop and ask** when the task conflicts with this file, a decision in
   section 5 would have to change, or you would need more than about 200
   changed lines to finish one step.
10. **Do not commit to `main` directly.** Work on a branch named after the
    milestone (for example `m5-player-ui`), commit once per step with a short
    imperative message, and never force-push. The human merges after testing.

## 3. Verification chain and definition of done

Run all of these before you say a step is done. They must all succeed:

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --no-default-features     # image-only build: GStreamer must not be needed
```

Notes:

- The code is formatted with the maintainer's `cargo fmt`. A newer rustfmt can
  disagree on some files; do not reformat untouched code. In CI, the format
  check is informational only.
- Current test count: 29. A step that adds logic adds tests. Tests that need
  GStreamer must return early when it or the element is missing.
- The CI workflow in `.github/workflows/ci.yml` repeats this chain on push and
  pull request. It has not been run yet; fix it if the first run fails for
  environment reasons.

A step is **done** only when: the chain passes, behaviour that needs a display
has a clear test checklist for the human, the relevant docs are updated
(section 9), and the human has confirmed the checklist on the laptop.

## 4. Code map (state after M4 v2)

```
src/main.rs        tracing setup, calls minimal_media::app::run()
src/lib.rs         module declarations (playback/trim behind features)
src/app.rs         GTK application, window, header bar, key bindings, AppController
src/library.rs     MediaKind, MediaItem, MediaLibrary: scan, natural sort, navigation
src/image.rs       ImageViewer widget: decode worker, cache, zoom/pan/rotate
src/playback.rs    PlaybackSession: GStreamer playbin pipeline, flags, bus handling
src/trim.rs        empty placeholder for Phase 2
data/style.css     application-owned dark CSS
scripts/preflight.sh   reports toolchain, GTK, Sway and GStreamer plugin status
docs/DECISIONS.md  decision log per milestone (append, never rewrite history)
docs/PERF.md       performance baselines and measurements
```

Cargo features: `default = ["playback", "trim", "image-edit"]`;
`playback = ["dep:gstreamer"]`; `trim = ["playback"]`; `image-edit = []`.
Edition 2021, `rust-version = "1.92"`, `gtk4 = "=0.11.5"` with `v4_12`,
`gstreamer = "=0.25.4"` (optional), `tracing`, `tracing-subscriber`.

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
  disabled, message "This file type is not in the supported media list". This
  is by design (see section 7 for the optional improvement). A supported but
  empty/corrupt file stays in the collection and shows a decode error.

### Image viewer (`src/image.rs`)

- GdkPixbuf decodes on **one** named worker thread. It returns plain pixel
  bytes over an `mpsc` channel; Cairo surfaces and cache changes stay on the GTK
  main thread. The result-polling timer exists only while a decode is active or
  queued.
- First decode is a 1600x1200 preview (never enlarged). A full-resolution decode
  is requested once the user zooms past about 1:1, only if the original is
  larger. Embedded EXIF orientation is applied by GdkPixbuf.
- Cache holds at most 3 surfaces. One low-priority prefetch of the next item,
  only if it is an image. No directory-wide prefetch.
- Zoom: fit never upscales small images; minimum is one tenth of the fit scale
  (0.01 absolute floor, capped at the fit scale); maximum 16.0.
- Drag pans, wheel zooms around the pointer, `0`/Fit refits, Rotate turns 90
  degrees clockwise.

### Playback (`src/playback.rs`)

- `PlaybackSession::open(path, kind, picture, status, on_stopped)` builds a
  `playbin` (or `playbin3` with `MINIMAL_MEDIA_PLAYBIN=playbin3`), attaches
  `gtk4paintablesink` to a `gtk::Picture`, and starts playing. Audio uses
  playbin's automatic sink.
- GStreamer initialises lazily, once, through a `OnceLock`, only when the first
  audio or video file is opened. Image-only use never calls `gst::init`.
- Flags are set explicitly. Audio: audio on, video off. Video: audio and video
  on, **`deinterlace` and `soft-colorbalance` off** (measured: CPU about halved,
  roughly 30% to 12-15% on the 1080p60 test file, memory unchanged).
  `text` is off for now. `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` restores
  playbin's inherited flags for A/B comparison. The applied flags are logged.
- `MINIMAL_MEDIA_FORCE_SW_DECODERS=1` (with `playbin`) forces software decoding.
  Automatic selection is the default and picks `vah264dec` on this laptop.
- Bus handling (local watch with a weak pipeline reference): EOS sets PAUSED,
  marks the session finished and calls `on_stopped`; the next play request seeks
  to 0 and plays. A bus error sets NULL, shows the message and calls `on_stopped`.
  A failed start sets NULL before returning the error.
- `is_playing()` asks the pipeline (using the pending state during transitions).
  There is no separate "paused" flag.
- `Drop` sets the pipeline to NULL before the bus watch guard is released.
- Currently there are only Play/Pause, Stop and a status label.

### App shell (`src/app.rs`)

- `NON_UNIQUE | HANDLES_OPEN`: each launch is its own process/window; file
  arguments and the GTK file chooser (local paths only) both go through
  `AppController`. `AppController` owns the library, window, `ImageViewer` and
  the playback session.
- Header bar: Open, Previous, Next, Fit, minus, plus, Rotate, Edit (disabled).
- Bottom playback bar (Play/Pause, Stop, status) only for audio/video.
- Keys: Ctrl+O open, Left/Right previous/next, Space play/pause, `+`/`=`/`-`
  zoom, `0` fit. Key handling is skipped while a text entry has focus.
- Known weakness to fix first in M5: seven `#[cfg(feature = "playback")]` fields
  are spread over `AppController`.

## 5. Decisions already made (do not revisit without asking)

- GStreamer only, no FFmpeg binary. If "Fast Cut" (stream copy) later proves
  unreliable in GStreamer, the fallback is an optional Cargo feature
  `ffmpeg-export`, off by default, and only with the human's approval.
- Five top-level modules: `app`, `library`, `image`, `playback`, `trim`. New
  UI for playback goes **inside** `playback`, not in a sixth module.
- Compile-time modularity through Cargo features, not a runtime plugin system.
- No `image` or `imageproc` crate; GdkPixbuf and Cairo only. No serde/TOML
  until a real setting exists. `anyhow`/`thiserror` only when error paths need
  them (errors are `String` today).
- Dark theme is application CSS (`data/style.css`), not a portal or the
  deprecated GTK dark-theme setting. Extend the stylesheet for new widgets.
- Extension-only media detection; natural sort as described above.
- Automatic decoder selection stays the default; software decoding is a fallback.
- No fullscreen/settings buttons. No new keyboard shortcuts beyond those in the
  spec unless the human asks. UI is mouse-oriented.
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
| M4 v2 | done | Flag experiment (CPU halved), EOS/error/start hardening, 29 tests |

Still pending from earlier milestones: formal cold-start timing and
`VmRSS`/`VmHWM`/`smaps_rollup` numbers in `docs/PERF.md`.

## 7. Backlog and known issues

- Optional (small): opening an unsupported file directly leaves Previous/Next
  disabled. Better: still scan the folder, locate where the file would sort, and
  let Previous/Next go to the nearest supported neighbours. About 20 lines plus
  tests in `library.rs`. Do only if the human asks.
- Errors are `String`. Consider a `PlaybackError` enum (`thiserror`) when M5 adds
  more error paths; ask first.
- `top` `RES` includes shared pages. For memory comparisons use
  `grep -E '^(Rss|Pss|Pss_Anon)' /proc/$pid/smaps_rollup`.

## 8. Remaining roadmap

### Phase 1: viewer and player (finish this before Phase 2)

**M5: player UI.** Work in this order, one step per commit, human test after
each step. Keep the lazy init, teardown and no-idle-work guarantees.

- **5.0 Refactor, no behaviour change.** Turn `src/playback.rs` into the
  directory `src/playback/` with `mod.rs`, `session.rs` (the current code,
  moved unchanged) and `view.rs`. Create `PlayerView` in `view.rs`: it owns the
  `gtk::Picture`, the control bar, the status label and the
  `RefCell<Option<PlaybackSession>>`. `AppController` then holds **one**
  `#[cfg(feature = "playback")] player: PlayerView` field and the `playback_*`
  fields disappear. Done when the chain passes and the human sees identical
  behaviour.
- **5.1 Seek bar and time.** Add a horizontal `gtk::Scale` plus
  "position / duration" labels (m:ss). Session gets `position()`, `duration()`
  and `seek(ClockTime)`. A `glib::timeout_add_local` (about 250 ms) updates
  the bar **only while playing**; keep its `SourceId` and remove it on pause,
  stop, EOS, error, media change and drop. Use `Scale::connect_change_value`
  (user changes only) to seek, so programmatic updates never trigger a seek.
  Disable the bar when the duration is unknown. First version may use
  `FLUSH | KEY_UNIT`.
- **5.2 Volume.** A small `gtk::Scale` (0.0 to 1.0) mapped with a cubic curve
  (`linear = v * v * v`) to playbin's `volume` property. Keep the value for the
  whole process and apply it to every new session.
- **5.3 Speed.** A `gtk::DropDown` with 0.5x, 0.75x, 1x, 1.25x, 1.5x, 2x. Change
  the rate with a flushing seek to the current position carrying the new rate
  (check the exact `seek` signature in the crate source). Reset to 1x on every
  new media. Report whether audio pitch stays natural.
- **5.4 Audio track selection.** After the pipeline prerolls (`AsyncDone` on
  the bus), read `n-audio`; show a `DropDown` only when it is greater than 1.
  Select with `current-audio`. Label with the language tag if available,
  otherwise "Track N".
- **5.5 Subtitles.** Default off. External file with the same stem
  (`.srt`, `.ass`, `.ssa`, `.vtt`) next to the video: set playbin `suburi`
  (a `file://` URI) and the `text` flag. Embedded streams: `n-text` and
  `current-text`. A `DropDown` with Off plus the tracks. First verify whether
  the `text` flag can be changed on a running pipeline, and measure CPU with
  subtitles on and off for `docs/PERF.md`. If it is costly, enable text only
  when the user picks a track.
- **5.6 Audio-only view.** Show the file name and duration instead of an empty
  area. No waveform yet.
- **5.7 Hardening check.** Confirm that the timer is gone and the pipeline is
  NULL after switching media, stopping, EOS and errors (log lines are enough).

  Acceptance for M5: all steps above work on the laptop; media switch,
  EOS and error behave coherently; idle CPU stays at 0% when paused or
  stopped; `--no-default-features` still builds; docs updated.

**M6: polish and measure.** Unified look across image/audio/video views;
the 200-media-switch RSS stability test (record `VmRSS`, `VmHWM` and
`smaps_rollup` before and after); cold-start timing; evaluate a release profile
(`lto`, `codegen-units = 1`, `strip`) and a local-only
`-C target-cpu=native` (not committed, not used in CI) by **measuring**
before keeping anything; compare `GSK_RENDERER` options as an experiment.
Record everything in `docs/PERF.md`; set budgets only after the numbers exist.

### Phase 2: trim (needs Phase 1 in daily use)

**M7: trim model and audio export.** Shared trim model in `src/trim.rs`:
timeline, start/end markers, selected-region preview (segment seek). Audio
waveform from a separate decode pipeline (convert, mono, low sample rate,
`appsink` with `sync=false`) reduced to min/max peaks; never keep decoded audio
in memory; compute only when the trim editor opens. Export engine is
**table-driven** (container/codec combinations with their pipeline
descriptions); unsupported combinations disable the option with a clear
message. Accurate Cut = decode, encode, mux. Fast Cut = parse, mux with no
decoding (for lossy audio this cuts at frame boundaries). Defaults keep the
source format. Progress by polling pipeline position, cancel stops the pipeline
and deletes the temp file. Output to a temp file, rename after EOS succeeds.
Default name `original_trimmed.ext`. Test that tags and cover art survive.

**M8: video trim.** Accurate Cut first. Then a spike of Fast Cut across the
supported container/codec table (keyframe-snapped; show the actual start and
end). Decide about the optional ffmpeg fallback together with the human.

### Phase 3: image editing

**M9: annotation editor** (`image-edit` feature). Cairo and GdkPixbuf only:
resize, crop, rotate, flip, text, arrows, rectangles, freehand, save. Keep an
operation list over the untouched original with live preview. Default name
`original_edited.ext`; overwriting needs explicit confirmation. Check which
formats GdkPixbuf can save on this system and report limits (for example WebP).

### Finish

**M10:** `.desktop` file and MIME associations, README, final measurements.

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
6. Commit on the milestone branch. Do not start the next step before the human
   confirms the current one.

When you report, separate three things clearly: what you verified here, what
you could not verify, and what the human must test.

## 10. GTK4 and GStreamer cheat sheet for this codebase

- `Picture::set_paintable(None)` needs a typed `None`:
  `None::<&gtk::gdk::Paintable>` (otherwise error E0283).
- Bus watch closures must capture a **weak** pipeline reference
  (`pipeline.downgrade()`), never a strong one.
- Always set a pipeline to `NULL` before dropping it, including on error paths.
- Never poll in the idle loop. Create a timer when playback starts and store its
  `SourceId`; remove it on every stop path.
- GTK widgets and Cairo surfaces live on the main thread only; workers pass
  plain data over channels.
- Do not call `gst::init()` anywhere except the lazy `initialize_gstreamer()`.
- Keep `#[cfg(feature = "playback")]` code behind the feature and make sure
  `cargo check --no-default-features` still passes.
- Test environment variables: `MINIMAL_MEDIA_PLAYBIN` (`playbin` or
  `playbin3`), `MINIMAL_MEDIA_FORCE_SW_DECODERS=1`,
  `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1`.
- CPU measurement: use a 60-second average, not a single `top` sample:
  `top -b -d 1 -n 61 -p "$pid" | awk -v p="$pid" '$1==p {if(c++>0){s+=$9;n++}} END{printf "%.1f%%\n", s/n}'`
