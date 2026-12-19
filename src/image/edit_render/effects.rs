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

fn smooth(image: &mut ImageSurface) -> Result<(), String> {
    let (w, h, stride) = (
        image.width() as usize,
        image.height() as usize,
        image.stride() as usize,
    );
    let mut data = image.data().map_err(|e| e.to_string())?;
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
    paint(cr, &pattern)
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
