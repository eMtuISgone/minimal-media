//! Standalone driver for the application's pixel buffers. No GTK startup or I/O in timings.
#[path = "../src/image/pixels/buffer.rs"]
mod buffer;

use std::hint::black_box;
use std::time::Instant;

fn run(width: i32, height: i32, train: bool) -> Result<(), String> {
    let mut seed = if train { 311_u32 } else { 947_u32 };
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    let n = (width * height) as usize;
    let rgb: Vec<u8> = (0..3 * n).map(|_| random()).collect();
    let mut rgba = Vec::with_capacity(4 * n);
    for (i, pixel) in rgb.chunks_exact(3).enumerate() {
        rgba.extend_from_slice(pixel);
        rgba.push(match i % 8 {
            0 => 0,
            1..=3 => random(),
            _ => 255,
        });
    }
    for case in ["rgb-open", "rgba-open", "rgb-save", "rgba-copy"] {
        let convert = || match case {
            "rgb-open" => buffer::to_cairo_pixels(&rgb, width, height, width * 3, 3, false),
            "rgba-open" => buffer::to_cairo_pixels(&rgba, width, height, width * 4, 4, true),
            _ => buffer::convert_pixels(&rgba, width, height, width * 4, case == "rgba-copy"),
        };
        // Warm up, then time allocation and conversion, excluding checksum and drop.
        let (mut result, stride) = convert()?;
        for iteration in 0..3 {
            drop(result);
            let start = Instant::now();
            result = black_box(convert()?).0;
            let nanos = start.elapsed().as_nanos();
            println!("{width}x{height},{case},{iteration},{nanos}");
        }
        assert_eq!(result.len(), (stride * height) as usize);
        let hash = result
            .iter()
            .fold(0_u64, |h, &b| h.rotate_left(7).wrapping_add(u64::from(b)));
        println!("hash,{width}x{height},{case},{hash}");
        if case == "rgba-open" {
            // Supply real premultiplied pixels to both output paths.
            rgba = result;
        }
    }
    Ok(())
}

fn main() -> Result<(), String> {
    if !is_x86_feature_detected!("avx2") {
        return Err("Comparison requires an AVX2 runner".into());
    }
    if std::env::args().nth(1).as_deref() == Some("train") {
        run(1279, 719, true)?;
        run(4096, 3072, true)
    } else {
        run(1920, 1080, false)?;
        run(6000, 4000, false)
    }
}
