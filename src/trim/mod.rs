//! Shared trim model, waveform extraction, and GStreamer export pipelines.

mod model;

pub use model::{
    commit_temporary_export, default_output_path, format_timestamp_tenths, temporary_export_path,
    TrimMode, TrimRange, MIN_SELECTION_NS,
};
