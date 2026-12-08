//! Interactive Cairo/GdkPixbuf image annotation and transform editor.
//!
//! Compact single-header layout:
//! - Top bar: `Pan / Crop / Draw / Rotate / Undo / Redo / Reset / Fullscreen / Save… / Done`.
//! - Right vertical Draw rail (shown only while `Draw` is active): custom Cairo
//!   vector icon tools (`Freehand`, `Rect`, `Ellipse`, `Arrow`, `Text`), 2×3
//!   color palette, and compact Stroke & Font steppers. Starts with no draw
//!   tool selected (canvas pans like `Pan` mode) and clicking an active tool
//!   returns to that unfocused state without closing the Draw rail.
//! - Floating bottom overlays over the canvas for Crop confirmation, Text
//!   entry, and subtle dimensions/status feedback.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::cairo::{Context, Filter, ImageSurface, LineCap, LineJoin};
use gtk::gio;
use gtk::prelude::*;
use gtk::{
    AlertDialog, Button, DrawingArea, Entry, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, FileDialog, GestureClick, GestureDrag, Grid, Label, Orientation,
    Overlay, Separator, ToggleButton,
};
use tracing::{info, warn};

use super::edit_model::{
    default_edited_output_path, CanvasPoint, CropRect, EditColor, EditDocument, EditOp,
};
use super::edit_render::{
    apply_operation_in_place, draw_arrow, draw_ellipse, draw_freehand, draw_rect,
    load_original_surface, preferred_fallback_extension, render_operations,
    resolve_writable_format, save_surface_atomic,
};

const MIN_ZOOM_FLOOR: f64 = 0.05;
const MAX_ZOOM: f64 = 16.0;
const MIN_STROKE: i32 = 1;
const MAX_STROKE: i32 = 48;
const MIN_FONT_SIZE: i32 = 10;
const MAX_FONT_SIZE: i32 = 160;

