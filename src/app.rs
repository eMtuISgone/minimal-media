//! GTK application shell, active media state and image/player integration.

mod actions;
mod editing;
mod fullscreen;
mod header;
#[cfg(any(feature = "image-edit", feature = "playback"))]
pub(crate) mod icons;
mod info;
mod navigation;
#[cfg(feature = "image-edit")]
mod privacy;
#[cfg(all(windows, feature = "image-edit"))]
mod windows_fonts;

#[cfg(test)]
use fullscreen::pointer_moved;
use header::{fullscreen_icon_button, overlay_nav_button, toolbar_icon_button, HeaderIcon};
use std::cell::{Cell, RefCell};
#[cfg(any(feature = "trim", feature = "image-edit"))]
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::cairo::{Context, LineCap, LineJoin};
use gtk::gdk;
use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib::SourceId;
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use gtk::{
    Application, ApplicationWindow, Button, CssProvider, DrawingArea, HeaderBar, Label, Orientation,
};
use tracing::{info, warn};

#[cfg(feature = "image-edit")]
use crate::image::ImageEditor;
use crate::image::ImageViewer;
use crate::library::{FileVersion, MediaItem, MediaKind, MediaLibrary};

#[cfg(feature = "playback")]
use crate::playback::PlayerView;

#[cfg(feature = "trim")]
use crate::trim::TrimPanel;

const RAPID_STEP: Duration = Duration::from_millis(350);
const PLAYBACK_SETTLE: Duration = Duration::from_millis(160);

const APP_ID: &str = "app.minimalmedia.viewer";
const WINDOW_TITLE: &str = "Minimal Media";
const FULLSCREEN_CHROME_HIDE_DELAY: Duration = Duration::from_millis(3000);
#[cfg(feature = "playback")]
const KEYBOARD_SEEK_SECONDS: f64 = 10.0;
#[cfg(feature = "playback")]
const KEYBOARD_VOLUME_STEP: f64 = 0.05;

