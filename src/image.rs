//! Image decoding, viewing, bounded caching and view transforms.
//!
//! GdkPixbuf decoding runs on one background worker at a time. Only plain
//! pixel buffers cross the thread boundary; GTK/GObject and Cairo objects
//! are created and retained on the GTK main thread.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use gtk::cairo::{Context, Format, ImageSurface};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{DrawingArea, Label, Overlay};
use tracing::{debug, warn};

const PREVIEW_MAX_WIDTH: i32 = 1600;
const PREVIEW_MAX_HEIGHT: i32 = 1200;
const CACHE_CAPACITY: usize = 3;
const MIN_ZOOM_FLOOR: f64 = 0.01;
const MAX_ZOOM: f64 = 16.0;
const FULL_RESOLUTION_ZOOM_THRESHOLD: f64 = 1.05;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodeQuality {
    Preview,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodePurpose {
    Current,
    Prefetch,
}

#[derive(Debug, Clone)]
struct DecodeRequest {
    path: PathBuf,
    quality: DecodeQuality,
    purpose: DecodePurpose,
    generation: u64,
}

struct RawImage {
    width: i32,
    height: i32,
    rowstride: i32,
    // Already converted to Cairo ARgb32 byte order on the decode worker.
    pixels: Vec<u8>,
    original_width: i32,
    original_height: i32,
}

struct DecodeResult {
    request: DecodeRequest,
    image: Result<RawImage, String>,
}

#[derive(Clone)]
struct CachedImage {
    path: PathBuf,
    quality: DecodeQuality,
    width: i32,
    height: i32,
    original_width: i32,
    original_height: i32,
    surface: ImageSurface,
}

#[derive(Default)]
struct ImageCache {
    entries: VecDeque<CachedImage>,
}

impl ImageCache {
    fn get(&self, path: &Path) -> Option<&CachedImage> {
        self.entries.iter().find(|entry| entry.path.as_path() == path)
    }

    fn contains_quality(&self, path: &Path, requested: DecodeQuality) -> bool {
        self.get(path).is_some_and(|entry| {
            requested == DecodeQuality::Preview || entry.quality == DecodeQuality::Full
        })
    }

    fn insert(&mut self, image: CachedImage, active_path: Option<&Path>) {
        self.entries.retain(|entry| entry.path != image.path);
        self.entries.push_front(image);

        while self.entries.len() > CACHE_CAPACITY {
            let remove_index = self
                .entries
                .iter()
                .rposition(|entry| Some(entry.path.as_path()) != active_path)
                .unwrap_or(self.entries.len() - 1);
            self.entries.remove(remove_index);
        }
    }
}

#[derive(Default)]
struct ViewState {
    current_path: Option<PathBuf>,
    // Zero means "fit to the current viewport". A positive value is the
    // explicit number of viewport pixels per decoded image pixel.
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    rotation: f64,
    drag_origin: Option<(f64, f64)>,
}

#[derive(Default)]
struct WorkerState {
    in_flight: bool,
    // At most one request waits behind the active decode. A newer current
    // image request replaces a stale request or a low-priority prefetch.
    pending: Option<DecodeRequest>,
}

struct ImageViewerInner {
    area: DrawingArea,
    status: Label,
    view: RefCell<ViewState>,
    cache: RefCell<ImageCache>,
    worker: RefCell<WorkerState>,
    result_tx: Sender<DecodeResult>,
    result_rx: Receiver<DecodeResult>,
    generation: Cell<u64>,
    polling: Cell<bool>,
}

/// A GTK image canvas with cursor-centred zoom, drag panning and rotation.
#[derive(Clone)]
pub struct ImageViewer {
    inner: Rc<ImageViewerInner>,
    overlay: Overlay,
}

impl ImageViewer {
    pub fn new() -> Self {
        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_focusable(true);
        area.set_content_width(640);
        area.set_content_height(480);
        area.add_css_class("image-canvas");

        let status = Label::new(Some("Open a media file to begin"));
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_wrap(true);
        status.set_max_width_chars(52);
        status.add_css_class("viewer-status");

        let overlay = Overlay::new();
        overlay.set_child(Some(&area));
        overlay.add_overlay(&status);

        let (result_tx, result_rx) = mpsc::channel();
        let inner = Rc::new(ImageViewerInner {
            area,
            status,
            view: RefCell::new(ViewState::default()),
            cache: RefCell::new(ImageCache::default()),
            worker: RefCell::new(WorkerState::default()),
            result_tx,
            result_rx,
            generation: Cell::new(0),
            polling: Cell::new(false),
        });

        Self::install_drawing(&inner);
        Self::install_pointer_controls(&inner);

        Self { inner, overlay }
    }

    pub fn widget(&self) -> Overlay {
        self.overlay.clone()
    }

    /// Starts loading a file. A bounded preview is decoded first; full
    /// resolution is requested only after the user zooms beyond that preview.
    pub fn load(&self, path: PathBuf) {
        let generation = self.inner.generation.get().wrapping_add(1);
        self.inner.generation.set(generation);
        self.inner.worker.borrow_mut().pending = None;

        {
            let mut view = self.inner.view.borrow_mut();
            view.current_path = Some(path.clone());
            view.zoom = 0.0;
            view.pan_x = 0.0;
            view.pan_y = 0.0;
            view.rotation = 0.0;
            view.drag_origin = None;
        }

        if self.inner.cache.borrow().get(&path).is_some() {
            self.inner.status.set_visible(false);
            self.inner.area.queue_draw();
        } else {
            // Do not call show_message here: that method intentionally clears
            // the active path and invalidates pending decoder results.
            self.inner.status.set_label("Loading image…");
            self.inner.status.set_visible(true);
            self.inner.area.queue_draw();
            self.inner.queue_decode(DecodeRequest {
                path,
                quality: DecodeQuality::Preview,
                purpose: DecodePurpose::Current,
                generation,
            });
        }
    }

    /// Adds a low-priority preview request for the immediately following
    /// image. It never starts a directory-wide scan or prefetch chain.
    pub fn prefetch(&self, path: PathBuf) {
        if self.inner.cache.borrow().get(&path).is_some() {
            return;
        }

        self.inner.queue_decode(DecodeRequest {
            path,
            quality: DecodeQuality::Preview,
            purpose: DecodePurpose::Prefetch,
            generation: self.inner.generation.get(),
        });
    }

    pub fn show_message(&self, message: &str) {
        self.inner.generation.set(self.inner.generation.get().wrapping_add(1));
        self.inner.worker.borrow_mut().pending = None;
        {
            let mut view = self.inner.view.borrow_mut();
            view.current_path = None;
            view.zoom = 0.0;
            view.pan_x = 0.0;
            view.pan_y = 0.0;
            view.rotation = 0.0;
            view.drag_origin = None;
        }
        self.inner.status.set_label(message);
        self.inner.status.set_visible(true);
        self.inner.area.queue_draw();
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
        self.zoom_at(1.25, None);
    }

    pub fn zoom_out(&self) {
        self.zoom_at(1.0 / 1.25, None);
    }

    pub fn rotate_clockwise(&self) {
        let mut view = self.inner.view.borrow_mut();
        view.rotation = (view.rotation + std::f64::consts::FRAC_PI_2)
            .rem_euclid(std::f64::consts::TAU);
        drop(view);
        self.inner.area.queue_draw();
    }

    fn zoom_at(&self, factor: f64, position: Option<(f64, f64)>) {
        self.inner.zoom_at(factor, position);
    }

    fn install_drawing(inner: &Rc<ImageViewerInner>) {
        let weak = Rc::downgrade(inner);
        inner.area.set_draw_func(move |_area, context, width, height| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.draw(context, width, height);
        });
    }

    fn install_pointer_controls(inner: &Rc<ImageViewerInner>) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(inner);
        scroll.connect_scroll(move |controller, _dx, dy| {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            let position = controller
                .current_event()
                .and_then(|event| event.position());
            let factor = if dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
            inner.zoom_at(factor, position);
            gtk::glib::Propagation::Stop
        });
        inner.area.add_controller(scroll);

        let drag = gtk::GestureDrag::new();
        let weak = Rc::downgrade(inner);
        drag.connect_drag_begin(move |_gesture, _x, _y| {
            if let Some(inner) = weak.upgrade() {
                let mut view = inner.view.borrow_mut();
                let pan_x = view.pan_x;
                let pan_y = view.pan_y;
                view.drag_origin = Some((pan_x, pan_y));
            }
        });
        let weak = Rc::downgrade(inner);
        drag.connect_drag_update(move |_gesture, offset_x, offset_y| {
            if let Some(inner) = weak.upgrade() {
                let mut view = inner.view.borrow_mut();
                if let Some((pan_x, pan_y)) = view.drag_origin {
                    view.pan_x = pan_x + offset_x;
                    view.pan_y = pan_y + offset_y;
                    drop(view);
                    inner.area.queue_draw();
                }
            }
        });
        let weak = Rc::downgrade(inner);
        drag.connect_drag_end(move |_gesture, _offset_x, _offset_y| {
            if let Some(inner) = weak.upgrade() {
                inner.view.borrow_mut().drag_origin = None;
            }
        });
        inner.area.add_controller(drag);
    }

}