type SavedCallback = Box<dyn Fn(&Path)>;
type ClosedCallback = Box<dyn Fn()>;
type FullscreenCallback = Box<dyn Fn()>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopMode {
    Pan,
    Crop,
    Draw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawTool {
    Freehand,
    Rect,
    Ellipse,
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
    Ellipse {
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
    pan_button: ToggleButton,
    draw_sidebar: gtk::Box,
    crop_pill: gtk::Box,
    text_pill: gtk::Box,
    text_entry: Entry,
    info_pill: gtk::Box,
    dimensions_label: Label,
    status_label: Label,
    undo_button: Button,
    redo_button: Button,
    reset_button: Button,
    fullscreen_button: Button,
    save_button: Button,
    stroke_value_label: Label,
    font_value_label: Label,
    draw_tool_buttons: Vec<(ToggleButton, DrawTool)>,
    syncing_draw_tools: Cell<bool>,
    color_buttons: Vec<(Button, EditColor)>,
    top_mode: Cell<TopMode>,
    draw_tool: Cell<Option<DrawTool>>,
    color: Cell<EditColor>,
    stroke_width: Cell<i32>,
    font_size: Cell<i32>,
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
    on_fullscreen: RefCell<Option<FullscreenCallback>>,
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

        // Single clean top bar replacing the main HeaderBar while editing.
        let top_bar = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .hexpand(true)
            .build();
        top_bar.add_css_class("edit-toolbar");

        let pan_btn = mode_toggle("Pan", "Pan & zoom canvas", None);
        pan_btn.set_active(true);
        let crop_btn = mode_toggle("Crop", "Drag to select crop area", Some(&pan_btn));
        let draw_btn = mode_toggle("Draw", "Toggle drawing & annotation sidebar", Some(&pan_btn));

        let rotate_btn = flat_button("Rotate", "Rotate 90° clockwise");
        let undo_button = flat_button("Undo", "Undo last edit (Ctrl+Z)");
        let redo_button = flat_button("Redo", "Redo edit (Ctrl+Shift+Z)");
        let reset_button = flat_button("Reset", "Discard all edits");

        let spacer = gtk::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let fullscreen_button = flat_button("Fullscreen", "Toggle fullscreen");
        let save_button = Button::with_label("Save…");
        save_button.set_tooltip_text(Some("Save edited image (Ctrl+S)"));
        let done_button = flat_button("Done", "Close image editor (Esc)");

        top_bar.append(&pan_btn);
        top_bar.append(&crop_btn);
        top_bar.append(&draw_btn);
        top_bar.append(&Separator::new(Orientation::Vertical));
        top_bar.append(&rotate_btn);
        top_bar.append(&Separator::new(Orientation::Vertical));
        top_bar.append(&undo_button);
        top_bar.append(&redo_button);
        top_bar.append(&reset_button);
        top_bar.append(&spacer);
        top_bar.append(&fullscreen_button);
        top_bar.append(&save_button);
        top_bar.append(&done_button);

        // Workspace: Canvas overlay on left + collapsible compact Draw rail on right.
        let workspace = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .hexpand(true)
            .vexpand(true)
            .build();

        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.add_css_class("image-canvas");

        let canvas_overlay = Overlay::new();
        canvas_overlay.set_hexpand(true);
        canvas_overlay.set_vexpand(true);
        canvas_overlay.set_child(Some(&area));

        // Floating bottom-center pill for Crop Apply/Cancel.
        let crop_pill = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(14)
            .build();
        crop_pill.add_css_class("edit-floating-pill");
        crop_pill.set_visible(false);
        let apply_crop_btn = Button::with_label("Apply Crop");
        let cancel_crop_btn = flat_button("Cancel", "Clear crop selection");
        crop_pill.append(&apply_crop_btn);
        crop_pill.append(&cancel_crop_btn);
        canvas_overlay.add_overlay(&crop_pill);

        // Floating bottom-center pill for Text tool input.
        let text_pill = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(14)
            .build();
        text_pill.add_css_class("edit-floating-pill");
        text_pill.set_visible(false);
        let text_entry = Entry::new();
        text_entry.set_placeholder_text(Some("Type text, then click image to place…"));
        text_entry.set_width_chars(28);
        text_pill.append(&text_entry);
        canvas_overlay.add_overlay(&text_pill);

        // Subtle bottom-left floating badge for dimensions & status messages.
        let info_pill = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::End)
            .margin_start(12)
            .margin_bottom(12)
            .build();
        info_pill.add_css_class("edit-info-pill");
        let dimensions_label = Label::new(None);
        dimensions_label.add_css_class("edit-meta-label");
        let status_label = Label::new(None);
        status_label.add_css_class("edit-status-label");
        info_pill.append(&dimensions_label);
        info_pill.append(&status_label);
        canvas_overlay.add_overlay(&info_pill);

        // Right vertical Draw sidebar (hidden unless Draw mode is active).
        // Tool buttons are intentionally ungrouped so clicking an active tool
        // returns to an unfocused (Pan-like) state while keeping Draw open.
        let draw_sidebar = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .vexpand(true)
            .build();
        draw_sidebar.add_css_class("edit-draw-sidebar");
        draw_sidebar.set_visible(false);

        let tools_grid = Grid::builder()
            .row_spacing(6)
            .column_spacing(6)
            .halign(gtk::Align::Center)
            .build();

        let freehand_btn =
            icon_tool_toggle(DrawTool::Freehand, "Freehand draw (click again to unselect)");
        let rect_btn = icon_tool_toggle(DrawTool::Rect, "Rectangle (click again to unselect)");
        let ellipse_btn =
            icon_tool_toggle(DrawTool::Ellipse, "Ellipse (click again to unselect)");
        let arrow_btn = icon_tool_toggle(DrawTool::Arrow, "Arrow (click again to unselect)");
        let text_btn = icon_tool_toggle(DrawTool::Text, "Text (click again to unselect)");

        tools_grid.attach(&freehand_btn, 0, 0, 1, 1);
        tools_grid.attach(&rect_btn, 1, 0, 1, 1);
        tools_grid.attach(&ellipse_btn, 0, 1, 1, 1);
        tools_grid.attach(&arrow_btn, 1, 1, 1, 1);
        tools_grid.attach(&text_btn, 0, 2, 2, 1);

        let draw_tool_buttons = vec![
            (freehand_btn, DrawTool::Freehand),
            (rect_btn, DrawTool::Rect),
            (ellipse_btn, DrawTool::Ellipse),
            (arrow_btn, DrawTool::Arrow),
            (text_btn, DrawTool::Text),
        ];

        let color_grid = Grid::builder()
            .row_spacing(6)
            .column_spacing(6)
            .halign(gtk::Align::Center)
            .build();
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
            let col = (index % 2) as i32;
            let row = (index / 2) as i32;
            color_grid.attach(&swatch, col, row, 1, 1);
            color_buttons.push((swatch, color));
        }

        let (stroke_box, stroke_minus, stroke_value_label, stroke_plus) =
            build_compact_stepper("Stroke", "4");
        let (font_box, font_minus, font_value_label, font_plus) =
            build_compact_stepper("Font", "28");

        draw_sidebar.append(&tools_grid);
        draw_sidebar.append(&Separator::new(Orientation::Horizontal));
        draw_sidebar.append(&color_grid);
        draw_sidebar.append(&Separator::new(Orientation::Horizontal));
        draw_sidebar.append(&stroke_box);
        draw_sidebar.append(&font_box);

        workspace.append(&canvas_overlay);
        workspace.append(&draw_sidebar);

        root.append(&top_bar);
        root.append(&workspace);

        let pan_button = pan_btn.clone();
        let inner = Rc::new(ImageEditorInner {
            root,
            area,
            pan_button,
            draw_sidebar,
            crop_pill,
            text_pill,
            text_entry,
            info_pill,
            dimensions_label,
            status_label,
            undo_button,
            redo_button,
            reset_button,
            fullscreen_button,
            save_button,
            stroke_value_label,
            font_value_label,
            draw_tool_buttons,
            syncing_draw_tools: Cell::new(false),
            color_buttons,
            top_mode: Cell::new(TopMode::Pan),
            draw_tool: Cell::new(None),
            color: Cell::new(EditColor::RED),
            stroke_width: Cell::new(4),
            font_size: Cell::new(28),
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
            on_fullscreen: RefCell::new(None),
        });

        inner.install_signals(
            &pan_btn,
            &crop_btn,
            &draw_btn,
            &rotate_btn,
            &apply_crop_btn,
            &cancel_crop_btn,
            &stroke_minus,
            &stroke_plus,
            &font_minus,
            &font_plus,
            &done_button,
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

    pub fn set_on_fullscreen_requested(&self, callback: impl Fn() + 'static) {
        *self.inner.on_fullscreen.borrow_mut() = Some(Box::new(callback));
    }

    pub fn set_fullscreen_active(&self, active: bool) {
        if active {
            self.inner.fullscreen_button.set_label("Exit Fullscreen");
            self.inner
                .fullscreen_button
                .set_tooltip_text(Some("Exit fullscreen (Esc)"));
        } else {
            self.inner.fullscreen_button.set_label("Fullscreen");
            self.inner
                .fullscreen_button
                .set_tooltip_text(Some("Toggle fullscreen"));
        }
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
        draw_btn: &ToggleButton,
        rotate_btn: &Button,
        apply_crop_btn: &Button,
        cancel_crop_btn: &Button,
        stroke_minus: &Button,
        stroke_plus: &Button,
        font_minus: &Button,
        font_plus: &Button,
        done_button: &Button,
    ) {
        for (btn, mode) in [
            (pan_btn, TopMode::Pan),
            (crop_btn, TopMode::Crop),
            (draw_btn, TopMode::Draw),
        ] {
            let weak = Rc::downgrade(self);
            btn.connect_toggled(move |button| {
                if button.is_active() {
                    if let Some(inner) = weak.upgrade() {
                        inner.select_top_mode(mode);
                    }
                }
            });
        }

        for (btn, tool) in &self.draw_tool_buttons {
            let weak = Rc::downgrade(self);
            let target_tool = *tool;
            btn.connect_toggled(move |button| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_draw_tool_toggled(target_tool, button.is_active());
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
        stroke_minus.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.adjust_stroke(-1);
            }
        });
        let weak = Rc::downgrade(self);
        stroke_plus.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.adjust_stroke(1);
            }
        });

        let weak = Rc::downgrade(self);
        font_minus.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.adjust_font_size(-4);
            }
        });
        let weak = Rc::downgrade(self);
        font_plus.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.adjust_font_size(4);
            }
        });

        let weak = Rc::downgrade(self);
        rotate_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.push_op(EditOp::Rotate90Cw);
            }
        });

        let weak = Rc::downgrade(self);
        apply_crop_btn.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.apply_pending_crop();
            }
        });

        let weak = Rc::downgrade(self);
        cancel_crop_btn.connect_clicked(move |_| {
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
        self.fullscreen_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                if let Some(callback) = inner.on_fullscreen.borrow().as_ref() {
                    callback();
                }
            }
        });

        let weak = Rc::downgrade(self);
        self.save_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.open_save_dialog();
            }
        });

        let weak = Rc::downgrade(self);
        done_button.connect_clicked(move |_| {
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
                if inner.top_mode.get() == TopMode::Draw
                    && inner.draw_tool.get() == Some(DrawTool::Text)
                {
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

    fn is_panning_mode(&self) -> bool {
        self.top_mode.get() == TopMode::Pan
            || (self.top_mode.get() == TopMode::Draw && self.draw_tool.get().is_none())
    }

    fn reset_top_mode_to_pan(&self) {
        self.top_mode.set(TopMode::Pan);
        if !self.pan_button.is_active() {
            self.pan_button.set_active(true);
        }
        self.draw_sidebar.set_visible(false);
    }

    fn set_draw_tool_selection(&self, selected: Option<DrawTool>) {
        self.syncing_draw_tools.set(true);
        for (btn, tool) in &self.draw_tool_buttons {
            let should_be_active = selected == Some(*tool);
            if btn.is_active() != should_be_active {
                btn.set_active(should_be_active);
            }
        }
        self.syncing_draw_tools.set(false);
        self.draw_tool.set(selected);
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
        self.set_draw_tool_selection(None);
        self.reset_top_mode_to_pan();
        *self.view.borrow_mut() = ViewTransform::default();

        if let Some(fallback) = preferred_fallback_extension(&path) {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("this format");
            self.status_label
                .set_text(&format!(".{ext} saves as .{fallback}"));
        } else {
            self.status_label.set_text("");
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
        self.set_draw_tool_selection(None);
        self.reset_top_mode_to_pan();
        self.status_label.set_text("");
        self.dimensions_label.set_text("");
        self.crop_pill.set_visible(false);
        self.text_pill.set_visible(false);
    }

    fn select_top_mode(&self, mode: TopMode) {
        self.top_mode.set(mode);
        *self.draft.borrow_mut() = None;
        if mode != TopMode::Crop {
            self.pending_crop.set(None);
        }
        self.draw_sidebar.set_visible(mode == TopMode::Draw);
        self.refresh_controls();
        if mode == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text) {
            self.text_entry.grab_focus();
        }
        self.area.queue_draw();
    }

    fn on_draw_tool_toggled(&self, tool: DrawTool, active: bool) {
        if self.syncing_draw_tools.get() {
            return;
        }
        if active {
            self.set_draw_tool_selection(Some(tool));
        } else if self.draw_tool.get() == Some(tool) {
            self.set_draw_tool_selection(None);
        }
        *self.draft.borrow_mut() = None;
        self.refresh_controls();
        if self.top_mode.get() == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text) {
            self.text_entry.grab_focus();
        }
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

    fn adjust_stroke(&self, delta: i32) {
        let next = (self.stroke_width.get() + delta).clamp(MIN_STROKE, MAX_STROKE);
        self.stroke_width.set(next);
        self.stroke_value_label.set_text(&next.to_string());
    }

    fn adjust_font_size(&self, delta: i32) {
        let next = (self.font_size.get() + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.font_size.set(next);
        self.font_value_label.set_text(&next.to_string());
    }

    fn push_op(&self, op: EditOp) {
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let reset_view = matches!(op, EditOp::Rotate90Cw | EditOp::Crop(_));
        let applied_in_place = if !reset_view {
            let rendered_ref = self.rendered_surface.borrow();
            match rendered_ref.as_ref() {
                Some(surface) => match apply_operation_in_place(surface, &op) {
                    Ok(applied) => applied,
                    Err(error) => {
                        warn!(%error, "Failed to apply edit operation incrementally");
                        self.status_label.set_text(&error);
                        false
                    }
                },
                None => false,
            }
        } else {
            false
        };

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
        if applied_in_place {
            self.refresh_controls();
            self.area.queue_draw();
        } else {
            self.rebuild_rendered_surface();
        }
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
        let (can_undo, can_redo, has_edits, dims) = {
            let doc_ref = self.document.borrow();
            match doc_ref.as_ref() {
                Some(doc) => (
                    doc.can_undo(),
                    doc.can_redo(),
                    doc.has_edits(),
                    Some(doc.current_dimensions()),
                ),
                None => (false, false, false, None),
            }
        };

        self.undo_button.set_sensitive(can_undo);
        self.redo_button.set_sensitive(can_redo);
        self.reset_button.set_sensitive(has_edits);
        self.save_button.set_sensitive(dims.is_some());

        let has_crop = self.top_mode.get() == TopMode::Crop && self.pending_crop.get().is_some();
        self.crop_pill.set_visible(has_crop);

        let show_text_pill =
            self.top_mode.get() == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text);
        self.text_pill.set_visible(show_text_pill);

        if let Some((w, h)) = dims {
            self.dimensions_label.set_text(&format!("{w} × {h}"));
            self.info_pill.set_visible(true);
        } else {
            self.dimensions_label.set_text("");
            self.info_pill.set_visible(false);
        }
    }

    fn apply_pending_crop(&self) {
        if let Some(rect) = self.pending_crop.take() {
            self.push_op(EditOp::Crop(rect));
            self.status_label
                .set_text(&format!("Cropped {} × {}", rect.width, rect.height));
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
            self.status_label.set_text("Type text first, then click");
            self.text_entry.grab_focus();
            return;
        }
        let Some(pos) = self.widget_to_canvas_point(vx, vy) else {
            return;
        };
        let font_size = f64::from(self.font_size.get());
        self.push_op(EditOp::Text {
            position: pos,
            text,
            color: self.color.get(),
            font_size,
        });
        self.status_label.set_text("Text placed");
    }

    fn begin_drag(&self, start_x: f64, start_y: f64) {
        self.drag_origin_widget.set(Some((start_x, start_y)));
        if self.is_panning_mode() {
            let mut view = self.view.borrow_mut();
            view.drag_start_pan = Some((view.pan_x, view.pan_y));
            return;
        }

        match self.top_mode.get() {
            TopMode::Pan => {}
            TopMode::Crop => {
                self.pending_crop.set(None);
                if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                    *self.draft.borrow_mut() = Some(LiveDraft::Crop { start: pt, end: pt });
                    self.refresh_controls();
                    self.area.queue_draw();
                }
            }
            TopMode::Draw => match self.draw_tool.get() {
                None | Some(DrawTool::Text) => {}
                Some(DrawTool::Freehand) => {
                    if let Some(pt) = self.widget_to_canvas_point(start_x, start_y) {
                        *self.draft.borrow_mut() = Some(LiveDraft::Freehand { points: vec![pt] });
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
            },
        }
    }

    fn update_drag(&self, offset_x: f64, offset_y: f64) {
        let Some((sx, sy)) = self.drag_origin_widget.get() else {
            return;
        };
        let cur_x = sx + offset_x;
        let cur_y = sy + offset_y;

        if self.is_panning_mode() {
            let mut view = self.view.borrow_mut();
            if let Some((px, py)) = view.drag_start_pan {
                view.pan_x = px + offset_x;
                view.pan_y = py + offset_y;
                drop(view);
                self.area.queue_draw();
            }
            return;
        }
        if self.top_mode.get() == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text) {
            return;
        }

        let Some(pt) = self.widget_to_canvas_point(cur_x, cur_y) else {
            return;
        };
        if let Some(draft) = self.draft.borrow_mut().as_mut() {
            match draft {
                LiveDraft::Crop { end, .. }
                | LiveDraft::Rect { end, .. }
                | LiveDraft::Ellipse { end, .. }
                | LiveDraft::Arrow { end, .. } => *end = pt,
                LiveDraft::Freehand { points } => {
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
        if self.is_panning_mode() {
            self.view.borrow_mut().drag_start_pan = None;
            self.area.queue_draw();
            return;
        }
        if self.top_mode.get() == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text) {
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
                        LiveDraft::Freehand { points } => points.push(pt),
                    }
                }
            }
        }

        let Some(finished) = self.draft.borrow_mut().take() else {
            return;
        };

        let color = self.color.get();
        let line_width = f64::from(self.stroke_width.get());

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
        let line_width = f64::from(self.stroke_width.get());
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
                if let Some(doc) = self.document.borrow_mut().as_mut() {
                    doc.mark_saved();
                }
                self.refresh_controls();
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

fn build_compact_stepper(title: &str, initial_value: &str) -> (gtk::Box, Button, Label, Button) {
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

fn icon_tool_toggle(tool: DrawTool, tooltip: &str) -> ToggleButton {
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
    cr.set_source_rgb(0.32, 0.78, 0.98);
    cr.set_line_width((2.0 / zoom.max(0.05)).max(1.0));
    cr.rectangle(rx, ry, rw, rh);
    let _ = cr.stroke();
}

fn mode_toggle(label: &str, tooltip: &str, group: Option<&ToggleButton>) -> ToggleButton {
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