/// Keep controls on the main surface. Wayland can dismiss even a non-grabbing
/// popup when focus follows the pointer into a neighbouring window.
#[cfg(any(feature = "image-edit", feature = "playback"))]
pub(crate) fn attach_panel(
    trigger: &gtk::ToggleButton,
    above: bool,
    build: impl Fn(&gtk::ToggleButton) -> gtk::Widget + 'static,
) {
    let panel = std::cell::OnceCell::new();
    let position = RefCell::new(None);
    trigger.connect_unmap(|button| button.set_active(false));
    trigger.connect_toggled(move |button| {
        let Some(layer) = button
            .ancestor(gtk::Overlay::static_type())
            .and_downcast::<gtk::Overlay>()
        else {
            return;
        };
        let panel = panel.get_or_init(|| {
            let panel = build(button);
            let events = gtk::EventControllerLegacy::new();
            events.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = button.downgrade();
            let body = panel.downgrade();
            events.connect_event(move |controller, event| {
                use gtk::glib::Propagation::{Proceed, Stop};
                let (Some(button), Some(body), Some(window)) =
                    (weak.upgrade(), body.upgrade(), controller.widget())
                else {
                    return Proceed;
                };
                if event.downcast_ref::<gdk::KeyEvent>().is_some_and(|key| {
                    key.event_type() == gdk::EventType::KeyPress && key.keyval() == gdk::Key::Escape
                }) {
                    button.set_active(false);
                    button.grab_focus();
                    return Stop;
                }
                if !matches!(
                    event.event_type(),
                    gdk::EventType::ButtonPress | gdk::EventType::TouchBegin
                ) {
                    return Proceed;
                }
                let Some((x, y)) = event.position() else {
                    return Proceed;
                };
                let Some(hit) = window.pick(x, y, gtk::PickFlags::DEFAULT) else {
                    return Proceed;
                };
                if hit == body
                    || hit.is_ancestor(&body)
                    || hit == button
                    || hit.is_ancestor(&button)
                {
                    return Proceed;
                }
                button.set_active(false);
                // Don't start a stroke or resume playback while dismissing the panel.
                if hit.is::<Button>() || hit.ancestor(Button::static_type()).is_some() {
                    Proceed
                } else {
                    Stop
                }
            });
            let outside = events.clone();
            panel.connect_map(move |p| {
                if let Some(window) = p.root().and_downcast::<gtk::Window>() {
                    window.add_controller(outside.clone());
                }
            });
            panel.connect_unmap(move |_| {
                if let Some(window) = events.widget() {
                    window.remove_controller(&events);
                }
            });
            panel
        });
        if !button.is_active() {
            if let Some(id) = position.take() {
                layer.disconnect(id);
                layer.remove_overlay(panel);
            }
            return;
        }
        let anchor = button.downgrade();
        let body = panel.downgrade();
        position.replace(Some(layer.connect_get_child_position(
            move |layer, child| {
                if *child != body.upgrade()? {
                    return None;
                }
                let rect = anchor.upgrade()?.compute_bounds(layer)?;
                let width = child
                    .measure(gtk::Orientation::Horizontal, -1)
                    .1
                    .min(layer.width());
                let height = child
                    .measure(gtk::Orientation::Vertical, width)
                    .1
                    .min(layer.height());
                let x = (rect.x() + (rect.width() - width as f32) / 2.).round() as i32;
                let y = if above {
                    rect.y() as i32 - height - 6
                } else {
                    (rect.y() + rect.height()) as i32 + 6
                };
                Some(gdk::Rectangle::new(
                    x.clamp(0, layer.width() - width),
                    y.clamp(0, layer.height() - height),
                    width,
                    height,
                ))
            },
        )));
        layer.add_overlay(panel);
    });
}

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
    let controller_slot: Rc<RefCell<Option<Rc<AppController>>>> = Rc::new(RefCell::new(None));

    application.connect_startup(|_| {
        #[cfg(all(windows, feature = "image-edit"))]
        windows_fonts::load();
        load_application_css();
    });

    let activate_slot = Rc::clone(&controller_slot);
    application.connect_activate(move |app| {
        let controller = ensure_controller(app, &activate_slot);
        controller.window.present();
    });

    application.connect_open(move |app, files, _hint| {
        let controller = ensure_controller(app, &controller_slot);
        if let Some(first_file) = files.first() {
            controller.open_file(first_file);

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

/// Keep at most one pending modal operation for a view. The callback
/// releases the guard before opening the next step (e.g. Save → Overwrite).
#[derive(Default)]
pub(crate) struct DialogState(Rc<Cell<bool>>);

pub(crate) struct DialogGuard(Rc<Cell<bool>>);

impl DialogState {
    pub(crate) fn active(&self) -> bool {
        self.0.get()
    }

    pub(crate) fn begin(&self) -> Option<DialogGuard> {
        (!self.0.replace(true)).then(|| DialogGuard(self.0.clone()))
    }
}

impl Drop for DialogGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub(crate) fn dialog_cancelled(error: &gtk::glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed)
        || error.matches(gtk::DialogError::Cancelled)
        || error.matches(gio::IOErrorEnum::Cancelled)
}

struct AppController {
    dialog: DialogState,
    window: ApplicationWindow,
    header_bar: HeaderBar,
    #[cfg(feature = "image-edit")]
    cleaning: Cell<bool>,
    info_panel: RefCell<Option<info::Panel>>,
    title_label: Label,
    content: gtk::Overlay,
    viewer: ImageViewer,
    #[cfg(feature = "image-edit")]
    image_stack: gtk::Stack,
    #[cfg(feature = "image-edit")]
    image_editor: ImageEditor,
    library: RefCell<Option<MediaLibrary>>,
    pending_open: RefCell<Option<gio::Cancellable>>,
    preparing_preview: Cell<bool>,
    queued_open: RefCell<Option<PathBuf>>,
    last_step: Cell<Option<Instant>>,
    pending_playback: RefCell<Option<SourceId>>,
    previous_button: Button,
    next_button: Button,
    toolbar: ToolbarButtons,
    fullscreen_hide_source: RefCell<Option<SourceId>>,
    fullscreen_icon_active: Rc<Cell<bool>>,
    fullscreen_icon_area: DrawingArea,
    chrome_visible: Cell<bool>,
    hide_deadline: Cell<Option<Instant>>,
    last_pointer_pos: Cell<Option<(f64, f64)>>,
    #[cfg(feature = "playback")]
    player: PlayerView,
    #[cfg(feature = "trim")]
    trim_panel: TrimPanel,
}

impl AppController {
    fn new(application: &Application) -> Self {
        let viewer = ImageViewer::new();
        let header_bar = HeaderBar::new();
        let title_label = Label::new(Some(WINDOW_TITLE));
        title_label.add_css_class("header-title");
        title_label.set_ellipsize(EllipsizeMode::Middle);
        title_label.set_valign(gtk::Align::Center);
        header_bar.set_title_widget(Some(&title_label));
        header_bar.set_show_title_buttons(true);

        let open_button = toolbar_icon_button(HeaderIcon::Open, "Open a media file (Ctrl+O)");
        let previous_button =
            overlay_nav_button(HeaderIcon::Previous, "Previous media (Alt+Left / Page Up)");
        previous_button.set_halign(gtk::Align::Start);
        previous_button.set_valign(gtk::Align::Center);
        previous_button.set_margin_start(12);
        let next_button =
            overlay_nav_button(HeaderIcon::Next, "Next media (Alt+Right / Page Down)");
        next_button.set_halign(gtk::Align::End);
        next_button.set_valign(gtk::Align::Center);
        next_button.set_margin_end(12);
        let zoom_out_button = toolbar_icon_button(HeaderIcon::ZoomOut, "Zoom out (−)");
        let zoom_in_button = toolbar_icon_button(HeaderIcon::ZoomIn, "Zoom in (+)");
        let rotate_button = toolbar_icon_button(HeaderIcon::RotateCw, "Rotate image clockwise");
        let (fullscreen_button, fullscreen_icon_active, fullscreen_icon_area) =
            fullscreen_icon_button("Toggle fullscreen");
        let info_button = toolbar_icon_button(HeaderIcon::Info, "Media information (I)");
        info_button.set_sensitive(false);
        let edit_button = toolbar_icon_button(HeaderIcon::Edit, "Open a media file to edit");
        edit_button.set_sensitive(false);

        header_bar.pack_start(&open_button);
        header_bar.pack_start(&info_button);

        // `pack_end` arranges children right-to-left.
        header_bar.pack_end(&fullscreen_button);
        header_bar.pack_end(&edit_button);
        header_bar.pack_end(&rotate_button);
        header_bar.pack_end(&zoom_in_button);
        header_bar.pack_end(&zoom_out_button);

        let content = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();

        #[cfg(feature = "image-edit")]
        let (image_stack, image_editor) = {
            let stack = gtk::Stack::new();
            stack.set_hexpand(true);
            stack.set_vexpand(true);
            let editor = ImageEditor::new();
            stack.add_named(&viewer.widget(), Some("view"));
            stack.add_named(editor.widget(), Some("edit"));
            stack.set_visible_child_name("view");
            (stack, editor)
        };

        #[cfg(all(feature = "playback", feature = "image-edit"))]
        let player = PlayerView::new(&image_stack);
        #[cfg(all(feature = "playback", not(feature = "image-edit")))]
        let player = PlayerView::new(&viewer.widget());

        #[cfg(feature = "trim")]
        let trim_panel = TrimPanel::new(player.clone());

        #[cfg(feature = "playback")]
        {
            content.append(player.stack_widget());
            #[cfg(feature = "trim")]
            content.append(trim_panel.widget());
            content.append(player.controls_widget());
        }

        #[cfg(all(not(feature = "playback"), feature = "image-edit"))]
        content.append(&image_stack);
        #[cfg(all(not(feature = "playback"), not(feature = "image-edit")))]
        content.append(&viewer.widget());

        let content = gtk::Overlay::builder().child(&content).build();
        content.add_overlay(&previous_button);
        content.add_overlay(&next_button);

        let root = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();
        root.append(&header_bar);
        root.append(&content);

        let empty_titlebar = gtk::Box::new(Orientation::Horizontal, 0);
        empty_titlebar.set_visible(false);

        let window = ApplicationWindow::builder()
            .application(application)
            .title(WINDOW_TITLE)
            .default_width(900)
            .default_height(600)
            .child(&root)
            .build();
        window.add_css_class("minimal-media");
        window.set_titlebar(Some(&empty_titlebar));

        let controller = Self {
            dialog: DialogState::default(),
            window,
            header_bar,
            #[cfg(feature = "image-edit")]
            cleaning: Cell::new(false),
            info_panel: RefCell::new(None),
            title_label,
            content,
            viewer,
            #[cfg(feature = "image-edit")]
            image_stack,
            #[cfg(feature = "image-edit")]
            image_editor,
            library: RefCell::new(None),
            pending_open: RefCell::new(None),
            preparing_preview: Cell::new(false),
            queued_open: RefCell::new(None),
            last_step: Cell::new(None),
            pending_playback: RefCell::new(None),
            previous_button,
            next_button,
            toolbar: ToolbarButtons {
                open: open_button,
                info: info_button,
                fullscreen: fullscreen_button,
                zoom_out: zoom_out_button,
                zoom_in: zoom_in_button,
                rotate: rotate_button,
                edit: edit_button,
            },
            fullscreen_hide_source: RefCell::new(None),
            fullscreen_icon_active,
            fullscreen_icon_area,
            chrome_visible: Cell::new(true),
            hide_deadline: Cell::new(None),
            last_pointer_pos: Cell::new(None),
            #[cfg(feature = "playback")]
            player,
            #[cfg(feature = "trim")]
            trim_panel,
        };
        controller.update_navigation_buttons();
        controller
    }

    fn dialog_active(&self) -> bool {
        #[cfg(feature = "image-edit")]
        if self.image_editor.dialog_active() || self.cleaning.get() {
            return true;
        }
        #[cfg(feature = "trim")]
        if self.trim_panel.dialog_active() {
            return true;
        }
        #[cfg(feature = "playback")]
        if self.player.selecting_subtitle() {
            return true;
        }
        self.dialog.active()
    }

    fn copy_current_image(&self) {
        let is_image = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .is_some_and(|item| item.kind == MediaKind::Image);
        if !is_image {
            return;
        }
        match self.viewer.copy_to_clipboard() {
            Ok(()) => info!("Copied image to clipboard"),
            Err(error) => warn!(%error, "Could not copy image to clipboard"),
        }
    }

    fn request_trash_current(self: &Rc<Self>) {
        let has_current = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .is_some();
        if !has_current {
            return;
        }
        self.confirm_before_media_switch(|controller| controller.request_trash_current_now());
    }

    fn request_trash_current_now(self: &Rc<Self>) {
        let current = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .cloned();
        let Some(item) = current else {
            return;
        };

        let version = match item.kind {
            MediaKind::Image => self.viewer.source_version(&item.path),
            #[cfg(feature = "playback")]
            _ => self.player.source_version(),
            #[cfg(not(feature = "playback"))]
            _ => None,
        };
        let path = item.path;
        let Some(expected) = FileVersion::destination(&path)
            .ok()
            .flatten()
            .filter(|current| version.is_none_or(|shown| shown == *current))
        else {
            self.trash_changed_notice();
            return;
        };
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());

        let alert = gtk::AlertDialog::builder()
            .message("Move to Trash?")
            .detail(format!(
                "\"{file_name}\" will be moved to the system trash."
            ))
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        alert.set_buttons(&["Cancel", "Move to Trash"]);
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
                        controller.trash_media_file(path, expected);
                    }
                }
            },
        );
    }

    fn trash_changed_notice(&self) {
        gtk::AlertDialog::builder()
            .message("Could not verify the file")
            .detail(
                "The file changed or is no longer available. Reopen it before moving it to trash.",
            )
            .modal(true)
            .build()
            .show(Some(&self.window));
    }

    fn trash_media_file(&self, path: PathBuf, expected: FileVersion) {
        // A second open request may have arrived while the prompt was visible.
        let current = self
            .library
            .borrow()
            .as_ref()
            .and_then(MediaLibrary::current)
            .cloned();
        let Some(item) = current.filter(|item| item.path == path) else {
            return;
        };
        if self.is_image_editor_open() {
            return;
        }
        #[cfg(feature = "trim")]
        if self.trim_panel.is_exporting() {
            return;
        }
        let changed = FileVersion::destination(&item.path).ok().flatten() != Some(expected);
        if changed {
            self.trash_changed_notice();
            return;
        }
        #[cfg(all(windows, feature = "playback"))]
        let resume = self.player.is_active().then(|| {
            let state = (self.player.is_playing(), self.player.position_ns());
            self.stop_playback();
            state
        });

        if let Err(error) = gio::File::for_path(&item.path).trash(None::<&gio::Cancellable>) {
            #[cfg(all(windows, feature = "playback"))]
            if let Some((playing, position)) = resume {
                self.player.reopen(&item, playing, position);
            }
            warn!(path = %path.display(), %error, "Could not move file to trash");
            let alert = gtk::AlertDialog::builder()
                .message("Could not move file to trash")
                .detail(error.to_string())
                .modal(true)
                .build();
            alert.show(Some(&self.window));
            return;
        }

        self.cancel_open();
        self.close_trim_panel();
        self.stop_playback();
        info!(path = %path.display(), "Moved media file to system trash");
        self.viewer.invalidate_cache(&path);
        let next_item = self
            .library
            .borrow_mut()
            .as_mut()
            .and_then(|lib| lib.remove_path_and_select_neighbor(&path));

        if let Some(item) = next_item {
            self.show_item(item);
        } else {
            self.show_image_page();
            self.viewer
                .show_message("Folder has no remaining media files.");
            self.update_navigation_buttons();
            self.update_window_title();
        }
    }

    fn update_window_title(&self) {
        self.close_info();
        let library = self.library.borrow();
        let formatted = library.as_ref().and_then(|lib| {
            let item = lib.current()?;
            let index = lib.current_index()? + 1;
            let total = lib.len();
            let name = item
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| WINDOW_TITLE.to_string());
            Some((
                format!("{name}  [{index} ~ {total}]"),
                format!("{name} [{index} ~ {total}] — {WINDOW_TITLE}"),
            ))
        });

        match formatted {
            Some((bar_title, window_title)) => {
                self.title_label.set_text(&bar_title);
                self.window.set_title(Some(&window_title));
            }
            None => {
                self.title_label.set_text(WINDOW_TITLE);
                self.window.set_title(Some(WINDOW_TITLE));
            }
        }
    }

    fn update_navigation_buttons(&self) {
        let library = self.library.borrow();
        let can_previous = library.as_ref().is_some_and(MediaLibrary::can_go_previous);
        let can_next = library.as_ref().is_some_and(MediaLibrary::can_go_next);
        let current_kind = library
            .as_ref()
            .and_then(MediaLibrary::current)
            .map(|item| item.kind);
        let has_image = current_kind == Some(MediaKind::Image);
        let editing = self.is_image_editor_open();

        #[cfg(feature = "image-edit")]
        {
            let can_clean = has_image
                && !self.cleaning.get()
                && library
                    .as_ref()
                    .and_then(MediaLibrary::current)
                    .is_some_and(|item| crate::image::privacy::supported(&item.path));
            self.image_editor.set_privacy_sensitive(can_clean);
        }
        let show_nav = !editing && (!self.is_fullscreen() || self.chrome_visible.get());
        self.toolbar.info.set_sensitive(current_kind.is_some());
        self.previous_button.set_visible(show_nav && can_previous);
        self.previous_button.set_sensitive(can_previous);
        self.next_button.set_visible(show_nav && can_next);
        self.next_button.set_sensitive(can_next);

        let show_image_tools = has_image && !editing;
        self.toolbar.zoom_out.set_visible(show_image_tools);
        self.toolbar.zoom_out.set_sensitive(show_image_tools);
        self.toolbar.zoom_in.set_visible(show_image_tools);
        self.toolbar.zoom_in.set_sensitive(show_image_tools);
        self.toolbar.rotate.set_visible(show_image_tools);
        self.toolbar.rotate.set_sensitive(show_image_tools);

        let (can_edit, edit_tooltip) = match current_kind {
            Some(MediaKind::Image) => (
                cfg!(feature = "image-edit"),
                if cfg!(feature = "image-edit") {
                    "Edit image (crop, rotate, annotate)"
                } else {
                    "Image editing is disabled in this build (Cargo feature: image-edit)"
                },
            ),
            Some(MediaKind::Audio) => (
                cfg!(feature = "trim"),
                if cfg!(feature = "trim") {
                    "Trim audio"
                } else {
                    "Audio trimming is disabled in this build (Cargo feature: trim)"
                },
            ),
            Some(MediaKind::Video) => (
                cfg!(feature = "trim"),
                if cfg!(feature = "trim") {
                    "Trim video"
                } else {
                    "Video trimming is disabled in this build (Cargo feature: trim)"
                },
            ),
            None => (false, "Open a media file to edit"),
        };
        self.toolbar
            .edit
            .set_sensitive(can_edit && self.pending_playback.borrow().is_none());
        self.toolbar.edit.set_tooltip_text(Some(edit_tooltip));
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

    #[cfg(feature = "playback")]
    fn set_player_chrome_visible(&self, visible: bool) {
        self.player.set_chrome_visible(visible);
    }

    #[cfg(not(feature = "playback"))]
    fn set_player_chrome_visible(&self, _visible: bool) {}

    fn is_any_popover_open(&self) -> bool {
        #[cfg(feature = "playback")]
        let playback_open = self.player.is_popover_open();
        #[cfg(not(feature = "playback"))]
        let playback_open = false;

        #[cfg(feature = "image-edit")]
        let editor_open = self.image_editor.is_popover_open();
        #[cfg(not(feature = "image-edit"))]
        let editor_open = false;

        playback_open || editor_open
    }
}

