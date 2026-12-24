//! Canvas interaction (pan, zoom, drag-to-draw, crop selection, text placement,
//! eyedropper color sampling) and Cairo viewport rendering for [`ImageEditorInner`].

use std::rc::Rc;

use gtk::cairo::{Context, Filter};
use gtk::prelude::*;
use gtk::{
    EventControllerMotion, EventControllerScroll, EventControllerScrollFlags, GestureClick,
    GestureDrag,
};

use super::{DrawTool, ImageEditorInner, LiveDraft};
use crate::image::edit_model::{
    CanvasPoint, CropRect, EditOp, EffectStroke, EraseStroke, InsertedImage,
};
use crate::image::edit_render::{
    draw_arrow, draw_ellipse, draw_freehand, draw_rect, erase, sample_surface_color,
};

const MIN_ZOOM_FLOOR: f64 = 0.05;
const MAX_ZOOM: f64 = 16.0;

impl ImageEditorInner {
    pub(super) fn install_canvas_controllers(self: &Rc<Self>) {
        let motion = EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_ctrl, x, y| {
            if let Some(inner) = weak.upgrade() {
                inner.view.borrow_mut().pointer_pos = Some((x, y));
                if inner.is_erasing() || inner.is_freehand() {
                    inner.area.queue_draw();
                }
            }
        });
        let weak_leave = Rc::downgrade(self);
        motion.connect_leave(move |_ctrl| {
            if let Some(inner) = weak_leave.upgrade() {
                inner.view.borrow_mut().pointer_pos = None;
                if inner.is_erasing() || inner.is_freehand() {
                    inner.area.queue_draw();
                }
            }
        });
        self.area.add_controller(motion);

        let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_ctrl, _dx, dy| {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            if dy < 0.0 {
                let anchor = inner.view.borrow().pointer_pos;
                inner.zoom_by(1.15, anchor);
                return gtk::glib::Propagation::Stop;
            }
            if dy > 0.0 {
                let anchor = inner.view.borrow().pointer_pos;
                inner.zoom_by(1.0 / 1.15, anchor);
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        self.area.add_controller(scroll);

        let middle = GestureClick::new();
        middle.set_button(gtk::gdk::BUTTON_MIDDLE);
        let weak = Rc::downgrade(self);
        middle.connect_released(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.reset_view_preserving_pointer();
                inner.area.queue_draw();
            }
        });
        self.area.add_controller(middle);

        let click = GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        let weak = Rc::downgrade(self);
        click.connect_released(move |_gesture, n_press, x, y| {
            if let Some(inner) = weak.upgrade() {
                if n_press == 2 && inner.is_idle() {
                    inner.edit_text_at(x, y);
                } else if inner.draw_tool.get() == Some(DrawTool::Eyedropper) {
                    inner.pick_color_at_widget(x, y);
                }
            }
        });
        self.area.add_controller(click);

