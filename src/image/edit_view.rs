//! Interactive Cairo/GdkPixbuf image annotation and transform editor.
//!
//! Operates non-destructively over a full-resolution original `ImageSurface`
//! using [`EditDocument`]. Supports Rotate, Flip H/V, interactive Crop,
//! aspect-locked Resize, Freehand, Rectangle, Arrow, Text, Undo/Redo/Reset,
//! pointer-centered zoom, and safe atomic Save with overwrite confirmation.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::cairo::{Context, Filter, ImageSurface};
use gtk::gio;
use gtk::prelude::*;
use gtk::{
    AlertDialog, Button, CheckButton, DrawingArea, Entry, EventControllerMotion,
    EventControllerScroll, EventControllerScrollFlags, FileDialog, GestureClick, GestureDrag,
    Label, MenuButton, Orientation, Popover, Separator, SpinButton, ToggleButton,
};
use tracing::{info, warn};

use super::edit_model::{
    aspect_locked_height, aspect_locked_width, default_edited_output_path, CanvasPoint, CropRect,
    EditColor, EditDocument, EditOp, MAX_RESIZE_DIMENSION, MIN_IMAGE_DIMENSION,
};
use super::edit_render::{
    draw_arrow, draw_freehand, draw_rect, load_original_surface, preferred_fallback_extension,
    render_operations, resolve_writable_format, save_surface_atomic,
};

const MIN_ZOOM_FLOOR: f64 = 0.05;
const MAX_ZOOM: f64 = 16.0;

type SavedCallback = Box<dyn Fn(&Path)>;
type ClosedCallback = Box<dyn Fn()>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditTool {
    Pan,
    Crop,
    Freehand,
    Rect,
    Arrow,
    Text,
}

#[derive(Debug, Clone)]
enum LiveDraft {
    Crop {
        start: CanvasPoint,
        end: CanvasPoint,
    },
    Rect {
        start: CanvasPoint,
        end: CanvasPoint,
    },
    Arrow {
        start: CanvasPoint,
        end: CanvasPoint,
    },
    Freehand {
        points: Vec<CanvasPoint>,
    },
}

struct ViewTransform {
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    pointer_pos: Option<(f64, f64)>,
    drag_start_pan: Option<(f64, f64)>,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self {
            zoom: 0.0,
            pan_x: 0.0,
            pan_y: 0.0,
            pointer_pos: None,
            drag_start_pan: None,
        }
    }
}

struct ImageEditorInner {
    root: gtk::Box,
    area: DrawingArea,
    dimensions_label: Label,
    status_label: Label,
    undo_button: Button,
    redo_button: Button,
    reset_button: Button,
    save_button: Button,
    apply_crop_button: Button,
    cancel_crop_button: Button,
    text_entry: Entry,
    stroke_spin: SpinButton,
    font_spin: SpinButton,
    resize_popover: Popover,
    resize_width_spin: SpinButton,
    resize_height_spin: SpinButton,
    resize_aspect_check: CheckButton,
    syncing_resize_spins: Cell<bool>,
    color_buttons: Vec<(Button, EditColor)>,
    tool: Cell<EditTool>,
    color: Cell<EditColor>,
    source_path: RefCell<Option<PathBuf>>,
    original_surface: RefCell<Option<ImageSurface>>,
    rendered_surface: RefCell<Option<ImageSurface>>,
    document: RefCell<Option<EditDocument>>,
    pending_crop: Cell<Option<CropRect>>,
    draft: RefCell<Option<LiveDraft>>,
    drag_origin_widget: Cell<Option<(f64, f64)>>,
    view: RefCell<ViewTransform>,
    on_saved: RefCell<Option<SavedCallback>>,
    on_closed: RefCell<Option<ClosedCallback>>,
}

/// Interactive non-destructive image editor widget.
#[derive(Clone)]
pub struct ImageEditor {
    inner: Rc<ImageEditorInner>,
}

