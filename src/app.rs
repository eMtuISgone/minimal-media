//! GTK application shell, active media state and image/player integration.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gdk;
use gtk::gio;
use gtk::gio::prelude::*;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Button, CssProvider, HeaderBar, Label, Orientation};
use tracing::{info, warn};

use crate::image::ImageViewer;
use crate::library::{MediaItem, MediaKind, MediaLibrary};

#[cfg(feature = "playback")]
use crate::playback::PlaybackSession;

const APP_ID: &str = "app.minimalmedia.viewer";
const WINDOW_TITLE: &str = "Minimal Media";

/// Starts the GTK application.
///
/// `HANDLES_OPEN` routes positional file arguments to the open signal.
/// `NON_UNIQUE` keeps every launch in its own process/window. Repeated open
/// signals in one process are routed into that process's existing controller.
pub fn run() -> gtk::glib::ExitCode {
    let application = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let controller_slot: Rc<RefCell<Option<Rc<AppController>>>> =
        Rc::new(RefCell::new(None));

    application.connect_startup(|_| load_application_css());

    let activate_slot = Rc::clone(&controller_slot);
    application.connect_activate(move |app| {
        let controller = ensure_controller(app, &activate_slot);
        controller.window.present();
    });

    application.connect_open(move |app, files, _hint| {
        let controller = ensure_controller(app, &controller_slot);
        if let Some(first_file) = files.first() {
            match first_file.path() {
                Some(path) => controller.open_path(path),
                None => controller.show_unsupported_location(),
            }

            for extra in files.iter().skip(1) {
                info!(
                    uri = %extra.uri(),
                    "Additional open argument ignored; one file is accepted per launch"
                );
            }
        }
        controller.window.present();
    });

    application.run()
}

fn ensure_controller(
    application: &Application,
    slot: &Rc<RefCell<Option<Rc<AppController>>>>,
) -> Rc<AppController> {
    if let Some(controller) = slot.borrow().as_ref() {
        return Rc::clone(controller);
    }

    let controller = Rc::new(AppController::new(application));
    *slot.borrow_mut() = Some(Rc::clone(&controller));
    controller.install_actions();
    controller
}

