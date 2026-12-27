//! A disposable snapshot of the current file and already loaded media.
use super::{AppController, MediaItem, MediaKind};
use gtk::{gdk, gio, glib, prelude::*};
use std::rc::Rc;
use std::time::Duration;

pub(super) struct Panel {
    root: gtk::Box,
    text: gtk::Label,
    task: glib::JoinHandle<()>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(parent) = self.root.parent().and_downcast::<gtk::Overlay>() {
            parent.remove_overlay(&self.root);
        }
    }
}

impl Panel {
    pub(super) fn handle_shortcut(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        use gdk::ModifierType as M;
        if !modifiers.contains(M::CONTROL_MASK)
            || modifiers.intersects(M::ALT_MASK | M::SUPER_MASK | M::META_MASK | M::HYPER_MASK)
        {
            return false;
        }
        match key.to_unicode().map(|ch| ch.to_ascii_lowercase()) {
            Some('a') => self.text.select_region(0, -1),
            Some('c') if self.text.selection_bounds().is_some() => self.text.emit_copy_clipboard(),
            Some('c') => self.text.clipboard().set_text(&self.text.text()),
            _ => return false,
        }
        true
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
    // Keep the panel in the main surface so an external focus grab cannot dismiss it.
    pub(super) fn install_info_dismissal(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.content
            .connect_get_child_position(move |overlay, child| {
                let controller = weak.upgrade()?;
                let is_info_panel = controller
                    .info_panel
                    .borrow()
                    .as_ref()
                    .is_some_and(|panel| child == panel.root.upcast_ref::<gtk::Widget>());
                if !is_info_panel {
                    return None;
                }
                let width = 320.min(overlay.width());
                let height = child
                    .measure(gtk::Orientation::Vertical, width)
                    .1
                    .min(overlay.height());
                let x = anchor_x(&controller.toolbar.info, overlay);
                let left = (x - width / 2).clamp(0, overlay.width() - width);
                Some(gdk::Rectangle::new(left, 0, width, height))
            });
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            let window = &controller.window;
            if gesture.current_event().and_then(|e| e.surface()) != window.surface() {
                return;
            }
            let inside = controller.info_panel.borrow().as_ref().is_none_or(|panel| {
                let button = &controller.toolbar.info;
                window.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|w| {
                    w == *button
                        || w.is_ancestor(button)
                        || w == panel.root
                        || w.is_ancestor(&panel.root)
                })
            });
            if !inside {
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
        widget.add_css_class("media-info");
        let text = gtk::Label::builder()
            .selectable(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.)
            .yalign(0.)
            .build();
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::new(Some("Media information"));
        title.set_hexpand(true);
        title.set_xalign(0.0);
        title.add_css_class("heading");
        header.append(&title);
        let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy.add_css_class("flat");
        copy.set_tooltip_text(Some("Copy all media information"));
        let label = text.clone();
        copy.connect_clicked(move |_| label.clipboard().set_text(&label.text()));
        header.append(&copy);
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
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(440)
            .child(&text)
            .build();
        widget.append(&scroller);
        let name = item.path.file_name().unwrap_or_default().to_string_lossy();

        let kind = match item.kind {
            MediaKind::Image => "Image",
            MediaKind::Video => "Video",
            MediaKind::Audio => "Audio",
        };

        let extension = item
            .path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_uppercase();
        let mut rows = vec![
            ("File", name.into_owned()),
            ("Type", kind.to_owned()),
            ("Size", "…".to_owned()),
            ("Extension", extension),
        ];
        text.set_markup(&markup(&rows));
        if self.is_fullscreen() && !self.is_image_editor_open() {
            self.set_fullscreen_chrome_visible(true);
            self.cancel_fullscreen_hide_timer();
        }
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let arrow = gtk::DrawingArea::builder().content_height(10).build();
        let weak = Rc::downgrade(self);
        arrow.set_draw_func(move |area, cr, width, _| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            let x =
                f64::from(anchor_x(&controller.toolbar.info, area).clamp(20, (width - 20).max(20)));
            cr.move_to(x - 10., 10.);
            cr.line_to(x, 0.75);
            cr.line_to(x + 10., 10.);
            cr.set_source_rgb(32. / 255., 31. / 255., 41. / 255.);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(57. / 255., 54. / 255., 66. / 255.);
            cr.set_line_width(1.);
            let _ = cr.stroke();
        });
        root.append(&arrow);
        root.append(&widget);
        self.content.add_overlay(&root);
        // All dismissal paths detach the panel, including navigation and Esc.
        let weak = Rc::downgrade(self);
        root.connect_parent_notify(move |panel| {
            if panel.parent().is_none() {
                if let Some(controller) = weak.upgrade() {
                    controller.schedule_fullscreen_hide();
                }
            }
        });
        let label = text.clone();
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
                    rows[2].1 = glib::format_size(info.size().max(0) as u64).to_string();
                    if let Some(mime) = info
                        .content_type()
                        .and_then(|t| gio::content_type_get_mime_type(&t))
                    {
                        rows.push(("MIME type", mime.to_string()));
                    }
                }
                Err(_) => rows[2].1 = "Unavailable".into(),
            }
            // A shortcut may arrive before the image or playback is ready.
            // Bound the wait and cancel it immediately when the panel closes.
            let base = rows.len();
            for delay in [0, 200, 400, 800, 1200] {
                if delay != 0 {
                    glib::timeout_future(Duration::from_millis(delay)).await;
                }
                let Some(controller) = weak.upgrade() else {
                    return;
                };
                let details = controller.media_details(&item);
                if !details.is_empty() {
                    if rows[base..] != details {
                        rows.truncate(base);
                        rows.extend(details);
                        update_rows(&label, &rows);
                    }
                    if item.kind == MediaKind::Image {
                        return;
                    }
                } else if delay == 0 {
                    update_rows(&label, &rows);
                }
            }
            if rows.len() > base {
                return;
            }
            rows.push(("Details", "Unavailable".into()));
            update_rows(&label, &rows);
        });
        self.info_panel.replace(Some(Panel { root, text, task }));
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

