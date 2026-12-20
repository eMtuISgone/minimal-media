//! Small action glyphs in logical pixels, scaled by GTK for HiDPI displays.
use gtk::cairo::{LineCap, LineJoin};
use gtk::prelude::*;
#[cfg(any(feature = "image-edit", feature = "trim"))]
use gtk::Button;
use gtk::DrawingArea;

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    #[cfg(feature = "image-edit")]
    Done,
    #[cfg(feature = "image-edit")]
    Save,
    #[cfg(feature = "image-edit")]
    Exif,
    #[cfg(feature = "playback")]
    Tracks,
    #[cfg(feature = "trim")]
    Add,
    #[cfg(feature = "trim")]
    Remove,
    #[cfg(feature = "trim")]
    Invert,
    #[cfg(feature = "trim")]
    Close,
}

impl Icon {
    #[cfg(any(feature = "image-edit", feature = "trim"))]
    pub(crate) fn button(self, name: &str, tooltip: &str) -> Button {
        let button = Button::new();
        button.add_css_class("flat");
        button.add_css_class("toolbar-icon-btn");
        button.set_tooltip_text(Some(tooltip));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        button.set_child(Some(&self.widget()));
        button
    }

    pub(crate) fn widget(self) -> DrawingArea {
        let width = 22;
        #[cfg(feature = "image-edit")]
        let width = if matches!(self, Self::Exif) {
            42
        } else {
            width
        };
        let area = DrawingArea::builder()
            .content_width(width)
            .content_height(22)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        area.set_draw_func(move |_, cr, _, _| {
            cr.set_line_width(1.8);
            cr.set_line_cap(LineCap::Round);
            cr.set_line_join(LineJoin::Round);
            cr.set_source_rgb(0.93, 0.91, 0.97);
            match self {
                #[cfg(feature = "image-edit")]
                Self::Done => {
                    cr.set_line_width(2.2);
                    cr.move_to(3., 11.);
                    cr.line_to(8.5, 16.5);
                    cr.line_to(19., 5.5);
                }
                #[cfg(feature = "image-edit")]
                Self::Save => {
                    cr.set_source_rgb(0.13, 0.09, 0.19);
                    cr.move_to(3., 3.);
                    cr.line_to(15., 3.);
                    cr.line_to(19., 7.);
                    cr.line_to(19., 19.);
                    cr.line_to(3., 19.);
                    cr.close_path();
                    cr.move_to(7., 3.);
                    cr.line_to(7., 8.);
                    cr.line_to(14., 8.);
                    cr.line_to(14., 3.);
                    cr.rectangle(7., 13., 8., 6.);
                }
                #[cfg(feature = "image-edit")]
                Self::Exif => {
                    cr.set_line_width(1.5);
                    cr.move_to(1., 11.);
                    cr.line_to(9., 2.);
                    cr.line_to(39., 2.);
                    cr.line_to(41., 4.);
                    cr.line_to(41., 18.);
                    cr.line_to(39., 20.);
                    cr.line_to(9., 20.);
                    cr.close_path();
                    let _ = cr.stroke();
                    cr.set_source_rgb(0.77, 0.66, 1.);
                    cr.arc(7.5, 11., 1.65, 0., std::f64::consts::TAU);
                    let _ = cr.fill();
                    // Letter the tag on a fixed grid, independent of installed fonts.
                    cr.move_to(17., 7.);
                    cr.line_to(13., 7.);
                    cr.line_to(13., 15.);
                    cr.line_to(17., 15.);
                    cr.move_to(13., 11.);
                    cr.line_to(16., 11.);
                    cr.move_to(20., 7.);
                    cr.line_to(25., 15.);
                    cr.move_to(20., 15.);
                    cr.line_to(25., 7.);
                    cr.move_to(28., 7.);
                    cr.line_to(28., 15.);
                    cr.move_to(32., 15.);
                    cr.line_to(32., 7.);
                    cr.line_to(37., 7.);
                    cr.move_to(32., 11.);
                    cr.line_to(36., 11.);
                }
                #[cfg(feature = "playback")]
                Self::Tracks => {
                    for (x, y) in [(4., 8.), (11., 15.), (18., 6.)] {
                        cr.move_to(x, 3.);
                        cr.line_to(x, y - 2.5);
                        cr.move_to(x, y + 2.5);
                        cr.line_to(x, 19.);
                        let _ = cr.stroke();
                        cr.set_source_rgb(0.76, 0.64, 1.);
                        cr.arc(x, y, 2.2, 0., std::f64::consts::TAU);
                        let _ = cr.stroke();
                        cr.set_source_rgb(0.93, 0.91, 0.97);
                    }
                }
                #[cfg(feature = "trim")]
                Self::Add | Self::Remove => {
                    cr.set_line_width(2.);
                    cr.move_to(4., 11.);
                    cr.line_to(18., 11.);
                    if matches!(self, Self::Add) {
                        cr.move_to(11., 4.);
                        cr.line_to(11., 18.);
                    }
                }
                #[cfg(feature = "trim")]
                Self::Close => {
                    cr.move_to(5., 5.);
                    cr.line_to(17., 17.);
                    cr.move_to(5., 17.);
                    cr.line_to(17., 5.);
                }
                #[cfg(feature = "trim")]
                Self::Invert => {
                    // A kept interval becomes two flanking intervals.
                    cr.rectangle(2., 3., 18., 6.);
                    cr.rectangle(2., 13., 18., 6.);
                    cr.set_line_width(1.25);
                    let _ = cr.stroke();
                    cr.set_source_rgb(0.76, 0.64, 1.);
                    cr.rectangle(8., 3., 6., 6.);
                    cr.rectangle(2., 13., 6., 6.);
                    cr.rectangle(14., 13., 6., 6.);
                    let _ = cr.fill();
                }
            }
            let _ = cr.stroke();
        });
        area
    }
}
