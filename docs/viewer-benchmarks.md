# Linux viewer measurements

The [viewer workflow](../.github/workflows/viewer.yml) builds the locked
release viewer and the same GTK sink as the playback harness. It uses a
private 1280×800 Xvfb display with XTest input and a 24-bit TrueColor root.
The script sends key events, so run it only inside its own virtual display.
The workflow writes the samples to `target/viewer-report.json`. The viewer
contains no benchmark hooks.

## What is measured

- **Startup.** GStreamer generates 3840×2160 SMPTE patterns as JPEG and PNG.
  After one warmup per format, launch a fresh viewer in JPEG/PNG/PNG/JPEG
  order three times. From just before process creation, poll the display
  at (450, 280) with a 2 ms sleep until the expected green or magenta bar
  appears. This includes process, GTK, directory scan, decode and display
  costs up to the first visible preview. It does not measure full-resolution
  completion, physical scanout, or a cold filesystem cache.
- **Navigation.** Alternate JPEG and PNG over 200 distinct 1920×1080 files,
  twice in one viewer. Verify the bar color changes after every Right key
  before waiting 80 ms and sampling selected checkpoints. Rapid navigation
  can suppress prefetch. Linux VmRSS includes shared pages. VmHWM is the
  process high-water mark. Two passes can flag growth for investigation,
  but cannot prove the absence of leaks.
- **Idle.** After two seconds of settling, count user and kernel CPU ticks
  over ten seconds, first on the last image and then in a separate viewer
  with a paused 1080p H.264 clip. Verify that the alternating test frames
  advance before pause, remain steady after measurement and resume on Space.
  One logical CPU is 100%. Zero observed ticks is limited by clock resolution.

These are synthetic fixtures. Compression complexity, desktop compositing,
hardware decoding, caches and shared runner load can all change the results.
Compare like-for-like runs and keep timing thresholds out of correctness tests.

## Baseline

[Actions run 51160408486](https://github.com/eMtuISgone/minimal-media/actions/runs/51160408486)
used Ubuntu 24.04 at `3420bb6`. The six timed launches per format gave:

| Format | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| JPEG | 246.325 | 240.90–263.44 |
| PNG | 285.125 | 282.72–286.95 |

| Images displayed | RSS (MiB) | High-water mark (MiB) |
| ---: | ---: | ---: |
| 1 | 200.65 | 202.20 |
| 25 | 226.51 | 234.19 |
| 100 | 226.51 | 234.20 |
| 200 | 226.51 | 234.21 |
| 300 | 227.51 | 235.20 |
| 400 | 227.51 | 235.27 |

The second pass added 1.00 MiB of RSS. Both ten-second idle windows recorded
zero process CPU ticks. The final still image used 227.51 MiB RSS and the
separate paused H.264 process used 344.68 MiB RSS.