impl Drop for AppController {
    fn drop(&mut self) {
        self.close_info();
        self.cancel_open();
        self.cancel_fullscreen_hide_timer();
    }
}

struct ToolbarButtons {
    open: Button,
    info: Button,
    fullscreen: Button,
    zoom_out: Button,
    zoom_in: Button,
    rotate: Button,
    edit: Button,
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;

    #[test]
    fn dialog_guard_rejects_duplicates_and_releases_before_next_step() {
        let state = DialogState::default();
        let save = state.begin().unwrap();
        assert!(state.begin().is_none());
        assert!(state.active());
        drop(save);
        let overwrite = state.begin().unwrap();
        assert!(state.begin().is_none());
        drop(overwrite);
        assert!(!state.active());
        assert!(dialog_cancelled(&gtk::glib::Error::new(
            gtk::DialogError::Dismissed,
            "cancel"
        )));
        assert!(!dialog_cancelled(&gtk::glib::Error::new(
            gio::IOErrorEnum::Failed,
            "error"
        )));
    }

    #[test]
    fn slow_motion_accumulates_and_jitter_does_not_wake_controls() {
        let anchor = Cell::new(None);
        assert!(pointer_moved(&anchor, 10., 10.));
        for x in [11., 9., 10., 11., 12.] {
            assert!(!pointer_moved(&anchor, x, 10.));
        }
        assert!(pointer_moved(&anchor, 13., 10.));
        assert!(!pointer_moved(&anchor, 13., 10.));
        assert!(pointer_moved(&anchor, 15., 12.));
    }

