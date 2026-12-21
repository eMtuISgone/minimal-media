//! Review first, then publish a new file only after explicit confirmation.
use super::AppController;
use crate::image::privacy;
use crate::library::MediaLibrary;
use gtk::{gio, glib, AlertDialog};
use std::path::PathBuf;
use std::rc::Rc;

const SCOPE: &str = "Only supported EXIF fields are checked. XMP, IPTC, other metadata and visible image content may still contain personal information.";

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
        if self.cleaning.replace(true) {
            return;
        }
        self.close_info();
        self.image_editor.set_privacy_sensitive(false);
        let controller = Rc::clone(self);
        glib::MainContext::default().spawn_local(async move {
            let result = controller.clean_copy(source).await;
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

    async fn clean_copy(&self, source: PathBuf) -> Result<(), String> {
        let path = source.clone();
        let review = gio::spawn_blocking(move || privacy::inspect(&path))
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
        let detail = format!("Save “{name}” in the same folder? The original stays unchanged.\n\nRemove from the copy\n• {fields}\n\nKeep camera and lens models, orientation, color profile and exposure settings when present.\n\n{SCOPE}{extra}");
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
