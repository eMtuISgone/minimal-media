//! Pixel conversions shared by the viewer, clipboard and editor.

use gtk::gdk_pixbuf::Pixbuf;

pub(super) fn pixbuf_to_cairo(image: &Pixbuf) -> Result<(Vec<u8>, i32), String> {
    let (width, height, stride, channels, alpha) = (
        image.width(),
        image.height(),
        image.rowstride(),
        image.n_channels(),
        image.has_alpha(),
    );
    // SAFETY: callers own the local pixbuf. No pixbuf method is called
    // while the borrowed pixel slice is being converted.
    let source = unsafe { image.pixels() };
    to_cairo_pixels(source, width, height, stride, channels, alpha)
}

pub(crate) fn to_cairo_pixels(
    source: &[u8],
    width: i32,
    height: i32,
    source_stride: i32,
    channels: i32,
    has_alpha: bool,
) -> Result<(Vec<u8>, i32), String> {
    if width <= 0 || height <= 0 || !(channels == 3 || channels == 4) {
        return Err("The decoder returned invalid pixel dimensions or channel count.".to_string());
    }

    let width = usize::try_from(width)
        .map_err(|_| "The decoder returned an invalid image width.".to_string())?;
    let height = usize::try_from(height)
        .map_err(|_| "The decoder returned an invalid image height.".to_string())?;
    let source_stride = usize::try_from(source_stride)
        .map_err(|_| "The decoder returned an invalid row stride.".to_string())?;
    let channels = channels as usize;
    let source_row_bytes = width
        .checked_mul(channels)
        .ok_or_else(|| "Image row is too large.".to_string())?;
    // GdkPixbuf may omit trailing padding after the final row. Require only
    // (height - 1) full strides plus the actual pixel bytes in the last row.
    let source_required = source_stride
        .checked_mul(height - 1)
        .and_then(|bytes| bytes.checked_add(source_row_bytes))
        .ok_or_else(|| "Image pixel buffer is too large.".to_string())?;
    if source_stride < source_row_bytes || source.len() < source_required {
        return Err("The decoder returned a truncated pixel buffer.".to_string());
    }

    let destination_stride = width
        .checked_mul(4)
        .ok_or_else(|| "Image row is too large.".to_string())?;
    let destination_len = destination_stride
        .checked_mul(height)
        .ok_or_else(|| "Image pixel buffer is too large.".to_string())?;
    let mut destination = Vec::new();
    destination
        .try_reserve_exact(destination_len)
        .map_err(|_| "Not enough memory for the decoded image.".to_string())?;
    destination.resize(destination_len, 0u8);

    for y in 0..height {
        let src_row = &source[y * source_stride..y * source_stride + source_row_bytes];
        let dst_row = &mut destination[y * destination_stride..(y + 1) * destination_stride];
        let output = dst_row.as_chunks_mut::<4>().0;
        if channels == 3 {
            for (&[r, g, b], dst) in src_row.as_chunks::<3>().0.iter().zip(output) {
                *dst = [b, g, r, 255];
            }
        } else {
            for (&[r, g, b, a], dst) in src_row.as_chunks::<4>().0.iter().zip(output) {
                *dst = if has_alpha {
                    [
                        premultiply_channel(b, a),
                        premultiply_channel(g, a),
                        premultiply_channel(r, a),
                        a,
                    ]
                } else {
                    [b, g, r, 255]
                };
            }
        }
    }

    let destination_stride = i32::try_from(destination_stride)
        .map_err(|_| "Image row stride exceeds Cairo limits.".to_string())?;
    Ok((destination, destination_stride))
}

