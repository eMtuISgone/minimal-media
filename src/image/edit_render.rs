//! Cairo non-destructive operation renderer and GdkPixbuf atomic image saver.
//!
//! Renders an ordered [`EditOp`] list onto a fresh Cairo `ImageSurface` without
//! mutating the original surface, supports incremental in-place annotation
//! drawing, renders Unicode/multi-line text via PangoCairo, samples pixels for
//! the in-canvas eyedropper, and saves via GdkPixbuf using only formats that
//! the system's installed GdkPixbuf loaders report as writable.

pub(super) mod effects;
mod eraser;
pub(super) use eraser::{erase, erased_at};
pub(super) mod output;

use std::path::Path;

use gtk::cairo::{Context, Format, ImageSurface, LineCap, LineJoin};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::pango::{self, FontDescription, Weight};

use super::edit_model::{EditColor, EditOp, Pen, TextStyle, MIN_IMAGE_DIMENSION};
use super::pixels::{pixbuf_to_cairo, unpremultiply_channel};
pub use output::{
    preferred_fallback_extension, resolve_writable_format, save_surface_atomic,
    writable_image_formats, WritableImageFormat,
};

/// Loads `path` at full resolution with embedded EXIF orientation applied into
/// a Cairo `ARgb32` `ImageSurface`.
pub fn load_original_surface(path: &Path) -> Result<ImageSurface, String> {
    let pixbuf = Pixbuf::from_file(path).map_err(|error| error.to_string())?;
    oriented_surface(pixbuf)
}

pub(super) fn oriented_surface(pixbuf: Pixbuf) -> Result<ImageSurface, String> {
    let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let width = oriented.width();
    let height = oriented.height();
    let (pixels, stride) = pixbuf_to_cairo(&oriented)?;

    ImageSurface::create_for_data(pixels, Format::ARgb32, width, height, stride)
        .map_err(|error| format!("Could not create Cairo surface: {error}"))
}

/// Samples the RGB color of pixel `(x, y)` directly from an `ARgb32` Cairo
/// surface in O(1) time without requiring a desktop portal.
pub fn sample_surface_color(surface: &mut ImageSurface, x: i32, y: i32) -> Option<EditColor> {
    surface.flush();
    let width = surface.width();
    let height = surface.height();
    if x < 0 || y < 0 || x >= width || y >= height {
        return None;
    }
    let stride = usize::try_from(surface.stride()).ok()?;

    let offset = (y as usize)
        .checked_mul(stride)?
        .checked_add((x as usize).checked_mul(4)?)?;
    let end = offset.checked_add(4)?;
    let mut bytes = None;
    surface
        .with_data(|data| {
            bytes = data
                .get(offset..end)
                .and_then(|pixel| pixel.try_into().ok());
        })
        .ok()?;
    let pixel = u32::from_ne_bytes(bytes?);
    let a = ((pixel >> 24) & 0xff) as u8;
    let r = ((pixel >> 16) & 0xff) as u8;
    let g = ((pixel >> 8) & 0xff) as u8;
    let b = (pixel & 0xff) as u8;

    Some(EditColor::from_rgb8(
        unpremultiply_channel(r, a),
        unpremultiply_channel(g, a),
        unpremultiply_channel(b, a),
    ))
}

/// Applies a non-geometry drawing operation (`Rect`, `Ellipse`, `Arrow`,
/// `Freehand`, `Text`) directly onto `surface` without cloning or replaying
/// earlier operations.
///
/// Returns `Ok(true)` if the operation was applied in place, or `Ok(false)` if
/// the operation changes canvas geometry (`Rotate90Cw`, `Crop`) and requires a
/// full surface rebuild.
pub fn apply_operation_in_place(surface: &ImageSurface, op: &EditOp) -> Result<bool, String> {
    let cr = Context::new(surface)
        .map_err(|error| format!("Could not create Cairo context: {error}"))?;
    draw_annotation(&cr, op)
}

