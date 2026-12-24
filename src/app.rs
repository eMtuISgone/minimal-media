//! GTK application shell, active media state and image/player integration.

#[cfg(any(feature = "image-edit", feature = "playback"))]
pub(crate) mod icons;
mod info;
#[cfg(feature = "image-edit")]
mod privacy;
#[cfg(all(windows, feature = "image-edit"))]
mod windows_fonts;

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
use crate::library::{MediaItem, MediaKind, MediaLibrary};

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

    fn shortcuts_blocked(&self) -> bool {
        if self.dialog_active() {
            return true;
        }
        // GTK entries delegate focus to an internal Text widget.
        self.is_any_popover_open()
            || gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|focus| {
                focus.is::<gtk::Text>()
                    || focus.is::<gtk::Entry>()
                    || focus.is::<gtk::TextView>()
                    || focus.is::<gtk::SearchEntry>()
                    || focus.is::<gtk::SpinButton>()
            })
    }

    fn bind_navigation(
        self: &Rc<Self>,
        button: &Button,
        side_button: u32,
        navigate: fn(&Rc<Self>),
    ) {
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                navigate(&controller);
            }
        });

        let click = gtk::GestureClick::new();
        click.set_button(side_button);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, _, _| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            if controller.shortcuts_blocked() {
                return;
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            navigate(&controller);
        });
        self.window.add_controller(click);
    }

    fn install_actions(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(controller) = weak.upgrade() {
                if controller.dialog_active() {
                    return gtk::glib::Propagation::Stop;
                }
                #[cfg(feature = "image-edit")]
                if controller.image_editor.is_saving() {
                    return gtk::glib::Propagation::Stop;
                }
                #[cfg(feature = "image-edit")]
                if controller.is_image_editor_open() && controller.image_editor.is_dirty() {
                    controller.image_editor.request_window_close();
                    return gtk::glib::Propagation::Stop;
                }
                #[cfg(feature = "trim")]
                if controller.trim_panel.is_exporting() {
                    controller.trim_panel.request_close(true);
                    return gtk::glib::Propagation::Stop;
                }
                controller.close_info();
                controller.cancel_open();
            }
            gtk::glib::Propagation::Proceed
        });

        // GDK reports the Back/Forward side buttons as 8/9 on Linux.
        self.bind_navigation(&self.previous_button, 8, Self::navigate_previous);
        self.bind_navigation(&self.next_button, 9, Self::navigate_next);

        self.install_info_dismissal();
        let weak = Rc::downgrade(self);
        self.toolbar.info.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.toggle_info();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.open.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.open_dialog();
            }
        });

        let weak = Rc::downgrade(self);
        self.toolbar.fullscreen.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.toggle_fullscreen();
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
        self.toolbar.edit.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.toggle_contextual_edit();
            }
        });

        #[cfg(feature = "trim")]
        {
            let weak = Rc::downgrade(self);
            self.trim_panel.set_on_exported(move |saved_path| {
                if let Some(controller) = weak.upgrade() {
                    controller.on_trim_exported(saved_path);
                }
            });
        }

        #[cfg(feature = "image-edit")]
        {
            let weak = Rc::downgrade(self);
            self.image_editor.set_on_saved(move |saved_path| {
                if let Some(controller) = weak.upgrade() {
                    controller.on_image_saved(saved_path);
                }
            });

            let weak = Rc::downgrade(self);
            self.image_editor.set_on_closed(move || {
                if let Some(controller) = weak.upgrade() {
                    controller.finish_close_image_editor();
                }
            });

            let weak = Rc::downgrade(self);
            self.image_editor.set_on_fullscreen_requested(move || {
                if let Some(controller) = weak.upgrade() {
                    controller.toggle_fullscreen();
                }
            });

            let weak = Rc::downgrade(self);
            self.image_editor.set_on_privacy_requested(move || {
                if let Some(controller) = weak.upgrade() {
                    controller.review_privacy();
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.window.connect_fullscreened_notify(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.on_fullscreen_changed();
            }
        });

        let weak = Rc::downgrade(self);
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(move |_controller, x, y| {
            if let Some(controller) = weak.upgrade() {
                controller.on_pointer_motion(x, y);
            }
        });
        // Header visibility moves the content origin under a stationary pointer.
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        self.window.add_controller(motion);

        #[cfg(feature = "playback")]
        {
            let weak = Rc::downgrade(self);
            self.player.on_tracks_toggled(move || {
                if let Some(controller) = weak.upgrade() {
                    controller.schedule_fullscreen_hide();
                }
            });
        }
        #[cfg(feature = "image-edit")]
        {
            let weak = Rc::downgrade(self);
            self.image_stack.connect_visible_child_notify(move |_| {
                if let Some(controller) = weak.upgrade() {
                    if controller.is_image_editor_open() && !controller.chrome_visible.get() {
                        controller.set_fullscreen_chrome_visible(true);
                    }
                    controller.schedule_fullscreen_hide();
                }
            });
        }

        // Drag-and-drop local files onto the window to open them.
        let drop_target = gtk::DropTarget::new(gio::File::static_type(), gdk::DragAction::COPY);
        let weak = Rc::downgrade(self);
        drop_target.connect_drop(move |_target, value, _x, _y| {
            let Some(controller) = weak.upgrade() else {
                return false;
            };
            let Ok(file) = value.get::<gio::File>() else {
                return false;
            };
            controller.open_file(&file);
            true
        });
        self.content.add_controller(drop_target);

        let popover_was_open = Rc::new(Cell::new(false));
        let media_click = gtk::GestureClick::new();
        media_click.set_button(gdk::BUTTON_PRIMARY);
        let weak_press = Rc::downgrade(self);
        let popover_on_press = Rc::clone(&popover_was_open);
        media_click.connect_pressed(move |_gesture, _n_press, _x, _y| {
            let open = weak_press
                .upgrade()
                .is_some_and(|controller| controller.is_any_popover_open());
            popover_on_press.set(open);
        });
        let weak = Rc::downgrade(self);
        let popover_on_release = Rc::clone(&popover_was_open);
        media_click.connect_released(move |_gesture, n_press, _x, _y| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            if popover_on_release.replace(false) || controller.is_any_popover_open() {
                return;
            }
            if n_press == 1 {
                #[cfg(feature = "playback")]
                if controller.player.is_active() {
                    controller.player.toggle_play_pause();
                }
            } else if n_press == 2 && !controller.is_image_editor_open() {
                // Restore play/pause state toggled by the first click of the
                // double-click so double-clicking to fullscreen keeps playback
                // in its prior state.
                #[cfg(feature = "playback")]
                if controller.player.is_active() {
                    controller.player.toggle_play_pause();
                }
                controller.toggle_fullscreen();
            }
        });
        #[cfg(feature = "playback")]
        self.player.stack_widget().add_controller(media_click);
        #[cfg(not(feature = "playback"))]
        self.viewer.widget().add_controller(media_click);

        let weak = Rc::downgrade(self);
        let key_controller = gtk::EventControllerKey::new();
        // Capture phase ensures application shortcuts take priority over whichever
        // toolbar button or scale widget last received focus (so Space never
        // re-triggers Next/Mute/Open and Up/Down never scrub the seek bar).
        key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_controller.connect_key_pressed(move |_controller, key, _keycode, modifiers| {
            let Some(controller) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };

            if controller.shortcuts_blocked() {
                return gtk::glib::Propagation::Proceed;
            }

            if controller
                .info_panel
                .borrow()
                .as_ref()
                .is_some_and(|panel| panel.handle_shortcut(key, modifiers))
            {
                return gtk::glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape && controller.close_info() {
                return gtk::glib::Propagation::Stop;
            }
            if info::is_shortcut(key.to_unicode(), modifiers) {
                controller.toggle_info();
                return gtk::glib::Propagation::Stop;
            }

            let control_pressed = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            let shift_pressed = modifiers.contains(gdk::ModifierType::SHIFT_MASK);

            #[cfg(feature = "image-edit")]
            if controller.is_image_editor_open() {
                if !controller.image_editor.widget().is_sensitive() {
                    return gtk::glib::Propagation::Stop;
                }
                if matches!(key, gdk::Key::Delete | gdk::Key::KP_Delete) {
                    controller.image_editor.delete_selection();
                    return gtk::glib::Propagation::Stop;
                }
                if control_pressed {
                    if let Some(ch) = key.to_unicode() {
                        if ch.eq_ignore_ascii_case(&'v') {
                            controller.image_editor.paste_image();
                            return gtk::glib::Propagation::Stop;
                        }
                        if ch.eq_ignore_ascii_case(&'c') {
                            controller.image_editor.copy_to_clipboard();
                            return gtk::glib::Propagation::Stop;
                        }
                        if ch.eq_ignore_ascii_case(&'s') {
                            controller.image_editor.open_save_dialog();
                            return gtk::glib::Propagation::Stop;
                        }
                        if ch.eq_ignore_ascii_case(&'z') {
                            if shift_pressed {
                                controller.image_editor.redo();
                            } else {
                                controller.image_editor.undo();
                            }
                            return gtk::glib::Propagation::Stop;
                        }
                        if ch.eq_ignore_ascii_case(&'y') {
                            controller.image_editor.redo();
                            return gtk::glib::Propagation::Stop;
                        }
                    }
                }
                if key == gdk::Key::Escape {
                    if controller.image_editor.clear_selection() {
                        return gtk::glib::Propagation::Stop;
                    }
                    if controller.is_fullscreen() {
                        controller.exit_fullscreen();
                    } else {
                        controller.image_editor.request_close();
                    }
                    return gtk::glib::Propagation::Stop;
                }
                return gtk::glib::Propagation::Proceed;
            }
            let _ = shift_pressed;

            if control_pressed {
                if let Some(ch) = key.to_unicode() {
                    if ch.eq_ignore_ascii_case(&'o') {
                        controller.open_dialog();
                        return gtk::glib::Propagation::Stop;
                    }
                    if ch.eq_ignore_ascii_case(&'c') {
                        controller.copy_current_image();
                        return gtk::glib::Propagation::Stop;
                    }
                }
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

            if key == gdk::Key::Escape {
                if controller.is_fullscreen() {
                    controller.exit_fullscreen();
                    return gtk::glib::Propagation::Stop;
                }
                #[cfg(feature = "trim")]
                if controller.trim_panel.is_open() {
                    controller.trim_panel.request_close(false);
                    return gtk::glib::Propagation::Stop;
                }
            }

            if key == gdk::Key::Delete || key == gdk::Key::KP_Delete {
                controller.request_trash_current();
                return gtk::glib::Propagation::Stop;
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
                gdk::Key::space => {}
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

        let path = item.path;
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
                        controller.trash_media_file(path);
                    }
                }
            },
        );
    }

    fn trash_media_file(&self, path: PathBuf) {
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
        #[cfg(all(windows, feature = "playback"))]
        let resume = self.player.is_active().then(|| {
            let state = (self.player.is_playing(), self.player.position_ns());
            self.stop_playback();
            state
        });

        if let Err(error) = gio::File::for_path(&item.path).trash(None::<&gio::Cancellable>) {
            #[cfg(all(windows, feature = "playback"))]
            if let Some((playing, position)) = resume {
                self.player.open(&item);
                if !playing {
                    self.player.pause_if_playing();
                }
                if let Some(position) = position {
                    self.player.seek_to_ns(position);
                }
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

    /// Routes the unified `Edit` header button to the appropriate editor for
    /// the currently open media item (ImageEditor for images, TrimPanel for
    /// audio and video).
    fn toggle_contextual_edit(self: &Rc<Self>) {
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
    fn is_image_editor_open(&self) -> bool {
        self.image_stack.visible_child_name().as_deref() == Some("edit")
    }

    #[cfg(not(feature = "image-edit"))]
    fn is_image_editor_open(&self) -> bool {
        false
    }

    #[cfg(feature = "image-edit")]
    fn set_editor_fullscreen_state(&self, active: bool) {
        self.image_editor.set_fullscreen_active(active);
    }

    #[cfg(not(feature = "image-edit"))]
    fn set_editor_fullscreen_state(&self, _active: bool) {}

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
            self.viewer.prepare_edit(path.clone(), move |surface| {
                if let Some(controller) = weak.upgrade() {
                    controller.open_editor_surface(path, surface);
                }
            });
        }
    }

    #[cfg(feature = "image-edit")]
    fn open_editor_surface(&self, path: PathBuf, surface: gtk::cairo::ImageSurface) {
        match self.image_editor.open_surface(path.clone(), surface) {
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
    fn finish_close_image_editor(&self) {
        self.image_stack.set_visible_child_name("view");
        let show = !self.is_fullscreen() || self.chrome_visible.get();
        self.header_bar.set_visible(show);
        self.update_navigation_buttons();
    }

    #[cfg(feature = "image-edit")]
    fn close_image_editor(&self) {
        if self.is_image_editor_open() {
            self.image_editor.close_and_clear();
            self.image_stack.set_visible_child_name("view");
            let show = !self.is_fullscreen() || self.chrome_visible.get();
            self.header_bar.set_visible(show);
        }
    }

    #[cfg(not(feature = "image-edit"))]
    fn close_image_editor(&self) {}

    #[cfg(feature = "image-edit")]
    fn on_image_saved(&self, saved_path: &Path) {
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
    fn on_trim_exported(&self, saved_path: &Path) {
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
    fn close_trim_panel(&self) {
        self.trim_panel.close();
    }

    #[cfg(not(feature = "trim"))]
    fn close_trim_panel(&self) {}

    #[cfg(feature = "trim")]
    fn set_trim_chrome_visible(&self, visible: bool) {
        self.trim_panel.set_chrome_visible(visible);
    }

    #[cfg(not(feature = "trim"))]
    fn set_trim_chrome_visible(&self, _visible: bool) {}

    fn confirm_before_media_switch(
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

    fn is_fullscreen(&self) -> bool {
        gtk::prelude::GtkWindowExt::is_fullscreen(&self.window)
    }

    fn toggle_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.unfullscreen();
        } else {
            self.window.fullscreen();
        }
    }

    fn exit_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.unfullscreen();
        }
    }

    fn on_fullscreen_changed(self: &Rc<Self>) {
        let fullscreen = self.is_fullscreen();
        self.fullscreen_icon_active.set(fullscreen);
        self.fullscreen_icon_area.queue_draw();
        self.set_editor_fullscreen_state(fullscreen);
        if fullscreen {
            self.toolbar
                .fullscreen
                .set_tooltip_text(Some("Exit fullscreen (Esc)"));
            self.set_fullscreen_chrome_visible(true);
            self.schedule_fullscreen_hide();
        } else {
            self.cancel_fullscreen_hide_timer();
            self.toolbar
                .fullscreen
                .set_tooltip_text(Some("Toggle fullscreen"));
            self.set_fullscreen_chrome_visible(true);
        }
    }

    fn on_pointer_motion(self: &Rc<Self>, x: f64, y: f64) {
        if !pointer_moved(&self.last_pointer_pos, x, y)
            || !self.is_fullscreen()
            || self.is_image_editor_open()
        {
            return;
        }
        if !self.chrome_visible.get() {
            self.set_fullscreen_chrome_visible(true);
        }
        self.schedule_fullscreen_hide();
    }

    fn set_fullscreen_chrome_visible(&self, visible: bool) {
        self.chrome_visible.set(visible);
        let editing = self.is_image_editor_open();
        self.header_bar.set_visible(visible && !editing);
        self.set_trim_chrome_visible(visible);
        self.set_player_chrome_visible(visible);
        self.update_navigation_buttons();
        // GTK stops cursor inheritance at the implicit grab during a mouse
        // press. Cover both stack pages before switching them with Back/Forward.
        let name = (!visible && !editing && self.is_fullscreen()).then_some("none");
        self.content.set_cursor_from_name(name);
        if let Some(column) = self.content.child() {
            column.set_cursor_from_name(name);
        }
        #[cfg(feature = "playback")]
        let media = self.player.stack_widget().clone().upcast::<gtk::Widget>();
        #[cfg(all(not(feature = "playback"), feature = "image-edit"))]
        let media = self.image_stack.clone().upcast::<gtk::Widget>();
        #[cfg(not(any(feature = "playback", feature = "image-edit")))]
        let media = self.viewer.widget().upcast::<gtk::Widget>();
        #[cfg(feature = "image-edit")]
        let editor = Some(self.image_editor.widget().upcast_ref::<gtk::Widget>());
        #[cfg(not(feature = "image-edit"))]
        let editor = None;
        set_media_cursor(&media, editor, name);
    }

    fn can_hide_chrome(&self) -> bool {
        self.is_fullscreen()
            && self.chrome_visible.get()
            && !self.is_image_editor_open()
            && !self.is_any_popover_open()
            && self.info_panel.borrow().is_none()
    }

    fn schedule_fullscreen_hide(self: &Rc<Self>) {
        if !self.can_hide_chrome() {
            self.cancel_fullscreen_hide_timer();
            return;
        }
        self.hide_deadline
            .set(Some(Instant::now() + FULLSCREEN_CHROME_HIDE_DELAY));
        if self.fullscreen_hide_source.borrow().is_none() {
            self.arm_hide_timer(FULLSCREEN_CHROME_HIDE_DELAY);
        }
    }

    fn arm_hide_timer(self: &Rc<Self>, delay: Duration) {
        let weak = Rc::downgrade(self);
        let source_id = gtk::glib::timeout_add_local_once(delay, move || {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            controller.fullscreen_hide_source.take();
            if !controller.can_hide_chrome() {
                return;
            }
            // Motion only moves the deadline. Re-arm once for the remainder.
            let Some(deadline) = controller.hide_deadline.get() else {
                return;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                controller.hide_deadline.set(None);
                controller.set_fullscreen_chrome_visible(false);
            } else {
                controller.arm_hide_timer(remaining.max(Duration::from_millis(1)));
            }
        });
        self.fullscreen_hide_source.replace(Some(source_id));
    }

    fn cancel_fullscreen_hide_timer(&self) {
        self.hide_deadline.set(None);
        if let Some(source_id) = self.fullscreen_hide_source.borrow_mut().take() {
            source_id.remove();
        }
    }

    fn open_dialog(self: &Rc<Self>) {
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

    fn cancel_open(&self) {
        self.cancel_pending_playback();
        self.last_step.set(None);
        if let Some(pending) = self.pending_open.take() {
            pending.cancel();
        }
    }

    fn open_failed(&self, message: &str) {
        self.pending_open.take();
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

    fn open_file(self: &Rc<Self>, file: &gio::File) {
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
                        // Ask only after validation. Edits may have changed during the scan.
                        controller.confirm_before_media_switch(move |controller| {
                            if !pending.is_cancelled() {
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

    fn show_item(&self, item: MediaItem) {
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

    fn show_navigation_target(self: &Rc<Self>, item: MediaItem) {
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

    fn navigate_previous(self: &Rc<Self>) {
        let can_previous = self
            .library
            .borrow()
            .as_ref()
            .is_some_and(MediaLibrary::can_go_previous);
        if !can_previous {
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

    fn navigate_next(self: &Rc<Self>) {
        let can_next = self
            .library
            .borrow()
            .as_ref()
            .is_some_and(MediaLibrary::can_go_next);
        if !can_next {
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

// Keep the last accepted position so slow motion accumulates without
// treating small oscillations around the same point as continuous movement.
fn pointer_moved(anchor: &Cell<Option<(f64, f64)>>, x: f64, y: f64) -> bool {
    if let Some((px, py)) = anchor.get() {
        if (x - px).hypot(y - py) <= 2.0 {
            return false;
        }
    }
    anchor.set(Some((x, y)));
    true
}

fn set_media_cursor(widget: &gtk::Widget, editor: Option<&gtk::Widget>, name: Option<&str>) {
    if Some(widget) == editor {
        return;
    }
    widget.set_cursor_from_name(name);
    let mut child = widget.first_child();
    while let Some(current) = child {
        set_media_cursor(&current, editor, name);
        child = current.next_sibling();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderIcon {
    Open,
    Previous,
    Next,
    Info,
    ZoomOut,
    ZoomIn,
    RotateCw,
    Edit,
    Fullscreen,
    ExitFullscreen,
}

fn overlay_nav_button(icon_kind: HeaderIcon, tooltip: &str) -> Button {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("nav-overlay-btn");

    let icon = DrawingArea::builder()
        .content_width(24)
        .content_height(24)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_header_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

fn fullscreen_icon_button(tooltip: &str) -> (Button, Rc<Cell<bool>>, DrawingArea) {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-icon-btn");

    let active = Rc::new(Cell::new(false));
    let active_draw = Rc::clone(&active);
    let icon = DrawingArea::builder()
        .content_width(20)
        .content_height(20)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        let kind = if active_draw.get() {
            HeaderIcon::ExitFullscreen
        } else {
            HeaderIcon::Fullscreen
        };
        draw_header_icon(cr, kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    (button, active, icon)
}

fn toolbar_icon_button(icon_kind: HeaderIcon, tooltip: &str) -> Button {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-icon-btn");

    let icon = DrawingArea::builder()
        .content_width(20)
        .content_height(20)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_header_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

fn draw_header_icon(cr: &Context, kind: HeaderIcon, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.94);
    cr.set_line_width(1.6);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match kind {
        HeaderIcon::Open => {
            // Minimal folder outline
            cr.move_to(w * 0.14, h * 0.24);
            cr.line_to(w * 0.42, h * 0.24);
            cr.line_to(w * 0.50, h * 0.36);
            cr.line_to(w * 0.86, h * 0.36);
            cr.line_to(w * 0.86, h * 0.78);
            cr.line_to(w * 0.14, h * 0.78);
            cr.close_path();
            let _ = cr.stroke();
        }
        HeaderIcon::Info => {
            let (cx, cy) = (w * 0.5, h * 0.5);
            cr.arc(cx, cy, w.min(h) * 0.41, 0., std::f64::consts::TAU);
            let _ = cr.stroke();
            cr.arc(cx, h * 0.32, 1.1, 0., std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_line_width(1.9);
            cr.move_to(cx, h * 0.48);
            cr.line_to(cx, h * 0.71);
            let _ = cr.stroke();
        }
        HeaderIcon::Previous => {
            cr.move_to(w * 0.62, h * 0.22);
            cr.line_to(w * 0.34, h * 0.50);
            cr.line_to(w * 0.62, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::Next => {
            cr.move_to(w * 0.38, h * 0.22);
            cr.line_to(w * 0.66, h * 0.50);
            cr.line_to(w * 0.38, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::ZoomOut => {
            cr.move_to(w * 0.22, h * 0.50);
            cr.line_to(w * 0.78, h * 0.50);
            let _ = cr.stroke();
        }
        HeaderIcon::ZoomIn => {
            cr.move_to(w * 0.22, h * 0.50);
            cr.line_to(w * 0.78, h * 0.50);
            cr.move_to(w * 0.50, h * 0.22);
            cr.line_to(w * 0.50, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::Edit => {
            // Minimal diagonal pencil icon
            cr.set_line_width(1.45);
            cr.move_to(w * 0.66, h * 0.18);
            cr.line_to(w * 0.82, h * 0.34);
            cr.line_to(w * 0.38, h * 0.78);
            cr.line_to(w * 0.18, h * 0.82);
            cr.line_to(w * 0.22, h * 0.62);
            cr.close_path();
            let _ = cr.stroke();
            cr.move_to(w * 0.56, h * 0.28);
            cr.line_to(w * 0.72, h * 0.44);
            let _ = cr.stroke();
        }
        HeaderIcon::Fullscreen => {
            // Four outward corner brackets
            let o = 0.16;
            let i = 0.40;
            let f = 0.84;
            let k = 0.60;
            cr.move_to(w * o, h * i);
            cr.line_to(w * o, h * o);
            cr.line_to(w * i, h * o);

            cr.move_to(w * k, h * o);
            cr.line_to(w * f, h * o);
            cr.line_to(w * f, h * i);

            cr.move_to(w * f, h * k);
            cr.line_to(w * f, h * f);
            cr.line_to(w * k, h * f);

            cr.move_to(w * i, h * f);
            cr.line_to(w * o, h * f);
            cr.line_to(w * o, h * k);
            let _ = cr.stroke();
        }
        HeaderIcon::ExitFullscreen => {
            // Four inward corner brackets
            let o = 0.16;
            let i = 0.38;
            let f = 0.84;
            let k = 0.62;
            cr.move_to(w * o, h * i);
            cr.line_to(w * i, h * i);
            cr.line_to(w * i, h * o);

            cr.move_to(w * k, h * o);
            cr.line_to(w * k, h * i);
            cr.line_to(w * f, h * i);

            cr.move_to(w * f, h * k);
            cr.line_to(w * k, h * k);
            cr.line_to(w * k, h * f);

            cr.move_to(w * i, h * f);
            cr.line_to(w * i, h * k);
            cr.line_to(w * o, h * k);
            let _ = cr.stroke();
        }
        HeaderIcon::RotateCw => {
            // Clockwise 310° arc ending at top-right with crisp right-angle arrowhead
            let cx = w * 0.50;
            let cy = h * 0.52;
            let r = w.min(h) * 0.34;
            let start_angle = 15.0_f64.to_radians();
            let end_angle = 325.0_f64.to_radians();
            cr.arc(cx, cy, r, start_angle, end_angle);
            let _ = cr.stroke();

            let tip_x = cx + r * end_angle.cos();
            let tip_y = cy + r * end_angle.sin();
            let wing = w.min(h) * 0.21;
            cr.move_to(tip_x, tip_y - wing);
            cr.line_to(tip_x, tip_y);
            cr.line_to(tip_x - wing, tip_y);
            let _ = cr.stroke();
        }
    }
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
        controller.open_editor_surface(path.clone(), surface);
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
        controller.window.destroy();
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
