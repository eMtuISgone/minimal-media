//! Interactive Cairo/GdkPixbuf image annotation and transform editor.
//!
//! The header exposes every tool directly. No active tool means pan or select.
//! Tool-specific controls appear below it. Crop confirmation and dimensions
//! stay over the canvas, and the text editor sits alongside it.

mod brushes;
mod canvas;
mod color_picker;
mod insert;
mod save;
mod selection;
mod size_control;
mod text;
mod viewport;
mod widgets;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::cairo::ImageSurface;
use gtk::prelude::*;
use gtk::{Button, DrawingArea, Label, Orientation, Overlay, Separator, ToggleButton};
use tracing::warn;

use super::edit_model::{CanvasPoint, CropRect, EditColor, EditDocument, EditOp};
use super::edit_render::{
    apply_next_operation, load_original_surface, preferred_fallback_extension, render_operations,
};
use crate::app::icons::Icon;
use color_picker::ColorPicker;
use size_control::{SizeControl, SizeKind};
use widgets::{
    flat_button, icon_tool_toggle, top_bar_fullscreen_button, top_bar_icon_button, TopBarIcon,
};

type SavedCallback = Box<dyn Fn(&Path)>;
type ClosedCallback = Box<dyn Fn()>;
type FullscreenCallback = Box<dyn Fn()>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DrawTool {
    Crop,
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
    Effect(
        super::edit_model::EffectStroke,
        RefCell<super::edit_render::effects::BrushCache>,
    ),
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
    controls: gtk::Box,
    quick_colors: gtk::Box,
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
    dialog: crate::app::DialogState,
    saving: Cell<bool>,
    brushes: brushes::Brushes,
    eraser_width: SizeControl,
    eraser_opacity: SizeControl,
    eraser_shapes: gtk::Box,
    square_tip: ToggleButton,
    stroke_width: SizeControl,
    workspace: gtk::Box,
    draw_tool_buttons: Vec<(ToggleButton, DrawTool)>,
    syncing_draw_tools: Cell<bool>,
    color_buttons: Vec<(Button, EditColor)>,
    color_picker: ColorPicker,
    pub(super) draw_tool: Cell<Option<DrawTool>>,
    pub(super) previous_draw_tool: Cell<Option<DrawTool>>,
    pub(super) color: Cell<EditColor>,
    source_version: Cell<Option<crate::library::FileVersion>>,
    pub(super) source_path: RefCell<Option<PathBuf>>,
    original_surface: RefCell<Option<ImageSurface>>,
    background: RefCell<Option<(viewport::Viewport, ImageSurface)>>,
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
        let top_bar = gtk::CenterBox::new();
        top_bar.add_css_class("edit-toolbar");

        let rotate_btn = top_bar_icon_button(TopBarIcon::RotateCw, "Rotate 90° clockwise");
        let privacy_button = Icon::Exif.button(
            "EXIF",
            "Review EXIF or save edits as a PNG without source metadata",
        );
        let undo_button = top_bar_icon_button(TopBarIcon::Undo, "Undo last edit (Ctrl+Z)");
        let redo_button = top_bar_icon_button(TopBarIcon::Redo, "Redo edit (Ctrl+Shift+Z)");
        let reset_button = top_bar_icon_button(TopBarIcon::Reset, "Discard all edits");

        let (fullscreen_button, fullscreen_icon_active, fullscreen_icon_area) =
            top_bar_fullscreen_button("Toggle fullscreen");
        let save_button = Icon::Save.button("Save", "Save edited image (Ctrl+S)");
        save_button.add_css_class("edit-save-btn");
        save_button.set_valign(gtk::Align::Center);
        let done_button = Icon::Done.button("Done", "Done · Close image editor (Esc)");

        let session = gtk::Box::new(Orientation::Horizontal, 3);
        session.append(&done_button);
        session.append(&save_button);
        session.append(&Separator::new(Orientation::Vertical));
        session.append(&undo_button);
        session.append(&redo_button);
        session.append(&reset_button);

        let actions = gtk::Box::new(Orientation::Horizontal, 3);
        actions.append(&rotate_btn);
        actions.append(&privacy_button);
        actions.append(&Separator::new(Orientation::Vertical));
        actions.append(&fullscreen_button);

        top_bar.set_start_widget(Some(&session));
        top_bar.set_end_widget(Some(&actions));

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
        apply_crop_btn.add_css_class("suggested-action");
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

        // Independent toggles allow a second click to return to panning.
        let tools = gtk::Box::new(Orientation::Horizontal, 1);
        tools.add_css_class("edit-tools");
        top_bar.set_center_widget(Some(&tools));
        let crop_btn = icon_tool_toggle(DrawTool::Crop, "Crop · Drag to select an area");
        let freehand_btn = icon_tool_toggle(DrawTool::Freehand, "Freehand draw, blur or pixelate");
        let rect_btn = icon_tool_toggle(DrawTool::Rect, "Rectangle (click again to unselect)");
        let ellipse_btn = icon_tool_toggle(DrawTool::Ellipse, "Ellipse (click again to unselect)");
        let arrow_btn = icon_tool_toggle(
            DrawTool::Arrow,
            "Draw an arrow, then drag it or its endpoints",
        );
        let text_btn = icon_tool_toggle(DrawTool::Text, "Text · Type and drag to position");
        let eyedropper_btn = icon_tool_toggle(
            DrawTool::Eyedropper,
            "Eyedropper: click canvas to sample color",
        );

        let eraser_btn =
            icon_tool_toggle(DrawTool::Eraser, "Erase edits to reveal the original image");
        let insert_button = widgets::insert_button();
        insert_button.set_tooltip_text(Some("Insert image · Drag corners or right-drag to resize"));
        insert_button.add_css_class("flat");
        insert_button.add_css_class("edit-icon-tool");

        tools.append(&crop_btn);
        tools.append(&Separator::new(Orientation::Vertical));
        tools.append(&freehand_btn);
        tools.append(&eraser_btn);
        tools.append(&rect_btn);
        tools.append(&ellipse_btn);
        tools.append(&arrow_btn);
        tools.append(&text_btn);
        tools.append(&insert_button);
        tools.append(&Separator::new(Orientation::Vertical));
        tools.append(&eyedropper_btn);

        let draw_tool_buttons = vec![
            (crop_btn, DrawTool::Crop),
            (freehand_btn, DrawTool::Freehand),
            (eraser_btn, DrawTool::Eraser),
            (rect_btn, DrawTool::Rect),
            (ellipse_btn, DrawTool::Ellipse),
            (arrow_btn, DrawTool::Arrow),
            (text_btn, DrawTool::Text),
            (eyedropper_btn, DrawTool::Eyedropper),
        ];

        let swatches = gtk::Box::new(Orientation::Horizontal, 6);
        swatches.set_halign(gtk::Align::Center);
        let palette: [(&str, &str, EditColor); 6] = [
            ("edit-swatch-red", "Red", EditColor::RED),
            ("edit-swatch-amber", "Amber", EditColor::AMBER),
            ("edit-swatch-green", "Green", EditColor::GREEN),
            ("edit-swatch-blue", "Blue", EditColor::BLUE),
            ("edit-swatch-white", "White", EditColor::WHITE),
            ("edit-swatch-black", "Black", EditColor::BLACK),
        ];
        // Keep preset colors one click away while drawing and available in
        // the picker when recoloring a selected object without an active tool.
        let quick_colors = gtk::Box::new(Orientation::Horizontal, 5);
        quick_colors.append(&Separator::new(Orientation::Vertical));
        let mut color_buttons = Vec::with_capacity(palette.len() * 2);
        for row in [&swatches, &quick_colors] {
            for (css_class, tooltip, color) in palette {
                let swatch = Button::new();
                swatch.set_tooltip_text(Some(tooltip));
                swatch.add_css_class("edit-swatch");
                swatch.add_css_class(css_class);
                swatch.set_valign(gtk::Align::Center);
                row.append(&swatch);
                color_buttons.push((swatch, color));
            }
        }

        let color_picker = ColorPicker::new(EditColor::RED, &swatches);
        tools.append(color_picker.widget());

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

        let controls = gtk::Box::new(Orientation::Horizontal, 6);
        controls.add_css_class("edit-options");
        controls.set_halign(gtk::Align::Center);
        controls.set_visible(false);
        controls.append(&brushes.pens);
        controls.append(&brushes.modes);
        controls.append(&brushes.width.button);
        controls.append(&brushes.blur_strength.button);
        controls.append(&brushes.pixel_strength.button);
        controls.append(&eraser_shapes);
        controls.append(&eraser_width.button);
        controls.append(&eraser_opacity.button);
        controls.append(&brushes.pen_width.button);
        controls.append(&stroke_width.button);

        controls.append(&quick_colors);

        // Let narrow tiled windows shrink without clipping either end of the bar.
        let header = gtk::ScrolledWindow::builder()
            .child(&top_bar)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        area.connect_resize(move |area, width, _| {
            let available = area
                .ancestor(gtk::Window::static_type())
                .map_or(width, |w| w.width());
            if available < 820 {
                top_bar.add_css_class("compact");
            } else {
                top_bar.remove_css_class("compact");
            }
        });
        root.append(&header);
        root.append(&controls);
        let workspace = gtk::Box::new(Orientation::Horizontal, 0);
        workspace.append(&canvas_overlay);
        root.append(&workspace);

        let inner = Rc::new(ImageEditorInner {
            root,
            area,
            controls,
            quick_colors,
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
            dialog: Default::default(),
            saving: Cell::new(false),
            brushes,
            eraser_width,
            eraser_opacity,
            eraser_shapes,
            square_tip,
            stroke_width,
            workspace,
            draw_tool_buttons,
            syncing_draw_tools: Cell::new(false),
            color_buttons,
            color_picker,
            draw_tool: Cell::new(None),
            previous_draw_tool: Cell::new(None),
            color: Cell::new(EditColor::RED),
            source_version: Cell::new(None),
            source_path: RefCell::new(None),
            original_surface: RefCell::new(None),
            background: RefCell::new(None),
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
        inner.sync_swatch_highlight(EditColor::RED);
        inner.install_signals(&rotate_btn, &apply_crop_btn, &cancel_crop_btn, &done_button);
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub(crate) fn dialog_active(&self) -> bool {
        self.inner.dialog.active()
    }

    pub fn is_saving(&self) -> bool {
        self.inner.saving.get()
    }

    /// A saved-as revision still differs from the file the EXIF tool would read.
    /// Never fall back to the source when an edit is visible or in flight.
    pub(crate) fn prepare_private_copy(&self) -> Result<bool, &'static str> {
        if self.dialog_active() || self.is_saving() || self.inner.insert_task.borrow().is_some() {
            return Err("Wait for the current image operation to finish.");
        }
        if self.inner.pending_crop.get().is_some() || self.inner.draft.borrow().is_some() {
            return Err("Finish or cancel the current edit before creating a copy.");
        }
        self.inner.finish_text(true);
        let doc = self.inner.document.borrow();
        let doc = doc.as_ref().ok_or("No image is open.")?;
        Ok(doc.has_edits() || doc.is_dirty())
    }

    pub(crate) async fn save_private_png(&self, path: PathBuf) -> Result<(), String> {
        self.inner.save_private_png(path).await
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
        let version = crate::library::FileVersion::read(&path)?;
        let image = load_original_surface(&path)?;
        version.check(&path)?;
        self.inner.open(path, image, Some(version))
    }

    #[cfg(test)]
    fn open_surface(&self, path: PathBuf, surface: ImageSurface) -> Result<(), String> {
        self.inner.open(path, surface, None)
    }

    pub(crate) fn open_verified(
        &self,
        path: PathBuf,
        surface: ImageSurface,
        version: crate::library::FileVersion,
    ) -> Result<(), String> {
        self.inner.open(path, surface, Some(version))
    }

    pub(crate) fn source_version(&self) -> Option<crate::library::FileVersion> {
        self.inner.source_version.get()
    }

    pub fn close_and_clear(&self) {
        self.inner.clear_state();
    }

    pub fn is_dirty(&self) -> bool {
        self.inner.insert_task.borrow().is_some()
            || self.inner.text_preview().is_some()
            || self
                .inner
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

    pub(crate) fn request_window_close(&self) {
        self.inner.confirm_close(true);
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
    fn install_signals(
        self: &Rc<Self>,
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
                    inner.color_picker.close();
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
                inner.finish_text(true);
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
                inner.confirm_reset();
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

        let weak = Rc::downgrade(self);
        self.area.set_draw_func(move |_area, cr, width, height| {
            if let Some(inner) = weak.upgrade() {
                inner.draw(cr, width, height);
            }
        });

        self.install_canvas_controllers();
    }

    pub(super) fn is_idle(&self) -> bool {
        self.draw_tool.get().is_none()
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
        if self.pending_crop.take().is_some() {
            self.status_label.set_text("");
        }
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

    fn open(
        &self,
        path: PathBuf,
        original: ImageSurface,
        version: Option<crate::library::FileVersion>,
    ) -> Result<(), String> {
        let width = original.width();
        let height = original.height();
        let doc = EditDocument::new(width, height);
        // The untouched document is read-only. Detach before the first write.
        let rendered = original.clone();

        self.background.take();
        self.source_version.set(version);
        *self.source_path.borrow_mut() = Some(path.clone());
        *self.original_surface.borrow_mut() = Some(original);
        *self.rendered_surface.borrow_mut() = Some(rendered);
        *self.document.borrow_mut() = Some(doc);
        *self.draft.borrow_mut() = None;
        self.pending_crop.set(None);
        self.drag_origin_widget.set(None);
        self.previous_draw_tool.set(None);
        self.set_draw_tool_selection(None);
        self.color_picker.close();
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
        self.background.take();
        self.source_version.set(None);
        *self.source_path.borrow_mut() = None;
        *self.original_surface.borrow_mut() = None;
        *self.rendered_surface.borrow_mut() = None;
        *self.document.borrow_mut() = None;
        *self.draft.borrow_mut() = None;
        self.pending_crop.set(None);
        self.drag_origin_widget.set(None);
        self.previous_draw_tool.set(None);
        self.set_draw_tool_selection(None);
        self.color_picker.close();
        self.cancel_insert();
        self.dismiss_text();
        self.status_label.set_text("");
        self.dimensions_label.set_text("");
        self.crop_pill.set_visible(false);
    }

    fn on_draw_tool_toggled(self: &Rc<Self>, tool: DrawTool, active: bool) {
        if self.syncing_draw_tools.get() {
            return;
        }
        if self.text_open() && tool != DrawTool::Eyedropper {
            self.finish_text(true);
        }
        if matches!(
            self.draw_tool.get(),
            Some(DrawTool::Eraser | DrawTool::Eyedropper)
        ) || tool == DrawTool::Eraser
        {
            self.status_label.set_text("");
        }
        if active {
            if tool == DrawTool::Eyedropper {
                self.previous_draw_tool
                    .set(self.draw_tool.get().filter(|tool| *tool != DrawTool::Crop));
                self.status_label.set_text("Click image to pick color");
            }
            self.set_draw_tool_selection(Some(tool));
            if tool == DrawTool::Text {
                self.start_text(None);
            }
        } else if self.draw_tool.get() == Some(tool) {
            self.set_draw_tool_selection(None);
        }
        *self.draft.borrow_mut() = None;
        self.refresh_controls();
        self.area.queue_draw();
    }

    pub(super) fn set_active_color(&self, color: EditColor) {
        self.color.set(color);
        self.area.queue_draw();
        self.sync_swatch_highlight(color);
        self.color_picker.set_color(color);
    }

    fn apply_color_from_picker(&self, color: EditColor) {
        self.color.set(color);
        self.area.queue_draw();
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

    fn shares_original(&self) -> bool {
        let source = self.original_surface.borrow();
        let current = self.rendered_surface.borrow();
        matches!((source.as_ref(), current.as_ref()), (Some(a), Some(b)) if a.to_raw_none() == b.to_raw_none())
    }

    // Push and redo both advance by one operation. Keep the previous surface
    // as input, including for crops and rotations, without replaying history.
    fn render_last_op(&self) {
        if self.shares_original() {
            if matches!(
                self.document
                    .borrow()
                    .as_ref()
                    .and_then(|doc| doc.ops().last()),
                Some(EditOp::Rotate90Cw | EditOp::Crop(_))
            ) {
                self.reset_view_preserving_pointer();
            }
            self.rebuild_rendered_surface();
            return;
        }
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
        self.finish_text(true);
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
            self.status_label.set_text("");
            self.reset_view_preserving_pointer();
        }
        if modified {
            self.repaint_objects();
        } else if changed {
            self.rebuild_rendered_surface();
        }
    }

    fn redo(&self) {
        self.finish_text(true);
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

    fn confirm_reset(self: &Rc<Self>) {
        if self.saving.get() {
            return;
        }
        let Some(guard) = self.dialog.begin() else {
            return;
        };
        let dialog = gtk::AlertDialog::builder()
            .message("Discard all edits?")
            .detail("Reset restores the original image and clears undo and redo history.")
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        dialog.set_buttons(&["Keep Editing", "Reset"]);
        let parent = self.root.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        dialog.choose(
            parent.as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |choice| {
                drop(guard);
                if matches!(choice, Ok(1)) {
                    if let Some(inner) = weak.upgrade() {
                        inner.reset();
                    }
                }
            },
        );
    }

    fn reset(&self) {
        self.finish_text(true);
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
                (Some(orig), Some(doc)) if doc.ops().is_empty() => Some(Ok(orig.clone())),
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

        let has_crop = self.pending_crop.get().is_some();
        self.crop_pill.set_visible(has_crop);

        let erasing = self.is_erasing();
        let freehand = self.is_freehand();
        let effects = freehand && self.brushes.uses_effect();
        self.brushes.show(freehand);
        self.quick_colors.set_visible(!erasing && !effects);
        self.eraser_shapes.set_visible(erasing);
        self.eraser_width.show(erasing);
        self.eraser_opacity.show(erasing);
        let tool = self.draw_tool.get();
        self.controls.set_visible(!matches!(
            tool,
            None | Some(DrawTool::Crop | DrawTool::Eyedropper)
        ));
        self.color_picker
            .widget()
            .set_sensitive(!erasing && !effects && tool != Some(DrawTool::Crop));

        self.stroke_width.show(matches!(
            tool,
            Some(DrawTool::Rect | DrawTool::Ellipse | DrawTool::Arrow)
        ));

        if let Some((w, h)) = dims {
            self.dimensions_label.set_text(&format!("{w} × {h}"));
            self.info_pill.set_visible(!has_crop);
        } else {
            self.dimensions_label.set_text("");
            self.info_pill.set_visible(false);
        }
    }

    fn apply_pending_crop(&self) {
        if let Some(rect) = self.pending_crop.take() {
            self.set_draw_tool_selection(None);
            self.push_op(EditOp::Crop(rect));
            self.status_label
                .set_text(&format!("Cropped {} × {}", rect.width, rect.height));
        }
    }

    fn clear_pending_crop(&self) {
        self.set_draw_tool_selection(None);
        *self.draft.borrow_mut() = None;
        self.refresh_controls();
        self.area.queue_draw();
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::*;

    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn pending_crop_blocks_copy_and_save() {
        gtk::init().unwrap();
        let editor = ImageEditor::new();
        editor
            .open_surface(
                PathBuf::from("crop.png"),
                ImageSurface::create(gtk::cairo::Format::ARgb32, 64, 48).unwrap(),
            )
            .unwrap();
        let inner = &editor.inner;
        inner.pending_crop.set(Some(CropRect {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        }));
        editor.copy_to_clipboard();
        assert!(inner.status_label.text().contains("Apply Crop"));
        inner.status_label.set_text("");
        editor.open_save_dialog();
        assert!(inner.status_label.text().contains("Apply Crop"));
        assert!(inner.pending_crop.get().is_some());
    }

    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn first_stroke_detaches_from_viewer() {
        gtk::init().unwrap();
        let editor = ImageEditor::new();
        let mut image = ImageSurface::create(gtk::cairo::Format::ARgb32, 64, 48).unwrap();
        editor
            .open_surface(PathBuf::from("shared.webp"), image.clone())
            .unwrap();
        assert!(editor.inner.shares_original());
        let mut shared = image.clone();
        assert!(super::super::edit_render::sample_surface_color(&mut shared, 0, 0).is_some());
        editor.inner.push_op(EditOp::Rect {
            x: 5.,
            y: 6.,
            width: 15.,
            height: 10.,
            color: EditColor::RED,
            line_width: 3.,
        });
        assert!(!editor.inner.shares_original());
        image
            .with_data(|data| assert!(data.iter().all(|&b| b == 0)))
            .unwrap();
        editor.undo();
        assert!(editor.inner.shares_original());
        editor.redo();
        assert!(!editor.inner.shares_original());
        image
            .with_data(|data| assert!(data.iter().all(|&b| b == 0)))
            .unwrap();
        drop(shared);
        editor.close_and_clear();
        assert!(image.data().is_ok());
        for _ in 0..100 {
            editor
                .open_surface(PathBuf::from("shared.webp"), image.clone())
                .unwrap();
            editor.close_and_clear();
            assert!(image.data().is_ok(), "editor retained the original surface");
        }
    }

    #[test]
    #[ignore = "requires a private display and GTK main thread"]
    fn private_export_uses_canvas_even_after_save_as() {
        gtk::init().unwrap();
        let editor = ImageEditor::new();
        let image = ImageSurface::create(gtk::cairo::Format::ARgb32, 9, 6).unwrap();
        editor
            .open_surface(PathBuf::from("source.jpg"), image)
            .unwrap();
        assert!(!editor.prepare_private_copy().unwrap());
        editor.inner.push_op(EditOp::Rotate90Cw);
        assert!(editor.prepare_private_copy().unwrap());
        editor
            .inner
            .document
            .borrow_mut()
            .as_mut()
            .unwrap()
            .mark_saved();
        assert!(!editor.is_dirty());
        assert!(editor.prepare_private_copy().unwrap());
        let folder = std::env::temp_dir().join(format!("mm-private-test-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("source_private.png");
        let main = gtk::glib::MainContext::default();
        main.block_on(editor.save_private_png(path.clone()))
            .unwrap();
        let copy = load_original_surface(&path).unwrap();
        assert_eq!((copy.width(), copy.height()), (6, 9));
        assert!(main
            .block_on(editor.save_private_png(path.clone()))
            .is_err());
        editor.undo();
        assert!(editor.is_dirty());
        assert!(editor.prepare_private_copy().unwrap());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
