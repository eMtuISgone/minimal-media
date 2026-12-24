//! Toolbar buttons and their Cairo glyphs.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeaderIcon {
    Open,
    Previous,
    Next,
    Info,
    ZoomOut,
    ZoomIn,
    RotateCw,
    Edit,
    Fullscreen,
    ExitFullscreen,
}

pub(super) fn overlay_nav_button(icon_kind: HeaderIcon, tooltip: &str) -> Button {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("nav-overlay-btn");

    let icon = DrawingArea::builder()
        .content_width(24)
        .content_height(24)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_header_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

pub(super) fn fullscreen_icon_button(tooltip: &str) -> (Button, Rc<Cell<bool>>, DrawingArea) {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-icon-btn");

    let active = Rc::new(Cell::new(false));
    let active_draw = Rc::clone(&active);
    let icon = DrawingArea::builder()
        .content_width(20)
        .content_height(20)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        let kind = if active_draw.get() {
            HeaderIcon::ExitFullscreen
        } else {
            HeaderIcon::Fullscreen
        };
        draw_header_icon(cr, kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    (button, active, icon)
}

pub(super) fn toolbar_icon_button(icon_kind: HeaderIcon, tooltip: &str) -> Button {
    let button = Button::new();
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("toolbar-icon-btn");

    let icon = DrawingArea::builder()
        .content_width(20)
        .content_height(20)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_draw_func(move |_area, cr, width, height| {
        draw_header_icon(cr, icon_kind, f64::from(width), f64::from(height));
    });
    button.set_child(Some(&icon));
    button
}

fn draw_header_icon(cr: &Context, kind: HeaderIcon, w: f64, h: f64) {
    cr.set_source_rgba(0.91, 0.92, 0.95, 0.94);
    cr.set_line_width(1.6);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);

    match kind {
        HeaderIcon::Open => {
            // Minimal folder outline
            cr.move_to(w * 0.14, h * 0.24);
            cr.line_to(w * 0.42, h * 0.24);
            cr.line_to(w * 0.50, h * 0.36);
            cr.line_to(w * 0.86, h * 0.36);
            cr.line_to(w * 0.86, h * 0.78);
            cr.line_to(w * 0.14, h * 0.78);
            cr.close_path();
            let _ = cr.stroke();
        }
        HeaderIcon::Info => {
            let (cx, cy) = (w * 0.5, h * 0.5);
            cr.arc(cx, cy, w.min(h) * 0.41, 0., std::f64::consts::TAU);
            let _ = cr.stroke();
            cr.arc(cx, h * 0.32, 1.1, 0., std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_line_width(1.9);
            cr.move_to(cx, h * 0.48);
            cr.line_to(cx, h * 0.71);
            let _ = cr.stroke();
        }
        HeaderIcon::Previous => {
            cr.move_to(w * 0.62, h * 0.22);
            cr.line_to(w * 0.34, h * 0.50);
            cr.line_to(w * 0.62, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::Next => {
            cr.move_to(w * 0.38, h * 0.22);
            cr.line_to(w * 0.66, h * 0.50);
            cr.line_to(w * 0.38, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::ZoomOut => {
            cr.move_to(w * 0.22, h * 0.50);
            cr.line_to(w * 0.78, h * 0.50);
            let _ = cr.stroke();
        }
        HeaderIcon::ZoomIn => {
            cr.move_to(w * 0.22, h * 0.50);
            cr.line_to(w * 0.78, h * 0.50);
            cr.move_to(w * 0.50, h * 0.22);
            cr.line_to(w * 0.50, h * 0.78);
            let _ = cr.stroke();
        }
        HeaderIcon::Edit => {
            // Minimal diagonal pencil icon
            cr.set_line_width(1.45);
            cr.move_to(w * 0.66, h * 0.18);
            cr.line_to(w * 0.82, h * 0.34);
            cr.line_to(w * 0.38, h * 0.78);
            cr.line_to(w * 0.18, h * 0.82);
            cr.line_to(w * 0.22, h * 0.62);
            cr.close_path();
            let _ = cr.stroke();
            cr.move_to(w * 0.56, h * 0.28);
            cr.line_to(w * 0.72, h * 0.44);
            let _ = cr.stroke();
        }
        HeaderIcon::Fullscreen => {
            // Four outward corner brackets
            let o = 0.16;
            let i = 0.40;
            let f = 0.84;
            let k = 0.60;
            cr.move_to(w * o, h * i);
            cr.line_to(w * o, h * o);
            cr.line_to(w * i, h * o);

            cr.move_to(w * k, h * o);
            cr.line_to(w * f, h * o);
            cr.line_to(w * f, h * i);

            cr.move_to(w * f, h * k);
            cr.line_to(w * f, h * f);
            cr.line_to(w * k, h * f);

            cr.move_to(w * i, h * f);
            cr.line_to(w * o, h * f);
            cr.line_to(w * o, h * k);
            let _ = cr.stroke();
        }
        HeaderIcon::ExitFullscreen => {
            // Four inward corner brackets
            let o = 0.16;
            let i = 0.38;
            let f = 0.84;
            let k = 0.62;
            cr.move_to(w * o, h * i);
            cr.line_to(w * i, h * i);
            cr.line_to(w * i, h * o);

            cr.move_to(w * k, h * o);
            cr.line_to(w * k, h * i);
            cr.line_to(w * f, h * i);

            cr.move_to(w * f, h * k);
            cr.line_to(w * k, h * k);
            cr.line_to(w * k, h * f);

            cr.move_to(w * i, h * f);
            cr.line_to(w * i, h * k);
            cr.line_to(w * o, h * k);
            let _ = cr.stroke();
        }
        HeaderIcon::RotateCw => {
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
    }
}
