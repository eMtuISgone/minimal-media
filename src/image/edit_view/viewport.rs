//! Cache only the scaled background. Strokes, handles and cursor stay live.
use gtk::cairo::{Context, Filter, Format, ImageSurface};

#[derive(PartialEq, Clone, Copy)]
pub(super) struct Viewport {
    pub revision: u64,
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    pub zoom: f64,
    pub x: f64,
    pub y: f64,
}

impl Viewport {
    pub fn background(
        self,
        image: &ImageSurface,
        cache: &mut Option<(Self, ImageSurface)>,
    ) -> Option<ImageSurface> {
        if let Some((key, surface)) = cache {
            if *key == self {
                return Some(surface.clone());
            }
        }
        *cache = None;
        let w = self.width.checked_mul(self.scale)?;
        let h = self.height.checked_mul(self.scale)?;
        // Avoid extra storage for cheap upscales or very large displays.
        if self.zoom * f64::from(self.scale) >= 0.75
            || i64::from(w) * i64::from(h) > 3 * 1024 * 1024
        {
            return None;
        }
        let surface = ImageSurface::create(Format::ARgb32, w, h).ok()?;
        surface.set_device_scale(self.scale.into(), self.scale.into());
        let cr = Context::new(&surface).ok()?;
        cr.translate(self.x, self.y);
        cr.scale(self.zoom, self.zoom);
        cr.translate(
            -f64::from(image.width()) / 2.,
            -f64::from(image.height()) / 2.,
        );
        cr.set_source_surface(image, 0., 0.).ok()?;
        cr.source().set_filter(Filter::Good);
        cr.paint().ok()?;
        *cache = Some((self, surface.clone()));
        Some(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn viewport_reuses_only_identical_frames_and_limits_pixels() {
        let original = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
        let mut cache = None;
        let mut key = Viewport {
            revision: 0,
            width: 50,
            height: 50,
            scale: 1,
            zoom: 0.5,
            x: 25.,
            y: 25.,
        };
        let frame = key.background(&original, &mut cache).unwrap();
        let id = frame.to_raw_none();
        assert_eq!(
            id,
            key.background(&original, &mut cache).unwrap().to_raw_none()
        );
        key.revision += 1;
        assert_ne!(
            id,
            key.background(&original, &mut cache).unwrap().to_raw_none()
        );
        key.width = i32::MAX;
        assert!(key.background(&original, &mut cache).is_none());
        assert!(cache.is_none());
    }
}
