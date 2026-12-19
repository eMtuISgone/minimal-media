//! Restore the original through a swept brush. A single clip keeps opacity
//! constant across overlapping segments without keeping an image-sized mask.
use crate::image::edit_model::{CanvasPoint as Point, EraseStroke};
use gtk::cairo::{Context, Operator};
use std::f64::consts::{FRAC_PI_2, TAU};

fn segment(cr: &Context, mut a: Point, mut b: Point, r: f64, square: bool) {
    cr.new_sub_path();
    if square {
        // Trace the convex hull of the two axis-aligned stamps clockwise.
        if a.x > b.x {
            std::mem::swap(&mut a, &mut b);
        }
        let (ax, ay, bx, by) = (a.x, a.y, b.x, b.y);
        if ay <= by {
            cr.move_to(ax - r, ay - r);
            cr.line_to(ax + r, ay - r);
            cr.line_to(bx + r, by - r);
            cr.line_to(bx + r, by + r);
            cr.line_to(bx - r, by + r);
            cr.line_to(ax - r, ay + r);
        } else {
            cr.move_to(ax - r, ay - r);
            cr.line_to(bx - r, by - r);
            cr.line_to(bx + r, by - r);
            cr.line_to(bx + r, by + r);
            cr.line_to(ax + r, ay + r);
            cr.line_to(ax - r, ay + r);
        }
    } else if a == b {
        cr.arc(a.x, a.y, r, 0., TAU);
    } else {
        let angle = (b.y - a.y).atan2(b.x - a.x);
        cr.arc(a.x, a.y, r, angle + FRAC_PI_2, angle + 3. * FRAC_PI_2);
        cr.arc(b.x, b.y, r, angle - FRAC_PI_2, angle + FRAC_PI_2);
    }
    cr.close_path();
}

fn brush_path(cr: &Context, stroke: &EraseStroke) {
    let Some(&first) = stroke.points.first() else {
        return;
    };
    cr.new_path();
    let r = stroke.width / 2.;
    if stroke.points.len() == 1 {
        segment(cr, first, first, r, stroke.square);
    } else {
        for pair in stroke.points.windows(2) {
            segment(cr, pair[0], pair[1], r, stroke.square);
        }
    }
}

pub(in crate::image) fn erased_at(cr: &Context, stroke: &EraseStroke, p: Point) -> bool {
    if stroke.opacity < 1. {
        return false;
    }
    brush_path(cr, stroke);
    let covered = cr.in_fill(p.x, p.y).unwrap_or(false);
    cr.new_path();
    covered
}

pub(in crate::image) fn erase(cr: &Context, stroke: &EraseStroke) -> Result<(), String> {
    cr.save().map_err(|e| e.to_string())?;
    brush_path(cr, stroke);
    cr.clip();
    cr.transform(stroke.frame);
    cr.set_operator(Operator::Source);
    let result = cr
        .set_source_surface(&stroke.original.0, 0., 0.)
        .and_then(|_| cr.paint_with_alpha(stroke.opacity));
    cr.restore().and(result).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::edit_model::InsertedImage;
    use gtk::cairo::{Format, ImageSurface, Matrix};

    fn stroke(points: Vec<Point>, square: bool) -> EraseStroke {
        EraseStroke {
            original: InsertedImage(ImageSurface::create(Format::ARgb32, 64, 64).unwrap()),
            frame: Matrix::identity(),
            points,
            width: 12.,
            opacity: 1.,
            square,
        }
    }
    fn white() -> ImageSurface {
        let surface = ImageSurface::create(Format::ARgb32, 64, 64).unwrap();
        let cr = Context::new(&surface).unwrap();
        cr.set_source_rgb(1., 1., 1.);
        cr.paint().unwrap();
        surface
    }
    fn pixel(surface: &ImageSurface, x: usize, y: usize) -> u32 {
        let mut pixel = 0;
        let offset = y * surface.stride() as usize + x * 4;
        surface
            .with_data(|data| {
                pixel = u32::from_ne_bytes(data[offset..offset + 4].try_into().unwrap())
            })
            .unwrap();
        pixel
    }

    #[test]
    fn opacity_is_applied_once_per_stroke_and_restores_transparency() {
        let a = Point::new(12., 24.);
        let b = Point::new(48., 24.);
        for square in [false, true] {
            let surface = white();
            let cr = Context::new(&surface).unwrap();
            let mut op = stroke(vec![a, b, a, b], square);
            op.opacity = 0.5;
            assert!(!erased_at(&cr, &op, a));
            erase(&cr, &op).unwrap();
            assert!((pixel(&surface, 28, 24) >> 24).abs_diff(128) <= 1);
            assert_eq!(pixel(&surface, 28, 40), u32::MAX);
            op.opacity = 1.;
            assert!(erased_at(&cr, &op, a));
            assert!(!erased_at(&cr, &op, Point::new(5., 50.)));
            erase(&cr, &op).unwrap();
            assert_eq!(pixel(&surface, 28, 24), 0);
        }
    }

    #[test]
    fn single_click_distinguishes_round_and_square_corners() {
        for square in [false, true] {
            let surface = white();
            let cr = Context::new(&surface).unwrap();
            erase(&cr, &stroke(vec![Point::new(20., 20.)], square)).unwrap();
            assert_eq!(pixel(&surface, 20, 20), 0);
            assert_eq!(pixel(&surface, 25, 25), if square { 0 } else { u32::MAX });
        }
    }

    #[test]
    fn diagonal_paths_have_no_gaps_or_direction_dependence() {
        for square in [false, true] {
            for y in [8., 56.] {
                let a = Point::new(8., y);
                let b = Point::new(56., 64. - y);
                for points in [vec![a, b], vec![b, a]] {
                    let surface = white();
                    erase(&Context::new(&surface).unwrap(), &stroke(points, square)).unwrap();
                    assert_eq!(pixel(&surface, 32, 32), 0);
                    assert_eq!(pixel(&surface, 32, 10), u32::MAX);
                }
            }
        }
    }

    #[test]
    fn restore_samples_the_original_after_rotation_and_crop() {
        let mut op = stroke(vec![Point::new(20., 25.)], false);
        let base = Context::new(&op.original.0).unwrap();
        base.set_source_rgb(1., 0., 0.);
        base.rectangle(30., 39., 1., 1.);
        base.fill().unwrap();
        op.frame = Matrix::new(0., 1., -1., 0., 60., -5.);
        let surface = white();
        erase(&Context::new(&surface).unwrap(), &op).unwrap();
        assert_eq!(pixel(&surface, 20, 25), 0xffff0000);
        assert_eq!(pixel(&surface, 21, 25), 0);
    }
}
