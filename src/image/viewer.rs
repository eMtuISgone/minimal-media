//! Asynchronous image viewer widget with preview/full-resolution decoding,
//! bounded LRU cache, pointer-centered zoom, drag pan, rotation, and clipboard
//! copy support.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use gtk::cairo::{Context, Filter, Format, ImageSurface};
use gtk::gdk;
use gtk::gdk_pixbuf::{InterpType, Pixbuf};
use gtk::glib::SourceId;
use gtk::prelude::*;
use gtk::{DrawingArea, Label, Overlay};
use tracing::{debug, warn};

const PREVIEW_MAX_WIDTH: i32 = 2560;
const PREVIEW_MAX_HEIGHT: i32 = 1440;
const CACHE_CAPACITY: usize = 3;
const CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_PREVIEW_BYTES: usize = PREVIEW_MAX_WIDTH as usize * PREVIEW_MAX_HEIGHT as usize * 4;
const MIN_ZOOM_FLOOR: f64 = 0.01;
const MAX_ZOOM: f64 = 16.0;
const FULL_RESOLUTION_ZOOM_THRESHOLD: f64 = 1.05;
const INTERRUPTED_DECODE_DELAY: Duration = Duration::from_millis(55);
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

impl CachedImage {
    fn pixel_bytes(&self) -> usize {
        self.surface.stride() as usize * self.surface.height() as usize
    }
}

fn cache_preview(cache: &mut VecDeque<CachedImage>, image: CachedImage, budget: usize) {
    cache.retain(|entry| entry.path != image.path);
    let bytes = image.pixel_bytes();
    if bytes > budget {
        return;
    }
    reserve_preview(cache, budget, bytes);
    cache.push_back(image);
}

// Evict before allocating the next preview so the old and new buffers
// need not coexist. This reserves space without allocating any pixels.
fn reserve_preview(cache: &mut VecDeque<CachedImage>, budget: usize, incoming: usize) {
    while cache.len() >= CACHE_CAPACITY
        || cache.iter().map(CachedImage::pixel_bytes).sum::<usize>()
            > budget.saturating_sub(incoming)
    {
        cache.pop_front();
    }
}

#[derive(Default)]
struct WorkerQueue {
    foreground: Option<DecodeRequest>,
    prefetch: Option<DecodeRequest>,
    generation: u64,
    active: bool,
    closed: bool,
}

impl WorkerQueue {
    fn push(&mut self, request: DecodeRequest) {
        if request.is_prefetch {
            self.prefetch = Some(request);
        } else {
            self.foreground = Some(request);
        }
    }

    fn cancelled(&self, generation: u64) -> bool {
        self.closed || self.generation != generation
    }

    fn clear_pending(&mut self, generation: u64) {
        self.generation = generation;
        self.foreground = None;
        self.prefetch = None;
    }

    fn pop_next(&mut self) -> Option<DecodeRequest> {
        self.foreground.take().or_else(|| self.prefetch.take())
    }

    fn is_busy(&self) -> bool {
        self.active || self.foreground.is_some() || self.prefetch.is_some()
    }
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
    full_res_requested_for: RefCell<Option<PathBuf>>,
    worker_queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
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

        let worker_queue = Arc::new((Mutex::new(WorkerQueue::default()), Condvar::new()));
        let worker_shared = Arc::clone(&worker_queue);
        let (response_tx, response_rx) = mpsc::channel::<DecodeResponse>();

        if let Err(error) = thread::Builder::new()
            .name("image-decode-worker".to_string())
            .spawn(move || decode_worker(worker_shared, response_tx))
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
            full_res_requested_for: RefCell::new(None),
            worker_queue,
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

    /// Removes `path` from the preview cache so the next `load` decodes it
    /// fresh from disk (used when an edited image overwrites an existing file
    /// or when a file is moved to trash).
    pub fn invalidate_cache(&self, path: &Path) {
        self.inner.cache.borrow_mut().retain(|entry| entry.path != path);
    }

    /// Copies the currently displayed image (including any active viewer
    /// rotation) to the system clipboard as a `gdk::MemoryTexture`.
    pub fn copy_to_clipboard(&self) -> Result<(), String> {
        let rotation = self.inner.view.borrow().rotation.rem_euclid(360);
        let mut image_ref = self.inner.current_image.borrow_mut();
        let Some(image) = image_ref.as_mut() else {
            return Err("No image is loaded to copy.".to_string());
        };

        if rotation == 0 {
            copy_surface_to_clipboard(&mut image.surface)
        } else {
            let mut rotated = render_rotated_surface(&image.surface, rotation)?;
            copy_surface_to_clipboard(&mut rotated)
        }
    }