impl Default for ImageViewer {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageViewerInner {
    fn draw(&self, context: &Context, width: i32, height: i32) {
        context.set_source_rgb(0.055, 0.06, 0.07);
        let _ = context.paint();

        let view = self.view.borrow();
        let Some(path) = view.current_path.as_deref() else {
            return;
        };
        let cache = self.cache.borrow();
        let Some(image) = cache.get(path) else {
            return;
        };

        let zoom = if view.zoom <= 0.0 {
            fit_zoom(image.width, image.height, width, height, view.rotation)
        } else {
            view.zoom
        };

        context.save().ok();
        context.translate(
            f64::from(width) / 2.0 + view.pan_x,
            f64::from(height) / 2.0 + view.pan_y,
        );
        context.rotate(view.rotation);
        context.scale(zoom, zoom);
        context.translate(
            -f64::from(image.width) / 2.0,
            -f64::from(image.height) / 2.0,
        );
        let _ = context.set_source_surface(&image.surface, 0.0, 0.0);
        let _ = context.paint();
        context.restore().ok();
    }

    fn zoom_at(self: &Rc<Self>, factor: f64, position: Option<(f64, f64)>) {
        let path = self.view.borrow().current_path.clone();
        let Some(path) = path else {
            return;
        };
        let dimensions = self
            .cache
            .borrow()
            .get(&path)
            .map(|image| (image.width, image.height, image.quality));
        let Some((image_width, image_height, _quality)) = dimensions else {
            return;
        };

        let viewport_width = self.area.width().max(1);
        let viewport_height = self.area.height().max(1);
        let (pointer_x, pointer_y) = position.unwrap_or((
            f64::from(viewport_width) / 2.0,
            f64::from(viewport_height) / 2.0,
        ));

        let mut view = self.view.borrow_mut();
        let old_zoom = if view.zoom <= 0.0 {
            fit_zoom(
                image_width,
                image_height,
                viewport_width,
                viewport_height,
                view.rotation,
            )
        } else {
            view.zoom
        };
        let fit = fit_zoom(
            image_width,
            image_height,
            viewport_width,
            viewport_height,
            view.rotation,
        );
        let minimum_zoom = minimum_zoom_for_fit(fit);
        let new_zoom = (old_zoom * factor).clamp(minimum_zoom, MAX_ZOOM);
        let offset_x = pointer_x - f64::from(viewport_width) / 2.0 - view.pan_x;
        let offset_y = pointer_y - f64::from(viewport_height) / 2.0 - view.pan_y;
        let image_point = rotate_point(offset_x, offset_y, -view.rotation);
        let image_point = (image_point.0 / old_zoom, image_point.1 / old_zoom);
        let new_offset = rotate_point(
            image_point.0 * new_zoom,
            image_point.1 * new_zoom,
            view.rotation,
        );

        view.zoom = new_zoom;
        view.pan_x = pointer_x - f64::from(viewport_width) / 2.0 - new_offset.0;
        view.pan_y = pointer_y - f64::from(viewport_height) / 2.0 - new_offset.1;
        drop(view);
        self.area.queue_draw();
        self.maybe_request_full_resolution(&path);
    }

