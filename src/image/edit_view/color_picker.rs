//! Compact dark-themed RGB / HSL / HEX color picker popover for the image
//! editor's Draw rail. Uses only GTK4 widgets and Cairo with zero background
//! work.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{DrawingArea, Entry, Label, MenuButton, Orientation, Popover, Scale, Separator};

use crate::image::edit_model::EditColor;

type ColorSelectedCallback = Box<dyn Fn(EditColor)>;

struct ColorPickerInner {
    trigger: MenuButton,
    popover: Popover,
    trigger_swatch: DrawingArea,
    preview_bar: DrawingArea,
    hex_entry: Entry,
    r_scale: Scale,
    g_scale: Scale,
    b_scale: Scale,
    r_val: Label,
    g_val: Label,
    b_val: Label,
    h_scale: Scale,
    s_scale: Scale,
    l_scale: Scale,
    h_val: Label,
    s_val: Label,
    l_val: Label,
    color: Cell<EditColor>,
    syncing: Cell<bool>,
    on_changed: RefCell<Option<ColorSelectedCallback>>,
}

#[derive(Clone)]
pub(super) struct ColorPicker {
    inner: Rc<ColorPickerInner>,
}

impl ColorPicker {
    pub(super) fn new(initial: EditColor) -> Self {
        let color = Cell::new(initial);

        let trigger_swatch = DrawingArea::builder()
            .content_width(44)
            .content_height(18)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();

        let container = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .build();
        container.add_css_class("edit-color-popover");

        // Top row: live color preview + HEX input.
        let top_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let preview_bar = DrawingArea::builder()
            .content_width(56)
            .content_height(26)
            .build();
        let hex_label = Label::new(Some("HEX"));
        hex_label.add_css_class("edit-color-channel");
        let hex_entry = Entry::new();
        hex_entry.set_width_chars(9);
        hex_entry.set_max_length(7);
        hex_entry.set_placeholder_text(Some("#RRGGBB"));

        top_row.append(&preview_bar);
        top_row.append(&hex_label);
        top_row.append(&hex_entry);

        let rgb_heading = section_label("RGB");
        let (r_row, r_scale, r_val) = build_channel_row("R", 0.0, 255.0);
        let (g_row, g_scale, g_val) = build_channel_row("G", 0.0, 255.0);
        let (b_row, b_scale, b_val) = build_channel_row("B", 0.0, 255.0);

        let hsl_heading = section_label("HSL");
        let (h_row, h_scale, h_val) = build_channel_row("H", 0.0, 360.0);
        let (s_row, s_scale, s_val) = build_channel_row("S", 0.0, 100.0);
        let (l_row, l_scale, l_val) = build_channel_row("L", 0.0, 100.0);

        container.append(&top_row);
        container.append(&Separator::new(Orientation::Horizontal));
        container.append(&rgb_heading);
        container.append(&r_row);
        container.append(&g_row);
        container.append(&b_row);
        container.append(&Separator::new(Orientation::Horizontal));
        container.append(&hsl_heading);
        container.append(&h_row);
        container.append(&s_row);
        container.append(&l_row);

        let popover = Popover::builder().child(&container).build();
        let trigger = MenuButton::builder()
            .tooltip_text("Custom color (RGB / HSL / HEX)")
            .popover(&popover)
            .halign(gtk::Align::Center)
            .build();
        trigger.add_css_class("edit-color-trigger");
        trigger.set_child(Some(&trigger_swatch));

        let inner = Rc::new(ColorPickerInner {
            trigger,
            popover,
            trigger_swatch,
            preview_bar,
            hex_entry,
            r_scale,
            g_scale,
            b_scale,
            r_val,
            g_val,
            b_val,
            h_scale,
            s_scale,
            l_scale,
            h_val,
            s_val,
            l_val,
            color,
            syncing: Cell::new(false),
            on_changed: RefCell::new(None),
        });

        inner.install_signals();
        inner.sync_ui_from_color(initial, true);
        Self { inner }
    }

    pub(super) fn widget(&self) -> &MenuButton {
        &self.inner.trigger
    }

    pub(super) fn is_open(&self) -> bool {
        self.inner.popover.is_visible()
    }

    pub(super) fn set_on_changed(&self, callback: impl Fn(EditColor) + 'static) {
        *self.inner.on_changed.borrow_mut() = Some(Box::new(callback));
    }

    pub(super) fn set_color(&self, color: EditColor) {
        self.inner.color.set(color);
        self.inner.sync_ui_from_color(color, true);
    }
}