impl ImageEditor {
    pub fn new() -> Self {
        let root = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();
        root.add_css_class("image-editor");

        // Primary toolbar: tools, transforms, history, save/close.
        let tool_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .hexpand(true)
            .build();
        tool_row.add_css_class("edit-toolbar");

        let pan_btn = tool_toggle("Pan", "Pan & zoom canvas", None);
        pan_btn.set_active(true);
        let crop_btn = tool_toggle("Crop", "Drag to select crop area", Some(&pan_btn));
        let freehand_btn = tool_toggle("Draw", "Freehand drawing", Some(&pan_btn));
        let rect_btn = tool_toggle("Rect", "Draw rectangle", Some(&pan_btn));
        let arrow_btn = tool_toggle("Arrow", "Draw arrow", Some(&pan_btn));
        let text_btn = tool_toggle("Text", "Click image to place text", Some(&pan_btn));

        let rotate_btn = flat_button("Rotate", "Rotate 90° clockwise");
        let flip_h_btn = flat_button("Flip H", "Flip horizontally");
        let flip_v_btn = flat_button("Flip V", "Flip vertically");

        let (resize_button, resize_popover, resize_width_spin, resize_height_spin, resize_aspect_check, apply_resize_btn) =
            build_resize_popover();

        let undo_button = flat_button("Undo", "Undo last edit (Ctrl+Z)");
        let redo_button = flat_button("Redo", "Redo edit (Ctrl+Shift+Z)");
        let reset_button = flat_button("Reset", "Discard all edits");

        let spacer = gtk::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let save_button = Button::with_label("Save…");
        save_button.set_tooltip_text(Some("Save edited image (Ctrl+S)"));
        let close_button = flat_button("Done", "Close image editor (Esc)");

        tool_row.append(&pan_btn);
        tool_row.append(&crop_btn);
        tool_row.append(&freehand_btn);
        tool_row.append(&rect_btn);
        tool_row.append(&arrow_btn);
        tool_row.append(&text_btn);
        tool_row.append(&Separator::new(Orientation::Vertical));
        tool_row.append(&rotate_btn);
        tool_row.append(&flip_h_btn);
        tool_row.append(&flip_v_btn);
        tool_row.append(&resize_button);
        tool_row.append(&Separator::new(Orientation::Vertical));
        tool_row.append(&undo_button);
        tool_row.append(&redo_button);
        tool_row.append(&reset_button);
        tool_row.append(&spacer);
        tool_row.append(&save_button);
        tool_row.append(&close_button);

        // Secondary options bar: colors, stroke/font size, text input, crop confirm, dimensions.
        let options_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        options_row.add_css_class("edit-options-bar");

        let palette: [(&str, &str, EditColor); 6] = [
            ("edit-swatch-red", "Red", EditColor::RED),
            ("edit-swatch-amber", "Amber", EditColor::AMBER),
            ("edit-swatch-green", "Green", EditColor::GREEN),
            ("edit-swatch-blue", "Blue", EditColor::BLUE),
            ("edit-swatch-white", "White", EditColor::WHITE),
            ("edit-swatch-black", "Black", EditColor::BLACK),
        ];
        let mut color_buttons = Vec::with_capacity(palette.len());
        for (index, (css_class, tooltip, color)) in palette.into_iter().enumerate() {
            let swatch = Button::new();
            swatch.set_tooltip_text(Some(tooltip));
            swatch.add_css_class("edit-swatch");
            swatch.add_css_class(css_class);
            if index == 0 {
                swatch.add_css_class("is-selected");
            }
            options_row.append(&swatch);
            color_buttons.push((swatch, color));
        }

        let stroke_label = Label::new(Some("Stroke:"));
        stroke_label.add_css_class("edit-meta-label");
        let stroke_spin = SpinButton::with_range(1.0, 48.0, 1.0);
        stroke_spin.set_digits(0);
        stroke_spin.set_value(4.0);
        stroke_spin.set_tooltip_text(Some("Line width in image pixels"));

        let font_label = Label::new(Some("Font:"));
        font_label.add_css_class("edit-meta-label");
        let font_spin = SpinButton::with_range(10.0, 160.0, 2.0);
        font_spin.set_digits(0);
        font_spin.set_value(28.0);
        font_spin.set_tooltip_text(Some("Text font size in image pixels"));

        let text_entry = Entry::new();
        text_entry.set_placeholder_text(Some("Type text, then click image to place…"));
        text_entry.set_width_chars(24);
        text_entry.set_visible(false);

        let apply_crop_button = Button::with_label("Apply Crop");
        apply_crop_button.set_visible(false);
        let cancel_crop_button = flat_button("Cancel Crop", "Clear crop selection");
        cancel_crop_button.set_visible(false);

        let options_spacer = gtk::Box::new(Orientation::Horizontal, 0);
        options_spacer.set_hexpand(true);

        let dimensions_label = Label::new(None);
        dimensions_label.add_css_class("edit-meta-label");
        let status_label = Label::new(None);
        status_label.add_css_class("edit-status-label");

        options_row.append(&Separator::new(Orientation::Vertical));
        options_row.append(&stroke_label);
        options_row.append(&stroke_spin);
        options_row.append(&font_label);
        options_row.append(&font_spin);
        options_row.append(&text_entry);
        options_row.append(&apply_crop_button);
        options_row.append(&cancel_crop_button);
        options_row.append(&options_spacer);
        options_row.append(&status_label);
        options_row.append(&dimensions_label);

        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.add_css_class("image-canvas");

        root.append(&tool_row);
        root.append(&options_row);
        root.append(&area);

        let inner = Rc::new(ImageEditorInner {
            root,
            area,
            dimensions_label,
            status_label,
            undo_button,
            redo_button,
            reset_button,
            save_button,
            apply_crop_button,
            cancel_crop_button,
            text_entry,
            stroke_spin,
            font_spin,
            resize_popover,
            resize_width_spin,
            resize_height_spin,
            resize_aspect_check,
            syncing_resize_spins: Cell::new(false),
            color_buttons,
            tool: Cell::new(EditTool::Pan),
            color: Cell::new(EditColor::RED),
            source_path: RefCell::new(None),
            original_surface: RefCell::new(None),
            rendered_surface: RefCell::new(None),
            document: RefCell::new(None),
            pending_crop: Cell::new(None),
            draft: RefCell::new(None),
            drag_origin_widget: Cell::new(None),
            view: RefCell::new(ViewTransform::default()),
            on_saved: RefCell::new(None),
            on_closed: RefCell::new(None),
        });

        inner.install_signals(
            &pan_btn,
            &crop_btn,
            &freehand_btn,
            &rect_btn,
            &arrow_btn,
            &text_btn,
            &rotate_btn,
            &flip_h_btn,
            &flip_v_btn,
            &apply_resize_btn,
            &close_button,
        );
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub fn set_on_saved(&self, callback: impl Fn(&Path) + 'static) {
        *self.inner.on_saved.borrow_mut() = Some(Box::new(callback));
    }

    pub fn set_on_closed(&self, callback: impl Fn() + 'static) {
        *self.inner.on_closed.borrow_mut() = Some(Box::new(callback));
    }

    pub fn open(&self, path: PathBuf) -> Result<(), String> {
        self.inner.open(path)
    }

    pub fn close_and_clear(&self) {
        self.inner.clear_state();
    }

    pub fn is_dirty(&self) -> bool {
        self.inner
            .document
            .borrow()
            .as_ref()
            .is_some_and(EditDocument::is_dirty)
    }

    pub fn is_popover_open(&self) -> bool {
        self.inner.resize_popover.is_visible()
    }

    pub fn undo(&self) {
        self.inner.undo();
    }

    pub fn redo(&self) {
        self.inner.redo();
    }

    pub fn open_save_dialog(&self) {
        self.inner.open_save_dialog();
    }

    pub fn request_close(&self) {
        self.inner.request_close();
    }
}

impl Default for ImageEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageEditorInner {
    #[allow(clippy::too_many_arguments)]
    fn install_signals(
        self: &Rc<Self>,
        pan_btn: &ToggleButton,
        crop_btn: &ToggleButton,
        freehand_btn: &ToggleButton,
        rect_btn: &ToggleButton,
        arrow_btn: &ToggleButton,
        text_btn: &ToggleButton,
        rotate_btn: &Button,
        flip_h_btn: &Button,
        flip_v_btn: &Button,
        apply_resize_btn: &Button,
        close_button: &Button,
    ) {
        for (btn, tool) in [
            (pan_btn, EditTool::Pan),
            (crop_btn, EditTool::Crop),
            (freehand_btn, EditTool::Freehand),
            (rect_btn, EditTool::Rect),
            (arrow_btn, EditTool::Arrow),
            (text_btn, EditTool::Text),
        ] {
            let weak = Rc::downgrade(self);
            btn.connect_toggled(move |button| {
                if button.is_active() {
                    if let Some(inner) = weak.upgrade() {
                        inner.select_tool(tool);
                    }
                }
            });
        }

        for (index, (btn, color)) in self.color_buttons.iter().enumerate() {
            let weak = Rc::downgrade(self);
            let chosen_color = *color;
            btn.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.select_color(index, chosen_color);
                }
            });
        }

        let weak = Rc::downgrade(self);
        rotate_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.push_op(EditOp::Rotate90Cw);
            }
        });

        let weak = Rc::downgrade(self);
        flip_h_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.push_op(EditOp::FlipHorizontal);
            }
        });

        let weak = Rc::downgrade(self);
        flip_v_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.push_op(EditOp::FlipVertical);
            }
        });

        let weak = Rc::downgrade(self);
        self.resize_popover.connect_show(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.sync_resize_popover();
            }
        });

        let weak = Rc::downgrade(self);
        self.resize_width_spin.connect_value_changed(move |spin| {
            if let Some(inner) = weak.upgrade() {
                inner.on_resize_width_changed(spin.value_as_int());
            }
        });

        let weak = Rc::downgrade(self);
        self.resize_height_spin.connect_value_changed(move |spin| {
            if let Some(inner) = weak.upgrade() {
                inner.on_resize_height_changed(spin.value_as_int());
            }
        });

        let weak = Rc::downgrade(self);
        apply_resize_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.apply_resize();
            }
        });

        let weak = Rc::downgrade(self);
        self.apply_crop_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.apply_pending_crop();
            }
        });

        let weak = Rc::downgrade(self);
        self.cancel_crop_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.clear_pending_crop();
            }
        });

        let weak = Rc::downgrade(self);
        self.undo_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.undo();
            }
        });

        let weak = Rc::downgrade(self);
        self.redo_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.redo();
            }
        });

        let weak = Rc::downgrade(self);
        self.reset_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.reset();
            }
        });

        let weak = Rc::downgrade(self);
        self.save_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.open_save_dialog();
            }
        });

        let weak = Rc::downgrade(self);
        close_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.request_close();
            }
        });

        let weak = Rc::downgrade(self);
        self.area
            .set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = weak.upgrade() {
                    inner.draw(cr, width, height);
                }
            });

        self.install_canvas_controllers();
    }

    fn install_canvas_controllers(self: &Rc<Self>) {
        let motion = EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_ctrl, x, y| {
            if let Some(inner) = weak.upgrade() {
                inner.view.borrow_mut().pointer_pos = Some((x, y));
            }
        });
        let weak_leave = Rc::downgrade(self);
        motion.connect_leave(move |_ctrl| {
            if let Some(inner) = weak_leave.upgrade() {
                inner.view.borrow_mut().pointer_pos = None;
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

        let click = GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        let weak = Rc::downgrade(self);
        click.connect_released(move |_gesture, _n_press, x, y| {
            if let Some(inner) = weak.upgrade() {
                if inner.tool.get() == EditTool::Text {
                    inner.place_text_at_widget(x, y);
                }
            }
        });
        self.area.add_controller(click);

        let drag = GestureDrag::new();
        drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        let weak_begin = Rc::downgrade(self);
        drag.connect_drag_begin(move |_gesture, start_x, start_y| {
            if let Some(inner) = weak_begin.upgrade() {
                inner.begin_drag(start_x, start_y);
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
        self.area.add_controller(drag);
    }

    fn open(&self, path: PathBuf) -> Result<(), String> {
        let original = load_original_surface(&path)?;
        let width = original.width();
        let height = original.height();
        let doc = EditDocument::new(width, height);
        let rendered = render_operations(&original, doc.ops())?;

        *self.source_path.borrow_mut() = Some(path.clone());
        *self.original_surface.borrow_mut() = Some(original);
        *self.rendered_surface.borrow_mut() = Some(rendered);
        *self.document.borrow_mut() = Some(doc);
        *self.draft.borrow_mut() = None;
        self.pending_crop.set(None);
        self.drag_origin_widget.set(None);
        *self.view.borrow_mut() = ViewTransform::default();

        if let Some(fallback) = preferred_fallback_extension(&path) {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("this format");
            self.status_label.set_text(&format!(
                "Note: .{ext} cannot be saved directly here; default export is .{fallback}."
            ));
        } else {
            self.status_label.set_text("Original untouched until Save.");
        }

        self.refresh_controls();
        self.area.queue_draw();
        Ok(())
    }

    fn clear_state(&self) {
        *self.source_path.borrow_mut() = None;
        *self.original_surface.borrow_mut() = None;
        *self.rendered_surface.borrow_mut() = None;
        *self.document.borrow_mut() = None;
        *self.draft.borrow_mut() = None;
        self.pending_crop.set(None);
        self.drag_origin_widget.set(None);
        self.status_label.set_text("");
        self.dimensions_label.set_text("");
    }

    fn select_tool(&self, tool: EditTool) {
        self.tool.set(tool);
        *self.draft.borrow_mut() = None;
        if tool != EditTool::Crop {
            self.pending_crop.set(None);
        }
        self.text_entry.set_visible(tool == EditTool::Text);
        if tool == EditTool::Text {
            self.text_entry.grab_focus();
        }
        self.refresh_controls();
        self.area.queue_draw();
    }

    fn select_color(&self, selected_index: usize, color: EditColor) {
        self.color.set(color);
        for (index, (btn, _)) in self.color_buttons.iter().enumerate() {
            if index == selected_index {
                btn.add_css_class("is-selected");
            } else {
                btn.remove_css_class("is-selected");
            }
        }
    }

    fn push_op(&self, op: EditOp) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let reset_view = matches!(
            op,
            EditOp::Rotate90Cw | EditOp::Crop(_) | EditOp::Resize { .. }
        );
        if let Some(doc) = self.document.borrow_mut().as_mut() {
            doc.push(op);
        }
        if reset_view {
            let pointer_pos = self.view.borrow().pointer_pos;
            *self.view.borrow_mut() = ViewTransform {
                pointer_pos,
                ..ViewTransform::default()
            };
        }
        self.rebuild_rendered_surface();
    }

    fn undo(&self) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let changed = self
            .document
            .borrow_mut()
            .as_mut()
            .is_some_and(EditDocument::undo);
        if changed {
            self.rebuild_rendered_surface();
        }
    }

    fn redo(&self) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let changed = self
            .document
            .borrow_mut()
            .as_mut()
            .is_some_and(EditDocument::redo);
        if changed {
            self.rebuild_rendered_surface();
        }
    }

    fn reset(&self) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        if let Some(doc) = self.document.borrow_mut().as_mut() {
            doc.reset();
        }
        *self.view.borrow_mut() = ViewTransform::default();
        self.rebuild_rendered_surface();
    }

    fn rebuild_rendered_surface(&self) {
        let result = {
            let orig_ref = self.original_surface.borrow();
            let doc_ref = self.document.borrow();
            match (orig_ref.as_ref(), doc_ref.as_ref()) {
                (Some(orig), Some(doc)) => Some(render_operations(orig, doc.ops())),
                _ => None,
            }
        };

        if let Some(outcome) = result {
            match outcome {
                Ok(surface) => {
                    *self.rendered_surface.borrow_mut() = Some(surface);
                }
                Err(error) => {
                    warn!(%error, "Failed to render edit operations");
                    self.status_label.set_text(&error);
                }
            }
        }
        self.refresh_controls();
        self.area.queue_draw();
    }

    fn refresh_controls(&self) {
        let (can_undo, can_redo, is_dirty, dims) = {
            let doc_ref = self.document.borrow();
            match doc_ref.as_ref() {
                Some(doc) => (
                    doc.can_undo(),
                    doc.can_redo(),
                    doc.is_dirty(),
                    Some(doc.current_dimensions()),
                ),
                None => (false, false, false, None),
            }
        };

        self.undo_button.set_sensitive(can_undo);
        self.redo_button.set_sensitive(can_redo);
        self.reset_button.set_sensitive(is_dirty);
        self.save_button.set_sensitive(dims.is_some());

        let has_crop = self.pending_crop.get().is_some();
        self.apply_crop_button.set_visible(has_crop);
        self.cancel_crop_button.set_visible(has_crop);

        if let Some((w, h)) = dims {
            self.dimensions_label.set_text(&format!("{w} × {h}"));
        } else {
            self.dimensions_label.set_text("");
        }
    }

    fn sync_resize_popover(&self) {
        let Some((w, h)) = self
            .document
            .borrow()
            .as_ref()
            .map(EditDocument::current_dimensions)
        else {
            return;
        };
        self.syncing_resize_spins.set(true);
        self.resize_width_spin.set_value(f64::from(w));
        self.resize_height_spin.set_value(f64::from(h));
        self.syncing_resize_spins.set(false);
    }

    fn on_resize_width_changed(&self, new_width: i32) {
        if self.syncing_resize_spins.get() || !self.resize_aspect_check.is_active() {
            return;
        }
        let Some((w, h)) = self
            .document
            .borrow()
            .as_ref()
            .map(EditDocument::current_dimensions)
        else {
            return;
        };
        let locked_h = aspect_locked_height(w, h, new_width);
        self.syncing_resize_spins.set(true);
        self.resize_height_spin.set_value(f64::from(locked_h));
        self.syncing_resize_spins.set(false);
    }

    fn on_resize_height_changed(&self, new_height: i32) {
        if self.syncing_resize_spins.get() || !self.resize_aspect_check.is_active() {
            return;
        }
        let Some((w, h)) = self
            .document
            .borrow()
            .as_ref()
            .map(EditDocument::current_dimensions)
        else {
            return;
        };
        let locked_w = aspect_locked_width(w, h, new_height);
        self.syncing_resize_spins.set(true);
        self.resize_width_spin.set_value(f64::from(locked_w));
        self.syncing_resize_spins.set(false);
    }

    fn apply_resize(&self) {
        let width = self
            .resize_width_spin
            .value_as_int()
            .clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION);
        let height = self
            .resize_height_spin
            .value_as_int()
            .clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION);
        self.resize_popover.popdown();
        self.push_op(EditOp::Resize { width, height });
        self.status_label
            .set_text(&format!("Resized to {width} × {height}."));
    }

    fn apply_pending_crop(&self) {
        if let Some(rect) = self.pending_crop.take() {
            self.push_op(EditOp::Crop(rect));
            self.status_label
                .set_text(&format!("Cropped to {} × {}.", rect.width, rect.height));
        }
    }

    fn clear_pending_crop(&self) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        self.refresh_controls();
        self.area.queue_draw();
    }

    fn place_text_at_widget(&self, vx: f64, vy: f64) {
        let text = self.text_entry.text().trim().to_string();
        if text.is_empty() {
            self.status_label
                .set_text("Type text in the box first, then click the image.");
            self.text_entry.grab_focus();
            return;
        }
        let Some(pos) = self.widget_to_canvas_point(vx, vy) else {
            return;
        };
        let font_size = self.font_spin.value();
        self.push_op(EditOp::Text {
            position: pos,
            text,
            color: self.color.get(),
            font_size,
        });
        self.status_label.set_text("Text placed.");
    }

    fn begin_drag(&self, start_x: f64, start_y: f64) {
        self.drag_origin_widget.set(Some((start_x, start_y)));
        match self.tool.get() {
            EditTool::Pan => {
                let mut view = self.view.borrow_mut();
                view.drag_start_pan = Some((view.pan_x, view.pan_y));
            }
            EditTool::Text => {}
            EditTool::Crop => {
                self.pending_crop.set(None);
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Crop { start: pt, end: pt });
                    self.refresh_controls();
                    self.area.queue_draw();
                }
            }
            EditTool::Rect => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Rect { start: pt, end: pt });
                    self.area.queue_draw();
                }
            }
            EditTool::Arrow => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Arrow { start: pt, end: pt });
                    self.area.queue_draw();
                }
            }
            EditTool::Freehand => {
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Freehand { points: vec![pt] });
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

        match self.tool.get() {
            EditTool::Pan => {
                let mut view = self.view.borrow_mut();
                if let Some((px, py)) = view.drag_start_pan {
                    view.pan_x = px + offset_x;
                    view.pan_y = py + offset_y;
                    drop(view);
                    self.area.queue_draw();
                }
            }
            EditTool::Text => {}
            _ => {
                let Some(pt) = self.widget_to_canvas_point(cur_x, cur_y) else {
                    return;
                };
                if let Some(draft) = self.draft.borrow_mut().as_mut() {
                    match draft {
                        LiveDraft::Crop { end, .. }
                        | LiveDraft::Rect { end, .. }
                        | LiveDraft::Arrow { end, .. } => *end = pt,
                        LiveDraft::Freehand { points } => {
                            let far_enough = points.last().is_none_or(|last| {
                                (pt.x - last.x).hypot(pt.y - last.y) >= 1.5
                            });
                            if far_enough {
                                points.push(pt);
                            }
                        }
                    }
                }
                self.area.queue_draw();
            }
        }
    }

    fn end_drag(&self, offset_x: f64, offset_y: f64) {
        let origin = self.drag_origin_widget.take();
        if self.tool.get() == EditTool::Pan {
            self.view.borrow_mut().drag_start_pan = None;
            self.area.queue_draw();
            return;
        }
        if self.tool.get() == EditTool::Text {
            return;
        }

        if let Some((sx, sy)) = origin {
            if let Some(pt) = self.widget_to_canvas_point(sx + offset_x, sy + offset_y) {
                if let Some(draft) = self.draft.borrow_mut().as_mut() {
                    match draft {
                        LiveDraft::Crop { end, .. }
                        | LiveDraft::Rect { end, .. }
                        | LiveDraft::Arrow { end, .. } => *end = pt,
                        LiveDraft::Freehand { points } => points.push(pt),
                    }
                }
            }
        }

        let Some(finished) = self.draft.borrow_mut().take() else {
            return;
        };

        let color = self.color.get();
        let line_width = self.stroke_spin.value();

        match finished {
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
                        self.status_label.set_text(&format!(
                            "Crop selected: {} × {} — click Apply Crop.",
                            r.width, r.height
                        ));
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
                        points,
                        color,
                        line_width,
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

    fn widget_to_canvas_point(&self, vx: f64, vy: f64) -> Option<CanvasPoint> {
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
        Some(widget_to_canvas(
            vx,
            vy,
            f64::from(vw),
            f64::from(vh),
            f64::from(sw),
            f64::from(sh),
            zoom,
            view.pan_x,
            view.pan_y,
        ))
    }

    fn draw(&self, cr: &Context, viewport_width: i32, viewport_height: i32) {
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

        cr.save().ok();
        cr.translate(cx, cy);
        cr.scale(zoom, zoom);
        cr.translate(-f64::from(sw) / 2.0, -f64::from(sh) / 2.0);

        if cr.set_source_surface(surface, 0.0, 0.0).is_ok() {
            let filter = if view.drag_start_pan.is_some() {
                Filter::Bilinear
            } else {
                Filter::Good
            };
            cr.source().set_filter(filter);
            let _ = cr.paint();
        }

        // Draw live annotation draft or pending crop overlay in canvas coordinates.
        let color = self.color.get();
        let line_width = self.stroke_spin.value();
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
                LiveDraft::Arrow { start, end } => {
                    let _ = draw_arrow(cr, start.x, start.y, end.x, end.y, color, line_width);
                }
                LiveDraft::Freehand { points } => {
                    let _ = draw_freehand(cr, points, color, line_width);
                }
            }
        } else if let Some(rect) = self.pending_crop.get() {
            draw_crop_overlay(cr, rect, f64::from(sw), f64::from(sh), zoom);
        }

        cr.restore().ok();
    }

    fn open_save_dialog(self: &Rc<Self>) {
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };

        let fallback = preferred_fallback_extension(&source);
        let default_path = default_edited_output_path(&source, fallback.as_deref());
        let default_name = default_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "edited.png".to_string());

        let dialog = FileDialog::builder()
            .title("Save edited image")
            .initial_name(&default_name)
            .build();
        if let Some(parent) = source.parent().filter(|p| !p.as_os_str().is_empty()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(parent)));
        }

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        dialog.save(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |result| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(file) => match file.path() {
                        Some(destination) => inner.confirm_and_save(destination),
                        None => inner
                            .status_label
                            .set_text("Only local destination files are supported."),
                    },
                    Err(error) => info!(%error, "Save edited image dialog cancelled or failed"),
                }
            },
        );
    }

    fn confirm_and_save(self: &Rc<Self>, destination: PathBuf) {
        if let Err(error) = resolve_writable_format(&destination) {
            self.status_label.set_text(&error);
            return;
        }

        if fs::symlink_metadata(&destination).is_ok() {
            let file_name = destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| destination.display().to_string());
            let alert = AlertDialog::builder()
                .message("Overwrite existing file?")
                .detail(format!(
                    "\"{file_name}\" already exists. Replacing it cannot be undone."
                ))
                .modal(true)
                .cancel_button(0)
                .default_button(0)
                .build();
            alert.set_buttons(&["Cancel", "Overwrite"]);

            let parent_window = self
                .root
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok());
            let weak = Rc::downgrade(self);
            alert.choose(
                parent_window.as_ref(),
                None::<&gio::Cancellable>,
                move |choice| {
                    if matches!(choice, Ok(1)) {
                        if let Some(inner) = weak.upgrade() {
                            inner.perform_save(destination, true);
                        }
                    }
                },
            );
        } else {
            self.perform_save(destination, false);
        }
    }

    fn perform_save(&self, destination: PathBuf, allow_overwrite: bool) {
        let save_result = {
            let mut surface_ref = self.rendered_surface.borrow_mut();
            match surface_ref.as_mut() {
                Some(surface) => save_surface_atomic(surface, &destination, allow_overwrite),
                None => Err("No image is loaded to save.".to_string()),
            }
        };

        match save_result {
            Ok(()) => {
                let name = destination
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.status_label.set_text(&format!("Saved: {name}"));
                if let Some(callback) = self.on_saved.borrow().as_ref() {
                    callback(&destination);
                }
            }
            Err(error) => {
                warn!(%error, "Could not save edited image");
                self.status_label.set_text(&error);
            }
        }
    }

    fn request_close(self: &Rc<Self>) {
        let dirty = self
            .document
            .borrow()
            .as_ref()
            .is_some_and(EditDocument::is_dirty);
        if !dirty {
            self.finish_close();
            return;
        }

        let alert = AlertDialog::builder()
            .message("Discard unsaved edits?")
            .detail("Closing the editor will discard changes that have not been saved.")
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        alert.set_buttons(&["Keep Editing", "Discard"]);

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        alert.choose(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |choice| {
                if matches!(choice, Ok(1)) {
                    if let Some(inner) = weak.upgrade() {
                        inner.finish_close();
                    }
                }
            },
        );
    }

    fn finish_close(&self) {
        self.clear_state();
        if let Some(callback) = self.on_closed.borrow().as_ref() {
            callback();
        }
    }
}

