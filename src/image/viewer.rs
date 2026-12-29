//! Asynchronous image viewer widget with preview/full-resolution decoding,
//! bounded LRU cache, pointer-centered zoom, drag pan, rotation, and clipboard
//! copy support.

mod decode;

use crate::library::FileVersion;
use decode::decode_image;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Poll, Waker};
use std::thread;
use std::time::Duration;

use gtk::cairo::{Context, Filter, Format, ImageSurface};
use gtk::gdk;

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

struct DecodeRequest {
    path: PathBuf,
    max_size: Option<(i32, i32)>,
    generation: u64,
    is_prefetch: bool,
}

struct RawImage {
    version: FileVersion,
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
    preview: bool,
    path: PathBuf,
    generation: u64,
    is_prefetch: bool,
    result: Result<RawImage, String>,
}

pub(crate) struct CachedImage {
    version: FileVersion,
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
    ready: VecDeque<DecodeResponse>,
    waiter: Option<Waker>,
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
        self.ready.clear();
        self.foreground = None;
        self.prefetch = None;
    }

    fn pop_next(&mut self) -> Option<DecodeRequest> {
        self.foreground.take().or_else(|| self.prefetch.take())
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

#[cfg(feature = "image-edit")]
type EditReady = Box<dyn FnOnce(ImageSurface, FileVersion)>;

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
    started: Cell<bool>,
    #[cfg(feature = "image-edit")]
    edit_ready: RefCell<Option<EditReady>>,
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
            started: Cell::new(false),
            #[cfg(feature = "image-edit")]
            edit_ready: RefCell::new(None),
        });

        inner.install_drawing();
        inner.install_gestures();

        Self { inner }
    }

    pub fn widget(&self) -> Overlay {
        self.inner.overlay.clone()
    }

    pub(crate) fn source_version(&self, path: &Path) -> Option<FileVersion> {
        self.inner
            .current_image
            .borrow()
            .as_ref()
            .filter(|i| i.path == path)
            .map(|i| i.version)
    }

    /// Original oriented dimensions, even when displaying a reduced preview.
    pub(crate) fn dimensions(&self, path: &Path) -> Option<(i32, i32)> {
        let current = self.inner.current_image.borrow();
        let image = current.as_ref().filter(|image| image.path == path)?;
        Some((image.original_width, image.original_height))
    }

    /// Removes `path` from the preview cache so the next `load` decodes it
    /// fresh from disk (used when an edited image overwrites an existing file
    /// or when a file is moved to trash).
    pub fn invalidate_cache(&self, path: &Path) {
        self.inner
            .cache
            .borrow_mut()
            .retain(|entry| entry.path != path);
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
    /// resolution is requested when zooming beyond it or opening the editor.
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

        self.inner.status.set_text("Loading image…");
        self.inner.status.set_visible(true);
        self.inner.area.queue_draw();
        if let Some(cached) = requested {
            let weak = Rc::downgrade(&self.inner);
            gtk::glib::MainContext::default().spawn_local(async move {
                let version = cached.version;
                let candidate = path.clone();
                let valid = matches!(
                    gtk::gio::spawn_blocking(move || version.check(&candidate)).await,
                    Ok(Ok(()))
                );
                let Some(inner) = weak.upgrade() else { return };
                if generation != inner.generation.get()
                    || inner.full_res_requested_for.borrow().is_some()
                {
                    return;
                }
                if valid {
                    inner.current_image.replace(Some(cached));
                    inner.status.set_visible(false);
                    inner.area.queue_draw();
                } else {
                    Self { inner }.request_preview(path, generation);
                }
            });
            return;
        }
        self.request_preview(path, generation);
    }

    fn request_preview(&self, path: PathBuf, generation: u64) {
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

    /// Reuse only native raster pixels. The viewer rasterizes SVG at preview size.
    #[cfg(feature = "image-edit")]
    pub(crate) fn prepare_edit(
        &self,
        path: PathBuf,
        ready: impl FnOnce(ImageSurface, FileVersion) + 'static,
    ) {
        let inner = &self.inner;
        if inner.current_path.borrow().as_ref() != Some(&path)
            || inner.edit_ready.borrow().is_some()
        {
            return;
        }
        inner.cache.borrow_mut().clear();
        let svg = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let full = inner
            .current_image
            .borrow()
            .as_ref()
            .filter(|i| !svg && i.is_full_res && i.path == path)
            .map(|i| (i.surface.clone(), i.version));
        if let Some((surface, version)) = full {
            inner.generation.set(inner.generation.get().wrapping_add(1));
            inner.clear_pending_decodes();
            let generation = inner.generation.get();
            let weak = Rc::downgrade(inner);
            gtk::glib::MainContext::default().spawn_local(async move {
                let check_path = path.clone();
                let valid = matches!(
                    gtk::gio::spawn_blocking(move || version.check(&check_path)).await,
                    Ok(Ok(()))
                );
                let Some(inner) = weak.upgrade() else { return };
                if inner.generation.get() != generation {
                    return;
                }
                if valid {
                    ready(surface, version);
                } else {
                    inner.current_image.take();
                    Self { inner }.request_editor_decode(path, Box::new(ready));
                }
            });
            return;
        }
        self.request_editor_decode(path, Box::new(ready));
    }

    #[cfg(feature = "image-edit")]
    fn request_editor_decode(&self, path: PathBuf, ready: EditReady) {
        let inner = &self.inner;
        inner.status.set_text("Opening editor…");
        inner.status.set_visible(true);
        // A zoom request already in flight can supply the very same pixels.
        if inner.full_res_requested_for.borrow().as_ref() != Some(&path) {
            // Keep the same generation so a WebP preview in flight can
            // finish and hand its original to the next foreground request.
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("webp"))
            {
                if let Ok(mut queue) = inner.worker_queue.0.lock() {
                    queue.prefetch = None;
                }
            } else {
                inner.generation.set(inner.generation.get().wrapping_add(1));
                inner.clear_pending_decodes();
            }
            *inner.full_res_requested_for.borrow_mut() = Some(path.clone());
            if !inner.enqueue_decode(DecodeRequest {
                path,
                max_size: None,
                generation: inner.generation.get(),
                is_prefetch: false,
            }) {
                inner.full_res_requested_for.take();
                return;
            }
        }
        inner.edit_ready.replace(Some(ready));
    }

    /// Validate an explicit open before asking to discard an editor session.
    pub(crate) async fn prepare_open(
        path: PathBuf,
        cancel: gtk::gio::Cancellable,
    ) -> Result<CachedImage, String> {
        let raw = gtk::gio::spawn_blocking(move || {
            decode_image(
                &DecodeRequest {
                    path,
                    max_size: Some((PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT)),
                    generation: 0,
                    is_prefetch: true,
                },
                || cancel.is_cancelled(),
                &mut None,
            )
        })
        .await
        .map_err(|_| "Image worker failed.")??
        .ok_or("Open cancelled.")?;
        Ok(CachedImage {
            version: raw.version,
            path: raw.path,
            surface: ImageSurface::create_for_data(
                raw.pixels,
                Format::ARgb32,
                raw.width,
                raw.height,
                raw.stride,
            )
            .map_err(|e| e.to_string())?,
            original_width: raw.original_width,
            original_height: raw.original_height,
            is_full_res: raw.is_full_res,
        })
    }

    pub(crate) fn stage_open(&self, image: CachedImage) -> Result<(), String> {
        image.version.check(&image.path)?;
        self.inner.insert_into_cache(image);
        Ok(())
    }

    #[cfg(feature = "image-edit")]
    pub(crate) fn finish_edit(&self) {
        // An immediate Edit can cancel the initial preview before it arrives.
        let oversized = self
            .inner
            .current_image
            .borrow()
            .as_ref()
            .filter(|image| {
                image.is_full_res
                    && (image.surface.width() > PREVIEW_MAX_WIDTH
                        || image.surface.height() > PREVIEW_MAX_HEIGHT)
            })
            .map(|image| image.path.clone());
        if let Some(path) = oversized.filter(|_| self.inner.view.borrow().zoom == 0.0) {
            self.load(path);
        }
    }

    pub fn fit(&self) {
        self.inner.fit();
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

    fn fit(&self) {
        let mut view = self.view.borrow_mut();
        view.zoom = 0.0;
        view.pan_x = 0.0;
        view.pan_y = 0.0;
        view.drag_start_pan = None;
        drop(view);
        self.area.queue_draw();
    }

    fn install_gestures(self: &Rc<Self>) {
        let middle = gtk::GestureClick::new();
        middle.set_button(gdk::BUTTON_MIDDLE);
        let weak = Rc::downgrade(self);
        middle.connect_released(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.fit();
            }
        });
        self.area.add_controller(middle);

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
        #[cfg(feature = "image-edit")]
        self.edit_ready.take();
        if let Ok(mut queue) = self.worker_queue.0.lock() {
            queue.clear_pending(self.generation.get());
            self.worker_queue.1.notify_one();
        }
    }

    fn enqueue_decode(self: &Rc<Self>, request: DecodeRequest) -> bool {
        if !self.started.get() && !self.start_worker() {
            self.status.set_text("Could not start image decoder.");
            self.status.set_visible(true);
            return false;
        }
        let Ok(mut queue) = self.worker_queue.0.lock() else {
            return false;
        };
        if queue.closed {
            return false;
        }
        queue.push(request);
        self.worker_queue.1.notify_one();
        true
    }

    fn start_worker(self: &Rc<Self>) -> bool {
        let shared = Arc::clone(&self.worker_queue);
        if let Err(error) = thread::Builder::new()
            .name("image-decode-worker".to_string())
            .spawn(move || decode_worker(shared))
        {
            warn!(%error, "Could not spawn image decoder");
            return false;
        }
        self.started.set(true);
        let weak = Rc::downgrade(self);
        let shared = Arc::clone(&self.worker_queue);
        gtk::glib::MainContext::default().spawn_local(async move {
            // Register and check under one lock so completion cannot be missed.
            while let Some(response) = std::future::poll_fn(|cx| {
                let Ok(mut queue) = shared.0.lock() else {
                    return Poll::Ready(None);
                };
                if queue.closed {
                    return Poll::Ready(None);
                }
                if let Some(response) = queue.ready.pop_front() {
                    return Poll::Ready(Some(response));
                }
                queue.waiter = Some(cx.waker().clone());
                Poll::Pending
            })
            .await
            {
                let Some(inner) = weak.upgrade() else { break };
                inner.handle_response(response);
            }
        });
        true
    }

    fn handle_response(&self, response: DecodeResponse) {
        let is_current = self.current_path.borrow().as_ref() == Some(&response.path);
        // Navigation invalidates both foreground and speculative requests.
        // Discard their buffers before allocating a Cairo surface.
        if response.generation != self.generation.get() || (!is_current && !response.is_prefetch) {
            debug!(path = %response.path.display(), "Discarded stale image decode");
            return;
        }

        let waiting_for_full = response.preview && self.full_res_requested_for.borrow().is_some();
        if response.is_prefetch && self.full_res_requested_for.borrow().is_some() {
            return;
        }
        if is_current && !response.is_prefetch && !waiting_for_full {
            self.full_res_requested_for.take();
        }
        #[cfg(feature = "image-edit")]
        let ready = if is_current && !response.is_prefetch && !waiting_for_full {
            self.edit_ready.take()
        } else {
            None
        };
        #[cfg(feature = "image-edit")]
        let editing = ready.is_some();
        #[cfg(not(feature = "image-edit"))]
        let editing = false;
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
                            self.status.set_text(if editing {
                                "Could not open the full-resolution image in the editor."
                            } else {
                                "Could not display decoded image."
                            });
                            self.status.set_visible(true);
                        }
                        return;
                    }
                };

                #[cfg(feature = "image-edit")]
                let edit = ready.map(|callback| (callback, surface.clone()));
                #[cfg(feature = "image-edit")]
                if self
                    .current_image
                    .borrow()
                    .as_ref()
                    .is_some_and(|img| img.version == raw.version)
                    && (self.view.borrow().zoom < FULL_RESOLUTION_ZOOM_THRESHOLD
                        || raw
                            .path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("svg")))
                {
                    // Keep the viewer's preview and transform. Only the editor
                    // owns the large original, so closing releases it.
                    if let Some((callback, original)) = edit {
                        self.status.set_visible(false);
                        callback(original, raw.version);
                        return;
                    }
                }
                let cached = CachedImage {
                    version: raw.version,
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
                    if waiting_for_full {
                        self.area.queue_draw();
                        return;
                    }
                    self.status.set_visible(false);
                    self.area.queue_draw();
                    #[cfg(feature = "image-edit")]
                    if let Some((callback, original)) = edit {
                        callback(original, raw.version);
                    }
                } else {
                    self.insert_into_cache(cached);
                }
            }
            Err(error) => {
                if is_current {
                    warn!(path = %response.path.display(), %error, "Image decode failed");
                    let message = if editing {
                        "Could not open the editor. The full-resolution image could not be decoded."
                    } else {
                        "Could not decode image."
                    };
                    self.status.set_text(&format!("{message}\n{error}"));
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
        if let Ok(mut queue) = self.worker_queue.0.lock() {
            queue.closed = true;
            if let Some(waiter) = queue.waiter.take() {
                waiter.wake();
            }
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

    let mut converted = Err("No clipboard pixels.".to_string());
    surface
        .with_data(|data| {
            converted = cairo_argb32_to_rgba_bytes(data, width, height, src_stride);
        })
        .map_err(|error| format!("Could not read image pixels: {error}"))?;
    let (pixels, dst_stride) = converted?;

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

fn render_rotated_surface(
    source: &ImageSurface,
    rotation_deg: i32,
) -> Result<ImageSurface, String> {
    let sw = source.width().max(1);
    let sh = source.height().max(1);
    let (dw, dh) = if rotation_deg % 180 == 90 {
        (sh, sw)
    } else {
        (sw, sh)
    };
    let dst = ImageSurface::create(Format::ARgb32, dw, dh)
        .map_err(|error| format!("Could not allocate rotated surface: {error}"))?;
    let cr =
        Context::new(&dst).map_err(|error| format!("Could not create Cairo context: {error}"))?;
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
    let (pixels, stride) = super::pixels::convert_pixels(source, width, height, src_stride, true)?;
    Ok((pixels, stride as usize))
}

fn decode_worker(shared: Arc<(Mutex<WorkerQueue>, Condvar)>) {
    let (lock, condvar) = &*shared;
    let mut native: Option<decode::Native> = None;
    loop {
        let request = {
            let Ok(mut queue) = lock.lock() else {
                break;
            };
            while !queue.closed && queue.foreground.is_none() && queue.prefetch.is_none() {
                if let Some(n) = &native {
                    let left = n
                        .expires
                        .saturating_duration_since(std::time::Instant::now());
                    if queue.cancelled(n.generation) || left.is_zero() {
                        native = None;
                        continue;
                    }
                    let Ok((guard, _)) = condvar.wait_timeout(queue, left) else {
                        return;
                    };
                    queue = guard;
                    continue;
                }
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

            request
        };

        // GdkPixbuf calls are synchronous. Check between expensive stages
        // without holding the queue lock during file I/O or pixel processing.
        let cancelled = || {
            lock.lock()
                .map_or(true, |queue| queue.cancelled(request.generation))
        };
        if native.as_ref().is_some_and(|n| {
            n.generation != request.generation || n.expires <= std::time::Instant::now()
        }) {
            native = None;
        }
        let result = decode_image(&request, cancelled, &mut native).transpose();
        let Ok(mut queue) = lock.lock() else {
            break;
        };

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
                preview: request.max_size.is_some(),
                path: request.path,
                generation: request.generation,
                is_prefetch: request.is_prefetch,
                result,
            };
            queue.ready.push_back(response);
            if let Some(waiter) = queue.waiter.take() {
                drop(queue);
                waiter.wake();
            }
        }
    }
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
        cairo_argb32_to_rgba_bytes, fit_zoom, minimum_zoom_for_fit, DecodeRequest, WorkerQueue,
    };
    use crate::image::pixels::{premultiply_channel, to_cairo_pixels};
    use std::path::PathBuf;

    #[cfg(feature = "image-edit")]
    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn stale_cache_and_early_edit() {
        use super::ImageViewer;
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        use std::{
            cell::Cell,
            fs,
            rc::Rc,
            time::{Duration, Instant},
        };

        gtk::init().unwrap();
        let context = gtk::glib::MainContext::default();
        let wait = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < Duration::from_secs(10), "viewer timeout");
                context.block_on(gtk::glib::timeout_future(Duration::from_millis(15)));
            }
        };
        let dir = std::env::temp_dir().join(format!("mm-viewer-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("image.png");
        let other = dir.join("other.png");
        let make = |p: &PathBuf, w, h| {
            let pix = Pixbuf::new(Colorspace::Rgb, false, 8, w, h).unwrap();
            pix.fill(0xff0000ff);
            pix.savev(p, "png", &[]).unwrap();
        };
        let viewer = ImageViewer::new();
        let size = || {
            viewer
                .inner
                .current_image
                .borrow()
                .as_ref()
                .map(|i| (i.surface.width(), i.surface.height()))
        };
        for (p, w, h) in [(&path, 160, 96), (&other, 78, 45), (&path, 41, 29)] {
            make(p, w, h);
            viewer.load(p.clone());
            wait(&|| size() == Some((w, h)));
        }
        fs::write(&other, b"invalid PNG").unwrap();
        assert!(context
            .block_on(ImageViewer::prepare_open(
                other.clone(),
                gtk::gio::Cancellable::new()
            ))
            .is_err());
        assert_eq!(size(), Some((41, 29)));

        make(&other, 3200, 1800);
        viewer.load(other.clone());
        let ready = Rc::new(Cell::new(None));
        let result = ready.clone();
        viewer.prepare_edit(other, move |surface, _| {
            result.set(Some((surface.width(), surface.height())))
        });
        wait(&|| ready.get().is_some());
        assert_eq!(ready.get(), Some((3200, 1800)));
        viewer.finish_edit();
        wait(&|| size() == Some((2560, 1440)));
        fs::remove_dir_all(dir).unwrap();
    }

    fn preview(name: &str, width: i32) -> super::CachedImage {
        super::CachedImage {
            version: crate::library::FileVersion::read(std::path::Path::new("Cargo.toml")).unwrap(),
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
        let (rgb, stride) = to_cairo_pixels(&[10, 20, 30], 1, 1, 3, 3, false).expect("convert rgb");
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
