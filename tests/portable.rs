//! Test-only executable. The package jobs run it against the relocated runtime.
#![cfg(all(feature = "image-edit", feature = "trim"))]

use minimal_media::image::edit_render::{load_original_surface, save_surface_atomic};
use minimal_media::trim::{
    export_audio_sync, export_video_sync, extract_waveform_sync, ExportRequest, TrimMode, TrimRange,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};

#[test]
#[ignore = "requires generated package fixtures and a private output directory"]
fn packaged_codecs() {
    let dir = PathBuf::from(std::env::var_os("MM_FIXTURES").expect("fixture directory"));
    for ext in ["png", "jpg", "webp"] {
        let input = dir.join(format!("input.{ext}"));
        let mut surface =
            load_original_surface(&input).unwrap_or_else(|error| panic!("{ext} decode: {error}"));
        assert_eq!((surface.width(), surface.height()), (160, 96));
        let output = dir.join(format!("copy-{ext}.png"));
        save_surface_atomic(&mut surface, &output, false).unwrap();
        let copy = load_original_surface(&output).unwrap();
        surface
            .with_data(|original| {
                copy.with_data(|pixels| assert_eq!(original, pixels))
                    .unwrap()
            })
            .unwrap();
        println!("{ext}: decoded and verified PNG pixels");
    }

    let cancel = AtomicBool::new(false);
    let progress = AtomicU64::new(0);
    let mut range = TrimRange::new(2_000_000_000).unwrap();
    range.set_start_ns(250_000_000);
    range.set_end_ns(1_250_000_000);
    for name in ["two.ogg", "av.ogg"] {
        for mode in [TrimMode::FastCut, TrimMode::AccurateCut] {
            let source = dir.join(name);
            let original = std::fs::read(&source).unwrap();
            let destination = dir.join(format!("protected-{mode:?}-{name}"));
            let mut request = ExportRequest {
                source,
                destination,
                range,
                mode,
                allow_overwrite: false,
            };
            let reject = |r: &ExportRequest| {
                let error = export_audio_sync(r, &cancel, &progress).unwrap_err();
                assert!(error.contains("multiple Ogg streams"), "{error}");
            };
            reject(&request);
            assert!(!request.destination.exists());
            request.allow_overwrite = true;
            std::fs::write(&request.destination, b"keep").unwrap();
            reject(&request);
            assert_eq!(std::fs::read(&request.destination).unwrap(), b"keep");
            request.destination = request.source.clone();
            reject(&request);
            assert_eq!(std::fs::read(&request.source).unwrap(), original);
            let renamed = dir.join(format!("{mode:?}-{name}.mp3"));
            std::fs::write(&renamed, &original).unwrap();
            request.source = renamed.clone();
            request.destination = renamed.clone();
            let error = export_audio_sync(&request, &cancel, &progress).unwrap_err();
            assert!(error.contains("Cannot verify .mp3"), "{error}");
            assert_eq!(std::fs::read(renamed).unwrap(), original);
            println!("{mode:?} {name}: preserved source and destination");
        }
    }
    let mut short = range;
    short.set_end_ns(350_000_000);
    let vorbis = ExportRequest {
        source: dir.join("input.ogg"),
        destination: dir.join("short.ogg"),
        range: short,
        mode: TrimMode::FastCut,
        allow_overwrite: false,
    };
    let cut = export_audio_sync(&vorbis, &cancel, &progress).unwrap();
    let samples = extract_waveform_sync(&cut, 32, None, &cancel)
        .unwrap()
        .total_samples;
    // 100 ms at 4 kHz, allowing one 1024-sample Vorbis block at 48 kHz.
    assert!((310..=490).contains(&samples), "Vorbis Fast Cut: {samples}");
    for ext in ["wav", "flac", "mp3", "ogg", "aac"] {
        let request = ExportRequest {
            source: dir.join(format!("input.{ext}")),
            destination: dir.join(format!("cut.{ext}")),
            range,
            mode: TrimMode::AccurateCut,
            allow_overwrite: false,
        };
        let cut = export_audio_sync(&request, &cancel, &progress)
            .unwrap_or_else(|e| panic!("{ext}: {e}"));
        let waveform = extract_waveform_sync(&cut, 32, None, &cancel).unwrap();
        assert!(
            (3000..=5200).contains(&waveform.total_samples),
            "{ext}: {} samples at 4 kHz",
            waveform.total_samples
        );
        println!("{ext}: decoded, trimmed and decoded again");
    }
    // ID3 demux can expose a pad before parsebin has sent its MP3 caps.
    let mut mp3_range = TrimRange::new(1_000_000_000).unwrap();
    mp3_range.set_start_ns(100_000_000);
    mp3_range.set_end_ns(800_000_000);
    let mp3 = ExportRequest {
        source: dir.join("cut.mp3"),
        destination: dir.join("recut.mp3"),
        range: mp3_range,
        mode: TrimMode::FastCut,
        allow_overwrite: false,
    };
    let recut = export_audio_sync(&mp3, &cancel, &progress).unwrap();
    assert!(
        extract_waveform_sync(&recut, 32, None, &cancel)
            .unwrap()
            .total_samples
            > 0
    );
    for name in ["h264.mp4", "vp9.mkv", "hevc.mkv", "av1.mkv"] {
        let source = dir.join(name);
        if !source.is_file() && matches!(name, "hevc.mkv" | "av1.mkv") {
            println!("::warning::No build-side encoder for {name}");
            continue;
        }
        let request = ExportRequest {
            source,
            destination: dir.join(format!("cut-{name}")),
            range,
            mode: TrimMode::AccurateCut,
            allow_overwrite: false,
        };
        let cut = export_video_sync(&request, &cancel, &progress)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(cut.metadata().unwrap().len() > 0);
        println!("{name}: decoded and re-encoded");
    }
}
