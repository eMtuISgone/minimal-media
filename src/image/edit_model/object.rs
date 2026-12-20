//! Fixed-size undo state. Freehand paths stay in the document, not in each revision.
use super::{CanvasPoint as Point, EditColor, EditOp};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::image) struct ObjectState {
    pub a: Point,
    pub b: Point,
    pub color: EditColor,
    pub size: f64,
}

impl ObjectState {
    pub fn translate(&mut self, dx: f64, dy: f64) {
        for p in [&mut self.a, &mut self.b] {
            p.x += dx;
            p.y += dy;
        }
    }
}

impl EditOp {
    pub(in crate::image) fn state(&self) -> Option<ObjectState> {
        let (a, b, color, size) = match self {
            Self::Rotate90Cw | Self::Crop(_) | Self::Erase(_) | Self::Effect(_) => return None,
            Self::Image { start, end, .. } => (*start, *end, EditColor::WHITE, 0.),
            Self::Rect {
                x,
                y,
                width,
                height,
                color,
                line_width,
            }
            | Self::Ellipse {
                x,
                y,
                width,
                height,
                color,
                line_width,
            } => (
                Point::new(*x, *y),
                Point::new(x + width, y + height),
                *color,
                *line_width,
            ),
            Self::Arrow {
                start,
                end,
                color,
                line_width,
            } => (*start, *end, *color, *line_width),
            Self::Freehand {
                points,
                color,
                line_width,
                ..
            } => {
                let mut a = *points.first()?;
                let mut b = a;
                for p in points {
                    a.x = a.x.min(p.x);
                    a.y = a.y.min(p.y);
                    b.x = b.x.max(p.x);
                    b.y = b.y.max(p.y);
                }
                (a, b, *color, *line_width)
            }
            Self::Text {
                position,
                color,
                font_size,
                ..
            } => (*position, *position, *color, *font_size),
        };
        Some(ObjectState { a, b, color, size })
    }

    pub(in crate::image) fn set_state(&mut self, old: ObjectState, new: ObjectState) {
        let (ink, size) = match self {
            Self::Rotate90Cw | Self::Crop(_) | Self::Erase(_) | Self::Effect(_) => return,
            Self::Image { start, end, .. } => {
                *start = new.a;
                *end = new.b;
                return;
            }
            Self::Rect {
                x,
                y,
                width,
                height,
                color,
                line_width,
            }
            | Self::Ellipse {
                x,
                y,
                width,
                height,
                color,
                line_width,
            } => {
                *x = new.a.x;
                *y = new.a.y;
                *width = new.b.x - new.a.x;
                *height = new.b.y - new.a.y;
                (color, line_width)
            }
            Self::Arrow {
                start,
                end,
                color,
                line_width,
            } => {
                *start = new.a;
                *end = new.b;
                (color, line_width)
            }
            Self::Freehand {
                points,
                color,
                line_width,
                ..
            } => {
                if old.a != new.a || old.b != new.b {
                    for p in points {
                        p.x = map_axis(p.x, old.a.x, old.b.x, new.a.x, new.b.x);
                        p.y = map_axis(p.y, old.a.y, old.b.y, new.a.y, new.b.y);
                    }
                }
                (color, line_width)
            }
            Self::Text {
                position,
                color,
                font_size,
                ..
            } => {
                *position = new.a;
                (color, font_size)
            }
        };
        *ink = new.color;
        *size = new.size;
    }
}

fn map_axis(v: f64, lo: f64, hi: f64, start: f64, end: f64) -> f64 {
    if hi == lo || v == lo {
        start
    } else if v == hi {
        end
    } else {
        start + (v - lo) / (hi - lo) * (end - start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::edit_model::EditDocument;

    #[test]
    fn modifying_an_earlier_object_preserves_order_and_saved_revision() {
        let mut doc = EditDocument::new(120, 80);
        doc.push(EditOp::Rect {
            x: 1.,
            y: 2.,
            width: 20.,
            height: 30.,
            color: EditColor::RED,
            line_width: 2.,
        });
        doc.push(EditOp::Rotate90Cw);
        doc.mark_saved();
        let old = doc.ops()[0].state().unwrap();
        assert!(!doc.modify(0, old));
        assert!(!doc.modify(1, old));
        assert!(!doc.is_dirty());
        let mut next = old;
        next.translate(4., 6.);
        next.color = EditColor::BLUE;
        assert!(doc.modify(0, next));
        assert!(doc.is_dirty());
        assert!(doc.undo());
        assert_eq!(doc.ops()[0].state(), Some(old));
        assert!(!doc.is_dirty());
        assert!(doc.redo());
        assert_eq!(doc.ops()[0].state(), Some(next));
        assert!(matches!(doc.ops()[1], EditOp::Rotate90Cw));
        assert!(doc.undo());
        next.b.x += 30.;
        assert!(doc.modify(0, next));
        assert!(!doc.can_redo());
        assert!(doc.is_dirty());
    }

    #[test]
    fn resizing_and_undo_reuse_freehand_storage() {
        let mut doc = EditDocument::new(100, 100);
        let points = vec![Point::new(1., 3.), Point::new(3., 5.), Point::new(5., 7.)];
        let ptr = points.as_ptr();
        doc.push(EditOp::Freehand {
            pen: crate::image::edit_model::Pen::Round,
            points,
            color: EditColor::RED,
            line_width: 1.,
        });
        let mut next = doc.ops()[0].state().unwrap();
        next.b = Point::new(9., 15.);
        assert!(doc.modify(0, next));
        assert!(doc.undo());
        assert!(doc.redo());
        let EditOp::Freehand { points, .. } = &doc.ops()[0] else {
            panic!()
        };
        assert_eq!(ptr, points.as_ptr());
        assert_eq!(points[1], Point::new(5., 9.));
    }
}
