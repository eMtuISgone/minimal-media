//! Asynchronous image viewer widget with preview/full-resolution decoding,
//! bounded LRU cache, pointer-centered zoom, drag pan, and rotation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use gtk::cairo::{Context, Filter, Format, ImageSurface};
use gtk::gdk_pixbuf::{InterpType, Pixbuf};
use gtk::glib::SourceId;
use gtk::prelude::*;
use gtk::{DrawingArea, Label, Overlay};
use tracing::{debug, warn};

const PREVIEW_MAX_WIDTH: i32 = 2560;
const PREVIEW_MAX_HEIGHT: i32 = 1440;
const CACHE_CAPACITY: usize = 3;
const MIN_ZOOM_FLOOR: f64 = 0.01;
const MAX_ZOOM: f64 = 16.0;
const FULL_RESOLUTION_ZOOM_THRESHOLD: f64 = 1.05;
const POLL_INTERVAL: Duration = Duration::from_millis(16);

struct DecodeRequest {
    path: PathBuf,
    max_size: Option<(i32, i32)>,
    generation: u64,
    is_prefetch: bool,
}

struct RawImage {
    path: PathBuf,
    width: i32,
    height: i32,
    stride: i32,
    pixels: Vec<u8>,
    original_width: i32,
    original_height: i32,
    is_full_res: bool,
}

struct DecodeResponse {
    path: PathBuf,
    generation: u64,
    is_prefetch: bool,
    result: Result<RawImage, String>,
}

struct CachedImage {
    path: PathBuf,
    surface: ImageSurface,
    original_width: i32,
    original_height: i32,
    is_full_res: bool,
}

struct ViewState {
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    rotation: i32,
    drag_start_pan: Option<(f64, f64)>,
    pointer_pos: Option<(f64, f64)>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            zoom: 0.0,
            pan_x: 0.0,
            pan_y: 0.0,
            rotation: 0,
            drag_start_pan: None,
            pointer_pos: None,
        }
    }
}

struct ImageViewerInner {
    overlay: Overlay,
    area: DrawingArea,
    status: Label,
    current_path: RefCell<Option<PathBuf>>,
    current_image: RefCell<Option<CachedImage>>,
    cache: RefCell<VecDeque<CachedImage>>,
    view: RefCell<ViewState>,
    generation: Cell<u64>,
    in_flight: Cell<usize>,
    full_res_requested_for: RefCell<Option<PathBuf>>,
    request_tx: Sender<DecodeRequest>,
    response_rx: RefCell<Receiver<DecodeResponse>>,
    poll_source: RefCell<Option<SourceId>>,
}

/// Interactive image viewer widget backed by a single background decode worker.
#[derive(Clone)]
pub struct ImageViewer {
    inner: Rc<ImageViewerInner>,
}

impl ImageViewer {
    pub fn new() -> Self {
        let overlay = Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);

        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.add_css_class("image-canvas");
        overlay.set_child(Some(&area));

        let status = Label::new(Some("Open an image, audio, or video file to begin."));
        status.add_css_class("viewer-status");
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_wrap(true);
        overlay.add_overlay(&status);

        let (request_tx, request_rx) = mpsc::channel::<DecodeRequest>();
        let (response_tx, response_rx) = mpsc::channel::<DecodeResponse>();

        if let Err(error) = thread::Builder::new()
            .name("image-decode-worker".to_string())
            .spawn(move || decode_worker(request_rx, response_tx))
        {
            warn!(%error, "Could not spawn image decode worker thread");
        }

        let inner = Rc::new(ImageViewerInner {
            overlay,
            area,
            status,
            current_path: RefCell::new(None),
            current_image: RefCell::new(None),
            cache: RefCell::new(VecDeque::with_capacity(CACHE_CAPACITY)),
            view: RefCell::new(ViewState::default()),
            generation: Cell::new(0),
            in_flight: Cell::new(0),
            full_res_requested_for: RefCell::new(None),
            request_tx,
            response_rx: RefCell::new(response_rx),
            poll_source: RefCell::new(None),
        });

        inner.install_drawing();
        inner.install_gestures();