    fn maybe_request_full_resolution(self: &Rc<Self>, path: &Path) {
        let request_full = {
            let view = self.view.borrow();
            if view.current_path.as_deref() != Some(path)
                || view.zoom <= FULL_RESOLUTION_ZOOM_THRESHOLD
            {
                false
            } else {
                self.cache.borrow().get(path).is_some_and(|image| {
                    image.quality == DecodeQuality::Preview
                        && (image.original_width > image.width
                            || image.original_height > image.height)
                })
            }
        };

        if request_full {
            self.queue_decode(DecodeRequest {
                path: path.to_path_buf(),
                quality: DecodeQuality::Full,
                purpose: DecodePurpose::Current,
                generation: self.generation.get(),
            });
        }
    }

    fn queue_decode(self: &Rc<Self>, request: DecodeRequest) {
        if self
            .cache
            .borrow()
            .contains_quality(&request.path, request.quality)
        {
            return;
        }

        let start_now = {
            let mut worker = self.worker.borrow_mut();
            if worker.in_flight {
                match worker.pending.as_ref() {
                    Some(existing)
                        if existing.purpose == DecodePurpose::Current
                            && request.purpose == DecodePurpose::Prefetch => {}
                    _ => worker.pending = Some(request.clone()),
                }
                false
            } else {
                worker.in_flight = true;
                true
            }
        };

        if start_now {
            self.spawn_decode(request);
            self.start_result_polling();
        }
    }