        for button in [gtk::gdk::BUTTON_PRIMARY, gtk::gdk::BUTTON_SECONDARY] {
            let drag = GestureDrag::new();
            drag.set_button(button);
            let weak_begin = Rc::downgrade(self);
            drag.connect_drag_begin(move |_gesture, start_x, start_y| {
                if let Some(inner) = weak_begin.upgrade() {
                    inner.begin_drag(start_x, start_y, button == gtk::gdk::BUTTON_SECONDARY);
                }
            });
            let weak_update = Rc::downgrade(self);
            drag.connect_drag_update(move |_gesture, offset_x, offset_y| {
                if let Some(inner) = weak_update.upgrade() {
                    inner.update_drag(offset_x, offset_y);
                }
            });
            let weak_end = Rc::downgrade(self);
            drag.connect_drag_end(move |_gesture, offset_x, offset_y| {
                if let Some(inner) = weak_end.upgrade() {
                    inner.end_drag(offset_x, offset_y);
                }
            });
            let weak = Rc::downgrade(self);
            drag.connect_cancel(move |_, _| {
                if let Some(inner) = weak.upgrade() {
                    if inner.is_erasing() || inner.is_freehand() {
                        inner.draft.take();
                        inner.drag_origin_widget.set(None);
                        inner.area.queue_draw();
                    }
                    if inner.is_idle() {
                        inner.view.borrow_mut().drag_start_pan = None;
                        inner.drag_origin_widget.set(None);
                        inner.clear_selection();
                    }
                }
            });
            self.area.add_controller(drag);
        }
    }

    fn pick_color_at_widget(&self, vx: f64, vy: f64) {
        let Some(pos) = self.widget_to_canvas_point(vx, vy) else {
            return;
        };
        let px = pos.x.floor() as i32;
        let py = pos.y.floor() as i32;
        let sampled = self
            .rendered_surface
            .borrow_mut()
            .as_mut()
            .and_then(|surface| sample_surface_color(surface, px, py));

        if let Some(color) = sampled {
            self.set_active_color(color);
            self.status_label
                .set_text(&format!("Picked {}", color.to_hex()));
            let restore_tool = self.previous_draw_tool.get();
            self.set_draw_tool_selection(restore_tool);
            self.refresh_controls();
        }
    }

    pub(super) fn is_erasing(&self) -> bool {
        self.draw_tool.get() == Some(DrawTool::Eraser)
    }

    pub(super) fn is_freehand(&self) -> bool {
        self.draw_tool.get() == Some(DrawTool::Freehand)
    }

    fn start_eraser(&self, x: f64, y: f64) {
        let Some(pt) = self.widget_to_canvas_point(x, y) else {
            return;
        };
        let original = self.original_surface.borrow();
        let document = self.document.borrow();
        let (Some(original), Some(doc)) = (original.as_ref(), document.as_ref()) else {
            return;
        };
        if !doc
            .ops()
            .iter()
            .any(|op| !matches!(op, EditOp::Rotate90Cw | EditOp::Crop(_) | EditOp::Erase(_)))
        {
            self.status_label.set_text("No annotations to erase");
            return;
        }
        let stroke = EraseStroke {
            original: InsertedImage(original.clone()),
            frame: super::selection::frames(original, doc.ops())[0],
            points: vec![pt],
            width: self.eraser_width.value(),
            opacity: self.eraser_opacity.value() / 100.,
            square: self.square_tip.is_active(),
        };
        self.draft.replace(Some(LiveDraft::Erase(Box::new(stroke))));
        self.area.queue_draw();
    }

    fn is_click_only_draw_tool(&self) -> bool {
        matches!(
            self.draw_tool.get(),
            Some(DrawTool::Text | DrawTool::Eyedropper)
        )
    }

    fn begin_drag(self: &Rc<Self>, start_x: f64, start_y: f64, resize: bool) {
        if resize && !self.is_idle() {
            return;
        }
        self.drag_origin_widget.set(Some((start_x, start_y)));
        if self.draw_tool.get() == Some(DrawTool::Text) {
            if let Some((pt, zoom)) = self.canvas_position(start_x, start_y) {
                self.begin_text_drag(pt, zoom);
            }
            return;
        }
        if self.is_idle() {
            if let Some((pt, zoom)) = self.canvas_position(start_x, start_y) {
                self.begin_selection(pt, zoom, resize);
            }
            if !resize && self.selection.borrow().is_none() {
                let mut view = self.view.borrow_mut();
                view.drag_start_pan = Some((view.pan_x, view.pan_y));
            }
            return;
        }

        match self.draw_tool.get() {
            Some(DrawTool::Crop) => {
                self.pending_crop.set(None);
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Crop { start: pt, end: pt });
                    self.refresh_controls();
                    self.area.queue_draw();
                }
            }
            None | Some(DrawTool::Text | DrawTool::Eyedropper) => {}
            Some(DrawTool::Eraser) => self.start_eraser(start_x, start_y),
            Some(DrawTool::Freehand) => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    let draft = if self.brushes.uses_effect() {
                        LiveDraft::Effect(self.brushes.start_effect(pt), Default::default())
                    } else {
                        LiveDraft::Freehand { points: vec![pt] }
                    };
                    self.draft.replace(Some(draft));
                    self.area.queue_draw();
                }
            }
            Some(DrawTool::Rect) => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Rect { start: pt, end: pt });
                    self.area.queue_draw();
                }
            }
            Some(DrawTool::Ellipse) => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Ellipse { start: pt, end: pt });
                    self.area.queue_draw();
                }
            }
            Some(DrawTool::Arrow) => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Arrow { start: pt, end: pt });
                    self.area.queue_draw();
                }
            }
        }
    }

    fn update_drag(&self, offset_x: f64, offset_y: f64) {
        let Some((sx, sy)) = self.drag_origin_widget.get() else {
            return;
        };
        let cur_x = sx + offset_x;
        let cur_y = sy + offset_y;

        if self.draw_tool.get() == Some(DrawTool::Text) {
            self.move_text(cur_x, cur_y);
            return;
        }
        let pan = self.view.borrow().drag_start_pan;
        if let Some((px, py)) = pan {
            let mut view = self.view.borrow_mut();
            view.pan_x = px + offset_x;
            view.pan_y = py + offset_y;
            self.area.queue_draw();
            return;
        }
        if self.is_click_only_draw_tool() {
            return;
        }

        let Some(pt) = self.widget_to_canvas_point(cur_x, cur_y) else {
            return;
        };
        if self.is_idle() {
            self.drag_selection(pt, false);
            return;
        }
        if let Some(draft) = self.draft.borrow_mut().as_mut() {
            match draft {
                LiveDraft::Crop { end, .. }
                | LiveDraft::Rect { end, .. }
                | LiveDraft::Ellipse { end, .. }
                | LiveDraft::Arrow { end, .. } => *end = pt,
                LiveDraft::Erase(stroke) => {
                    if stroke
                        .points
                        .last()
                        .is_none_or(|last| (pt.x - last.x).hypot(pt.y - last.y) >= 1.)
                    {
                        stroke.points.push(pt);
                    }
                }
                LiveDraft::Freehand { points }
                | LiveDraft::Effect(EffectStroke { points, .. }, _) => {
                    let far_enough = points
                        .last()
                        .is_none_or(|last| (pt.x - last.x).hypot(pt.y - last.y) >= 1.5);
                    if far_enough {
                        points.push(pt);
                    }
                }
            }
        }
        self.area.queue_draw();
    }

    fn end_drag(&self, offset_x: f64, offset_y: f64) {
        let origin = self.drag_origin_widget.take();
        if self.draw_tool.get() == Some(DrawTool::Text) {
            if let Some((x, y)) = origin {
                self.move_text(x + offset_x, y + offset_y);
            }
            return;
        }
        if origin.is_none() {
            return;
        }
        if self.view.borrow_mut().drag_start_pan.take().is_some() {
            self.area.queue_draw();
            return;
        }
        if self.is_click_only_draw_tool() {
            return;
        }

        if self.is_idle() {
            if let Some((x, y)) = origin {
                if let Some(pt) = self.widget_to_canvas_point(x + offset_x, y + offset_y) {
                    self.drag_selection(pt, true);
                }
            }
            return;
        }
        if let Some((sx, sy)) = origin {
            if let Some(pt) = self.widget_to_canvas_point(sx + offset_x, sy + offset_y) {
                if let Some(draft) = self.draft.borrow_mut().as_mut() {
                    match draft {
                        LiveDraft::Crop { end, .. }
                        | LiveDraft::Rect { end, .. }
                        | LiveDraft::Ellipse { end, .. }
                        | LiveDraft::Arrow { end, .. } => *end = pt,
                        LiveDraft::Erase(stroke) => {
                            if stroke.points.last() != Some(&pt) {
                                stroke.points.push(pt);
                            }
                        }
                        LiveDraft::Freehand { points }
                        | LiveDraft::Effect(EffectStroke { points, .. }, _) => points.push(pt),
                    }
                }
            }
        }

        let Some(finished) = self.draft.borrow_mut().take() else {
            return;
        };

        let color = self.color.get();
        let line_width = self.stroke_width.value();

        match finished {
            LiveDraft::Effect(stroke, cache) => {
                drop(cache);
                self.push_op(EditOp::Effect(stroke));
            }
            LiveDraft::Erase(stroke) => self.push_op(EditOp::Erase(stroke)),
            LiveDraft::Crop { start, end } => {
                let dims = self
                    .rendered_surface
                    .borrow()
                    .as_ref()
                    .map(|s| (s.width(), s.height()));
                if let Some((cw, ch)) = dims {
                    let rect = CropRect::from_points(start, end, cw, ch);
                    self.pending_crop.set(rect);
                    if let Some(r) = rect {
                        self.status_label
                            .set_text(&format!("Crop {} × {}", r.width, r.height));
                    }
                    self.refresh_controls();
                    self.area.queue_draw();
                }
            }
            LiveDraft::Rect { start, end } => {
                let x = start.x.min(end.x);
                let y = start.y.min(end.y);
                let w = (end.x - start.x).abs();
                let h = (end.y - start.y).abs();
                if w >= 2.0 && h >= 2.0 {
                    self.push_op(EditOp::Rect {
                        x,
                        y,
                        width: w,
                        height: h,
                        color,
                        line_width,
                    });
                } else {
                    self.area.queue_draw();
                }
            }
            LiveDraft::Ellipse { start, end } => {
                let x = start.x.min(end.x);
                let y = start.y.min(end.y);
                let w = (end.x - start.x).abs();
                let h = (end.y - start.y).abs();
                if w >= 2.0 && h >= 2.0 {
                    self.push_op(EditOp::Ellipse {
                        x,
                        y,
                        width: w,
                        height: h,
                        color,
                        line_width,
                    });
                } else {
                    self.area.queue_draw();
                }
            }
            LiveDraft::Arrow { start, end } => {
                if (end.x - start.x).hypot(end.y - start.y) >= 3.0 {
                    self.push_op(EditOp::Arrow {
                        start,
                        end,
                        color,
                        line_width,
                    });
                } else {
                    self.area.queue_draw();
                }
            }
            LiveDraft::Freehand { points } => {
                if !points.is_empty() {
                    self.push_op(EditOp::Freehand {
                        pen: self.brushes.pen(),
                        points,
                        color,
                        line_width: self.brushes.pen_width.value(),
                    });
                }
            }
        }
    }

    fn zoom_by(&self, factor: f64, anchor: Option<(f64, f64)>) {
        let Some((sw, sh)) = self
            .rendered_surface
            .borrow()
            .as_ref()
            .map(|s| (s.width(), s.height()))
        else {
            return;
        };

        let vw = self.area.width().max(1);
        let vh = self.area.height().max(1);
        let (px, py) = anchor.unwrap_or((f64::from(vw) / 2.0, f64::from(vh) / 2.0));

        let mut view = self.view.borrow_mut();
        let fit = fit_zoom(sw, sh, vw, vh);
        let old_zoom = if view.zoom > 0.0 { view.zoom } else { fit };
        let min_zoom = (fit * 0.1).max(MIN_ZOOM_FLOOR).min(fit);
        let new_zoom = (old_zoom * factor).clamp(min_zoom, MAX_ZOOM);
        let offset_x = px - f64::from(vw) / 2.0 - view.pan_x;
        let offset_y = py - f64::from(vh) / 2.0 - view.pan_y;
        let ratio = new_zoom / old_zoom;
        view.pan_x += offset_x * (1.0 - ratio);
        view.pan_y += offset_y * (1.0 - ratio);
        view.zoom = new_zoom;
        drop(view);
        self.area.queue_draw();
    }

    pub(super) fn widget_to_canvas_point(&self, vx: f64, vy: f64) -> Option<CanvasPoint> {
        self.canvas_position(vx, vy).map(|(point, _)| point)
    }

    fn canvas_position(&self, vx: f64, vy: f64) -> Option<(CanvasPoint, f64)> {
        let (sw, sh) = self
            .rendered_surface
            .borrow()
            .as_ref()
            .map(|s| (s.width(), s.height()))?;
        let vw = self.area.width().max(1);
        let vh = self.area.height().max(1);
        let view = self.view.borrow();
        let zoom = if view.zoom > 0.0 {
            view.zoom
        } else {
            fit_zoom(sw, sh, vw, vh)
        };
        Some((
            widget_to_canvas(
                vx,
                vy,
                f64::from(vw),
                f64::from(vh),
                f64::from(sw),
                f64::from(sh),
                zoom,
                view.pan_x,
                view.pan_y,
            ),
            zoom,
        ))
    }

    pub(super) fn draw(&self, cr: &Context, viewport_width: i32, viewport_height: i32) {
        let surface_ref = self.rendered_surface.borrow();
        let Some(surface) = surface_ref.as_ref() else {
            return;
        };

        let sw = surface.width();
        let sh = surface.height();
        let view = self.view.borrow();
        let zoom = if view.zoom > 0.0 {
            view.zoom
        } else {
            fit_zoom(sw, sh, viewport_width, viewport_height)
        };

        let cx = f64::from(viewport_width) / 2.0 + view.pan_x;
        let cy = f64::from(viewport_height) / 2.0 + view.pan_y;

        let widget_matrix = cr.matrix();
        cr.save().ok();
        cr.translate(cx, cy);
        cr.scale(zoom, zoom);
        cr.translate(-f64::from(sw) / 2.0, -f64::from(sh) / 2.0);

        let draft = self.text_preview();
        let replacement = draft.as_ref().and_then(|(i, _, op)| Some(((*i)?, op)));
        if !self.paint_preview(cr, sw, sh, replacement) {
            let panning = view.drag_start_pan.is_some();
            let background = if panning {
                None
            } else {
                self.document.borrow().as_ref().and_then(|doc| {
                    super::viewport::Viewport {
                        revision: doc.current_revision(),
                        width: viewport_width,
                        height: viewport_height,
                        scale: self.area.scale_factor(),
                        zoom,
                        x: cx,
                        y: cy,
                    }
                    .background(surface, &mut self.background.borrow_mut())
                })
            };
            cr.save().ok();
            if let Some(frame) = background {
                cr.set_matrix(widget_matrix);
                if cr.set_source_surface(&frame, 0., 0.).is_ok() {
                    let _ = cr.paint();
                }
            } else if cr.set_source_surface(surface, 0., 0.).is_ok() {
                let interactive = panning || self.draft.borrow().is_some();
                cr.source().set_filter(if interactive {
                    Filter::Bilinear
                } else {
                    Filter::Good
                });
                let _ = cr.paint();
            }
            cr.restore().ok();
        }

        if let Some((index, frame, op)) = draft {
            cr.save().ok();
            cr.rectangle(0., 0., sw.into(), sh.into());
            cr.clip();
            if index.is_none() {
                let _ = crate::image::edit_render::draw_annotation(cr, &op);
            }
            Self::outline(cr, zoom, &op, frame);
            cr.restore().ok();
        } else {
            self.draw_empty_text(cr, zoom, sw, sh);
        }
        // Draw live annotation draft or pending crop overlay in canvas coordinates.
        let color = self.color.get();
        let line_width = self.stroke_width.value();
        if let Some(draft) = self.draft.borrow().as_ref() {
            match draft {
                LiveDraft::Crop { start, end } => {
                    if let Some(rect) = CropRect::from_points(*start, *end, sw, sh) {
                        draw_crop_overlay(cr, rect, f64::from(sw), f64::from(sh), zoom);
                    }
                }
                LiveDraft::Rect { start, end } => {
                    let x = start.x.min(end.x);
                    let y = start.y.min(end.y);
                    let _ = draw_rect(
                        cr,
                        x,
                        y,
                        (end.x - start.x).abs(),
                        (end.y - start.y).abs(),
                        color,
                        line_width,
                    );
                }
                LiveDraft::Ellipse { start, end } => {
                    let x = start.x.min(end.x);
                    let y = start.y.min(end.y);
                    let _ = draw_ellipse(
                        cr,
                        x,
                        y,
                        (end.x - start.x).abs(),
                        (end.y - start.y).abs(),
                        color,
                        line_width,
                    );
                }
                LiveDraft::Arrow { start, end } => {
                    let _ = draw_arrow(cr, start.x, start.y, end.x, end.y, color, line_width);
                }
                LiveDraft::Erase(stroke) => {
                    cr.save().ok();
                    cr.rectangle(0., 0., sw.into(), sh.into());
                    cr.clip();
                    let _ = erase(cr, stroke);
                    cr.restore().ok();
                }
                LiveDraft::Effect(stroke, cache) => {
                    cr.save().ok();
                    cr.rectangle(0., 0., sw.into(), sh.into());
                    cr.clip();
                    let _ = cache.borrow_mut().draw(cr, surface, stroke);
                    cr.restore().ok();
                }
                LiveDraft::Freehand { points } => {
                    let _ = draw_freehand(
                        cr,
                        points,
                        color,
                        self.brushes.pen_width.value(),
                        self.brushes.pen(),
                    );
                }
            }
        } else if let Some(rect) = self.pending_crop.get() {
            draw_crop_overlay(cr, rect, f64::from(sw), f64::from(sh), zoom);
        }

        if self.is_erasing() || self.is_freehand() {
            if let Some((x, y)) = view.pointer_pos {
                let x = (x - cx) / zoom + f64::from(sw) / 2.;
                let y = (y - cy) / zoom + f64::from(sh) / 2.;
                let r = if self.is_freehand() {
                    self.brushes.diameter()
                } else {
                    self.eraser_width.value()
                } / 2.;
                if self.is_erasing() && self.square_tip.is_active() {
                    cr.rectangle(x - r, y - r, 2. * r, 2. * r);
                } else {
                    cr.arc(x, y, r, 0., std::f64::consts::TAU);
                }
                cr.set_line_width(3. / zoom);
                cr.set_source_rgba(0., 0., 0., 0.7);
                let _ = cr.stroke_preserve();
                cr.set_line_width(1. / zoom);
                cr.set_source_rgb(1., 1., 1.);
                let _ = cr.stroke();
            }
        }
        self.draw_selection(cr, zoom);
        cr.restore().ok();
    }
}