pub(super) fn draw_annotation(cr: &Context, op: &EditOp) -> Result<bool, String> {
    match op {
        EditOp::Rotate90Cw | EditOp::Crop(_) => Ok(false),
        EditOp::Effect(stroke) => {
            effects::apply(cr, &cr.target(), cr.matrix(), stroke)?;
            Ok(true)
        }
        EditOp::Erase(stroke) => {
            erase(cr, stroke)?;
            Ok(true)
        }
        EditOp::Image { image, start, end } => {
            let surface = &image.0;
            cr.save().map_err(|e| e.to_string())?;
            cr.translate(start.x, start.y);
            cr.scale(
                (end.x - start.x) / f64::from(surface.width()),
                (end.y - start.y) / f64::from(surface.height()),
            );
            cr.rectangle(
                0.,
                0.,
                f64::from(surface.width()),
                f64::from(surface.height()),
            );
            cr.clip();
            cr.set_source_surface(surface, 0., 0.)
                .map_err(|e| e.to_string())?;
            cr.source().set_extend(gtk::cairo::Extend::Pad);
            cr.source().set_filter(gtk::cairo::Filter::Good);
            let result = cr.paint();
            cr.restore().map_err(|e| e.to_string())?;
            result.map_err(|e| e.to_string())?;
            Ok(true)
        }
        EditOp::Rect {
            x,
            y,
            width,
            height,
            color,
            line_width,
        } => {
            draw_rect(cr, *x, *y, *width, *height, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Ellipse {
            x,
            y,
            width,
            height,
            color,
            line_width,
        } => {
            draw_ellipse(cr, *x, *y, *width, *height, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Arrow {
            start,
            end,
            color,
            line_width,
        } => {
            draw_arrow(cr, start.x, start.y, end.x, end.y, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Freehand {
            pen,
            points,
            color,
            line_width,
        } => {
            draw_freehand(cr, points, *color, *line_width, *pen)?;
            Ok(true)
        }
        EditOp::Text {
            position,
            text,
            style,
            color,
            font_size,
        } => {
            draw_text(cr, position.x, position.y, text, *color, *font_size, style)?;
            Ok(true)
        }
    }
}

/// Advance a rendered document by one operation without replaying history.
pub(super) fn apply_next_operation(surface: &mut ImageSurface, op: &EditOp) -> Result<(), String> {
    if !apply_operation_in_place(surface, op)? {
        *surface = render_operations(surface, std::slice::from_ref(op))?;
    }
    Ok(())
}

/// Renders `ops` sequentially over a copy of `original`, returning a new
/// `ImageSurface` without mutating `original`.
pub fn render_operations(original: &ImageSurface, ops: &[EditOp]) -> Result<ImageSurface, String> {
    // Geometry operations read from the source and paint into a new surface.
    // Share only the initial read-only handle until that first transform.
    let mut current = match ops.first() {
        Some(EditOp::Rotate90Cw | EditOp::Crop(_)) => original.clone(),
        _ => clone_surface(original)?,
    };

    for op in ops {
        match op {
            EditOp::Rotate90Cw => {
                let w = current.width().max(MIN_IMAGE_DIMENSION);
                let h = current.height().max(MIN_IMAGE_DIMENSION);
                let next = create_surface(h, w)?;
                let cr = Context::new(&next)
                    .map_err(|error| format!("Could not create Cairo context: {error}"))?;
                cr.translate(f64::from(h), 0.0);
                cr.rotate(std::f64::consts::FRAC_PI_2);
                cr.set_source_surface(&current, 0.0, 0.0)
                    .map_err(|error| format!("Could not bind source surface: {error}"))?;
                cr.paint()
                    .map_err(|error| format!("Could not paint rotated image: {error}"))?;
                current = next;
            }
            EditOp::Crop(rect) => {
                let w = current.width().max(MIN_IMAGE_DIMENSION);
                let h = current.height().max(MIN_IMAGE_DIMENSION);
                let x = rect.x.clamp(0, w - 1);
                let y = rect.y.clamp(0, h - 1);
                let cw = rect.width.clamp(MIN_IMAGE_DIMENSION, w - x);
                let ch = rect.height.clamp(MIN_IMAGE_DIMENSION, h - y);

                let next = create_surface(cw, ch)?;
                let cr = Context::new(&next)
                    .map_err(|error| format!("Could not create Cairo context: {error}"))?;
                cr.set_source_surface(&current, -f64::from(x), -f64::from(y))
                    .map_err(|error| format!("Could not bind source surface: {error}"))?;
                cr.paint()
                    .map_err(|error| format!("Could not paint cropped image: {error}"))?;
                current = next;
            }
            _ => {
                apply_operation_in_place(&current, op)?;
            }
        }
    }

    Ok(current)
}

/// Draws a stroked rectangle onto `cr` (also used for live drag preview).
pub fn draw_rect(
    cr: &Context,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    color: EditColor,
    line_width: f64,
) -> Result<(), String> {
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.set_line_width(line_width.max(1.0));
    cr.set_line_join(LineJoin::Miter);
    cr.rectangle(x, y, width, height);
    cr.stroke()
        .map_err(|error| format!("Could not draw rectangle: {error}"))
}

/// Draws a stroked ellipse inside the bounding box `(x, y, width, height)`.
///
/// The Cairo scale is restored before `stroke()` so the outline thickness stays
/// uniform around both major and minor axes.
pub fn draw_ellipse(
    cr: &Context,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    color: EditColor,
    line_width: f64,
) -> Result<(), String> {
    let rx = (width / 2.0).abs();
    let ry = (height / 2.0).abs();
    if rx < 0.5 || ry < 0.5 {
        return Ok(());
    }

    cr.save()
        .map_err(|error| format!("Could not save Cairo state: {error}"))?;
    cr.translate(x + width / 2.0, y + height / 2.0);
    cr.scale(rx, ry);
    cr.new_sub_path();
    cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
    cr.restore()
        .map_err(|error| format!("Could not restore Cairo state: {error}"))?;

    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.set_line_width(line_width.max(1.0));
    cr.stroke()
        .map_err(|error| format!("Could not draw ellipse: {error}"))
}

pub(super) fn arrow_head(x1: f64, y1: f64, x2: f64, y2: f64, lw: f64) -> Option<[(f64, f64); 2]> {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let length = dx.hypot(dy);
    if length <= 1. {
        return None;
    }
    let angle = dy.atan2(dx);
    let head_len = (lw * 4.2).clamp(12., 42.).min(length * 0.45);
    let spread = 28_f64.to_radians();
    Some(
        [angle - spread, angle + spread]
            .map(|a| (x2 - head_len * a.cos(), y2 - head_len * a.sin())),
    )
}

/// Draws a line with an arrowhead at `(x2, y2)` onto `cr`.
pub fn draw_arrow(
    cr: &Context,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    color: EditColor,
    line_width: f64,
) -> Result<(), String> {
    let lw = line_width.max(1.0);
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.set_line_width(lw);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    cr.move_to(x1, y1);
    cr.line_to(x2, y2);

    if let Some([(lx, ly), (rx, ry)]) = arrow_head(x1, y1, x2, y2, lw) {
        cr.move_to(lx, ly);
        cr.line_to(x2, y2);
        cr.line_to(rx, ry);
    }

    cr.stroke()
        .map_err(|error| format!("Could not draw arrow: {error}"))
}

pub(super) fn stroke_path(cr: &Context, points: &[super::edit_model::CanvasPoint], width: f64) {
    cr.new_path();
    let Some(first) = points.first() else { return };
    cr.set_line_width(width.max(1.));
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);
    cr.move_to(first.x, first.y);
    for point in &points[1..] {
        cr.line_to(point.x, point.y);
    }
    if points.iter().all(|p| p == first) {
        cr.line_to(first.x + 0.01, first.y);
    }
}

pub fn draw_freehand(
    cr: &Context,
    points: &[super::edit_model::CanvasPoint],
    color: EditColor,
    line_width: f64,
    pen: Pen,
) -> Result<(), String> {
    cr.save().map_err(|e| e.to_string())?;
    stroke_path(cr, points, line_width);
    let mut alpha = color.a;
    match pen {
        Pen::Round => {}
        Pen::Highlighter => {
            cr.set_line_cap(LineCap::Square);
            alpha *= 0.4;
        }
        Pen::Dashed => {
            let unit = line_width.max(2.);
            cr.set_dash(&[3. * unit, 2. * unit], 0.);
        }
    }
    cr.set_source_rgba(color.r, color.g, color.b, alpha);
    let result = cr.stroke();
    cr.restore()
        .and(result)
        .map_err(|error| format!("Could not draw freehand stroke: {error}"))
}

pub(super) fn text_layout(cr: &Context, text: &str, size: f64, style: &TextStyle) -> pango::Layout {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = FontDescription::new();
    font.set_family(&style.family);
    if style.bold {
        font.set_weight(Weight::Bold);
    }
    if style.italic {
        font.set_style(pango::Style::Italic);
    }
    font.set_absolute_size(size * f64::from(pango::SCALE));
    layout.set_font_description(Some(&font));
    layout.set_text(text);

    layout
}

/// Draws text via PangoCairo with full Unicode/font fallback and multi-line
/// support, plus a subtle dark drop shadow for readability over bright images.
///
/// `(x, y)` anchors the first line's baseline so clicking on the canvas places
/// text predictably at the pointer position.
pub fn draw_text(
    cr: &Context,
    x: f64,
    y: f64,
    text: &str,
    color: EditColor,
    font_size: f64,
    style: &TextStyle,
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let size = font_size.clamp(8.0, 256.0);
    let layout = text_layout(cr, text, size, style);
    let baseline = f64::from(layout.baseline()) / f64::from(pango::SCALE);
    let top_y = y - baseline;
    let shadow_offset = (size * 0.06).clamp(1.0, 4.0);

    cr.set_source_rgba(0.0, 0.0, 0.0, 0.65);
    cr.move_to(x + shadow_offset, top_y + shadow_offset);
    pangocairo::functions::show_layout(cr, &layout);

    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.move_to(x, top_y);
    pangocairo::functions::show_layout(cr, &layout);

    Ok(())
}

fn create_surface(width: i32, height: i32) -> Result<ImageSurface, String> {
    ImageSurface::create(Format::ARgb32, width, height)
        .map_err(|error| format!("Could not allocate Cairo surface ({width}x{height}): {error}"))
}

fn clone_surface(source: &ImageSurface) -> Result<ImageSurface, String> {
    let w = source.width().max(MIN_IMAGE_DIMENSION);
    let h = source.height().max(MIN_IMAGE_DIMENSION);
    let copy = create_surface(w, h)?;
    let cr =
        Context::new(&copy).map_err(|error| format!("Could not create Cairo context: {error}"))?;
    cr.set_source_surface(source, 0.0, 0.0)
        .map_err(|error| format!("Could not bind source surface: {error}"))?;
    cr.paint()
        .map_err(|error| format!("Could not copy source surface: {error}"))?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_operation_in_place, draw_text, load_original_surface, render_operations,
        resolve_writable_format, sample_surface_color, save_surface_atomic,
    };
    use crate::image::edit_model::{CanvasPoint, CropRect, EditColor, EditOp};
    use crate::image::pixels::convert_pixels;
    use gtk::cairo::{Context, Format, ImageSurface};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_RENDER_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_RENDER_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "minimal-media-edit-render-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create edit render test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inserted_image_preserves_transparency_and_clips_to_its_bounds() {
        let original = ImageSurface::create(Format::ARgb32, 16, 16).unwrap();
        let cr = Context::new(&original).unwrap();
        cr.set_source_rgb(0., 0., 1.);
        cr.paint().unwrap();
        let image = ImageSurface::create(Format::ARgb32, 4, 4).unwrap();
        let brush = Context::new(&image).unwrap();
        brush.set_source_rgba(1., 0., 0., 0.5);
        brush.paint().unwrap();
        let op = EditOp::Image {
            image: crate::image::edit_model::InsertedImage(image),
            start: CanvasPoint::new(4., 4.),
            end: CanvasPoint::new(12., 12.),
        };
        let mut rendered = render_operations(&original, &[op]).unwrap();
        let outside = sample_surface_color(&mut rendered, 3, 8).unwrap();
        assert_eq!(outside.to_rgb8(), (0, 0, 255));
        let (r, g, b) = sample_surface_color(&mut rendered, 8, 8).unwrap().to_rgb8();
        assert!(r.abs_diff(128) <= 1 && g == 0 && b.abs_diff(128) <= 1);
    }

    #[test]
    fn multiline_layout_uses_the_selected_font_and_style() {
        let surface = ImageSurface::create(Format::ARgb32, 320, 200).expect("surface");
        let cr = Context::new(&surface).expect("context");
        let style = super::TextStyle {
            family: "Serif".into(),
            bold: false,
            italic: true,
        };
        let layout = super::text_layout(&cr, "İstanbul\nBakı", 36., &style);
        let font = layout.font_description().expect("font");
        assert_eq!(font.family().as_deref(), Some("Serif"));
        assert_eq!(font.style(), gtk::pango::Style::Italic);
        assert_eq!(font.weight(), gtk::pango::Weight::Normal);
        assert_eq!(font.size(), 36 * gtk::pango::SCALE);
        assert_eq!(layout.line_count(), 2);
    }

    #[test]
    fn converts_cairo_argb32_to_rgba_and_rgb_safely() {
        // Premultiplied ARGB32 for R=200, G=100, B=50, A=128 -> A=128, R=100, G=50, B=25
        let pixel: u32 = (128 << 24) | (100 << 16) | (50 << 8) | 25;
        let src = pixel.to_ne_bytes();
        let (rgba, stride) = convert_pixels(&src, 1, 1, 4, true).expect("convert to rgba");
        assert_eq!(stride, 4);
        assert_eq!(rgba[3], 128);
        assert!((i16::from(rgba[0]) - 200).abs() <= 2);
        assert!((i16::from(rgba[1]) - 100).abs() <= 2);
        assert!((i16::from(rgba[2]) - 50).abs() <= 2);

        let (rgb, rgb_stride) = convert_pixels(&src, 1, 1, 4, false).expect("convert to rgb");
        assert_eq!(rgb_stride, 3);
        // Composited over white (bg = 127): (100+127, 50+127, 25+127)
        assert_eq!(rgb, vec![227, 177, 152]);
    }

    #[test]
    fn samples_exact_pixel_color_and_rejects_out_of_bounds() {
        let mut surface = ImageSurface::create(Format::ARgb32, 16, 16).expect("create surface");
        {
            let cr = Context::new(&surface).expect("context");
            cr.set_source_rgb(
                0x42 as f64 / 255.0,
                0x99 as f64 / 255.0,
                0xE1 as f64 / 255.0,
            );
            cr.paint().expect("paint");
        }

        let sampled = sample_surface_color(&mut surface, 8, 8).expect("in-bounds pixel");
        assert_eq!(sampled.to_rgb8(), (0x42, 0x99, 0xE1));
        assert_eq!(sample_surface_color(&mut surface, -1, 0), None);
        assert_eq!(sample_surface_color(&mut surface, 16, 0), None);
        assert_eq!(sample_surface_color(&mut surface, 0, 16), None);
    }

    #[test]
    fn applies_drawing_ops_in_place_and_defers_geometry_ops() {
        let surface = ImageSurface::create(Format::ARgb32, 40, 40).expect("create surface");
        assert!(!apply_operation_in_place(&surface, &EditOp::Rotate90Cw).expect("rotate check"));
        assert!(apply_operation_in_place(
            &surface,
            &EditOp::Rect {
                x: 4.0,
                y: 4.0,
                width: 16.0,
                height: 16.0,
                color: EditColor::RED,
                line_width: 2.0,
            },
        )
        .expect("rect in place"));
    }

    #[test]
    fn draws_unicode_and_multiline_text_via_pango() {
        let mut surface = ImageSurface::create(Format::ARgb32, 240, 120).expect("create surface");
        {
            let cr = Context::new(&surface).expect("context");
            draw_text(
                &cr,
                12.0,
                36.0,
                "Merhaba ğüşiöç\nSatır 2",
                EditColor::WHITE,
                20.0,
                &Default::default(),
            )
            .expect("draw pango text");
        }
        surface.flush();
        let data = surface.data().expect("surface data");
        assert!(
            data.iter().any(|&byte| byte != 0),
            "expected Pango text rendering to paint non-empty pixels"
        );
    }

    #[test]
    fn incremental_transforms_match_replay_and_preserve_source_pixels() {
        let mut original = ImageSurface::create(Format::ARgb32, 64, 48).expect("surface");
        let ops = [
            EditOp::Rect {
                x: 5.0,
                y: 6.0,
                width: 15.0,
                height: 10.0,
                color: EditColor::RED,
                line_width: 3.0,
            },
            EditOp::Crop(CropRect {
                x: 2,
                y: 3,
                width: 42,
                height: 30,
            }),
            EditOp::Rotate90Cw,
        ];
        let mut replay = render_operations(&original, &ops).expect("replay");
        let mut incremental = render_operations(&original, &[]).expect("copy");
        for op in &ops {
            super::apply_next_operation(&mut incremental, op).expect("advance");
        }
        assert_eq!((incremental.width(), incremental.height()), (30, 42));
        assert_eq!(&*incremental.data().unwrap(), &*replay.data().unwrap());
        assert!(original.data().unwrap().iter().all(|&byte| byte == 0));
    }

    #[test]
    fn renders_transforms_and_annotations_without_mutating_original() {
        let original = ImageSurface::create(Format::ARgb32, 80, 40).expect("create surface");
        {
            let cr = Context::new(&original).expect("context");
            cr.set_source_rgb(0.2, 0.3, 0.4);
            cr.paint().expect("paint");
        }

        let ops = vec![
            EditOp::Rotate90Cw,
            EditOp::Crop(CropRect {
                x: 5,
                y: 10,
                width: 30,
                height: 50,
            }),
            EditOp::Rect {
                x: 4.0,
                y: 4.0,
                width: 20.0,
                height: 20.0,
                color: EditColor::RED,
                line_width: 2.0,
            },
            EditOp::Ellipse {
                x: 6.0,
                y: 12.0,
                width: 18.0,
                height: 24.0,
                color: EditColor::BLUE,
                line_width: 2.0,
            },
            EditOp::Arrow {
                start: CanvasPoint::new(5.0, 5.0),
                end: CanvasPoint::new(25.0, 40.0),
                color: EditColor::AMBER,
                line_width: 3.0,
            },
            EditOp::Freehand {
                pen: super::Pen::Round,
                points: vec![CanvasPoint::new(5.0, 5.0), CanvasPoint::new(15.0, 25.0)],
                color: EditColor::GREEN,
                line_width: 2.0,
            },
            EditOp::Text {
                position: CanvasPoint::new(4.0, 35.0),
                text: "Hello".to_string(),
                style: Default::default(),
                color: EditColor::WHITE,
                font_size: 14.0,
            },
        ];

        let rendered = render_operations(&original, &ops).expect("render ops");
        assert_eq!(rendered.width(), 30);
        assert_eq!(rendered.height(), 50);
        // Original surface dimensions remain untouched.
        assert_eq!(original.width(), 80);
        assert_eq!(original.height(), 40);
    }

    #[test]
    fn saves_and_reloads_png_atomically_when_png_saver_exists() {
        let dir = TestDir::new();
        let dest = dir.path().join("edited.png");
        if resolve_writable_format(&dest).is_err() {
            return;
        }

        let mut surface = ImageSurface::create(Format::ARgb32, 32, 24).expect("create surface");
        {
            let cr = Context::new(&surface).expect("context");
            cr.set_source_rgb(0.8, 0.2, 0.1);
            cr.paint().expect("paint");
        }

        save_surface_atomic(&mut surface, &dest, false).expect("save png");
        assert!(dest.is_file());

        let reloaded = load_original_surface(&dest).expect("reload saved png");
        assert_eq!(reloaded.width(), 32);
        assert_eq!(reloaded.height(), 24);
    }
}
