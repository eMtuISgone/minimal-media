//! Compact toolbar/rail widget builders and Cairo vector tool icons for
//! [`ImageEditor`](super::ImageEditor).

use gtk::cairo::{Context, LineCap, LineJoin};
use gtk::prelude::*;
use gtk::{Button, DrawingArea, Label, Orientation, ToggleButton};

use super::DrawTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TopBarIcon {
    RotateCw,
    Undo,
    Redo,
    Reset,
}

pub(super) fn top_bar_icon_button(icon_kind: TopBarIcon, tooltip: &str) -> Button {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-icon-btn");

    let icon = DrawingArea::builder()
        .content_width(16)
        .content_height(16)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_top_bar_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

fn draw_top_bar_icon(cr: &Context, kind: TopBarIcon, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.94);
    cr.set_line_width(1.6);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match kind {
        TopBarIcon::RotateCw => {
            let cx = w * 0.50;
            let cy = h * 0.52;
            let r = w.min(h) * 0.30;
            cr.arc(
                cx,
                cy,
                r,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI * 0.85,
            );
            let _ = cr.stroke();

            let tip_x = cx + r * (-std::f64::consts::FRAC_PI_2).cos();
            let tip_y = cy + r * (-std::f64::consts::FRAC_PI_2).sin();
            cr.move_to(tip_x - w * 0.14, tip_y - h * 0.10);
            cr.line_to(tip_x + w * 0.04, tip_y);
            cr.line_to(tip_x - w * 0.12, tip_y + h * 0.12);
            let _ = cr.stroke();
        }
        TopBarIcon::Undo => {
            // Curved left-pointing undo arrow
            cr.move_to(w * 0.38, h * 0.24);
            cr.line_to(w * 0.18, h * 0.42);
            cr.line_to(w * 0.38, h * 0.60);
            cr.move_to(w * 0.20, h * 0.42);
            cr.line_to(w * 0.62, h * 0.42);
            cr.curve_to(w * 0.84, h * 0.42, w * 0.84, h * 0.76, w * 0.58, h * 0.76);
            let _ = cr.stroke();
        }
        TopBarIcon::Redo => {
            // Curved right-pointing redo arrow
            cr.move_to(w * 0.62, h * 0.24);
            cr.line_to(w * 0.82, h * 0.42);
            cr.line_to(w * 0.62, h * 0.60);
            cr.move_to(w * 0.80, h * 0.42);
            cr.line_to(w * 0.38, h * 0.42);
            cr.curve_to(w * 0.16, h * 0.42, w * 0.16, h * 0.76, w * 0.42, h * 0.76);
            let _ = cr.stroke();
        }
        TopBarIcon::Reset => {
            // Counter-clockwise refresh/reset loop
            let cx = w * 0.50;
            let cy = h * 0.52;
            let r = w.min(h) * 0.30;
            cr.arc_negative(
                cx,
                cy,
                r,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI * 0.20,
            );
            let _ = cr.stroke();

            let tip_x = cx;
            let tip_y = cy - r;
            cr.move_to(tip_x + w * 0.14, tip_y - h * 0.10);
            cr.line_to(tip_x - w * 0.04, tip_y);
            cr.line_to(tip_x + w * 0.12, tip_y + h * 0.12);
            let _ = cr.stroke();
        }
    }
}

pub(super) fn build_compact_stepper(
    title: &str,
    initial_value: &str,
) -> (gtk::Box, Button, Label, Button) {
    let container = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .halign(gtk::Align::Center)
        .build();

    let title_label = Label::new(Some(title));
    title_label.add_css_class("edit-rail-heading");
    title_label.set_halign(gtk::Align::Center);

    let row = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(2)
        .halign(gtk::Align::Center)
        .build();

    let minus_btn = Button::with_label("−");
    minus_btn.add_css_class("flat");
    minus_btn.add_css_class("edit-step-btn");

    let value_label = Label::new(Some(initial_value));
    value_label.add_css_class("edit-step-value");
    value_label.set_width_chars(3);
    value_label.set_xalign(0.5);

    let plus_btn = Button::with_label("+");
    plus_btn.add_css_class("flat");
    plus_btn.add_css_class("edit-step-btn");

    row.append(&minus_btn);
    row.append(&value_label);
    row.append(&plus_btn);

    container.append(&title_label);
    container.append(&row);

    (container, minus_btn, value_label, plus_btn)
}

pub(super) fn icon_tool_toggle(tool: DrawTool, tooltip: &str) -> ToggleButton {
    let button = ToggleButton::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("edit-icon-tool");

    let icon = DrawingArea::builder()
        .content_width(18)
        .content_height(18)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_tool_icon(cr, tool, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

fn draw_tool_icon(cr: &Context, tool: DrawTool, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.95);
    cr.set_line_width(1.7);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match tool {
        DrawTool::Freehand => {
            // Smooth S-curve pen stroke
            cr.move_to(w * 0.16, h * 0.74);
            cr.curve_to(w * 0.34, h * 0.22, w * 0.56, h * 0.82, w * 0.84, h * 0.26);
            let _ = cr.stroke();
        }
        DrawTool::Rect => {
            cr.rectangle(w * 0.18, h * 0.22, w * 0.64, h * 0.56);
            let _ = cr.stroke();
        }
        DrawTool::Ellipse => {
            cr.save().ok();
            cr.translate(w * 0.5, h * 0.5);
            cr.scale(w * 0.34, h * 0.28);
            cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
            cr.restore().ok();
            let _ = cr.stroke();
        }
        DrawTool::Arrow => {
            cr.move_to(w * 0.20, h * 0.78);
            cr.line_to(w * 0.80, h * 0.22);
            cr.move_to(w * 0.46, h * 0.22);
            cr.line_to(w * 0.80, h * 0.22);
            cr.line_to(w * 0.80, h * 0.56);
            let _ = cr.stroke();
        }
        DrawTool::Text => {
            // Crisp geometric "T" glyph
            cr.move_to(w * 0.20, h * 0.24);
            cr.line_to(w * 0.80, h * 0.24);
            cr.move_to(w * 0.50, h * 0.24);
            cr.line_to(w * 0.50, h * 0.80);
            cr.move_to(w * 0.36, h * 0.80);
            cr.line_to(w * 0.64, h * 0.80);
            let _ = cr.stroke();
        }
        DrawTool::Eyedropper => {
            // Pipette: bulb at top-right, collar, tapered tube to bottom-left tip
            cr.move_to(w * 0.20, h * 0.80);
            cr.line_to(w * 0.28, h * 0.62);
            cr.line_to(w * 0.58, h * 0.32);
            cr.line_to(w * 0.68, h * 0.42);
            cr.line_to(w * 0.38, h * 0.72);
            cr.close_path();
            let _ = cr.stroke();

            // Collar + bulb
            cr.move_to(w * 0.52, h * 0.26);
            cr.line_to(w * 0.74, h * 0.48);
            cr.move_to(w * 0.62, h * 0.28);
            cr.line_to(w * 0.72, h * 0.18);
            cr.line_to(w * 0.82, h * 0.28);
            cr.line_to(w * 0.72, h * 0.38);
            let _ = cr.stroke();
        }
    }
}

pub(super) fn mode_toggle(label: &str, tooltip: &str, group: Option<&ToggleButton>) -> ToggleButton {
    let button = ToggleButton::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-text-btn");
    if let Some(group) = group {
        button.set_group(Some(group));
    }
    button
}

pub(super) fn flat_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-text-btn");
    button
}