fn build_resize_popover() -> (MenuButton, Popover, SpinButton, SpinButton, CheckButton, Button) {
    let box_container = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(10)
        .margin_end(10)
        .build();

    let w_row = gtk::Box::new(Orientation::Horizontal, 8);
    let w_label = Label::new(Some("Width:"));
    w_label.set_width_chars(7);
    w_label.set_halign(gtk::Align::Start);
    let width_spin = SpinButton::with_range(
        f64::from(MIN_IMAGE_DIMENSION),
        f64::from(MAX_RESIZE_DIMENSION),
        10.0,
    );
    width_spin.set_digits(0);
    w_row.append(&w_label);
    w_row.append(&width_spin);

    let h_row = gtk::Box::new(Orientation::Horizontal, 8);
    let h_label = Label::new(Some("Height:"));
    h_label.set_width_chars(7);
    h_label.set_halign(gtk::Align::Start);
    let height_spin = SpinButton::with_range(
        f64::from(MIN_IMAGE_DIMENSION),
        f64::from(MAX_RESIZE_DIMENSION),
        10.0,
    );
    height_spin.set_digits(0);
    h_row.append(&h_label);
    h_row.append(&height_spin);

    let aspect_check = CheckButton::with_label("Keep aspect ratio");
    aspect_check.set_active(true);

    let apply_btn = Button::with_label("Apply Resize");

    box_container.append(&w_row);
    box_container.append(&h_row);
    box_container.append(&aspect_check);
    box_container.append(&apply_btn);

    let popover = Popover::builder().child(&box_container).build();
    let button = MenuButton::builder()
        .label("Resize")
        .tooltip_text("Resize image dimensions")
        .popover(&popover)
        .build();
    button.add_css_class("flat");

    (button, popover, width_spin, height_spin, aspect_check, apply_btn)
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
    cr.set_source_rgb(0.32, 0.78, 0.98);
    cr.set_line_width((2.0 / zoom.max(0.05)).max(1.0));
    cr.rectangle(rx, ry, rw, rh);
    let _ = cr.stroke();
}

fn tool_toggle(label: &str, tooltip: &str, group: Option<&ToggleButton>) -> ToggleButton {
    let button = ToggleButton::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    if let Some(group) = group {
        button.set_group(Some(group));
    }
    button
}

fn flat_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn fit_zoom(surface_width: i32, surface_height: i32, viewport_width: i32, viewport_height: i32) -> f64 {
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
