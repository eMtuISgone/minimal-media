//! Fullscreen visibility, pointer motion and hide timer.
use super::*;

impl AppController {
    pub(super) fn is_fullscreen(&self) -> bool {
        gtk::prelude::GtkWindowExt::is_fullscreen(&self.window)
    }

    pub(super) fn toggle_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.unfullscreen();
        } else {
            self.window.fullscreen();
        }
    }

    pub(super) fn exit_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.unfullscreen();
        }
    }

    pub(super) fn on_fullscreen_changed(self: &Rc<Self>) {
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

    pub(super) fn on_pointer_motion(self: &Rc<Self>, x: f64, y: f64) {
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

    pub(super) fn set_fullscreen_chrome_visible(&self, visible: bool) {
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
        #[cfg(feature = "playback")]
        if self.player.is_scrubbing() {
            return false;
        }
        #[cfg(feature = "trim")]
        if self.trim_panel.is_dragging() {
            return false;
        }
        self.is_fullscreen()
            && self.chrome_visible.get()
            && !self.is_image_editor_open()
            && !self.is_any_popover_open()
            && self.info_panel.borrow().is_none()
    }

    pub(super) fn schedule_fullscreen_hide(self: &Rc<Self>) {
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

    pub(super) fn cancel_fullscreen_hide_timer(&self) {
        self.hide_deadline.set(None);
        if let Some(source_id) = self.fullscreen_hide_source.borrow_mut().take() {
            source_id.remove();
        }
    }
}

// Keep the last accepted position so slow motion accumulates without
// treating small oscillations around the same point as continuous movement.
pub(super) fn pointer_moved(anchor: &Cell<Option<(f64, f64)>>, x: f64, y: f64) -> bool {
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
