//! Editor and trim sessions, save notifications and switch confirmation.
use super::*;

impl AppController {
    /// Routes the unified `Edit` header button to the appropriate editor for
    /// the currently open media item (ImageEditor for images, TrimPanel for
    /// audio and video).
    pub(super) fn toggle_contextual_edit(self: &Rc<Self>) {
        self.close_info();
        if self.pending_playback.borrow().is_some() {
            return;
        }
        let current_kind = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .map(|item| item.kind);

        match current_kind {
            Some(MediaKind::Image) => {
                #[cfg(feature = "image-edit")]
                self.toggle_image_editor();
            }
            Some(MediaKind::Audio | MediaKind::Video) => {
                #[cfg(feature = "trim")]
                self.toggle_trim_panel();
            }
            None => {}
        }
    }

    #[cfg(feature = "image-edit")]
    pub(super) fn is_image_editor_open(&self) -> bool {
        self.image_stack.visible_child_name().as_deref() == Some("edit")
    }

    #[cfg(not(feature = "image-edit"))]
    pub(super) fn is_image_editor_open(&self) -> bool {
        false
    }

    #[cfg(feature = "image-edit")]
    pub(super) fn set_editor_fullscreen_state(&self, active: bool) {
        self.image_editor.set_fullscreen_active(active);
    }

    #[cfg(not(feature = "image-edit"))]
    pub(super) fn set_editor_fullscreen_state(&self, _active: bool) {}

    #[cfg(feature = "image-edit")]
    fn toggle_image_editor(self: &Rc<Self>) {
        if self.dialog_active() {
            return;
        }
        if self.is_image_editor_open() {
            self.image_editor.request_close();
            return;
        }
        let image_path = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .filter(|item| item.kind == MediaKind::Image)
            .map(|item| item.path.clone());
        if let Some(path) = image_path {
            let weak = Rc::downgrade(self);
            self.viewer
                .prepare_edit(path.clone(), move |surface, version| {
                    if let Some(controller) = weak.upgrade() {
                        controller.open_editor_surface(path, surface, version);
                    }
                });
        }
    }

    #[cfg(feature = "image-edit")]
    pub(super) fn open_editor_surface(
        &self,
        path: PathBuf,
        surface: gtk::cairo::ImageSurface,
        version: crate::library::FileVersion,
    ) {
        match self
            .image_editor
            .open_verified(path.clone(), surface, version)
        {
            Ok(()) => {
                self.image_editor
                    .set_fullscreen_active(self.is_fullscreen());
                self.image_stack.set_visible_child_name("edit");
                self.header_bar.set_visible(false);
                self.update_navigation_buttons();
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "Could not open image in editor");
                self.viewer
                    .show_message(&format!("Could not open image for editing.\n{error}"));
            }
        }
    }

    #[cfg(feature = "image-edit")]
    pub(super) fn finish_close_image_editor(&self) {
        self.viewer.finish_edit();
        self.image_stack.set_visible_child_name("view");
        let show = !self.is_fullscreen() || self.chrome_visible.get();
        self.header_bar.set_visible(show);
        self.update_navigation_buttons();
    }

    #[cfg(feature = "image-edit")]
    pub(super) fn close_image_editor(&self) {
        if self.is_image_editor_open() {
            self.image_editor.close_and_clear();
            self.image_stack.set_visible_child_name("view");
            let show = !self.is_fullscreen() || self.chrome_visible.get();
            self.header_bar.set_visible(show);
        }
    }

    #[cfg(not(feature = "image-edit"))]
    pub(super) fn close_image_editor(&self) {}

    #[cfg(feature = "image-edit")]
    pub(super) fn on_image_saved(&self, saved_path: &Path) {
        self.viewer.invalidate_cache(saved_path);
        let reload_path = {
            let mut lib_ref = self.library.borrow_mut();
            if let Some(lib) = lib_ref.as_mut() {
                lib.include_saved_media(saved_path);
                lib.current()
                    .filter(|item| item.path == saved_path)
                    .map(|item| item.path.clone())
            } else {
                None
            }
        };
        if let Some(path) = reload_path {
            self.viewer.load(path);
        }
        self.update_navigation_buttons();
        self.update_window_title();
    }

    #[cfg(feature = "trim")]
    fn toggle_trim_panel(&self) {
        if self.dialog_active() {
            return;
        }
        if self.trim_panel.is_open() {
            self.trim_panel.request_close(false);
            return;
        }
        let target = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .filter(|item| matches!(item.kind, MediaKind::Audio | MediaKind::Video))
            .map(|item| (item.path.clone(), item.kind));
        if let Some((path, kind)) = target {
            self.trim_panel.open(path, kind);
        }
    }

    #[cfg(feature = "trim")]
    pub(super) fn on_trim_exported(&self, saved_path: &Path) {
        let reload_item = {
            let mut lib_ref = self.library.borrow_mut();
            if let Some(lib) = lib_ref.as_mut() {
                lib.include_saved_media(saved_path);
                lib.current()
                    .filter(|item| item.path == saved_path)
                    .cloned()
            } else {
                None
            }
        };
        self.update_navigation_buttons();
        self.update_window_title();

        if let Some(item) = reload_item {
            info!(
                path = %item.path.display(),
                "Reloading overwritten media file after trim export"
            );
            self.show_item(item);
        }
    }

    #[cfg(feature = "trim")]
    pub(super) fn close_trim_panel(&self) {
        self.trim_panel.close();
    }

    #[cfg(not(feature = "trim"))]
    pub(super) fn close_trim_panel(&self) {}

    #[cfg(feature = "trim")]
    pub(super) fn set_trim_chrome_visible(&self, visible: bool) {
        self.trim_panel.set_chrome_visible(visible);
    }

    #[cfg(not(feature = "trim"))]
    pub(super) fn set_trim_chrome_visible(&self, _visible: bool) {}

    pub(super) fn confirm_before_media_switch(
        self: &Rc<Self>,
        on_confirmed: impl FnOnce(&Rc<Self>) + 'static,
    ) {
        if self.dialog_active() {
            return;
        }
        #[cfg(feature = "image-edit")]
        if self.image_editor.is_saving() {
            return;
        }
        #[cfg(feature = "image-edit")]
        if self.is_image_editor_open() && self.image_editor.is_dirty() {
            let alert = gtk::AlertDialog::builder()
                .message("Discard unsaved edits?")
                .detail("Switching media will discard unsaved changes in the image editor.")
                .modal(true)
                .cancel_button(0)
                .default_button(0)
                .build();
            alert.set_buttons(&["Keep Editing", "Discard"]);
            let Some(guard) = self.dialog.begin() else {
                return;
            };

            let weak = Rc::downgrade(self);
            alert.choose(
                Some(&self.window),
                None::<&gio::Cancellable>,
                move |choice| {
                    drop(guard);
                    if matches!(choice, Ok(1)) {
                        if let Some(controller) = weak.upgrade() {
                            on_confirmed(&controller);
                        }
                    }
                },
            );
            return;
        }

        #[cfg(feature = "trim")]
        if self.trim_panel.is_exporting() {
            let weak = Rc::downgrade(self);
            self.trim_panel.confirm_switch(move || {
                if let Some(controller) = weak.upgrade() {
                    on_confirmed(&controller);
                }
            });
            return;
        }

        on_confirmed(self);
    }
}
