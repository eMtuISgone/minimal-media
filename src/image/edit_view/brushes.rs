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
    cr.scale(w / 24., h / 24.);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);
    match kind {
        BrushIcon::Round | BrushIcon::Dashed => {
            if matches!(kind, BrushIcon::Dashed) {
                cr.set_source_rgb(0.52, 0.88, 0.74);
                cr.set_dash(&[3., 4.], 0.);
            } else {
                cr.set_source_rgb(0.85, 0.72, 1.);
            }
            cr.set_line_width(2.8);
            cr.move_to(2.5, 16.);
            cr.curve_to(8., 2., 15., 22., 21.5, 8.);
            let _ = cr.stroke();
        }
        BrushIcon::Highlighter => {
            cr.set_source_rgba(1., 0.74, 0.26, 0.55);
            cr.rectangle(2., 17., 20., 4.);
            let _ = cr.fill();
            cr.set_source_rgb(1., 0.85, 0.49);
            cr.move_to(5., 16.);
            cr.line_to(7., 11.);
            cr.line_to(15., 3.);
            cr.line_to(20., 8.);
            cr.line_to(12., 16.);
            cr.close_path();
            let _ = cr.fill();
            cr.set_source_rgb(0.49, 0.32, 0.14);
            cr.set_line_width(1.6);
            cr.move_to(8., 10.);
            cr.line_to(13., 15.);
            let _ = cr.stroke();
        }
        BrushIcon::Blur => {
            for (radius, alpha) in [(10., 0.13), (8., 0.24), (6., 0.38), (4., 0.6), (2., 1.)] {
                cr.set_source_rgba(1., 0.63, 0.78, alpha);
                cr.arc(12., 12., radius, 0., std::f64::consts::TAU);
                let _ = cr.fill();
            }
        }
        BrushIcon::Pixelate => {
            for (i, alpha) in [0.42, 1., 0.6, 0.83, 0.3, 1., 0.55, 0.9, 0.45]
                .into_iter()
                .enumerate()
            {
                cr.set_source_rgba(0.98, 0.65, 0.48, alpha);
                cr.rectangle(2. + (i % 3) as f64 * 7., 2. + (i / 3) as f64 * 7., 6., 6.);
                let _ = cr.fill();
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
        .content_width(24)
        .content_height(24)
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
