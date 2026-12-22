# Image performance measurements

## Blur, Pixelate and save or clipboard preparation

[Actions run 51005608759](https://github.com/eMtuISgone/minimal-media/actions/runs/51005608759) compares the previous portable code to runtime dispatch in release mode at commit `66612e0`. The paired measurements use one warmup and 12 timed pairs in alternating order. Negative changes indicate less elapsed time. Compare entries within a row. The elapsed times include algorithm and memory layout changes as well as compiler vectorization.

- **Blur** applies a 112 px diagonal stroke on a 2048×1152 surface. The timer includes destination allocation, Cairo sampling, smoothing and painting. Lower strength uses smaller cells, so more samples need smoothing. This is one full stroke, not live drag frame rate.
- **Pixelate** compares the existing Cairo Good filter to a test-only AVX2-targeted 2×2 averaging loop on the same surface. It measures the downsampling step alone. Production retains Cairo. Agreement on this fixture does not imply equivalence across all scales or transforms.
- **RGB** prepares 6000×4000 pixels for JPEG or BMP over white. **RGBA** prepares straight-alpha pixels for PNG or clipboard transfer. Mixed input alternates runs of 64 opaque pixels and 64 pixels with varying alpha. Results include allocating and filling one output buffer, excluding compression, file writes, UI scheduling and OS clipboard operations. The editor can split this work into strips.

### Linux

| Operation | Before ms | Trial ms | Time change | Faster pairs | Different bytes |
|---|---:|---:|---:|---:|---:|
| Blur 1% | 7.794 | 3.095 | -60.29% | 12/12 | 0 |
| Blur 16% | 9.344 | 8.985 | -3.85% | 12/12 | 0 |
| Blur 50% | 7.514 | 7.400 | -1.52% | 11/12 | 0 |
| Pixelate 2x sample trial | 0.833 | 1.698 | +103.81% | 0/12 | 0 |
| RGB mixed | 69.986 | 38.340 | -45.22% | 12/12 | 0 |
| RGBA mixed | 123.399 | 65.970 | -46.54% | 12/12 | 0 |
| RGB opaque | 69.996 | 38.527 | -44.96% | 12/12 | 0 |
| RGBA opaque | 72.473 | 47.864 | -33.96% | 12/12 | 0 |

### Windows UCRT64

| Operation | Before ms | Trial ms | Time change | Faster pairs | Different bytes |
|---|---:|---:|---:|---:|---:|
| Blur 1% | 9.378 | 4.411 | -52.97% | 12/12 | 0 |
| Blur 16% | 11.502 | 11.037 | -4.04% | 10/12 | 0 |
| Blur 50% | 9.177 | 9.101 | -0.83% | 7/12 | 0 |
| Pixelate 2x sample trial | 0.775 | 1.616 | +108.59% | 0/12 | 0 |
| RGB mixed | 50.994 | 12.797 | -74.90% | 12/12 | 0 |
| RGBA mixed | 77.234 | 35.835 | -53.60% | 12/12 | 0 |
| RGB opaque | 50.887 | 13.085 | -74.29% | 12/12 | 0 |
| RGBA opaque | 48.644 | 28.841 | -40.71% | 12/12 | 0 |

The [first trial](https://github.com/eMtuISgone/minimal-media/actions/runs/51004730500) used per-pixel division for mixed alpha and included an extra verification copy in the effect timings. The tables above use the revised benchmark. The image decode workflow also writes raw editor timings to `editor.csv` in each platform's artifact.

## Runtime AVX2 on JPEG and PNG files

[Actions run 50875978905](https://github.com/eMtuISgone/minimal-media/actions/runs/50875978905) tested commit `3e1e037` with Rust 1.100.1. Both platforms used the release profile with PGO off. Within each executable a test-only thread-local override forced the portable path for comparison with normal AVX2 dispatch. The portable path may already use baseline SIMD.

Each row shows median milliseconds per path after a warmup pair. The order alternated over 12 timed pairs. Negative changes indicate less elapsed time. Faster pairs count runtime wins. All 168 timed pairs across both systems matched byte for byte, including output dimensions and stride.

The source PNG is the repository's 1190×750 RGB screenshot. Before timing, the test resized that image to 1920×1080 and 6000×4000 and wrote JPEG files at quality 92 and PNG files with an alpha gradient. These are encoded files on disk from one scene. Other content, compression settings and cold storage may produce different results.

The timer covers the viewer worker from file access through decode, orientation, optional preview scaling and Cairo pixel preparation. It excludes fixture creation, output comparison, GTK rendering and display. Preview uses the normal 2560×1440 bounds and reduced JPEG decode policy. Full resolution corresponds to zooming or editing when original pixels are needed. File contents may be cached by the OS.

### Linux x86-64 GNU

| Input | Mode | Portable ms | Runtime ms | Time change | Faster pairs |
|---|---|---:|---:|---:|---:|
| ss1.png | full | 13.10 | 12.49 | -4.71% | 8/12 |
| 1920.jpg | full | 11.34 | 9.16 | -19.21% | 12/12 |
| 1920-alpha.png | full | 45.08 | 42.44 | -5.87% | 12/12 |
| 6000.jpg | full | 123.29 | 108.64 | -11.88% | 12/12 |
| 6000.jpg | preview | 120.03 | 117.36 | -2.22% | 12/12 |
| 6000-alpha.png | full | 417.39 | 385.53 | -7.63% | 12/12 |
| 6000-alpha.png | preview | 423.95 | 418.13 | -1.37% | 12/12 |

### Windows x64 MSYS2 UCRT64

| Input | Mode | Portable ms | Runtime ms | Time change | Faster pairs |
|---|---|---:|---:|---:|---:|
| ss1.png | full | 14.58 | 14.09 | -3.36% | 8/12 |
| 1920.jpg | full | 9.59 | 8.22 | -14.31% | 12/12 |
| 1920-alpha.png | full | 48.01 | 45.02 | -6.23% | 10/12 |
| 6000.jpg | full | 100.68 | 78.53 | -22.00% | 12/12 |
| 6000.jpg | preview | 199.19 | 201.20 | +1.01% | 7/12 |
| 6000-alpha.png | full | 485.23 | 450.99 | -7.06% | 12/12 |
| 6000-alpha.png | preview | 534.97 | 529.96 | -0.94% | 8/12 |

### What changed

At full resolution, 24 MP JPEG conversion and decoding took 14.65 ms less on Linux and 22.15 ms less on Windows. The corresponding PNG savings were 31.86 ms and 34.24 ms. The smaller preview buffer leaves less work for AVX2. Windows JPEG preview had a 1.01% higher median with seven runtime wins in twelve pairs, so there is no clear benefit for that case.

See [reproduction instructions](../README.md#image-decode-benchmarks). The workflow uploads raw paired timings as CSV files for 14 days.

## Earlier pixel-only experiment

[Actions run 50874218280](https://github.com/eMtuISgone/minimal-media/actions/runs/50874218280) measured commit `2a3c70c` with Rust 1.100.1 and LLVM 23.1.5. Each cell gives the median in milliseconds of 12 timed calls. Negative percentages mean less time relative to the portable build in that row. Compare builds within a row. The two hosts have different processors and allocators.

- **rgb-open** expands RGB to opaque Cairo pixels. **rgba-open** also premultiplies alpha.
- **rgb-save** composites Cairo pixels over white. **rgba-copy** converts premultiplied pixels back to straight alpha.
- Timings include output allocation. File reading, codecs, GTK rendering and the clipboard service are outside the measurement. The synthetic RGBA input has 50% opaque, 12.5% transparent and 37.5% randomized alpha values.

### Linux x86-64 GNU on AMD EPYC 9V74

| Size | Operation | Baseline | AVX2 | PGO | AVX2 + PGO |
|---|---|---:|---:|---:|---:|
| 1920x1080 | rgb-open | 1.54 | 0.44 (-71.5%) | 1.55 (+0.8%) | 0.42 (-73.0%) |
| 1920x1080 | rgba-open | 3.91 | 0.85 (-78.2%) | 4.14 (+5.7%) | 5.81 (+48.6%) |
| 1920x1080 | rgb-save | 3.72 | 3.72 (-0.0%) | 4.00 (+7.3%) | 3.99 (+7.2%) |
| 1920x1080 | rgba-copy | 5.28 | 5.28 (-0.1%) | 5.34 (+1.1%) | 5.35 (+1.2%) |
| 6000x4000 | rgb-open | 58.36 | 46.25 (-20.8%) | 59.31 (+1.6%) | 44.76 (-23.3%) |
| 6000x4000 | rgba-open | 86.38 | 50.53 (-41.5%) | 93.07 (+7.7%) | 106.15 (+22.9%) |
| 6000x4000 | rgb-save | 67.42 | 67.73 (+0.5%) | 70.36 (+4.4%) | 71.67 (+6.3%) |
| 6000x4000 | rgba-copy | 88.08 | 88.55 (+0.5%) | 90.04 (+2.2%) | 91.24 (+3.6%) |

### Windows x64 MSVC on Intel model 106

| Size | Operation | Baseline | AVX2 | PGO | AVX2 + PGO |
|---|---|---:|---:|---:|---:|
| 1920x1080 | rgb-open | 4.23 | 3.46 (-18.3%) | 4.29 (+1.2%) | 3.28 (-22.6%) |
| 1920x1080 | rgba-open | 6.04 | 3.78 (-37.3%) | 6.01 (-0.5%) | 6.02 (-0.3%) |
| 1920x1080 | rgb-save | 5.35 | 5.35 (-0.0%) | 5.26 (-1.7%) | 5.25 (-1.8%) |
| 1920x1080 | rgba-copy | 9.67 | 9.60 (-0.7%) | 10.17 (+5.2%) | 9.69 (+0.1%) |
| 6000x4000 | rgb-open | 47.30 | 38.31 (-19.0%) | 46.87 (-0.9%) | 37.79 (-20.1%) |
| 6000x4000 | rgba-open | 68.93 | 40.58 (-41.1%) | 67.87 (-1.5%) | 68.22 (-1.0%) |
| 6000x4000 | rgb-save | 61.20 | 61.43 (+0.4%) | 60.35 (-1.4%) | 60.36 (-1.4%) |
| 6000x4000 | rgba-copy | 110.98 | 111.51 (+0.5%) | 118.39 (+6.7%) | 111.72 (+0.7%) |

These results cover MSVC. The portable Windows package uses MSYS2 UCRT64. Confirm the effect with that toolchain before shipping.

### Interpretation

Both AVX2 builds without PGO reduced the 24 MP RGBA conversion time by about 41%. A [prior Linux run](https://github.com/eMtuISgone/minimal-media/actions/runs/50873942192/job/157027777952) found a 39% reduction. The AVX2 assemblies include 256-bit packed multiplies (`vpmullw` and `vpmulhuw`) that disappear with PGO on both systems. This is consistent with a change in vectorization. Saving and copying show no consistent advantage. Small changes warrant repeat measurements on dedicated hardware.

Keep the portable release flags. The next candidate is runtime AVX2 selection for the two input conversions, with a portable fallback and byte-for-byte tests for tails, padding and alpha. Measure complete image opens separately. A profile trained only on pixel conversions cannot establish the benefit of PGO for the whole application.

### Reproducing the earlier experiment

For the original experiment, use commit `e3a8b17` with `llvm-tools-preview` installed and run `python benchmarks/run.py`. Newer builds use runtime dispatch by default. The harness uses the shared conversion functions with optimization level 3, fat LTO, one codegen unit and stripped symbols. The baseline allows default x86-64 SIMD. The AVX2 variant enables LLVM auto-vectorization for the wider instruction set. Each PGO variant uses its own profile trained on different sizes and a separate seed.

A baseline pilot precedes four balanced rounds. Each process runs one warmup and three timed calls per case. The pilot is excluded. Output lengths and fingerprints matched across variants. Runner artifacts retain raw samples and assembly for 14 days.
