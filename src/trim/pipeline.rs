//! Shared input, output and atomic publication for both trim engines.
use super::export::{ExportControl, ExportRequest};
use super::model::{temporary_export_path, validate_export_extension};
use crate::atomic_output::TempFileGuard;
use gstreamer as gst;
use gtk::gio::prelude::FileExt;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tracing::info;

pub(super) fn validate_destination(request: &ExportRequest) -> Result<(), String> {
    validate_export_extension(&request.source, &request.destination)?;
    if !request.allow_overwrite && fs::symlink_metadata(&request.destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }

    Ok(())
}

pub(super) fn decoder(source: &Path) -> Result<gst::Element, String> {
    let uri = gtk::gio::File::for_path(source).uri();
    gst::ElementFactory::make("uridecodebin")
        .property("uri", uri.as_str())
        .build()
        .map_err(|error| format!("Could not create uridecodebin: {error}"))
}

pub(super) fn output_sink(temp_path: &Path) -> Result<gst::Element, String> {
    gst::ElementFactory::make("filesink")
        .property("location", temp_path)
        .property("sync", false)
        .property("async", false)
        .build()
        .map_err(|error| format!("Could not create filesink: {error}"))
}

pub(super) fn write_export(
    request: &ExportRequest,
    cancel: &dyn ExportControl,
    progress_bits: &AtomicU64,
    encode: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let temp_path = temporary_export_path(&request.destination)?;
    let mut temp_guard = TempFileGuard::reserve(&temp_path)?;

    info!(
        source = %request.source.display(),
        destination = %request.destination.display(),
        mode = ?request.mode,
        start_ns = request.range.start_ns(),
        end_ns = request.range.end_ns(),
        "Starting trim export"
    );

    encode(&temp_path)?;
    publish_export(&temp_path, request, cancel)?;
    temp_guard.disarm();
    progress_bits.store(1.0_f64.to_bits(), Ordering::Relaxed);

    info!(
        destination = %request.destination.display(),
        "Completed trim export"
    );
    Ok(request.destination.clone())
}

fn publish_export(
    temp: &Path,
    request: &ExportRequest,
    control: &dyn ExportControl,
) -> Result<(), String> {
    crate::atomic_output::commit_if(temp, &request.destination, request.allow_overwrite, || {
        if control.begin_publish() {
            Ok(())
        } else {
            Err("Export cancelled.".into())
        }
    })
}
