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
use crate::playback::PlayerView;

const APP_ID: &str = "app.minimalmedia.viewer";
const WINDOW_TITLE: &str = "Minimal Media";
#[cfg(feature = "playback")]
const KEYBOARD_SEEK_SECONDS: f64 = 10.0;
#[cfg(feature = "playback")]
const KEYBOARD_VOLUME_STEP: f64 = 0.05;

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
    player: PlayerView,
}

impl AppController {
    fn new(application: &Application) -> Self {
        let viewer = ImageViewer::new();
        let header_bar = HeaderBar::new();
        header_bar.set_title_widget(Some(&Label::new(Some(WINDOW_TITLE))));
        header_bar.set_show_title_buttons(true);

        let open_button = toolbar_button("Open", "Open a media file (Ctrl+O)");
        let previous_button = toolbar_button("Previous", "Previous media (Alt+Left / Page Up)");
        let next_button = toolbar_button("Next", "Next media (Alt+Right / Page Down)");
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
        let player = PlayerView::new(&viewer.widget());

        #[cfg(feature = "playback")]
        {
            content.append(player.stack_widget());
            content.append(player.controls_widget());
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
            player,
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

            let alt_pressed = modifiers.contains(gdk::ModifierType::ALT_MASK);
            if alt_pressed {
                match key {
                    gdk::Key::Left => {
                        controller.navigate_previous();
                        return gtk::glib::Propagation::Stop;
                    }
                    gdk::Key::Right => {
                        controller.navigate_next();
                        return gtk::glib::Propagation::Stop;
                    }
                    _ => return gtk::glib::Propagation::Proceed,
                }
            }

            #[cfg(feature = "playback")]
            if controller.player.is_active() {
                match key {
                    gdk::Key::Left => {
                        controller.player.seek_relative(-KEYBOARD_SEEK_SECONDS);
                        return gtk::glib::Propagation::Stop;
                    }
                    gdk::Key::Right => {
                        controller.player.seek_relative(KEYBOARD_SEEK_SECONDS);
                        return gtk::glib::Propagation::Stop;
                    }
                    gdk::Key::Up => {
                        controller.player.adjust_volume(KEYBOARD_VOLUME_STEP);
                        return gtk::glib::Propagation::Stop;
                    }
                    gdk::Key::Down => {
                        controller.player.adjust_volume(-KEYBOARD_VOLUME_STEP);
                        return gtk::glib::Propagation::Stop;
                    }
                    gdk::Key::space => {
                        controller.player.toggle_play_pause();
                        return gtk::glib::Propagation::Stop;
                    }
                    _ => {
                        if key
                            .to_unicode()
                            .is_some_and(|character| character.eq_ignore_ascii_case(&'m'))
                        {
                            controller.player.toggle_mute();
                            return gtk::glib::Propagation::Stop;
                        }
                    }
                }
            }

            match key {
                gdk::Key::Left | gdk::Key::Page_Up => controller.navigate_previous(),
                gdk::Key::Right | gdk::Key::Page_Down => controller.navigate_next(),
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
        self.player.open(item);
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
        self.player.show_image();
    }

    #[cfg(not(feature = "playback"))]
    fn show_image_page(&self) {}

    #[cfg(feature = "playback")]
    fn stop_playback(&self) {
        self.player.stop();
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
