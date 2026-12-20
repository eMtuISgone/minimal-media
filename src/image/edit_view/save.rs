//! Safe save dialog, overwrite confirmation, clipboard copy, and dirty-close
//! confirmation workflows for [`ImageEditorInner`].

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::gio;
use gtk::prelude::*;
use gtk::{AlertDialog, FileDialog};
use tracing::{info, warn};

use super::ImageEditorInner;
use crate::image::edit_model::{default_edited_output_path, EditDocument};
use crate::image::edit_render::{
    output::encode, preferred_fallback_extension, resolve_writable_format, WritableImageFormat,
};
use crate::image::pixels::PackedPixels;
use crate::image::viewer::copy_surface_to_clipboard;

impl ImageEditorInner {
    pub(super) fn copy_to_clipboard(&self) {
        self.finish_text(true);
        let result = {
            let mut surface_ref = self.rendered_surface.borrow_mut();
            match surface_ref.as_mut() {
                Some(surface) => copy_surface_to_clipboard(surface),
                None => Err("No image is loaded to copy.".to_string()),
            }
        };

        match result {
            Ok(()) => {
                info!("Copied edited image to clipboard");
                self.status_label.set_text("Copied to clipboard");
            }
            Err(error) => {
                warn!(%error, "Could not copy edited image to clipboard");
                self.status_label.set_text(&error);
            }
        }
    }

    pub(super) fn open_save_dialog(self: &Rc<Self>) {
        self.finish_text(true);
        if self.saving.get() {
            return;
        }
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };

        let fallback = preferred_fallback_extension(&source);
        let default_path = default_edited_output_path(&source, fallback.as_deref());
        let default_name = default_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "edited.png".to_string());

        let dialog = FileDialog::builder()
            .title("Save edited image")
            .initial_name(&default_name)
            .build();
        if let Some(parent) = source.parent().filter(|p| !p.as_os_str().is_empty()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(parent)));
        }

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        dialog.save(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |result| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(file) => match file.path() {
                        Some(destination) => inner.confirm_and_save(destination),
                        None => inner
                            .status_label
                            .set_text("Only local destination files are supported."),
                    },
                    Err(error) => info!(%error, "Save edited image dialog cancelled or failed"),
                }
            },
        );
    }

    fn confirm_and_save(self: &Rc<Self>, destination: PathBuf) {
        let format = match resolve_writable_format(&destination) {
            Ok(format) => format,
            Err(error) => {
                self.status_label.set_text(&error);
                return;
            }
        };

        if fs::symlink_metadata(&destination).is_ok() {
            let file_name = destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| destination.display().to_string());
            let alert = AlertDialog::builder()
                .message("Overwrite existing file?")
                .detail(format!(
                    "\"{file_name}\" already exists. Replacing it cannot be undone."
                ))
                .modal(true)
                .cancel_button(0)
                .default_button(0)
                .build();
            alert.set_buttons(&["Cancel", "Overwrite"]);

            let parent_window = self
                .root
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok());
            let weak = Rc::downgrade(self);
            alert.choose(
                parent_window.as_ref(),
                None::<&gio::Cancellable>,
                move |choice| {
                    if matches!(choice, Ok(1)) {
                        if let Some(inner) = weak.upgrade() {
                            inner.perform_save(destination, format, true);
                        }
                    }
                },
            );
        } else {
            self.perform_save(destination, format, false);
        }
    }

    fn perform_save(
        self: &Rc<Self>,
        destination: PathBuf,
        format: WritableImageFormat,
        allow_overwrite: bool,
    ) {
        if self.saving.get() {
            return;
        }
        let revision = self
            .document
            .borrow()
            .as_ref()
            .map(EditDocument::current_revision);
        let (Some(revision), Some(surface)) = (revision, self.rendered_surface.borrow().clone())
        else {
            self.status_label.set_text("No image is loaded to save.");
            return;
        };

        self.saving.set(true);
        self.save_button.set_sensitive(false);
        self.root.set_sensitive(false);
        self.status_label.set_text("Saving…");
        let inner = Rc::clone(self);
        gtk::glib::MainContext::default().spawn_local(async move {
            // Cloning the Cairo handle shares its storage. Keep edits paused
            // only until we have a consistent snapshot in the encoder layout.
            let snapshot = snapshot_pixels(&surface, format.supports_alpha).await;
            drop(surface);
            inner.root.set_sensitive(true);
            let result = match snapshot {
                Ok(pixels) => gio::spawn_blocking(move || {
                    encode(pixels, format, &destination, allow_overwrite)?;
                    Ok(crate::library::canonical_media_path(&destination).unwrap_or(destination))
                })
                .await
                .unwrap_or_else(|_| Err("Image save worker failed.".into())),
                Err(error) => Err(error),
            };
            inner.saving.set(false);
            inner.refresh_controls();
            inner.finish_save(revision, result);
        });
    }

    fn finish_save(&self, revision: u64, save_result: Result<PathBuf, String>) {
        match save_result {
            Ok(destination) => {
                if let Some(doc) = self.document.borrow_mut().as_mut() {
                    doc.mark_revision_saved(revision);
                }

                let name = destination
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                let suffix = if self
                    .document
                    .borrow()
                    .as_ref()
                    .is_some_and(EditDocument::is_dirty)
                {
                    " · Unsaved changes remain"
                } else {
                    ""
                };
                self.status_label
                    .set_text(&format!("Saved: {name}{suffix}"));
                if let Some(callback) = self.on_saved.borrow().as_ref() {
                    callback(&destination);
                }
            }
            Err(error) => {
                warn!(%error, "Could not save edited image");
                self.status_label.set_text(&error);
            }
        }
    }

    pub(super) fn request_close(self: &Rc<Self>) {
        self.finish_text(true);
        if self.saving.get() {
            self.status_label
                .set_text("Please wait for the save to finish.");
            return;
        }
        let dirty = self
            .document
            .borrow()
            .as_ref()
            .is_some_and(EditDocument::is_dirty);
        if !dirty {
            self.finish_close();
            return;
        }

        let alert = AlertDialog::builder()
            .message("Discard unsaved edits?")
            .detail("Closing the editor will discard changes that have not been saved.")
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        alert.set_buttons(&["Keep Editing", "Discard"]);

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        alert.choose(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |choice| {
                if matches!(choice, Ok(1)) {
                    if let Some(inner) = weak.upgrade() {
                        inner.finish_close();
                    }
                }
            },
        );
    }

    fn finish_close(&self) {
        self.clear_state();
        if let Some(callback) = self.on_closed.borrow().as_ref() {
            callback();
        }
    }
}

async fn snapshot_pixels(
    surface: &gtk::cairo::ImageSurface,
    alpha: bool,
) -> Result<PackedPixels, String> {
    let mut pixels = PackedPixels::new(surface.width(), surface.height(), alpha)?;
    let strip = (65536 / surface.width() as usize).max(1);
    let mut remaining = surface.height() as usize;
    let mut start = Instant::now();
    while remaining > 0 {
        let rows = remaining.min(strip);
        pixels.read_strip(surface, rows)?;
        remaining -= rows;
        if remaining > 0 && start.elapsed() >= Duration::from_millis(4) {
            gtk::glib::timeout_future(Duration::from_millis(1)).await;
            start = Instant::now();
        }
    }
    Ok(pixels)
}
