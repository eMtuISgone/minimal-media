//! Minimal 2D HSV color picker popover (Saturation×Value field, Hue slider,
//! and HEX input) drawn directly with Cairo gradients and zero background work.

use std::cell::{Cell, RefCell};
use std::f64::consts::{FRAC_PI_2, PI};
use std::rc::Rc;

use gtk::cairo::{Context, LinearGradient};
use gtk::prelude::*;
use gtk::{DrawingArea, Entry, GestureDrag, MenuButton, Orientation, Popover};

use crate::image::edit_model::EditColor;

const SV_WIDTH: i32 = 228;
const SV_HEIGHT: i32 = 132;
const HUE_HEIGHT: i32 = 20;
const HUE_PAD_X: f64 = 4.0;

type ColorSelectedCallback = Box<dyn Fn(EditColor)>;

struct ColorPickerInner {
    trigger: MenuButton,
    popover: Popover,
    trigger_swatch: DrawingArea,
    sv_area: DrawingArea,
    hue_area: DrawingArea,
    hex_entry: Entry,
    hue: Cell<f64>,
    sat: Cell<f64>,
    val: Cell<f64>,
    color: Cell<EditColor>,
    sv_drag_start: Cell<(f64, f64)>,
    hue_drag_start_x: Cell<f64>,
    syncing: Cell<bool>,
    on_changed: RefCell<Option<ColorSelectedCallback>>,
}

#[derive(Clone)]
pub(super) struct ColorPicker {
    inner: Rc<ColorPickerInner>,
}

impl ColorPicker {
    pub(super) fn new(initial: EditColor, swatches: &gtk::Box) -> Self {
        let (h, s, v) = initial.to_hsv();

        let trigger_swatch = DrawingArea::builder()
            .content_width(20)
            .content_height(20)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();

        let container = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .build();
        container.add_css_class("edit-color-popover");

        let sv_area = DrawingArea::builder()
            .content_width(SV_WIDTH)
            .content_height(SV_HEIGHT)
            .build();

        let hue_area = DrawingArea::builder()
            .content_width(SV_WIDTH)
            .content_height(HUE_HEIGHT)
            .build();

        let hex_entry = Entry::new();
        hex_entry.add_css_class("edit-color-hex-entry");
        hex_entry.set_halign(gtk::Align::Start);
        hex_entry.set_width_chars(9);
        hex_entry.set_max_length(7);
        hex_entry.set_placeholder_text(Some("#RRGGBB"));

        container.append(swatches);
        container.append(&sv_area);
        container.append(&hue_area);
        container.append(&hex_entry);

        let popover = Popover::builder().child(&container).build();
        crate::app::keep_popover_open(&popover);
        popover.add_css_class("edit-color-popup");
        let trigger = MenuButton::builder()
            .tooltip_text("Color · Swatches, spectrum and HEX")
            .popover(&popover)
            .direction(gtk::ArrowType::Down)
            .build();
        trigger.add_css_class("edit-color-trigger");
        trigger.set_child(Some(&trigger_swatch));

        let inner = Rc::new(ColorPickerInner {
            trigger,
            popover,
            trigger_swatch,
            sv_area,
            hue_area,
            hex_entry,
            hue: Cell::new(h),
            sat: Cell::new(s),
            val: Cell::new(v),
            color: Cell::new(initial),
            sv_drag_start: Cell::new((0.0, 0.0)),
            hue_drag_start_x: Cell::new(0.0),
            syncing: Cell::new(false),
            on_changed: RefCell::new(None),
        });

        inner.install_signals();
        inner.sync_hex_and_redraw(true);
        Self { inner }
    }

    pub(super) fn widget(&self) -> &MenuButton {
        &self.inner.trigger
    }

    pub(super) fn is_open(&self) -> bool {
        self.inner.popover.is_visible()
    }

    pub(super) fn close(&self) {
        self.inner.popover.popdown();
    }

    pub(super) fn on_closed(&self, callback: impl Fn() + 'static) {
        self.inner.popover.connect_closed(move |_| callback());
    }

    pub(super) fn set_on_changed(&self, callback: impl Fn(EditColor) + 'static) {
        *self.inner.on_changed.borrow_mut() = Some(Box::new(callback));
    }

