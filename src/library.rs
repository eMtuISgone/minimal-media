//! Directory scanning, media-kind detection, natural sorting and navigation.
//!
//! The library stores paths and media kinds only. It does not decode files or
//! read their contents; image decoding is delegated to the image-viewer layer.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

// Keep paths passed to GIO and the library in the same form. On Windows,
// canonicalize returns verbatim paths even for ordinary local files.
pub(crate) fn canonical_media_path(path: &Path) -> io::Result<PathBuf> {
    let resolved = fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(raw) = resolved.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        let candidate = match raw.strip_prefix(r"UNC\") {
            Some(share) => PathBuf::from(format!(r"\\{share}")),
            None => PathBuf::from(raw),
        };
        // Preserve verbatim paths when Win32 normalization changes the target.
        if candidate.is_absolute() && fs::canonicalize(&candidate).as_ref().ok() == Some(&resolved)
        {
            return Ok(candidate);
        }
    }
    Ok(resolved)
}

// Resolve parent directory aliases only after rejecting a symlink at the leaf.
#[cfg(any(feature = "image-edit", feature = "trim"))]
pub(crate) fn checked_destination(path: &Path) -> Result<(PathBuf, Option<FileVersion>), String> {
    let version = FileVersion::destination(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let resolved = if version.is_some() {
        canonical_media_path(path)
    } else {
        let name = path.file_name().ok_or("Choose a file name.")?;
        canonical_media_path(parent).map(|dir| dir.join(name))
    }
    .map_err(|e| e.to_string())?;
    if FileVersion::destination(&resolved)? != version {
        return Err("Destination changed. Choose the file again.".into());
    }
    Ok((resolved, version))
}

/// The media category inferred from a file's extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Audio,
    Video,
}

/// A supported media file found in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItem {
    pub path: PathBuf,
    pub kind: MediaKind,
}

/// A non-recursive, naturally sorted collection of media files.
#[derive(Debug, Clone)]
pub struct MediaLibrary {
    directory: PathBuf,
    items: Vec<MediaItem>,
    current_index: Option<usize>,
    looping: bool,
}

impl MediaLibrary {
    /// Resolves `file_path` (including a symbolic link), scans the directory
    /// containing the real target, and selects that file when its extension
    /// is supported and it can be found in the scan.
    ///
    /// A bare filename (for example, `photo.jpg`) is resolved from the current
    /// working directory. Unsupported files are not selected.
    pub fn from_file(file_path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_file_cancellable(file_path.as_ref(), || false)
    }

