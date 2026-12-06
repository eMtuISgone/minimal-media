//! Shared trim model, waveform extraction, and GStreamer export pipelines.

mod model;
mod waveform;

pub use model::{
    commit_temporary_export, default_output_path, format_timestamp_tenths, temporary_export_path,
    TrimMode, TrimRange, MIN_SELECTION_NS,
};
pub use waveform::{
    extract_waveform_sync, WaveformData, WaveformJob, WaveformPeak, DEFAULT_WAVEFORM_BUCKETS,
};
