//! Paired release-mode timings of the actual viewer worker, without a GTK display.
use super::*;
use crate::image::pixels::FORCE_PORTABLE;
use std::fmt::Write;
use std::time::Instant;

fn timed(request: &DecodeRequest, portable: bool) -> (RawImage, u128) {
    FORCE_PORTABLE.set(portable);
    let start = Instant::now();
    let image = decode_image(request, || false, &mut None).unwrap().unwrap();
    let elapsed = start.elapsed().as_nanos();
    FORCE_PORTABLE.set(false);
    (image, elapsed)
}

fn measure(path: &Path, preview: bool, csv: &mut String, summary: &mut String) {
    let request = DecodeRequest {
        path: path.to_owned(),
        max_size: preview.then_some((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT)),
        generation: 0,
        is_prefetch: false,
    };
    let mode = if preview { "preview" } else { "full" };
    let name = path.file_name().unwrap().to_string_lossy();
    let mut times = [Vec::new(), Vec::new()];
    let mut wins = 0;
    // One warm pair, then alternate the order to balance cache and allocator effects.
    for pair in 0..=12 {
        let first_portable = pair % 2 == 0;
        let (first, a) = timed(&request, first_portable);
        let (second, b) = timed(&request, !first_portable);
        assert_eq!(
            (first.width, first.height, first.stride),
            (second.width, second.height, second.stride)
        );
        assert!(
            first.pixels == second.pixels,
            "different pixels for {name} {mode}"
        );
        if pair == 0 {
            continue;
        }
        let (base, auto) = if first_portable { (a, b) } else { (b, a) };
        wins += usize::from(auto < base);
        times[0].push(base);
        times[1].push(auto);
        writeln!(
            csv,
            "{name},{mode},{},{},{pair},{first_portable},{base},{auto}",
            first.width, first.height
        )
        .unwrap();
    }
    let [base, auto] = times.map(|mut t| {
        t.sort_unstable();
        (t[5] + t[6]) as f64 / 2e6
    });
    writeln!(
        summary,
        "| {name} | {mode} | {base:.2} | {auto:.2} | {:+.2}% | {wins}/12 |",
        100. * (auto / base - 1.)
    )
    .unwrap();
}

#[test]
#[ignore = "run explicitly in release mode on an AVX2 host"]
fn paired_file_decodes() {
    assert!(std::is_x86_feature_detected!("avx2"));
    let dir = Path::new("target/decode-report");
    std::fs::create_dir_all(dir).unwrap();
    let mut csv =
        String::from("file,mode,width,height,pair,portable_first,portable_ns,runtime_ns\n");
    let mut summary = String::from("| Input | Mode | Portable ms | Runtime ms | Time change | Faster pairs |\n|---|---|---:|---:|---:|---:|\n");
    let source = Path::new("data/screenshots/ss1.png");
    measure(source, false, &mut csv, &mut summary);
    let image = Pixbuf::from_file(source).unwrap();
    for (w, h) in [(1920, 1080), (6000, 4000)] {
        let scaled = image.scale_simple(w, h, InterpType::Bilinear).unwrap();
        let jpeg = dir.join(format!("{w}.jpg"));
        let png = dir.join(format!("{w}-alpha.png"));
        scaled.savev(&jpeg, "jpeg", &[("quality", "92")]).unwrap();
        // Insert a varying alpha channel so the PNG exercises premultiplication.
        let rgba = scaled.add_alpha(false, 0, 0, 0).unwrap();
        let mut bytes = rgba.read_pixel_bytes().to_vec();
        for (i, p) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[3] = (i % w as usize * 255 / (w as usize - 1)) as u8;
        }
        Pixbuf::from_mut_slice(bytes, rgba.colorspace(), true, 8, w, h, rgba.rowstride())
            .savev(&png, "png", &[])
            .unwrap();
        for path in [jpeg, png] {
            measure(&path, false, &mut csv, &mut summary);
            if w == 6000 {
                measure(&path, true, &mut csv, &mut summary);
            }
            std::fs::remove_file(path).unwrap();
        }
    }
    #[cfg(feature = "image-edit")]
    crate::image::edit_render::effects::benchmark::run(&mut summary);
    println!("{summary}");
    std::fs::write(dir.join("summary.md"), summary).unwrap();
    std::fs::write(dir.join("samples.csv"), csv).unwrap();
}
