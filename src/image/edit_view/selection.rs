//! Hit testing and gesture state in each annotation's original coordinates.
use super::ImageEditorInner;
use crate::image::edit_model::{CanvasPoint as Point, EditOp, ObjectState};
use crate::image::edit_render::{arrow_head, draw_annotation, erased_at, text_layout};
use gtk::cairo::{Context, ImageSurface, Matrix};
use gtk::prelude::*;

#[derive(Clone, Copy)]
struct Bounds {
    a: Point,
    b: Point,
}

impl Bounds {
    fn corners(self) -> [Point; 4] {
        [
            self.a,
            Point::new(self.b.x, self.a.y),
            self.b,
            Point::new(self.a.x, self.b.y),
        ]
    }

    fn contains(self, p: Point, pad: f64) -> bool {
        p.x >= self.a.x - pad
            && p.x <= self.b.x + pad
            && p.y >= self.a.y - pad
            && p.y <= self.b.y + pad
    }

    fn of(op: &EditOp, state: ObjectState, cr: &Context) -> Self {
        if let EditOp::Text { text, style, .. } = op {
            let layout = text_layout(cr, text, state.size, style);
            let (w, h) = layout.pixel_size();
            let top = state.a.y - f64::from(layout.baseline()) / f64::from(gtk::pango::SCALE);
            return Self {
                a: Point::new(state.a.x, top),
                b: Point::new(state.a.x + f64::from(w), top + f64::from(h)),
            };
        }
        Self {
            a: Point::new(state.a.x.min(state.b.x), state.a.y.min(state.b.y)),
            b: Point::new(state.a.x.max(state.b.x), state.a.y.max(state.b.y)),
        }
    }
}

fn distance(p: Point, a: Point, b: Point) -> f64 {
    let (x, y) = (b.x - a.x, b.y - a.y);
    let len = x * x + y * y;
    let t = if len == 0. {
        0.
    } else {
        (((p.x - a.x) * x + (p.y - a.y) * y) / len).clamp(0., 1.)
    };
    (p.x - a.x - x * t).hypot(p.y - a.y - y * t)
}

fn hit(op: &EditOp, bounds: Bounds, p: Point, pad: f64) -> bool {
    // The wings extend beyond the start/end bounding box.
    if let EditOp::Arrow {
        start,
        end,
        line_width,
        ..
    } = op
    {
        return distance(p, *start, *end) <= pad
            || arrow_head(start.x, start.y, end.x, end.y, *line_width).is_some_and(|tips| {
                tips.into_iter()
                    .any(|(x, y)| distance(p, *end, Point::new(x, y)) <= pad)
            });
    }
    if !bounds.contains(p, pad) {
        return false;
    }
    match op {
        EditOp::Freehand { points, .. } => {
            points
                .windows(2)
                .any(|pair| distance(p, pair[0], pair[1]) <= pad)
                || points.len() == 1
        }
        EditOp::Ellipse { .. } => {
            let rx = (bounds.b.x - bounds.a.x) / 2.;
            let ry = (bounds.b.y - bounds.a.y) / 2.;
            ((p.x - bounds.a.x - rx) / (rx + pad)).hypot((p.y - bounds.a.y - ry) / (ry + pad)) <= 1.
        }
        _ => true,
    }
}

// For each operation record only the transforms that happened AFTER it.
pub(super) fn frames(original: &ImageSurface, ops: &[EditOp]) -> Vec<Matrix> {
    let (mut w, mut h) = (original.width(), original.height());
    let mut frames = Vec::with_capacity(ops.len() + 1);
    for op in ops {
        let m = match op {
            EditOp::Rotate90Cw => {
                let m = Matrix::new(0., 1., -1., 0., f64::from(h), 0.);
                std::mem::swap(&mut w, &mut h);
                m
            }
            EditOp::Crop(r) => {
                w = r.width;
                h = r.height;
                Matrix::new(1., 0., 0., 1., -f64::from(r.x), -f64::from(r.y))
            }
            _ => Matrix::identity(),
        };
        frames.push(m);
    }
    let mut current = Matrix::identity();
    for frame in frames.iter_mut().rev() {
        current = Matrix::multiply(frame, &current);
        *frame = current;
    }
    frames.push(Matrix::identity());
    frames
}

pub(super) struct Drag {
    origin: Point,
    handle: Option<usize>,
    base: ObjectState,
    bounds: Bounds,
    preview: EditOp,
}

