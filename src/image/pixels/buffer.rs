//! GTK-independent conversions shared with the performance harness.

#[cfg(target_arch = "x86_64")]
pub(crate) fn use_avx2() -> bool {
    #[cfg(test)]
    if FORCE_PORTABLE.get() {
        return false;
    }
    std::is_x86_feature_detected!("avx2")
}

pub(crate) fn to_cairo_pixels(
    source: &[u8],
    width: i32,
    height: i32,
    source_stride: i32,
    channels: i32,
    has_alpha: bool,
) -> Result<(Vec<u8>, i32), String> {
    #[cfg(target_arch = "x86_64")]
    if use_avx2() {
        // SAFETY: the runtime check includes OS support for the AVX register state.
        return unsafe { avx2(source, width, height, source_stride, channels, has_alpha) };
    }
    portable(source, width, height, source_stride, channels, has_alpha)
}

// Keep the exact same checked loops for both targets. LLVM can vectorize the
// inlined body for AVX2 without requiring that instruction set in the binary.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn avx2(
    source: &[u8],
    width: i32,
    height: i32,
    source_stride: i32,
    channels: i32,
    has_alpha: bool,
) -> Result<(Vec<u8>, i32), String> {
    portable(source, width, height, source_stride, channels, has_alpha)
}

#[cfg(all(test, target_arch = "x86_64"))]
thread_local! {
    pub(crate) static FORCE_PORTABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline(always)]
fn portable(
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

pub(crate) fn premultiply_channel(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

/// One tightly packed output buffer. Pixels are appended in strips so a
/// large save can yield to GTK without holding a surface borrow.
pub(crate) struct PackedPixels {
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
        #[cfg(target_arch = "x86_64")]
        if use_avx2() {
            if self.alpha {
                // SAFETY: the same runtime feature check guards both paths.
                unsafe { append_rgba(source, stride, row_bytes, rows, &mut self.bytes) };
                return Ok(());
            }
            let first = self.bytes.len();
            self.bytes.resize(first + rows * self.stride as usize, 0);
            // SAFETY: AVX2 was checked above. Both slices are bounded by the
            // validated row count and the allocation made by PackedPixels::new.
            unsafe {
                pack_rgb(source, stride, row_bytes, &mut self.bytes[first..]);
            }
            return Ok(());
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
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn pack_rgb(source: &[u8], stride: usize, row_bytes: usize, output: &mut [u8]) {
    let out_stride = row_bytes / 4 * 3;
    for (src, dst) in source
        .chunks(stride)
        .zip(output.chunks_exact_mut(out_stride))
    {
        let pixels = src[..row_bytes].as_chunks::<4>().0;
        for (&[b, g, r, a], out) in pixels.iter().zip(dst.as_chunks_mut::<3>().0) {
            let bg = 255 - a;
            *out = [
                r.saturating_add(bg),
                g.saturating_add(bg),
                b.saturating_add(bg),
            ];
        }
    }
}

// ceil(2^24 / a) introduces an error below 65280 / 2^24 < 1/255,
// so truncation gives the same quotient for every possible numerator.
// Entry zero maps fully transparent pixels to black.
#[cfg(target_arch = "x86_64")]
const RECIPROCAL: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 1;
    while i < 256 {
        table[i] = (1u32 << 24).div_ceil(i as u32);
        i += 1;
    }
    table
};

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn straight(channel: u8, alpha: u8) -> u8 {
    let n = u32::from(channel.min(alpha)) * 255 + u32::from(alpha) / 2;
    ((n * RECIPROCAL[alpha as usize]) >> 24) as u8
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn append_rgba(source: &[u8], stride: usize, row_bytes: usize, rows: usize, out: &mut Vec<u8>) {
    // Append entire blocks to the pre-reserved buffer without zeroing a frame.
    let mut packed = [[0u8; 4]; 64];
    for src in source.chunks(stride).take(rows) {
        for block in src[..row_bytes].as_chunks::<4>().0.chunks(64) {
            let dst = &mut packed[..block.len()];
            if block.iter().fold(255, |mask, p| mask & p[3]) == 255 {
                for (&[b, g, r, _], pixel) in block.iter().zip(dst.iter_mut()) {
                    *pixel = [r, g, b, 255];
                }
            } else {
                for (&[b, g, r, a], pixel) in block.iter().zip(dst.iter_mut()) {
                    *pixel = [straight(r, a), straight(g, a), straight(b, a), a];
                }
            }
            out.extend_from_slice(dst.as_flattened());
        }
    }
}

pub(crate) fn convert_pixels(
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

pub(crate) fn unpremultiply_channel(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else if alpha == 255 {
        channel
    } else {
        ((u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha)).min(255) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn output_strips_match_portable_for_opaque_and_mixed_pixels() {
        for width in [1, 31, 32, 33, 67, 257] {
            let stride = width * 4 + 3;
            let mut bytes = vec![255; (stride * 3 - 3) as usize];
            for (i, b) in bytes[stride as usize..].iter_mut().enumerate() {
                *b = (i * 37 + i / 5) as u8;
            }
            for alpha in [false, true] {
                FORCE_PORTABLE.set(true);
                let (expected, _) = convert_pixels(&bytes, width, 3, stride, alpha).unwrap();
                FORCE_PORTABLE.set(false);
                let mut packed = PackedPixels::new(width, 3, alpha).unwrap();
                packed.append(&bytes, stride, 1).unwrap();
                packed.append(&bytes[stride as usize..], stride, 2).unwrap();
                assert_eq!(packed.bytes, expected);
            }
        }
    }

    #[test]
    fn runtime_conversion_matches_portable_with_padding_and_tails() {
        for (channels, alpha) in [(3, false), (4, false), (4, true)] {
            for width in (1..=67).chain([257, 1919]) {
                let stride = channels * width + 5;
                // Deliberately misalign the start and omit final-row padding.
                let bytes: Vec<u8> = (0..stride * 5 - 4)
                    .map(|i| (i * 53 + i / 7) as u8)
                    .collect();
                let src = &bytes[1..];
                let expected = portable(src, width, 5, stride, channels, alpha).unwrap();
                assert_eq!(
                    to_cairo_pixels(src, width, 5, stride, channels, alpha).unwrap(),
                    expected
                );
                assert!(to_cairo_pixels(&src[1..], width, 5, stride, channels, alpha).is_err());
            }
        }
    }

    #[test]
    fn all_alpha_and_channel_pairs_round_identically() {
        let mut src = Vec::new();
        let mut expected = Vec::new();
        for a in 0..=255u8 {
            for c in 0..=255u8 {
                #[cfg(target_arch = "x86_64")]
                assert_eq!(straight(c, a), unpremultiply_channel(c, a));
                src.extend([c, 255 - c, 255, a]);
                let scale = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
                expected.extend([a, scale(255 - c), scale(c), a]);
            }
        }
        assert_eq!(
            to_cairo_pixels(&src, 256, 256, 1024, 4, true).unwrap().0,
            expected
        );
    }
}
