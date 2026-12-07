//! Non-destructive image editing operation list, geometry helpers, and safe
//! atomic save-path helpers.
//!
//! All edits are stored as an ordered list of [`EditOp`] values layered over
//! the untouched original image surface. Each operation acts on the canvas
//! produced by the preceding operations, keeping Undo/Redo/Reset trivial and
//! exact.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Minimum allowed width or height (in pixels) for crop and resize operations.
pub const MIN_IMAGE_DIMENSION: i32 = 1;
/// Maximum allowed width or height (in pixels) for resize operations.
pub const MAX_RESIZE_DIMENSION: i32 = 16_384;

static NEXT_TEMP_SAVE_ID: AtomicU64 = AtomicU64::new(1);

/// RGBA color in `0.0..=1.0` linear channel range.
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

/// A single non-destructive editing operation applied to the current canvas.
#[derive(Debug, Clone, PartialEq)]
pub enum EditOp {
    Rotate90Cw,
    FlipHorizontal,
    FlipVertical,
    Crop(CropRect),
    Resize {
        width: i32,
        height: i32,
    },
    Rect {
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
        points: Vec<CanvasPoint>,
        color: EditColor,
        line_width: f64,
    },
    Text {
        position: CanvasPoint,
        text: String,
        color: EditColor,
        font_size: f64,
    },
}

/// Ordered list of editing operations with Undo/Redo/Reset state.
#[derive(Debug, Clone)]
pub struct EditDocument {
    original_width: i32,
    original_height: i32,
    ops: Vec<EditOp>,
    redo_stack: Vec<EditOp>,
}

impl EditDocument {
    pub fn new(original_width: i32, original_height: i32) -> Self {
        Self {
            original_width: original_width.max(MIN_IMAGE_DIMENSION),
            original_height: original_height.max(MIN_IMAGE_DIMENSION),
            ops: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn ops(&self) -> &[EditOp] {
        &self.ops
    }

    pub fn is_dirty(&self) -> bool {
        !self.ops.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.ops.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn push(&mut self, op: EditOp) {
        self.ops.push(op);
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        if let Some(op) = self.ops.pop() {
            self.redo_stack.push(op);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(op) = self.redo_stack.pop() {
            self.ops.push(op);
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self) {
        self.ops.clear();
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
            EditOp::Resize {
                width: target_w,
                height: target_h,
            } => {
                width = target_w.clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION);
                height = target_h.clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION);
            }
            EditOp::FlipHorizontal
            | EditOp::FlipVertical
            | EditOp::Rect { .. }
            | EditOp::Arrow { .. }
            | EditOp::Freehand { .. }
            | EditOp::Text { .. } => {}
        }
    }

    (width, height)
}

/// Computes the proportional height for `new_width` while keeping the aspect
/// ratio of `(current_width, current_height)`.
pub fn aspect_locked_height(current_width: i32, current_height: i32, new_width: i32) -> i32 {
    let cw = f64::from(current_width.max(MIN_IMAGE_DIMENSION));
    let ch = f64::from(current_height.max(MIN_IMAGE_DIMENSION));
    let nw = f64::from(new_width.clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION));
    ((nw * ch / cw).round() as i32).clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION)
}

/// Computes the proportional width for `new_height` while keeping the aspect
/// ratio of `(current_width, current_height)`.
pub fn aspect_locked_width(current_width: i32, current_height: i32, new_height: i32) -> i32 {
    let cw = f64::from(current_width.max(MIN_IMAGE_DIMENSION));
    let ch = f64::from(current_height.max(MIN_IMAGE_DIMENSION));
    let nh = f64::from(new_height.clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION));
    ((nh * cw / ch).round() as i32).clamp(MIN_IMAGE_DIMENSION, MAX_RESIZE_DIMENSION)
}

/// Builds the default non-destructive edited output path (`original_edited.ext`)
/// in the same directory as `source`.
///
/// If `fallback_extension` is provided (for example `"png"` when the source
/// format such as WebP cannot be saved by GdkPixbuf), it replaces the source
/// extension.
pub fn default_edited_output_path(source: &Path, fallback_extension: Option<&str>) -> PathBuf {
    let parent = source.parent().unwrap_or(Path::new(""));
    let stem = source
        .file_stem()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("image"));

    let mut file_name = stem;
    file_name.push("_edited");
    if let Some(ext) = fallback_extension {
        file_name.push(".");
        file_name.push(ext);
    } else if let Some(ext) = source.extension() {
        file_name.push(".");
        file_name.push(ext);
    }

    parent.join(file_name)
}

/// Returns a unique temporary file path in the same directory as `destination`
/// so the final rename is atomic on the same filesystem.
pub fn temporary_save_path(destination: &Path) -> Result<PathBuf, String> {
    let file_name = destination
        .file_name()
        .ok_or_else(|| "Destination path does not contain a filename.".to_string())?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let id = NEXT_TEMP_SAVE_ID.fetch_add(1, Ordering::Relaxed);

    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".mm-edit-tmp-{}-{id}", std::process::id()));
    Ok(parent.join(temp_name))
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
    if !allow_overwrite && fs::symlink_metadata(destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }
    fs::rename(temp_path, destination)
        .map_err(|error| format!("Could not move edited image into place: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{
        aspect_locked_height, aspect_locked_width, commit_temporary_save,
        default_edited_output_path, temporary_save_path, CanvasPoint, CropRect, EditColor,
        EditDocument, EditOp,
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
            CropRect::from_points(CanvasPoint::new(10.0, 10.0), CanvasPoint::new(10.0, 50.0), 100, 100),
            None
        );
        assert_eq!(
            CropRect::from_points(CanvasPoint::new(f64::NAN, 0.0), CanvasPoint::new(50.0, 50.0), 100, 100),
            None
        );
    }

    #[test]
    fn edit_document_tracks_dimensions_undo_redo_and_reset() {
        let mut doc = EditDocument::new(1920, 1080);
        assert!(!doc.is_dirty());
        assert_eq!(doc.current_dimensions(), (1920, 1080));

        doc.push(EditOp::Rotate90Cw);
        assert_eq!(doc.current_dimensions(), (1080, 1920));

        doc.push(EditOp::Crop(CropRect {
            x: 100,
            y: 200,
            width: 500,
            height: 600,
        }));
        assert_eq!(doc.current_dimensions(), (500, 600));

        doc.push(EditOp::Resize {
            width: 250,
            height: 300,
        });
        assert_eq!(doc.current_dimensions(), (250, 300));

        assert!(doc.undo());
        assert_eq!(doc.current_dimensions(), (500, 600));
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
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert_eq!(doc.current_dimensions(), (1920, 1080));
    }

    #[test]
    fn computes_aspect_locked_resize_dimensions() {
        assert_eq!(aspect_locked_height(1920, 1080, 960), 540);
        assert_eq!(aspect_locked_width(1920, 1080, 540), 960);
        assert_eq!(aspect_locked_height(100, 100, 0), 1);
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
