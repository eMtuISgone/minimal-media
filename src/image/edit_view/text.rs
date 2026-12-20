//! One reusable sidebar and a live canvas draft per editing session.
use super::ImageEditorInner;
use super::{selection::Drag, DrawTool};
use crate::image::edit_model::{CanvasPoint, EditOp, TextStyle};
use gtk::cairo::{Context, Matrix};
use gtk::prelude::*;
use gtk::{gdk, glib, pango, Button, Orientation, TextView, ToggleButton};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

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
    // Keep the panel width stable when a long family name is selected.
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
        .min_content_width(200)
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

#[derive(Clone, Copy)]
struct Target {
    index: Option<usize>,
    frame: Matrix,
    position: Option<CanvasPoint>,
}

pub(super) struct TextEditor {
    panel: gtk::ScrolledWindow,
    input: TextView,
    fonts: ToggleButton,
    family: gtk::Label,
    px: gtk::SpinButton,
    bold: ToggleButton,
    italic: ToggleButton,
    target: Cell<Option<Target>>,
    drag: RefCell<Option<Drag>>,
}

impl ImageEditorInner {
    pub(super) fn text_open(&self) -> bool {
        self.text_editor
            .get()
            .is_some_and(|e| e.target.get().is_some())
    }

    pub(super) fn dismiss_text(&self) {
        if let Some(editor) = self.text_editor.get() {
            editor.target.take();
            editor.drag.take();
            editor.panel.set_visible(false);
            editor.input.buffer().set_text("");
        }
    }

    pub(super) fn edit_text_at(self: &Rc<Self>, x: f64, y: f64) {
        if let Some(hit) = self
            .widget_to_canvas_point(x, y)
            .and_then(|p| self.text_at(p))
        {
            self.start_text(Some(hit));
        }
    }

    pub(super) fn start_text(self: &Rc<Self>, hit: Option<(usize, Matrix, EditOp)>) {
        self.set_draw_tool_selection(Some(DrawTool::Text));
        self.refresh_controls();
        let editor = self.text_editor.get_or_init(|| TextEditor::new(self));
        let mut target = Target {
            index: None,
            frame: Matrix::identity(),
            position: None,
        };
        let (style, initial) = if let Some((
            index,
            frame,
            EditOp::Text {
                position,
                color,
                style,
                font_size,
                text,
            },
        )) = hit
        {
            target = Target {
                index: Some(index),
                frame,
                position: Some(position),
            };
            self.set_active_color(color);
            editor.px.set_value(font_size);
            (style, text)
        } else {
            (self.text_style.borrow().clone(), String::new())
        };
        editor.target.set(Some(target));
        editor.fonts.set_active(false);
        editor.family.set_label(&style.family);
        editor.bold.set_active(style.bold);
        editor.italic.set_active(style.italic);
        let buffer = editor.input.buffer();
        buffer.set_text(&initial);
        buffer.place_cursor(&buffer.end_iter());
        editor.panel.set_visible(true);
        editor.input.grab_focus();
        self.area.queue_draw();
    }

    pub(super) fn text_preview(&self) -> Option<(Option<usize>, Matrix, EditOp)> {
        let editor = self.text_editor.get()?;
        let target = editor.target.get()?;
        let buffer = editor.input.buffer();
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, false).to_string();
        if text.trim().is_empty() {
            return None;
        }
        let style = TextStyle {
            family: editor.family.label().to_string(),
            bold: editor.bold.is_active(),
            italic: editor.italic.is_active(),
        };
        let font_size = editor.px.value();
        let position = match target.position {
            Some(p) => p,
            None => {
                let (w, h) = self.document.borrow().as_ref()?.current_dimensions();
                let cr = Context::new(self.original_surface.borrow().as_ref()?).ok()?;
                let layout = crate::image::edit_render::text_layout(&cr, &text, font_size, &style);
                let (tw, th) = layout.pixel_size();
                CanvasPoint::new(
                    ((w as f64 - tw as f64) / 2.).max(0.),
                    ((h as f64 - th as f64) / 2.).max(0.)
                        + layout.baseline() as f64 / pango::SCALE as f64,
                )
            }
        };
        Some((
            target.index,
            target.frame,
            EditOp::Text {
                position,
                text,
                color: self.color.get(),
                style,
                font_size,
            },
        ))
    }

    pub(super) fn begin_text_drag(self: &Rc<Self>, point: CanvasPoint, zoom: f64) {
        let Some(editor) = self.text_editor.get() else {
            return;
        };
        editor.drag.take();
        if let Some((_, frame, op)) = self.text_preview() {
            if let Some(cr) = self
                .original_surface
                .borrow()
                .as_ref()
                .and_then(|s| Context::new(s).ok())
            {
                editor.drag.replace(Drag::text(op, frame, point, zoom, &cr));
            }
        } else if let Some(hit) = self.text_at(point) {
            self.start_text(Some(hit));
        } else if let Some(mut target) = editor.target.get().filter(|t| t.index.is_none()) {
            if self.document.borrow().as_ref().is_some_and(|doc| {
                let (w, h) = doc.current_dimensions();
                point.x >= 0. && point.y >= 0. && point.x < w as f64 && point.y < h as f64
            }) {
                target.position = Some(point);
                editor.target.set(Some(target));
            }
        }
        editor.input.grab_focus();
    }

    pub(super) fn move_text(&self, x: f64, y: f64) {
        let Some(editor) = self.text_editor.get() else {
            return;
        };
        let Some(mut target) = editor.target.get() else {
            return;
        };
        if let (Some(drag), Some(p)) = (
            editor.drag.borrow_mut().as_mut(),
            self.widget_to_canvas_point(x, y),
        ) {
            let (position, size) = drag.update_text(target.frame, p);
            target.position = Some(position);
            editor.target.set(Some(target));
            editor.px.set_value(size);
            self.area.queue_draw();
        }
    }

    pub(super) fn finish_text(&self, apply: bool) {
        if !self.text_open() {
            return;
        }
        let draft = if apply { self.text_preview() } else { None };
        self.dismiss_text();
        self.set_draw_tool_selection(None);
        if let Some((index, _, op)) = draft {
            if let EditOp::Text { style, .. } = &op {
                self.text_style.replace(style.clone());
            }
            if let Some(i) = index {
                let changed = self
                    .document
                    .borrow_mut()
                    .as_mut()
                    .is_some_and(|doc| doc.replace_text(i, op));
                if changed {
                    self.repaint_objects();
                }
            } else {
                self.push_op(op);
                if let Some(doc) = self.document.borrow().as_ref() {
                    self.select_new_object(doc.ops().len() - 1);
                }
            }
        }
        self.refresh_controls();
        self.area.queue_draw();
    }
}