fn load_application_css() {
    let Some(display) = gdk::Display::default() else {
        warn!("No default GDK display; application CSS was not loaded");
        return;
    };

    let provider = CssProvider::new();
    provider.load_from_string(include_str!("../data/style.css"));
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

struct AppController {
    window: ApplicationWindow,
    viewer: ImageViewer,
    library: RefCell<Option<MediaLibrary>>,
    previous_button: Button,
    next_button: Button,
    toolbar: ToolbarButtons,
    #[cfg(feature = "playback")]
    media_stack: gtk::Stack,
    #[cfg(feature = "playback")]
    player_picture: gtk::Picture,
    #[cfg(feature = "playback")]
    playback_status: Label,
    #[cfg(feature = "playback")]
    playback_controls: gtk::Box,
    #[cfg(feature = "playback")]
    play_pause_button: Button,
    #[cfg(feature = "playback")]
    stop_button: Button,
    #[cfg(feature = "playback")]
    playback_session: RefCell<Option<PlaybackSession>>,
}

impl AppController {
    fn new(application: &Application) -> Self {
        let viewer = ImageViewer::new();
        let header_bar = HeaderBar::new();
        header_bar.set_title_widget(Some(&Label::new(Some(WINDOW_TITLE))));
        header_bar.set_show_title_buttons(true);

        let open_button = toolbar_button("Open", "Open a media file (Ctrl+O)");
        let previous_button = toolbar_button("Previous", "Previous media (Left)");
        let next_button = toolbar_button("Next", "Next media (Right)");
        let fit_button = toolbar_button("Fit", "Fit image to the view (0)");
        let zoom_out_button = toolbar_button("−", "Zoom out (−)");
        let zoom_in_button = toolbar_button("+", "Zoom in (+)");
        let rotate_button = toolbar_button("Rotate", "Rotate image clockwise");
        let edit_button = toolbar_button("Edit", "Image editing is planned for Phase 3");
        edit_button.set_sensitive(false);

        header_bar.pack_start(&open_button);
        header_bar.pack_start(&previous_button);
        header_bar.pack_start(&next_button);
        header_bar.pack_end(&edit_button);
        header_bar.pack_end(&rotate_button);
        header_bar.pack_end(&fit_button);
        header_bar.pack_end(&zoom_out_button);
        header_bar.pack_end(&zoom_in_button);

        let content = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();

        #[cfg(feature = "playback")]
        let (media_stack, player_picture, playback_status) = {
            let stack = gtk::Stack::new();
            stack.set_hexpand(true);
            stack.set_vexpand(true);
            stack.add_named(&viewer.widget(), Some("image"));

            let playback_page = gtk::Box::builder()
                .orientation(Orientation::Vertical)
                .hexpand(true)
                .vexpand(true)
                .spacing(8)
                .build();
            let player_picture = gtk::Picture::new();
            player_picture.set_can_shrink(true);
            player_picture.set_hexpand(true);
            player_picture.set_vexpand(true);
            let playback_status = Label::new(Some("Open an audio or video file to test playback."));
            playback_status.set_halign(gtk::Align::Center);
            playback_status.set_wrap(true);
            playback_page.append(&player_picture);
            playback_page.append(&playback_status);
            stack.add_named(&playback_page, Some("playback"));
            (stack, player_picture, playback_status)
        };

        #[cfg(feature = "playback")]
        let playback_controls = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        #[cfg(feature = "playback")]
        let play_pause_button = toolbar_button("Pause", "Pause or resume playback");
        #[cfg(feature = "playback")]
        let stop_button = toolbar_button("Stop", "Stop playback and release its pipeline");

        #[cfg(feature = "playback")]
        {
            playback_controls.append(&play_pause_button);
            playback_controls.append(&stop_button);
            playback_controls.set_visible(false);
            content.append(&media_stack);
            content.append(&playback_controls);
        }

        #[cfg(not(feature = "playback"))]
        content.append(&viewer.widget());

        let window = ApplicationWindow::builder()
            .application(application)
            .title(WINDOW_TITLE)
            .default_width(900)
            .default_height(600)
            .child(&content)
            .build();
        window.add_css_class("minimal-media");
        window.set_titlebar(Some(&header_bar));

        let controller = Self {
            window,
            viewer,
            library: RefCell::new(None),
            previous_button,
            next_button,
            toolbar: ToolbarButtons {
                open: open_button,
                fit: fit_button,
                zoom_out: zoom_out_button,
                zoom_in: zoom_in_button,
                rotate: rotate_button,
            },
            #[cfg(feature = "playback")]
            media_stack,
            #[cfg(feature = "playback")]
            player_picture,
            #[cfg(feature = "playback")]
            playback_status,
            #[cfg(feature = "playback")]
            playback_controls,
            #[cfg(feature = "playback")]
            play_pause_button,
            #[cfg(feature = "playback")]
            stop_button,
            #[cfg(feature = "playback")]
            playback_session: RefCell::new(None),
        };
        controller.update_navigation_buttons();
        controller
    }

    fn install_actions(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.previous_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.navigate_previous();
            }
        });

        let weak = Rc::downgrade(self);
        self.next_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.navigate_next();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.open.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.open_dialog();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.fit.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.viewer.fit();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.zoom_out.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.viewer.zoom_out();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.zoom_in.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.viewer.zoom_in();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.rotate.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.viewer.rotate_clockwise();
            }
        });

        #[cfg(feature = "playback")]
        {
            let weak = Rc::downgrade(self);
            self.play_pause_button.connect_clicked(move |_| {
                if let Some(controller) = weak.upgrade() {
                    controller.toggle_play_pause();
                }
            });

            let weak = Rc::downgrade(self);
            self.stop_button.connect_clicked(move |_| {
                if let Some(controller) = weak.upgrade() {
                    controller.stop_playback();
                    controller.playback_status.set_text("Stopped");
                }
            });
        }

        let weak = Rc::downgrade(self);
        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(move |_controller, key, _keycode, modifiers| {
            let Some(controller) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };

            if gtk::prelude::GtkWindowExt::focus(&controller.window).is_some_and(|focus| {
                focus.is::<gtk::Entry>()
                    || focus.is::<gtk::TextView>()
                    || focus.is::<gtk::SearchEntry>()
            }) {
                return gtk::glib::Propagation::Proceed;
            }

            let control_pressed = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            if control_pressed
                && key
                    .to_unicode()
                    .is_some_and(|character| character.eq_ignore_ascii_case(&'o'))
            {
                controller.open_dialog();
                return gtk::glib::Propagation::Stop;
            }

            if control_pressed {
                return gtk::glib::Propagation::Proceed;
            }

            match key {
                gdk::Key::Left => controller.navigate_previous(),
                gdk::Key::Right => controller.navigate_next(),
                gdk::Key::space => {
                    #[cfg(feature = "playback")]
                    controller.toggle_play_pause();
                    #[cfg(not(feature = "playback"))]
                    return gtk::glib::Propagation::Proceed;
                }
                _ => match key.to_unicode() {
                    Some('+') | Some('=') => controller.viewer.zoom_in(),
                    Some('-') => controller.viewer.zoom_out(),
                    Some('0') => controller.viewer.fit(),
                    _ => return gtk::glib::Propagation::Proceed,
                },
            }
            gtk::glib::Propagation::Stop
        });
        self.window.add_controller(key_controller);
    }

    fn open_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("Open media").build();
        let weak = Rc::downgrade(self);
        dialog.open(Some(&self.window), None::<&gio::Cancellable>, move |result| {
            if let Some(controller) = weak.upgrade() {
                match result {
                    Ok(file) => match file.path() {
                        Some(path) => controller.open_path(path),
                        None => controller.show_unsupported_location(),
                    },
                    Err(error) => info!(%error, "File selection was cancelled or failed"),
                }
            }
        });
    }

    fn show_unsupported_location(&self) {
        self.stop_playback();
        *self.library.borrow_mut() = None;
        self.update_navigation_buttons();
        self.window.set_title(Some(WINDOW_TITLE));
        self.show_image_page();
        self.viewer
            .show_message("Only local files are supported by this version of Minimal Media.");
    }

    fn open_path(&self, path: PathBuf) {
        info!(path = %path.display(), "Opening media file");
        match MediaLibrary::from_file(&path) {
            Ok(library) => {
                let current = library.current().cloned();
                *self.library.borrow_mut() = Some(library);
                self.update_navigation_buttons();

                if let Some(item) = current {
                    self.show_item(item);
                } else {
                    self.stop_playback();
                    self.window.set_title(Some(WINDOW_TITLE));
                    self.show_image_page();
                    self.viewer.show_message(
                        "This file type is not in the supported media list.",
                    );
                }
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "Could not open media path");
                self.stop_playback();
                *self.library.borrow_mut() = None;
                self.update_navigation_buttons();
                self.window.set_title(Some(WINDOW_TITLE));
                self.show_image_page();
                self.viewer
                    .show_message(&format!("Could not open file.\n{error}"));
            }
        }
    }

    fn show_item(&self, item: MediaItem) {
        let title = item
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| WINDOW_TITLE.to_string());
        self.window.set_title(Some(&format!("{title} — {WINDOW_TITLE}")));

        match item.kind {
            MediaKind::Image => {
                self.stop_playback();
                self.show_image_page();
                self.viewer.load(item.path.clone());
            }
            MediaKind::Audio | MediaKind::Video => self.open_playback_item(&item),
        }

        if let Some(next_image) = self.next_item_path() {
            self.viewer.prefetch(next_image);
        }
        self.update_navigation_buttons();
    }

    #[cfg(feature = "playback")]
    fn open_playback_item(&self, item: &MediaItem) {
        self.stop_playback();
        self.media_stack.set_visible_child_name("playback");
        self.playback_controls.set_visible(true);
        self.play_pause_button.set_label("Pause");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(true);

        self.player_picture.set_visible(item.kind == MediaKind::Video);
        self.playback_status.set_text(match item.kind {
            MediaKind::Audio => "Starting audio playback…",
            MediaKind::Video => "Starting video playback…",
            MediaKind::Image => "",
        });

        let play_button = self.play_pause_button.clone();
        match PlaybackSession::open(
            &item.path,
            item.kind,
            &self.player_picture,
            &self.playback_status,
            move || play_button.set_label("Play"),
        ) {
            Ok(session) => *self.playback_session.borrow_mut() = Some(session),
            Err(error) => {
                warn!(path = %item.path.display(), %error, "Could not start media playback");
                self.player_picture.set_paintable(None::<&gtk::gdk::Paintable>);
                self.playback_status.set_text(&error);
                self.play_pause_button.set_sensitive(false);
                self.stop_button.set_sensitive(false);
            }
        }
    }

    #[cfg(not(feature = "playback"))]
    fn open_playback_item(&self, item: &MediaItem) {
        self.viewer.show_message(match item.kind {
            MediaKind::Audio => "Audio playback is disabled in this build (Cargo feature: playback).",
            MediaKind::Video => "Video playback is disabled in this build (Cargo feature: playback).",
            MediaKind::Image => "",
        });
    }

    fn next_item_path(&self) -> Option<PathBuf> {
        let library = self.library.borrow();
        let library = library.as_ref()?;
        let current_index = library.current_index()?;
        let items = library.items();
        let next_index = if current_index + 1 < items.len() {
            current_index + 1
        } else if library.is_looping() && items.len() > 1 {
            0
        } else {
            return None;
        };
        let item = items.get(next_index)?;
        (item.kind == MediaKind::Image).then(|| item.path.clone())
    }

    fn navigate_previous(&self) {
        let item = {
            let mut library = self.library.borrow_mut();
            library.as_mut().and_then(|library| library.previous_item().cloned())
        };
        if let Some(item) = item {
            self.show_item(item);
        }
    }

    fn navigate_next(&self) {
        let item = {
            let mut library = self.library.borrow_mut();
            library.as_mut().and_then(|library| library.next_item().cloned())
        };
        if let Some(item) = item {
            self.show_item(item);
        }
    }

    fn update_navigation_buttons(&self) {
        let library = self.library.borrow();
        let can_previous = library
            .as_ref()
            .is_some_and(MediaLibrary::can_go_previous);
        let can_next = library.as_ref().is_some_and(MediaLibrary::can_go_next);
        let has_image = library
            .as_ref()
            .and_then(MediaLibrary::current)
            .is_some_and(|item| item.kind == MediaKind::Image);

        self.previous_button.set_sensitive(can_previous);
        self.next_button.set_sensitive(can_next);
        self.toolbar.fit.set_sensitive(has_image);
        self.toolbar.zoom_out.set_sensitive(has_image);
        self.toolbar.zoom_in.set_sensitive(has_image);
        self.toolbar.rotate.set_sensitive(has_image);
    }

    #[cfg(feature = "playback")]
    fn show_image_page(&self) {
        self.media_stack.set_visible_child_name("image");
        self.playback_controls.set_visible(false);
    }

    #[cfg(not(feature = "playback"))]
    fn show_image_page(&self) {}

    #[cfg(feature = "playback")]
    fn toggle_play_pause(&self) {
        let result = self
            .playback_session
            .borrow_mut()
            .as_mut()
            .map(PlaybackSession::toggle_play_pause);

        match result {
            Some(Ok(playing)) => self
                .play_pause_button
                .set_label(if playing { "Pause" } else { "Play" }),
            Some(Err(error)) => {
                warn!(%error, "Could not toggle playback");
                self.playback_status.set_text(&error);
            }
            None => {}
        }
    }

    #[cfg(feature = "playback")]
    fn stop_playback(&self) {
        let was_active = self.playback_session.borrow_mut().take().is_some();
        self.player_picture.set_paintable(None::<&gtk::gdk::Paintable>);
        self.play_pause_button.set_label("Play");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(was_active);
        if was_active {
            self.playback_status.set_text("Stopped");
        }
    }

    #[cfg(not(feature = "playback"))]
    fn stop_playback(&self) {}
}

struct ToolbarButtons {
    open: Button,
    fit: Button,
    zoom_out: Button,
    zoom_in: Button,
    rotate: Button,
}

fn toolbar_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}
