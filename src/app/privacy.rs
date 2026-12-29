//! Review first, then publish a new file only after explicit confirmation.
use super::AppController;
use crate::image::privacy;
use crate::library::MediaLibrary;
use gtk::prelude::WidgetExt;
use gtk::{gio, glib, AlertDialog};
use std::path::PathBuf;
use std::rc::Rc;

const SCOPE: &str = "Only supported EXIF fields are checked. XMP may still contain GPS coordinates. IPTC, other metadata and visible content may also identify you.";

impl AppController {
    fn privacy_source(&self) -> Option<PathBuf> {
        self.library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .filter(|item| privacy::supported(&item.path))
            .map(|item| item.path.clone())
    }

    pub(super) fn review_privacy(self: &Rc<Self>) {
        let Some(source) = self.privacy_source() else {
            return;
        };
        if self.cleaning.get() || !self.is_image_editor_open() {
            return;
        }
        let edited = match self.image_editor.prepare_private_copy() {
            Ok(edited) => edited,
            Err(reason) => {
                self.privacy_notice("Cannot create a copy yet", reason);
                return;
            }
        };
        self.cleaning.set(true);
        self.cancel_open();
        self.image_editor.widget().set_sensitive(false);
        self.close_info();
        self.image_editor.set_privacy_sensitive(false);
        let controller = Rc::clone(self);
        glib::MainContext::default().spawn_local(async move {
            let result = if edited {
                controller.export_private_edits(source).await
            } else {
                controller.clean_copy(source).await
            };
            controller.image_editor.widget().set_sensitive(true);
            controller.cleaning.set(false);
            controller.update_navigation_buttons();
            if let Err(error) = result {
                controller.privacy_notice("Could not create a cleaned copy", &error);
            }
        });
    }

    fn privacy_notice(&self, message: &str, detail: &str) {
        AlertDialog::builder()
            .message(message)
            .detail(detail)
            .modal(true)
            .build()
            .show(Some(&self.window));
    }

    async fn export_private_edits(&self, source: PathBuf) -> Result<(), String> {
        let destination =
            gio::spawn_blocking(move || privacy::destination(&source.with_extension("png")))
                .await
                .map_err(|_| "Could not choose a copy name.")??;
        let name = destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let alert = AlertDialog::builder()
            .message("Save the edited image as a private PNG?")
            .detail(format!("Save “{name}” in the same folder with all applied edits. The PNG is rendered from the canvas and omits source metadata, including EXIF, XMP and the ICC color profile. Colors may change. Check visible details before sharing.\n\nThe original and your edit history stay unchanged."))
            .modal(true)
            .default_button(0)
            .cancel_button(0)
            .build();
        alert.set_buttons(&["Cancel", "Save edited PNG"]);
        if matches!(alert.choose_future(Some(&self.window)).await, Ok(1)) {
            self.image_editor
                .save_private_png(destination.clone())
                .await?;
            self.on_image_saved(&destination);
            self.privacy_notice("Edited PNG saved", &destination.display().to_string());
        }
        Ok(())
    }

    async fn clean_copy(&self, source: PathBuf) -> Result<(), String> {
        let path = source.clone();
        let version = self
            .image_editor
            .source_version()
            .ok_or("Cannot verify the source. Reopen the image.")?;
        let review = gio::spawn_blocking(move || privacy::inspect(&path, version))
            .await
            .map_err(|_| "EXIF inspection failed.")?;
        if self.privacy_source().as_ref() != Some(&source) {
            return Ok(());
        }
        let Some(review) = review? else {
            self.privacy_notice("No targeted EXIF fields found", SCOPE);
            return Ok(());
        };
        let name = review
            .destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let fields = review.removed.join("\n• ");
        let extra = if review.keeps_jpeg_extras() {
            "\n\nThis JPEG contains comments or additional data after the image. These will be preserved and may contain private information."
        } else {
            ""
        };
        let detail = format!("Copy the original file to “{name}” in the same folder without re-encoding? The original stays unchanged.\n\nRemove from the copy\n• {fields}\n\nKeep camera and lens models, orientation, color profile and exposure settings when present.\n\n{SCOPE}{extra}");
        let alert = AlertDialog::builder()
            .message("Remove private EXIF data?")
            .detail(detail)
            .modal(true)
            .default_button(0)
            .cancel_button(0)
            .build();
        alert.set_buttons(&["Cancel", "Save cleaned copy"]);
        if !matches!(alert.choose_future(Some(&self.window)).await, Ok(1)) {
            return Ok(());
        }
        let destination = gio::spawn_blocking(move || review.save())
            .await
            .map_err(|_| "EXIF cleanup failed.")??;
        self.on_image_saved(&destination);
        self.privacy_notice(
            "Cleaned copy saved",
            &format!("{}\n\nRemoved\n• {fields}", destination.display()),
        );
        Ok(())
    }
}
