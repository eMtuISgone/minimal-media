//! Safe save dialog, overwrite confirmation, clipboard copy, and dirty-close
//! confirmation workflows for [`ImageEditorInner`].

use crate::library::FileVersion;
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
    /// The privacy controller holds the editor insensitive throughout this export.
    /// Exporting a copy must not acknowledge unsaved edits in the document.
    pub(super) async fn save_private_png(&self, path: PathBuf) -> Result<(), String> {
        let format = resolve_writable_format(&path)?;
        let surface = self
            .rendered_surface
            .borrow()
            .clone()
            .ok_or("No rendered image to export.")?;
        let pixels = snapshot_pixels(&surface, format.supports_alpha).await?;
        drop(surface);
        gio::spawn_blocking(move || encode(pixels, format, &path, None).map(|_| ()))
            .await
            .map_err(|_| "Private image export failed.")?
    }

    fn waiting_for_crop(&self) -> bool {
        if self.pending_crop.get().is_some() {
            self.status_label
                .set_text("Apply Crop or Cancel before saving or copying.");
            return true;
        }
        false
    }

    pub(super) fn copy_to_clipboard(&self) {
        if self.waiting_for_crop() {
            return;
        }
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
        self.save_dialog(false);
    }

    fn waiting_for_insert(&self) -> bool {
        if self.insert_task.borrow().is_some() {
            self.status_label
                .set_text("Wait for the image to finish loading.");
            return true;
        }
        false
    }

    fn save_dialog(self: &Rc<Self>, close_window: bool) {
        let Some(guard) = self.dialog.begin() else {
            return;
        };
        self.finish_text(true);
        if self.waiting_for_crop() || self.saving.get() || self.waiting_for_insert() {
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
                drop(guard);
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(file) => match file.path() {
                        Some(destination) => inner.confirm_and_save(destination, close_window),
                        None => inner
                            .status_label
                            .set_text("Only local destination files are supported."),
                    },
                    Err(error) if crate::app::dialog_cancelled(&error) => {}
                    Err(error) => inner
                        .status_label
                        .set_text(&format!("Could not choose where to save: {error}")),
                }
            },
        );
    }

    fn confirm_and_save(self: &Rc<Self>, destination: PathBuf, close_window: bool) {
        let format = match resolve_writable_format(&destination) {
            Ok(format) => format,
            Err(error) => {
                self.status_label.set_text(&error);
                return;
            }
        };

        let (destination, expected) = match crate::library::checked_destination(&destination) {
            Ok(version) => version,
            Err(error) => {
                self.status_label.set_text(&error);
                return;
            }
        };
        if self.source_path.borrow().as_ref() == Some(&destination)
            && (self.source_version.get().is_none() || self.source_version.get() != expected)
        {
            self.status_label
                .set_text("The original changed on disk. Save to a new file.");
            return;
        }
        if expected.is_some() {
            let Some(guard) = self.dialog.begin() else {
                return;
            };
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
                    drop(guard);
                    if matches!(choice, Ok(1)) {
                        if let Some(inner) = weak.upgrade() {
                            inner.perform_save(destination, format, expected, close_window);
                        }
                    }
                },
            );
        } else {
            self.perform_save(destination, format, None, close_window);
        }
    }

    fn perform_save(
        self: &Rc<Self>,
        destination: PathBuf,
        format: WritableImageFormat,
        expected: Option<FileVersion>,
        close_window: bool,
    ) {
        if self.waiting_for_crop() || self.saving.get() || self.waiting_for_insert() {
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
                    let written = encode(pixels, format, &destination, expected)?;
                    Ok((destination, written))
                })
                .await
                .unwrap_or_else(|_| Err("Image save worker failed.".into())),
                Err(error) => Err(error),
            };
            inner.saving.set(false);
            inner.refresh_controls();
            let saved = result.is_ok();
            inner.finish_save(revision, result);
            // Keep editing if another change arrived while encoding.
            if saved
                && close_window
                && inner.insert_task.borrow().is_none()
                && inner.text_preview().is_none()
                && inner
                    .document
                    .borrow()
                    .as_ref()
                    .is_some_and(|d| !d.is_dirty())
            {
                inner.close_parent();
            }
        });
    }

    fn finish_save(
        &self,
        revision: u64,
        save_result: Result<(PathBuf, Option<FileVersion>), String>,
    ) {
        match save_result {
            Ok((destination, written)) => {
                if self.source_path.borrow().as_ref() == Some(&destination) {
                    self.source_version.set(written);
                }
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
        self.confirm_close(false);
    }

    fn close_parent(&self) {
        if let Some(window) = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
        {
            window.close();
        }
    }

    pub(super) fn confirm_close(self: &Rc<Self>, close_window: bool) {
        if self.dialog.active() {
            return;
        }
        self.finish_text(true);
        if self.saving.get() {
            self.status_label
                .set_text("Please wait for the save to finish.");
            return;
        }
        if self.waiting_for_insert() {
            return;
        }
        let dirty = self
            .document
            .borrow()
            .as_ref()
            .is_some_and(EditDocument::is_dirty);
        if !dirty {
            self.finish_close();
            if close_window {
                self.close_parent();
            }
            return;
        }

        let Some(guard) = self.dialog.begin() else {
            return;
        };
        let alert = AlertDialog::builder()
            .message("Unsaved edits")
            .detail("Closing the editor will discard changes that have not been saved.")
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        if close_window {
            alert.set_buttons(&["Cancel", "Discard", "Save…"]);
        } else {
            alert.set_buttons(&["Keep Editing", "Discard"]);
        }

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        alert.choose(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |choice| {
                drop(guard);
                let Some(inner) = weak.upgrade() else { return };
                match choice {
                    Ok(1) => {
                        inner.finish_close();
                        if close_window {
                            inner.close_parent();
                        }
                    }
                    Ok(2) if close_window => inner.save_dialog(true),
                    _ => {}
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
