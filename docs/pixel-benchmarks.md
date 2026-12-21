# Pixel conversion measurements for 1.2 development

[Actions run 50874218280](https://github.com/eMtuISgone/minimal-media/actions/runs/50874218280) measured commit `2a3c70c` with Rust 1.100.1 and LLVM 23.1.5. Each cell gives the median in milliseconds of 12 timed calls. Negative percentages mean less time relative to the portable build in that row. Compare builds within a row. The two hosts have different processors and allocators.

- **rgb-open** expands RGB to opaque Cairo pixels. **rgba-open** also premultiplies alpha.
- **rgb-save** composites Cairo pixels over white. **rgba-copy** converts premultiplied pixels back to straight alpha.
- Timings include output allocation. File reading, codecs, GTK rendering and the clipboard service are outside the measurement. The synthetic RGBA input has 50% opaque, 12.5% transparent and 37.5% randomized alpha values.

## Linux x86-64 GNU on AMD EPYC 9V74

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

## Windows x64 MSVC on Intel model 106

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

## Interpretation

Both AVX2 builds without PGO reduced the 24 MP RGBA conversion time by about 41%. A [prior Linux run](https://github.com/eMtuISgone/minimal-media/actions/runs/50873942192/job/157027777952) found a 39% reduction. The AVX2 assemblies include 256-bit packed multiplies (`vpmullw` and `vpmulhuw`) that disappear with PGO on both systems. This is consistent with a change in vectorization. Saving and copying show no consistent advantage. Small changes warrant repeat measurements on dedicated hardware.

Keep the portable release flags. The next candidate is runtime AVX2 selection for the two input conversions, with a portable fallback and byte-for-byte tests for tails, padding and alpha. Measure complete image opens separately. A profile trained only on pixel conversions cannot establish the benefit of PGO for the whole application.

## Reproduction

Run [the workflow](../.github/workflows/benchmark.yml) or follow the [local instructions](../README.md#pixel-benchmarks). The harness uses the shared conversion functions with optimization level 3, fat LTO, one codegen unit and stripped symbols. The baseline allows default x86-64 SIMD. The AVX2 variant enables LLVM auto-vectorization for the wider instruction set. Each PGO variant uses its own profile trained on different sizes and a separate seed.

A baseline pilot precedes four balanced rounds. Each process runs one warmup and three timed calls per case. The pilot is excluded. Output lengths and fingerprints matched across variants. Runner artifacts retain raw samples and assembly for 14 days.
