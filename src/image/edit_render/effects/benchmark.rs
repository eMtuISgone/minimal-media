//! Release-mode comparisons on the same host, without window or codec latency.
use super::*;
use crate::image::edit_model::CanvasPoint;
use crate::image::pixels::{convert_pixels, FORCE_PORTABLE};
use std::fmt::Write;
use std::ops::Deref;
use std::time::Instant;

fn timed<T>(f: &impl Fn() -> T, portable: bool) -> (T, u128) {
    FORCE_PORTABLE.set(portable);
    let start = Instant::now();
    let result = f();
    let elapsed = start.elapsed().as_nanos();
    FORCE_PORTABLE.set(false);
    (result, elapsed)
}

fn compare<T: Deref<Target = [u8]>>(
    name: &str,
    summary: &mut String,
    csv: &mut String,
    f: impl Fn() -> T,
) {
    let mut times = [Vec::new(), Vec::new()];
    let mut wins = 0;
    let mut differences = 0;
    for pair in 0..=12 {
        let portable_first = pair % 2 == 0;
        let (first, a) = timed(&f, portable_first);
        let (second, b) = timed(&f, !portable_first);
        if name == "Pixelate 2x sample trial" {
            differences = first
                .iter()
                .zip(second.iter())
                .filter(|(a, b)| a != b)
                .count();
        } else {
            assert!(*first == *second, "{name} changed pixels");
        }
        if pair == 0 {
            continue;
        }
        let (base, auto) = if portable_first { (a, b) } else { (b, a) };
        times[0].push(base);
        times[1].push(auto);
        wins += usize::from(auto < base);
        writeln!(csv, "{name},{pair},{portable_first},{base},{auto}").unwrap();
    }
    let [base, auto] = times.map(|mut t| {
        t.sort_unstable();
        (t[5] + t[6]) as f64 / 2e6
    });
    let delta = 100. * (auto / base - 1.);
    writeln!(
        summary,
        "| {name} | {base:.3} | {auto:.3} | {delta:+.2}% | {wins}/12 | {differences} |"
    )
    .unwrap();
}

// Compare an exact 2x box reduction with the Cairo Good filter. Test only.
// SAFETY: the caller checks AVX2 and supplies tightly packed, even-sized data.
#[target_feature(enable = "avx2")]
fn reduce(data: &[u8], width: usize, output: &mut [u8]) {
    let stride = width * 4;
    for (rows, dst) in data
        .chunks_exact(stride * 2)
        .zip(output.chunks_mut(stride / 2))
    {
        let (a, b) = rows.split_at(stride);
        for ((p, q), out) in a
            .as_chunks::<8>()
            .0
            .iter()
            .zip(b.as_chunks::<8>().0)
            .zip(dst.as_chunks_mut::<4>().0)
        {
            for c in 0..4 {
                let sum =
                    u16::from(p[c]) + u16::from(p[c + 4]) + u16::from(q[c]) + u16::from(q[c + 4]);
                out[c] = (sum / 4) as u8;
            }
        }
    }
}

fn bytes(surface: ImageSurface) -> impl Deref<Target = [u8]> {
    surface.take_data().unwrap()
}

fn sample(source: &ImageSurface) -> impl Deref<Target = [u8]> {
    let w = source.width() / 2;
    let h = source.height() / 2;
    let mut dst = ImageSurface::create(Format::ARgb32, w, h).unwrap();
    if FORCE_PORTABLE.get() {
        let cr = Context::new(&dst).unwrap();
        let pattern = SurfacePattern::create(source);
        let mut grid = Matrix::identity();
        grid.scale(2., 2.);
        pattern.set_matrix(grid);
        pattern.set_extend(Extend::Pad);
        pattern.set_filter(Filter::Good);
        cr.set_source(&pattern).unwrap();
        cr.paint().unwrap();
    } else {
        let mut output = dst.data().unwrap();
        let width = source.width() as usize;
        assert!(std::is_x86_feature_detected!("avx2"));
        // SAFETY: AVX2 is available and the fixture is an even-sized ARGB32 image.
        source
            .with_data(|input| unsafe { reduce(input, width, &mut output) })
            .unwrap();
    }
    bytes(dst)
}

fn input(w: i32, h: i32, opaque: bool) -> Vec<u8> {
    let mut seed = 423u32;
    let mut data = vec![0; (w * h * 4) as usize];
    for (i, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let [b, g, r, a] = seed.to_le_bytes();
        let alpha = if opaque || i % 128 < 64 { 255 } else { a };
        *pixel = [b.min(alpha), g.min(alpha), r.min(alpha), alpha];
    }
    data
}

pub(in crate::image) fn run(summary: &mut String) {
    let mut csv = String::from("operation,pair,portable_first,portable_ns,runtime_ns\n");
    summary.push_str("\n| Operation | Before ms | Trial ms | Time change | Faster pairs | Different bytes |\n|---|---:|---:|---:|---:|---:|\n");
    let (w, h) = (2048, 1152);
    let src =
        ImageSurface::create_for_data(input(w, h, false), Format::ARgb32, w, h, w * 4).unwrap();
    for strength in [1, 16, 50] {
        let stroke = EffectStroke {
            points: vec![CanvasPoint::new(80., 80.), CanvasPoint::new(1968., 1072.)],
            width: 112.,
            effect: Effect::Blur,
            strength,
        };
        compare(&format!("Blur {strength}%"), summary, &mut csv, || {
            let dst = ImageSurface::create(Format::ARgb32, w, h).unwrap();
            apply(
                &Context::new(&dst).unwrap(),
                &src,
                Matrix::identity(),
                &stroke,
            )
            .unwrap();
            bytes(dst)
        });
    }
    compare("Pixelate 2x sample trial", summary, &mut csv, || {
        sample(&src)
    });
    for opaque in [false, true] {
        let (w, h) = (6000, 4000);
        let data = input(w, h, opaque);
        let mode = if opaque { "opaque" } else { "mixed" };
        for alpha in [false, true] {
            let label = if alpha { "RGBA" } else { "RGB" };
            compare(&format!("{label} {mode}"), summary, &mut csv, || {
                convert_pixels(&data, w, h, w * 4, alpha).unwrap().0
            });
        }
    }
    std::fs::write("target/decode-report/editor.csv", csv).unwrap();
}
