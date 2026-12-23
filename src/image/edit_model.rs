//! Non-destructive image editing operation list, geometry helpers, color
//! conversions (RGB/HSL/HSV/HEX), and safe atomic save-path helpers.
//!
//! All edits are stored as an ordered list of [`EditOp`] values layered over
//! the untouched original image surface. Each operation acts on the canvas
//! produced by the preceding operations. History stores inverse actions.

mod object;
pub(super) use object::ObjectState;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Minimum allowed width or height (in pixels) for crop operations.
pub const MIN_IMAGE_DIMENSION: i32 = 1;

/// RGBA color in `0.0..=1.0` channel range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl EditColor {
    pub const RED: Self = Self::rgb(0.95, 0.30, 0.30);
    pub const AMBER: Self = Self::rgb(0.96, 0.72, 0.22);
    pub const GREEN: Self = Self::rgb(0.28, 0.82, 0.52);
    pub const BLUE: Self = Self::rgb(0.32, 0.68, 0.98);
    pub const WHITE: Self = Self::rgb(0.97, 0.98, 1.00);
    pub const BLACK: Self = Self::rgb(0.06, 0.07, 0.09);

    pub const fn rgb(r: f64, g: f64, b: f64) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::rgb(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        )
    }

    pub fn to_rgb8(self) -> (u8, u8, u8) {
        (
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }

    /// Formats the color as an uppercase `#RRGGBB` hex string.
    pub fn to_hex(self) -> String {
        let (r, g, b) = self.to_rgb8();
        format!("#{r:02X}{g:02X}{b:02X}")
    }

    /// Parses `#RRGGBB`, `RRGGBB`, `#RGB`, or `RGB` (case-insensitive).
    pub fn from_hex(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Self::from_rgb8(r, g, b))
            }
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                Some(Self::from_rgb8(r * 17, g * 17, b * 17))
            }
            _ => None,
        }
    }

    /// Converts to `(hue_deg, sat_pct, light_pct)` where `hue_deg` is in
    /// `0.0..360.0` and `sat_pct`, `light_pct` are in `0.0..=100.0`.
    pub fn to_hsl(self) -> (f64, f64, f64) {
        let r = self.r.clamp(0.0, 1.0);
        let g = self.g.clamp(0.0, 1.0);
        let b = self.b.clamp(0.0, 1.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;
        let l = (max + min) / 2.0;

        if delta <= 1e-9 {
            return (0.0, 0.0, l * 100.0);
        }

        let s = delta / (1.0 - (2.0 * l - 1.0).abs());
        let mut h = if (max - r).abs() <= 1e-9 {
            60.0 * (((g - b) / delta) % 6.0)
        } else if (max - g).abs() <= 1e-9 {
            60.0 * (((b - r) / delta) + 2.0)
        } else {
            60.0 * (((r - g) / delta) + 4.0)
        };
        if h < 0.0 {
            h += 360.0;
        }
        (
            h % 360.0,
            (s * 100.0).clamp(0.0, 100.0),
            (l * 100.0).clamp(0.0, 100.0),
        )
    }

    /// Constructs a color from `(hue_deg, sat_pct, light_pct)`.
    pub fn from_hsl(hue_deg: f64, sat_pct: f64, light_pct: f64) -> Self {
        let h = hue_deg.rem_euclid(360.0);
        let s = (sat_pct / 100.0).clamp(0.0, 1.0);
        let l = (light_pct / 100.0).clamp(0.0, 1.0);

        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
        let m = l - c / 2.0;

        let (r1, g1, b1) = hue_sector_rgb(h, c, x);
        Self::rgb(
            (r1 + m).clamp(0.0, 1.0),
            (g1 + m).clamp(0.0, 1.0),
            (b1 + m).clamp(0.0, 1.0),
        )
    }

    /// Converts to `(hue_deg, sat, val)` where `hue_deg` is in `0.0..360.0` and
    /// `sat`, `val` are in `0.0..=1.0`.
    pub fn to_hsv(self) -> (f64, f64, f64) {
        let r = self.r.clamp(0.0, 1.0);
        let g = self.g.clamp(0.0, 1.0);
        let b = self.b.clamp(0.0, 1.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;

        let v = max;
        let s = if max <= 1e-9 { 0.0 } else { delta / max };
        if delta <= 1e-9 {
            return (0.0, s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        }

        let mut h = if (max - r).abs() <= 1e-9 {
            60.0 * (((g - b) / delta) % 6.0)
        } else if (max - g).abs() <= 1e-9 {
            60.0 * (((b - r) / delta) + 2.0)
        } else {
            60.0 * (((r - g) / delta) + 4.0)
        };
        if h < 0.0 {
            h += 360.0;
        }
        (h % 360.0, s.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
    }

    /// Constructs a color from `(hue_deg, sat, val)` where `hue_deg` is in
    /// `0.0..360.0` and `sat`, `val` are in `0.0..=1.0`.
    pub fn from_hsv(hue_deg: f64, sat: f64, val: f64) -> Self {
        let h = hue_deg.rem_euclid(360.0);
        let s = sat.clamp(0.0, 1.0);
        let v = val.clamp(0.0, 1.0);

        let c = v * s;
        let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
        let m = v - c;

        let (r1, g1, b1) = hue_sector_rgb(h, c, x);
        Self::rgb(
            (r1 + m).clamp(0.0, 1.0),
            (g1 + m).clamp(0.0, 1.0),
            (b1 + m).clamp(0.0, 1.0),
        )
    }
}

fn hue_sector_rgb(h: f64, c: f64, x: f64) -> (f64, f64, f64) {
    if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    }
}

/// 2D point in current canvas pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPoint {
    pub x: f64,
    pub y: f64,
}

impl CanvasPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Validated integer crop rectangle within a canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl CropRect {
    /// Normalizes two drag endpoints and clamps the resulting rectangle to
    /// `[0, canvas_width] x [0, canvas_height]`. Returns `None` if the clamped
    /// selection is empty.
    pub fn from_points(
        a: CanvasPoint,
        b: CanvasPoint,
        canvas_width: i32,
        canvas_height: i32,
    ) -> Option<Self> {
        if canvas_width < MIN_IMAGE_DIMENSION || canvas_height < MIN_IMAGE_DIMENSION {
            return None;
        }
        if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
            return None;
        }

        let max_w = f64::from(canvas_width);
        let max_h = f64::from(canvas_height);
        let x0 = a.x.min(b.x).clamp(0.0, max_w).floor() as i32;
        let y0 = a.y.min(b.y).clamp(0.0, max_h).floor() as i32;
        let x1 = a.x.max(b.x).clamp(0.0, max_w).ceil() as i32;
        let y1 = a.y.max(b.y).clamp(0.0, max_h).ceil() as i32;

        let width = x1 - x0;
        let height = y1 - y0;
        if width < MIN_IMAGE_DIMENSION || height < MIN_IMAGE_DIMENSION {
            return None;
        }

        Some(Self {
            x: x0,
            y: y0,
            width,
            height,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            family: "Sans".into(),
            bold: true,
            italic: false,
        }
    }
}

/// Cloning a Cairo handle shares the immutable pixel storage across previews.
#[derive(Debug, Clone)]
pub struct InsertedImage(pub gtk::cairo::ImageSurface);

impl PartialEq for InsertedImage {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_raw_none() == other.0.to_raw_none()
    }
}

