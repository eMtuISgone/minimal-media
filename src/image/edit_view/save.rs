//! Safe save dialog, overwrite confirmation, clipboard copy, and dirty-close
//! confirmation workflows for [`ImageEditorInner`].

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;
use gtk::{AlertDialog, FileDialog};
use tracing::{info, warn};

use super::ImageEditorInner;
use crate::image::edit_model::{default_edited_output_path, EditDocument};
use crate::image::edit_render::{
    preferred_fallback_extension, resolve_writable_format, save_surface_atomic,
};
use crate::image::viewer::copy_surface_to_clipboard;

impl ImageEditorInner {
    pub(super) fn copy_to_clipboard(&self) {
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
        if let Err(error) = resolve_writable_format(&destination) {
            self.status_label.set_text(&error);
            return;
        }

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
                            inner.perform_save(destination, true);
                        }
                    }
                },
            );
        } else {
            self.perform_save(destination, false);
        }
    }

    fn perform_save(&self, destination: PathBuf, allow_overwrite: bool) {
        let save_result = {
            let mut surface_ref = self.rendered_surface.borrow_mut();
            match surface_ref.as_mut() {
                Some(surface) => save_surface_atomic(surface, &destination, allow_overwrite),
                None => Err("No image is loaded to save.".to_string()),
            }
        };

        match save_result {
            Ok(()) => {
                if let Some(doc) = self.document.borrow_mut().as_mut() {
                    doc.mark_saved();
                }
                self.refresh_controls();
                let name = destination
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.status_label.set_text(&format!("Saved: {name}"));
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
