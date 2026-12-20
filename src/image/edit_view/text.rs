//! A transient editor anchored at the clicked image point.
use super::ImageEditorInner;
use crate::image::edit_model::{CanvasPoint, EditColor, EditOp, TextStyle};
use gtk::prelude::*;
use gtk::{gdk, glib, pango, Button, Orientation, Popover, TextView, ToggleButton};
use std::{cell::Cell, rc::Rc};

fn family_picker(view: &TextView, pages: &gtk::Stack) -> (ToggleButton, gtk::Label, gtk::Box) {
    let mut names: Vec<_> = view
        .pango_context()
        .list_families()
        .into_iter()
        .map(|f| f.name().to_string())
        .collect();
    names.extend(["Sans".into(), "Serif".into(), "Monospace".into()]);
    names.sort_unstable();
    names.dedup();
    let labels: Vec<_> = names.iter().map(String::as_str).collect();
    // Keep the popover geometry stable when a long family name is selected.
    // Replacing the button child loses the width constraint on the old label.
    let family = gtk::Label::builder()
        .label("Sans")
        .ellipsize(pango::EllipsizeMode::End)
        .width_chars(10)
        .max_width_chars(10)
        .build();
    let fonts = ToggleButton::builder().child(&family).build();
    let field = view.downgrade();
    let column = gtk::Box::new(Orientation::Vertical, 5);
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search fonts")
        .build();
    search.set_search_delay(0);
    let filter = gtk::StringFilter::new(Some(gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        gtk::Expression::NONE,
        "string",
    )));
    filter.set_match_mode(gtk::StringFilterMatchMode::Substring);
    filter.set_ignore_case(true);
    let results =
        gtk::FilterListModel::new(Some(gtk::StringList::new(&labels)), Some(filter.clone()));
    let selection = gtk::SingleSelection::new(Some(results.clone()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk::ListItem>() {
            let label = gtk::Label::builder()
                .xalign(0.)
                .margin_top(4)
                .margin_bottom(4)
                .build();
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(name), Some(label)) = (
            item.item().and_downcast::<gtk::StringObject>(),
            item.child().and_downcast::<gtk::Label>(),
        ) {
            label.set_text(&name.string());
        }
    });
    let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
    list.set_single_click_activate(true);
    let scroll = gtk::ScrolledWindow::builder()
        .min_content_width(240)
        .min_content_height(132)
        .child(&list)
        .build();
    let weak = list.downgrade();
    search.connect_changed(move |entry| {
        filter.set_search(Some(entry.text().trim()));
        selection.set_selected(0);
        if let Some(list) = weak.upgrade().filter(|_| selection.n_items() > 0) {
            list.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
    });
    let weak = fonts.downgrade();
    let selected = family.clone();
    let choose = Rc::new(move |i| {
        if let (Some(button), Some(name)) = (
            weak.upgrade(),
            results.item(i).and_downcast::<gtk::StringObject>(),
        ) {
            selected.set_label(&name.string());
            button.set_active(false);
        }
    });
    let first = choose.clone();
    search.connect_activate(move |_| first(0));
    list.connect_activate(move |_, i| choose(i));
    column.append(&search);
    column.append(&scroll);
    let panel = pages.downgrade();
    fonts.connect_toggled(move |button| {
        if let Some(panel) = panel.upgrade() {
            panel.set_visible_child_name(if button.is_active() { "fonts" } else { "write" });
        }
        if button.is_active() {
            search.set_text("");
            search.grab_focus();
        } else if let Some(input) = field.upgrade() {
            input.grab_focus();
        }
    });
    fonts.set_tooltip_text(Some("Font family"));
    fonts.set_hexpand(true);
    (fonts, family, column)
}

struct Target {
    index: Option<usize>,
    position: CanvasPoint,
    color: EditColor,
}

pub(super) struct TextEditor {
    pub(super) popup: Popover,
    input: TextView,
    fonts: ToggleButton,
    family: gtk::Label,
    px: gtk::SpinButton,
    bold: ToggleButton,
    italic: ToggleButton,
    target: Rc<Cell<Option<Target>>>,
}

impl ImageEditorInner {
    pub(super) fn text_open(&self) -> bool {
        self.text_editor.get().is_some_and(|e| e.popup.is_visible())
    }

    pub(super) fn dismiss_text(&self) {
        if let Some(editor) = self.text_editor.get() {
            editor.target.take();
            editor.popup.popdown();
        }
    }

    pub(super) fn open_text(self: &Rc<Self>, x: f64, y: f64, allow_new: bool) {
        if self.text_open() {
            return;
        }
        let Some(point) = self.widget_to_canvas_point(x, y) else {
            return;
        };
        let Some((w, h)) = self
            .document
            .borrow()
            .as_ref()
            .map(|doc| doc.current_dimensions())
        else {
            return;
        };
        if point.x < 0. || point.y < 0. || point.x >= f64::from(w) || point.y >= f64::from(h) {
            return;
        }
        let (index, position, color, style, size, initial) = match self.text_at(point) {
            Some((
                i,
                EditOp::Text {
                    position,
                    color,
                    style,
                    font_size,
                    text,
                },
            )) => (Some(i), position, color, style, font_size, text),
            _ if allow_new => (
                None,
                point,
                self.color.get(),
                self.text_style.borrow().clone(),
                self.font_size.value(),
                String::new(),
            ),
            _ => return,
        };
        self.clear_selection();
        let editor = self.text_editor.get_or_init(|| TextEditor::new(self));
        editor.target.set(Some(Target {
            index,
            position,
            color,
        }));
        editor.popup.set_parent(&self.area);
        editor
            .popup
            .set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        editor.fonts.set_active(false);
        editor.family.set_label(&style.family);
        editor.px.set_value(size);
        editor.bold.set_active(style.bold);
        editor.italic.set_active(style.italic);
        let buffer = editor.input.buffer();
        buffer.set_text(&initial);
        buffer.place_cursor(&buffer.end_iter());
        editor.popup.popup();
        editor.input.grab_focus();
    }
}