impl ColorPickerInner {
    fn install_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.trigger_swatch
            .set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = weak.upgrade() {
                    draw_color_fill(cr, inner.color.get(), f64::from(width), f64::from(height));
                }
            });

        let weak = Rc::downgrade(self);
        self.preview_bar
            .set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = weak.upgrade() {
                    draw_color_fill(cr, inner.color.get(), f64::from(width), f64::from(height));
                }
            });

        for scale in [&self.r_scale, &self.g_scale, &self.b_scale] {
            let weak = Rc::downgrade(self);
            scale.connect_value_changed(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_rgb_sliders_changed();
                }
            });
        }

        for scale in [&self.h_scale, &self.s_scale, &self.l_scale] {
            let weak = Rc::downgrade(self);
            scale.connect_value_changed(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_hsl_sliders_changed();
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.hex_entry.connect_changed(move |entry| {
            if let Some(inner) = weak.upgrade() {
                inner.on_hex_edited(&entry.text(), false);
            }
        });

        let weak = Rc::downgrade(self);
        self.hex_entry.connect_activate(move |entry| {
            if let Some(inner) = weak.upgrade() {
                inner.on_hex_edited(&entry.text(), true);
            }
        });
    }

    fn on_rgb_sliders_changed(&self) {
        if self.syncing.get() {
            return;
        }
        let r = self.r_scale.value().round().clamp(0.0, 255.0) as u8;
        let g = self.g_scale.value().round().clamp(0.0, 255.0) as u8;
        let b = self.b_scale.value().round().clamp(0.0, 255.0) as u8;
        let color = EditColor::from_rgb8(r, g, b);
        self.apply_from_picker(color, true);
    }

    fn on_hsl_sliders_changed(&self) {
        if self.syncing.get() {
            return;
        }
        let h = self.h_scale.value();
        let s = self.s_scale.value();
        let l = self.l_scale.value();
        let color = EditColor::from_hsl(h, s, l);
        self.apply_from_picker(color, true);
    }

    fn on_hex_edited(&self, text: &str, normalize_entry: bool) {
        if self.syncing.get() {
            return;
        }
        let stripped = text.trim().strip_prefix('#').unwrap_or(text.trim());
        // On live typing, wait for 6 hex digits so typing `#FF` doesn't jump early;
        // on Enter (`normalize_entry`), also accept 3-digit shorthand like `#F0A`.
        if !normalize_entry && stripped.len() != 6 {
            return;
        }
        if let Some(color) = EditColor::from_hex(text) {
            self.apply_from_picker(color, normalize_entry);
        }
    }

    fn apply_from_picker(&self, color: EditColor, update_hex: bool) {
        self.color.set(color);
        self.sync_ui_from_color(color, update_hex);
        if let Some(callback) = self.on_changed.borrow().as_ref() {
            callback(color);
        }
    }

    fn sync_ui_from_color(&self, color: EditColor, update_hex: bool) {
        self.syncing.set(true);
        let (r, g, b) = color.to_rgb8();
        let (h, s, l) = color.to_hsl();

        self.r_scale.set_value(f64::from(r));
        self.g_scale.set_value(f64::from(g));
        self.b_scale.set_value(f64::from(b));
        self.r_val.set_text(&r.to_string());
        self.g_val.set_text(&g.to_string());
        self.b_val.set_text(&b.to_string());

        self.h_scale.set_value(h.round());
        self.s_scale.set_value(s.round());
        self.l_scale.set_value(l.round());
        self.h_val.set_text(&format!("{}°", h.round() as i32));
        self.s_val.set_text(&format!("{}%", s.round() as i32));
        self.l_val.set_text(&format!("{}%", l.round() as i32));

        if update_hex {
            self.hex_entry.set_text(&color.to_hex());
        }

        self.trigger_swatch.queue_draw();
        self.preview_bar.queue_draw();
        self.syncing.set(false);
    }
}

fn section_label(text: &str) -> Label {
    let label = Label::new(Some(text));
    label.add_css_class("edit-rail-heading");
    label.set_halign(gtk::Align::Start);
    label
}

fn build_channel_row(name: &str, min: f64, max: f64) -> (gtk::Box, Scale, Label) {
    let row = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();

    let name_label = Label::new(Some(name));
    name_label.add_css_class("edit-color-channel");
    name_label.set_width_chars(2);
    name_label.set_xalign(0.0);

    let scale = Scale::with_range(Orientation::Horizontal, min, max, 1.0);
    scale.set_draw_value(false);
    scale.set_width_request(132);
    scale.set_hexpand(true);

    let value_label = Label::new(Some("0"));
    value_label.add_css_class("edit-color-value");
    value_label.set_width_chars(4);
    value_label.set_xalign(1.0);

    row.append(&name_label);
    row.append(&scale);
    row.append(&value_label);

    (row, scale, value_label)
}

fn draw_color_fill(cr: &gtk::cairo::Context, color: EditColor, w: f64, h: f64) {
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
    cr.set_line_width(1.0);
    cr.rectangle(0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0));
    let _ = cr.stroke();
}