    fn start_result_polling(self: &Rc<Self>) {
        if self.polling.replace(true) {
            return;
        }

        let weak: Weak<ImageViewerInner> = Rc::downgrade(self);
        gtk::glib::timeout_add_local(Duration::from_millis(35), move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if inner.poll_worker() {
                gtk::glib::ControlFlow::Continue
            } else {
                inner.polling.set(false);
                gtk::glib::ControlFlow::Break
            }
        });
    }

    fn spawn_decode(self: &Rc<Self>, request: DecodeRequest) {
        let sender = self.result_tx.clone();
        let fallback_request = request.clone();
        let path_for_log = request.path.clone();
        let thread_result = thread::Builder::new()
            .name("mm-image-decode".to_string())
            .spawn(move || {
                let image = decode_image(&request);
                let _ = sender.send(DecodeResult { request, image });
            });

        if let Err(error) = thread_result {
            warn!(path = %path_for_log.display(), %error, "Could not start image decode worker");
            let _ = self.result_tx.send(DecodeResult {
                request: fallback_request,
                image: Err(format!("Could not start image decoder: {error}")),
            });
        }
    }

    fn poll_worker(self: &Rc<Self>) -> bool {
        let result = self.result_rx.try_recv().ok();

        if let Some(result) = result {
            self.worker.borrow_mut().in_flight = false;
            self.handle_decode_result(result);
        }

        let next = {
            let mut worker = self.worker.borrow_mut();
            if worker.in_flight {
                None
            } else {
                worker.pending.take()
            }
        };
        if let Some(request) = next {
            if !self
                .cache
                .borrow()
                .contains_quality(&request.path, request.quality)
            {
                self.worker.borrow_mut().in_flight = true;
                self.spawn_decode(request);
            }
        }

        let worker = self.worker.borrow();
        worker.in_flight || worker.pending.is_some()
    }