        Self { inner }
    }

    pub fn widget(&self) -> Overlay {
        self.inner.overlay.clone()
    }

    /// Loads `path` into the viewer. Large images decode a preview first; full
    /// resolution is requested only after the user zooms beyond that preview.
    pub fn load(&self, path: PathBuf) {
        let generation = self.inner.generation.get().wrapping_add(1);
        self.inner.generation.set(generation);
        *self.inner.current_path.borrow_mut() = Some(path.clone());
        *self.inner.full_res_requested_for.borrow_mut() = None;

        let pointer_pos = self.inner.view.borrow().pointer_pos;
        if let Some(previous) = self.inner.current_image.borrow_mut().take() {
            if previous.path != path
                && previous.surface.width() <= PREVIEW_MAX_WIDTH
                && previous.surface.height() <= PREVIEW_MAX_HEIGHT
            {
                self.inner.insert_into_cache(previous);
            }
        }
        *self.inner.view.borrow_mut() = ViewState {
            pointer_pos,
            ..ViewState::default()
        };

        if let Some(cached) = self.inner.take_from_cache(&path) {
            *self.inner.current_image.borrow_mut() = Some(cached);
            self.inner.status.set_visible(false);
            self.inner.area.queue_draw();
            return;
        }

        self.inner.status.set_text("Loading image…");
        self.inner.status.set_visible(true);
        self.inner.area.queue_draw();

        self.inner.enqueue_decode(DecodeRequest {
            path,
            max_size: Some((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT)),
            generation,
            is_prefetch: false,
        });
    }

    /// Low-priority prefetch for the immediately next image item.
    pub fn prefetch(&self, path: PathBuf) {
        if self.inner.current_path.borrow().as_ref() == Some(&path)
            || self.inner.is_cached(&path)
        {
            return;
        }

        self.inner.enqueue_decode(DecodeRequest {
            path,
            max_size: Some((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT)),
            generation: self.inner.generation.get(),
            is_prefetch: true,
        });
    }

    pub fn fit(&self) {
        let mut view = self.inner.view.borrow_mut();
        view.zoom = 0.0;
        view.pan_x = 0.0;
        view.pan_y = 0.0;
        drop(view);
        self.inner.area.queue_draw();
    }

    pub fn zoom_in(&self) {
        self.inner.zoom_by(1.25, None);
    }

    pub fn zoom_out(&self) {
        self.inner.zoom_by(1.0 / 1.25, None);
    }

    pub fn rotate_clockwise(&self) {
        let mut view = self.inner.view.borrow_mut();
        view.rotation = (view.rotation + 90) % 360;
        view.zoom = 0.0;
        view.pan_x = 0.0;
        view.pan_y = 0.0;
        drop(view);
        self.inner.area.queue_draw();
    }

    pub fn show_message(&self, message: &str) {
        let generation = self.inner.generation.get().wrapping_add(1);
        self.inner.generation.set(generation);
        *self.inner.current_path.borrow_mut() = None;
        *self.inner.current_image.borrow_mut() = None;
        *self.inner.full_res_requested_for.borrow_mut() = None;
        self.inner.status.set_text(message);
        self.inner.status.set_visible(true);
        self.inner.area.queue_draw();
    }
}

impl Default for ImageViewer {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageViewerInner {
    fn install_drawing(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.area.set_draw_func(move |_area, context, width, height| {
            if let Some(inner) = weak.upgrade() {
                inner.draw(context, width, height);
            }
        });
    }