/// The original is a shared Cairo reference. The frame maps it to the
/// canvas at the time of the stroke, including prior crops and rotations.
#[derive(Debug, Clone, PartialEq)]
pub struct EraseStroke {
    pub original: InsertedImage,
    pub frame: gtk::cairo::Matrix,
    pub points: Vec<CanvasPoint>,
    pub width: f64,
    pub opacity: f64,
    pub square: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pen {
    Round,
    Highlighter,
    Dashed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Blur,
    Pixelate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectStroke {
    pub points: Vec<CanvasPoint>,
    pub width: f64,
    pub effect: Effect,
    pub strength: u8,
}

/// A single non-destructive editing operation applied to the current canvas.
#[derive(Debug, Clone, PartialEq)]
pub enum EditOp {
    Rotate90Cw,
    Crop(CropRect),
    Erase(Box<EraseStroke>),
    Effect(EffectStroke),
    Image {
        image: InsertedImage,
        start: CanvasPoint,
        end: CanvasPoint,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: EditColor,
        line_width: f64,
    },
    Ellipse {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: EditColor,
        line_width: f64,
    },
    Arrow {
        start: CanvasPoint,
        end: CanvasPoint,
        color: EditColor,
        line_width: f64,
    },
    Freehand {
        pen: Pen,
        points: Vec<CanvasPoint>,
        color: EditColor,
        line_width: f64,
    },
    Text {
        position: CanvasPoint,
        text: String,
        style: TextStyle,
        color: EditColor,
        font_size: f64,
    },
}

// Undo restores a deleted object at its original index before older actions
// run, so their indices still refer to the same objects.
#[derive(Debug, Clone)]
enum Action {
    Pop,
    Push(Box<EditOp>),
    Insert(usize, Box<EditOp>),
    Remove(usize),
    Modify(usize, Box<ObjectState>),
    ReplaceText(usize, Box<EditOp>),
}

const HISTORY_IMAGE_BYTES: usize = 128 * 1024 * 1024;

impl Action {
    fn image(&self) -> Option<&gtk::cairo::ImageSurface> {
        if let Self::Insert(_, op) | Self::Push(op) = self {
            if let EditOp::Image { image, .. } = op.as_ref() {
                return Some(&image.0);
            }
        }
        None
    }
}

/// Ordered list of editing operations with Undo/Redo/Reset and save-state tracking.
#[derive(Debug, Clone)]
pub struct EditDocument {
    original_width: i32,
    original_height: i32,
    ops: Vec<EditOp>,
    history: Vec<(Action, u64)>,
    redo_stack: Vec<(Action, u64)>,
    saved_revision: u64,
    next_revision: u64,
    base_revision: u64,
}

impl EditDocument {
    pub fn new(original_width: i32, original_height: i32) -> Self {
        Self {
            original_width: original_width.max(MIN_IMAGE_DIMENSION),
            original_height: original_height.max(MIN_IMAGE_DIMENSION),
            ops: Vec::new(),
            history: Vec::new(),
            redo_stack: Vec::new(),
            saved_revision: 0,
            next_revision: 1,
            base_revision: 0,
        }
    }

    pub fn ops(&self) -> &[EditOp] {
        &self.ops
    }

    pub(super) fn current_revision(&self) -> u64 {
        if self.ops.is_empty() {
            return 0;
        }
        self.history
            .last()
            .map_or(self.base_revision, |(_, rev)| *rev)
    }

    /// Returns `true` when the current edit state differs from the last saved
    /// state (or the original image if never saved).
    pub fn is_dirty(&self) -> bool {
        self.current_revision() != self.saved_revision
    }

    /// Returns `true` when at least one operation is applied over the original.
    pub fn has_edits(&self) -> bool {
        !self.ops.is_empty()
    }

    /// Records the current edit revision as saved so closing does not prompt
    /// about unsaved changes unless further edits are made.
    pub fn mark_saved(&mut self) {
        self.mark_revision_saved(self.current_revision());
    }

    pub(super) fn mark_revision_saved(&mut self, revision: u64) {
        self.saved_revision = revision;
    }

    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn record(&mut self, inverse: Action) {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1);
        self.redo_stack.clear();
        self.remember(inverse, rev, false);
    }

    fn remember(&mut self, inverse: Action, rev: u64, redo: bool) {
        let adds_pixels = inverse.image().is_some();
        let stack = if redo {
            &mut self.redo_stack
        } else {
            &mut self.history
        };
        stack.push((inverse, rev));
        if adds_pixels {
            self.limit_history(HISTORY_IMAGE_BYTES);
        }
    }

    fn limit_history(&mut self, mut bytes: usize) {
        // Count each immutable surface once, excluding those still in use.
        let mut seen = std::collections::HashSet::new();
        for op in &self.ops {
            if let EditOp::Image { image, .. } = op {
                seen.insert(image.0.to_raw_none());
            }
        }
        // Retain contiguous steps nearest the present. Dropping an isolated
        // delete action would invalidate the indices of older operations.
        let mut trim = |stack: &mut Vec<(Action, u64)>| {
            for i in (0..stack.len()).rev() {
                let Some(image) = stack[i].0.image() else {
                    continue;
                };
                if seen.insert(image.to_raw_none()) {
                    let cost = image.stride() as usize * image.height() as usize;
                    if cost > bytes {
                        let revision = stack[i].1;
                        stack.drain(..=i);
                        return Some(revision);
                    }
                    bytes -= cost;
                }
            }
            None
        };
        if let Some(revision) = trim(&mut self.history) {
            self.base_revision = revision;
        }
        trim(&mut self.redo_stack);
    }

    pub fn push(&mut self, op: EditOp) {
        self.ops.push(op);
        self.record(Action::Pop);
    }

    pub(super) fn delete_object(&mut self, index: usize) -> bool {
        if self.ops.get(index).and_then(EditOp::state).is_none() {
            return false;
        }
        let removed = self.ops.remove(index);
        self.record(Action::Insert(index, Box::new(removed)));
        true
    }

    pub(super) fn modify(&mut self, index: usize, next: ObjectState) -> bool {
        let Some(old) = self.ops.get(index).and_then(EditOp::state) else {
            return false;
        };
        if old == next {
            return false;
        }
        self.ops[index].set_state(old, next);
        self.record(Action::Modify(index, Box::new(old)));
        true
    }

    pub(super) fn replace_text(&mut self, index: usize, next: EditOp) -> bool {
        let Some(old @ EditOp::Text { .. }) = self.ops.get_mut(index) else {
            return false;
        };
        if !matches!(next, EditOp::Text { .. }) || *old == next {
            return false;
        }
        let previous = std::mem::replace(old, next);
        self.record(Action::ReplaceText(index, Box::new(previous)));
        true
    }

    fn apply(&mut self, action: Action) -> Action {
        match action {
            Action::Pop => Action::Push(Box::new(
                self.ops.pop().expect("history references an operation"),
            )),
            Action::Push(op) => {
                self.ops.push(*op);
                Action::Pop
            }
            Action::Insert(index, op) => {
                self.ops.insert(index, *op);
                Action::Remove(index)
            }
            Action::Remove(index) => Action::Insert(index, Box::new(self.ops.remove(index))),
            Action::ReplaceText(index, mut text) => {
                std::mem::swap(&mut self.ops[index], &mut text);
                Action::ReplaceText(index, text)
            }
            Action::Modify(index, mut state) => {
                let op = &mut self.ops[index];
                let current = op.state().expect("history references a drawing");
                op.set_state(current, *state);
                *state = current;
                Action::Modify(index, state)
            }
        }
    }

    pub(super) fn last_modified_object(&self) -> Option<usize> {
        match self.history.last() {
            Some((
                Action::Modify(index, _) | Action::ReplaceText(index, _) | Action::Insert(index, _),
                _,
            )) => Some(*index),
            _ => None,
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some((action, rev)) = self.history.pop() else {
            return false;
        };
        let inverse = self.apply(action);
        self.remember(inverse, rev, true);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some((action, rev)) = self.redo_stack.pop() else {
            return false;
        };
        let inverse = self.apply(action);
        self.remember(inverse, rev, false);
        true
    }

    pub fn reset(&mut self) {
        self.ops.clear();
        self.base_revision = 0;
        self.history.clear();
        self.redo_stack.clear();
    }

    /// Computes the resulting `(width, height)` after applying all operations
    /// in order starting from `(original_width, original_height)`.
    pub fn current_dimensions(&self) -> (i32, i32) {
        dimensions_after_ops(self.original_width, self.original_height, &self.ops)
    }
}

/// Computes canvas dimensions after applying `ops` sequentially.
pub fn dimensions_after_ops(start_width: i32, start_height: i32, ops: &[EditOp]) -> (i32, i32) {
    let mut width = start_width.max(MIN_IMAGE_DIMENSION);
    let mut height = start_height.max(MIN_IMAGE_DIMENSION);

    for op in ops {
        match *op {
            EditOp::Rotate90Cw => std::mem::swap(&mut width, &mut height),
            EditOp::Crop(rect) => {
                let x = rect.x.clamp(0, width - 1);
                let y = rect.y.clamp(0, height - 1);
                width = rect.width.clamp(MIN_IMAGE_DIMENSION, width - x);
                height = rect.height.clamp(MIN_IMAGE_DIMENSION, height - y);
            }
            EditOp::Rect { .. }
            | EditOp::Ellipse { .. }
            | EditOp::Arrow { .. }
            | EditOp::Freehand { .. }
            | EditOp::Effect(_)
            | EditOp::Erase(_)
            | EditOp::Image { .. }
            | EditOp::Text { .. } => {}
        }
    }

    (width, height)
}

/// Builds the default non-destructive edited output path (`original_edited.ext`)
/// in the same directory as `source`.
///
/// If `fallback_extension` is provided (for example `"png"` when the source
/// format such as WebP cannot be saved by GdkPixbuf), it replaces the source
/// extension.
pub fn default_edited_output_path(source: &Path, fallback_extension: Option<&str>) -> PathBuf {
    let parent = source.parent().unwrap_or(Path::new(""));
    let stem = source.file_stem().unwrap_or_else(|| OsStr::new("image"));
    let ext = fallback_extension
        .map(OsStr::new)
        .or_else(|| source.extension());
    parent.join(crate::atomic_output::copy_name(stem, "_edited", ext))
}

/// Returns a unique temporary file path in the same directory as `destination`
/// so the final rename is atomic on the same filesystem.
pub fn temporary_save_path(destination: &Path) -> Result<PathBuf, String> {
    crate::atomic_output::temporary_path(destination)
}

/// Atomically moves a completed temporary image file into `destination`.
///
/// Refuses to overwrite an existing file or symlink unless `allow_overwrite`
/// was explicitly confirmed in the UI.
pub fn commit_temporary_save(
    temp_path: &Path,
    destination: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    crate::atomic_output::commit(temp_path, destination, allow_overwrite)
}

#[cfg(test)]
mod tests {
    use super::{
        commit_temporary_save, default_edited_output_path, temporary_save_path, CanvasPoint,
        CropRect, EditColor, EditDocument, EditOp,
    };
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "minimal-media-edit-model-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create edit model test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_invalid_hex_without_slicing_utf8() {
        for input in ["ğa", "#€123", "aç", "12🟣", "+a", "#+10203"] {
            assert_eq!(EditColor::from_hex(input), None);
        }
    }

    #[test]
    fn converts_edit_color_between_rgb_hex_hsl_and_hsv() {
        let color = EditColor::from_hex("#3a7bd5").expect("valid 6-char hex");
        assert_eq!(color.to_rgb8(), (0x3A, 0x7B, 0xD5));
        assert_eq!(color.to_hex(), "#3A7BD5");

        let short = EditColor::from_hex("f0a").expect("valid 3-char hex");
        assert_eq!(short.to_rgb8(), (0xFF, 0x00, 0xAA));
        assert_eq!(EditColor::from_hex("not-hex"), None);
        assert_eq!(EditColor::from_hex("#12345"), None);

        let (h, s, l) = color.to_hsl();
        let roundtrip_hsl = EditColor::from_hsl(h, s, l);
        let (r1, g1, b1) = color.to_rgb8();
        let (r2, g2, b2) = roundtrip_hsl.to_rgb8();
        assert!((i16::from(r1) - i16::from(r2)).abs() <= 1);
        assert!((i16::from(g1) - i16::from(g2)).abs() <= 1);
        assert!((i16::from(b1) - i16::from(b2)).abs() <= 1);

        let (vh, vs, vv) = color.to_hsv();
        let roundtrip_hsv = EditColor::from_hsv(vh, vs, vv);
        let (vr, vg, vb) = roundtrip_hsv.to_rgb8();
        assert!((i16::from(r1) - i16::from(vr)).abs() <= 1);
        assert!((i16::from(g1) - i16::from(vg)).abs() <= 1);
        assert!((i16::from(b1) - i16::from(vb)).abs() <= 1);

        let gray = EditColor::from_rgb8(128, 128, 128);
        let (_gh, gs, gl) = gray.to_hsl();
        assert!(gs < 0.1);
        assert!((gl - 50.2).abs() < 0.5);
    }

    #[test]
    fn crop_rect_normalizes_and_clamps_drag_points() {
        let rect = CropRect::from_points(
            CanvasPoint::new(300.4, 250.2),
            CanvasPoint::new(-20.0, 50.8),
            400,
            200,
        )
        .expect("valid crop");
        assert_eq!(
            rect,
            CropRect {
                x: 0,
                y: 50,
                width: 301,
                height: 150,
            }
        );

        assert_eq!(
            CropRect::from_points(
                CanvasPoint::new(10.0, 10.0),
                CanvasPoint::new(10.0, 50.0),
                100,
                100,
            ),
            None
        );
        assert_eq!(
            CropRect::from_points(
                CanvasPoint::new(f64::NAN, 0.0),
                CanvasPoint::new(50.0, 50.0),
                100,
                100,
            ),
            None
        );
    }

    #[test]
    fn edit_document_tracks_dimensions_undo_redo_and_reset() {
        let mut doc = EditDocument::new(1920, 1080);
        assert!(!doc.is_dirty());
        assert!(!doc.has_edits());
        assert_eq!(doc.current_dimensions(), (1920, 1080));

        doc.push(EditOp::Rotate90Cw);
        assert!(doc.is_dirty());
        assert!(doc.has_edits());
        assert_eq!(doc.current_dimensions(), (1080, 1920));

        doc.push(EditOp::Crop(CropRect {
            x: 100,
            y: 200,
            width: 500,
            height: 600,
        }));
        assert_eq!(doc.current_dimensions(), (500, 600));

        doc.push(EditOp::Ellipse {
            x: 20.0,
            y: 30.0,
            width: 120.0,
            height: 80.0,
            color: EditColor::BLUE,
            line_width: 3.0,
        });
        assert_eq!(doc.current_dimensions(), (500, 600));

        assert!(doc.undo());
        assert!(doc.can_redo());

        // Pushing a new op clears the redo stack.
        doc.push(EditOp::Rect {
            x: 10.0,
            y: 10.0,
            width: 80.0,
            height: 40.0,
            color: EditColor::RED,
            line_width: 3.0,
        });
        assert!(!doc.can_redo());
        assert_eq!(doc.current_dimensions(), (500, 600));

        doc.reset();
        assert!(!doc.is_dirty());
        assert!(!doc.has_edits());
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert_eq!(doc.current_dimensions(), (1920, 1080));
    }

    #[test]
    fn delete_restores_order_and_earlier_history() {
        let mut doc = EditDocument::new(800, 600);
        let arrow = EditOp::Arrow {
            start: CanvasPoint::new(5., 8.),
            end: CanvasPoint::new(60., 40.),
            color: EditColor::RED,
            line_width: 4.,
        };
        doc.push(arrow.clone());
        doc.push(EditOp::Rotate90Cw);
        doc.push(arrow.clone());
        let mut state = arrow.state().unwrap();
        state.color = EditColor::BLUE;
        assert!(doc.modify(2, state));
        doc.mark_saved();
        let saved = doc.ops().to_vec();
        assert!(!doc.delete_object(1));
        assert!(!doc.delete_object(3));
        assert!(doc.delete_object(0));
        assert_eq!(doc.ops(), &saved[1..]);
        assert!(doc.undo());
        assert_eq!(doc.ops(), saved);
        assert!(!doc.is_dirty());
        assert!(doc.undo());
        assert_eq!(doc.ops()[2], arrow);
        assert!(doc.redo() && doc.redo());
        assert_eq!(doc.ops(), &saved[1..]);
    }

    #[test]
    fn deleting_last_object_restores_original_but_remains_undoable() {
        let mut doc = EditDocument::new(100, 100);
        doc.push(EditOp::Text {
            position: CanvasPoint::new(0., 0.),
            color: EditColor::RED,
            text: "Test".into(),
            style: Default::default(),
            font_size: 16.,
        });
        assert!(doc.delete_object(0));
        assert!(!doc.has_edits() && !doc.is_dirty() && doc.can_undo());
        assert!(doc.undo());
        doc.mark_saved();
        assert!(doc.redo() && doc.is_dirty());
        assert!(doc.undo() && !doc.is_dirty());
        doc.push(EditOp::Rotate90Cw);
        assert!(!doc.can_redo());
    }

    #[test]
    fn editing_text_and_style_is_one_reversible_revision() {
        let mut doc = EditDocument::new(800, 600);
        let original = EditOp::Text {
            position: CanvasPoint::new(35., 80.),
            color: EditColor::RED,
            text: "Önce".into(),
            style: Default::default(),
            font_size: 24.,
        };
        doc.push(original.clone());
        doc.push(EditOp::Rotate90Cw);
        doc.mark_saved();
        let mut edited = original.clone();
        if let EditOp::Text {
            text,
            style,
            font_size,
            ..
        } = &mut edited
        {
            *text = "İkinci\nsatır".into();
            style.family = "Serif".into();
            style.bold = false;
            style.italic = true;
            *font_size = 48.;
        }
        assert!(!doc.replace_text(0, original.clone()));
        assert!(!doc.replace_text(1, edited.clone()));
        assert!(!doc.replace_text(0, EditOp::Rotate90Cw));
        assert!(!doc.is_dirty());
        assert!(doc.replace_text(0, edited.clone()));
        assert_eq!(doc.last_modified_object(), Some(0));
        assert_eq!(doc.ops(), &[edited.clone(), EditOp::Rotate90Cw]);
        assert!(doc.undo());
        assert_eq!(doc.ops()[0], original);
        assert!(!doc.is_dirty());
        assert!(doc.redo());
        assert_eq!(doc.ops()[0], edited);
        assert!(doc.is_dirty());
    }

    #[test]
    fn asynchronous_save_marks_only_the_snapshot_revision() {
        let mut doc = EditDocument::new(640, 480);
        doc.push(EditOp::Rotate90Cw);
        let snapshot = doc.current_revision();
        doc.push(EditOp::Rotate90Cw);
        doc.mark_revision_saved(snapshot);
        assert!(doc.is_dirty());
        assert!(doc.undo());
        assert!(!doc.is_dirty());
        assert!(doc.redo());
        assert!(doc.is_dirty());
    }

    #[test]
    fn edit_document_tracks_saved_revision_across_undo_redo_and_new_edits() {
        let mut doc = EditDocument::new(640, 480);
        doc.push(EditOp::Rotate90Cw);
        assert!(doc.is_dirty());

        doc.mark_saved();
        assert!(!doc.is_dirty());
        assert!(doc.has_edits());

        // Undoing back before the saved revision makes it dirty again.
        assert!(doc.undo());
        assert!(doc.is_dirty());

        // Redoing back to the saved revision restores clean state.
        assert!(doc.redo());
        assert!(!doc.is_dirty());

        // Replacing the op at the same depth with a different op stays dirty.
        assert!(doc.undo());
        doc.push(EditOp::Rotate90Cw);
        assert!(doc.is_dirty());
    }

    #[test]
    fn budget_counts_shared_pixels_once_and_preserves_revision_floor() {
        use gtk::cairo::{Format, ImageSurface};
        let mut doc = EditDocument::new(100, 100);
        let op = EditOp::Image {
            image: super::InsertedImage(ImageSurface::create(Format::ARgb32, 10, 10).unwrap()),
            start: CanvasPoint::new(0., 0.),
            end: CanvasPoint::new(10., 10.),
        };
        doc.push(EditOp::Rotate90Cw);
        doc.push(op.clone());
        doc.push(op);
        assert!(doc.delete_object(1));
        doc.limit_history(0);
        assert!(doc.can_undo()); // pixels still active
        assert!(doc.delete_object(1));
        doc.limit_history(400);
        assert_eq!(doc.history.len(), 5);
        doc.mark_saved();
        doc.push(EditOp::Rotate90Cw);
        doc.limit_history(0);
        assert!(doc.undo());
        assert!(!doc.is_dirty());
        assert!(!doc.can_undo());
        assert!(doc.redo());
        assert!(doc.is_dirty());
    }

    #[test]
    fn budget_discards_farthest_redo_before_the_next_step() {
        use gtk::cairo::{Format, ImageSurface};
        let mut doc = EditDocument::new(100, 100);
        for size in [10, 20] {
            doc.push(EditOp::Image {
                image: super::InsertedImage(
                    ImageSurface::create(Format::ARgb32, size, size).unwrap(),
                ),
                start: CanvasPoint::new(0., 0.),
                end: CanvasPoint::new(10., 10.),
            });
        }
        assert!(doc.undo());
        assert!(doc.undo());
        doc.limit_history(400);
        assert!(doc.redo());
        assert!(!doc.redo());
        let EditOp::Image { image, .. } = &doc.ops[0] else {
            panic!("missing image")
        };
        assert_eq!(image.0.width(), 10);
    }

    #[test]
    fn builds_default_edited_paths_with_optional_fallback_extension() {
        assert_eq!(
            default_edited_output_path(Path::new("/pics/photo.jpg"), None),
            PathBuf::from("/pics/photo_edited.jpg")
        );
        assert_eq!(
            default_edited_output_path(Path::new("/pics/banner.webp"), Some("png")),
            PathBuf::from("/pics/banner_edited.png")
        );
        assert_eq!(
            default_edited_output_path(Path::new("/pics/scan"), None),
            PathBuf::from("/pics/scan_edited")
        );
    }

    #[test]
    fn commits_temporary_save_atomically_and_guards_overwrites() {
        let dir = TestDir::new();
        let dest = dir.path().join("photo_edited.png");
        let temp = temporary_save_path(&dest).expect("temp path");
        assert_eq!(temp.parent(), Some(dir.path()));

        fs::write(&temp, b"first").expect("write temp");
        commit_temporary_save(&temp, &dest, false).expect("first commit succeeds");
        assert!(!temp.exists());
        assert_eq!(fs::read(&dest).expect("read dest"), b"first");

        let temp2 = temporary_save_path(&dest).expect("temp2 path");
        fs::write(&temp2, b"second").expect("write temp2");
        assert!(commit_temporary_save(&temp2, &dest, false).is_err());
        assert_eq!(fs::read(&dest).expect("original intact"), b"first");

        commit_temporary_save(&temp2, &dest, true).expect("confirmed overwrite succeeds");
        assert_eq!(fs::read(&dest).expect("overwritten"), b"second");
    }
}
