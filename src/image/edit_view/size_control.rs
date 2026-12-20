//! One adjustment per size. The slider and presets are built on first use.
use gtk::prelude::*;
use gtk::{Adjustment, Button, Entry, Label, MenuButton, Orientation, Popover, Scale};

#[derive(Clone, Copy)]
pub(super) enum SizeKind {
    Stroke,
    Pen,
    Font,
    Eraser,
    Opacity,
    BrushWidth,
    Strength,
}

impl SizeKind {
    fn settings(self) -> (&'static str, i32, i32, i32, [i32; 5]) {
        match self {
            Self::Pen => ("Pen width", 1, 48, 10, [1, 4, 10, 16, 32]),
            Self::Stroke => ("Stroke width", 1, 48, 4, [1, 4, 8, 16, 32]),
            Self::Eraser => ("Eraser width", 1, 512, 48, [8, 24, 48, 96, 256]),
            Self::BrushWidth => ("Brush width", 1, 512, 96, [16, 48, 96, 192, 384]),
            Self::Strength => ("Effect strength", 1, 100, 50, [10, 25, 50, 75, 100]),
            Self::Opacity => ("Eraser opacity", 1, 100, 100, [10, 25, 50, 75, 100]),
            Self::Font => ("Font size", 10, 160, 28, [12, 20, 28, 48, 96]),
        }
    }
}

pub(super) struct SizeControl {
    pub button: MenuButton,
    adjustment: Adjustment,
}

impl SizeControl {
    pub fn new(kind: SizeKind) -> Self {
        let (title, min, max, initial, presets) = kind.settings();
        let unit = if matches!(kind, SizeKind::Opacity | SizeKind::Strength) {
            "%"
        } else {
            "px"
        };
        let adjustment = Adjustment::new(initial.into(), min.into(), max.into(), 1.0, 5.0, 0.0);
        let button = MenuButton::builder()
            .direction(gtk::ArrowType::Down)
            .tooltip_text(format!(
                "{title} · Click to adjust or scroll for 1 {unit} steps"
            ))
            .visible(false)
            .build();
        button.add_css_class("edit-size");
        let face = gtk::Box::new(Orientation::Horizontal, 6);
        face.set_halign(gtk::Align::Center);
        match kind {
            SizeKind::Opacity => face.append(&Label::new(Some("Opacity"))),
            SizeKind::Strength => {
                button.add_css_class("effect-strength");
                face.append(&Label::new(Some("Strength")));
            }
            SizeKind::Pen | SizeKind::Stroke | SizeKind::Eraser | SizeKind::BrushWidth => {
                let icon = gtk::DrawingArea::builder()
                    .content_width(18)
                    .content_height(18)
                    .build();
                let size = adjustment.clone();
                icon.set_draw_func(move |_, cr, w, h| {
                    cr.set_source_rgb(0.75, 0.63, 1.0);
                    cr.arc(
                        w as f64 / 2.0,
                        h as f64 / 2.0,
                        (size.value().sqrt() + 1.0).min(8.),
                        0.0,
                        std::f64::consts::TAU,
                    );
                    let _ = cr.fill();
                });
                let weak = icon.downgrade();
                adjustment.connect_value_changed(move |_| {
                    if let Some(icon) = weak.upgrade() {
                        icon.queue_draw();
                    }
                });
                face.append(&icon);
            }
            SizeKind::Font => {
                let icon = Label::new(Some("Aa"));
                icon.add_css_class("size-icon");
                face.append(&icon);
            }
        }
        // Build the visible label separately from the popup's editable value.
        let display = Label::new(Some(&format!("{initial} {unit}")));
        face.append(&display);
        adjustment
            .connect_value_changed(move |adj| display.set_text(&format!("{} {unit}", adj.value())));
        button.set_child(Some(&face));

        let size = adjustment.clone();
        button.set_create_popup_func(move |trigger| {
            if trigger.popover().is_none() {
                trigger.set_popover(Some(&build_popup(title, &size, presets, unit)));
            }
        });
        install_scroll(&button, &adjustment);
        Self { button, adjustment }
    }