    fn install_gestures(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(move |_controller, x, y| {
            if let Some(inner) = weak.upgrade() {
                inner.view.borrow_mut().pointer_pos = Some((x, y));
            }
        });
        let weak_leave = Rc::downgrade(self);
        motion.connect_leave(move |_controller| {
            if let Some(inner) = weak_leave.upgrade() {
                inner.view.borrow_mut().pointer_pos = None;
            }
        });
        self.area.add_controller(motion);

        let weak = Rc::downgrade(self);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(move |_controller, _dx, dy| {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            if dy < 0.0 {
                let anchor = inner.view.borrow().pointer_pos;
                inner.zoom_by(1.15, anchor);
                return gtk::glib::Propagation::Stop;
            }
            if dy > 0.0 {
                let anchor = inner.view.borrow().pointer_pos;
                inner.zoom_by(1.0 / 1.15, anchor);
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        self.area.add_controller(scroll);

        let weak = Rc::downgrade(self);
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(move |_gesture, _start_x, _start_y| {
            if let Some(inner) = weak.upgrade() {
                let mut view = inner.view.borrow_mut();
                view.drag_start_pan = Some((view.pan_x, view.pan_y));
            }
        });
        let weak_update = Rc::downgrade(self);
        drag.connect_drag_update(move |_gesture, offset_x, offset_y| {
            if let Some(inner) = weak_update.upgrade() {
                let mut view = inner.view.borrow_mut();
                if let Some((start_x, start_y)) = view.drag_start_pan {
                    view.pan_x = start_x + offset_x;
                    view.pan_y = start_y + offset_y;
                    drop(view);
                    inner.area.queue_draw();
                }
            }
        });
        let weak_end = Rc::downgrade(self);
        drag.connect_drag_end(move |_gesture, _offset_x, _offset_y| {
            if let Some(inner) = weak_end.upgrade() {
                inner.view.borrow_mut().drag_start_pan = None;
                // Re-render once with crisp downsampling after interactive pan ends.
                inner.area.queue_draw();
            }
        });
        self.area.add_controller(drag);
    }

    fn draw(&self, context: &Context, viewport_width: i32, viewport_height: i32) {
        let image_ref = self.current_image.borrow();
        let Some(image) = image_ref.as_ref() else {
            return;
        };

        let view = self.view.borrow();
        let zoom = effective_zoom(
            image.surface.width(),
            image.surface.height(),
            image.original_width,
            image.original_height,
            viewport_width,
            viewport_height,
            &view,
        );

        let cx = f64::from(viewport_width) / 2.0 + view.pan_x;
        let cy = f64::from(viewport_height) / 2.0 + view.pan_y;

        context.save().ok();
        context.translate(cx, cy);
        context.rotate(f64::from(view.rotation).to_radians());
        context.scale(zoom, zoom);
        context.translate(
            -f64::from(image.surface.width()) / 2.0,
            -f64::from(image.surface.height()) / 2.0,
        );
        if context.set_source_surface(&image.surface, 0.0, 0.0).is_ok() {
            // Cairo's default Filter::Good switches to slow CPU box convolution
            // below 0.75 scale. Use SIMD Bilinear while panning so dragging stays
            // smooth at every zoom level, then sharpen with Filter::Good on release.
            let filter = if view.drag_start_pan.is_some() {
                Filter::Bilinear
            } else {
                Filter::Good
            };
            context.source().set_filter(filter);
            let _ = context.paint();
        }
        context.restore().ok();
    }

    fn zoom_by(self: &Rc<Self>, factor: f64, anchor: Option<(f64, f64)>) {
        let (surface_w, surface_h, orig_w, orig_h, path) = {
            let image_ref = self.current_image.borrow();
            let Some(image) = image_ref.as_ref() else {
                return;
            };
            (
                image.surface.width(),
                image.surface.height(),
                image.original_width,
                image.original_height,
                image.path.clone(),
            )
        };

        let viewport_width = self.area.width().max(1);
        let viewport_height = self.area.height().max(1);
        let (pointer_x, pointer_y) = anchor.unwrap_or((
            f64::from(viewport_width) / 2.0,
            f64::from(viewport_height) / 2.0,
        ));

        let mut view = self.view.borrow_mut();
        let old_zoom = effective_zoom(
            surface_w,
            surface_h,
            orig_w,
            orig_h,
            viewport_width,
            viewport_height,
            &view,
        );
        let fit = fit_zoom(
            surface_w,
            surface_h,
            orig_w,
            orig_h,
            viewport_width,
            viewport_height,
            view.rotation,
        );
        let minimum_zoom = minimum_zoom_for_fit(fit);
        let new_zoom = (old_zoom * factor).clamp(minimum_zoom, MAX_ZOOM);
        let offset_x = pointer_x - f64::from(viewport_width) / 2.0 - view.pan_x;
        let offset_y = pointer_y - f64::from(viewport_height) / 2.0 - view.pan_y;
        let ratio = new_zoom / old_zoom;
        view.pan_x += offset_x * (1.0 - ratio);
        view.pan_y += offset_y * (1.0 - ratio);
        view.zoom = new_zoom;
        drop(view);

        self.area.queue_draw();
        self.maybe_request_full_resolution(&path);
    }

    fn maybe_request_full_resolution(self: &Rc<Self>, path: &Path) {
        let should_request = {
            let image_ref = self.current_image.borrow();
            let Some(image) = image_ref.as_ref() else {
                return;
            };
            if image.is_full_res || image.path != path {
                false
            } else {
                let view = self.view.borrow();
                view.zoom >= FULL_RESOLUTION_ZOOM_THRESHOLD
                    && self.full_res_requested_for.borrow().as_deref() != Some(path)
            }
        };

        if should_request {
            *self.full_res_requested_for.borrow_mut() = Some(path.to_path_buf());
            self.enqueue_decode(DecodeRequest {
                path: path.to_path_buf(),
                max_size: None,
                generation: self.generation.get(),
                is_prefetch: false,
            });
        }
    }

    fn enqueue_decode(self: &Rc<Self>, request: DecodeRequest) {
        if self.request_tx.send(request).is_ok() {
            self.in_flight.set(self.in_flight.get() + 1);
            self.ensure_poll_timer();
        }
    }

    fn ensure_poll_timer(self: &Rc<Self>) {
        if self.poll_source.borrow().is_some() {
            return;
        }

        let weak = Rc::downgrade(self);
        let source_id = gtk::glib::timeout_add_local(POLL_INTERVAL, move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if inner.drain_responses() {
                gtk::glib::ControlFlow::Continue
            } else {
                *inner.poll_source.borrow_mut() = None;
                gtk::glib::ControlFlow::Break
            }
        });
        *self.poll_source.borrow_mut() = Some(source_id);
    }

    fn drain_responses(&self) -> bool {
        loop {
            let response = match self.response_rx.borrow().try_recv() {
                Ok(response) => response,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.in_flight.set(0);
                    return false;
                }
            };

            self.in_flight.set(self.in_flight.get().saturating_sub(1));
            self.handle_response(response);
        }

        self.in_flight.get() > 0
    }

    fn handle_response(&self, response: DecodeResponse) {
        let is_current = self.current_path.borrow().as_ref() == Some(&response.path);
        let is_stale_foreground =
            !response.is_prefetch && response.generation != self.generation.get();

        match response.result {
            Ok(raw) => {
                let surface = match ImageSurface::create_for_data(
                    raw.pixels,
                    Format::ARgb32,
                    raw.width,
                    raw.height,
                    raw.stride,
                ) {
                    Ok(surface) => surface,
                    Err(error) => {
                        warn!(path = %raw.path.display(), %error, "Could not create Cairo surface");
                        if is_current && !is_stale_foreground {
                            self.status.set_text("Could not display decoded image.");
                            self.status.set_visible(true);
                        }
                        return;
                    }
                };

                let cached = CachedImage {
                    path: raw.path.clone(),
                    surface,
                    original_width: raw.original_width,
                    original_height: raw.original_height,
                    is_full_res: raw.is_full_res,
                };

                if is_current && !is_stale_foreground {
                    if let Some(previous) = self.current_image.borrow().as_ref() {
                        if previous.path == cached.path && previous.surface.width() > 0 {
                            let mut view = self.view.borrow_mut();
                            if view.zoom > 0.0 {
                                view.zoom *= f64::from(previous.surface.width())
                                    / f64::from(cached.surface.width());
                            }
                        }
                    }
                    *self.current_image.borrow_mut() = Some(cached);
                    self.status.set_visible(false);
                    self.area.queue_draw();
                } else if response.is_prefetch {
                    self.insert_into_cache(cached);
                } else {
                    debug!(path = %raw.path.display(), "Discarded stale image decode");
                }
            }
            Err(error) => {
                if is_current && !is_stale_foreground {
                    warn!(path = %response.path.display(), %error, "Image decode failed");
                    *self.current_image.borrow_mut() = None;
                    self.status
                        .set_text(&format!("Could not decode image.\n{error}"));
                    self.status.set_visible(true);
                    self.area.queue_draw();
                }
            }
        }
    }

    fn is_cached(&self, path: &Path) -> bool {
        self.cache.borrow().iter().any(|entry| entry.path == path)
    }

    fn take_from_cache(&self, path: &Path) -> Option<CachedImage> {
        let mut cache = self.cache.borrow_mut();
        let index = cache.iter().position(|entry| entry.path == path)?;
        cache.remove(index)
    }

    fn insert_into_cache(&self, image: CachedImage) {
        let mut cache = self.cache.borrow_mut();
        if let Some(existing) = cache.iter().position(|entry| entry.path == image.path) {
            cache.remove(existing);
        }
        while cache.len() >= CACHE_CAPACITY {
            cache.pop_front();
        }
        cache.push_back(image);
    }
}

impl Drop for ImageViewerInner {
    fn drop(&mut self) {
        if let Some(source_id) = self.poll_source.borrow_mut().take() {
            source_id.remove();
        }
    }
}

fn decode_worker(request_rx: Receiver<DecodeRequest>, response_tx: Sender<DecodeResponse>) {
    while let Ok(request) = request_rx.recv() {
        let result = decode_image(&request);
        if response_tx
            .send(DecodeResponse {
                path: request.path,
                generation: request.generation,
                is_prefetch: request.is_prefetch,
                result,
            })
            .is_err()
        {
            break;
        }
    }
}

fn decode_image(request: &DecodeRequest) -> Result<RawImage, String> {
    let pixbuf = Pixbuf::from_file(&request.path).map_err(|error| error.to_string())?;
    let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let original_width = oriented.width().max(1);
    let original_height = oriented.height().max(1);

    let (target_pixbuf, is_full_res) = match request.max_size {
        Some((max_w, max_h)) if original_width > max_w || original_height > max_h => {
            let scale = (f64::from(max_w) / f64::from(original_width))
                .min(f64::from(max_h) / f64::from(original_height));
            let scaled_w = ((f64::from(original_width) * scale).round() as i32).max(1);
            let scaled_h = ((f64::from(original_height) * scale).round() as i32).max(1);
            let scaled = oriented
                .scale_simple(scaled_w, scaled_h, InterpType::Bilinear)
                .ok_or_else(|| "Could not scale image preview.".to_string())?;
            (scaled, false)
        }
        _ => (oriented, true),
    };

    let width = target_pixbuf.width();
    let height = target_pixbuf.height();
    let has_alpha = target_pixbuf.has_alpha();
    let channels = target_pixbuf.n_channels() as usize;
    let src_stride = target_pixbuf.rowstride() as usize;
    let src_pixels = unsafe { target_pixbuf.pixels() };

    let dst_stride = width * 4;
    let mut pixels = vec![0u8; (dst_stride * height) as usize];

    for y in 0..height as usize {
        let src_row = &src_pixels[y * src_stride..y * src_stride + width as usize * channels];
        let dst_row = &mut pixels[y * dst_stride as usize..(y + 1) * dst_stride as usize];
        for x in 0..width as usize {
            let src = &src_row[x * channels..x * channels + channels];
            let dst = &mut dst_row[x * 4..x * 4 + 4];
            if has_alpha && channels >= 4 {
                let alpha = src[3];
                dst[0] = premultiply_channel(src[2], alpha);
                dst[1] = premultiply_channel(src[1], alpha);
                dst[2] = premultiply_channel(src[0], alpha);
                dst[3] = alpha;
            } else {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
        }
    }

    Ok(RawImage {
        path: request.path.clone(),
        width,
        height,
        stride: dst_stride,
        pixels,
        original_width,
        original_height,
        is_full_res,
    })
}

fn premultiply_channel(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

fn effective_zoom(
    surface_width: i32,
    surface_height: i32,
    original_width: i32,
    original_height: i32,
    viewport_width: i32,
    viewport_height: i32,
    view: &ViewState,
) -> f64 {
    if view.zoom > 0.0 {
        view.zoom
    } else {
        fit_zoom(
            surface_width,
            surface_height,
            original_width,
            original_height,
            viewport_width,
            viewport_height,
            view.rotation,
        )
    }
}

fn fit_zoom(
    surface_width: i32,
    surface_height: i32,
    original_width: i32,
    original_height: i32,
    viewport_width: i32,
    viewport_height: i32,
    rotation: i32,
) -> f64 {
    let (rot_w, rot_h) = if rotation.rem_euclid(180) == 90 {
        (surface_height.max(1), surface_width.max(1))
    } else {
        (surface_width.max(1), surface_height.max(1))
    };
    let (orig_rot_w, orig_rot_h) = if rotation.rem_euclid(180) == 90 {
        (original_height.max(1), original_width.max(1))
    } else {
        (original_width.max(1), original_height.max(1))
    };

    let scale_x = f64::from(viewport_width.max(1)) / f64::from(rot_w);
    let scale_y = f64::from(viewport_height.max(1)) / f64::from(rot_h);
    let raw_fit = scale_x.min(scale_y);

    // Never upscale beyond the image's true original resolution, while allowing
    // a downscaled preview surface to fill the viewport up to 1:1 original size.
    let max_no_upscale = (f64::from(orig_rot_w) / f64::from(rot_w))
        .min(f64::from(orig_rot_h) / f64::from(rot_h))
        .max(1.0);
    raw_fit.min(max_no_upscale)
}

fn minimum_zoom_for_fit(fit: f64) -> f64 {
    // Keep the scale no lower than one tenth of fit. The 0.01 absolute floor
    // avoids impractically tiny scales, but never exceeds the fit scale.
    if fit <= MIN_ZOOM_FLOOR {
        fit
    } else {
        (fit * 0.1).max(MIN_ZOOM_FLOOR)
    }
}

#[cfg(test)]
mod tests {
    use super::{fit_zoom, minimum_zoom_for_fit};

    #[test]
    fn fit_zoom_keeps_an_image_inside_the_viewport() {
        let zoom = fit_zoom(4000, 3000, 4000, 3000, 1200, 800, 0);
        assert!((zoom - (800.0 / 3000.0)).abs() < 1e-6);
    }

    #[test]
    fn fit_zoom_allows_preview_buffer_to_fill_viewport_up_to_original_size() {
        // 5160x2160 panoramic image decoded as a 2560x1072 preview on a 1920x1080 screen
        // should fill the full 1920px width rather than capping at preview 1.0x.
        let zoom = fit_zoom(2560, 1072, 5160, 2160, 1920, 1080, 0);
        assert!((zoom - (1920.0 / 2560.0)).abs() < 1e-6);

        // On a 3840x2160 4K screen, the same preview scales to 1.5x (3840px wide),
        // which is still below the 5160px original width.
        let zoom_4k = fit_zoom(2560, 1072, 5160, 2160, 3840, 2160, 0);
        assert!((zoom_4k - 1.5).abs() < 1e-6);
    }

    #[test]
    fn fit_zoom_never_upscales_small_images() {
        let zoom = fit_zoom(256, 256, 256, 256, 1920, 1080, 0);
        assert!((zoom - 1.0).abs() < 1e-6);
    }

    #[test]
    fn fit_zoom_accounts_for_quarter_turn_rotation() {
        let zoom = fit_zoom(1920, 1080, 1920, 1080, 1920, 1080, 90);
        assert!((zoom - (1080.0 / 1920.0)).abs() < 1e-6);
    }

    #[test]
    fn minimum_zoom_stays_relative_to_fit() {
        assert!((minimum_zoom_for_fit(0.5) - 0.05).abs() < 1e-6);
        assert!((minimum_zoom_for_fit(0.05) - 0.01).abs() < 1e-6);
        assert!((minimum_zoom_for_fit(0.005) - 0.005).abs() < 1e-6);
    }
}
