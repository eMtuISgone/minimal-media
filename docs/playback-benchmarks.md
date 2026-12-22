# Video playback measurements

## Local run

Build from the repository root, then supply a local video with at least eight
seconds of continuous playback. Keep the window visible at the same size and
avoid seeking, pausing or moving between files. The script closes each viewer
process it launches. It requires Python 3 with the standard library.

```bash
cargo build --release --locked --bin mm
python3 scripts/playback-benchmark.py video.mp4
```

Use the native binary. On Windows run from UCRT64 with Windows Python in PATH.
The portable launchers start separate processes, which would invalidate PID
sampling. No files or measurements are uploaded by the local command.
The report goes to `target/playback-report.json`. The next run replaces it.

## Method

- Default A uses automatic decoder selection. B enables the default playbin's
  software-only flag. Check the actual decoder and memory in each result.
  Both modes can select the same software decoder.
- With `--alternate DIRECTORY`, B uses automatic decoding with a different
  GTK sink plugin directory. Both configurations have separate temporary
  GStreamer registries. Keep the rest of the environment unchanged.
- An initial run per configuration primes the registry and collects GTK
  texture builder messages. The sink logs a copy when it must make a
  non-contiguous system buffer contiguous. Builder counts can include preroll.
  No messages means unknown. Zero reported copies only applies to that branch
  of the sink. The renderer, driver and compositor may perform additional work.
- Timed runs use ABBA twice with frame tracing off. One second after the first
  observed GTK caps, sample the viewer for five seconds at roughly 200 ms
  intervals. The summary takes the median of four runs per configuration.
  `caps_ms` measures time to observe negotiation, including process launch.
  It does not measure first presentation.
- CPU uses the change in user plus kernel time over elapsed wall time.
  100% represents one logical CPU. RAM is mean resident memory on Linux and
  mean working set on Windows, in MiB. Both include shared pages.
- GPU counters are per-process and per-engine when exposed. Linux uses DRM
  fdinfo engine times, counting duplicate file descriptors once per client.
  Windows uses typeperf GPU Engine utilization samples filtered by PID.
  A sum can exceed 100% across engines. Missing counters appear as `null`.
- CI generates an eight-second H.264 SMPTE test clip at 1920×1080 and 60 fps.
  `--eos` waits for playback to finish and checks rendered frames in the
  diagnostic run. Frame counts refer to the sink, not physical screen updates.
  Compare configurations within one machine. Virtual display costs, driver
  support and CPU speeds vary across runners.

## Hardware observations

On CachyOS with Sway and GTK 4.24, a native H.264 clip negotiated
`vah264dec → DMABuf (NV12) → gtk4paintablesink`. Both endpoints reported
the same DRM modifier. With software decoding, `avdec_h264` and GTK both
reported I420 in system memory. Medians of four timed runs per mode on
the same machine were as follows.

| Decoder | CPU (%) | RSS (MiB) | GPU video (%) | GPU render (%) | Caps (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Automatic, vah264dec | 13.60 | 225.36 | 18.25 | 19.28 | 679 |
| Software, avdec_h264 | 47.54 | 273.73 | 0 | 6.60 | 516.5 |

Automatic decoding used 71.4% less process CPU and 48.37 MiB less RSS.
Negotiation took 162.5 ms longer. These figures compare decoder modes
within one build. They cannot establish a speedup over a previous release.

Both diagnostic passes logged `DmabufTextureBuilder` and zero explicit
non-contiguous copies. Negotiated caps and builder counts alone cannot
establish end-to-end zero-copy or frame delivery on the display.

## Windows interoperability

The [initial Windows probe](https://github.com/eMtuISgone/minimal-media/actions/runs/51131160716/job/157901958610)
used Microsoft Hyper-V Video. The UCRT64 GTK sink advertised RGB formats in
system memory and GL textures. It exposed no D3D11 memory input. The installed
`glupload` also lacked D3D11 input. The D3D11 converter and download elements
were registered, while `d3d11h264dec` was unavailable on that adapter.
A download can introduce a system-memory transfer. Forcing that chain would
not establish a shared GPU texture path.

The alternate Windows build enables `gtk_v4_20` on the pinned 0.15.4+fixup
GTK sink. This lets GTK accept I420 directly in system memory. It changes
where color conversion can occur. It does not add D3D11 texture import.
The MSYS2 packaged sink and the upstream experiment are separate builds,
so this comparison measures the complete configurations.

For a physical Windows GPU, check `gst-inspect-1.0 d3d11h264dec` and record
both endpoints and the texture builder on that machine before evaluating
a bridge. A hardware decoder alone does not imply GPU-resident presentation.

## Results on GitHub Actions

[Run 51132850544](https://github.com/eMtuISgone/minimal-media/actions/runs/51132850544)
at `afdb426` used the same release binary for both configurations on each OS.
All four configurations selected `avdec_h264` with I420 system-memory output.
GPU utilization counters were unavailable. Each CPU and RAM entry is a median
of four samples. Rendered and dropped counts come from one separate diagnostic
pass per configuration.

| Runner and configuration | GTK input | CPU (%) | RAM (MiB) | Rendered | Dropped at sink |
| --- | --- | ---: | ---: | ---: | ---: |
| Ubuntu 24.04 Xvfb, automatic | RGBx | 217.22 | 368.87 | 480 | 0 |
| Ubuntu 24.04 Xvfb, software flag | RGBx | 219.47 | 377.63 | 480 | 0 |
| Windows Hyper-V, MSYS2 | RGBx | 177.80 | 170.61 | 480 | 0 |
| Windows Hyper-V, GTK 4.20 features | I420 | 326.43 | 146.76 | 475 | 2 |

The Linux runs used identical playback paths. They provide a software baseline.
On Windows the alternate build saved 23.85 MiB (14.0%) but used 83.6% more CPU.
The four CPU samples ranged from 172.68% to 182.93% for RGBx and from 325.21%
to 329.57% for I420. Keep the packaged Windows sink. The additional CPU cost
on a virtual display warrants a separate test with a physical GPU before any
change to the default.

The diagnostic runs all reported `MemoryTextureBuilder` and zero explicit
non-contiguous buffer copies. The Windows alternate sink accounted for 477
of 480 input frames. Its counters alone cannot locate the remaining three.
The earlier pilot included per-frame tracing during timing and is excluded
from the table.