pub(super) struct Selection {
    index: usize,
    frame: Matrix,
    drag: Option<Drag>,
}

fn local(frame: Matrix, p: Point) -> Point {
    let (x, y) = frame
        .try_invert()
        .unwrap_or_default()
        .transform_point(p.x, p.y);
    Point::new(x, y)
}

fn handles(op: &EditOp, bounds: Bounds) -> Vec<Point> {
    match op {
        EditOp::Arrow { start, end, .. } => vec![*start, *end],
        EditOp::Freehand { .. } if bounds.a == bounds.b => Vec::new(),
        _ => bounds.corners().to_vec(),
    }
}

fn nearest_handle(op: &EditOp, bounds: Bounds, pos: Point) -> Option<(usize, f64)> {
    handles(op, bounds)
        .iter()
        .enumerate()
        .map(|(i, pt)| (i, (pt.x - pos.x).hypot(pt.y - pos.y)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

impl Drag {
    pub(super) fn text(
        op: EditOp,
        frame: Matrix,
        point: Point,
        zoom: f64,
        cr: &Context,
    ) -> Option<Self> {
        let origin = local(frame, point);
        let base = op.state()?;
        let bounds = Bounds::of(&op, base, cr);
        let handle = nearest_handle(&op, bounds, origin)
            .filter(|(_, d)| *d <= 9. / zoom)
            .map(|(i, _)| i);
        if handle.is_none() && !bounds.contains(origin, 5. / zoom) {
            return None;
        }
        Some(Self {
            origin,
            base,
            bounds,
            handle,
            preview: op,
        })
    }

    pub(super) fn update_text(&mut self, frame: Matrix, point: Point) -> (Point, f64) {
        self.update(local(frame, point));
        let next = self.preview.state().unwrap_or(self.base);
        (next.a, next.size)
    }

    fn update(&mut self, p: Point) {
        let (dx, dy) = (p.x - self.origin.x, p.y - self.origin.y);
        let mut next = self.base;
        if dx == 0. && dy == 0. {
            if let Some(old) = self.preview.state() {
                self.preview.set_state(old, next);
            }
            return;
        }
        match self.handle {
            None => next.translate(dx, dy),
            Some(i) if matches!(self.preview, EditOp::Arrow { .. }) => {
                let end = if i == 0 { &mut next.a } else { &mut next.b };
                end.x += dx;
                end.y += dy;
                if (next.a.x - next.b.x).hypot(next.a.y - next.b.y) < 2. {
                    return;
                }
            }
            Some(i) => {
                let corners = self.bounds.corners();
                let fixed = corners[(i + 2) % 4];
                let corner = corners[i];
                let (x, y) = (corner.x - fixed.x, corner.y - fixed.y);
                if matches!(self.preview, EditOp::Image { .. }) {
                    // Project onto the diagonal to keep the source aspect ratio.
                    let scale =
                        (1. + (x * dx + y * dy) / (x * x + y * y)).max(1. / x.abs().max(y.abs()));
                    let tip = Point::new(fixed.x + x * scale, fixed.y + y * scale);
                    next.a = Point::new(fixed.x.min(tip.x), fixed.y.min(tip.y));
                    next.b = Point::new(fixed.x.max(tip.x), fixed.y.max(tip.y));
                } else if matches!(self.preview, EditOp::Text { .. }) {
                    let factor = 1. + (x * dx + y * dy) / (x * x + y * y).max(1.);
                    next.size = (self.base.size * factor).clamp(10., 160.);
                    let ratio = next.size / self.base.size;
                    next.translate(
                        (self.base.a.x - fixed.x) * (ratio - 1.),
                        (self.base.a.y - fixed.y) * (ratio - 1.),
                    );
                } else {
                    if x < 0. {
                        next.a.x = (corner.x + dx).min(fixed.x - 1.);
                    }
                    if x > 0. {
                        next.b.x = (corner.x + dx).max(fixed.x + 1.);
                    }
                    if y < 0. {
                        next.a.y = (corner.y + dy).min(fixed.y - 1.);
                    }
                    if y > 0. {
                        next.b.y = (corner.y + dy).max(fixed.y + 1.);
                    }
                }
            }
        }
        if let Some(old) = self.preview.state() {
            self.preview.set_state(old, next);
        }
    }
}

impl ImageEditorInner {
    pub(super) fn select_new_object(&self, index: usize) {
        self.selection.replace(Some(Selection {
            index,
            frame: Matrix::identity(),
            drag: None,
        }));
        self.area.queue_draw();
    }

    pub(super) fn delete_selection(&self) {
        let Some(selected) = self.selection.take() else {
            return;
        };
        self.drag_origin_widget.set(None);
        let removed = self
            .document
            .borrow_mut()
            .as_mut()
            .is_some_and(|doc| doc.delete_object(selected.index));
        if removed {
            self.status_label.set_text("");
            self.repaint_objects();
        }
    }

    pub(super) fn clear_selection(&self) -> bool {
        let had = self.selection.take().is_some();
        if had {
            self.area.queue_draw();
        }
        had
    }

    pub(super) fn text_at(&self, point: Point) -> Option<(usize, Matrix, EditOp)> {
        let original = self.original_surface.borrow();
        let original = original.as_ref()?;
        let document = self.document.borrow();
        let ops = document.as_ref()?.ops();
        let cr = Context::new(original).ok()?;
        let matrices = frames(original, ops);
        for (i, op) in ops.iter().enumerate().rev() {
            if let EditOp::Erase(stroke) = op {
                if erased_at(&cr, stroke, local(matrices[i], point)) {
                    break;
                }
            }
            if matches!(op, EditOp::Text { .. })
                && Bounds::of(op, op.state()?, &cr).contains(local(matrices[i], point), 0.)
            {
                return Some((i, matrices[i], op.clone()));
            }
        }
        None
    }

    pub(super) fn begin_selection(&self, p: Point, zoom: f64, resize: bool) {
        let orig = self.original_surface.borrow();
        let doc = self.document.borrow();
        let (Some(original), Some(doc)) = (orig.as_ref(), doc.as_ref()) else {
            return;
        };
        let Ok(cr) = Context::new(original) else {
            return;
        };
        let ops = doc.ops();
        if ops.is_empty() {
            return;
        }
        let matrices = frames(original, ops);
        let tolerance = 7. / zoom;
        let selected = self.selection.take();
        let hit_handle = selected.and_then(|sel| {
            let op = ops.get(sel.index)?;
            let bounds = Bounds::of(op, op.state()?, &cr);
            let pos = local(sel.frame, p);
            nearest_handle(op, bounds, pos)
                .filter(|(_, d)| *d <= tolerance)
                .map(|(i, _)| (sel.index, i))
        });
        let target = hit_handle.map(|(index, _)| index).or_else(|| {
            let (w, h) = doc.current_dimensions();
            if p.x < 0. || p.y < 0. || p.x >= f64::from(w) || p.y >= f64::from(h) {
                return None;
            }
            // A hollow shape should not hide another object's visible stroke.
            let mut interior = None;
            for (i, op) in ops.iter().enumerate().rev() {
                if let EditOp::Erase(stroke) = op {
                    if erased_at(&cr, stroke, local(matrices[i], p)) {
                        break;
                    }
                }
                let Some(state) = op.state() else { continue };
                let bounds = Bounds::of(op, state, &cr);
                let pad = if matches!(op, EditOp::Text { .. }) {
                    tolerance
                } else {
                    tolerance + state.size / 2.
                };
                let pos = local(matrices[i], p);
                if !hit(op, bounds, pos, pad) {
                    continue;
                }
                // An image behind a hollow shape is not a foreground stroke.
                if matches!(op, EditOp::Image { .. }) {
                    return interior.or(Some(i));
                }
                if matches!(op, EditOp::Rect { .. } | EditOp::Ellipse { .. })
                    && hit(op, bounds, pos, -pad)
                {
                    interior.get_or_insert(i);
                } else {
                    return Some(i);
                }
            }
            interior
        });
        if let Some(index) = target {
            let op = &ops[index];
            let Some(base) = op.state() else { return };
            let frame = matrices[index];
            let origin = local(frame, p);
            let bounds = Bounds::of(op, base, &cr);
            let handle = if let Some((_, i)) = hit_handle {
                Some(i)
            } else if resize {
                let Some((i, _)) = nearest_handle(op, bounds, origin) else {
                    self.area.queue_draw();
                    return;
                };
                Some(i)
            } else {
                None
            };
            let drag = Drag {
                origin,
                base,
                bounds,
                handle,
                preview: op.clone(),
            };
            if !matches!(op, EditOp::Image { .. }) {
                self.set_active_color(base.color);
            }
            self.selection.replace(Some(Selection {
                index,
                frame,
                drag: Some(drag),
            }));
        }
        self.area.queue_draw();
    }

    pub(super) fn drag_selection(&self, p: Point, finish: bool) {
        let mut selection = self.selection.borrow_mut();
        let Some(sel) = selection.as_mut() else {
            return;
        };
        let Some(drag) = sel.drag.as_mut() else {
            return;
        };
        drag.update(local(sel.frame, p));
        if finish {
            let state = drag.preview.state();
            sel.drag = None;
            let index = sel.index;
            drop(selection);
            if let Some(next) = state {
                self.commit_object(index, next);
            }
        }
        self.area.queue_draw();
    }

    pub(super) fn recolor_selected(&self) {
        let Some(index) = self.selection.borrow().as_ref().map(|s| s.index) else {
            return;
        };
        let state = self
            .document
            .borrow()
            .as_ref()
            .and_then(|d| d.ops().get(index))
            .filter(|op| !matches!(op, EditOp::Image { .. }))
            .and_then(EditOp::state);
        if let Some(mut state) = state {
            state.color = self.color.get();
            self.commit_object(index, state);
        }
    }

    fn commit_object(&self, index: usize, state: ObjectState) {
        let changed = self
            .document
            .borrow_mut()
            .as_mut()
            .is_some_and(|doc| doc.modify(index, state));
        if changed {
            self.repaint_objects();
        }
    }

    pub(super) fn repaint_objects(&self) {
        if self.shares_original()
            || self
                .document
                .borrow()
                .as_ref()
                .is_some_and(|d| d.ops().is_empty())
        {
            self.rebuild_rendered_surface();
            return;
        }
        let success = {
            let rendered = self.rendered_surface.borrow();
            rendered
                .as_ref()
                .and_then(|s| Context::new(s).ok())
                .is_some_and(|cr| {
                    cr.set_operator(gtk::cairo::Operator::Source);
                    self.paint_scene(&cr, None).is_ok()
                })
        };
        if success {
            self.refresh_controls();
            self.area.queue_draw();
        } else {
            self.rebuild_rendered_surface();
        }
    }

    fn paint_scene(&self, cr: &Context, preview: Option<(usize, &EditOp)>) -> Result<(), String> {
        let original = self.original_surface.borrow();
        let original = original.as_ref().ok_or("No original")?;
        let doc = self.document.borrow();
        let ops = doc.as_ref().ok_or("No document")?.ops();
        // A crop can remove pixels needed by an earlier filter at the
        // new edge. Replay in document order in that case.
        if preview.is_none() {
            if let Some(crop) = ops.iter().rposition(|op| matches!(op, EditOp::Crop(_))) {
                if ops[..crop].iter().any(|op| matches!(op, EditOp::Effect(_))) {
                    return Err("Effect needs pre-crop pixels".into());
                }
            }
        }
        let matrices = frames(original, ops);
        let view = cr.matrix();
        cr.transform(matrices[0]);
        cr.set_source_surface(original, 0., 0.)
            .map_err(|e| e.to_string())?;
        if preview.is_some() && self.drag_origin_widget.get().is_some() {
            cr.source().set_filter(gtk::cairo::Filter::Bilinear);
        }
        cr.paint().map_err(|e| e.to_string())?;
        cr.set_operator(gtk::cairo::Operator::Over);
        for (i, op) in ops.iter().enumerate() {
            cr.set_matrix(view);
            cr.transform(matrices[i]);
            let op = preview
                .filter(|(index, _)| *index == i)
                .map_or(op, |(_, op)| op);
            cr.save().map_err(|e| e.to_string())?;
            let result = match op {
                EditOp::Effect(stroke) if preview.is_some() => {
                    let rendered = self.rendered_surface.borrow();
                    let rendered = rendered.as_ref().ok_or("No rendered image")?;
                    crate::image::edit_render::effects::preview(cr, rendered, matrices[i], stroke)
                }
                _ => draw_annotation(cr, op),
            };
            cr.restore().map_err(|e| e.to_string())?;
            result?;
        }
        cr.set_matrix(view);
        Ok(())
    }

    pub(super) fn paint_preview(
        &self,
        cr: &Context,
        w: i32,
        h: i32,
        draft: Option<(usize, &EditOp)>,
    ) -> bool {
        let selected = self.selection.borrow();
        let Some(preview) = draft.or_else(|| {
            let sel = selected.as_ref()?;
            Some((sel.index, &sel.drag.as_ref()?.preview))
        }) else {
            return false;
        };
        cr.save().ok();
        cr.rectangle(0., 0., w.into(), h.into());
        cr.clip();
        let ok = self.paint_scene(cr, Some(preview)).is_ok();
        cr.restore().ok();
        ok
    }

    pub(super) fn draw_selection(&self, cr: &Context, zoom: f64) {
        let selection = self.selection.borrow();
        let Some(sel) = selection.as_ref() else {
            return;
        };
        let doc = self.document.borrow();
        let Some(op) = sel
            .drag
            .as_ref()
            .map(|d| &d.preview)
            .or_else(|| doc.as_ref()?.ops().get(sel.index))
        else {
            return;
        };
        Self::outline(cr, zoom, op, sel.frame);
    }

    pub(super) fn outline(cr: &Context, zoom: f64, op: &EditOp, frame: Matrix) {
        let Some(state) = op.state() else { return };
        cr.save().ok();
        cr.transform(frame);
        let bounds = Bounds::of(op, state, cr);
        if bounds.a == bounds.b {
            cr.arc(
                bounds.a.x,
                bounds.a.y,
                state.size / 2. + 4. / zoom,
                0.,
                std::f64::consts::TAU,
            );
        }
        let (a, b) = (bounds.a, bounds.b);
        cr.rectangle(a.x, a.y, b.x - a.x, b.y - a.y);
        cr.set_source_rgba(0., 0., 0., 0.7);
        cr.set_line_width(2.5 / zoom);
        let _ = cr.stroke_preserve();
        cr.set_source_rgb(0.75, 0.63, 1.);
        cr.set_line_width(1.4 / zoom);
        let _ = cr.stroke();
        for pt in handles(op, bounds) {
            cr.arc(pt.x, pt.y, 4.5 / zoom, 0., std::f64::consts::TAU);
            cr.set_source_rgb(1., 1., 1.);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(0.45, 0.31, 0.68);
            let _ = cr.stroke();
        }
        cr.restore().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::edit_model::{CropRect, EditColor};

    fn arrow() -> EditOp {
        EditOp::Arrow {
            start: Point::new(20., 10.),
            end: Point::new(40., 30.),
            color: EditColor::RED,
            line_width: 2.,
        }
    }

    #[test]
    fn live_text_drag_uses_the_original_frame_and_corner_resize_keeps_opposite_corner() {
        let surface = ImageSurface::create(gtk::cairo::Format::ARgb32, 400, 200).unwrap();
        let cr = Context::new(&surface).unwrap();
        let position = Point::new(25., 60.);
        let op = EditOp::Text {
            position,
            text: "Deneme".into(),
            color: EditColor::RED,
            font_size: 28.,
            style: Default::default(),
        };
        let bounds = Bounds::of(&op, op.state().unwrap(), &cr);
        let mut frame = Matrix::identity();
        frame.translate(-10., -15.);
        let center = Point::new(
            (bounds.a.x + bounds.b.x) / 2. - 10.,
            (bounds.a.y + bounds.b.y) / 2. - 15.,
        );
        let mut drag = Drag::text(op.clone(), frame, center, 1., &cr).unwrap();
        assert_eq!(
            drag.update_text(frame, Point::new(center.x + 20., center.y + 10.)),
            (Point::new(45., 70.), 28.)
        );
        assert_eq!(drag.update_text(frame, center), (position, 28.));
        let mut resize = Drag::text(op, Matrix::identity(), bounds.b, 1., &cr).unwrap();
        let (p, size) = resize.update_text(
            Matrix::identity(),
            Point::new(2. * bounds.b.x - bounds.a.x, 2. * bounds.b.y - bounds.a.y),
        );
        assert_eq!(size, 56.);
        assert_eq!(p.x, position.x);
        assert!((p.y - bounds.a.y - 2. * (position.y - bounds.a.y)).abs() < 1e-6);
    }

    #[test]
    fn image_resize_preserves_ratio_and_reuses_pixels_across_history() {
        use crate::image::edit_model::{EditDocument, InsertedImage};
        let pixels =
            InsertedImage(ImageSurface::create(gtk::cairo::Format::ARgb32, 40, 20).unwrap());
        let op = EditOp::Image {
            image: pixels.clone(),
            start: Point::new(5., 5.),
            end: Point::new(45., 25.),
        };
        let base = op.state().unwrap();
        let mut drag = Drag {
            origin: base.b,
            handle: Some(2),
            base,
            bounds: Bounds {
                a: base.a,
                b: base.b,
            },
            preview: op.clone(),
        };
        drag.update(Point::new(75., 40.));
        let next = drag.preview.state().unwrap();
        assert_eq!(next.a, base.a);
        assert_eq!(next.b, Point::new(75., 40.));
        drag.update(Point::new(100., 40.));
        let next = drag.preview.state().unwrap();
        assert_eq!(next.b.x - next.a.x, 2. * (next.b.y - next.a.y));
        let mut doc = EditDocument::new(200, 100);
        doc.push(op);
        assert!(doc.modify(0, next));
        assert!(doc.undo());
        assert_eq!(doc.ops()[0].state(), Some(base));
        assert!(doc.undo());
        assert!(doc.redo() && doc.redo());
        assert_eq!(doc.ops()[0].state(), Some(next));
        assert!(matches!(&doc.ops()[0], EditOp::Image{image,..} if image==&pixels));
    }

    #[test]
    fn frames_only_include_subsequent_geometry() {
        let original = ImageSurface::create(gtk::cairo::Format::ARgb32, 100, 60).unwrap();
        let matrices = frames(
            &original,
            &[
                arrow(),
                EditOp::Rotate90Cw,
                arrow(),
                EditOp::Crop(CropRect {
                    x: 4,
                    y: 5,
                    width: 50,
                    height: 80,
                }),
                arrow(),
            ],
        );
        assert_eq!(matrices[0].transform_point(20., 10.), (46., 15.));
        assert_eq!(
            local(matrices[0], Point::new(46., 15.)),
            Point::new(20., 10.)
        );
        assert_eq!(matrices[2].transform_point(20., 10.), (16., 5.));
        assert_eq!(matrices[4].transform_point(20., 10.), (20., 10.));
    }

    #[test]
    fn right_drag_uses_the_nearest_corner_or_arrow_endpoint() {
        let bounds = Bounds {
            a: Point::new(20., 10.),
            b: Point::new(40., 30.),
        };
        let rect = EditOp::Rect {
            x: 20.,
            y: 10.,
            width: 20.,
            height: 20.,
            color: EditColor::RED,
            line_width: 2.,
        };
        let pos = Point::new(33., 14.);
        assert_eq!(nearest_handle(&rect, bounds, pos).unwrap().0, 1);
        assert_eq!(nearest_handle(&arrow(), bounds, pos).unwrap().0, 0);
        let mut drag = Drag {
            origin: pos,
            handle: Some(1),
            base: rect.state().unwrap(),
            bounds,
            preview: rect,
        };
        drag.update(Point::new(43., 9.));
        let state = drag.preview.state().unwrap();
        assert_eq!(state.a, Point::new(20., 5.));
        assert_eq!(state.b, Point::new(50., 30.));
    }

    #[test]
    fn arrow_wings_are_selectable_outside_the_shaft_bounds() {
        let a = Point::new(10., 50.);
        let b = Point::new(150., 50.);
        let op = EditOp::Arrow {
            start: a,
            end: b,
            color: EditColor::RED,
            line_width: 10.,
        };
        let bounds = Bounds { a, b };
        for y in [31., 69.] {
            assert!(hit(&op, bounds, Point::new(114., y), 6.));
        }
        assert!(!hit(&op, bounds, Point::new(50., 69.), 6.));
    }

    #[test]
    fn arrow_selection_follows_stroke_and_resize_keeps_tail_fixed() {
        let base = arrow().state().unwrap();
        let bounds = Bounds {
            a: base.a,
            b: base.b,
        };
        assert!(hit(&arrow(), bounds, Point::new(30., 20.), 2.));
        assert!(!hit(&arrow(), bounds, Point::new(20., 30.), 2.));
        let mut drag = Drag {
            base,
            bounds,
            origin: base.b,
            handle: Some(1),
            preview: arrow(),
        };
        drag.update(Point::new(50., 40.));
        drag.update(Point::new(60., 5.));
        let result = drag.preview.state().unwrap();
        assert_eq!(result.a, base.a);
        assert_eq!(result.b, Point::new(60., 5.));
    }
}
