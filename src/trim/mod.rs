//! Shared trim model, waveform extraction, and GStreamer export pipelines.

mod export;
mod model;
mod waveform;

pub use export::{
    export_audio_sync, probe_audio_export_capabilities, ExportJob, ExportRequest,
    FormatExportCapabilities, ModeAvailability,
};
pub use model::{
    commit_temporary_export, default_output_path, format_timestamp_tenths, temporary_export_path,
    TrimMode, TrimRange, MIN_SELECTION_NS,
};
pub use waveform::{
    extract_waveform_sync, WaveformData, WaveformJob, WaveformPeak, DEFAULT_WAVEFORM_BUCKETS,
};
