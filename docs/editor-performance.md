# Linux image editor comparison

Compared the release build at ebf29fd with the working branch on the same
AC-powered i5-1035G1 laptop. Used GTK 4.24.2, an isolated 1366×768 Sway
output, GSK_RENDERER=cairo and a 5160×2160 lossless WebP (9.35 MiB).
The following file was a 1672×941 PNG. Results depend on the decoder,
display scale, content and power profile.

| Measurement | Before | After |
| --- | ---: | ---: |
| First edit to GTK after-paint | 353.4 ms | 120.1 ms |
| WebP loads through first edit | 2 | 1 |
| Editor background redraw interval | 80.3 ms | 16.2 ms |
| RSS before first edit, 650 ms after preview | 91.1 MiB | 133.7 MiB |
| RSS in untouched editor | 160.0 MiB | 131.1 MiB |
| RSS after leaving editor | 117.5 MiB | 85.2 MiB |
| Viewer redraw interval after leaving | 81.3 ms | 36.5 ms |
| Process high-water mark through return | 201.8 MiB | 170.5 MiB |

Three fresh processes per build, alternating order. A temporary test probe
activated Edit 650 ms after the preview paint command and requested ten
frames in each view. Values are medians, using the median of nine consecutive
after-paint intervals per redraw run. RSS includes shared pages and excludes
external loader processes. These are GTK timings, not physical display FPS.

Two additional launches per build requested Edit 100 ms into the first load.
Median click-to-frame time went from 632 to 451 ms. A separate late edit
after 2.2 seconds needed two loads and took 340 ms. The short handoff trades
a temporary increase in viewer memory for faster immediate editing. Reopening
after closing can also require a new decode.

In one separate run per build with the Freehand tool, a scripted 14-update
drag gave median frame intervals of 84.9 and 15.8 ms. The first committed
stroke took 94 and 99 ms. At that point the working copy existed and RSS
was 160 and 174 MiB respectively, including the retained preview and scaled
background. Peak RSS for this stroke run went from 205 to 181 MiB. SHA-256
digests of the virtual output matched between builds both in the untouched
editor and after the same stroke. This checks those frames at this scale.

Without instrumentation, separate 4K PNG, 591×1280 JPEG and WebP launches
settled around 97, 77 and 91 MiB respectively on both builds. No process CPU
ticks were observed in the two-second windows starting two seconds after
launch. The WebP-only launch peak rose from 123 to 140 MiB. Timing thresholds
are deliberately excluded from correctness tests.
