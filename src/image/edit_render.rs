//! Cairo non-destructive operation renderer and GdkPixbuf atomic image saver.
//!
//! Renders an ordered [`EditOp`] list onto a fresh Cairo `ImageSurface` without
//! mutating the original surface, supports incremental in-place annotation
//! drawing, renders Unicode/multi-line text via PangoCairo, samples pixels for
//! the in-canvas eyedropper, and saves via GdkPixbuf using only formats that
//! the system's installed GdkPixbuf loaders report as writable.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use gtk::cairo::{Context, Format, ImageSurface, LineCap, LineJoin};
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::pango::{self, FontDescription, Weight};
use tracing::{info, warn};

use super::edit_model::{
    commit_temporary_save, temporary_save_path, EditColor, EditOp, MIN_IMAGE_DIMENSION,
};
use super::viewer::to_cairo_pixels;

/// A writable image format reported by the system's GdkPixbuf registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritableImageFormat {
    /// GdkPixbuf format identifier passed to `Pixbuf::savev` (e.g. `"png"`, `"jpeg"`).
    pub format_name: String,
    /// File extensions recognized for this format (lowercase).
    pub extensions: Vec<String>,
    /// Whether the format preserves an alpha channel.
    pub supports_alpha: bool,
}

/// Queries GdkPixbuf at runtime for image formats that can be saved on this
/// system (filtered to common viewer extensions).
pub fn writable_image_formats() -> Vec<WritableImageFormat> {
    let mut result = Vec::new();
    for format in Pixbuf::formats() {
        if !format.is_writable() {
            continue;
        }
        let Some(name) = format.name() else {
            continue;
        };
        let format_name = name.to_string();
        let extensions: Vec<String> = format
            .extensions()
            .into_iter()
            .map(|ext| ext.to_string().to_ascii_lowercase())
            .collect();
        if extensions.is_empty() {
            continue;
        }
        let supports_alpha = !matches!(format_name.as_str(), "jpeg" | "bmp");
        result.push(WritableImageFormat {
            format_name,
            extensions,
            supports_alpha,
        });
    }
    result
}

/// Checks whether a path's extension matches a writable GdkPixbuf format.
pub fn resolve_writable_format(path: &Path) -> Result<WritableImageFormat, String> {
    let writable = writable_image_formats();
    let ext = path
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase);

    if let Some(ext) = ext.as_deref() {
        if let Some(found) = writable
            .iter()
            .find(|fmt| fmt.extensions.iter().any(|candidate| candidate == ext))
        {
            return Ok(found.clone());
        }
    }

    let supported_list: Vec<String> = writable
        .iter()
        .filter_map(|fmt| fmt.extensions.first().map(|ext| format!(".{ext}")))
        .collect();
    let supported_hint = if supported_list.is_empty() {
        "no writable GdkPixbuf formats found".to_string()
    } else {
        supported_list.join(", ")
    };

    match ext {
        Some(ext) => Err(format!(
            "Saving '.{ext}' is not supported by GdkPixbuf on this system. Supported formats: {supported_hint}."
        )),
        None => Err(format!(
            "Please include a file extension. Supported formats: {supported_hint}."
        )),
    }
}

/// Returns a fallback extension (preferring `"png"`, then `"jpeg"`, then the
/// first writable format) when `source`'s own extension is not writable.
pub fn preferred_fallback_extension(source: &Path) -> Option<String> {
    if resolve_writable_format(source).is_ok() {
        return None;
    }
    let writable = writable_image_formats();
    for preferred in ["png", "jpeg", "jpg", "bmp"] {
        if writable
            .iter()
            .any(|fmt| fmt.extensions.iter().any(|ext| ext == preferred))
        {
            return Some(preferred.to_string());
        }
    }
    writable
        .into_iter()
        .find_map(|fmt| fmt.extensions.into_iter().next())
}

