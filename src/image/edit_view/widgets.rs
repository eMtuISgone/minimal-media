//! Compact toolbar/rail widget builders and Cairo vector tool icons for
//! [`ImageEditor`](super::ImageEditor).

use gtk::cairo::{Context, LineCap, LineJoin};
use gtk::prelude::*;
use gtk::{Button, DrawingArea, ToggleButton};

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
            // Clockwise 310° arc ending at top-right with crisp right-angle arrowhead
            let cx = w * 0.50;
            let cy = h * 0.52;
            let r = w.min(h) * 0.34;
            let start_angle = 15.0_f64.to_radians();
            let end_angle = 325.0_f64.to_radians();
            cr.arc(cx, cy, r, start_angle, end_angle);
            let _ = cr.stroke();

            let tip_x = cx + r * end_angle.cos();
            let tip_y = cy + r * end_angle.sin();
            let wing = w.min(h) * 0.21;
            cr.move_to(tip_x, tip_y - wing);
            cr.line_to(tip_x, tip_y);
            cr.line_to(tip_x - wing, tip_y);
            let _ = cr.stroke();
        }
        TopBarIcon::Undo => {
            // Smooth left-pointing curved undo arrow
            let tip_x = w * 0.18;
            let shaft_y = h * 0.36;
            let wing = w.min(h) * 0.20;
            cr.move_to(tip_x + wing, shaft_y - wing);
            cr.line_to(tip_x, shaft_y);
            cr.line_to(tip_x + wing, shaft_y + wing);
            let _ = cr.stroke();

            let bend_x = w * 0.56;
            let bend_r = h * 0.21;
            let bend_cy = shaft_y + bend_r;
            cr.move_to(tip_x + w * 0.04, shaft_y);
            cr.line_to(bend_x, shaft_y);
            cr.arc(
                bend_x,
                bend_cy,
                bend_r,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(w * 0.44, bend_cy + bend_r);
            let _ = cr.stroke();
        }
        TopBarIcon::Redo => {
            // Smooth right-pointing curved redo arrow (mirror of Undo)
            let tip_x = w * 0.82;
            let shaft_y = h * 0.36;
            let wing = w.min(h) * 0.20;
            cr.move_to(tip_x - wing, shaft_y - wing);
            cr.line_to(tip_x, shaft_y);
            cr.line_to(tip_x - wing, shaft_y + wing);
            let _ = cr.stroke();

            let bend_x = w * 0.44;
            let bend_r = h * 0.21;
            let bend_cy = shaft_y + bend_r;
            cr.move_to(tip_x - w * 0.04, shaft_y);
            cr.line_to(bend_x, shaft_y);
            cr.arc_negative(
                bend_x,
                bend_cy,
                bend_r,
                -std::f64::consts::FRAC_PI_2,
                -3.0 * std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(w * 0.56, bend_cy + bend_r);
            let _ = cr.stroke();
        }
        TopBarIcon::Reset => {
            // Counter-clockwise reset arc ending at top-left + subtle center dot
            let cx = w * 0.50;
            let cy = h * 0.52;
            let r = w.min(h) * 0.34;
            let start_angle = 165.0_f64.to_radians();
            let end_angle = -145.0_f64.to_radians();
            cr.arc_negative(cx, cy, r, start_angle, end_angle);
            let _ = cr.stroke();

            let tip_x = cx + r * end_angle.cos();
            let tip_y = cy + r * end_angle.sin();
            let wing = w.min(h) * 0.21;
            cr.move_to(tip_x, tip_y - wing);
            cr.line_to(tip_x, tip_y);
            cr.line_to(tip_x + wing, tip_y);
            let _ = cr.stroke();

            cr.arc(cx, cy, w.min(h) * 0.075, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
    }
}

pub(super) fn insert_button() -> Button {
    let button = Button::new();
    let icon = DrawingArea::builder()
        .content_width(18)
        .content_height(18)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(|_, cr, _, _| {
        cr.set_source_rgb(0.91, 0.92, 0.95);
        cr.set_line_width(1.5);
        cr.set_line_join(LineJoin::Round);
        cr.rectangle(1.5, 2.5, 15., 13.);
        cr.move_to(1.5, 13.);
        cr.line_to(6., 8.);
        cr.line_to(10., 12.);
        cr.line_to(13., 9.);
        cr.line_to(16.5, 13.);
        let _ = cr.stroke();
        cr.arc(12., 6., 1.45, 0., std::f64::consts::TAU);
        let _ = cr.fill();
    });
    button.set_child(Some(&icon));
    button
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
    if tool == DrawTool::Effects {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.set_halign(gtk::Align::Center);
        row.append(&icon);
        row.append(&gtk::Label::new(Some("Effects")));
        button.set_child(Some(&row));
    } else {
        button.set_child(Some(&icon));
    }
    button
}

fn draw_tool_icon(cr: &Context, tool: DrawTool, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.95);
    cr.set_line_width(1.7);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match tool {
        DrawTool::Effects => {
            for y in 0..3 {
                for x in 0..3 {
                    let alpha = [0.35, 0.65, 1.0][(x + 2 * y) % 3];
                    cr.set_source_rgba(0.91, 0.92, 0.95, alpha);
                    cr.rectangle(1. + x as f64 * 5.5, 1. + y as f64 * 5.5, 4., 4.);
                    let _ = cr.fill();
                }
            }
        }
        DrawTool::Eraser => {
            cr.move_to(2., 11.);
            cr.line_to(11., 2.);
            cr.line_to(16., 7.);
            cr.line_to(8., 15.);
            cr.line_to(6., 15.);
            cr.close_path();
            cr.move_to(6., 7.);
            cr.line_to(11., 12.);
            cr.move_to(8., 15.);
            cr.line_to(16., 15.);
            let _ = cr.stroke();
        }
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
            // Clean hollow diagonal pipette: tip bottom-left, collar, rounded bulb top-right
            let s = w.min(h);
            cr.save().ok();
            cr.translate(w * 0.5, h * 0.5);
            cr.rotate(-std::f64::consts::FRAC_PI_4);

            let tip_x = -s * 0.40;
            let neck_x = -s * 0.25;
            let collar_x = s * 0.09;
            let tube_r = s * 0.095;
            cr.move_to(tip_x, 0.0);
            cr.line_to(neck_x, -tube_r);
            cr.line_to(collar_x, -tube_r);
            cr.move_to(tip_x, 0.0);
            cr.line_to(neck_x, tube_r);
            cr.line_to(collar_x, tube_r);

            let collar_half = s * 0.19;
            cr.move_to(collar_x, -collar_half);
            cr.line_to(collar_x, collar_half);

            let bulb_r = s * 0.11;
            let bulb_center_x = s * 0.26;
            cr.move_to(collar_x, -bulb_r);
            cr.line_to(bulb_center_x, -bulb_r);
            cr.arc(
                bulb_center_x,
                0.0,
                bulb_r,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(collar_x, bulb_r);

            cr.restore().ok();
            cr.set_line_width(1.5);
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