    pub fn value(&self) -> f64 {
        self.adjustment.value()
    }

    pub fn set_value(&self, value: f64) {
        self.adjustment.set_value(value);
    }

    pub fn is_open(&self) -> bool {
        self.button.popover().is_some_and(|p| p.is_visible())
    }

    pub fn close(&self) {
        if self.is_open() {
            self.button.popdown();
        }
    }

    pub fn show(&self, visible: bool) {
        if !visible && self.is_open() {
            self.button.popdown();
        }
        self.button.set_visible(visible);
    }
}

fn install_scroll(widget: &impl IsA<gtk::Widget>, size: &Adjustment) {
    let scroll = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    let size = size.clone();
    scroll.connect_scroll(move |_, _, dy| {
        if dy != 0.0 {
            size.set_value(size.value() - dy.signum());
        }
        gtk::glib::Propagation::Stop
    });
    widget.add_controller(scroll);
}

fn commit(entry: &Entry, size: &Adjustment) {
    if let Ok(value) = entry.text().trim().parse::<i32>() {
        size.set_value(value.into());
    }
    entry.set_text(&size.value().to_string());
}

fn build_popup(title: &str, size: &Adjustment, presets: [i32; 5], unit: &str) -> Popover {
    let body = gtk::Box::new(Orientation::Vertical, 10);
    let top = gtk::Box::new(Orientation::Horizontal, 6);
    let heading = Label::new(Some(title));
    heading.set_hexpand(true);
    heading.set_xalign(0.);
    heading.add_css_class("heading");
    top.append(&heading);
    let entry = Entry::builder()
        .width_chars(3)
        .max_width_chars(3)
        .max_length(3)
        .input_purpose(gtk::InputPurpose::Digits)
        .text(size.value().to_string())
        .build();
    entry.set_tooltip_text(Some(&format!(
        "Enter {}–{} {unit}",
        size.lower(),
        size.upper()
    )));
    top.append(&entry);
    top.append(&Label::new(Some(unit)));
    body.append(&top);
    let slider = Scale::new(Orientation::Horizontal, Some(size));
    slider.set_draw_value(false);
    slider.set_round_digits(0);
    slider.set_width_request(224);
    heading.set_mnemonic_widget(Some(&slider));
    install_scroll(&slider, size);
    body.append(&slider);
    let choices = gtk::Box::new(Orientation::Horizontal, 5);
    choices.set_homogeneous(true);
    for value in presets {
        let preset = Button::with_label(&value.to_string());
        let weak = preset.downgrade();
        let highlight = move |size: &Adjustment| {
            if let Some(preset) = weak.upgrade() {
                if size.value() == f64::from(value) {
                    preset.add_css_class("current");
                } else {
                    preset.remove_css_class("current");
                }
            }
        };
        highlight(size);
        size.connect_value_changed(highlight);
        let size = size.clone();
        preset.connect_clicked(move |_| size.set_value(value.into()));
        choices.append(&preset);
    }
    body.append(&choices);
    let popup = Popover::builder().child(&body).autohide(false).build();
    let esc = gtk::EventControllerKey::new();
    let weak_esc = popup.downgrade();
    esc.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk::gdk::Key::Escape {
            if let Some(popup) = weak_esc.upgrade() {
                popup.popdown();
            }
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    popup.add_controller(esc);
    popup.add_css_class("edit-size-popup");
    let weak = entry.downgrade();
    size.connect_value_changed(move |adj| {
        if let Some(entry) = weak.upgrade() {
            entry.set_text(&adj.value().to_string());
        }
    });
    let adjustment = size.clone();
    let weak = popup.downgrade();
    entry.connect_activate(move |input| {
        commit(input, &adjustment);
        if let Some(popup) = weak.upgrade() {
            popup.popdown();
        }
    });
    let adjustment = size.clone();
    popup.connect_closed(move |_| commit(&entry, &adjustment));
    let weak = slider.downgrade();
    popup.connect_map(move |_| {
        if let Some(slider) = weak.upgrade() {
            slider.grab_focus();
        }
    });
    popup
}