    fn handle_decode_result(self: &Rc<Self>, result: DecodeResult) {
        let active_path = self.view.borrow().current_path.clone();
        let result_is_now_current = result.request.purpose == DecodePurpose::Prefetch
            && active_path.as_deref() == Some(result.request.path.as_path());
        if result.request.generation != self.generation.get() && !result_is_now_current {
            debug!(path = %result.request.path.display(), "Discarding stale image decode result");
            return;
        }

        match result.image {
            Ok(raw) => match raw_to_surface(raw, &result.request) {
                Ok(image) => {
                    let previous_size = self
                        .cache
                        .borrow()
                        .get(&result.request.path)
                        .map(|cached| (cached.width, cached.height));

                    if result.request.quality == DecodeQuality::Full {
                        if let Some((old_width, _old_height)) = previous_size {
                            let new_width = image.width;
                            let mut view = self.view.borrow_mut();
                            if view.current_path.as_deref() == Some(&result.request.path)
                                && view.zoom > 0.0
                                && new_width > 0
                            {
                                view.zoom *= f64::from(old_width) / f64::from(new_width);
                            }
                        }
                    }

                    self.cache.borrow_mut().insert(
                        image,
                        active_path.as_deref(),
                    );

                    if active_path.as_deref() == Some(result.request.path.as_path()) {
                        self.status.set_visible(false);
                        self.area.queue_draw();
                    }
                }
                Err(error) => self.report_decode_error(&result.request, error),
            },
            Err(error) => self.report_decode_error(&result.request, error),
        }
    }

    fn report_decode_error(&self, request: &DecodeRequest, error: String) {
        if request.purpose == DecodePurpose::Current
            && self.view.borrow().current_path.as_deref() == Some(request.path.as_path())
        {
            if request.quality == DecodeQuality::Full
                && self.cache.borrow().get(&request.path).is_some()
            {
                self.status.set_label(&format!(
                    "Full-resolution decode failed; preview retained.\n{error}"
                ));
            } else {
                self.status.set_label(&format!("Could not open image.\n{error}"));
            }
            self.status.set_visible(true);
        } else {
            debug!(path = %request.path.display(), %error, "Prefetched image could not be decoded");
        }
    }
}

fn decode_image(request: &DecodeRequest) -> Result<RawImage, String> {
    let original_dimensions = Pixbuf::file_info(&request.path)
        .map(|(_format, width, height)| (width, height));

    let pixbuf_result = match request.quality {
        DecodeQuality::Preview => match original_dimensions {
            // Do not enlarge small images to the preview bounds: that would
            // waste memory and make the first decode slower without adding detail.
            Some((width, height))
                if width <= PREVIEW_MAX_WIDTH && height <= PREVIEW_MAX_HEIGHT =>
            {
                Pixbuf::from_file(&request.path)
            }
            _ => Pixbuf::from_file_at_scale(
                &request.path,
                PREVIEW_MAX_WIDTH,
                PREVIEW_MAX_HEIGHT,
                true,
            ),
        },
        DecodeQuality::Full => Pixbuf::from_file(&request.path),
    };
    let pixbuf = pixbuf_result.map_err(|error| error.to_string())?;

    // GdkPixbuf reads the EXIF orientation option for formats such as JPEG.
    // If there is no orientation option, the original pixbuf is retained.
    let pixbuf = pixbuf
        .apply_embedded_orientation()
        .unwrap_or(pixbuf);
    let width = pixbuf.width();
    let height = pixbuf.height();
    let original_width = original_dimensions.map_or(width, |(width, _)| width);
    let original_height = original_dimensions.map_or(height, |(_, height)| height);
    let source_stride = pixbuf.rowstride();
    let channels = pixbuf.n_channels();
    let (pixels, rowstride) = {
        // SAFETY: this Pixbuf is a fresh, worker-local value. No other pixel
        // slice or reference is retained, and no Pixbuf method is called while
        // the returned slice is alive. The conversion reads but never mutates it.
        let source_pixels = unsafe { pixbuf.pixels() };
        to_cairo_pixels(source_pixels, width, height, source_stride, channels)?
    };

    Ok(RawImage {
        width,
        height,
        rowstride,
        pixels,
        original_width,
        original_height,
    })
}