    pub(super) fn set_color(&self, color: EditColor) {
        let (h, s, v) = color.to_hsv();
        if s > 1e-4 {
            self.inner.hue.set(h);
        }
        self.inner.sat.set(s);
        self.inner.val.set(v);
        self.inner.color.set(color);
        self.inner.sync_hex_and_redraw(true);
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
        self.sv_area.set_draw_func(move |_area, cr, width, height| {
            if let Some(inner) = weak.upgrade() {
                draw_sv_field(
                    cr,
                    f64::from(width),
                    f64::from(height),
                    inner.hue.get(),
                    inner.sat.get(),
                    inner.val.get(),
                );
            }
        });

        let sv_drag = GestureDrag::new();
        sv_drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        let weak_begin = Rc::downgrade(self);
        sv_drag.connect_drag_begin(move |_gesture, x, y| {
            if let Some(inner) = weak_begin.upgrade() {
                inner.sv_drag_start.set((x, y));
                inner.update_sv_from_coords(x, y);
            }
        });
        let weak_update = Rc::downgrade(self);
        sv_drag.connect_drag_update(move |_gesture, dx, dy| {
            if let Some(inner) = weak_update.upgrade() {
                let (sx, sy) = inner.sv_drag_start.get();
                inner.update_sv_from_coords(sx + dx, sy + dy);
            }
        });
        self.sv_area.add_controller(sv_drag);

        let weak = Rc::downgrade(self);
        self.hue_area
            .set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = weak.upgrade() {
                    draw_hue_bar(cr, f64::from(width), f64::from(height), inner.hue.get());
                }
            });

        let hue_drag = GestureDrag::new();
        hue_drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        let weak_begin = Rc::downgrade(self);
        hue_drag.connect_drag_begin(move |_gesture, x, _y| {
            if let Some(inner) = weak_begin.upgrade() {
                inner.hue_drag_start_x.set(x);
                inner.update_hue_from_x(x);
            }
        });
        let weak_update = Rc::downgrade(self);
        hue_drag.connect_drag_update(move |_gesture, dx, _dy| {
            if let Some(inner) = weak_update.upgrade() {
                inner.update_hue_from_x(inner.hue_drag_start_x.get() + dx);
            }
        });
        self.hue_area.add_controller(hue_drag);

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

    fn update_sv_from_coords(&self, x: f64, y: f64) {
        let w = f64::from(self.sv_area.width().max(1));
        let h = f64::from(self.sv_area.height().max(1));
        let sat = (x / w).clamp(0.0, 1.0);
        let val = (1.0 - y / h).clamp(0.0, 1.0);
        self.sat.set(sat);
        self.val.set(val);
        let color = EditColor::from_hsv(self.hue.get(), sat, val);
        self.apply_from_picker(color, true);
    }

    fn update_hue_from_x(&self, x: f64) {
        let w = f64::from(self.hue_area.width().max(1));
        let usable = (w - 2.0 * HUE_PAD_X).max(1.0);
        let frac = ((x - HUE_PAD_X) / usable).clamp(0.0, 1.0);
        let hue = frac * 360.0;
        self.hue.set(hue);
        let color = EditColor::from_hsv(hue, self.sat.get(), self.val.get());
        self.apply_from_picker(color, true);
    }

    fn on_hex_edited(&self, text: &str, normalize_entry: bool) {
        if self.syncing.get() {
            return;
        }
        let stripped = text.trim().strip_prefix('#').unwrap_or(text.trim());
        if !normalize_entry && stripped.len() != 6 {
            return;
        }
        if let Some(color) = EditColor::from_hex(text) {
            let (h, s, v) = color.to_hsv();
            if s > 1e-4 {
                self.hue.set(h);
            }
            self.sat.set(s);
            self.val.set(v);
            self.apply_from_picker(color, normalize_entry);
        }
    }

    fn apply_from_picker(&self, color: EditColor, update_hex: bool) {
        self.color.set(color);
        self.sync_hex_and_redraw(update_hex);
        if let Some(callback) = self.on_changed.borrow().as_ref() {
            callback(color);
        }
    }

    fn sync_hex_and_redraw(&self, update_hex: bool) {
        self.syncing.set(true);
        if update_hex {
            self.hex_entry.set_text(&self.color.get().to_hex());
        }
        self.trigger_swatch.queue_draw();
        self.sv_area.queue_draw();
        self.hue_area.queue_draw();
        self.syncing.set(false);
    }
}