    /// Loads `path` into the viewer. Large images decode a preview first; full
    /// resolution is requested only after the user zooms beyond that preview.
    pub fn load(&self, path: PathBuf) {
        let generation = self.inner.generation.get().wrapping_add(1);
        self.inner.generation.set(generation);
        self.inner.clear_pending_decodes();
        *self.inner.current_path.borrow_mut() = Some(path.clone());
        *self.inner.full_res_requested_for.borrow_mut() = None;

        // Take the requested preview before inserting the outgoing image,
        // which could otherwise evict the preview we are about to display.
        let requested = self.inner.take_from_cache(&path);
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

        if let Some(cached) = requested {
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
        if self.inner.current_path.borrow().as_ref() == Some(&path) || self.inner.is_cached(&path) {
            return;
        }

        reserve_preview(
            &mut self.inner.cache.borrow_mut(),
            CACHE_MAX_BYTES,
            MAX_PREVIEW_BYTES,
        );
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

    /// Drop hidden images and invalidate outstanding decodes before playback.
    pub(crate) fn release_images(&self) {
        let generation = self.inner.generation.get().wrapping_add(1);
        self.inner.generation.set(generation);
        self.inner.clear_pending_decodes();
        *self.inner.current_path.borrow_mut() = None;
        *self.inner.current_image.borrow_mut() = None;
        *self.inner.full_res_requested_for.borrow_mut() = None;
        self.inner.cache.borrow_mut().clear();
        self.inner.drain_available_responses();
        self.inner.area.queue_draw();
    }

    pub fn show_message(&self, message: &str) {
        self.release_images();
        self.inner.status.set_text(message);
        self.inner.status.set_visible(true);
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
        self.area
            .set_draw_func(move |_area, context, width, height| {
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

    fn clear_pending_decodes(&self) {
        if let Ok(mut queue) = self.worker_queue.0.lock() {
            queue.clear_pending(self.generation.get());
        }
    }

    fn enqueue_decode(self: &Rc<Self>, request: DecodeRequest) {
        if let Ok(mut queue) = self.worker_queue.0.lock() {
            if queue.closed {
                return;
            }
            queue.push(request);
            self.worker_queue.1.notify_one();
        }
        self.ensure_poll_timer();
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
        if !self.drain_available_responses() {
            return false;
        }

        let busy = self
            .worker_queue
            .0
            .lock()
            .map(|queue| queue.is_busy())
            .unwrap_or(false);
        if !busy {
            // The worker sends under the queue lock. Re-drain after observing
            // idle so a final response cannot race the poll timer stopping.
            let _ = self.drain_available_responses();
        }
        busy
    }

    fn drain_available_responses(&self) -> bool {
        loop {
            let response = match self.response_rx.borrow().try_recv() {
                Ok(response) => response,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            };
            self.handle_response(response);
        }
    }

    fn handle_response(&self, response: DecodeResponse) {
        let is_current = self.current_path.borrow().as_ref() == Some(&response.path);
        // Navigation invalidates both foreground and speculative requests.
        // Discard their buffers before allocating a Cairo surface.
        if response.generation != self.generation.get() || (!is_current && !response.is_prefetch) {
            debug!(path = %response.path.display(), "Discarded stale image decode");
            return;
        }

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
                        if is_current {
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

                if is_current {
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
                } else {
                    self.insert_into_cache(cached);
                }
            }
            Err(error) => {
                if is_current {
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
        cache_preview(&mut self.cache.borrow_mut(), image, CACHE_MAX_BYTES);
    }
}

impl Drop for ImageViewerInner {
    fn drop(&mut self) {
        if let Some(source_id) = self.poll_source.borrow_mut().take() {
            source_id.remove();
        }
        if let Ok(mut queue) = self.worker_queue.0.lock() {
            queue.closed = true;
            queue.clear_pending(self.generation.get());
            self.worker_queue.1.notify_one();
        }
    }
}

/// Copies a Cairo `ARgb32` `ImageSurface` onto the default display clipboard
/// as an un-premultiplied `R8g8b8a8` `gdk::MemoryTexture`.
pub(crate) fn copy_surface_to_clipboard(surface: &mut ImageSurface) -> Result<(), String> {
    surface.flush();
    let width = surface.width();
    let height = surface.height();
    let src_stride = surface.stride();

    let (pixels, dst_stride) = {
        let data = surface
            .data()
            .map_err(|error| format!("Could not read image pixels: {error}"))?;
        cairo_argb32_to_rgba_bytes(&data, width, height, src_stride)?
    };

    let bytes = gtk::glib::Bytes::from_owned(pixels);
    let texture = gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        dst_stride,
    );
    let display =
        gdk::Display::default().ok_or_else(|| "No display available for clipboard.".to_string())?;
    display.clipboard().set_texture(&texture);
    Ok(())
}

fn render_rotated_surface(source: &ImageSurface, rotation_deg: i32) -> Result<ImageSurface, String> {
    let sw = source.width().max(1);
    let sh = source.height().max(1);
    let (dw, dh) = if rotation_deg % 180 == 90 {
        (sh, sw)
    } else {
        (sw, sh)
    };
    let dst = ImageSurface::create(Format::ARgb32, dw, dh)
        .map_err(|error| format!("Could not allocate rotated surface: {error}"))?;
    let cr = Context::new(&dst)
        .map_err(|error| format!("Could not create Cairo context: {error}"))?;
    cr.translate(f64::from(dw) / 2.0, f64::from(dh) / 2.0);
    cr.rotate(f64::from(rotation_deg).to_radians());
    cr.translate(-f64::from(sw) / 2.0, -f64::from(sh) / 2.0);
    cr.set_source_surface(source, 0.0, 0.0)
        .map_err(|error| format!("Could not bind source surface: {error}"))?;
    cr.paint()
        .map_err(|error| format!("Could not paint rotated image: {error}"))?;
    Ok(dst)
}

fn cairo_argb32_to_rgba_bytes(
    source: &[u8],
    width: i32,
    height: i32,
    src_stride: i32,
) -> Result<(Vec<u8>, usize), String> {
    if width <= 0 || height <= 0 {
        return Err("Cannot copy an image with non-positive dimensions.".to_string());
    }
    let width =
        usize::try_from(width).map_err(|_| "Image width is invalid for copying.".to_string())?;
    let height =
        usize::try_from(height).map_err(|_| "Image height is invalid for copying.".to_string())?;
    let src_stride = usize::try_from(src_stride)
        .map_err(|_| "Cairo surface stride is invalid.".to_string())?;
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "Image row is too large.".to_string())?;
    let src_required = src_stride
        .checked_mul(height - 1)
        .and_then(|bytes| bytes.checked_add(row_bytes))
        .ok_or_else(|| "Image pixel buffer is too large.".to_string())?;
    if src_stride < row_bytes || source.len() < src_required {
        return Err("Cairo surface pixel buffer is truncated.".to_string());
    }

    let dst_len = row_bytes
        .checked_mul(height)
        .ok_or_else(|| "Output image buffer is too large.".to_string())?;
    let mut dst = Vec::new();
    dst.try_reserve_exact(dst_len)
        .map_err(|_| "Not enough memory to copy image to clipboard.".to_string())?;
    dst.resize(dst_len, 0u8);

    for y in 0..height {
        let src_row = &source[y * src_stride..y * src_stride + row_bytes];
        let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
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

            let out = &mut dst_row[x * 4..x * 4 + 4];
            out[0] = unpremultiply_channel(r, a);
            out[1] = unpremultiply_channel(g, a);
            out[2] = unpremultiply_channel(b, a);
            out[3] = a;
        }
    }

    Ok((dst, row_bytes))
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

fn decode_worker(
    shared: Arc<(Mutex<WorkerQueue>, Condvar)>,
    response_tx: Sender<DecodeResponse>,
) {
    let (lock, condvar) = &*shared;
    loop {
        let request = {
            let Ok(mut queue) = lock.lock() else {
                break;
            };
            while !queue.closed && queue.foreground.is_none() && queue.prefetch.is_none() {
                let Ok(guard) = condvar.wait(queue) else {
                    return;
                };
                queue = guard;
            }
            if queue.closed {
                break;
            }
            let Some(request) = queue.pop_next() else {
                continue;
            };
            queue.active = true;
            request
        };

        // GdkPixbuf calls are synchronous. Check between expensive stages
        // without holding the queue lock during file I/O or pixel processing.
        let cancelled = || {
            lock.lock()
                .map_or(true, |queue| queue.cancelled(request.generation))
        };
        let result = decode_image(&request, cancelled).transpose();
        let Ok(mut queue) = lock.lock() else {
            break;
        };
        queue.active = false;
        if queue.cancelled(request.generation) {
            // After an interrupted load, coalesce key repeats before opening
            // another file. The deadline is fixed so holding a key cannot
            // postpone decoding indefinitely. Normal loads never wait.
            if queue.foreground.is_some() {
                let _ = condvar.wait_timeout_while(queue, INTERRUPTED_DECODE_DELAY, |q| {
                    !q.closed && q.foreground.is_some()
                });
            }
            continue;
        }
        if let Some(result) = result {
            let response = DecodeResponse {
                path: request.path,
                generation: request.generation,
                is_prefetch: request.is_prefetch,
                result,
            };
            if response_tx.send(response).is_err() {
                break;
            }
        }
    }
}

fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

fn decode_image(
    request: &DecodeRequest,
    cancelled: impl Fn() -> bool,
) -> Result<Option<RawImage>, String> {
    let (target_pixbuf, original_width, original_height, is_full_res) =
        if is_svg_path(&request.path) {
            // Rasterize SVG vectors crisply at up to preview bounds via librsvg.
            let (max_w, max_h) = request
                .max_size
                .unwrap_or((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT));
            let pixbuf = Pixbuf::from_file_at_scale(&request.path, max_w, max_h, true)
                .map_err(|error| error.to_string())?;
            let w = pixbuf.width().max(1);
            let h = pixbuf.height().max(1);
            (pixbuf, w, h, true)
        } else {
            let pixbuf = Pixbuf::from_file(&request.path).map_err(|error| error.to_string())?;
            if cancelled() {
                return Ok(None);
            }
            let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
            let original_width = oriented.width().max(1);
            let original_height = oriented.height().max(1);

            let (target, is_full) = match request.max_size {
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
            (target, original_width, original_height, is_full)
        };

    if cancelled() {
        return Ok(None);
    }
    let width = target_pixbuf.width();
    let height = target_pixbuf.height();
    let has_alpha = target_pixbuf.has_alpha();
    let channels = target_pixbuf.n_channels();
    let source_stride = target_pixbuf.rowstride();
    let (pixels, stride) = {
        // SAFETY: `target_pixbuf` is a fresh worker-local value. No other pixel
        // slice or reference is retained, and no Pixbuf method is called while
        // the returned slice is alive. The conversion reads without mutating it.
        let src_pixels = unsafe { target_pixbuf.pixels() };
        to_cairo_pixels(
            src_pixels,
            width,
            height,
            source_stride,
            channels,
            has_alpha,
        )?
    };

    Ok(Some(RawImage {
        path: request.path.clone(),
        width,
        height,
        stride,
        pixels,
        original_width,
        original_height,
        is_full_res,
    }))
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
    use super::{
        cairo_argb32_to_rgba_bytes, fit_zoom, minimum_zoom_for_fit, premultiply_channel,
        to_cairo_pixels, DecodeRequest, WorkerQueue,
    };
    use std::path::PathBuf;

    fn preview(name: &str, width: i32) -> super::CachedImage {
        super::CachedImage {
            path: name.into(),
            surface: super::ImageSurface::create(super::Format::ARgb32, width, 1).expect("surface"),
            original_width: width,
            original_height: 1,
            is_full_res: true,
        }
    }

    #[test]
    fn preview_cache_enforces_byte_budget_and_replaces_duplicates() {
        let mut cache = super::VecDeque::new();
        for name in ["a", "b", "c"] {
            super::cache_preview(&mut cache, preview(name, 2), 16);
        }
        assert_eq!(cache.len(), 2);
        assert_eq!(cache[0].path, PathBuf::from("b"));
        super::cache_preview(&mut cache, preview("b", 1), 16);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache[1].pixel_bytes(), 4);
        super::cache_preview(&mut cache, preview("d", 5), 16);
        assert_eq!(cache.len(), 2);
        super::cache_preview(&mut cache, preview("e", 4), 16);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].path, PathBuf::from("e"));
    }

    #[test]
    fn prefetch_reserves_space_before_decoding() {
        let mut cache = super::VecDeque::new();
        for name in ["a", "b", "c"] {
            super::cache_preview(&mut cache, preview(name, 2), 24);
        }
        super::reserve_preview(&mut cache, 24, 16);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].path, PathBuf::from("c"));
        super::reserve_preview(&mut cache, 24, 24);
        assert!(cache.is_empty());
    }

    #[test]
    fn preview_cache_still_limits_small_images() {
        let mut cache = super::VecDeque::new();
        for name in ["a", "b", "c", "d"] {
            super::cache_preview(&mut cache, preview(name, 1), super::CACHE_MAX_BYTES);
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache[0].path, PathBuf::from("b"));
    }

    #[test]
    fn converts_cairo_argb32_back_to_unpremultiplied_rgba_for_clipboard() {
        let pixel: u32 = (128 << 24) | (100 << 16) | (50 << 8) | 25;
        let (rgba, stride) =
            cairo_argb32_to_rgba_bytes(&pixel.to_ne_bytes(), 1, 1, 4).expect("convert");
        assert_eq!(stride, 4);
        assert_eq!(rgba[3], 128);
        assert!((i16::from(rgba[0]) - 200).abs() <= 2);
        assert!((i16::from(rgba[1]) - 100).abs() <= 2);
        assert!((i16::from(rgba[2]) - 50).abs() <= 2);
    }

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

    #[test]
    fn worker_queue_coalesces_requests_and_prioritizes_foreground() {
        let mut queue = WorkerQueue::default();
        queue.push(DecodeRequest {
            path: PathBuf::from("prefetch1.png"),
            max_size: None,
            generation: 1,
            is_prefetch: true,
        });
        queue.push(DecodeRequest {
            path: PathBuf::from("first.png"),
            max_size: None,
            generation: 1,
            is_prefetch: false,
        });
        queue.push(DecodeRequest {
            path: PathBuf::from("latest.png"),
            max_size: None,
            generation: 2,
            is_prefetch: false,
        });

        let first_popped = queue.pop_next().expect("foreground request first");
        assert_eq!(first_popped.path, PathBuf::from("latest.png"));
        let second_popped = queue.pop_next().expect("prefetch request second");
        assert_eq!(second_popped.path, PathBuf::from("prefetch1.png"));
        assert!(queue.pop_next().is_none());
    }

    #[test]
    fn navigation_cancels_active_decode_even_on_a_cache_hit() {
        let mut queue = WorkerQueue::default();
        assert!(!queue.cancelled(0));
        queue.clear_pending(1);
        assert!(queue.cancelled(0));
        assert!(!queue.cancelled(1));
        queue.closed = true;
        assert!(queue.cancelled(1));
    }

    #[test]
    fn converts_multicolor_rows_with_padding_and_optional_alpha() {
        let src = [
            1, 2, 3, 0, 4, 5, 6, 255, 9, 9, 9, 9, 7, 8, 9, 128, 10, 11, 12, 255,
        ];
        let (pixels, _) = to_cairo_pixels(&src, 2, 2, 12, 4, true).expect("rgba");
        assert_eq!(
            pixels,
            [0, 0, 0, 0, 6, 5, 4, 255, 5, 4, 4, 128, 12, 11, 10, 255]
        );
        let (opaque, _) = to_cairo_pixels(&src, 2, 2, 12, 4, false).expect("opaque");
        assert_eq!(
            opaque,
            [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
        );
    }

    #[test]
    fn converts_rgb_and_rgba_pixels_safely_for_cairo() {
        let (rgb, stride) =
            to_cairo_pixels(&[10, 20, 30], 1, 1, 3, 3, false).expect("convert rgb");
        assert_eq!(stride, 4);
        assert_eq!(rgb, vec![30, 20, 10, 255]);

        let (rgba, stride) =
            to_cairo_pixels(&[200, 100, 50, 128], 1, 1, 4, 4, true).expect("convert rgba");
        assert_eq!(stride, 4);
        assert_eq!(rgba, vec![25, 50, 100, 128]);
        assert_eq!(premultiply_channel(200, 128), 100);
    }

    #[test]
    fn accepts_omitted_last_row_padding_and_rejects_truncated_buffers() {
        let source = [10, 20, 30, 0, 40, 50, 60];
        let (pixels, stride) =
            to_cairo_pixels(&source, 1, 2, 4, 3, false).expect("omitted last-row padding");
        assert_eq!(stride, 4);
        assert_eq!(pixels, vec![30, 20, 10, 255, 60, 50, 40, 255]);

        assert!(to_cairo_pixels(&[10, 20], 1, 1, 3, 3, false).is_err());
        assert!(to_cairo_pixels(&[10, 20, 30], 0, 1, 3, 3, false).is_err());
        assert!(to_cairo_pixels(&[10, 20, 30], 1, 1, 3, 2, false).is_err());
    }
}
