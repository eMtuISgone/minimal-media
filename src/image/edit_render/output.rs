//! Format discovery, pixel preparation and atomic image encoding.

use crate::atomic_output::TempFileGuard;
use crate::image::edit_model::temporary_save_path;
use crate::image::pixels::PackedPixels;
use crate::library::FileVersion;
use gtk::cairo::ImageSurface;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use tracing::info;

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

// Some systems install extra writable loaders. Keep alpha for unknown
// formats rather than silently flattening a potentially transparent image.
fn supports_alpha(format: &str) -> bool {
    !matches!(
        format,
        "jpeg" | "bmp" | "pnm" | "ppm" | "pgm" | "pbm" | "xbm"
    )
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
        let supports_alpha = supports_alpha(&format_name);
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

/// Saves `surface` atomically to `destination` via a sibling temporary file,
/// using GdkPixbuf's writable encoder for `destination`'s extension.
pub fn save_surface_atomic(
    surface: &mut ImageSurface,
    destination: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    let expected = if allow_overwrite {
        FileVersion::destination(destination)?
    } else {
        None
    };
    let format = resolve_writable_format(destination)?;
    let mut output = PackedPixels::new(surface.width(), surface.height(), format.supports_alpha)?;
    output.read_strip(surface, surface.height() as usize)?;
    encode(output, format, destination, expected).map(|_| ())
}

/// Only plain pixels and format metadata cross the worker boundary.
pub(in crate::image) fn encode(
    output: PackedPixels,
    format: WritableImageFormat,
    destination: &Path,
    expected: Option<FileVersion>,
) -> Result<Option<FileVersion>, String> {
    if expected.is_none() && fs::symlink_metadata(destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }
    let PackedPixels {
        width,
        height,
        stride: dst_stride,
        bytes: pixels,
        ..
    } = output;
    if pixels.len() != dst_stride as usize * height as usize {
        return Err("Incomplete image data.".into());
    }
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
    let mut temp_guard = TempFileGuard::reserve(&temp_path)?;

    let options: &[(&str, &str)] = if format.format_name == "jpeg" {
        &[("quality", "92")]
    } else {
        &[]
    };

    pixbuf
        .savev(&temp_path, &format.format_name, options)
        .map_err(|error| format!("Could not save image as {}: {error}", format.format_name))?;

    // Keep a handle to the file we wrote. A later GTK callback must never
    // adopt a different writer's replacement as the editor's source.
    let written = fs::File::open(&temp_path).map_err(|e| e.to_string())?;
    crate::atomic_output::commit_if(&temp_path, destination, expected, || Ok(()))?;
    temp_guard.disarm();
    info!(
        destination = %destination.display(),
        format = %format.format_name,
        width,
        height,
        "Saved edited image"
    );
    Ok(written
        .metadata()
        .ok()
        .and_then(|meta| FileVersion::from_metadata(&meta).ok()))
}

#[cfg(test)]
mod tests {
    use super::supports_alpha;

    #[test]
    fn select_channels_for_writable_loaders() {
        for format in ["jpeg", "bmp", "pnm", "ppm", "pgm", "pbm", "xbm"] {
            assert!(!supports_alpha(format));
        }
        for format in ["png", "tiff", "webp", "custom"] {
            assert!(supports_alpha(format));
        }
    }
}
