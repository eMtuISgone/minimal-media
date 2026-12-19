//! Import a bounded, shared image into the current document.
use super::{ImageEditorInner, TopMode};
use crate::image::edit_model::{CanvasPoint, EditOp, InsertedImage};
use crate::image::edit_render::oriented_surface;
use gtk::{
    cairo::{self, ImageSurface},
    gdk,
    gdk_pixbuf::Pixbuf,
    gio, glib,
    prelude::*,
};
use std::rc::Rc;

// At most 16 MiB of retained ARGB pixels per inserted image.
const MAX_EDGE: i32 = 2048;

async fn decode(file: gio::File, edge: i32) -> Result<ImageSurface, String> {
    let path = file.path().ok_or("Only local images are supported")?;
    let (_, w, h) = Pixbuf::file_info_future(path)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Unsupported image format")?;
    let limit = edge.min(w.max(h)).max(1);
    let stream = file
        .read_future(glib::Priority::DEFAULT)
        .await
        .map_err(|e| e.to_string())?;
    let image = Pixbuf::from_stream_at_scale_future(&stream, limit, limit, true)
        .await
        .map_err(|e| e.to_string())?;
    if image.width() > limit || image.height() > limit {
        return Err("Image decoder exceeded the requested size".into());
    }
    oriented_surface(image)
}

// GDK downloads premultiplied native-endian ARGB directly into Cairo.
// Resample before recording the operation, so undo retains only the bounded surface.
fn clipboard_surface(texture: gdk::Texture, limit: i32) -> Result<ImageSurface, String> {
    let (w, h) = (texture.width(), texture.height());
    // TextureExtManual::download checks the byte count as a signed i32.
    if w.checked_mul(h).and_then(|n| n.checked_mul(4)).is_none() {
        return Err("Clipboard image is too large".into());
    }
    let mut source =
        ImageSurface::create(cairo::Format::ARgb32, w, h).map_err(|e| e.to_string())?;
    let stride = source.stride() as usize;
    texture.download(&mut source.data().map_err(|e| e.to_string())?, stride);
    drop(texture);
    if w.max(h) <= limit {
        return Ok(source);
    }
    let ratio = f64::from(limit) / f64::from(w.max(h));
    let scaled = |n| (f64::from(n) * ratio).round().max(1.) as i32;
    let (sw, sh) = (scaled(w), scaled(h));
    let surface = ImageSurface::create(cairo::Format::ARgb32, sw, sh).map_err(|e| e.to_string())?;
    let cr = cairo::Context::new(&surface).map_err(|e| e.to_string())?;
    cr.scale(f64::from(sw) / f64::from(w), f64::from(sh) / f64::from(h));
    cr.set_source_surface(&source, 0., 0.)
        .map_err(|e| e.to_string())?;
    cr.source().set_extend(cairo::Extend::Pad);
    cr.source().set_filter(cairo::Filter::Good);
    cr.paint().map_err(|e| e.to_string())?;
    Ok(surface)
}

impl ImageEditorInner {
    pub(super) fn cancel_insert(&self) {
        if let Some(task) = self.insert_task.take() {
            task.abort();
        }
    }

    fn insert_limit(&self) -> Option<i32> {
        if self.insert_task.borrow().is_some() {
            return None;
        }
        let (w, h) = self.document.borrow().as_ref()?.current_dimensions();
        Some(w.max(h).min(MAX_EDGE))
    }

    pub(super) fn paste_image(self: &Rc<Self>) {
        let Some(edge) = self.insert_limit() else {
            return;
        };
        let read = self.root.clipboard().read_texture_future();
        self.status_label.set_text("Reading clipboard…");
        self.start_insert(async move {
            let texture = read
                .await
                .map_err(|_| "No readable image on the clipboard")?
                .ok_or("No image on the clipboard")?;
            clipboard_surface(texture, edge).map(Some)
        });
    }

    pub(super) fn choose_image(self: &Rc<Self>) {
        let Some(edge) = self.insert_limit() else {
            return;
        };
        let dialog = gtk::FileDialog::builder().title("Insert image").build();
        if let Some(dir) = self.source_path.borrow().as_ref().and_then(|p| p.parent()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
        }
        let parent = self.root.root().and_downcast::<gtk::Window>();
        let pick = dialog.open_future(parent.as_ref());
        let weak = Rc::downgrade(self);
        self.start_insert(async move {
            match pick.await {
                Ok(file) => {
                    if let Some(inner) = weak.upgrade() {
                        inner.status_label.set_text("Loading image…");
                    }
                    decode(file, edge).await.map(Some)
                }
                Err(e)
                    if e.matches(gtk::DialogError::Dismissed)
                        || e.matches(gtk::DialogError::Cancelled) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e.to_string()),
            }
        });
    }

    fn start_insert(
        self: &Rc<Self>,
        load: impl std::future::Future<Output = Result<Option<ImageSurface>, String>> + 'static,
    ) {
        let weak = Rc::downgrade(self);
        let task = glib::MainContext::default().spawn_local(async move {
            let result = load.await;
            let Some(inner) = weak.upgrade() else { return };
            inner.insert_task.take();
            match result {
                Ok(Some(surface)) => inner.insert_image(surface),
                Ok(None) => {}
                Err(e) => inner
                    .status_label
                    .set_text(&format!("Could not insert image: {e}")),
            }
        });
        self.insert_task.replace(Some(task));
    }

    fn insert_image(&self, surface: ImageSurface) {
        let Some(((w, h), index)) = self
            .document
            .borrow()
            .as_ref()
            .map(|doc| (doc.current_dimensions(), doc.ops().len()))
        else {
            return;
        };
        let (w, h) = (f64::from(w), f64::from(h));
        let (iw, ih) = (f64::from(surface.width()), f64::from(surface.height()));
        let scale = (w / iw * 0.5).min(h / ih * 0.5).min(1.);
        let start = CanvasPoint::new((w - iw * scale) / 2., (h - ih * scale) / 2.);
        let end = CanvasPoint::new(w - start.x, h - start.y);
        if self.top_mode.get() == TopMode::Crop {
            self.reset_top_mode_to_pan();
        }
        self.set_draw_tool_selection(None);
        self.push_op(EditOp::Image {
            image: InsertedImage(surface),
            start,
            end,
        });
        self.select_new_object(index);
        self.status_label
            .set_text("Drag to move · Drag corners or right-drag to resize");
    }
}