fn to_cairo_pixels(
    source: &[u8],
    width: i32,
    height: i32,
    source_stride: i32,
    channels: i32,
) -> Result<(Vec<u8>, i32), String> {
    if width <= 0 || height <= 0 || !(channels == 3 || channels == 4) {
        return Err("The decoder returned invalid pixel dimensions or channel count".to_string());
    }

    let width = usize::try_from(width)
        .map_err(|_| "The decoder returned an invalid image width".to_string())?;
    let height = usize::try_from(height)
        .map_err(|_| "The decoder returned an invalid image height".to_string())?;
    let source_stride = usize::try_from(source_stride)
        .map_err(|_| "The decoder returned an invalid row stride".to_string())?;
    let channels = channels as usize;
    let source_row_bytes = width
        .checked_mul(channels)
        .ok_or_else(|| "Image row is too large".to_string())?;
    // GdkPixbuf may omit trailing padding after the final row. Require only
    // (height - 1) full strides plus the actual pixel bytes in the last row.
    let source_required = source_stride
        .checked_mul(height - 1)
        .and_then(|bytes| bytes.checked_add(source_row_bytes))
        .ok_or_else(|| "Image pixel buffer is too large".to_string())?;
    if source_stride < source_row_bytes || source.len() < source_required {
        return Err("The decoder returned a truncated pixel buffer".to_string());
    }

    let destination_stride = width
        .checked_mul(4)
        .ok_or_else(|| "Image row is too large".to_string())?;
    let destination_len = destination_stride
        .checked_mul(height)
        .ok_or_else(|| "Image pixel buffer is too large".to_string())?;
    let mut destination = Vec::new();
    destination
        .try_reserve_exact(destination_len)
        .map_err(|_| "Not enough memory for the decoded image".to_string())?;
    destination.resize(destination_len, 0_u8);

    for y in 0..height {
        let source_row = y * source_stride;
        let destination_row = y * destination_stride;
        for x in 0..width {
            let source_index = source_row + x * channels;
            let destination_index = destination_row + x * 4;
            let red = source[source_index];
            let green = source[source_index + 1];
            let blue = source[source_index + 2];
            let alpha = if channels == 4 {
                source[source_index + 3]
            } else {
                255
            };

            // Cairo ARgb32 uses premultiplied alpha and, on the little-endian
            // target architecture, BGRA byte order.
            destination[destination_index] = premultiply(blue, alpha);
            destination[destination_index + 1] = premultiply(green, alpha);
            destination[destination_index + 2] = premultiply(red, alpha);
            destination[destination_index + 3] = alpha;
        }
    }

    let destination_stride = i32::try_from(destination_stride)
        .map_err(|_| "Image row stride exceeds Cairo's limits".to_string())?;
    Ok((destination, destination_stride))
}

