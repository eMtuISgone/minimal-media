# Performance baselines

Measurements must be taken on the target CachyOS/Sway laptop. Results from a
different host are not representative. Record the image used, its dimensions,
GTK/GdkPixbuf versions, screen resolution and whether the measurements were
made from a cold process start.

## Milestone 3 — image viewer baseline

Partial target-machine observations were reported on 2026-12-03 from the
CachyOS/Sway laptop. These are manual observations, not a complete benchmark;
unknown measurements remain pending rather than being inferred.

| Measurement | Result | Test conditions |
|---|---:|---|
| First preview visible | approx. 0.5 s | WebP image, 5160 x 2160; user observed the loading message for about half a second before the image appeared |
| Memory use (top) | approx. 1.8% / 139 MB | Reported against 7707.3 MB total RAM; sample described as stable during the test |
| Idle CPU | 0% observed | Application left without interaction |
| Cold start to visible window | pending | Not separately timed from process launch to window appearance |
| Cold start to first image | pending | The approx. 0.5 s observation is image-loading time, not a separately measured cold-start interval |
| Idle RSS (`VmRSS`) | pending | Capture from `/proc/<pid>/status` after 30 seconds idle |
| Peak RSS (`VmHWM`) | pending | Capture from `/proc/<pid>/status` after navigating through at least 20 mixed-media items |
| RSS after 20 mixed-media next/previous changes | pending | Record both peak and settled RSS |

Reported test image: WebP, 5160 x 2160 pixels. The exact installed GTK/GdkPixbuf
versions, display resolution, release/debug build type, and whether the process
was cold-started were not included in the observation, so they should be added
when the formal measurements below are collected.

Suggested commands:

```bash
cargo build --release
./target/release/mm "$HOME/Pictures/test-image.jpg"
```

In a second terminal, find the running process and inspect its resident memory:

```bash
pgrep -a -x mm
pid=$(pgrep -n -x mm)
grep -E 'VmRSS|VmHWM' "/proc/$pid/status"
```

Repeat the RSS check after navigating through at least 20 mixed-media items,
then leave the application idle for 30 seconds and check again. Record both
peak (`VmHWM`) and current (`VmRSS`) values. `top` can be used to observe CPU
while idle and while decoding a large image.

## Milestone 4 — playback spike (target-machine results pending)

Use the same local 1080p H.264 file, same display mode and same release build
for both decoder modes. The automatic run lets GStreamer choose the decoder;
the software run sets the `force-sw-decoders` flag on `playbin`.

| Measurement | Automatic / hardware-capable | Forced software | Notes |
|---|---:|---:|---|
| Actual video decoder factory | pending | pending | Copy the `GStreamer instantiated decoder` log line |
| CPU while playing | pending | pending | Observe with `top -p <pid>` for at least 60 seconds |
| Current RSS (`VmRSS`) | pending | pending | Read `/proc/<pid>/status` while playing |
| Peak RSS (`VmHWM`) | pending | pending | Read `/proc/<pid>/status` after the sample has played |
| Playback smoothness | pending | pending | Note dropped/stuttering frames if visible |
| Audio/video sync | pending | pending | Use the same sample in both modes |
| Stop / media-switch teardown | pending | pending | Confirm video/audio stops and resources are released |

Record the video codec, resolution, frame rate, file path/name, GStreamer
version, GTK version, VA driver (`vainfo` output if available), and laptop power
state. Do not assume that a registered VA decoder is the one actually used;
the instantiated decoder log is the evidence.

`playbin3` is an optional compatibility check and is not used for the forced
software comparison because it does not implement `force-sw-decoders`.

## Milestone 4 — mpv reference and v2 A/B (2026-12-04)

mpv on the same 1080p60 H.264 file (user-reported `top` sample, not a
controlled average):

| Measurement | mpv | M4 player (automatic decode) |
|---|---:|---:|
| CPU while playing | approx. 50-70% (62.3% in the sample) | approx. 30% |
| RES | 506.8 MB (SHR 235.7 MB, VIRT 1606.8 MB) | approx. 230 MB |

The dark-to-bright pixelation also appears in mpv, though slightly weaker, so
it most likely comes from the source file (a yt-dlp download, possibly not the
highest-bitrate format) and not from the player pipeline. The earlier note
that no pipeline change is made for it stands.

M4 v2 flag A/B on the target laptop (fill in; 60-second CPU average and
`smaps_rollup` as described in the README):

| Measurement | v2 default (flags removed) | `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` |
|---|---:|---:|
| CPU, 60 s average | pending | pending |
| `Rss` / `Pss` / `Pss_Anon` | pending | pending |
| Decoder factory | pending | pending |
| Visual check | pending | pending |

## Later milestones

The RSS stability test after 200 media switches is scheduled for Milestone 6.
Compare against `mpv` for video and the author's `ivs` image viewer. Only set
budgets after the baselines exist. `GSK_RENDERER` comparisons are a separate,
measured experiment.