    pub(crate) fn from_file_cancellable(
        file_path: &Path,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Self> {
        check_cancelled(&cancelled)?;
        // Resolve a symlink before scanning so a file opened through a link
        // selects its real directory entry. The viewer then navigates the
        // directory that contains the actual target file.
        let canonical_path = canonical_media_path(file_path)?;
        if !fs::metadata(&canonical_path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the supplied path is not a regular file",
            ));
        }
        let file_name = canonical_path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the supplied path does not contain a filename",
            )
        })?;
        let directory = canonical_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Self::scan_directory_with_current(directory, Some(file_name), cancelled)
    }

    /// Scans only the immediate children of `directory`.
    ///
    /// An error opening the directory is returned to the caller. Individual
    /// entries that cannot be inspected are skipped so one inaccessible or
    /// disappearing entry does not abort the entire scan.
    pub fn scan_directory(directory: impl AsRef<Path>) -> io::Result<Self> {
        Self::scan_directory_with_current(directory.as_ref(), None, || false)
    }

    fn scan_directory_with_current(
        directory: &Path,
        selected_name: Option<&OsStr>,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Self> {
        let mut entries = Vec::new();

        for (index, entry_result) in fs::read_dir(directory)?.enumerate() {
            if index % 64 == 0 {
                check_cancelled(&cancelled)?;
            }
            let Ok(entry) = entry_result else {
                continue;
            };

            // Reject unrelated names before asking the filesystem for type
            // information. file_type does not follow symlinks and can often
            // use the directory entry directly, without a separate stat.
            let name = entry.file_name();
            let Some(kind) = detect_media_kind(Path::new(&name)) else {
                continue;
            };
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }

            entries.push((name, kind));
        }

        // Each name is unique within this directory. Sort just the names to
        // avoid walking the same parent path on every comparison.
        check_cancelled(&cancelled)?;
        entries.sort_unstable_by(|a, b| compare_names(&a.0, &b.0));
        check_cancelled(&cancelled)?;
        let current_index = selected_name.and_then(|selected| {
            entries
                .binary_search_by(|(name, _)| compare_names(name, selected))
                .ok()
        });
        let items = entries
            .into_iter()
            .map(|(name, kind)| MediaItem {
                path: directory.join(name),
                kind,
            })
            .collect();

        Ok(Self {
            directory: directory.to_path_buf(),
            items,
            current_index,
            looping: false,
        })
    }

    /// Insert a newly published, canonical path without rescanning the folder.
    #[cfg(any(feature = "image-edit", feature = "trim"))]
    pub(crate) fn include_saved_media(&mut self, path: &Path) {
        let Some(name) = path.file_name() else {
            return;
        };
        let Some(kind) = detect_media_kind(path) else {
            return;
        };
        if path.parent() != Some(&self.directory) {
            return;
        }
        let Err(index) = self.items.binary_search_by(|item| {
            compare_names(item.path.file_name().unwrap_or_default(), name)
        }) else {
            return;
        };
        self.items.insert(
            index,
            MediaItem {
                path: path.to_owned(),
                kind,
            },
        );
        if let Some(current) = &mut self.current_index {
            if *current >= index {
                *current += 1;
            }
        }
    }

    /// Re-scans the original directory, preserving the current path when it
    /// still exists. No filesystem watcher or background task is used.
    pub fn refresh(&mut self) -> io::Result<()> {
        let selected_name = self.current().and_then(|item| item.path.file_name());
        let mut refreshed =
            Self::scan_directory_with_current(&self.directory, selected_name, || false)?;
        refreshed.looping = self.looping;
        *self = refreshed;
        Ok(())
    }

    /// Removes `path` from the in-memory collection (for example after moving
    /// it to the system trash) and selects the next neighbor—or the previous
    /// item if the last item was removed.
    pub fn remove_path_and_select_neighbor(&mut self, path: &Path) -> Option<MediaItem> {
        let removed_index = self.items.iter().position(|item| item.path == path)?;
        self.items.remove(removed_index);

        if self.items.is_empty() {
            self.current_index = None;
            return None;
        }

        let next_index = match self.current_index {
            Some(current) if current == removed_index => removed_index.min(self.items.len() - 1),
            Some(current) if current > removed_index => current - 1,
            Some(current) => current.min(self.items.len() - 1),
            None => return None,
        };
        self.current_index = Some(next_index);
        self.items.get(next_index).cloned()
    }

    /// Returns the directory used for this collection.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Returns the naturally sorted media items.
    pub fn items(&self) -> &[MediaItem] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the selected item, if the opened file was present in the scan.
    pub fn current(&self) -> Option<&MediaItem> {
        self.current_index.and_then(|index| self.items.get(index))
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn is_first(&self) -> bool {
        self.current_index == Some(0)
    }

    pub fn is_last(&self) -> bool {
        self.current_index == self.items.len().checked_sub(1) && self.current_index.is_some()
    }

    pub fn can_go_previous(&self) -> bool {
        self.peek_previous().is_some()
    }

    pub fn can_go_next(&self) -> bool {
        self.next_index().is_some()
    }

    /// Selects and returns the previous item. Returns `None` at the first
    /// item unless looping is enabled.
    pub fn previous_item(&mut self) -> Option<&MediaItem> {
        self.current_index = Some(self.previous_index()?);
        self.current()
    }

    pub(crate) fn peek_previous(&self) -> Option<&MediaItem> {
        self.items.get(self.previous_index()?)
    }

    fn previous_index(&self) -> Option<usize> {
        let index = self.current_index?;
        let previous_index = if index > 0 {
            index - 1
        } else if self.looping && self.items.len() > 1 {
            self.items.len() - 1
        } else {
            return None;
        };

        Some(previous_index)
    }

    fn next_index(&self) -> Option<usize> {
        let index = self.current_index?;
        if index + 1 < self.items.len() {
            Some(index + 1)
        } else {
            (self.looping && self.items.len() > 1).then_some(0)
        }
    }

    pub(crate) fn peek_next(&self) -> Option<&MediaItem> {
        self.items.get(self.next_index()?)
    }

    /// Advance with the same wrapping rules used for prefetch.
    pub fn next_item(&mut self) -> Option<&MediaItem> {
        self.current_index = Some(self.next_index()?);
        self.current()
    }

    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    pub fn is_looping(&self) -> bool {
        self.looping
    }
}

