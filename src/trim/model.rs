//! Shared trim range model and safe output-path helpers for audio and video.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Minimum allowed span between start and end markers (100 ms).
pub const MIN_SELECTION_NS: u64 = 100_000_000;

/// Export strategy for trimming media.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimMode {
    /// Parse and remux without re-encoding (cuts at frame/keyframe boundaries).
    FastCut,
    /// Decode, re-encode, and mux for exact cut points.
    AccurateCut,
}

/// A validated `[start_ns, end_ns]` trim selection within a media duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimRange {
    duration_ns: u64,
    start_ns: u64,
    end_ns: u64,
}

impl TrimRange {
    /// Creates a full-duration range for a media item. Returns `None` if
    /// `duration_ns` is zero.
    pub fn new(duration_ns: u64) -> Option<Self> {
        if duration_ns == 0 {
            return None;
        }
        Some(Self {
            duration_ns,
            start_ns: 0,
            end_ns: duration_ns,
        })
    }

    pub fn duration_ns(&self) -> u64 {
        self.duration_ns
    }

    pub fn start_ns(&self) -> u64 {
        self.start_ns
    }

    pub fn end_ns(&self) -> u64 {
        self.end_ns
    }

    pub fn selected_duration_ns(&self) -> u64 {
        self.end_ns.saturating_sub(self.start_ns)
    }

    pub fn is_full_duration(&self) -> bool {
        self.start_ns == 0 && self.end_ns == self.duration_ns
    }

    /// Moves the start marker, clamped so at least `MIN_SELECTION_NS` (or the
    /// full duration for shorter clips) remains before the end marker.
    pub fn set_start_ns(&mut self, start_ns: u64) {
        let min_span = MIN_SELECTION_NS.min(self.duration_ns);
        let max_start = self.end_ns.saturating_sub(min_span);
        self.start_ns = start_ns.min(max_start);
    }

    /// Moves the end marker, clamped within `[start + min_span, duration]`.
    pub fn set_end_ns(&mut self, end_ns: u64) {
        let min_span = MIN_SELECTION_NS.min(self.duration_ns);
        let min_end = self.start_ns.saturating_add(min_span).min(self.duration_ns);
        self.end_ns = end_ns.clamp(min_end, self.duration_ns);
    }

    /// Resets the selection back to the full media duration.
    pub fn reset(&mut self) {
        self.start_ns = 0;
        self.end_ns = self.duration_ns;
    }

    pub fn start_fraction(&self) -> f64 {
        self.start_ns as f64 / self.duration_ns as f64
    }

    pub fn end_fraction(&self) -> f64 {
        self.end_ns as f64 / self.duration_ns as f64
    }

    /// Converts a normalized `0.0..=1.0` timeline fraction into nanoseconds.
    pub fn position_from_fraction(&self, fraction: f64) -> u64 {
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        ((clamped * self.duration_ns as f64).round() as u64).min(self.duration_ns)
    }
}

/// Chronological kept intervals. A shorter duration can hide every range.
#[derive(Default)]
pub(super) struct Selection {
    pub ranges: Vec<TrimRange>,
    pub active: usize,
    pub duration: Option<u64>,
    // Keep absolute boundaries through transient duration corrections.
    unclipped: Option<Vec<TrimRange>>,
}

impl Selection {
    pub fn reset(&mut self, duration: Option<u64>) {
        self.duration = duration.filter(|&d| d > 0);
        self.ranges = self.duration.and_then(TrimRange::new).into_iter().collect();
        self.unclipped = None;
        self.active = 0;
    }

    /// Return true if the user should review the adjusted selection.
    pub fn update_duration(&mut self, duration: u64) -> bool {
        if self.duration.is_none()
            || (self.unclipped.is_none()
                && self.ranges.len() == 1
                && self.ranges[0].is_full_duration())
        {
            self.reset(Some(duration));
            return false;
        }
        self.duration = Some(duration);
        let restored = self.unclipped.take();
        let changed = restored.is_some();
        if let Some(original) = restored {
            self.ranges = original;
        }
        if self.ranges.iter().any(|r| r.end_ns > duration) {
            self.unclipped = Some(self.ranges.clone());
        }
        self.ranges.retain_mut(|r| {
            r.duration_ns = duration;
            r.end_ns = r.end_ns.min(duration);
            r.start_ns < r.end_ns
        });
        self.active = self.active.min(self.ranges.len().saturating_sub(1));
        changed || self.unclipped.is_some()
    }

    pub fn current(&self) -> Option<TrimRange> {
        self.ranges.get(self.active).copied()
    }