fn raw_to_surface(raw: RawImage, request: &DecodeRequest) -> Result<CachedImage, String> {
    if raw.width <= 0 || raw.height <= 0 {
        return Err("The decoder returned invalid pixel dimensions".to_string());
    }

    let minimum_stride = raw
        .width
        .checked_mul(4)
        .ok_or_else(|| "Image row is too large".to_string())?;
    if raw.rowstride < minimum_stride {
        return Err("The decoder returned an invalid Cairo row stride".to_string());
    }
    let required_len = usize::try_from(raw.rowstride)
        .ok()
        .and_then(|stride| {
            usize::try_from(raw.height)
                .ok()
                .and_then(|height| stride.checked_mul(height))
        })
        .ok_or_else(|| "Image pixel buffer is too large".to_string())?;
    if raw.pixels.len() < required_len {
        return Err("The decoder returned a truncated Cairo pixel buffer".to_string());
    }

    let surface = ImageSurface::create_for_data(
        raw.pixels,
        Format::ARgb32,
        raw.width,
        raw.height,
        raw.rowstride,
    )
    .map_err(|error| error.to_string())?;

    Ok(CachedImage {
        path: request.path.clone(),
        quality: request.quality,
        width: raw.width,
        height: raw.height,
        original_width: raw.original_width,
        original_height: raw.original_height,
        surface,
    })
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

fn fit_zoom(
    image_width: i32,
    image_height: i32,
    view_width: i32,
    view_height: i32,
    rotation: f64,
) -> f64 {
    let (bounds_width, bounds_height) = rotated_bounds(image_width, image_height, rotation);
    let available_width = f64::from((view_width - 24).max(1));
    let available_height = f64::from((view_height - 24).max(1));
    (available_width / bounds_width.max(1.0))
        .min(available_height / bounds_height.max(1.0))
        .min(1.0)
}

fn minimum_zoom_for_fit(fit: f64) -> f64 {
    // Keep the scale no lower than one tenth of fit. The 0.01 absolute floor
    // avoids impractically tiny scales, but never exceeds the fit scale.
    if fit <= MIN_ZOOM_FLOOR {
        fit
    } else {
        (fit / 10.0).max(MIN_ZOOM_FLOOR)
    }
}

fn rotated_bounds(width: i32, height: i32, rotation: f64) -> (f64, f64) {
    let cosine = rotation.cos().abs();
    let sine = rotation.sin().abs();
    (
        f64::from(width) * cosine + f64::from(height) * sine,
        f64::from(width) * sine + f64::from(height) * cosine,
    )
}

fn rotate_point(x: f64, y: f64, angle: f64) -> (f64, f64) {
    let cosine = angle.cos();
    let sine = angle.sin();
    (x * cosine - y * sine, x * sine + y * cosine)
}

#[cfg(test)]
mod tests {
    use super::{
        fit_zoom, minimum_zoom_for_fit, premultiply, rotate_point, rotated_bounds, to_cairo_pixels,
    };

    #[test]
    fn fit_zoom_keeps_an_image_inside_the_viewport() {
        let zoom = fit_zoom(4000, 3000, 1200, 800, 0.0);
        assert!(zoom > 0.0 && zoom < 1.0);
        assert!((4000.0 * zoom) <= 1200.0);
        assert!((3000.0 * zoom) <= 800.0);
    }

    #[test]
    fn minimum_zoom_is_relative_to_fit_scale() {
        let fit = 0.5;
        assert!((minimum_zoom_for_fit(fit) - 0.05).abs() < f64::EPSILON);
    }

    #[test]
    fn minimum_zoom_floor_never_exceeds_fit_scale() {
        let fit = 0.005;
        assert!((minimum_zoom_for_fit(fit) - fit).abs() < f64::EPSILON);
    }

    #[test]
    fn rotated_bounds_swap_for_quarter_turn() {
        let (width, height) = rotated_bounds(800, 600, std::f64::consts::FRAC_PI_2);
        assert!((width - 600.0).abs() < 0.001);
        assert!((height - 800.0).abs() < 0.001);
    }

    #[test]
    fn point_rotation_is_reversible() {
        let point = (13.0, -7.0);
        let rotated = rotate_point(point.0, point.1, 0.7);
        let restored = rotate_point(rotated.0, rotated.1, -0.7);
        assert!((point.0 - restored.0).abs() < 0.0001);
        assert!((point.1 - restored.1).abs() < 0.0001);
    }


    #[test]
    fn rgb_pixels_convert_to_cairo_bgra_with_opaque_alpha() {
        let (pixels, stride) = to_cairo_pixels(&[10, 20, 30], 1, 1, 3, 3)
            .expect("convert one RGB pixel");

        assert_eq!(stride, 4);
        assert_eq!(pixels, vec![30, 20, 10, 255]);
    }

    #[test]
    fn rgba_pixels_convert_to_premultiplied_cairo_bgra() {
        let (pixels, stride) = to_cairo_pixels(&[200, 100, 50, 128], 1, 1, 4, 4)
            .expect("convert one RGBA pixel");

        assert_eq!(stride, 4);
        assert_eq!(pixels, vec![25, 50, 100, 128]);
    }

    #[test]
    fn cairo_pixel_conversion_accepts_padding_omitted_after_last_row() {
        let source = [10, 20, 30, 0, 40, 50, 60];
        let (pixels, stride) = to_cairo_pixels(&source, 1, 2, 4, 3)
            .expect("convert rows without trailing last-row padding");

        assert_eq!(stride, 4);
        assert_eq!(pixels, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn cairo_pixel_conversion_rejects_truncated_input() {
        let result = to_cairo_pixels(&[10, 20], 1, 1, 3, 3);
        assert!(result.is_err());
    }

    #[test]
    fn alpha_is_premultiplied_for_cairo() {
        assert_eq!(premultiply(200, 128), 100);
        assert_eq!(premultiply(37, 255), 37);
        assert_eq!(premultiply(37, 0), 0);
    }
}
