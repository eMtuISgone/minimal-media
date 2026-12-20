//! Interactive Cairo/GdkPixbuf image annotation and transform editor.
//!
//! Compact single-header layout:
//! - Top bar: `Done / Save… / Fullscreen` on the left; `Undo / Redo / Reset` +
//!   `Rotate` + `Pan / Crop / Draw` on the right.
//! - Right vertical Draw rail (shown only while `Draw` is active): custom Cairo
//!   vector icon tools (`Freehand`, `Rect`, `Ellipse`, `Arrow`, `Text`,
//!   `Eyedropper`, `Eraser`), 2×3 quick color palette, 2D HSV custom color picker
//!   popover, and contextual stroke and text size controls. Starts with no draw tool
//!   selected (objects and canvas are draggable) and clicking an active tool returns
//!   to that unfocused state without closing the Draw rail.
//! - Floating bottom overlays over the canvas for Crop confirmation, dimensions and
//!   status feedback. Text opens at the clicked canvas location.

mod brushes;
mod canvas;
mod color_picker;
mod insert;
mod save;
mod selection;
mod size_control;
mod text;
mod widgets;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::cairo::ImageSurface;
use gtk::prelude::*;
use gtk::{Button, DrawingArea, Grid, Label, Orientation, Overlay, Separator, ToggleButton};
use tracing::warn;

use super::edit_model::{CanvasPoint, CropRect, EditColor, EditDocument, EditOp};
use super::edit_render::{
    apply_next_operation, load_original_surface, preferred_fallback_extension, render_operations,
};
use color_picker::ColorPicker;
use size_control::{SizeControl, SizeKind};
use widgets::{
    flat_button, icon_tool_toggle, mode_toggle, top_bar_fullscreen_button, top_bar_icon_button,
    TopBarIcon,
};

