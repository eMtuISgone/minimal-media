//! Shared input, output and atomic publication for both trim engines.
use super::export::{ExportControl, ExportRequest};
use super::model::TrimRange;
use super::model::{temporary_export_path, validate_export_extension};
use crate::atomic_output::TempFileGuard;
use crate::library::FileVersion;
use gst::prelude::*;
use gstreamer as gst;
use gtk::gio::prelude::FileExt;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tracing::{info, warn};

#[derive(Clone, Copy)]
pub(super) struct ExportFiles {
    pub source: FileVersion,
    pub destination: Option<FileVersion>,
}
impl ExportFiles {
    pub fn capture(request: &ExportRequest) -> Result<Self, String> {
        Ok(Self {
            source: FileVersion::read(&request.source)?,
            destination: if request.allow_overwrite {
                FileVersion::destination(&request.destination)?
            } else {
                None
            },
        })
    }
}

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
    files: ExportFiles,
    encode: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    files.source.check(&request.source)?;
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
    publish_export(&temp_path, request, cancel, files)?;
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
    files: ExportFiles,
) -> Result<(), String> {
    crate::atomic_output::commit_if(temp, &request.destination, files.destination, || {
        files.source.check(&request.source)?;
        if control.begin_publish() {
            Ok(())
        } else {
            Err("Export cancelled.".into())
        }
    })
}

/// Ensures the pipeline is always set to `NULL` before dropping.
pub(super) struct PipelineGuard(pub(super) gst::Pipeline);

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        if let Err(error) = self.0.set_state(gst::State::Null) {
            warn!(error = ?error, "Could not set pipeline to NULL during teardown");
        }
    }
}

pub(super) struct PendingStreamPad {
    pub(super) pad: gst::Pad,
    pub(super) probe_id: gst::PadProbeId,
}

// A tag-only filtered pop discards earlier errors and EOS. Always consume
// terminal messages in order, including while draining tags before linking.
pub(super) fn reached_eos(
    bus: &gst::Bus,
    tags: &mut gst::TagList,
    timeout: gst::ClockTime,
) -> Result<bool, String> {
    let mut next = bus.timed_pop(timeout);
    while let Some(message) = next {
        match message.view() {
            gst::MessageView::Error(error) => {
                warn!(error = %error.error(), debug = ?error.debug(), "GStreamer export error");
                return Err(format!("Export failed: {}", error.error()));
            }
            gst::MessageView::Eos(..) => return Ok(true),
            gst::MessageView::Tag(tag) => *tags = tags.merge(&tag.tags(), gst::TagMergeMode::Keep),
            _ => {}
        }
        next = bus.pop();
    }
    Ok(false)
}

pub(super) fn seek_range(pad: &gst::Pad, range: TrimRange) -> Result<(), String> {
    let event = gst::event::Seek::new(
        1.0,
        gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
        gst::SeekType::Set,
        gst::ClockTime::from_nseconds(range.start_ns()),
        gst::SeekType::Set,
        gst::ClockTime::from_nseconds(range.end_ns()),
    );
    if !pad.send_event(event) {
        return Err("Could not seek to the selected trim range.".into());
    }
    Ok(())
}

pub(super) fn update_progress(
    pipeline: &gst::Pipeline,
    probe: &AtomicU64,
    range: TrimRange,
    output: &AtomicU64,
) {
    let observed = f64::from_bits(probe.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    let queried = pipeline
        .query_position::<gst::ClockTime>()
        .map(|pos| super::export::compute_export_progress(pos.nseconds(), range))
        .unwrap_or(0.);
    output.store(observed.max(queried).to_bits(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draining_tags_preserves_terminal_messages() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        let bus = gst::Bus::new();
        let mut tags = gst::TagList::new();
        bus.post(gst::message::Tag::new(tags.clone())).unwrap();
        bus.post(gst::message::Error::new(
            gst::StreamError::Failed,
            "sample failure",
        ))
        .unwrap();
        bus.post(gst::message::Tag::new(tags.clone())).unwrap();
        bus.post(gst::message::Eos::new()).unwrap();
        assert!(reached_eos(&bus, &mut tags, gst::ClockTime::ZERO)
            .unwrap_err()
            .contains("sample failure"));
        assert!(reached_eos(&bus, &mut tags, gst::ClockTime::ZERO).unwrap());
        assert!(!reached_eos(&bus, &mut tags, gst::ClockTime::ZERO).unwrap());
    }
}