pub(super) fn premultiply_channel(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

/// One tightly packed output buffer. Pixels are appended in strips so a
/// large save can yield to GTK without holding a surface borrow.
pub(super) struct PackedPixels {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub bytes: Vec<u8>,
    alpha: bool,
}

impl PackedPixels {
    pub fn new(width: i32, height: i32, alpha: bool) -> Result<Self, String> {
        if width <= 0 || height <= 0 {
            return Err("Invalid image dimensions.".into());
        }
        let stride = width
            .checked_mul(if alpha { 4 } else { 3 })
            .ok_or("Output row too wide.")?;
        let size = (stride as usize)
            .checked_mul(height as usize)
            .ok_or("Output too large.")?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| "Not enough memory for image pixels.")?;
        Ok(Self {
            width,
            height,
            stride,
            bytes,
            alpha,
        })
    }

    pub fn append(&mut self, source: &[u8], stride: i32, rows: usize) -> Result<(), String> {
        let stride = usize::try_from(stride).map_err(|_| "Invalid Cairo stride.")?;
        let row_bytes = (self.width as usize)
            .checked_mul(4)
            .ok_or("Image row too wide.")?;
        let remaining = self.height as usize - self.bytes.len() / self.stride as usize;
        if stride < row_bytes
            || rows > remaining
            || rows == 0
            || (rows - 1)
                .checked_mul(stride)
                .and_then(|n| n.checked_add(row_bytes))
                .is_none_or(|n| n > source.len())
        {
            return Err("Invalid or truncated Cairo pixel buffer.".into());
        }
        for row in source.chunks(stride).take(rows) {
            for pixel in row[..row_bytes].as_chunks::<4>().0 {
                let [a, r, g, b] = u32::from_ne_bytes(*pixel).to_be_bytes();
                if self.alpha {
                    self.bytes.extend_from_slice(&[
                        unpremultiply_channel(r, a),
                        unpremultiply_channel(g, a),
                        unpremultiply_channel(b, a),
                        a,
                    ]);
                } else {
                    // JPEG and BMP composite premultiplied channels over white.
                    let bg = 255 - a;
                    self.bytes.extend_from_slice(&[
                        r.saturating_add(bg),
                        g.saturating_add(bg),
                        b.saturating_add(bg),
                    ]);
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "image-edit")]
    pub fn read_strip(
        &mut self,
        surface: &gtk::cairo::ImageSurface,
        rows: usize,
    ) -> Result<(), String> {
        let first = self.bytes.len() / self.stride as usize;
        let stride = surface.stride();
        let mut result = Ok(());
        surface
            .with_data(|data| {
                result = self.append(&data[first * stride as usize..], stride, rows);
            })
            .map_err(|err| format!("Could not read image pixels: {err}"))?;
        result
    }
}

pub(super) fn convert_pixels(
    source: &[u8],
    width: i32,
    height: i32,
    stride: i32,
    alpha: bool,
) -> Result<(Vec<u8>, i32), String> {
    let mut output = PackedPixels::new(width, height, alpha)?;
    output.append(source, stride, height as usize)?;
    Ok((output.bytes, output.stride))
}

pub(super) fn unpremultiply_channel(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else if alpha == 255 {
        channel
    } else {
        ((u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha)).min(255) as u8
    }
}

#[cfg(all(test, feature = "image-edit"))]
mod tests {
    use super::*;
    use gtk::cairo::{Format, ImageSurface};

    #[test]
    fn strips_preserve_row_order_and_ignore_padding() {
        let mut data = vec![0; 24];
        data[..4].copy_from_slice(&0xffff0000u32.to_ne_bytes());
        data[8..12].copy_from_slice(&0xff00ff00u32.to_ne_bytes());
        data[16..20].copy_from_slice(&0xff0000ffu32.to_ne_bytes());
        let surface = ImageSurface::create_for_data(data, Format::ARgb32, 1, 3, 8).unwrap();
        let mut pixels = PackedPixels::new(1, 3, false).unwrap();
        pixels.read_strip(&surface, 2).unwrap();
        pixels.read_strip(&surface, 1).unwrap();
        assert_eq!(pixels.bytes, [255, 0, 0, 0, 255, 0, 0, 0, 255]);
        assert!(pixels.read_strip(&surface, 1).is_err());
    }
}
