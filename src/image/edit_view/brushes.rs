use super::{SizeControl, SizeKind};
use crate::image::edit_model::{CanvasPoint, Effect, EffectStroke, Pen};
use gtk::prelude::*;
use gtk::{Orientation, ToggleButton};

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

fn choice(
    row: &gtk::Box,
    label: &str,
    tooltip: &str,
    group: Option<&ToggleButton>,
) -> ToggleButton {
    let button = ToggleButton::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("edit-icon-tool");
    button.set_group(group);
    button.set_active(group.is_none());
    row.append(&button);
    button
}

impl Brushes {
    pub fn new() -> Self {
        let pens = gtk::Box::new(Orientation::Horizontal, 2);
        pens.set_halign(gtk::Align::Center);
        pens.add_css_class("edit-pens");
        let round = choice(&pens, "●", "Round pen", None);
        let marker = choice(&pens, "▰", "Highlighter (40% opacity)", Some(&round));
        let dashed = choice(&pens, "┄", "Dashed pen", Some(&round));
        let modes = gtk::Box::new(Orientation::Vertical, 2);
        modes.add_css_class("edit-pens");
        let blur = choice(
            &modes,
            "Blur",
            "Soften details under the brush",
            Some(&round),
        );
        let pixel = choice(&modes, "Pixelate", "Group pixels into blocks", Some(&round));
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
