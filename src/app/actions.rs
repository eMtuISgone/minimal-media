//! GTK action, pointer and keyboard bindings.
use super::*;

impl AppController {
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

    pub(super) fn install_actions(self: &Rc<Self>) {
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
            self.player.on_interaction(move || {
                if let Some(controller) = weak.upgrade() {
                    controller.schedule_fullscreen_hide();
                }
            });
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

            #[cfg(feature = "playback")]
            if (controller.player.opening() || controller.pending_playback.borrow().is_some())
                && matches!(key, gdk::Key::Left | gdk::Key::Right)
            {
                return gtk::glib::Propagation::Stop;
            }
            match key {
                gdk::Key::Left | gdk::Key::Page_Up => controller.navigate_previous(),
                gdk::Key::Right | gdk::Key::Page_Down => controller.navigate_next(),
                gdk::Key::space => {}
                _ => match key.to_unicode() {
                    Some('+') | Some('=') => controller.viewer.zoom_in(),
                    Some('-') => controller.viewer.zoom_out(),
                    Some('0') => controller.viewer.fit(),
                    Some('r' | 'R') if controller.toolbar.rotate.get_visible() => {
                        controller.viewer.rotate_clockwise()
                    }
                    _ => return gtk::glib::Propagation::Proceed,
                },
            }
            gtk::glib::Propagation::Stop
        });
        self.window.add_controller(key_controller);
    }
}
