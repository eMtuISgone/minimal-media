//! Sample only the brush bounds on a grid aligned to image pixels. History
//! retains the path and settings, never a copy of the sampled region.
use super::stroke_path;
use crate::image::edit_model::{Effect, EffectStroke};
use gtk::cairo::{
    Context, Extend, Filter, Format, ImageSurface, Matrix, Operator, Surface, SurfacePattern,
};

fn cell_size(stroke: &EffectStroke) -> f64 {
    let max = match stroke.effect {
        Effect::Blur => 32.,
        Effect::Pixelate => 96.,
    };
    (2. + (max - 2.) * f64::from(stroke.strength.clamp(1, 100) - 1) / 99.).round()
}

// Separable [1, 2, 1] blur on premultiplied channels, in place.
fn smooth_line(data: &mut [u8], count: usize, step: usize) {
    for channel in 0..4 {
        let mut previous = data[channel];
        for i in 0..count {
            let offset = i * step + channel;
            let current = data[offset];
            let next = if i + 1 < count {
                data[offset + step]
            } else {
                current
            };
            data[offset] =
                ((u16::from(previous) + 2 * u16::from(current) + u16::from(next) + 2) / 4) as u8;
            previous = current;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn smooth_rows(data: &mut [u8], stride: usize) {
    // Keep the original rounding after each pass. Replicate the edge pixels
    // in scratch space so the inner loops have no edge or channel branches.
    let mut padded = vec![0; stride + 8];
    for row in data.chunks_exact_mut(stride) {
        padded[..4].copy_from_slice(&row[..4]);
        padded[4..stride + 4].copy_from_slice(row);
        padded[stride + 4..].copy_from_slice(&row[stride - 4..]);
        for (i, dst) in row.iter_mut().enumerate() {
            *dst = weighted(padded[i], padded[i + 4], padded[i + 8]);
        }
    }
    // Traverse the vertical pass in row order, retaining one previous row.
    let previous = &mut padded[..stride];
    previous.copy_from_slice(&data[..stride]);
    let mut rows = data.chunks_exact_mut(stride).peekable();
    while let Some(row) = rows.next() {
        if let Some(next) = rows.peek() {
            for ((prev, dst), &below) in previous.iter_mut().zip(row).zip(next.iter()) {
                let current = *dst;
                *dst = weighted(*prev, current, below);
                *prev = current;
            }
        } else {
            for (&prev, dst) in previous.iter().zip(row) {
                *dst = weighted(prev, *dst, *dst);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn weighted(a: u8, b: u8, c: u8) -> u8 {
    ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) / 4) as u8
}

fn smooth(image: &mut ImageSurface) -> Result<(), String> {
    let (w, h, stride) = (
        image.width() as usize,
        image.height() as usize,
        image.stride() as usize,
    );
    let mut data = image.data().map_err(|e| e.to_string())?;
    #[cfg(target_arch = "x86_64")]
    if w >= 8 && h > 0 && stride == w * 4 && crate::image::pixels::use_avx2() {
        // SAFETY: runtime detection checks AVX2 including OS register support.
        unsafe { smooth_rows(&mut data, stride) };
        return Ok(());
    }
    for row in data.chunks_exact_mut(stride) {
        smooth_line(row, w, 4);
    }
    for x in 0..w {
        smooth_line(&mut data[x * 4..], h, stride);
    }
    Ok(())
}

pub(in crate::image) fn apply(
    cr: &Context,
    source: &Surface,
    matrix: Matrix,
    stroke: &EffectStroke,
) -> Result<(), String> {
    stroke_path(cr, &stroke.points, stroke.width);
    let (x0, y0, x1, y1) = cr.stroke_extents().map_err(|e| e.to_string())?;
    let (left, top, right, bottom) = cr.clip_extents().map_err(|e| e.to_string())?;
    let (x0, y0, x1, y1) = (x0.max(left), y0.max(top), x1.min(right), y1.min(bottom));
    if x1 <= x0 || y1 <= y0 {
        cr.new_path();
        return Ok(());
    }
    let step = cell_size(stroke);
    let x = ((x0 / step).floor() - 2.) * step;
    let y = ((y0 / step).floor() - 2.) * step;
    let w = ((x1 - x) / step).ceil() as i32 + 2;
    let h = ((y1 - y) / step).ceil() as i32 + 2;
    let pattern = sample_pattern(source, matrix, stroke, (x, y), (w, h))?;
    paint(cr, &pattern)
}

fn sample_pattern(
    source: &Surface,
    matrix: Matrix,
    stroke: &EffectStroke,
    (x, y): (f64, f64),
    (w, h): (i32, i32),
) -> Result<SurfacePattern, String> {
    let step = cell_size(stroke);
    let mut sample = ImageSurface::create(Format::ARgb32, w, h).map_err(|e| e.to_string())?;
    {
        let target = Context::new(&sample).map_err(|e| e.to_string())?;
        let pattern = SurfacePattern::create(source);
        let mut grid = matrix;
        grid.translate(x, y);
        grid.scale(step, step);
        pattern.set_matrix(grid);
        pattern.set_extend(Extend::Pad);
        pattern.set_filter(Filter::Good);
        target
            .set_source(&pattern)
            .and_then(|_| target.paint())
            .map_err(|e| e.to_string())?;
    }
    let filter = match stroke.effect {
        Effect::Blur => {
            smooth(&mut sample)?;
            Filter::Bilinear
        }
        Effect::Pixelate => Filter::Nearest,
    };
    let pattern = SurfacePattern::create(&sample);
    let mut inverse = Matrix::identity();
    inverse.scale(1. / step, 1. / step);
    inverse.translate(-x, -y);
    pattern.set_matrix(inverse);
    pattern.set_filter(filter);
    Ok(pattern)
}

// Only live previews use tiles. A committed operation must sample all source
// pixels before painting in place, otherwise later tiles would see earlier edits.
const TILE: i32 = 128;
const PADDED: i32 = TILE + 4;
const MAX_TILES: usize = (32 * 1024 * 1024) / (PADDED * PADDED * 4) as usize;

#[derive(Debug, Default, Clone)]
pub(in crate::image) struct BrushCache {
    indexed: usize,
    tiles: std::collections::BTreeMap<(i32, i32), BrushTile>,
}

#[derive(Debug, Clone)]
struct BrushTile {
    first: usize,
    last: usize,
    pattern: Option<SurfacePattern>,
}

impl BrushCache {
    pub(in crate::image) fn draw(
        &mut self,
        cr: &Context,
        source: &ImageSurface,
        stroke: &EffectStroke,
    ) -> Result<(), String> {
        let step = cell_size(stroke);
        let side = step * f64::from(TILE);
        let radius = stroke.width * 0.5 + 1.;
        let tile = |n: f64| (n.max(0.) / side).floor() as i32;
        // Index only newly appended segments. Subdivide long diagonal moves
        // so their bounding rectangles don't allocate a screenful of tiles.
        for i in self.indexed..stroke.points.len() {
            let a = stroke.points[i.saturating_sub(1)];
            let b = stroke.points[i];
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let n = (dx.abs().max(dy.abs()) / side).ceil().max(1.) as usize;
            let (mut x, mut y) = (a.x, a.y);
            for j in 1..=n {
                let t = j as f64 / n as f64;
                let (nx, ny) = (a.x + dx * t, a.y + dy * t);
                for tx in
                    tile(x.min(nx) - radius)..=tile((x.max(nx) + radius).min(source.width().into()))
                {
                    for ty in tile(y.min(ny) - radius)
                        ..=tile((y.max(ny) + radius).min(source.height().into()))
                    {
                        self.tiles
                            .entry((tx, ty))
                            .or_insert_with(|| BrushTile {
                                first: i.saturating_sub(1),
                                last: i,
                                pattern: None,
                            })
                            .last = i;
                    }
                }
                (x, y) = (nx, ny);
            }
        }
        self.indexed = stroke.points.len();
        let (left, top, right, bottom) = cr.clip_extents().map_err(|e| e.to_string())?;
        let mut retained = 0;
        for (&(tx, ty), tile) in &mut self.tiles {
            let (x, y) = (f64::from(tx) * side, f64::from(ty) * side);
            if x >= right || y >= bottom || x + side <= left || y + side <= top {
                tile.pattern = None;
                continue;
            }
            let pattern = match tile.pattern.take() {
                Some(pattern) => pattern,
                None => sample_pattern(
                    source,
                    Matrix::identity(),
                    stroke,
                    (x - 2. * step, y - 2. * step),
                    (PADDED, PADDED),
                )?,
            };
            if retained < MAX_TILES {
                tile.pattern = Some(pattern.clone());
                retained += 1;
            }
            cr.save().map_err(|e| e.to_string())?;
            // Adjacent clips must meet at a device pixel even under zoom.
            let aa = cr.antialias();
            cr.set_antialias(gtk::cairo::Antialias::None);
            cr.rectangle(x, y, side, side);
            cr.clip();
            cr.set_antialias(aa);
            stroke_path(cr, &stroke.points[tile.first..=tile.last], stroke.width);
            let result = paint(cr, &pattern);
            cr.restore().map_err(|e| e.to_string())?;
            result?;
        }
        Ok(())
    }
}

fn paint(cr: &Context, pattern: &SurfacePattern) -> Result<(), String> {
    cr.save().map_err(|e| e.to_string())?;
    cr.set_operator(Operator::Source);
    let result = cr.set_source(pattern).and_then(|_| cr.stroke());
    cr.restore().and(result).map_err(|e| e.to_string())
}

// During an object drag the GTK canvas may be a recording surface. Keep
// filtered areas visible from the committed output until the full repaint.
pub(in crate::image) fn preview(
    cr: &Context,
    rendered: &ImageSurface,
    frame: Matrix,
    stroke: &EffectStroke,
) -> Result<bool, String> {
    stroke_path(cr, &stroke.points, stroke.width);
    let pattern = SurfacePattern::create(rendered);
    pattern.set_matrix(frame);
    paint(cr, &pattern)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::edit_model::{CanvasPoint, EditColor, EditOp, Pen};
    use crate::image::edit_render::{apply_operation_in_place, draw_freehand};

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn row_blur_matches_both_passes_at_edges_and_odd_widths() {
        use crate::image::pixels::FORCE_PORTABLE;
        for (w, h) in [(8, 1), (9, 2), (31, 37), (132, 132)] {
            let data: Vec<_> = (0..w * h * 4).map(|i| (i * 53 + i / 7) as u8).collect();
            let blur = |portable| {
                let fmt = Format::ARgb32;
                let pixels = data.clone();
                let mut image = ImageSurface::create_for_data(pixels, fmt, w, h, w * 4).unwrap();
                FORCE_PORTABLE.set(portable);
                smooth(&mut image).unwrap();
                FORCE_PORTABLE.set(false);
                image.take_data().unwrap().to_vec()
            };
            assert_eq!(blur(false), blur(true));
        }
    }

    fn split() -> ImageSurface {
        let surface = ImageSurface::create(Format::ARgb32, 96, 64).unwrap();
        let cr = Context::new(&surface).unwrap();
        cr.set_source_rgb(0., 0., 0.);
        cr.paint().unwrap();
        cr.set_source_rgb(1., 1., 1.);
        cr.rectangle(41., 0., 55., 64.);
        cr.fill().unwrap();
        surface
    }

    fn pixel(s: &ImageSurface, x: usize, y: usize) -> u32 {
        let offset = y * s.stride() as usize + x * 4;
        let mut value = 0;
        s.with_data(|d| value = u32::from_ne_bytes(d[offset..offset + 4].try_into().unwrap()))
            .unwrap();
        value
    }

    fn brush(effect: Effect) -> EffectStroke {
        EffectStroke {
            points: vec![CanvasPoint::new(41., 32.)],
            width: 32.,
            effect,
            strength: 16,
        }
    }

    #[test]
    fn tiled_preview_matches_committed_sampling_at_seams() {
        for effect in [Effect::Blur, Effect::Pixelate] {
            let image = || ImageSurface::create(Format::ARgb32, 640, 96).unwrap();
            let original = image();
            let cr = Context::new(&original).unwrap();
            cr.set_source_rgb(1., 0.4, 0.);
            cr.rectangle(254., 0., 260., 96.);
            cr.fill().unwrap();
            let mut stroke = EffectStroke {
                effect,
                points: vec![CanvasPoint::new(12., 48.), CanvasPoint::new(200., 48.)],
                strength: 1,
                width: 30.,
            };
            let mut cache = BrushCache::default();
            cache
                .draw(&Context::new(image()).unwrap(), &original, &stroke)
                .unwrap();
            assert_eq!(cache.tiles.len(), 1);
            stroke
                .points
                .extend([CanvasPoint::new(400., 48.), CanvasPoint::new(620., 48.)]);
            let preview = image();
            cache
                .draw(&Context::new(&preview).unwrap(), &original, &stroke)
                .unwrap();
            assert_eq!(cache.tiles.len(), 3);
            let expected = image();
            apply(
                &Context::new(&expected).unwrap(),
                &original,
                Matrix::identity(),
                &stroke,
            )
            .unwrap();
            for x in 0..640 {
                assert_eq!(
                    pixel(&preview, x, 48),
                    pixel(&expected, x, 48),
                    "{effect:?} at {x}"
                );
            }
        }
    }

    #[test]
    fn tap_blurs_only_inside_tip_and_preserves_preview_source() {
        let original = split();
        let preview = split();
        let stroke = brush(Effect::Blur);
        apply(
            &Context::new(&preview).unwrap(),
            &original,
            Matrix::identity(),
            &stroke,
        )
        .unwrap();
        assert_eq!(pixel(&original, 40, 32), 0xff000000);
        let center = pixel(&preview, 40, 32);
        assert!((0xff000001..0xffffffff).contains(&center));
        assert_eq!(pixel(&preview, 40, 12), 0xff000000);
        apply_operation_in_place(&original, &EditOp::Effect(stroke)).unwrap();
        assert_eq!(pixel(&original, 40, 32), center);
    }

    #[test]
    fn pixelation_aligns_blocks_to_canvas_and_strength_increases_scale() {
        let surface = split();
        let mut stroke = brush(Effect::Pixelate);
        assert_eq!(cell_size(&stroke), 16.);
        apply_operation_in_place(&surface, &EditOp::Effect(stroke.clone())).unwrap();
        assert_eq!(pixel(&surface, 33, 32), pixel(&surface, 47, 32));
        assert_ne!(pixel(&surface, 31, 32), pixel(&surface, 48, 32));
        assert_ne!(pixel(&surface, 33, 10), pixel(&surface, 47, 10));
        for effect in [Effect::Blur, Effect::Pixelate] {
            stroke.effect = effect;
            stroke.strength = 1;
            let small = cell_size(&stroke);
            stroke.strength = 100;
            assert!(cell_size(&stroke) > small);
        }
    }

    #[test]
    fn pen_styles_are_local_to_each_stroke() {
        let s = ImageSurface::create(Format::ARgb32, 96, 64).unwrap();
        let cr = Context::new(&s).unwrap();
        for (y, pen) in [
            (10., Pen::Highlighter),
            (20., Pen::Dashed),
            (30., Pen::Round),
        ] {
            draw_freehand(
                &cr,
                &[CanvasPoint::new(10., y), CanvasPoint::new(80., y)],
                EditColor::WHITE,
                4.,
                pen,
            )
            .unwrap();
        }
        assert_eq!(pixel(&s, 26, 10) >> 24, 102);
        assert_eq!(pixel(&s, 26, 20), 0);
        assert_eq!(pixel(&s, 26, 30) >> 24, 255);
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
pub(in crate::image) mod benchmark;