impl TextEditor {
    fn new(inner: &Rc<ImageEditorInner>) -> Self {
        let popup = Popover::new();
        crate::app::keep_popover_open(&popup);
        popup.add_css_class("edit-text-popup");
        popup.set_position(gtk::PositionType::Bottom);
        let body = gtk::Box::new(Orientation::Vertical, 8);
        let row = gtk::Box::new(Orientation::Horizontal, 5);
        let input = TextView::builder()
            .accepts_tab(false)
            .top_margin(6)
            .left_margin(8)
            .bottom_margin(6)
            .right_margin(8)
            .build();
        let buffer = input.buffer();
        let pages = gtk::Stack::new();
        let write = gtk::Box::new(Orientation::Vertical, 8);
        let (fonts, family, results) = family_picker(&input, &pages);
        let px = gtk::SpinButton::with_range(10., 160., 1.);
        px.set_tooltip_text(Some("Font size in pixels"));
        px.set_digits(1);
        let bold = ToggleButton::builder()
            .icon_name("format-text-bold-symbolic")
            .build();
        bold.set_tooltip_text(Some("Bold"));
        let italic = ToggleButton::builder()
            .icon_name("format-text-italic-symbolic")
            .build();
        italic.set_tooltip_text(Some("Italic"));
        row.append(&fonts);
        row.append(&px);
        row.append(&bold);
        row.append(&italic);
        body.append(&row);
        pages.add_named(&write, Some("write"));
        pages.add_named(&results, Some("fonts"));
        body.append(&pages);

        // Keep the typing preview readable independently of image zoom.
        let tag = gtk::TextTag::new(None);
        tag.set_size_points(14.);
        tag.set_family(Some(&family.label()));
        buffer.tag_table().add(&tag);
        let preview = tag.clone();
        family.connect_label_notify(move |label| preview.set_family(Some(&label.label())));
        let preview = tag.clone();
        bold.connect_toggled(move |b| preview.set_weight(if b.is_active() { 700 } else { 400 }));
        let preview = tag.clone();
        italic.connect_toggled(move |b| {
            preview.set_style(if b.is_active() {
                pango::Style::Italic
            } else {
                pango::Style::Normal
            })
        });
        buffer.connect_changed(move |b| {
            let (start, end) = b.bounds();
            b.apply_tag(&tag, &start, &end);
        });
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_width(320)
            .min_content_height(90)
            .has_frame(true)
            .child(&input)
            .build();
        scroll.set_vexpand(true);
        write.append(&scroll);
        let footer = gtk::Box::new(Orientation::Horizontal, 6);
        let hint = gtk::Label::new(Some("Shift+Enter for a new line"));
        hint.add_css_class("dim-label");
        hint.set_hexpand(true);
        hint.set_halign(gtk::Align::Start);
        let cancel = Button::with_label("Cancel");
        let apply = Button::with_label("Apply");
        apply.add_css_class("suggested-action");
        footer.append(&hint);
        footer.append(&cancel);
        footer.append(&apply);
        write.append(&footer);
        popup.set_child(Some(&body));

        let target = Rc::new(Cell::new(None));
        let dismiss = target.clone();
        let weak = popup.downgrade();
        cancel.connect_clicked(move |_| {
            dismiss.take();
            if let Some(p) = weak.upgrade() {
                p.popdown();
            }
        });
        let weak = popup.downgrade();
        apply.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.popdown();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = popup.downgrade();
        let dismiss = target.clone();
        let field = input.downgrade();
        let picker = fonts.downgrade();
        keys.connect_key_pressed(move |_, key, _, mods| {
            if let Some(button) = picker.upgrade().filter(|b| b.is_active()) {
                if key == gdk::Key::Escape {
                    button.set_active(false);
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            if key == gdk::Key::Escape {
                dismiss.take();
            } else if !matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                || mods.contains(gdk::ModifierType::SHIFT_MASK)
                || !field.upgrade().is_some_and(|v| v.has_focus())
            {
                return glib::Propagation::Proceed;
            }
            if let Some(p) = weak.upgrade() {
                p.popdown();
            }
            glib::Propagation::Stop
        });
        popup.add_controller(keys);
        let weak = Rc::downgrade(inner);
        popup.connect_closed(move |p| {
            if let Some(inner) = weak.upgrade() {
                if let Some(editor) = inner.text_editor.get() {
                    if let Some(target) = editor.target.take() {
                        editor.commit(&inner, target);
                    }
                }
            }
            buffer.set_text("");
            p.unparent();
        });
        Self {
            popup,
            input,
            fonts,
            family,
            px,
            bold,
            italic,
            target,
        }
    }

    fn commit(&self, inner: &ImageEditorInner, target: Target) {
        let buffer = self.input.buffer();
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, false).to_string();
        if text.trim().is_empty() {
            return;
        }
        let style = TextStyle {
            family: self.family.label().to_string(),
            bold: self.bold.is_active(),
            italic: self.italic.is_active(),
        };
        let op = EditOp::Text {
            position: target.position,
            text,
            color: target.color,
            style: style.clone(),
            font_size: self.px.value(),
        };
        if let Some(i) = target.index {
            let changed = inner
                .document
                .borrow_mut()
                .as_mut()
                .is_some_and(|doc| doc.replace_text(i, op));
            if changed {
                inner.repaint_objects();
            }
        } else {
            inner.text_style.replace(style);
            inner.font_size.set_value(self.px.value());
            inner.push_op(op);
        }
    }
}
