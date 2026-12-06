//! Shared trim model, waveform extraction, and GStreamer export pipelines.

mod export;
mod model;
mod view;
mod waveform;

pub use export::{
    export_audio_sync, probe_audio_export_capabilities, ExportJob, ExportRequest,
    FormatExportCapabilities, ModeAvailability,
};
pub use model::{
    commit_temporary_export, default_output_path, format_timestamp_tenths, temporary_export_path,
    validate_export_extension, TrimMode, TrimRange, MIN_SELECTION_NS,
};
pub use view::TrimPanel;
pub use waveform::{
    extract_waveform_sync, WaveformData, WaveformJob, WaveformPeak, DEFAULT_WAVEFORM_BUCKETS,
};
