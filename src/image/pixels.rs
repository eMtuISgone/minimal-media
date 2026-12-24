//! Pixel conversions shared by the viewer, clipboard and editor.

mod buffer;

#[cfg(all(feature = "image-edit", target_arch = "x86_64"))]
pub(super) use buffer::use_avx2;

#[cfg(all(test, target_arch = "x86_64"))]
pub(super) use buffer::FORCE_PORTABLE;

#[cfg(test)]
pub(super) use buffer::premultiply_channel;
pub(super) use buffer::{convert_pixels, to_cairo_pixels};
#[cfg(feature = "image-edit")]
pub(super) use buffer::{unpremultiply_channel, PackedPixels};
use gtk::gdk_pixbuf::Pixbuf;

pub(super) fn pixbuf_to_cairo(image: &Pixbuf) -> Result<(Vec<u8>, i32), String> {
    let (width, height, stride, channels, alpha) = (
        image.width(),
        image.height(),
        image.rowstride(),
        image.n_channels(),
        image.has_alpha(),
    );
    use gtk::glib::translate::ToGlibPtr;
    let len = image.byte_length();
    // SAFETY: the local pixbuf owns these bytes throughout conversion.
    // No other pixbuf calls or writes occur while the slice is borrowed.
    // Unlike pixels(), read_pixels never detaches immutable decoder memory.
    let source = unsafe {
        let ptr = gtk::gdk_pixbuf::ffi::gdk_pixbuf_read_pixels(image.to_glib_none().0);
        if ptr.is_null() || len > isize::MAX as usize {
            return Err("Invalid decoded pixel buffer.".into());
        }
        std::slice::from_raw_parts(ptr, len)
    };
    to_cairo_pixels(source, width, height, stride, channels, alpha)
}

#[cfg(feature = "image-edit")]
impl PackedPixels {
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