/// Loads `path` at full resolution with embedded EXIF orientation applied into
/// a Cairo `ARgb32` `ImageSurface`.
pub fn load_original_surface(path: &Path) -> Result<ImageSurface, String> {
    let pixbuf = Pixbuf::from_file(path).map_err(|error| error.to_string())?;
    let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let width = oriented.width();
    let height = oriented.height();
    let has_alpha = oriented.has_alpha();
    let channels = oriented.n_channels();
    let source_stride = oriented.rowstride();

    let (pixels, stride) = {
        // SAFETY: `oriented` is local and unshared; no other method is called
        // while reading the pixel slice.
        let src_pixels = unsafe { oriented.pixels() };
        to_cairo_pixels(src_pixels, width, height, source_stride, channels, has_alpha)?
    };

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
    let data = surface.data().ok()?;
    let offset = (y as usize)
        .checked_mul(stride)?
        .checked_add((x as usize).checked_mul(4)?)?;
    if offset + 4 > data.len() {
        return None;
    }

    let pixel = u32::from_ne_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]);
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
    match op {
        EditOp::Rotate90Cw | EditOp::Crop(_) => Ok(false),
        EditOp::Rect {
            x,
            y,
            width,
            height,
            color,
            line_width,
        } => {
            let cr = Context::new(surface)
                .map_err(|error| format!("Could not create Cairo context: {error}"))?;
            draw_rect(&cr, *x, *y, *width, *height, *color, *line_width)?;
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
            let cr = Context::new(surface)
                .map_err(|error| format!("Could not create Cairo context: {error}"))?;
            draw_ellipse(&cr, *x, *y, *width, *height, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Arrow {
            start,
            end,
            color,
            line_width,
        } => {
            let cr = Context::new(surface)
                .map_err(|error| format!("Could not create Cairo context: {error}"))?;
            draw_arrow(&cr, start.x, start.y, end.x, end.y, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Freehand {
            points,
            color,
            line_width,
        } => {
            let cr = Context::new(surface)
                .map_err(|error| format!("Could not create Cairo context: {error}"))?;
            draw_freehand(&cr, points, *color, *line_width)?;
            Ok(true)
        }
        EditOp::Text {
            position,
            text,
            color,
            font_size,
        } => {
            let cr = Context::new(surface)
                .map_err(|error| format!("Could not create Cairo context: {error}"))?;
            draw_text(&cr, position.x, position.y, text, *color, *font_size)?;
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

    let dx = x2 - x1;
    let dy = y2 - y1;
    let length = dx.hypot(dy);
    if length > 1.0 {
        let angle = dy.atan2(dx);
        let head_len = (lw * 4.2).clamp(12.0, 42.0).min(length * 0.45);
        let spread = 28.0_f64.to_radians();
        let left_x = x2 - head_len * (angle - spread).cos();
        let left_y = y2 - head_len * (angle - spread).sin();
        let right_x = x2 - head_len * (angle + spread).cos();
        let right_y = y2 - head_len * (angle + spread).sin();

        cr.move_to(left_x, left_y);
        cr.line_to(x2, y2);
        cr.line_to(right_x, right_y);
    }

    cr.stroke()
        .map_err(|error| format!("Could not draw arrow: {error}"))
}

/// Draws a rounded freehand stroke onto `cr`.
pub fn draw_freehand(
    cr: &Context,
    points: &[super::edit_model::CanvasPoint],
    color: EditColor,
    line_width: f64,
) -> Result<(), String> {
    let Some(first) = points.first() else {
        return Ok(());
    };
    let lw = line_width.max(1.0);
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.set_line_width(lw);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    cr.move_to(first.x, first.y);
    if points.len() == 1 {
        cr.line_to(first.x + 0.1, first.y + 0.1);
    } else {
        for point in &points[1..] {
            cr.line_to(point.x, point.y);
        }
    }

    cr.stroke()
        .map_err(|error| format!("Could not draw freehand stroke: {error}"))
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
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let size = font_size.clamp(8.0, 256.0);
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = FontDescription::new();
    font.set_family("Sans");
    font.set_weight(Weight::Bold);
    font.set_absolute_size(size * f64::from(pango::SCALE));
    layout.set_font_description(Some(&font));
    layout.set_text(text);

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

/// Saves `surface` atomically to `destination` via a sibling temporary file,
/// using GdkPixbuf's writable encoder for `destination`'s extension.
pub fn save_surface_atomic(
    surface: &mut ImageSurface,
    destination: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    if !allow_overwrite && fs::symlink_metadata(destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }

    let format = resolve_writable_format(destination)?;
    surface.flush();

    let width = surface.width();
    let height = surface.height();
    let src_stride = surface.stride();
    let (pixels, dst_stride) = {
        let data = surface
            .data()
            .map_err(|error| format!("Could not read Cairo surface pixels: {error}"))?;
        cairo_argb32_to_pixbuf_bytes(&data, width, height, src_stride, format.supports_alpha)?
    };

    let bytes = gtk::glib::Bytes::from_owned(pixels);
    let pixbuf = Pixbuf::from_bytes(
        &bytes,
        Colorspace::Rgb,
        format.supports_alpha,
        8,
        width,
        height,
        dst_stride,
    );

    let temp_path = temporary_save_path(destination)?;
    let mut temp_guard = TempSaveGuard::new(temp_path.clone());

    let options: &[(&str, &str)] = if format.format_name == "jpeg" {
        &[("quality", "92")]
    } else {
        &[]
    };

    pixbuf
        .savev(&temp_path, &format.format_name, options)
        .map_err(|error| format!("Could not save image as {}: {error}", format.format_name))?;

    if let Ok(file) = fs::File::open(&temp_path) {
        if let Err(error) = file.sync_all() {
            warn!(path = %temp_path.display(), %error, "Could not fsync temporary edited image");
        }
    }

    commit_temporary_save(&temp_path, destination, allow_overwrite)?;
    temp_guard.disarm();
    info!(
        destination = %destination.display(),
        format = %format.format_name,
        width,
        height,
        "Saved edited image"
    );
    Ok(())
}

/// Converts native-endian premultiplied Cairo `ARgb32` pixels into
/// un-premultiplied `RGBA` (when `with_alpha` is true) or opaque `RGB`
/// composited over white (when `with_alpha` is false, e.g. for JPEG/BMP).
pub(crate) fn cairo_argb32_to_pixbuf_bytes(
    source: &[u8],
    width: i32,
    height: i32,
    src_stride: i32,
    with_alpha: bool,
) -> Result<(Vec<u8>, i32), String> {
    if width <= 0 || height <= 0 {
        return Err("Cannot save an image with non-positive dimensions.".to_string());
    }

    let width = usize::try_from(width)
        .map_err(|_| "Image width is invalid for saving.".to_string())?;
    let height = usize::try_from(height)
        .map_err(|_| "Image height is invalid for saving.".to_string())?;
    let src_stride = usize::try_from(src_stride)
        .map_err(|_| "Cairo surface stride is invalid.".to_string())?;
    let src_row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "Image row is too large.".to_string())?;
    let src_required = src_stride
        .checked_mul(height - 1)
        .and_then(|bytes| bytes.checked_add(src_row_bytes))
        .ok_or_else(|| "Image pixel buffer is too large.".to_string())?;
    if src_stride < src_row_bytes || source.len() < src_required {
        return Err("Cairo surface pixel buffer is truncated.".to_string());
    }

    let dst_channels = if with_alpha { 4 } else { 3 };
    let dst_stride = width
        .checked_mul(dst_channels)
        .ok_or_else(|| "Output image row is too large.".to_string())?;
    let dst_len = dst_stride
        .checked_mul(height)
        .ok_or_else(|| "Output image buffer is too large.".to_string())?;
    let mut dst = Vec::new();
    dst.try_reserve_exact(dst_len)
        .map_err(|_| "Not enough memory to save the edited image.".to_string())?;
    dst.resize(dst_len, 0u8);

    for y in 0..height {
        let src_row = &source[y * src_stride..y * src_stride + src_row_bytes];
        let dst_row = &mut dst[y * dst_stride..(y + 1) * dst_stride];
        for x in 0..width {
            let pixel = u32::from_ne_bytes([
                src_row[x * 4],
                src_row[x * 4 + 1],
                src_row[x * 4 + 2],
                src_row[x * 4 + 3],
            ]);
            let a = ((pixel >> 24) & 0xff) as u8;
            let r = ((pixel >> 16) & 0xff) as u8;
            let g = ((pixel >> 8) & 0xff) as u8;
            let b = (pixel & 0xff) as u8;

            if with_alpha {
                let out = &mut dst_row[x * 4..x * 4 + 4];
                out[0] = unpremultiply_channel(r, a);
                out[1] = unpremultiply_channel(g, a);
                out[2] = unpremultiply_channel(b, a);
                out[3] = a;
            } else {
                // Composite premultiplied pixel over opaque white for formats
                // without alpha (JPEG/BMP).
                let out = &mut dst_row[x * 3..x * 3 + 3];
                let bg = 255u8.saturating_sub(a);
                out[0] = r.saturating_add(bg);
                out[1] = g.saturating_add(bg);
                out[2] = b.saturating_add(bg);
            }
        }
    }

    let dst_stride = i32::try_from(dst_stride)
        .map_err(|_| "Output image row stride exceeds GdkPixbuf limits.".to_string())?;
    Ok((dst, dst_stride))
}

fn unpremultiply_channel(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else if alpha == 255 {
        channel
    } else {
        ((u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha)).min(255) as u8
    }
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

struct TempSaveGuard {
    path: PathBuf,
    armed: bool,
}

impl TempSaveGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempSaveGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            if let Err(error) = fs::remove_file(&self.path) {
                warn!(path = %self.path.display(), %error, "Could not remove temporary edited image");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_operation_in_place, cairo_argb32_to_pixbuf_bytes, draw_text, load_original_surface,
        render_operations, resolve_writable_format, sample_surface_color, save_surface_atomic,
    };
    use crate::image::edit_model::{CanvasPoint, CropRect, EditColor, EditOp};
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
    fn converts_cairo_argb32_to_rgba_and_rgb_safely() {
        // Premultiplied ARGB32 for R=200, G=100, B=50, A=128 -> A=128, R=100, G=50, B=25
        let pixel: u32 = (128 << 24) | (100 << 16) | (50 << 8) | 25;
        let src = pixel.to_ne_bytes();
        let (rgba, stride) =
            cairo_argb32_to_pixbuf_bytes(&src, 1, 1, 4, true).expect("convert to rgba");
        assert_eq!(stride, 4);
        assert_eq!(rgba[3], 128);
        assert!((i16::from(rgba[0]) - 200).abs() <= 2);
        assert!((i16::from(rgba[1]) - 100).abs() <= 2);
        assert!((i16::from(rgba[2]) - 50).abs() <= 2);

        let (rgb, rgb_stride) =
            cairo_argb32_to_pixbuf_bytes(&src, 1, 1, 4, false).expect("convert to rgb");
        assert_eq!(rgb_stride, 3);
        // Composited over white (bg = 127): (100+127, 50+127, 25+127)
        assert_eq!(rgb, vec![227, 177, 152]);
    }

    #[test]
    fn samples_exact_pixel_color_and_rejects_out_of_bounds() {
        let mut surface = ImageSurface::create(Format::ARgb32, 16, 16).expect("create surface");
        {
            let cr = Context::new(&surface).expect("context");
            cr.set_source_rgb(0x42 as f64 / 255.0, 0x99 as f64 / 255.0, 0xE1 as f64 / 255.0);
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
        assert!(
            !apply_operation_in_place(&surface, &EditOp::Rotate90Cw).expect("rotate check")
        );
        assert!(
            apply_operation_in_place(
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
            .expect("rect in place")
        );
    }

    #[test]
    fn draws_unicode_and_multiline_text_via_pango() {
        let mut surface = ImageSurface::create(Format::ARgb32, 240, 120).expect("create surface");
        {
            let cr = Context::new(&surface).expect("context");
            draw_text(&cr, 12.0, 36.0, "Merhaba ğüşiöç\nSatır 2", EditColor::WHITE, 20.0)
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
                points: vec![CanvasPoint::new(5.0, 5.0), CanvasPoint::new(15.0, 25.0)],
                color: EditColor::GREEN,
                line_width: 2.0,
            },
            EditOp::Text {
                position: CanvasPoint::new(4.0, 35.0),
                text: "Hello".to_string(),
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
