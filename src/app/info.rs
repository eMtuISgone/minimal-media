//! A disposable snapshot of the current file and already loaded media.
use super::{AppController, MediaItem, MediaKind};
use gtk::{gdk, gio, glib, prelude::*};
use std::rc::Rc;
use std::time::Duration;

pub(super) struct Panel {
    popup: gtk::Popover,
    task: glib::JoinHandle<()>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.task.abort();
        self.popup.popdown();
        self.popup.unparent();
    }
}

pub(super) fn is_shortcut(ch: Option<char>, modifiers: gdk::ModifierType) -> bool {
    use gdk::ModifierType as M;
    matches!(ch, Some('i' | 'I' | 'ı' | 'İ'))
        && !modifiers.intersects(
            M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK | M::META_MASK | M::HYPER_MASK,
        )
}

impl AppController {
    // Keep the popup non-modal so I and navigation still reach the window.
    pub(super) fn install_info_dismissal(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            let window = &controller.window;
            if controller.info_panel.borrow().is_none()
                || gesture.current_event().and_then(|e| e.surface()) != window.surface()
            {
                return;
            }
            let button = &controller.toolbar.info;
            if !window
                .pick(x, y, gtk::PickFlags::DEFAULT)
                .is_some_and(|w| w == *button || w.is_ancestor(button))
            {
                controller.close_info();
            }
        });
        self.window.add_controller(click);
    }

    pub(super) fn close_info(&self) -> bool {
        self.info_panel.take().is_some()
    }

    pub(super) fn toggle_info(self: &Rc<Self>) {
        if self.close_info() {
            return;
        }
        let Some(item) = self
            .library
            .borrow()
            .as_ref()
            .and_then(|lib| lib.current().cloned())
        else {
            return;
        };
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::new(Some("Media information"));
        title.set_hexpand(true);
        title.set_xalign(0.0);
        title.add_css_class("heading");
        header.append(&title);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.set_tooltip_text(Some("Close information (Esc)"));
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                controller.close_info();
            }
        });
        header.append(&close);
        widget.append(&header);
        let grid = gtk::Grid::builder()
            .column_spacing(12)
            .row_spacing(7)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(350)
            .width_request(242)
            .child(&grid)
            .build();
        widget.append(&scroller);
        let name = item.path.file_name().unwrap_or_default().to_string_lossy();
        row(&grid, 0, "File", &name);
        let kind = match item.kind {
            MediaKind::Image => "Image",
            MediaKind::Video => "Video",
            MediaKind::Audio => "Audio",
        };
        row(&grid, 1, "Type", kind);
        let size = row(&grid, 2, "Size", "…");
        let extension = item
            .path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_uppercase();
        row(&grid, 3, "Extension", &extension);
        // A separate popup surface keeps panel updates off the video canvas.
        // Leave the window's navigation and I/Escape shortcuts active.
        let popup = gtk::Popover::builder()
            .has_arrow(true)
            .position(gtk::PositionType::Bottom)
            .autohide(false)
            .child(&widget)
            .build();
        popup.add_css_class("media-info");
        if self.is_image_editor_open() {
            // The editor replaces the header, so anchor keyboard requests
            // to the top of the editor instead.
            popup.set_parent(&self.content);
            popup.set_pointing_to(Some(&gdk::Rectangle::new(
                self.content.width() / 2,
                0,
                1,
                1,
            )));
        } else {
            if self.is_fullscreen() {
                self.set_fullscreen_chrome_visible(true);
                self.schedule_fullscreen_hide();
            }
            popup.set_parent(&self.toolbar.info);
        }
        popup.popup();
        let weak = Rc::downgrade(self);
        let task = glib::MainContext::default().spawn_local(async move {
            let file = gio::File::for_path(&item.path);
            match file
                .query_info_future(
                    "standard::size,standard::content-type",
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::DEFAULT,
                )
                .await
            {
                Ok(info) => {
                    size.set_text(&glib::format_size(info.size().max(0) as u64));
                    if let Some(mime) = info
                        .content_type()
                        .and_then(|t| gio::content_type_get_mime_type(&t))
                    {
                        row(&grid, 4, "MIME type", &mime);
                    }
                }
                Err(_) => size.set_text("Unavailable"),
            }
            // A shortcut may arrive before the image or playback is ready.
            // Bound the wait and cancel it immediately when the panel closes.
            for delay in [0, 200, 400, 800, 1200] {
                if delay != 0 {
                    glib::timeout_future(Duration::from_millis(delay)).await;
                }
                let Some(controller) = weak.upgrade() else {
                    return;
                };
                let details = controller.media_details(&item);
                if !details.is_empty() {
                    for (i, (label, value)) in details.iter().enumerate() {
                        row(&grid, 5 + i as i32, label, value);
                    }
                    return;
                }
            }
            row(&grid, 5, "Details", "Unavailable");
        });
        self.info_panel.replace(Some(Panel { popup, task }));
    }

    fn media_details(&self, item: &MediaItem) -> Vec<(&'static str, String)> {
        match item.kind {
            MediaKind::Image => self
                .viewer
                .dimensions(&item.path)
                .map(|(w, h)| {
                    let label = if item
                        .path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
                    {
                        "Rendered size"
                    } else {
                        "Dimensions"
                    };
                    vec![(label, format!("{w} × {h} px"))]
                })
                .unwrap_or_default(),
            #[cfg(feature = "playback")]
            MediaKind::Audio | MediaKind::Video => self.player.stream_details(),
            #[cfg(not(feature = "playback"))]
            _ => Vec::new(),
        }
    }
}

fn row(grid: &gtk::Grid, index: i32, label: &str, value: &str) -> gtk::Label {
    let key = gtk::Label::new(Some(label));
    key.add_css_class("info-key");
    key.set_halign(gtk::Align::Start);
    key.set_valign(gtk::Align::Start);
    let text = gtk::Label::builder()
        .label(value)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(24)
        .hexpand(true)
        .xalign(0.0)
        .build();
    grid.attach(&key, 0, index, 1, 1);
    grid.attach(&text, 1, index, 1, 1);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_accepts_turkish_and_english_i_without_command_modifiers() {
        use gdk::ModifierType as M;
        for ch in ['i', 'I', 'ı', 'İ'] {
            assert!(is_shortcut(Some(ch), M::empty()));
            assert!(is_shortcut(Some(ch), M::SHIFT_MASK));
            for modifier in [M::CONTROL_MASK, M::ALT_MASK, M::SUPER_MASK] {
                assert!(!is_shortcut(Some(ch), modifier));
            }
        }
        assert!(!is_shortcut(None, M::empty()));
        assert!(!is_shortcut(Some('j'), M::empty()));
    }
}
