//! Cancellable folder opens, navigation and playback handoff.
use super::*;

impl AppController {
    pub(super) fn open_dialog(self: &Rc<Self>) {
        if self.dialog_active() {
            return;
        }
        let Some(guard) = self.dialog.begin() else {
            return;
        };
        let dialog = gtk::FileDialog::builder().title("Open media").build();
        let weak = Rc::downgrade(self);
        dialog.open(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                drop(guard);
                if let Some(controller) = weak.upgrade() {
                    match result {
                        Ok(file) => controller.open_file(&file),
                        Err(error) if dialog_cancelled(&error) => {}
                        Err(error) => {
                            warn!(%error, "File selection failed");
                            gtk::AlertDialog::builder()
                                .message("Could not select a file")
                                .detail(error.to_string())
                                .modal(true)
                                .build()
                                .show(Some(&controller.window));
                        }
                    }
                }
            },
        );
    }

    fn cancel_pending_playback(&self) {
        if let Some(source) = self.pending_playback.take() {
            source.remove();
        }
    }

    pub(super) fn cancel_open(&self) {
        self.cancel_pending_playback();
        self.last_step.set(None);
        self.queued_open.take();
        if let Some(pending) = self.pending_open.take() {
            pending.cancel();
        }
    }

    fn open_failed(&self, message: &str) {
        self.pending_open.take();
        self.queued_open.take();
        if self.library.borrow().is_some() {
            gtk::AlertDialog::builder()
                .message(message)
                .modal(true)
                .build()
                .show(Some(&self.window));
        } else {
            self.viewer.show_message(message);
        }
    }

    pub(super) fn open_file(self: &Rc<Self>, file: &gio::File) {
        if self.dialog_active() {
            return;
        }
        match file.path() {
            Some(path) => self.open_path(path),
            None => {
                if let Some(pending) = self.pending_open.take() {
                    pending.cancel();
                }
                self.open_failed(
                    "Only local files are supported by this version of Minimal Media.",
                );
            }
        }
    }

    fn open_path(self: &Rc<Self>, path: PathBuf) {
        if self.dialog_active() {
            return;
        }
        #[cfg(feature = "image-edit")]
        if self.image_editor.is_saving() {
            return;
        }
        info!(path = %path.display(), "Opening media file");
        if let Some(pending) = self.pending_open.take() {
            pending.cancel();
        }
        // A single raster decode can briefly need the entire original.
        // Keep only the latest path while a cancelled decode winds down.
        if self.preparing_preview.get() {
            self.queued_open.replace(Some(path));
            return;
        }
        if self.library.borrow().is_none() {
            self.viewer.show_message("Opening media…");
        }
        let pending = gio::Cancellable::new();
        *self.pending_open.borrow_mut() = Some(pending.clone());
        let worker = pending.clone();
        let weak = Rc::downgrade(self);
        let scan = gio::spawn_blocking(move || {
            MediaLibrary::from_file_cancellable(&path, || worker.is_cancelled())
        });
        gtk::glib::MainContext::default().spawn_local(async move {
            let result = scan.await;
            let Some(controller) = weak.upgrade() else {
                return;
            };
            // A newer request may have finished before this one.
            if pending.is_cancelled() {
                return;
            }
            match result {
                Ok(Ok(mut library)) => {
                    library.set_looping(true);
                    if let Some(item) = library.current().cloned() {
                        let prepared = if item.kind == MediaKind::Image
                            && controller.is_image_editor_open()
                        {
                            controller.preparing_preview.set(true);
                            drop(controller);
                            let result =
                                ImageViewer::prepare_open(item.path.clone(), pending.clone()).await;
                            let Some(controller) = weak.upgrade() else {
                                return;
                            };
                            controller.preparing_preview.set(false);
                            let queued = controller.queued_open.take();
                            if let Some(path) = queued {
                                controller.open_path(path);
                                return;
                            }
                            if pending.is_cancelled() {
                                return;
                            }
                            match result {
                                Ok(image) => Some(image),
                                Err(error) => {
                                    controller
                                        .open_failed(&format!("Could not decode image.\n{error}"));
                                    return;
                                }
                            }
                        } else {
                            None
                        };
                        let Some(controller) = weak.upgrade() else {
                            return;
                        };
                        // Ask only after validation. Edits may have changed during the scan.
                        controller.confirm_before_media_switch(move |controller| {
                            if !pending.is_cancelled() {
                                controller.viewer.invalidate_cache(&item.path);
                                if let Some(image) = prepared {
                                    if let Err(error) = controller.viewer.stage_open(image) {
                                        controller.open_failed(&error);
                                        return;
                                    }
                                }
                                controller.cancel_open();
                                controller.close_info();
                                *controller.library.borrow_mut() = Some(library);
                                controller.show_item(item);
                            }
                        });
                    } else {
                        controller
                            .open_failed("This file type is not in the supported media list.");
                    }
                }
                Ok(Err(error)) => {
                    warn!(%error, "Could not open media path");
                    controller.open_failed(&format!("Could not open file.\n{error}"));
                }
                Err(_) => controller.open_failed("Could not scan the media folder."),
            }
        });
    }

    pub(super) fn show_item(&self, item: MediaItem) {
        self.cancel_pending_playback();
        self.display_item(item, true);
    }

    fn display_item(&self, item: MediaItem, prefetch: bool) {
        self.close_image_editor();
        self.close_trim_panel();
        self.update_window_title();

        match item.kind {
            MediaKind::Image => {
                self.stop_playback();
                self.show_image_page();
                self.viewer.load(item.path.clone());
                if prefetch {
                    if let Some(next_image) = self.next_item_path() {
                        self.viewer.prefetch(next_image);
                    }
                }
            }
            MediaKind::Audio | MediaKind::Video => self.open_playback_item(&item),
        }
        self.update_navigation_buttons();
    }

    #[cfg(feature = "playback")]
    fn open_playback_item(&self, item: &MediaItem) {
        self.viewer.release_images();
        self.player.open(item);
    }

    #[cfg(not(feature = "playback"))]
    fn open_playback_item(&self, item: &MediaItem) {
        self.viewer.show_message(match item.kind {
            MediaKind::Audio => {
                "Audio playback is disabled in this build (Cargo feature: playback)."
            }
            MediaKind::Video => {
                "Video playback is disabled in this build (Cargo feature: playback)."
            }
            MediaKind::Image => "",
        });
    }

    fn next_item_path(&self) -> Option<PathBuf> {
        let library = self.library.borrow();
        let library = library.as_ref()?;
        let item = library.peek_next()?;
        (item.kind == MediaKind::Image).then(|| item.path.clone())
    }

    fn show_navigation_target(self: &Rc<Self>, item: MediaItem) {
        self.queued_open.take();
        if let Some(pending) = self.pending_open.take() {
            pending.cancel();
        }
        self.cancel_pending_playback();
        let now = Instant::now();
        let rapid = self
            .last_step
            .replace(Some(now))
            .is_some_and(|previous| now.duration_since(previous) < RAPID_STEP);

        if !rapid || item.kind == MediaKind::Image || !cfg!(feature = "playback") {
            self.display_item(item, !rapid);
            return;
        }

        // Move selection immediately, but avoid creating a pipeline for
        // every intermediate audio/video item during a burst of clicks.
        self.close_image_editor();
        self.close_trim_panel();
        self.stop_playback();
        self.show_image_page();
        self.viewer.show_message("…");
        self.update_window_title();
        let weak = Rc::downgrade(self);
        let source = gtk::glib::timeout_add_local_once(PLAYBACK_SETTLE, move || {
            if let Some(controller) = weak.upgrade() {
                controller.pending_playback.take();
                controller.open_playback_item(&item);
                controller.update_navigation_buttons();
            }
        });
        *self.pending_playback.borrow_mut() = Some(source);
        self.update_navigation_buttons();
    }

    // Side buttons still work while the editor hides the navigation toolbar.
    // Validate the target before moving the selection or discarding edits.
    fn open_editor_neighbor(self: &Rc<Self>, next: bool) -> bool {
        if !self.is_image_editor_open() {
            return false;
        }
        let target = self
            .library
            .borrow()
            .as_ref()
            .and_then(|lib| {
                if next {
                    lib.peek_next()
                } else {
                    lib.peek_previous()
                }
            })
            .filter(|item| item.kind == MediaKind::Image)
            .map(|item| item.path.clone());
        if let Some(path) = target {
            self.open_path(path);
            return true;
        }
        false
    }

    pub(super) fn navigate_previous(self: &Rc<Self>) {
        let can_previous = self
            .library
            .borrow()
            .as_ref()
            .is_some_and(MediaLibrary::can_go_previous);
        if !can_previous || self.open_editor_neighbor(false) {
            return;
        }
        self.confirm_before_media_switch(|controller| controller.navigate_previous_now());
    }

    fn navigate_previous_now(self: &Rc<Self>) {
        let item = {
            let mut library = self.library.borrow_mut();
            library
                .as_mut()
                .and_then(|library| library.previous_item().cloned())
        };
        if let Some(item) = item {
            self.show_navigation_target(item);
        }
    }

    pub(super) fn navigate_next(self: &Rc<Self>) {
        let can_next = self
            .library
            .borrow()
            .as_ref()
            .is_some_and(MediaLibrary::can_go_next);
        if !can_next || self.open_editor_neighbor(true) {
            return;
        }
        self.confirm_before_media_switch(|controller| controller.navigate_next_now());
    }

    fn navigate_next_now(self: &Rc<Self>) {
        let item = {
            let mut library = self.library.borrow_mut();
            library
                .as_mut()
                .and_then(|library| library.next_item().cloned())
        };
        if let Some(item) = item {
            self.show_navigation_target(item);
        }
    }
}