    pub fn total(&self) -> u64 {
        self.ranges
            .iter()
            .map(TrimRange::selected_duration_ns)
            .sum()
    }

    pub fn bounds(&self) -> Option<TrimRange> {
        Some(TrimRange {
            end_ns: self.ranges.last()?.end_ns,
            ..*self.ranges.first()?
        })
    }

    fn gaps(&self) -> impl Iterator<Item = TrimRange> + '_ {
        let duration_ns = self.current().map_or(0, |r| r.duration_ns);
        let mut start_ns = 0;
        self.ranges
            .iter()
            .map(|r| (r.start_ns, r.end_ns))
            .chain(std::iter::once((duration_ns, duration_ns)))
            .filter_map(move |(end_ns, next)| {
                let gap = TrimRange {
                    duration_ns,
                    start_ns,
                    end_ns,
                };
                start_ns = next;
                (gap.start_ns < gap.end_ns).then_some(gap)
            })
    }

    pub fn next_gap(&self) -> Option<TrimRange> {
        let end = self.current()?.end_ns;
        self.gaps()
            .filter(|r| r.selected_duration_ns() >= MIN_SELECTION_NS)
            .min_by_key(|r| (r.start_ns < end, r.start_ns))
    }

    pub fn add(&mut self) {
        if let Some(mut gap) = self.next_gap() {
            let space = gap.selected_duration_ns() / 3;
            if space >= MIN_SELECTION_NS {
                if self.current().is_some_and(|r| gap.start_ns >= r.end_ns) {
                    gap.start_ns += space;
                } else {
                    gap.end_ns -= space;
                }
            }
            self.active = self.ranges.partition_point(|r| r.end_ns <= gap.start_ns);
            self.unclipped = None;
            self.ranges.insert(self.active, gap);
        }
    }

    pub fn remove(&mut self) {
        if self.ranges.len() > 1 {
            self.unclipped = None;
            self.ranges.remove(self.active);
            self.active = self.active.min(self.ranges.len() - 1);
        }
    }

    pub fn invert(&mut self) {
        // Preserve exact complements, even a short remainder at a file edge.
        let gaps: Vec<_> = self.gaps().collect();
        if !gaps.is_empty() {
            self.unclipped = None;
            self.ranges = gaps;
            self.active = 0;
        }
    }

    pub fn set_boundary(&mut self, start: bool, position: u64) -> Option<u64> {
        let i = self.active;
        let r = self.current()?;
        let span = MIN_SELECTION_NS.min(r.selected_duration_ns());
        let left = if i == 0 { 0 } else { self.ranges[i - 1].end_ns };
        let right = self.ranges.get(i + 1).map_or(r.duration_ns, |n| n.start_ns);
        self.unclipped = None;
        let current = &mut self.ranges[i];
        if start {
            current.start_ns = position.clamp(left, r.end_ns - span);
            Some(current.start_ns)
        } else {
            current.end_ns = position.clamp(r.start_ns + span, right);
            Some(current.end_ns)
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    const S: u64 = 1_000_000_000;
    #[test]
    fn duration_changes_keep_absolute_cuts() {
        let mut s = Selection::default();
        s.reset(Some(6 * S));
        s.update_duration(8 * S);
        assert_eq!(s.total(), 8 * S);
        s.set_boundary(true, S);
        s.set_boundary(false, 5 * S);
        assert!(!s.update_duration(10 * S));
        assert_eq!(s.total(), 4 * S);
        assert!(s.update_duration(3 * S));
        assert_eq!(s.total(), 2 * S);
        assert_eq!(s.current().unwrap().start_ns(), S);
    }

    #[test]
    fn duration_corrections_never_select_unrequested_media() {
        let mut s = Selection::default();
        s.reset(Some(100 * S));
        s.set_boundary(true, 90 * S);
        s.set_boundary(false, 95 * S);
        assert!(s.update_duration(80 * S));
        assert!(s.bounds().is_none());
        assert!(s.update_duration(81 * S));
        assert!(s.bounds().is_none());
        s.update_duration(100 * S);
        assert_eq!(s.total(), 5 * S);
        s.reset(Some(100 * S));
        s.set_boundary(false, 75 * S);
        s.update_duration(70 * S);
        s.update_duration(100 * S);
        assert_eq!(s.total(), 75 * S);
        s.update_duration(70 * S);
        s.set_boundary(false, 50 * S);
        s.update_duration(100 * S);
        assert_eq!(s.total(), 50 * S);
    }

    #[test]
    fn selections_clamp_to_neighbors_and_invert_exactly() {
        let mut s = Selection::default();
        s.reset(Some(10 * S));
        s.set_boundary(true, S);
        s.set_boundary(false, 3 * S);
        s.add();
        assert_eq!(s.active, 1);
        assert_eq!(s.set_boundary(true, 0), Some(3 * S));
        s.set_boundary(true, 5 * S);
        s.set_boundary(false, 9 * S);
        s.active = 0;
        assert_eq!(s.set_boundary(false, 10 * S), Some(5 * S));
        s.set_boundary(false, 3 * S);
        assert_eq!(s.total(), 6 * S);
        let before = s.ranges.clone();
        s.invert();
        assert_eq!(s.total(), 4 * S);
        assert_eq!(s.ranges.len(), 3);
        s.invert();
        assert_eq!(s.ranges, before);
        s.remove();
        assert_eq!(s.current().unwrap().start_ns(), 5 * S);
    }
    #[test]
    fn short_edges_and_full_selection_are_safe() {
        let mut s = Selection::default();
        s.reset(Some(S));
        s.invert();
        assert_eq!(s.total(), S);
        s.set_boundary(true, 5_000_000);
        s.invert();
        assert_eq!(s.total(), 5_000_000);
        s.set_boundary(false, 0);
        assert_eq!(s.total(), 5_000_000);
        s.invert();
        assert_eq!(s.total(), 995_000_000);
    }
}

/// Builds the default non-destructive export path (`original_trimmed.ext`) in
/// the same directory as `source`.
pub fn default_output_path(source: &Path) -> PathBuf {
    let parent = source.parent().unwrap_or(Path::new(""));
    let stem = source.file_stem().unwrap_or_else(|| OsStr::new("trimmed"));
    let ext = source.extension();
    parent.join(crate::atomic_output::copy_name(stem, "_trimmed", ext))
}

/// Verifies that `destination` preserves `source`'s extension (ASCII
/// case-insensitively) when `source` has one, preventing mismatched containers
/// such as writing MP3 audio into a `.wav` filename.
pub fn validate_export_extension(source: &Path, destination: &Path) -> Result<(), String> {
    let Some(source_ext) = source.extension().and_then(|ext| ext.to_str()) else {
        return Ok(());
    };
    let dest_ext = destination.extension().and_then(|ext| ext.to_str());
    if dest_ext.is_some_and(|ext| ext.eq_ignore_ascii_case(source_ext)) {
        Ok(())
    } else {
        Err(format!(
            "Destination filename must end with .{source_ext} to match the source format."
        ))
    }
}

/// Returns a unique temporary file path in the same directory as `destination`
/// so the final rename is atomic on the same filesystem.
pub fn temporary_export_path(destination: &Path) -> Result<PathBuf, String> {
    crate::atomic_output::temporary_path(destination)
}

/// Atomically moves a completed temporary export into `destination`.
///
/// Refuses to overwrite an existing file or symlink unless `allow_overwrite`
/// was explicitly confirmed in the UI.
pub fn commit_temporary_export(
    temp_path: &Path,
    destination: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    crate::atomic_output::commit(temp_path, destination, allow_overwrite)
}

/// Formats a nanosecond timestamp as `m:ss.d` (or `h:mm:ss.d` for >= 1 hour).
pub fn format_timestamp_tenths(ns: u64) -> String {
    let total_tenths = ns.saturating_add(50_000_000) / 100_000_000;
    let tenths = total_tenths % 10;
    let total_seconds = total_tenths / 10;
    let seconds = total_seconds % 60;
    let total_minutes = total_seconds / 60;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;

    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{tenths}")
    } else {
        format!("{minutes}:{seconds:02}.{tenths}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        commit_temporary_export, default_output_path, format_timestamp_tenths,
        temporary_export_path, validate_export_extension, TrimRange, MIN_SELECTION_NS,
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
                "minimal-media-trim-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create trim test dir");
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
    fn rejects_zero_duration() {
        assert_eq!(TrimRange::new(0), None);
    }

    #[test]
    fn clamps_start_and_end_with_minimum_selection_span() {
        let mut range = TrimRange::new(10_000_000_000).expect("valid range");
        assert!(range.is_full_duration());
        assert_eq!(range.selected_duration_ns(), 10_000_000_000);

        range.set_start_ns(9_950_000_000);
        assert_eq!(range.start_ns(), 10_000_000_000 - MIN_SELECTION_NS);
        assert!(!range.is_full_duration());

        range.set_start_ns(2_000_000_000);
        range.set_end_ns(2_010_000_000);
        assert_eq!(range.end_ns(), 2_000_000_000 + MIN_SELECTION_NS);

        range.set_end_ns(25_000_000_000);
        assert_eq!(range.end_ns(), 10_000_000_000);

        range.reset();
        assert!(range.is_full_duration());
    }

    #[test]
    fn handles_durations_shorter_than_minimum_span() {
        let mut range = TrimRange::new(50_000_000).expect("short clip");
        range.set_start_ns(25_000_000);
        assert_eq!(range.start_ns(), 0);
        range.set_end_ns(10_000_000);
        assert_eq!(range.end_ns(), 50_000_000);
    }

    #[test]
    fn converts_fractions_and_handles_non_finite_values() {
        let mut range = TrimRange::new(20_000_000_000).expect("valid range");
        range.set_start_ns(5_000_000_000);
        range.set_end_ns(15_000_000_000);

        assert!((range.start_fraction() - 0.25).abs() < 1e-6);
        assert!((range.end_fraction() - 0.75).abs() < 1e-6);
        assert_eq!(range.position_from_fraction(0.5), 10_000_000_000);
        assert_eq!(range.position_from_fraction(-1.0), 0);
        assert_eq!(range.position_from_fraction(2.0), 20_000_000_000);
        assert_eq!(range.position_from_fraction(f64::NAN), 0);
    }

    #[test]
    fn builds_default_trimmed_output_paths() {
        assert_eq!(
            default_output_path(Path::new("/music/song.flac")),
            PathBuf::from("/music/song_trimmed.flac")
        );
        assert_eq!(
            default_output_path(Path::new("/music/take.01.mp3")),
            PathBuf::from("/music/take.01_trimmed.mp3")
        );
        assert_eq!(
            default_output_path(Path::new("/music/recording")),
            PathBuf::from("/music/recording_trimmed")
        );
    }

    #[test]
    fn validates_matching_and_mismatched_export_extensions() {
        assert!(validate_export_extension(
            Path::new("/music/song.mp3"),
            Path::new("/music/song_trimmed.MP3"),
        )
        .is_ok());
        assert!(validate_export_extension(
            Path::new("/music/song.mp3"),
            Path::new("/music/song_trimmed.wav"),
        )
        .is_err());
        assert!(validate_export_extension(
            Path::new("/music/song.flac"),
            Path::new("/music/song_trimmed"),
        )
        .is_err());
        assert!(validate_export_extension(
            Path::new("/music/recording"),
            Path::new("/music/recording_trimmed"),
        )
        .is_ok());
    }

    #[test]
    fn creates_unique_sibling_temp_paths_and_commits_safely() {
        let dir = TestDir::new();
        let destination = dir.path().join("song_trimmed.flac");
        let temp_a = temporary_export_path(&destination).expect("temp path a");
        let temp_b = temporary_export_path(&destination).expect("temp path b");

        assert_eq!(temp_a.parent(), Some(dir.path()));
        assert_ne!(temp_a, temp_b);

        fs::write(&temp_a, b"trimmed-audio").expect("write temp file");
        commit_temporary_export(&temp_a, &destination, false).expect("commit export");
        assert!(!temp_a.exists());
        assert_eq!(
            fs::read(&destination).expect("read destination"),
            b"trimmed-audio"
        );
    }

    #[test]
    fn refuses_overwrite_without_explicit_confirmation() {
        let dir = TestDir::new();
        let destination = dir.path().join("existing.mp3");
        fs::write(&destination, b"original").expect("write original");

        let temp = temporary_export_path(&destination).expect("temp path");
        fs::write(&temp, b"replacement").expect("write replacement");

        let error = commit_temporary_export(&temp, &destination, false)
            .expect_err("must refuse unconfirmed overwrite");
        assert!(error.contains("already exists"));
        assert_eq!(
            fs::read(&destination).expect("original intact"),
            b"original"
        );

        commit_temporary_export(&temp, &destination, true).expect("confirmed overwrite succeeds");
        assert_eq!(fs::read(&destination).expect("overwritten"), b"replacement");
    }

    #[test]
    fn formats_timestamps_with_tenths_of_a_second() {
        assert_eq!(format_timestamp_tenths(0), "0:00.0");
        assert_eq!(format_timestamp_tenths(59_949_999_999), "0:59.9");
        assert_eq!(format_timestamp_tenths(59_950_000_000), "1:00.0");
        assert_eq!(format_timestamp_tenths(65_400_000_000), "1:05.4");
        assert_eq!(format_timestamp_tenths(3_723_900_000_000), "1:02:03.9");
    }
}