impl TextEditor {
    fn new(inner: &Rc<ImageEditorInner>) -> Self {
        let body = gtk::Box::new(Orientation::Vertical, 12);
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
        let write = gtk::Box::new(Orientation::Vertical, 12);
        let (fonts, family, results) = family_picker(&input, &pages);
        let px = gtk::SpinButton::with_range(10., 160., 1.);
        px.set_tooltip_text(Some("Font size in pixels"));
        px.set_digits(1);
        px.set_hexpand(true);
        px.set_value(28.);
        let bold = ToggleButton::builder()
            .icon_name("format-text-bold-symbolic")
            .build();
        bold.set_tooltip_text(Some("Bold"));
        let italic = ToggleButton::builder()
            .icon_name("format-text-italic-symbolic")
            .build();
        italic.set_tooltip_text(Some("Italic"));

        let title = gtk::Label::builder().label("Text").xalign(0.).build();
        title.add_css_class("heading");
        body.append(&title);
        body.append(&fonts);
        row.append(&px);
        row.append(&bold);
        row.append(&italic);
        write.append(&row);
        let scale = gtk::Scale::new(Orientation::Horizontal, Some(&px.adjustment()));
        scale.set_round_digits(0);
        write.append(&scale);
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
            .min_content_width(200)
            .min_content_height(112)
            .has_frame(true)
            .child(&input)
            .build();
        input.set_wrap_mode(gtk::WrapMode::WordChar);
        write.prepend(&scroll);
        let footer = gtk::Box::new(Orientation::Horizontal, 6);

        let cancel = Button::with_label("Cancel");
        let apply = Button::with_label("Apply");
        apply.add_css_class("suggested-action");
        footer.set_homogeneous(true);
        for (button, accept) in [(&cancel, false), (&apply, true)] {
            footer.append(button);
            let weak = Rc::downgrade(inner);
            button.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.finish_text(accept)
                }
            });
        }
        write.append(&footer);
        let hint = gtk::Label::new(Some("Drag text to move it.\nDrag corners to resize."));
        hint.add_css_class("dim-label");
        write.append(&hint);
        let panel = gtk::ScrolledWindow::builder()
            .child(&body)
            .visible(false)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(false)
            .min_content_width(268)
            .build();
        body.add_css_class("edit-text-popup");
        panel.add_css_class("text-sidebar");
        body.set_valign(gtk::Align::Start);
        inner.workspace.prepend(&panel);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(inner);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(inner) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(e) = inner.text_editor.get().filter(|_| inner.text_open()) else {
                return glib::Propagation::Proceed;
            };
            if key == gdk::Key::Escape {
                if e.fonts.is_active() {
                    e.fonts.set_active(false)
                } else {
                    inner.finish_text(false)
                }
            } else if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                && !mods.contains(gdk::ModifierType::SHIFT_MASK)
                && e.input.has_focus()
            {
                inner.finish_text(true);
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        inner.root.add_controller(keys);
        let area = inner.area.clone();
        buffer.connect_changed(move |_| area.queue_draw());
        let area = inner.area.clone();
        family.connect_label_notify(move |_| area.queue_draw());
        for button in [&bold, &italic] {
            let area = inner.area.clone();
            button.connect_toggled(move |_| area.queue_draw());
        }
        let area = inner.area.clone();
        px.connect_value_changed(move |_| area.queue_draw());
        Self {
            panel,
            input,
            fonts,
            family,
            px,
            bold,
            italic,
            target: Cell::new(None),
            drag: RefCell::default(),
        }
    }
}