fn draw_crop_overlay(cr: &Context, rect: CropRect, canvas_w: f64, canvas_h: f64, zoom: f64) {
    let rx = f64::from(rect.x);
    let ry = f64::from(rect.y);
    let rw = f64::from(rect.width);
    let rh = f64::from(rect.height);

    // Dim area outside the crop selection.
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.rectangle(0.0, 0.0, canvas_w, ry);
    cr.rectangle(0.0, ry + rh, canvas_w, (canvas_h - (ry + rh)).max(0.0));
    cr.rectangle(0.0, ry, rx, rh);
    cr.rectangle(rx + rw, ry, (canvas_w - (rx + rw)).max(0.0), rh);
    let _ = cr.fill();

    // Crisp selection border scaled to ~2 screen pixels regardless of zoom.
    cr.set_source_rgb(0.75, 0.63, 1.0);
    cr.set_line_width((2.0 / zoom.max(0.05)).max(1.0));
    cr.rectangle(rx, ry, rw, rh);
    let _ = cr.stroke();
}

fn fit_zoom(
    surface_width: i32,
    surface_height: i32,
    viewport_width: i32,
    viewport_height: i32,
) -> f64 {
    let scale_x = f64::from(viewport_width.max(1)) / f64::from(surface_width.max(1));
    let scale_y = f64::from(viewport_height.max(1)) / f64::from(surface_height.max(1));
    scale_x.min(scale_y).min(1.0)
}

