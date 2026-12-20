use super::{SizeControl, SizeKind};
use crate::image::edit_model::{CanvasPoint, Effect, EffectStroke, Pen};
use gtk::cairo::{Context, LineCap, LineJoin};
use gtk::prelude::*;
use gtk::{DrawingArea, Orientation, ToggleButton};

#[derive(Clone, Copy)]
enum BrushIcon {
    Round,
    Highlighter,
    Dashed,
    Blur,
    Pixelate,
}

pub(super) struct Brushes {
    pub pens: gtk::Box,
    marker: ToggleButton,
    dashed: ToggleButton,
    pub modes: gtk::Box,
    pub pen_width: SizeControl,
    pub blur: ToggleButton,
    pub pixel: ToggleButton,
    pub width: SizeControl,
    pub blur_strength: SizeControl,
    pub pixel_strength: SizeControl,
}

fn draw_brush_icon(cr: &Context, kind: BrushIcon, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.94);
    cr.set_line_width(1.6);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match kind {
        BrushIcon::Round => {
            cr.arc(
                w * 0.5,
                h * 0.5,
                w.min(h) * 0.24,
                0.0,
                std::f64::consts::TAU,
            );
            let _ = cr.fill();
        }
        BrushIcon::Highlighter => {
            cr.move_to(w * 0.28, h * 0.72);
            cr.line_to(w * 0.44, h * 0.28);
            cr.line_to(w * 0.74, h * 0.28);
            cr.line_to(w * 0.58, h * 0.72);
            cr.close_path();
            let _ = cr.fill();
        }
        BrushIcon::Dashed => {
            let y = h * 0.5;
            cr.move_to(w * 0.14, y);
            cr.line_to(w * 0.30, y);
            cr.move_to(w * 0.42, y);
            cr.line_to(w * 0.58, y);
            cr.move_to(w * 0.70, y);
            cr.line_to(w * 0.86, y);
            let _ = cr.stroke();
        }
        BrushIcon::Blur => {
            let cx = w * 0.5;
            let cy = h * 0.5;
            cr.set_source_rgba(0.91, 0.92, 0.95, 0.24);
            cr.arc(cx, cy, w.min(h) * 0.38, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgba(0.91, 0.92, 0.95, 0.52);
            cr.arc(cx, cy, w.min(h) * 0.26, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgba(0.91, 0.92, 0.95, 0.95);
            cr.arc(cx, cy, w.min(h) * 0.13, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
        BrushIcon::Pixelate => {
            let cell = w.min(h) * 0.22;
            let start_x = (w - cell * 3.0) * 0.5;
            let start_y = (h - cell * 3.0) * 0.5;
            for r in 0..3 {
                for c in 0..3 {
                    let alpha = if (r + c) % 2 == 0 { 0.94 } else { 0.30 };
                    cr.set_source_rgba(0.91, 0.92, 0.95, alpha);
                    cr.rectangle(
                        start_x + f64::from(c) * cell,
                        start_y + f64::from(r) * cell,
                        cell - 0.8,
                        cell - 0.8,
                    );
                    let _ = cr.fill();
                }
            }
        }
    }
}

fn choice(
    row: &gtk::Box,
    icon_kind: BrushIcon,
    tooltip: &str,
    group: Option<&ToggleButton>,
) -> ToggleButton {
    let button = ToggleButton::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("edit-icon-tool");
    button.set_group(group);
    button.set_active(group.is_none());

    let icon = DrawingArea::builder()
        .content_width(16)
        .content_height(16)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_brush_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    row.append(&button);
    button
}

impl Brushes {
    pub fn new() -> Self {
        let pens = gtk::Box::new(Orientation::Horizontal, 4);
        pens.set_halign(gtk::Align::Center);
        pens.add_css_class("edit-pens");
        let round = choice(&pens, BrushIcon::Round, "Round pen", None);
        let marker = choice(
            &pens,
            BrushIcon::Highlighter,
            "Highlighter (40% opacity)",
            Some(&round),
        );
        let dashed = choice(&pens, BrushIcon::Dashed, "Dashed pen", Some(&round));

        let modes = gtk::Box::new(Orientation::Horizontal, 4);
        modes.set_halign(gtk::Align::Center);
        modes.add_css_class("edit-pens");
        let blur = choice(
            &modes,
            BrushIcon::Blur,
            "Blur · Soften details under the brush",
            Some(&round),
        );
        let pixel = choice(
            &modes,
            BrushIcon::Pixelate,
            "Pixelate · Group pixels into blocks",
            Some(&round),
        );
        Self {
            pens,
            marker,
            dashed,
            modes,
            blur,
            pixel,
            pen_width: SizeControl::new(SizeKind::Pen),
            width: SizeControl::new(SizeKind::BrushWidth),
            blur_strength: SizeControl::new(SizeKind::Strength),
            pixel_strength: SizeControl::new(SizeKind::Strength),
        }
    }

    pub fn pen(&self) -> Pen {
        if self.marker.is_active() {
            Pen::Highlighter
        } else if self.dashed.is_active() {
            Pen::Dashed
        } else {
            Pen::Round
        }
    }

    pub fn uses_effect(&self) -> bool {
        self.blur.is_active() || self.pixel.is_active()
    }

    pub fn diameter(&self) -> f64 {
        if self.uses_effect() {
            self.width.value()
        } else {
            self.pen_width.value()
        }
    }

    pub fn show(&self, active: bool) {
        self.pens.set_visible(active);
        self.modes.set_visible(active);
        self.pen_width.show(active && !self.uses_effect());
        self.width.show(active && self.uses_effect());
        self.blur_strength.show(active && self.blur.is_active());
        self.pixel_strength.show(active && self.pixel.is_active());
    }

    pub fn start_effect(&self, pt: CanvasPoint) -> EffectStroke {
        let (effect, strength) = if self.pixel.is_active() {
            (Effect::Pixelate, self.pixel_strength.value())
        } else {
            (Effect::Blur, self.blur_strength.value())
        };
        EffectStroke {
            points: vec![pt],
            effect,
            width: self.width.value(),
            strength: strength as u8,
        }
    }
}