fn anchor_x(button: &gtk::Button, target: &impl IsA<gtk::Widget>) -> i32 {
    if button.is_mapped() {
        let center = gtk::graphene::Point::new(button.width() as f32 / 2., 0.);
        if let Some(point) = button.compute_point(target, &center) {
            return point.x().round() as i32;
        }
    }
    target.width() / 2
}

// Preserve Select All if the file query or stream details arrive mid-selection.
fn update_rows(label: &gtk::Label, rows: &[(&str, String)]) {
    let selection = label.selection_bounds();
    let all = selection.is_some_and(|(a, b)| a == 0 && b == label.text().chars().count() as i32);
    label.set_markup(&markup(rows));
    if let Some((a, b)) = selection {
        label.select_region(a, if all { -1 } else { b });
    }
}

// One label gives drag selection and the clipboard the same plain-text rows.
fn markup(rows: &[(&str, String)]) -> String {
    let lines = rows
        .iter()
        .map(|(key, value)| {
            format!(
                r##"<span foreground="#c4afff">{}:</span> {}"##,
                glib::markup_escape_text(key),
                glib::markup_escape_text(value)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(r#"<span line_height="1.45">{lines}</span>"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_rows_include_keys_and_literal_unicode_values() {
        let rows = [
            ("File", "İzmir <1> & 2.mp4".into()),
            ("Resolution", "1920 × 1080".into()),
        ];
        let (_, plain, _) = gtk::pango::parse_markup(&markup(&rows), '\0').expect("valid markup");
        assert_eq!(
            plain.as_str(),
            "File: İzmir <1> & 2.mp4\nResolution: 1920 × 1080"
        );
    }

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