/// Detects a media category from the extension only; file contents are never
/// inspected. Extension matching is ASCII case-insensitive.
pub fn detect_media_kind(path: &Path) -> Option<MediaKind> {
    let extension = path.extension()?.to_str()?;

    if [
        "jpg", "jpeg", "png", "webp", "bmp", "gif", "svg", "heic", "heif", "jxl", "avif", "tif",
        "tiff",
    ]
    .iter()
    .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        Some(MediaKind::Image)
    } else if ["mp3", "flac", "wav", "ogg", "aac"]
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        Some(MediaKind::Audio)
    } else if ["mp4", "mkv", "avi", "mov"]
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        Some(MediaKind::Video)
    } else {
        None
    }
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn compare_names(left_name: &OsStr, right_name: &OsStr) -> Ordering {
    natural_cmp(&left_name.to_string_lossy(), &right_name.to_string_lossy())
        // Keep ordering deterministic when names differ only by ASCII case,
        // or when distinct non-UTF-8 names have the same lossy representation.
        .then_with(|| left_name.cmp(right_name))
}

/// Compares names naturally without parsing numbers or allocating temporary
/// strings. Digit runs are compared by significant length and then bytes;
/// other characters use an ASCII-case-insensitive byte comparison.
fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let (mut left_index, mut right_index) = (0, 0);

    while left_index < left.len() && right_index < right.len() {
        if left[left_index].is_ascii_digit() && right[right_index].is_ascii_digit() {
            let left_start = left_index;
            let right_start = right_index;

            while left_index < left.len() && left[left_index].is_ascii_digit() {
                left_index += 1;
            }
            while right_index < right.len() && right[right_index].is_ascii_digit() {
                right_index += 1;
            }

            let ordering = compare_digit_runs(
                &left[left_start..left_index],
                &right[right_start..right_index],
            );
            if ordering != Ordering::Equal {
                return ordering;
            }
        } else {
            let ordering = left[left_index]
                .to_ascii_lowercase()
                .cmp(&right[right_index].to_ascii_lowercase());
            if ordering != Ordering::Equal {
                return ordering;
            }
            left_index += 1;
            right_index += 1;
        }
    }

    (left.len() - left_index).cmp(&(right.len() - right_index))
}

fn compare_digit_runs(left: &[u8], right: &[u8]) -> Ordering {
    let left_significant_start = left
        .iter()
        .position(|digit| *digit != b'0')
        .unwrap_or(left.len() - 1);
    let right_significant_start = right
        .iter()
        .position(|digit| *digit != b'0')
        .unwrap_or(right.len() - 1);
    let left_significant = &left[left_significant_start..];
    let right_significant = &right[right_significant_start..];

    left_significant
        .len()
        .cmp(&right_significant.len())
        .then_with(|| left_significant.cmp(right_significant))
        // Equal numeric values sort with fewer leading zeroes first.
        .then_with(|| left.len().cmp(&right.len()))
}

/// Cheap snapshot for individual open files, never for an entire directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}