type SavedCallback = Box<dyn Fn(&Path)>;
type ClosedCallback = Box<dyn Fn()>;
type FullscreenCallback = Box<dyn Fn()>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TopMode {
    Pan,
    Crop,
    Draw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DrawTool {
    Freehand,
    Eraser,
    Rect,
    Ellipse,
    Arrow,
    Text,
    Eyedropper,
}

#[derive(Debug, Clone)]
pub(super) enum LiveDraft {
    Effect(super::edit_model::EffectStroke),
    Erase(Box<super::edit_model::EraseStroke>),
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

pub(super) struct ViewTransform {
    pub(super) zoom: f64,
    pub(super) pan_x: f64,
    pub(super) pan_y: f64,
    pub(super) pointer_pos: Option<(f64, f64)>,
    pub(super) drag_start_pan: Option<(f64, f64)>,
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

pub(super) struct ImageEditorInner {
    pub(super) root: gtk::Box,
    pub(super) area: DrawingArea,
    pan_button: ToggleButton,
    draw_sidebar: gtk::Box,
    insert_task: RefCell<Option<gtk::glib::JoinHandle<()>>>,
    selection: RefCell<Option<selection::Selection>>,
    crop_pill: gtk::Box,
    text_editor: std::cell::OnceCell<text::TextEditor>,
    text_style: RefCell<crate::image::edit_model::TextStyle>,
    info_pill: gtk::Box,
    dimensions_label: Label,
    pub(super) status_label: Label,
    undo_button: Button,
    redo_button: Button,
    reset_button: Button,
    privacy_button: Button,
    fullscreen_button: Button,
    fullscreen_icon_active: Rc<Cell<bool>>,
    fullscreen_icon_area: DrawingArea,
    save_button: Button,
    saving: Cell<bool>,
    color_grid: Grid,
    brushes: brushes::Brushes,
    eraser_width: SizeControl,
    eraser_opacity: SizeControl,
    eraser_shapes: gtk::Box,
    square_tip: ToggleButton,
    stroke_width: SizeControl,
    font_size: SizeControl,
    draw_tool_buttons: Vec<(ToggleButton, DrawTool)>,
    syncing_draw_tools: Cell<bool>,
    color_buttons: Vec<(Button, EditColor)>,
    color_picker: ColorPicker,
    pub(super) top_mode: Cell<TopMode>,
    pub(super) draw_tool: Cell<Option<DrawTool>>,
    pub(super) previous_draw_tool: Cell<Option<DrawTool>>,
    pub(super) color: Cell<EditColor>,
    pub(super) source_path: RefCell<Option<PathBuf>>,
    original_surface: RefCell<Option<ImageSurface>>,
    pub(super) rendered_surface: RefCell<Option<ImageSurface>>,
    pub(super) document: RefCell<Option<EditDocument>>,
    pub(super) pending_crop: Cell<Option<CropRect>>,
    pub(super) draft: RefCell<Option<LiveDraft>>,
    pub(super) drag_origin_widget: Cell<Option<(f64, f64)>>,
    pub(super) view: RefCell<ViewTransform>,
    pub(super) on_saved: RefCell<Option<SavedCallback>>,
    pub(super) on_closed: RefCell<Option<ClosedCallback>>,
    on_fullscreen: RefCell<Option<FullscreenCallback>>,
    on_privacy: RefCell<Option<FullscreenCallback>>,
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
            .spacing(4)
            .hexpand(true)
            .build();
        top_bar.add_css_class("edit-toolbar");

        let pan_btn = mode_toggle(
            "Pan",
            "Drag objects to move, drag handles or right-drag to resize, drag empty space to pan",
            None,
        );
        pan_btn.set_active(true);
        let crop_btn = mode_toggle("Crop", "Drag to select crop area", Some(&pan_btn));
        let draw_btn = mode_toggle(
            "Draw",
            "Toggle drawing & annotation sidebar",
            Some(&pan_btn),
        );

        let rotate_btn = top_bar_icon_button(TopBarIcon::RotateCw, "Rotate 90° clockwise");
        let privacy_button = top_bar_icon_button(
            TopBarIcon::Privacy,
            "Review private EXIF data and save a cleaned copy (JPEG, PNG, WebP)",
        );
        let undo_button = top_bar_icon_button(TopBarIcon::Undo, "Undo last edit (Ctrl+Z)");
        let redo_button = top_bar_icon_button(TopBarIcon::Redo, "Redo edit (Ctrl+Shift+Z)");
        let reset_button = top_bar_icon_button(TopBarIcon::Reset, "Discard all edits");

        let spacer = gtk::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let (fullscreen_button, fullscreen_icon_active, fullscreen_icon_area) =
            top_bar_fullscreen_button("Toggle fullscreen");
        let save_button = Button::with_label("Save…");
        save_button.add_css_class("toolbar-text-btn");
        save_button.add_css_class("edit-save-btn");
        save_button.set_tooltip_text(Some("Save edited image (Ctrl+S)"));
        let done_button = flat_button("Done", "Close image editor (Esc)");
        done_button.add_css_class("edit-done-btn");

        let mode_group = gtk::Box::new(Orientation::Horizontal, 2);
        mode_group.add_css_class("edit-mode-group");
        mode_group.append(&pan_btn);
        mode_group.append(&crop_btn);
        mode_group.append(&draw_btn);

        // Left: session actions; Right: history, tools, mode switcher, and fullscreen.
        top_bar.append(&done_button);
        top_bar.append(&save_button);
        top_bar.append(&spacer);
        top_bar.append(&undo_button);
        top_bar.append(&redo_button);
        top_bar.append(&reset_button);
        top_bar.append(&Separator::new(Orientation::Vertical));
        top_bar.append(&rotate_btn);
        top_bar.append(&privacy_button);
        top_bar.append(&Separator::new(Orientation::Vertical));
        top_bar.append(&mode_group);
        top_bar.append(&Separator::new(Orientation::Vertical));
        top_bar.append(&fullscreen_button);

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

        let freehand_btn = icon_tool_toggle(DrawTool::Freehand, "Freehand draw, blur or pixelate");
        let rect_btn = icon_tool_toggle(DrawTool::Rect, "Rectangle (click again to unselect)");
        let ellipse_btn = icon_tool_toggle(DrawTool::Ellipse, "Ellipse (click again to unselect)");
        let arrow_btn = icon_tool_toggle(
            DrawTool::Arrow,
            "Draw an arrow, then drag it or its endpoints",
        );
        let text_btn = icon_tool_toggle(
            DrawTool::Text,
            "Click to add or edit text. Double-click text in Pan to edit.",
        );
        let eyedropper_btn = icon_tool_toggle(
            DrawTool::Eyedropper,
            "Eyedropper: click canvas to sample color",
        );

        tools_grid.attach(&freehand_btn, 0, 0, 1, 1);
        tools_grid.attach(&rect_btn, 1, 0, 1, 1);
        tools_grid.attach(&ellipse_btn, 0, 1, 1, 1);
        tools_grid.attach(&arrow_btn, 1, 1, 1, 1);
        tools_grid.attach(&text_btn, 0, 2, 1, 1);
        tools_grid.attach(&eyedropper_btn, 1, 2, 1, 1);

        let eraser_btn =
            icon_tool_toggle(DrawTool::Eraser, "Erase edits to reveal the original image");
        tools_grid.attach(&eraser_btn, 0, 3, 1, 1);
        let insert_button = widgets::insert_button();
        insert_button.set_tooltip_text(Some("Insert image · Drag corners or right-drag to resize"));
        insert_button.add_css_class("flat");
        insert_button.add_css_class("edit-icon-tool");
        tools_grid.attach(&insert_button, 1, 3, 1, 1);

        let draw_tool_buttons = vec![
            (freehand_btn, DrawTool::Freehand),
            (eraser_btn, DrawTool::Eraser),
            (rect_btn, DrawTool::Rect),
            (ellipse_btn, DrawTool::Ellipse),
            (arrow_btn, DrawTool::Arrow),
            (text_btn, DrawTool::Text),
            (eyedropper_btn, DrawTool::Eyedropper),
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

        let color_picker = ColorPicker::new(EditColor::RED);

        let eraser_width = SizeControl::new(SizeKind::Eraser);
        let eraser_opacity = SizeControl::new(SizeKind::Opacity);
        let eraser_shapes = gtk::Box::new(Orientation::Horizontal, 4);
        eraser_shapes.set_halign(gtk::Align::Center);
        let round_tip = ToggleButton::with_label("●");
        let square_tip = ToggleButton::with_label("■");
        round_tip.set_tooltip_text(Some("Round eraser"));
        square_tip.set_tooltip_text(Some("Square eraser"));
        square_tip.set_group(Some(&round_tip));
        round_tip.set_active(true);
        for tip in [&round_tip, &square_tip] {
            tip.add_css_class("edit-icon-tool");
            tip.add_css_class("flat");
            eraser_shapes.append(tip);
        }
        let brushes = brushes::Brushes::new();
        let stroke_width = SizeControl::new(SizeKind::Stroke);
        let font_size = SizeControl::new(SizeKind::Font);

        draw_sidebar.append(&tools_grid);
        draw_sidebar.append(&Separator::new(Orientation::Horizontal));
        draw_sidebar.append(&brushes.pens);
        draw_sidebar.append(&brushes.modes);
        draw_sidebar.append(&brushes.width.button);
        draw_sidebar.append(&brushes.blur_strength.button);
        draw_sidebar.append(&brushes.pixel_strength.button);
        draw_sidebar.append(&eraser_shapes);
        draw_sidebar.append(&eraser_width.button);
        draw_sidebar.append(&eraser_opacity.button);
        draw_sidebar.append(&color_grid);
        draw_sidebar.append(color_picker.widget());
        draw_sidebar.append(&brushes.pen_width.button);
        draw_sidebar.append(&stroke_width.button);
        draw_sidebar.append(&font_size.button);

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
            insert_task: RefCell::new(None),
            selection: RefCell::new(None),
            crop_pill,
            text_editor: std::cell::OnceCell::new(),
            text_style: RefCell::default(),
            info_pill,
            dimensions_label,
            status_label,
            undo_button,
            redo_button,
            reset_button,
            privacy_button,
            fullscreen_button,
            fullscreen_icon_active,
            fullscreen_icon_area,
            save_button,
            saving: Cell::new(false),
            color_grid,
            brushes,
            eraser_width,
            eraser_opacity,
            eraser_shapes,
            square_tip,
            stroke_width,
            font_size,
            draw_tool_buttons,
            syncing_draw_tools: Cell::new(false),
            color_buttons,
            color_picker,
            top_mode: Cell::new(TopMode::Pan),
            draw_tool: Cell::new(None),
            previous_draw_tool: Cell::new(None),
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
            on_fullscreen: RefCell::new(None),
            on_privacy: RefCell::new(None),
        });

        let weak = Rc::downgrade(&inner);
        insert_button.connect_clicked(move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.choose_image();
            }
        });
        inner.install_signals(
            &pan_btn,
            &crop_btn,
            &draw_btn,
            &rotate_btn,
            &apply_crop_btn,
            &cancel_crop_btn,
            &done_button,
        );
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub fn is_saving(&self) -> bool {
        self.inner.saving.get()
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

    pub fn set_on_privacy_requested(&self, callback: impl Fn() + 'static) {
        *self.inner.on_privacy.borrow_mut() = Some(Box::new(callback));
    }

    pub fn set_privacy_sensitive(&self, sensitive: bool) {
        self.inner.privacy_button.set_sensitive(sensitive);
    }

    pub fn set_fullscreen_active(&self, active: bool) {
        self.inner.fullscreen_icon_active.set(active);
        self.inner.fullscreen_icon_area.queue_draw();
        if active {
            self.inner
                .fullscreen_button
                .set_tooltip_text(Some("Exit fullscreen (Esc)"));
        } else {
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

    pub fn is_popover_open(&self) -> bool {
        self.inner.text_open()
            || self.inner.color_picker.is_open()
            || self.inner.brushes.pen_width.is_open()
            || self.inner.brushes.width.is_open()
            || self.inner.brushes.blur_strength.is_open()
            || self.inner.brushes.pixel_strength.is_open()
            || self.inner.eraser_width.is_open()
            || self.inner.eraser_opacity.is_open()
            || self.inner.stroke_width.is_open()
            || self.inner.font_size.is_open()
    }

    pub(crate) fn paste_image(&self) {
        self.inner.paste_image();
    }

    pub(crate) fn delete_selection(&self) {
        self.inner.delete_selection();
    }

    pub fn clear_selection(&self) -> bool {
        self.inner.clear_selection()
    }

    pub fn undo(&self) {
        self.inner.undo();
    }

    pub fn redo(&self) {
        self.inner.redo();
    }

    pub fn copy_to_clipboard(&self) {
        self.inner.copy_to_clipboard();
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
        done_button: &Button,
    ) {
        for mode in [&self.brushes.blur, &self.brushes.pixel] {
            let weak = Rc::downgrade(self);
            mode.connect_toggled(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.refresh_controls();
                    inner.area.queue_draw();
                }
            });
        }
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

        for (btn, color) in &self.color_buttons {
            let weak = Rc::downgrade(self);
            let chosen_color = *color;
            btn.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.set_active_color(chosen_color);
                    inner.recolor_selected();
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.color_picker.set_on_changed(move |color| {
            if let Some(inner) = weak.upgrade() {
                inner.apply_color_from_picker(color);
            }
        });

        let weak = Rc::downgrade(self);
        self.color_picker.on_closed(move || {
            if let Some(inner) = weak.upgrade() {
                inner.recolor_selected();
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
        self.privacy_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                if let Some(callback) = inner.on_privacy.borrow().as_ref() {
                    callback();
                }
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

        let dismiss_popups = gtk::GestureClick::new();
        dismiss_popups.set_button(0);
        dismiss_popups.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        dismiss_popups.connect_pressed(move |_gesture, _, x, y| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let picked = inner.root.pick(x, y, gtk::PickFlags::DEFAULT);
            let controls: [&SizeControl; 8] = [
                &inner.brushes.pen_width,
                &inner.brushes.width,
                &inner.brushes.blur_strength,
                &inner.brushes.pixel_strength,
                &inner.eraser_width,
                &inner.eraser_opacity,
                &inner.stroke_width,
                &inner.font_size,
            ];
            for control in controls {
                let on_trigger = picked.as_ref().is_some_and(|w| {
                    w == control.button.upcast_ref::<gtk::Widget>()
                        || w.is_ancestor(&control.button)
                });
                if !on_trigger {
                    control.close();
                }
            }
        });
        self.root.add_controller(dismiss_popups);

        let weak = Rc::downgrade(self);
        self.area.set_draw_func(move |_area, cr, width, height| {
            if let Some(inner) = weak.upgrade() {
                inner.draw(cr, width, height);
            }
        });

        self.install_canvas_controllers();
    }

    pub(super) fn is_idle(&self) -> bool {
        self.top_mode.get() == TopMode::Pan
            || (self.top_mode.get() == TopMode::Draw && self.draw_tool.get().is_none())
    }

    fn reset_top_mode_to_pan(&self) {
        self.color_picker.close();
        self.brushes.show(false);
        self.stroke_width.show(false);
        self.font_size.show(false);
        self.top_mode.set(TopMode::Pan);
        if !self.pan_button.is_active() {
            self.pan_button.set_active(true);
        }
        self.draw_sidebar.set_visible(false);
    }

    fn reset_view_preserving_pointer(&self) {
        let pointer_pos = self.view.borrow().pointer_pos;
        *self.view.borrow_mut() = ViewTransform {
            pointer_pos,
            ..ViewTransform::default()
        };
    }

    pub(super) fn set_draw_tool_selection(&self, selected: Option<DrawTool>) {
        self.clear_selection();
        self.sync_draw_tool(selected);
    }

    fn sync_draw_tool(&self, selected: Option<DrawTool>) {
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
        self.previous_draw_tool.set(None);
        self.set_draw_tool_selection(None);
        self.reset_top_mode_to_pan();
        self.cancel_insert();
        self.dismiss_text();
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

    pub(super) fn clear_state(&self) {
        *self.source_path.borrow_mut() = None;
        *self.original_surface.borrow_mut() = None;
        *self.rendered_surface.borrow_mut() = None;
        *self.document.borrow_mut() = None;
        *self.draft.borrow_mut() = None;
        self.pending_crop.set(None);
        self.drag_origin_widget.set(None);
        self.previous_draw_tool.set(None);
        self.set_draw_tool_selection(None);
        self.reset_top_mode_to_pan();
        self.cancel_insert();
        self.dismiss_text();
        self.status_label.set_text("");
        self.dimensions_label.set_text("");
        self.crop_pill.set_visible(false);
    }

    fn select_top_mode(&self, mode: TopMode) {
        self.top_mode.set(mode);
        // Keep a Pan selection available to the palette, even if Draw
        // previously had an active tool.
        if mode == TopMode::Draw && self.selection.borrow().is_some() {
            self.sync_draw_tool(None);
        }
        if !self.is_idle() {
            self.clear_selection();
        }
        *self.draft.borrow_mut() = None;
        if mode != TopMode::Crop {
            self.pending_crop.set(None);
        }
        if mode != TopMode::Draw {
            self.color_picker.close();
        }
        self.draw_sidebar.set_visible(mode == TopMode::Draw);
        self.refresh_controls();
        self.area.queue_draw();
    }

    fn on_draw_tool_toggled(&self, tool: DrawTool, active: bool) {
        if self.syncing_draw_tools.get() {
            return;
        }
        if self.draw_tool.get() == Some(DrawTool::Eraser) || tool == DrawTool::Eraser {
            self.status_label.set_text("");
        }
        if active {
            if tool == DrawTool::Eyedropper {
                let current = self.draw_tool.get();
                if current != Some(DrawTool::Eyedropper) {
                    self.previous_draw_tool.set(current);
                }
                self.status_label.set_text("Click image to pick color");
            }
            self.set_draw_tool_selection(Some(tool));
        } else if self.draw_tool.get() == Some(tool) {
            self.set_draw_tool_selection(None);
        }
        *self.draft.borrow_mut() = None;
        self.refresh_controls();
        self.area.queue_draw();
    }

    pub(super) fn set_active_color(&self, color: EditColor) {
        self.color.set(color);
        self.sync_swatch_highlight(color);
        self.color_picker.set_color(color);
    }

    fn apply_color_from_picker(&self, color: EditColor) {
        self.color.set(color);
        self.sync_swatch_highlight(color);
    }

    fn sync_swatch_highlight(&self, color: EditColor) {
        let target = color.to_rgb8();
        for (btn, swatch_color) in &self.color_buttons {
            if swatch_color.to_rgb8() == target {
                btn.add_css_class("is-selected");
            } else {
                btn.remove_css_class("is-selected");
            }
        }
    }

    pub(super) fn push_op(&self, op: EditOp) {
        self.clear_selection();
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        if let Some(doc) = self.document.borrow_mut().as_mut() {
            doc.push(op);
        }
        self.render_last_op();
    }

    // Push and redo both advance by one operation. Keep the previous surface
    // as input, including for crops and rotations, without replaying history.
    fn render_last_op(&self) {
        let (geometry, result) = {
            let document = self.document.borrow();
            let Some(op) = document.as_ref().and_then(|doc| doc.ops().last()) else {
                return;
            };
            let geometry = matches!(op, EditOp::Rotate90Cw | EditOp::Crop(_));
            let result = self
                .rendered_surface
                .borrow_mut()
                .as_mut()
                .map(|surface| apply_next_operation(surface, op));
            (geometry, result)
        };
        if geometry {
            self.reset_view_preserving_pointer();
        }
        match result {
            Some(Ok(())) => {
                self.refresh_controls();
                self.area.queue_draw();
            }
            failure => {
                if let Some(Err(error)) = failure {
                    warn!(%error, "Could not apply edit incrementally");
                }
                self.rebuild_rendered_surface();
            }
        }
    }

    fn undo(&self) {
        self.clear_selection();
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let (changed, reset_view, modified) = match self.document.borrow_mut().as_mut() {
            Some(doc) => {
                let geometry_op = doc
                    .ops()
                    .last()
                    .is_some_and(|op| matches!(op, EditOp::Rotate90Cw | EditOp::Crop(_)));
                let modified = doc.last_modified_object().is_some()
                    || matches!(doc.ops().last(), Some(EditOp::Erase(_) | EditOp::Effect(_)));
                let undone = doc.undo();
                (undone, undone && geometry_op && !modified, modified)
            }
            None => (false, false, false),
        };
        if reset_view {
            self.reset_view_preserving_pointer();
        }
        if modified {
            self.repaint_objects();
        } else if changed {
            self.rebuild_rendered_surface();
        }
    }

    fn redo(&self) {
        self.clear_selection();
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        let changed = self
            .document
            .borrow_mut()
            .as_mut()
            .is_some_and(EditDocument::redo);
        if changed
            && self
                .document
                .borrow()
                .as_ref()
                .and_then(EditDocument::last_modified_object)
                .is_some()
        {
            self.repaint_objects();
        } else if changed {
            self.render_last_op();
        }
    }

    fn reset(&self) {
        self.cancel_insert();
        self.clear_selection();
        self.pending_crop.set(None);
        *self.draft.borrow_mut() = None;
        if let Some(doc) = self.document.borrow_mut().as_mut() {
            doc.reset();
        }
        self.reset_view_preserving_pointer();
        self.rebuild_rendered_surface();
    }

    fn rebuild_rendered_surface(&self) {
        // The old surface no longer matches the document. Free it before
        // allocating the replacement and never save it after a failed replay.
        self.rendered_surface.borrow_mut().take();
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

    pub(super) fn refresh_controls(&self) {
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
        self.save_button.set_sensitive(
            !self.saving.get() && dims.is_some() && self.rendered_surface.borrow().is_some(),
        );

        let has_crop = self.top_mode.get() == TopMode::Crop && self.pending_crop.get().is_some();
        self.crop_pill.set_visible(has_crop);

        let erasing = self.is_erasing();
        let freehand = self.is_freehand();
        let effects = freehand && self.brushes.uses_effect();
        self.brushes.show(freehand);
        self.eraser_shapes.set_visible(erasing);
        self.eraser_width.show(erasing);
        self.eraser_opacity.show(erasing);
        self.color_grid.set_visible(!erasing && !effects);
        self.color_picker.widget().set_visible(!erasing && !effects);
        let show_font_size =
            self.top_mode.get() == TopMode::Draw && self.draw_tool.get() == Some(DrawTool::Text);
        self.font_size.show(show_font_size);
        self.stroke_width.show(
            self.top_mode.get() == TopMode::Draw
                && matches!(
                    self.draw_tool.get(),
                    Some(DrawTool::Rect | DrawTool::Ellipse | DrawTool::Arrow)
                ),
        );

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
}