fn hue_to_bar_fraction(hue: f64) -> f64 {
    if hue.is_finite() {
        (hue / 360.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn rounded_rect_path(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

fn draw_sv_field(cr: &Context, w: f64, h: f64, hue: f64, sat: f64, val: f64) {
    let pure_hue = EditColor::from_hsv(hue, 1.0, 1.0);

    cr.save().ok();
    rounded_rect_path(cr, 0.0, 0.0, w, h, 4.0);
    cr.clip();

    // Horizontal saturation gradient: white (left) -> pure hue (right)
    let horiz = LinearGradient::new(0.0, 0.0, w, 0.0);
    horiz.add_color_stop_rgb(0.0, 1.0, 1.0, 1.0);
    horiz.add_color_stop_rgb(1.0, pure_hue.r, pure_hue.g, pure_hue.b);
    let _ = cr.set_source(&horiz);
    let _ = cr.paint();

    // Vertical value gradient: transparent (top) -> black (bottom)
    let vert = LinearGradient::new(0.0, 0.0, 0.0, h);
    vert.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
    vert.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 1.0);
    let _ = cr.set_source(&vert);
    let _ = cr.paint();

    // Circular cursor at (sat, 1 - val)
    let cx = sat.clamp(0.0, 1.0) * w;
    let cy = (1.0 - val.clamp(0.0, 1.0)) * h;
    let radius = 7.0;

    cr.set_source_rgba(0.0, 0.0, 0.0, 0.45);
    cr.set_line_width(2.6);
    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
    cr.set_line_width(1.5);
    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();

    cr.restore().ok();
}

fn draw_hue_bar(cr: &Context, w: f64, h: f64, hue: f64) {
    let track_x = HUE_PAD_X;
    let track_w = (w - 2.0 * HUE_PAD_X).max(1.0);
    let track_y = 3.0;
    let track_h = (h - 6.0).max(4.0);

    cr.save().ok();
    rounded_rect_path(cr, track_x, track_y, track_w, track_h, 3.0);
    cr.clip();

    let grad = LinearGradient::new(track_x, 0.0, track_x + track_w, 0.0);
    grad.add_color_stop_rgb(0.0, 1.0, 0.0, 0.0);
    grad.add_color_stop_rgb(1.0 / 6.0, 1.0, 1.0, 0.0);
    grad.add_color_stop_rgb(2.0 / 6.0, 0.0, 1.0, 0.0);
    grad.add_color_stop_rgb(3.0 / 6.0, 0.0, 1.0, 1.0);
    grad.add_color_stop_rgb(4.0 / 6.0, 0.0, 0.0, 1.0);
    grad.add_color_stop_rgb(5.0 / 6.0, 1.0, 0.0, 1.0);
    grad.add_color_stop_rgb(1.0, 1.0, 0.0, 0.0);
    let _ = cr.set_source(&grad);
    let _ = cr.paint();
    cr.restore().ok();

    // Tall rounded-rectangle hue thumb matching the clean reference layout.
    // Do not wrap 360.0 to 0.0 so dragging to the far right edge keeps the thumb there.
    let frac = hue_to_bar_fraction(hue);
    let thumb_w = 6.0;
    let thumb_h = (h - 2.0).max(8.0);
    let thumb_x = (track_x + frac * track_w - thumb_w / 2.0).clamp(1.0, w - thumb_w - 1.0);
    let thumb_y = (h - thumb_h) / 2.0;

    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.set_line_width(2.4);
    rounded_rect_path(cr, thumb_x, thumb_y, thumb_w, thumb_h, 2.0);
    let _ = cr.stroke();

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
    cr.set_line_width(1.3);
    rounded_rect_path(cr, thumb_x, thumb_y, thumb_w, thumb_h, 2.0);
    let _ = cr.stroke();
}

fn draw_color_fill(cr: &Context, color: EditColor, w: f64, h: f64) {
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
    cr.arc(
        w / 2.,
        h / 2.,
        w.min(h) / 2. - 1.,
        0.,
        std::f64::consts::TAU,
    );
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1., 1., 1., 0.5);
    cr.set_line_width(1.);
    let _ = cr.stroke();
}

#[cfg(test)]
mod tests {
    use super::hue_to_bar_fraction;

    #[test]
    fn maps_hue_slider_endpoints_without_wrapping_max_to_zero() {
        assert_eq!(hue_to_bar_fraction(0.0), 0.0);
        assert!((hue_to_bar_fraction(180.0) - 0.5).abs() < 1e-6);
        assert_eq!(hue_to_bar_fraction(360.0), 1.0);
        assert_eq!(hue_to_bar_fraction(f64::NAN), 0.0);
    }
}