impl FileVersion {
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let meta =
            fs::metadata(path).map_err(|e| format!("Cannot check {}: {e}", path.display()))?;
        Self::from_metadata(&meta)
    }

    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().map_err(|e| e.to_string())?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.creation_time(),
        })
    }

    pub(crate) fn check(self, path: &Path) -> Result<(), String> {
        if Self::read(path)? != self {
            return Err(format!(
                "{} changed on disk. Reopen it or choose another destination.",
                path.display()
            ));
        }
        Ok(())
    }

    pub(crate) fn destination(path: &Path) -> Result<Option<Self>, String> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => Self::from_metadata(&meta).map(Some),
            Ok(_) => Err("Choose a regular file or a new name.".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Could not check destination: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_media_kind, MediaKind, MediaLibrary};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_DIR_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let id = NEXT_TEMP_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("minimal-media-test-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).expect("create test directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn add_file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, contents).expect("create test media file");
            path
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn item_names(library: &MediaLibrary) -> Vec<String> {
        library
            .items()
            .iter()
            .map(|item| {
                item.path
                    .file_name()
                    .expect("media item has a filename")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn detects_supported_extensions_case_insensitively() {
        for image_name in [
            "photo.JPG",
            "photo.jpeg",
            "photo.webp",
            "photo.bmp",
            "photo.png",
            "vector.SVG",
            "iphone.heic",
            "camera.HEIF",
            "modern.jxl",
            "hdr.AVIF",
            "scan.tif",
            "scan.TIFF",
            "anim.gif",
        ] {
            assert_eq!(
                detect_media_kind(Path::new(image_name)),
                Some(MediaKind::Image),
                "expected {image_name} to be detected as Image"
            );
        }
        assert_eq!(
            detect_media_kind(Path::new("track.FLAC")),
            Some(MediaKind::Audio)
        );
        assert_eq!(
            detect_media_kind(Path::new("track.ogg")),
            Some(MediaKind::Audio)
        );
        assert_eq!(
            detect_media_kind(Path::new("track.wav")),
            Some(MediaKind::Audio)
        );
        assert_eq!(
            detect_media_kind(Path::new("track.aac")),
            Some(MediaKind::Audio)
        );
        assert_eq!(
            detect_media_kind(Path::new("track.mp3")),
            Some(MediaKind::Audio)
        );
        assert_eq!(
            detect_media_kind(Path::new("movie.MP4")),
            Some(MediaKind::Video)
        );
        assert_eq!(
            detect_media_kind(Path::new("movie.mkv")),
            Some(MediaKind::Video)
        );
        assert_eq!(
            detect_media_kind(Path::new("movie.avi")),
            Some(MediaKind::Video)
        );
        assert_eq!(
            detect_media_kind(Path::new("movie.mov")),
            Some(MediaKind::Video)
        );
        assert_eq!(detect_media_kind(Path::new("notes.txt")), None);
        assert_eq!(detect_media_kind(Path::new("extensionless")), None);
    }

    #[test]
    fn remove_path_and_select_neighbor_advances_and_handles_last_item() {
        let directory = TestDirectory::new();
        let first = directory.add_file("img1.png", b"");
        let second = directory.add_file("img2.png", b"");
        let third = directory.add_file("img3.png", b"");

        let mut library = MediaLibrary::from_file(&second).expect("scan directory");
        let next = library
            .remove_path_and_select_neighbor(&second)
            .expect("selects third after removing middle");
        assert_eq!(next.path, third);
        assert_eq!(library.len(), 2);

        let prev = library
            .remove_path_and_select_neighbor(&third)
            .expect("falls back to first after removing last");
        assert_eq!(prev.path, first);
        assert_eq!(library.len(), 1);

        assert!(library.remove_path_and_select_neighbor(&first).is_none());
        assert!(library.is_empty());
        assert!(library.current().is_none());
    }

    #[test]
    fn scan_keeps_mixed_media_in_one_natural_filename_order() {
        let directory = TestDirectory::new();
        directory.add_file("image10.png", b"not decoded");
        directory.add_file("sound2.mp3", b"not decoded");
        directory.add_file("clip10.mp4", b"not decoded");
        directory.add_file("image2.png", b"not decoded");
        directory.add_file("clip2.mp4", b"not decoded");
        directory.add_file("notes.txt", b"ignored");

        let library = MediaLibrary::scan_directory(directory.path()).expect("scan directory");

        assert_eq!(
            item_names(&library),
            vec![
                "clip2.mp4".to_owned(),
                "clip10.mp4".to_owned(),
                "image2.png".to_owned(),
                "image10.png".to_owned(),
                "sound2.mp3".to_owned(),
            ]
        );
        assert_eq!(library.items()[0].kind, MediaKind::Video);
        assert_eq!(library.items()[2].kind, MediaKind::Image);
        assert_eq!(library.items()[4].kind, MediaKind::Audio);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_windows_paths_round_trip_through_gio() {
        use gtk::gio::prelude::*;
        let dir = TestDirectory::new();
        let file = dir.add_file("şehir fotoğrafı #1.png", b"");
        let library = MediaLibrary::from_file(&file).unwrap();
        let path = super::canonical_media_path(&file).unwrap();
        assert_eq!(library.current().unwrap().path, path);
        let uri = gtk::gio::File::for_path(&path).uri();
        assert_eq!(gtk::gio::File::for_uri(&uri).path().unwrap(), file);
    }

    #[test]
    fn from_file_selects_it_and_does_not_recurse() {
        let directory = TestDirectory::new();
        let nested = directory.path().join("nested");
        fs::create_dir(&nested).expect("create nested directory");
        let selected = directory.add_file("photo2.jpg", b"placeholder");
        directory.add_file("photo10.jpg", b"placeholder");
        fs::write(nested.join("nested.png"), b"placeholder").expect("create nested media");

        let library = MediaLibrary::from_file(&selected).expect("scan opened file directory");

        assert_eq!(
            library.current().map(|item| item.path.as_path()),
            Some(selected.as_path())
        );
        assert_eq!(library.current_index(), Some(0));
        assert_eq!(
            item_names(&library),
            vec!["photo2.jpg".to_owned(), "photo10.jpg".to_owned()]
        );
        assert_eq!(library.directory(), directory.path());
    }

    #[test]
    fn navigation_stops_at_boundaries_without_looping() {
        let directory = TestDirectory::new();
        directory.add_file("track1.mp3", b"");
        let selected = directory.add_file("track2.mp3", b"");
        directory.add_file("track3.mp3", b"");
        let mut library = MediaLibrary::from_file(selected).expect("scan directory");

        assert!(!library.is_first());
        assert!(!library.is_last());
        assert!(library.can_go_previous());
        assert!(library.can_go_next());
        assert_eq!(
            library
                .previous_item()
                .and_then(|item| item.path.file_name()),
            Some(std::ffi::OsStr::new("track1.mp3"))
        );
        assert!(library.is_first());
        assert!(!library.can_go_previous());
        assert_eq!(
            library.next_item().and_then(|item| item.path.file_name()),
            Some(std::ffi::OsStr::new("track2.mp3"))
        );
        assert_eq!(
            library.next_item().and_then(|item| item.path.file_name()),
            Some(std::ffi::OsStr::new("track3.mp3"))
        );
        assert!(library.is_last());
        assert!(!library.can_go_next());
        assert!(library.next_item().is_none());
        assert!(library.is_last());
    }

    #[test]
    fn looping_wraps_between_first_and_last_items() {
        let directory = TestDirectory::new();
        let selected = directory.add_file("track1.mp3", b"");
        directory.add_file("track2.mp3", b"");
        directory.add_file("track3.mp3", b"");
        let mut library = MediaLibrary::from_file(selected).expect("scan directory");
        library.set_looping(true);

        assert!(library.is_looping());
        assert_eq!(
            library
                .previous_item()
                .and_then(|item| item.path.file_name()),
            Some(std::ffi::OsStr::new("track3.mp3"))
        );
        assert!(library.is_last());
        assert_eq!(
            library.peek_next().unwrap().path.file_name().unwrap(),
            "track1.mp3"
        );
        assert!(library.is_last());
        assert_eq!(
            library.next_item().and_then(|item| item.path.file_name()),
            Some(std::ffi::OsStr::new("track1.mp3"))
        );
        assert!(library.is_first());
    }

    #[test]
    #[cfg(feature = "image-edit")]
    fn saved_images_keep_natural_order_and_current_selection() {
        let dir = TestDirectory::new();
        let selected = dir.add_file("pic10.jpg", b"");
        let mut library = MediaLibrary::from_file(&selected).unwrap();
        let saved = super::canonical_media_path(&dir.add_file("pic2.jpg", b"")).unwrap();
        library.include_saved_media(&saved);
        library.include_saved_media(&saved);
        library.include_saved_media(&TestDirectory::new().add_file("other.jpg", b""));
        assert_eq!(library.len(), 2);
        assert_eq!(library.current_index(), Some(1));
        assert_eq!(library.previous_item().unwrap().path, saved);
    }

    #[test]
    #[cfg(feature = "trim")]
    fn saved_clip_inserts_only_the_export_without_rescanning() {
        let dir = TestDirectory::new();
        let selected = dir.add_file("clip10.mp4", b"");
        let mut library = MediaLibrary::from_file(&selected).unwrap();
        dir.add_file("unrelated.wav", b"");
        let clip = super::canonical_media_path(&dir.add_file("clip2.mp4", b"")).unwrap();
        library.include_saved_media(&clip);
        library.include_saved_media(&clip);
        assert_eq!(library.len(), 2);
        assert_eq!(library.current_index(), Some(1));
        assert_eq!(library.previous_item().unwrap().path, clip);
    }

    #[test]
    fn refresh_updates_items_and_preserves_selection_and_looping() {
        let directory = TestDirectory::new();
        let selected = directory.add_file("photo2.jpg", b"");
        let mut library = MediaLibrary::from_file(selected.clone()).expect("scan directory");
        library.set_looping(true);
        directory.add_file("photo10.jpg", b"");

        library.refresh().expect("refresh directory");

        assert_eq!(library.len(), 2);
        assert_eq!(
            library.current().map(|item| item.path.as_path()),
            Some(selected.as_path())
        );
        assert!(library.is_looping());
    }

    #[test]
    fn ignores_directories_and_unsupported_files_but_does_not_read_media_contents() {
        let directory = TestDirectory::new();
        let nested = directory.path().join("folder.png");
        fs::create_dir(&nested).expect("create directory with media-looking extension");
        directory.add_file("document.txt", b"ignored");
        directory.add_file("corrupt.mp4", b"this is not a video");

        let library = MediaLibrary::scan_directory(directory.path()).expect("scan directory");

        assert_eq!(item_names(&library), vec!["corrupt.mp4".to_owned()]);
        assert_eq!(library.items()[0].kind, MediaKind::Video);
    }

    #[test]
    fn empty_collection_has_no_current_item_or_navigation() {
        let directory = TestDirectory::new();
        directory.add_file("readme.txt", b"ignored");
        let mut library = MediaLibrary::scan_directory(directory.path()).expect("scan directory");

        assert!(library.is_empty());
        assert!(library.current().is_none());
        assert!(!library.can_go_previous());
        assert!(!library.can_go_next());
        assert!(library.previous_item().is_none());
        assert!(library.next_item().is_none());
    }

    #[cfg(all(unix, any(feature = "image-edit", feature = "trim")))]
    #[test]
    fn destination_resolves_parent_but_rejects_leaf_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = TestDirectory::new();
        let real = dir.add_file("photo.png", b"old");
        let opened = super::FileVersion::read(&real).unwrap();
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias).unwrap();
        fs::write(&real, b"replacement").unwrap();
        let (resolved, version) = super::checked_destination(&alias.join("photo.png")).unwrap();
        assert_eq!(resolved, fs::canonicalize(&real).unwrap());
        assert_ne!(version, Some(opened));
        let leaf = dir.path().join("link.png");
        symlink(&real, &leaf).unwrap();
        assert!(super::checked_destination(&leaf).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn from_file_resolves_symlink_to_the_real_target_directory() {
        use std::os::unix::fs::symlink;

        let target_dir = TestDirectory::new();
        let link_dir = TestDirectory::new();
        let target = target_dir.add_file("target-image.png", b"not decoded here");
        let link = link_dir.path().join("opened-through-link.png");
        symlink(&target, &link).expect("create symbolic link");

        let links = MediaLibrary::scan_directory(link_dir.path()).expect("scan link directory");
        assert!(links.is_empty(), "directory scans must skip symlinks");

        let library = MediaLibrary::from_file(&link).expect("scan target directory");
        let current = library.current().expect("select canonical target");

        assert_eq!(
            current.path,
            fs::canonicalize(&target).expect("canonical target")
        );
        assert_eq!(library.directory(), target_dir.path());
    }

    #[test]
    fn from_file_with_unsupported_extension_has_no_current_item() {
        let directory = TestDirectory::new();
        directory.add_file("photo.png", b"");
        let unsupported = directory.add_file("notes.txt", b"text");

        let library = MediaLibrary::from_file(unsupported).expect("scan containing directory");

        assert_eq!(library.len(), 1);
        assert!(library.current().is_none());
        assert!(library.current_index().is_none());
    }

    #[test]
    fn from_file_returns_error_for_a_missing_path() {
        let directory = TestDirectory::new();
        let missing = directory.path().join("missing.png");

        let error = MediaLibrary::from_file(missing).expect_err("missing path must fail");

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn refresh_clears_selection_when_selected_file_was_removed() {
        let directory = TestDirectory::new();
        let selected = directory.add_file("photo2.png", b"");
        directory.add_file("photo10.png", b"");
        let mut library = MediaLibrary::from_file(&selected).expect("scan directory");
        library.set_looping(true);
        fs::remove_file(selected).expect("remove selected media");
        directory.add_file("photo20.png", b"");

        library.refresh().expect("refresh directory");

        assert_eq!(library.len(), 2);
        assert!(library.current().is_none());
        assert!(library.current_index().is_none());
        assert!(library.is_looping());
    }

    #[test]
    fn case_only_name_differences_have_deterministic_order() {
        use std::ffi::OsStr;

        let mut names = [OsStr::new("ab.png"), OsStr::new("AB.png")];
        names.sort_unstable_by(|a, b| super::compare_names(a, b));
        assert_eq!(names, [OsStr::new("AB.png"), OsStr::new("ab.png")]);
    }

    #[test]
    fn directory_scan_respects_filesystem_case_sensitivity() {
        let directory = TestDirectory::new();
        directory.add_file("ab.png", b"");
        // Case sensitivity can vary by directory even on the same OS.
        let alias = directory.path().join("AB.png").try_exists().unwrap();
        if !alias {
            directory.add_file("AB.png", b"");
        }

        let library = MediaLibrary::scan_directory(directory.path()).expect("scan directory");
        if alias {
            assert_eq!(item_names(&library), ["ab.png"]);
        } else {
            assert_eq!(item_names(&library), ["AB.png", "ab.png"]);
        }
    }

    #[test]
    fn looping_does_not_move_a_single_item_to_itself() {
        let directory = TestDirectory::new();
        let selected = directory.add_file("only.mp3", b"");
        let mut library = MediaLibrary::from_file(selected).expect("scan directory");
        library.set_looping(true);

        assert!(!library.can_go_previous());
        assert!(!library.can_go_next());
        assert!(library.previous_item().is_none());
        assert!(library.next_item().is_none());
        assert_eq!(library.current_index(), Some(0));
    }

    #[test]
    fn interrupted_open_does_not_publish_a_partial_library() {
        let dir = TestDirectory::new();
        let path = dir.add_file("first.jpg", b"");
        let calls = std::cell::Cell::new(0);
        let result = MediaLibrary::from_file_cancellable(&path, || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        });
        assert_eq!(
            result.expect_err("cancelled").kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            MediaLibrary::from_file(path).expect("retry").items().len(),
            1
        );
    }

    #[test]
    fn binary_search_selects_exact_name_in_natural_order() {
        let directory = TestDirectory::new();
        let names = ["a10.jpg", "a2.jpg", "a02.jpg", "a1.jpg", "a11.jpg"];
        for name in names {
            directory.add_file(name, b"");
        }
        for name in names {
            let library = MediaLibrary::from_file(directory.path().join(name)).expect("open");
            let selected = library.current().expect("selected item");
            assert_eq!(selected.path.file_name().expect("name"), name);
        }
    }

    #[test]
    fn natural_sort_handles_large_digit_runs_and_leading_zeroes() {
        let directory = TestDirectory::new();
        directory.add_file("file10000000000000000000000000000000000000000.png", b"");
        directory.add_file("file02.png", b"");
        directory.add_file("file2.png", b"");
        directory.add_file("file10.png", b"");

        let library = MediaLibrary::scan_directory(directory.path()).expect("scan directory");

        assert_eq!(
            item_names(&library),
            vec![
                "file2.png".to_owned(),
                "file02.png".to_owned(),
                "file10.png".to_owned(),
                "file10000000000000000000000000000000000000000.png".to_owned(),
            ]
        );
    }
}
