//! Import a bounded, shared image into the current document.
use super::ImageEditorInner;
use crate::image::edit_model::{CanvasPoint, EditOp, InsertedImage};
use crate::image::edit_render::oriented_surface;
use gtk::{cairo::ImageSurface, gdk_pixbuf::Pixbuf, gio, glib, prelude::*};
use std::rc::Rc;

// At most 16 MiB of retained ARGB pixels per inserted image.
const MAX_EDGE: i32 = 2048;

async fn decode(file: gio::File, edge: i32) -> Result<ImageSurface, String> {
    let path = file.path().ok_or("Only local images are supported")?;
    let (_, w, h) = Pixbuf::file_info_future(path)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Unsupported image format")?;
    let limit = edge.min(MAX_EDGE).min(w.max(h)).max(1);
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

impl ImageEditorInner {
    pub(super) fn cancel_insert(&self) {
        if let Some(task) = self.insert_task.take() {
            task.abort();
        }
    }

    pub(super) fn choose_image(self: &Rc<Self>) {
        if self.insert_task.borrow().is_some() {
            return;
        }
        let Some((w, h)) = self
            .document
            .borrow()
            .as_ref()
            .map(|doc| doc.current_dimensions())
        else {
            return;
        };
        let dialog = gtk::FileDialog::builder().title("Insert image").build();
        if let Some(dir) = self.source_path.borrow().as_ref().and_then(|p| p.parent()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
        }
        let parent = self.root.root().and_downcast::<gtk::Window>();
        let pick = dialog.open_future(parent.as_ref());
        let weak = Rc::downgrade(self);
        let task = glib::MainContext::default().spawn_local(async move {
            let result = match pick.await {
                Ok(file) => {
                    if let Some(inner) = weak.upgrade() {
                        inner.status_label.set_text("Loading image…");
                    }
                    decode(file, w.max(h)).await.map(Some)
                }
                Err(e)
                    if e.matches(gtk::DialogError::Dismissed)
                        || e.matches(gtk::DialogError::Cancelled) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e.to_string()),
            };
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
        self.set_draw_tool_selection(None);
        self.push_op(EditOp::Image {
            image: InsertedImage(surface),
            start,
            end,
        });
        self.select_inserted_image(index);
        self.status_label
            .set_text("Drag to move · Drag corners or right-drag to resize");
    }
}
