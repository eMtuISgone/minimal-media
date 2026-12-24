//! Decode previews and full-size images on the viewer worker.

use std::ffi::OsStr;
use std::path::Path;

use gtk::gdk_pixbuf::{InterpType, Pixbuf};

use super::{DecodeRequest, RawImage, PREVIEW_MAX_HEIGHT, PREVIEW_MAX_WIDTH};
use crate::image::pixels::pixbuf_to_cairo;

// Keep the original bilinear path for smaller photographs.
const LARGE_JPEG_PIXELS: i64 = 12_000_000;

fn jpeg_preview_source(path: &Path, bounds: Option<(i32, i32)>) -> Option<(i32, i32, i32)> {
    let (max_w, max_h) = bounds?;
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("jpg") && !ext.eq_ignore_ascii_case("jpeg") {
        return None;
    }
    let (format, w, h) = Pixbuf::file_info(path)?;
    if format.name().as_deref() != Some("jpeg") {
        return None;
    }
    preview_source(w, h, max_w.max(max_h))
}

fn preview_source(w: i32, h: i32, edge: i32) -> Option<(i32, i32, i32)> {
    if i64::from(w) * i64::from(h) < LARGE_JPEG_PIXELS || w.max(h) <= edge {
        return None;
    }
    Some((w, h, edge))
}

fn load_raster(request: &DecodeRequest) -> Result<(Pixbuf, i32, i32), String> {
    // A square bound keeps enough detail for either EXIF orientation.
    let scaled = jpeg_preview_source(&request.path, request.max_size).and_then(|(w, h, edge)| {
        Pixbuf::from_file_at_scale(&request.path, edge, edge, true)
            .ok()
            .map(|image| (image, w, h))
    });
    let (image, w, h) = match scaled {
        Some(result) => result,
        None => {
            let image = Pixbuf::from_file(&request.path).map_err(|e| e.to_string())?;
            let (w, h) = (image.width(), image.height());
            (image, w, h)
        }
    };
    let swap = matches!(
        image.option("orientation").as_deref(),
        Some("5" | "6" | "7" | "8")
    );
    let (w, h) = if swap { (h, w) } else { (w, h) };
    Ok((image, w, h))
}

fn fit_preview(image: Pixbuf, bounds: Option<(i32, i32)>) -> Result<Pixbuf, String> {
    let Some((max_w, max_h)) = bounds else {
        return Ok(image);
    };
    let (w, h) = (image.width(), image.height());
    if w <= max_w && h <= max_h {
        return Ok(image);
    }
    let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
    let scaled = |n| ((f64::from(n) * scale).round() as i32).max(1);
    image
        .scale_simple(scaled(w), scaled(h), InterpType::Bilinear)
        .ok_or_else(|| "Could not scale image preview.".to_string())
}

// A preview already paid for a full WebP decode. Keep just that worker-local
// pixbuf briefly for an immediate edit or zoom. Never pin speculative images.
pub(super) struct Native {
    pub generation: u64,
    pub expires: std::time::Instant,
    modified: std::time::SystemTime,
    path: std::path::PathBuf,
    image: Pixbuf,
}

impl Native {
    pub fn matches(&self, request: &DecodeRequest) -> bool {
        self.generation == request.generation
            && self.path == request.path
            && request.max_size.is_none()
            && self.expires > std::time::Instant::now()
            && self.path.metadata().and_then(|m| m.modified()).ok() == Some(self.modified)
    }
}

pub(super) fn decode_image(
    request: &DecodeRequest,
    cancelled: impl Fn() -> bool,
    native: &mut Option<Native>,
) -> Result<Option<RawImage>, String> {
    let svg = request
        .path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    let (target, original_width, original_height) =
        if native.as_ref().is_some_and(|n| n.matches(request)) {
            let image = native.take().ok_or("Missing native surface")?.image;
            let (w, h) = (image.width(), image.height());
            (image, w, h)
        } else if svg && request.max_size.is_some() {
            let (w, h) = request
                .max_size
                .unwrap_or((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT));
            let image =
                Pixbuf::from_file_at_scale(&request.path, w, h, true).map_err(|e| e.to_string())?;
            let (w, h) = (image.width(), image.height());
            (image, w, h)
        } else {
            let candidate = cfg!(feature = "image-edit")
                && request.max_size.is_some()
                && !request.is_prefetch
                && request
                    .path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("webp"));
            let modified = if candidate {
                request.path.metadata().and_then(|m| m.modified()).ok()
            } else {
                None
            };
            let (image, w, h) = load_raster(request)?;
            if cancelled() {
                return Ok(None);
            }
            let oriented = image.apply_embedded_orientation().unwrap_or(image);
            let keep = request.max_size.is_some_and(|(mw, mh)| w > mw || h > mh)
                && (oriented.width(), oriented.height()) == (w, h)
                && oriented.byte_length() <= 48 * 1024 * 1024;
            let preview = fit_preview(oriented.clone(), request.max_size)?;
            if let Some(modified) = modified.filter(|_| keep && !cancelled()) {
                *native = Some(Native {
                    modified,
                    generation: request.generation,
                    path: request.path.clone(),
                    image: oriented,
                    expires: std::time::Instant::now() + std::time::Duration::from_millis(1200),
                });
            }
            (preview, w, h)
        };
    if cancelled() {
        return Ok(None);
    }
    let (width, height) = (target.width(), target.height());
    let (pixels, stride) = pixbuf_to_cairo(&target)?;
    Ok(Some(RawImage {
        path: request.path.clone(),
        width,
        height,
        stride,
        pixels,
        original_width,
        original_height,
        is_full_res: width == original_width && height == original_height,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "image-edit")]
    #[test]
    fn reuse_requires_current_unexpired_native_pixels() {
        let path = std::path::PathBuf::from("Cargo.toml");
        let mut request = DecodeRequest {
            path: path.clone(),
            generation: 1,
            max_size: None,
            is_prefetch: false,
        };
        let mut native = Native {
            modified: path.metadata().unwrap().modified().unwrap(),
            path,
            generation: 1,
            expires: std::time::Instant::now() + std::time::Duration::from_secs(10),
            image: Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 2, 2).unwrap(),
        };
        assert!(native.matches(&request));
        request.generation = 2;
        assert!(!native.matches(&request));
        request.generation = 1;
        request.max_size = Some((1, 1));
        assert!(!native.matches(&request));
        request.max_size = None;
        request.path = std::path::PathBuf::from("Cargo.lock");
        assert!(!native.matches(&request));
        request.path = native.path.clone();
        let last_modified = native.modified;
        native.modified = std::time::SystemTime::UNIX_EPOCH;
        assert!(!native.matches(&request));
        native.modified = last_modified;
        native.expires = std::time::Instant::now();
        assert!(!native.matches(&request));
    }

    #[test]
    fn scaled_preview_starts_at_twelve_megapixels_and_never_upscales() {
        assert_eq!(preview_source(3999, 3000, 2560), None);
        assert_eq!(preview_source(4000, 3000, 2560), Some((4000, 3000, 2560)));
        assert_eq!(preview_source(3000, 4000, 4096), None);
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod benchmark;