#[allow(clippy::too_many_arguments)]
fn widget_to_canvas(
    vx: f64,
    vy: f64,
    viewport_w: f64,
    viewport_h: f64,
    surface_w: f64,
    surface_h: f64,
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
) -> CanvasPoint {
    let safe_zoom = zoom.max(1e-6);
    let ox = viewport_w / 2.0 + pan_x;
    let oy = viewport_h / 2.0 + pan_y;
    CanvasPoint::new(
        (vx - ox) / safe_zoom + surface_w / 2.0,
        (vy - oy) / safe_zoom + surface_h / 2.0,
    )
}

#[cfg(test)]
mod tests {
    use super::{fit_zoom, widget_to_canvas};

    #[test]
    fn maps_widget_center_and_offsets_to_canvas_coordinates() {
        let center = widget_to_canvas(400.0, 300.0, 800.0, 600.0, 1000.0, 500.0, 0.5, 0.0, 0.0);
        assert!((center.x - 500.0).abs() < 1e-6);
        assert!((center.y - 250.0).abs() < 1e-6);

        let top_left = widget_to_canvas(150.0, 175.0, 800.0, 600.0, 1000.0, 500.0, 0.5, 0.0, 0.0);
        assert!((top_left.x - 0.0).abs() < 1e-6);
        assert!((top_left.y - 0.0).abs() < 1e-6);

        let panned = widget_to_canvas(450.0, 280.0, 800.0, 600.0, 200.0, 200.0, 1.0, 50.0, -20.0);
        assert!((panned.x - 100.0).abs() < 1e-6);
        assert!((panned.y - 100.0).abs() < 1e-6);
    }

    #[test]
    fn fit_zoom_never_upscales_small_images() {
        assert!((fit_zoom(200, 100, 800, 600) - 1.0).abs() < 1e-6);
        assert!((fit_zoom(1600, 1200, 800, 600) - 0.5).abs() < 1e-6);
    }
}