    #[cfg(feature = "image-edit")]
    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn rejected_open_preserves_editor() {
        gtk::init().unwrap();
        let app = Application::builder()
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let controller = Rc::new(AppController::new(&app));
        controller.install_actions();
        let library = MediaLibrary::from_file("data/screenshots/ss1.png").unwrap();
        let path = library.current().unwrap().path.clone();
        controller.library.replace(Some(library));
        let surface = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 3, 4).unwrap();
        controller.open_editor_surface(
            path.clone(),
            surface,
            crate::library::FileVersion::read(&path).unwrap(),
        );
        controller.open_file(&gio::File::for_uri("https://example.invalid/photo.png"));
        assert!(controller.is_image_editor_open());
        assert_eq!(
            controller
                .library
                .borrow()
                .as_ref()
                .unwrap()
                .current()
                .unwrap()
                .path,
            path
        );
        // A corrupt neighbor reached via a side button must not advance the library.
        let folder = std::env::temp_dir().join(format!("mm-neighbor-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let good = folder.join("A.png");
        std::fs::copy(&path, &good).unwrap();
        std::fs::write(folder.join("B.png"), b"broken").unwrap();
        let library = MediaLibrary::from_file(&good).unwrap();
        let current = library.current().unwrap().clone();
        controller.library.replace(Some(library));
        controller.image_editor.open(current.path.clone()).unwrap();
        controller.navigate_next();
        let context = gtk::glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while controller.pending_open.borrow().is_some() && Instant::now() < deadline {
            context.block_on(gtk::glib::timeout_future(Duration::from_millis(10)));
        }
        assert!(controller.pending_open.borrow().is_none());
        assert!(controller.is_image_editor_open());
        assert_eq!(
            controller.library.borrow().as_ref().unwrap().current(),
            Some(&current)
        );
        controller.window.destroy();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(all(feature = "image-edit", feature = "playback"))]
    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn fullscreen_chrome_lifecycle() {
        gtk::init().expect("GTK display");
        let app = Application::builder()
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).expect("register");
        let controller = Rc::new(AppController::new(&app));
        controller.install_actions();
        let library = MediaLibrary::from_file("data/screenshots/ss1.png").expect("fixture");
        controller.library.replace(Some(library));
        let stack = controller.player.stack_widget();
        let canvas = controller.viewer.widget().child().expect("canvas");
        let page = stack.child_by_name("playback").expect("playback page");
        let picture = page.first_child().expect("picture");

        // Unmapped windows accept fullscreen synchronously without a WM.
        controller.window.fullscreen();
        let armed = || controller.fullscreen_hide_source.borrow().is_some();
        assert!(armed());
        controller.on_pointer_motion(10., 10.);
        let context = gtk::glib::MainContext::default();
        context.block_on(gtk::glib::timeout_future(Duration::from_millis(3300)));
        assert!(!armed());
        assert!(!controller.chrome_visible.get());
        assert!(canvas.cursor().is_some());
        stack.set_visible_child_name("playback");
        assert!(picture.cursor().is_some());
        stack.set_visible_child_name("image");
        assert!(!controller.chrome_visible.get());

        controller.on_pointer_motion(11., 10.);
        assert!(!armed());
        controller.on_pointer_motion(13., 10.);
        assert!(armed());
        assert!(canvas.cursor().is_none() && picture.cursor().is_none());
        controller.toggle_info();
        assert!(!armed());
        assert!(controller.close_info());
        assert!(armed());
        controller.image_stack.set_visible_child_name("edit");
        assert!(!armed());
        controller.image_stack.set_visible_child_name("view");
        assert!(armed());
        controller.window.unfullscreen();
        assert!(!armed());
        controller.window.destroy();
    }
}
