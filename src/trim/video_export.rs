//! Table-driven GStreamer video trim export engine (Accurate Cut & Fast Cut).
//!
//! Supported container/codec combinations are declared in [`VIDEO_EXPORT_TABLE`].
//! Both video+audio and video-only (silent) files are supported.
//!
//! - **Accurate Cut:** `uridecodebin -> convert -> encode -> muxer -> filesink`
//!   for frame-exact trimming.
//! - **Fast Cut:** `filesrc -> parsebin -> queue -> muxer -> filesink` with
//!   `KEY_UNIT | SNAP_BEFORE` seeking (no re-encoding; reports the actual
//!   keyframe-snapped `[start_ns, end_ns]` range written to the output file).
//!
//! Exports always write to a sibling temporary file and atomically rename only
//! after EOS succeeds and the pipeline reaches `NULL`.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gst::prelude::*;
use gtk::gio::prelude::*;
use tracing::{debug, info};

use super::export::{
    apply_tags_to_tail, compute_export_progress, compute_export_progress_elapsed,
    handle_bus_message, install_trim_range_probe, resolve_factory, BusOutcome, ExportOutcome,
    ExportRequest, FormatExportCapabilities, ModeAvailability, PipelineGuard, TempFileGuard,
    BUS_POLL_MS,
};
use super::model::{
    commit_temporary_export, format_timestamp_tenths, temporary_export_path,
    validate_export_extension, TrimMode, TrimRange,
};

#[derive(Debug, Clone, Copy)]
struct VideoAccurateSpec {
    video_stages: &'static [&'static [&'static str]],
    audio_stages: &'static [&'static [&'static str]],
    muxers: &'static [&'static str],
    note: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct VideoFastCutSpec {
    muxers: &'static [&'static str],
    note: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct VideoExportEntry {
    extensions: &'static [&'static str],
    format_label: &'static str,
    accurate_cut: VideoAccurateSpec,
    fast_cut: VideoFastCutSpec,
}

/// Declarative container/codec table for supported video formats.
const VIDEO_EXPORT_TABLE: &[VideoExportEntry] = &[
    VideoExportEntry {
        extensions: &["mp4"],
        format_label: "MP4",
        accurate_cut: VideoAccurateSpec {
            video_stages: &[&["x264enc", "openh264enc", "vah264enc"], &["h264parse"]],
            audio_stages: &[&["avenc_aac", "fdkaacenc", "faac"], &["aacparse"]],
            muxers: &["mp4mux"],
            note: "Exact frame cut (re-encodes H.264/AAC into MP4).",
        },
        fast_cut: VideoFastCutSpec {
            muxers: &["mp4mux"],
            note: "No re-encoding (stream copy; snaps start to nearest keyframe, actual range shown after export).",
        },
    },
    VideoExportEntry {
        extensions: &["mkv"],
        format_label: "MKV",
        accurate_cut: VideoAccurateSpec {
            video_stages: &[&["x264enc", "openh264enc", "vah264enc"], &["h264parse"]],
            audio_stages: &[&["opusenc", "vorbisenc", "lamemp3enc"]],
            muxers: &["matroskamux"],
            note: "Exact frame cut (re-encodes H.264/Opus into MKV).",
        },
        fast_cut: VideoFastCutSpec {
            muxers: &["matroskamux"],
            note: "No re-encoding (stream copy; snaps start to nearest keyframe, actual range shown after export).",
        },
    },
    VideoExportEntry {
        extensions: &["mov"],
        format_label: "MOV",
        accurate_cut: VideoAccurateSpec {
            video_stages: &[&["x264enc", "openh264enc", "vah264enc"], &["h264parse"]],
            audio_stages: &[&["avenc_aac", "fdkaacenc", "faac"], &["aacparse"]],
            muxers: &["qtmux"],
            note: "Exact frame cut (re-encodes H.264/AAC into MOV).",
        },
        fast_cut: VideoFastCutSpec {
            muxers: &["qtmux"],
            note: "No re-encoding (stream copy; snaps start to nearest keyframe, actual range shown after export).",
        },
    },
    VideoExportEntry {
        extensions: &["avi"],
        format_label: "AVI",
        accurate_cut: VideoAccurateSpec {
            video_stages: &[&["avenc_mpeg4", "x264enc", "openh264enc"]],
            audio_stages: &[&["lamemp3enc"]],
            muxers: &["avimux"],
            note: "Exact frame cut (re-encodes MPEG-4/MP3 into AVI).",
        },
        fast_cut: VideoFastCutSpec {
            muxers: &["avimux"],
            note: "No re-encoding (stream copy; snaps start to nearest keyframe, actual range shown after export).",
        },
    },
];

/// Probes which video trim export modes are supported for `path` given the
/// declarative table and installed GStreamer plugins.
pub fn probe_video_export_capabilities(path: &Path) -> FormatExportCapabilities {
    let Some(entry) = lookup_video_entry(path) else {
        let message = "Video export is not supported for this file format.";
        return FormatExportCapabilities {
            format_label: "Unsupported",
            fast_cut: ModeAvailability::unavailable(message),
            accurate_cut: ModeAvailability::unavailable(message),
        };
    };

    if let Err(error) = crate::playback::initialize_gstreamer() {
        let message = format!("GStreamer is unavailable: {error}");
        return FormatExportCapabilities {
            format_label: entry.format_label,
            fast_cut: ModeAvailability::unavailable(message.clone()),
            accurate_cut: ModeAvailability::unavailable(message),
        };
    }

    FormatExportCapabilities {
        format_label: entry.format_label,
        fast_cut: probe_fast_cut_spec(entry.fast_cut),
        accurate_cut: probe_accurate_spec(entry.accurate_cut),
    }
}

fn lookup_video_entry(path: &Path) -> Option<&'static VideoExportEntry> {
    let ext = path.extension().and_then(OsStr::to_str)?;
    VIDEO_EXPORT_TABLE.iter().find(|entry| {
        entry
            .extensions
            .iter()
            .any(|supported| ext.eq_ignore_ascii_case(supported))
    })
}

fn probe_fast_cut_spec(spec: VideoFastCutSpec) -> ModeAvailability {
    for factory in ["filesrc", "parsebin", "queue", "filesink"] {
        if gst::ElementFactory::find(factory).is_none() {
            return ModeAvailability::unavailable(format!(
                "Missing GStreamer plugin element: {factory}."
            ));
        }
    }
    if resolve_factory(spec.muxers).is_none() {
        return ModeAvailability::unavailable(format!(
            "Missing GStreamer muxer element: {}.",
            spec.muxers.join(" or ")
        ));
    }
    ModeAvailability::available(spec.note)
}

fn probe_accurate_spec(spec: VideoAccurateSpec) -> ModeAvailability {
    for factory in [
        "uridecodebin",
        "queue",
        "videoconvert",
        "audioconvert",
        "audioresample",
        "filesink",
    ] {
        if gst::ElementFactory::find(factory).is_none() {
            return ModeAvailability::unavailable(format!(
                "Missing GStreamer plugin element: {factory}."
            ));
        }
    }
    if resolve_factory(spec.muxers).is_none() {
        return ModeAvailability::unavailable(format!(
            "Missing GStreamer muxer element: {}.",
            spec.muxers.join(" or ")
        ));
    }
    for stage in spec.video_stages {
        if resolve_factory(stage).is_none() {
            return ModeAvailability::unavailable(format!(
                "Missing GStreamer video plugin element: {}.",
                stage.join(" or ")
            ));
        }
    }
    for stage in spec.audio_stages {
        if resolve_factory(stage).is_none() {
            return ModeAvailability::unavailable(format!(
                "Missing GStreamer audio plugin element: {}.",
                stage.join(" or ")
            ));
        }
    }
    ModeAvailability::available(spec.note)
}

struct PendingStreamPad {
    pad: gst::Pad,
    probe_id: gst::PadProbeId,
}

struct PendingFastCutPad {
    source_pad: gst::Pad,
    queue_src: gst::Pad,
    probe_id: gst::PadProbeId,
}

/// Tracks the actual `[start_ns, end_ns]` video timestamps written during a
/// keyframe-snapped Fast Cut export.
struct FastCutBounds {
    first_pts_ns: AtomicU64,
    last_end_ns: AtomicU64,
}

impl FastCutBounds {
    fn new() -> Self {
        Self {
            first_pts_ns: AtomicU64::new(u64::MAX),
            last_end_ns: AtomicU64::new(0),
        }
    }

    fn record(&self, pts_ns: u64, dur_ns: u64) {
        self.first_pts_ns.fetch_min(pts_ns, Ordering::Relaxed);
        self.last_end_ns
            .fetch_max(pts_ns.saturating_add(dur_ns), Ordering::Relaxed);
    }

    fn finish(&self) -> Option<(u64, u64)> {
        let start = self.first_pts_ns.load(Ordering::Relaxed);
        let end = self.last_end_ns.load(Ordering::Relaxed);
        if start != u64::MAX && end >= start {
            Some((start, end))
        } else {
            None
        }
    }
}

/// Runs a synchronous video trim export to a sibling temp file, then atomically
/// renames it into `request.destination` after EOS succeeds.
pub fn export_video_sync(
    request: &ExportRequest,
    cancel: &AtomicBool,
    progress_bits: &AtomicU64,
) -> Result<ExportOutcome, String> {
    validate_export_extension(&request.source, &request.destination)?;
    if !request.allow_overwrite && fs::symlink_metadata(&request.destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }

    let entry = lookup_video_entry(&request.source)
        .ok_or_else(|| "Video export is not supported for this file format.".to_string())?;
    crate::playback::initialize_gstreamer()?;

    let availability = match request.mode {
        TrimMode::FastCut => probe_fast_cut_spec(entry.fast_cut),
        TrimMode::AccurateCut => probe_accurate_spec(entry.accurate_cut),
    };
    if !availability.supported {
        return Err(availability.reason);
    }

    let temp_path = temporary_export_path(&request.destination)?;
    let mut temp_guard = TempFileGuard::new(temp_path.clone());

    info!(
        source = %request.source.display(),
        destination = %request.destination.display(),
        mode = ?request.mode,
        start_ns = request.range.start_ns(),
        end_ns = request.range.end_ns(),
        "Starting video trim export"
    );

    let actual_range_ns = match request.mode {
        TrimMode::AccurateCut => {
            run_video_accurate_pipeline(
                request,
                &temp_path,
                entry.accurate_cut,
                cancel,
                progress_bits,
            )?;
            None
        }
        TrimMode::FastCut => run_video_fast_cut_pipeline(
            request,
            &temp_path,
            entry.fast_cut,
            cancel,
            progress_bits,
        )?,
    };

    commit_temporary_export(&temp_path, &request.destination, request.allow_overwrite)?;
    temp_guard.disarm();
    progress_bits.store(1.0_f64.to_bits(), Ordering::Relaxed);

    if let Some((actual_start, actual_end)) = actual_range_ns {
        info!(
            destination = %request.destination.display(),
            actual_start = %format_timestamp_tenths(actual_start),
            actual_end = %format_timestamp_tenths(actual_end),
            "Completed video Fast Cut export"
        );
    } else {
        info!(
            destination = %request.destination.display(),
            "Completed video Accurate Cut export"
        );
    }

    Ok(ExportOutcome {
        path: request.destination.clone(),
        actual_range_ns,
    })
}

fn run_video_accurate_pipeline(
    request: &ExportRequest,
    temp_path: &Path,
    spec: VideoAccurateSpec,
    cancel: &AtomicBool,
    progress_bits: &AtomicU64,
) -> Result<(), String> {
    let pipeline = gst::Pipeline::with_name("mm-video-export");
    let uri = gtk::gio::File::for_path(&request.source).uri();
    let uridecodebin = gst::ElementFactory::make("uridecodebin")
        .property("uri", uri.as_str())
        .build()
        .map_err(|error| format!("Could not create uridecodebin: {error}"))?;

    let muxer_factory = resolve_factory(spec.muxers).ok_or_else(|| {
        format!(
            "Missing GStreamer muxer element: {}.",
            spec.muxers.join(" or ")
        )
    })?;
    let muxer = gst::ElementFactory::make(muxer_factory)
        .build()
        .map_err(|error| format!("Could not create {muxer_factory}: {error}"))?;

    let filesink = gst::ElementFactory::make("filesink")
        .property("location", temp_path)
        .property("sync", false)
        .property("async", false)
        .build()
        .map_err(|error| format!("Could not create filesink: {error}"))?;

    pipeline
        .add_many([&uridecodebin, &muxer, &filesink])
        .map_err(|error| format!("Could not add video export elements: {error}"))?;
    muxer
        .link(&filesink)
        .map_err(|error| format!("Could not link {muxer_factory} to filesink: {error}"))?;

    let pending_video: Arc<Mutex<Option<PendingStreamPad>>> = Arc::new(Mutex::new(None));
    let pending_audio: Arc<Mutex<Option<PendingStreamPad>>> = Arc::new(Mutex::new(None));
    let video_seen = Arc::new(AtomicBool::new(false));
    let audio_seen = Arc::new(AtomicBool::new(false));
    let discovery_done = Arc::new(AtomicBool::new(false));
    let video_progress = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
    let audio_progress = Arc::new(AtomicU64::new(0.0_f64.to_bits()));

    connect_av_discovery(
        &uridecodebin,
        &pending_video,
        &pending_audio,
        &video_seen,
        &audio_seen,
        &discovery_done,
    );

    let guard = PipelineGuard(pipeline);
    let bus = guard
        .0
        .bus()
        .ok_or_else(|| "Export pipeline did not provide a message bus.".to_string())?;

    guard
        .0
        .set_state(gst::State::Playing)
        .map_err(|error| format!("Could not start video export pipeline: {error:?}"))?;

    let mut collected_tags = gst::TagList::new();
    let mut linked = false;
    let poll_timeout = gst::ClockTime::from_mseconds(BUS_POLL_MS);

    loop {
        if cancel.load(Ordering::Relaxed) {
            debug!(source = %request.source.display(), "Video trim export cancelled");
            return Err("Export cancelled.".to_string());
        }

        if let Some(message) = bus.timed_pop_filtered(
            Some(poll_timeout),
            &[
                gst::MessageType::Error,
                gst::MessageType::Eos,
                gst::MessageType::Tag,
            ],
        ) {
            if handle_bus_message(&message, &mut collected_tags)? == Some(BusOutcome::Eos) {
                break;
            }
            while let Some(extra) = bus.pop_filtered(&[
                gst::MessageType::Error,
                gst::MessageType::Eos,
                gst::MessageType::Tag,
            ]) {
                if handle_bus_message(&extra, &mut collected_tags)? == Some(BusOutcome::Eos) {
                    return Ok(());
                }
            }
        }

        if !linked {
            if discovery_done.load(Ordering::Acquire) {
                while let Some(tag_msg) = bus.pop_filtered(&[gst::MessageType::Tag]) {
                    let _ = handle_bus_message(&tag_msg, &mut collected_tags)?;
                }

                let video_pending = pending_video.lock().ok().and_then(|mut slot| slot.take());
                let Some(video_pending) = video_pending else {
                    return Err("No supported video stream was found in this file.".to_string());
                };
                let audio_pending = pending_audio.lock().ok().and_then(|mut slot| slot.take());

                let filter_pre_seek = !request.range.is_full_duration();
                let video_entry = attach_stream_branch(
                    &guard.0,
                    &muxer,
                    &["queue", "videoconvert"],
                    spec.video_stages,
                )?;
                let video_sink_pad = video_entry
                    .static_pad("sink")
                    .ok_or_else(|| "Video branch has no sink pad.".to_string())?;
                // Install the range probe on the upstream `src` pad so dropped
                // pre-seek buffers never hit `queue:sink` without a Segment event.
                install_trim_range_probe(
                    &video_pending.pad,
                    request.range,
                    filter_pre_seek,
                    Arc::clone(&video_progress),
                );
                video_pending.pad.link(&video_sink_pad).map_err(|error| {
                    format!("Could not link video stream to export pipeline: {error}")
                })?;

                let linked_audio = if let Some(audio_pending) = audio_pending {
                    let audio_entry = attach_stream_branch(
                        &guard.0,
                        &muxer,
                        &["queue", "audioconvert", "audioresample"],
                        spec.audio_stages,
                    )?;
                    let audio_sink_pad = audio_entry
                        .static_pad("sink")
                        .ok_or_else(|| "Audio branch has no sink pad.".to_string())?;
                    install_trim_range_probe(
                        &audio_pending.pad,
                        request.range,
                        filter_pre_seek,
                        Arc::clone(&audio_progress),
                    );
                    audio_pending.pad.link(&audio_sink_pad).map_err(|error| {
                        format!("Could not link audio stream to export pipeline: {error}")
                    })?;
                    Some(audio_pending)
                } else {
                    None
                };

                if collected_tags.n_tags() > 0 {
                    apply_tags_to_tail(std::slice::from_ref(&muxer), &collected_tags);
                }

                video_pending.pad.remove_probe(video_pending.probe_id);
                if let Some(audio_pending) = linked_audio {
                    audio_pending.pad.remove_probe(audio_pending.probe_id);
                }

                if filter_pre_seek {
                    let seek_event = gst::event::Seek::new(
                        1.0,
                        gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                        gst::SeekType::Set,
                        gst::ClockTime::from_nseconds(request.range.start_ns()),
                        gst::SeekType::Set,
                        gst::ClockTime::from_nseconds(request.range.end_ns()),
                    );
                    if !video_pending.pad.send_event(seek_event) {
                        return Err(
                            "Could not seek source video to the selected trim range.".to_string()
                        );
                    }
                }

                linked = true;
            }
        } else {
            let probe_fraction =
                f64::from_bits(video_progress.load(Ordering::Relaxed)).clamp(0.0, 1.0);
            let query_fraction = guard
                .0
                .query_position::<gst::ClockTime>()
                .map(|pos| compute_export_progress(pos.nseconds(), request.range))
                .unwrap_or(0.0);
            let fraction = probe_fraction.max(query_fraction);
            progress_bits.store(fraction.to_bits(), Ordering::Relaxed);
        }
    }

    Ok(())
}

fn run_video_fast_cut_pipeline(
    request: &ExportRequest,
    temp_path: &Path,
    spec: VideoFastCutSpec,
    cancel: &AtomicBool,
    progress_bits: &AtomicU64,
) -> Result<Option<(u64, u64)>, String> {
    let pipeline = gst::Pipeline::with_name("mm-video-fast-export");
    let filesrc = gst::ElementFactory::make("filesrc")
        .property("location", &request.source)
        .build()
        .map_err(|error| format!("Could not create filesrc: {error}"))?;
    let parsebin = gst::ElementFactory::make("parsebin")
        .build()
        .map_err(|error| format!("Could not create parsebin: {error}"))?;

    let muxer_factory = resolve_factory(spec.muxers).ok_or_else(|| {
        format!(
            "Missing GStreamer muxer element: {}.",
            spec.muxers.join(" or ")
        )
    })?;
    let muxer = gst::ElementFactory::make(muxer_factory)
        .build()
        .map_err(|error| format!("Could not create {muxer_factory}: {error}"))?;

    let filesink = gst::ElementFactory::make("filesink")
        .property("location", temp_path)
        .property("sync", false)
        .property("async", false)
        .build()
        .map_err(|error| format!("Could not create filesink: {error}"))?;

    pipeline
        .add_many([&filesrc, &parsebin, &muxer, &filesink])
        .map_err(|error| format!("Could not add video Fast Cut elements: {error}"))?;
    filesrc
        .link(&parsebin)
        .map_err(|error| format!("Could not link filesrc to parsebin: {error}"))?;
    muxer
        .link(&filesink)
        .map_err(|error| format!("Could not link {muxer_factory} to filesink: {error}"))?;

    let pending_video: Arc<Mutex<Option<PendingFastCutPad>>> = Arc::new(Mutex::new(None));
    let pending_audio: Arc<Mutex<Option<PendingFastCutPad>>> = Arc::new(Mutex::new(None));
    let video_seen = Arc::new(AtomicBool::new(false));
    let audio_seen = Arc::new(AtomicBool::new(false));
    let discovery_done = Arc::new(AtomicBool::new(false));
    let video_progress = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
    let actual_bounds = Arc::new(FastCutBounds::new());
    let video_caps_seen = Arc::new(AtomicBool::new(false));
    let audio_caps_seen = Arc::new(AtomicBool::new(false));

    // `parsebin` has no internal `multiqueue`, so blocking its pads directly
    // freezes single-threaded demuxers (like `qtdemux`) before the second
    // stream pad is exposed. Attach a decoupling `queue` immediately in
    // `pad-added` and block on `queue:src` instead.
    connect_fast_cut_discovery(
        &pipeline,
        &parsebin,
        &pending_video,
        &pending_audio,
        &video_seen,
        &audio_seen,
        &discovery_done,
    );

    let guard = PipelineGuard(pipeline);
    let bus = guard
        .0
        .bus()
        .ok_or_else(|| "Export pipeline did not provide a message bus.".to_string())?;

    guard
        .0
        .set_state(gst::State::Playing)
        .map_err(|error| format!("Could not start video Fast Cut pipeline: {error:?}"))?;

    let mut collected_tags = gst::TagList::new();
    let mut linked = false;
    let mut seek_sent = false;
    let mut has_audio = false;
    let mut seek_source_pad: Option<gst::Pad> = None;
    let filter_pre_seek = !request.range.is_full_duration();
    let poll_timeout = gst::ClockTime::from_mseconds(BUS_POLL_MS);

    loop {
        if cancel.load(Ordering::Relaxed) {
            debug!(source = %request.source.display(), "Video Fast Cut export cancelled");
            return Err("Export cancelled.".to_string());
        }

        if let Some(message) = bus.timed_pop_filtered(
            Some(poll_timeout),
            &[
                gst::MessageType::Error,
                gst::MessageType::Eos,
                gst::MessageType::Tag,
            ],
        ) {
            if handle_bus_message(&message, &mut collected_tags)? == Some(BusOutcome::Eos) {
                break;
            }
            while let Some(extra) = bus.pop_filtered(&[
                gst::MessageType::Error,
                gst::MessageType::Eos,
                gst::MessageType::Tag,
            ]) {
                if handle_bus_message(&extra, &mut collected_tags)? == Some(BusOutcome::Eos) {
                    return Ok(actual_bounds.finish());
                }
            }
        }

        if !linked {
            if discovery_done.load(Ordering::Acquire) {
                while let Some(tag_msg) = bus.pop_filtered(&[gst::MessageType::Tag]) {
                    let _ = handle_bus_message(&tag_msg, &mut collected_tags)?;
                }

                let video_pending = pending_video.lock().ok().and_then(|mut slot| slot.take());
                let Some(video_pending) = video_pending else {
                    return Err("No supported video stream was found in this file.".to_string());
                };
                let audio_pending = pending_audio.lock().ok().and_then(|mut slot| slot.take());

                let mux_video_pad = muxer
                    .compatible_pad(&video_pending.source_pad, None)
                    .ok_or_else(|| {
                        format!(
                            "Fast Cut is not supported for this video codec in {muxer_factory}; try Accurate Cut."
                        )
                    })?;
                install_fast_cut_video_probe(
                    &video_pending.queue_src,
                    request.range,
                    filter_pre_seek,
                    Arc::clone(&video_caps_seen),
                    Arc::clone(&video_progress),
                    Arc::clone(&actual_bounds),
                );
                video_pending
                    .queue_src
                    .link(&mux_video_pad)
                    .map_err(|error| {
                        format!(
                            "Could not link video stream for Fast Cut (try Accurate Cut): {error}"
                        )
                    })?;

                let linked_audio = if let Some(audio_pending) = audio_pending {
                    let mux_audio_pad = muxer
                        .compatible_pad(&audio_pending.source_pad, None)
                        .ok_or_else(|| {
                            format!(
                                "Fast Cut is not supported for this audio codec in {muxer_factory}; try Accurate Cut."
                            )
                        })?;
                    install_fast_cut_audio_probe(
                        &audio_pending.queue_src,
                        request.range,
                        filter_pre_seek,
                        Arc::clone(&audio_caps_seen),
                    );
                    audio_pending
                        .queue_src
                        .link(&mux_audio_pad)
                        .map_err(|error| {
                            format!(
                                "Could not link audio stream for Fast Cut (try Accurate Cut): {error}"
                            )
                        })?;
                    has_audio = true;
                    Some(audio_pending)
                } else {
                    None
                };

                if collected_tags.n_tags() > 0 {
                    apply_tags_to_tail(std::slice::from_ref(&muxer), &collected_tags);
                }

                seek_source_pad = Some(video_pending.source_pad.clone());

                // Unblock the decoupling queue src pads so `StreamStart` and
                // `Caps` reach the muxer BEFORE sending `Seek(FLUSH)` — if a
                // flushing seek arrives while `Caps` is still sitting inside
                // `queue`'s FIFO, `queue` discards `Caps` and the demuxer does
                // not resend it after seek, stalling the muxer.
                video_pending.queue_src.remove_probe(video_pending.probe_id);
                if let Some(audio_pending) = linked_audio {
                    audio_pending.queue_src.remove_probe(audio_pending.probe_id);
                }

                if !filter_pre_seek {
                    seek_sent = true;
                }
                linked = true;
            }
        } else if !seek_sent {
            let caps_ready = video_caps_seen.load(Ordering::Acquire)
                && (!has_audio || audio_caps_seen.load(Ordering::Acquire));
            if caps_ready {
                if let Some(pad) = seek_source_pad.take() {
                    let seek_event = gst::event::Seek::new(
                        1.0,
                        gst::SeekFlags::FLUSH
                            | gst::SeekFlags::KEY_UNIT
                            | gst::SeekFlags::SNAP_BEFORE,
                        gst::SeekType::Set,
                        gst::ClockTime::from_nseconds(request.range.start_ns()),
                        gst::SeekType::Set,
                        gst::ClockTime::from_nseconds(request.range.end_ns()),
                    );
                    if !pad.send_event(seek_event) {
                        return Err(
                            "Could not seek source video for Fast Cut (try Accurate Cut)."
                                .to_string(),
                        );
                    }
                }
                seek_sent = true;
            }
        } else {
            let probe_fraction =
                f64::from_bits(video_progress.load(Ordering::Relaxed)).clamp(0.0, 1.0);
            let query_fraction = guard
                .0
                .query_position::<gst::ClockTime>()
                .map(|pos| compute_export_progress(pos.nseconds(), request.range))
                .unwrap_or(0.0);
            let fraction = probe_fraction.max(query_fraction);
            progress_bits.store(fraction.to_bits(), Ordering::Relaxed);
        }
    }

    Ok(actual_bounds.finish())
}

fn connect_av_discovery(
    source: &gst::Element,
    pending_video: &Arc<Mutex<Option<PendingStreamPad>>>,
    pending_audio: &Arc<Mutex<Option<PendingStreamPad>>>,
    video_seen: &Arc<AtomicBool>,
    audio_seen: &Arc<AtomicBool>,
    discovery_done: &Arc<AtomicBool>,
) {
    let pending_video_cb = Arc::clone(pending_video);
    let pending_audio_cb = Arc::clone(pending_audio);
    let video_seen_cb = Arc::clone(video_seen);
    let audio_seen_cb = Arc::clone(audio_seen);
    source.connect_pad_added(move |_src, src_pad| {
        let caps_name = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|caps| caps.structure(0).map(|s| s.name().to_string()));
        let Some(caps_name) = caps_name else {
            return;
        };

        if caps_name.starts_with("video/") && !video_seen_cb.swap(true, Ordering::AcqRel) {
            if let Some(probe_id) =
                src_pad.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_pad, _info| {
                    gst::PadProbeReturn::Ok
                })
            {
                if let Ok(mut slot) = pending_video_cb.lock() {
                    *slot = Some(PendingStreamPad {
                        pad: src_pad.clone(),
                        probe_id,
                    });
                }
            }
        } else if caps_name.starts_with("audio/") && !audio_seen_cb.swap(true, Ordering::AcqRel) {
            if let Some(probe_id) =
                src_pad.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_pad, _info| {
                    gst::PadProbeReturn::Ok
                })
            {
                if let Ok(mut slot) = pending_audio_cb.lock() {
                    *slot = Some(PendingStreamPad {
                        pad: src_pad.clone(),
                        probe_id,
                    });
                }
            }
        }
    });

    let discovery_for_nmp = Arc::clone(discovery_done);
    source.connect_no_more_pads(move |_src| {
        discovery_for_nmp.store(true, Ordering::Release);
    });
}

fn connect_fast_cut_discovery(
    pipeline: &gst::Pipeline,
    parsebin: &gst::Element,
    pending_video: &Arc<Mutex<Option<PendingFastCutPad>>>,
    pending_audio: &Arc<Mutex<Option<PendingFastCutPad>>>,
    video_seen: &Arc<AtomicBool>,
    audio_seen: &Arc<AtomicBool>,
    discovery_done: &Arc<AtomicBool>,
) {
    let pipeline_weak = pipeline.downgrade();
    let pending_video_cb = Arc::clone(pending_video);
    let pending_audio_cb = Arc::clone(pending_audio);
    let video_seen_cb = Arc::clone(video_seen);
    let audio_seen_cb = Arc::clone(audio_seen);

    parsebin.connect_pad_added(move |_src, src_pad| {
        let Some(pipeline) = pipeline_weak.upgrade() else {
            return;
        };
        let caps_name = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|caps| caps.structure(0).map(|s| s.name().to_string()));
        let Some(caps_name) = caps_name else {
            return;
        };

        let target_slot = if caps_name.starts_with("video/")
            && !video_seen_cb.swap(true, Ordering::AcqRel)
        {
            &pending_video_cb
        } else if caps_name.starts_with("audio/") && !audio_seen_cb.swap(true, Ordering::AcqRel) {
            &pending_audio_cb
        } else {
            return;
        };

        let Ok(queue) = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-time", 0u64)
            .property("max-size-bytes", 0u32)
            .build()
        else {
            return;
        };
        if pipeline.add(&queue).is_err() || queue.sync_state_with_parent().is_err() {
            return;
        }
        let (Some(queue_sink), Some(queue_src)) =
            (queue.static_pad("sink"), queue.static_pad("src"))
        else {
            return;
        };

        let Some(probe_id) =
            queue_src.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_pad, _info| {
                gst::PadProbeReturn::Ok
            })
        else {
            return;
        };

        if src_pad.link(&queue_sink).is_err() {
            queue_src.remove_probe(probe_id);
            return;
        }

        if let Ok(mut slot) = target_slot.lock() {
            *slot = Some(PendingFastCutPad {
                source_pad: src_pad.clone(),
                queue_src,
                probe_id,
            });
        }
    });

    let discovery_for_nmp = Arc::clone(discovery_done);
    parsebin.connect_no_more_pads(move |_src| {
        discovery_for_nmp.store(true, Ordering::Release);
    });
}

/// Guards the Fast Cut video stream on `queue:src`:
/// 1. Before `FlushStop`, lets `StreamStart`/`Caps` reach the muxer (marking
///    `caps_seen`), while dropping pre-seek buffers, pre-seek `Segment`,
///    premature `Eos`, and `FlushStart`/`FlushStop`.
/// 2. After `FlushStop`, passes the post-seek `Segment` event through to
///    `muxer`, skips any stray non-keyframe delta frames before the first
///    keyframe, preserves `HEADER` buffers, respects B-frame DTS at `end_ns`,
///    and records exact `[actual_start_ns, actual_end_ns]` bounds.
fn install_fast_cut_video_probe(
    pad: &gst::Pad,
    range: TrimRange,
    filter_pre_seek: bool,
    caps_seen: Arc<AtomicBool>,
    probe_progress: Arc<AtomicU64>,
    actual_bounds: Arc<FastCutBounds>,
) {
    let flush_completed = AtomicBool::new(!filter_pre_seek);
    let segment_seen = AtomicBool::new(!filter_pre_seek);
    let keyframe_seen = AtomicBool::new(!filter_pre_seek);
    let accumulated_ns = AtomicU64::new(0);
    let end_ns = range.end_ns();
    let mask = gst::PadProbeType::BUFFER
        | gst::PadProbeType::BUFFER_LIST
        | gst::PadProbeType::EVENT_DOWNSTREAM
        | gst::PadProbeType::EVENT_FLUSH;

    let _ = pad.add_probe(mask, move |_pad, info| {
        if !flush_completed.load(Ordering::Acquire) {
            return match &info.data {
                Some(gst::PadProbeData::Buffer(_)) | Some(gst::PadProbeData::BufferList(_)) => {
                    gst::PadProbeReturn::Drop
                }
                Some(gst::PadProbeData::Event(event)) => match event.view() {
                    gst::EventView::Caps(..) => {
                        caps_seen.store(true, Ordering::Release);
                        gst::PadProbeReturn::Ok
                    }
                    gst::EventView::FlushStop(..) => {
                        flush_completed.store(true, Ordering::Release);
                        gst::PadProbeReturn::Drop
                    }
                    gst::EventView::FlushStart(..)
                    | gst::EventView::Segment(..)
                    | gst::EventView::Eos(..) => gst::PadProbeReturn::Drop,
                    _ => gst::PadProbeReturn::Ok,
                },
                _ => gst::PadProbeReturn::Ok,
            };
        }

        match &info.data {
            Some(gst::PadProbeData::Event(event)) => match event.view() {
                gst::EventView::Caps(..) => {
                    caps_seen.store(true, Ordering::Release);
                }
                gst::EventView::Segment(..) => {
                    segment_seen.store(true, Ordering::Release);
                }
                _ => {}
            },
            Some(gst::PadProbeData::Buffer(buffer)) => {
                if !segment_seen.load(Ordering::Acquire) {
                    return gst::PadProbeReturn::Drop;
                }
                if should_drop_fast_cut_video_buffer(buffer, end_ns, filter_pre_seek, &keyframe_seen)
                {
                    return gst::PadProbeReturn::Drop;
                }
                record_fast_cut_video_buffer(
                    buffer,
                    range,
                    &accumulated_ns,
                    &probe_progress,
                    &actual_bounds,
                );
            }
            Some(gst::PadProbeData::BufferList(list)) => {
                if !segment_seen.load(Ordering::Acquire) {
                    return gst::PadProbeReturn::Drop;
                }
                let mut saw_any = false;
                let mut any_kept = false;
                for buffer in list.iter() {
                    saw_any = true;
                    if !should_drop_fast_cut_video_buffer(
                        buffer,
                        end_ns,
                        filter_pre_seek,
                        &keyframe_seen,
                    ) {
                        any_kept = true;
                        record_fast_cut_video_buffer(
                            buffer,
                            range,
                            &accumulated_ns,
                            &probe_progress,
                            &actual_bounds,
                        );
                    }
                }
                if filter_pre_seek && saw_any && !any_kept {
                    return gst::PadProbeReturn::Drop;
                }
            }
            _ => {}
        }

        gst::PadProbeReturn::Ok
    });
}

fn should_drop_fast_cut_video_buffer(
    buffer: &gst::BufferRef,
    end_ns: u64,
    filter_pre_seek: bool,
    keyframe_seen: &AtomicBool,
) -> bool {
    if buffer.flags().contains(gst::BufferFlags::HEADER) {
        return false;
    }
    if filter_pre_seek && !keyframe_seen.load(Ordering::Acquire) {
        if buffer.flags().contains(gst::BufferFlags::DELTA_UNIT) {
            return true;
        }
        keyframe_seen.store(true, Ordering::Release);
    }
    filter_pre_seek && is_fast_cut_frame_past_end(buffer, end_ns)
}

fn is_fast_cut_frame_past_end(buffer: &gst::BufferRef, end_ns: u64) -> bool {
    if buffer.flags().contains(gst::BufferFlags::HEADER) {
        return false;
    }
    let Some(pts) = buffer.pts() else {
        return false;
    };
    if pts.nseconds() < end_ns {
        return false;
    }
    // When B-frames are present, a reference frame with PTS >= end_ns may still
    // be needed to decode a following B-frame whose PTS < end_ns. Only drop
    // once DTS (when present) is also at or past end_ns.
    buffer.dts().is_none_or(|dts| dts.nseconds() >= end_ns)
}

fn record_fast_cut_video_buffer(
    buffer: &gst::BufferRef,
    range: TrimRange,
    accumulated_ns: &AtomicU64,
    progress_bits: &AtomicU64,
    actual_bounds: &FastCutBounds,
) {
    if buffer.flags().contains(gst::BufferFlags::HEADER) {
        return;
    }
    let dur_ns = buffer.duration().map_or(0, gst::ClockTime::nseconds);
    let acc_ns = accumulated_ns
        .fetch_add(dur_ns, Ordering::Relaxed)
        .saturating_add(dur_ns);
    if let Some(pts) = buffer.pts() {
        let pts_ns = pts.nseconds();
        actual_bounds.record(pts_ns, dur_ns);
        let baseline = actual_bounds.first_pts_ns.load(Ordering::Relaxed);
        let pts_elapsed = pts_ns.saturating_add(dur_ns).saturating_sub(baseline);
        let fraction = compute_export_progress_elapsed(pts_elapsed.max(acc_ns), range);
        progress_bits.store(fraction.to_bits(), Ordering::Relaxed);
    } else {
        let fraction = compute_export_progress_elapsed(acc_ns, range);
        progress_bits.store(fraction.to_bits(), Ordering::Relaxed);
    }
}

/// Guards the Fast Cut audio stream on `queue:src`: lets `StreamStart`/`Caps`
/// reach the muxer (marking `caps_seen`), drops pre-seek data until `FlushStop`,
/// requires a valid `Segment` event before forwarding buffers, keeps all
/// post-seek audio from the snapped video keyframe so A/V stays in sync,
/// preserves `HEADER` buffers, and drops audio frames past `end_ns`.
fn install_fast_cut_audio_probe(
    pad: &gst::Pad,
    range: TrimRange,
    filter_pre_seek: bool,
    caps_seen: Arc<AtomicBool>,
) {
    let flush_completed = AtomicBool::new(!filter_pre_seek);
    let segment_seen = AtomicBool::new(!filter_pre_seek);
    let end_ns = range.end_ns();
    let mask = gst::PadProbeType::BUFFER
        | gst::PadProbeType::BUFFER_LIST
        | gst::PadProbeType::EVENT_DOWNSTREAM
        | gst::PadProbeType::EVENT_FLUSH;

    let _ = pad.add_probe(mask, move |_pad, info| {
        if !flush_completed.load(Ordering::Acquire) {
            return match &info.data {
                Some(gst::PadProbeData::Buffer(_)) | Some(gst::PadProbeData::BufferList(_)) => {
                    gst::PadProbeReturn::Drop
                }
                Some(gst::PadProbeData::Event(event)) => match event.view() {
                    gst::EventView::Caps(..) => {
                        caps_seen.store(true, Ordering::Release);
                        gst::PadProbeReturn::Ok
                    }
                    gst::EventView::FlushStop(..) => {
                        flush_completed.store(true, Ordering::Release);
                        gst::PadProbeReturn::Drop
                    }
                    gst::EventView::FlushStart(..)
                    | gst::EventView::Segment(..)
                    | gst::EventView::Eos(..) => gst::PadProbeReturn::Drop,
                    _ => gst::PadProbeReturn::Ok,
                },
                _ => gst::PadProbeReturn::Ok,
            };
        }

        match &info.data {
            Some(gst::PadProbeData::Event(event)) => {
                match event.view() {
                    gst::EventView::Caps(..) => {
                        caps_seen.store(true, Ordering::Release);
                    }
                    gst::EventView::Segment(..) => {
                        segment_seen.store(true, Ordering::Release);
                    }
                    _ => {}
                }
                gst::PadProbeReturn::Ok
            }
            Some(gst::PadProbeData::Buffer(buffer)) => {
                if !segment_seen.load(Ordering::Acquire) {
                    return gst::PadProbeReturn::Drop;
                }
                if filter_pre_seek
                    && !buffer.flags().contains(gst::BufferFlags::HEADER)
                    && buffer.pts().is_some_and(|pts| pts.nseconds() >= end_ns)
                {
                    return gst::PadProbeReturn::Drop;
                }
                gst::PadProbeReturn::Ok
            }
            Some(gst::PadProbeData::BufferList(list)) => {
                if !segment_seen.load(Ordering::Acquire) {
                    return gst::PadProbeReturn::Drop;
                }
                if !filter_pre_seek {
                    return gst::PadProbeReturn::Ok;
                }
                let mut saw_any = false;
                let mut any_kept = false;
                for buffer in list.iter() {
                    saw_any = true;
                    if buffer.flags().contains(gst::BufferFlags::HEADER)
                        || buffer.pts().is_none_or(|pts| pts.nseconds() < end_ns)
                    {
                        any_kept = true;
                    }
                }
                if saw_any && !any_kept {
                    gst::PadProbeReturn::Drop
                } else {
                    gst::PadProbeReturn::Ok
                }
            }
            _ => gst::PadProbeReturn::Ok,
        }
    });
}

/// Builds a stream encoding branch (`prefix_elements... -> stages... -> muxer`),
/// adds it to `pipeline`, links it to `muxer`, and synchronizes element states.
fn attach_stream_branch(
    pipeline: &gst::Pipeline,
    muxer: &gst::Element,
    prefix_factories: &[&str],
    stages: &[&[&'static str]],
) -> Result<gst::Element, String> {
    let mut elements: Vec<gst::Element> = Vec::with_capacity(prefix_factories.len() + stages.len());

    for &factory in prefix_factories {
        let element = gst::ElementFactory::make(factory)
            .build()
            .map_err(|error| format!("Could not create {factory}: {error}"))?;
        elements.push(element);
    }

    for stage in stages {
        let factory = resolve_factory(stage).ok_or_else(|| {
            format!("Missing GStreamer plugin element: {}.", stage.join(" or "))
        })?;
        let element = gst::ElementFactory::make(factory)
            .build()
            .map_err(|error| format!("Could not create {factory}: {error}"))?;
        elements.push(element);
    }

    let refs: Vec<&gst::Element> = elements.iter().collect();
    pipeline
        .add_many(&refs)
        .map_err(|error| format!("Could not add stream branch elements: {error}"))?;
    gst::Element::link_many(&refs)
        .map_err(|error| format!("Could not link stream branch elements: {error}"))?;

    let last = elements
        .last()
        .ok_or_else(|| "Stream branch has no elements.".to_string())?;
    last.link(muxer)
        .map_err(|error| format!("Could not link stream branch to muxer: {error}"))?;

    for element in &elements {
        element
            .sync_state_with_parent()
            .map_err(|error| format!("Could not synchronize branch element state: {error}"))?;
    }

    elements
        .into_iter()
        .next()
        .ok_or_else(|| "Stream branch has no entry element.".to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        export_video_sync, is_fast_cut_frame_past_end, lookup_video_entry,
        probe_video_export_capabilities,
    };
    use crate::trim::{ExportRequest, TrimMode, TrimRange};
    use gstreamer as gst;
    use gst::prelude::*;
    use gtk::gio::prelude::FileExt;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_VIDEO_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_VIDEO_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "minimal-media-video-export-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create video export test dir");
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

    fn inspect_media_duration_ns(path: &Path) -> Option<u64> {
        let uri = gtk::gio::File::for_path(path).uri();
        let pipeline = gst::Pipeline::with_name("mm-video-inspect");
        let decode = gst::ElementFactory::make("uridecodebin")
            .property("uri", uri.as_str())
            .build()
            .ok()?;
        let pipeline_weak = pipeline.downgrade();
        decode.connect_pad_added(move |_src, pad| {
            let Some(pipeline) = pipeline_weak.upgrade() else {
                return;
            };
            let Ok(sink) = gst::ElementFactory::make("fakesink")
                .property("sync", false)
                .build()
            else {
                return;
            };
            if pipeline.add(&sink).is_ok() {
                let _ = sink.sync_state_with_parent();
                if let Some(sink_pad) = sink.static_pad("sink") {
                    let _ = pad.link(&sink_pad);
                }
            }
        });
        pipeline.add(&decode).ok()?;
        let bus = pipeline.bus()?;
        pipeline.set_state(gst::State::Playing).ok()?;
        let mut duration = None;
        while let Some(msg) = bus.timed_pop_filtered(
            Some(gst::ClockTime::from_seconds(10)),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            duration = pipeline
                .query_duration::<gst::ClockTime>()
                .map(gst::ClockTime::nseconds);
            if matches!(
                msg.view(),
                gst::MessageView::Eos(..) | gst::MessageView::Error(..)
            ) {
                break;
            }
        }
        let _ = pipeline.set_state(gst::State::Null);
        duration
    }

    fn generate_test_video(path: &Path, muxer_name: &str, with_audio: bool, num_frames: i32) {
        let gen = gst::Pipeline::with_name("mm-gen-video");
        let vsrc = gst::ElementFactory::make("videotestsrc")
            .property("num-buffers", num_frames)
            .build()
            .expect("videotestsrc");
        let vcaps = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 160i32)
            .field("height", 120i32)
            .field("framerate", gst::Fraction::new(15, 1))
            .build();
        let vfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &vcaps)
            .build()
            .expect("vfilter");
        let vq = gst::ElementFactory::make("queue").build().expect("vq");
        let venc = gst::ElementFactory::make("x264enc").build().expect("venc");
        venc.set_property_from_str("key-int-max", "15");
        let vparse = gst::ElementFactory::make("h264parse")
            .build()
            .expect("vparse");
        let mux = gst::ElementFactory::make(muxer_name)
            .build()
            .expect("muxer");
        let sink = gst::ElementFactory::make("filesink")
            .property("location", path)
            .property("sync", false)
            .build()
            .expect("filesink");

        gen.add_many([&vsrc, &vfilter, &vq, &venc, &vparse, &mux, &sink])
            .expect("add video gen elements");
        gst::Element::link_many([&vsrc, &vfilter, &vq, &venc, &vparse, &mux])
            .expect("link video gen branch");
        mux.link(&sink).expect("link muxer to filesink");

        if with_audio {
            // At 44.1 kHz / 1024 samples per buffer, ~44 buffers per second.
            let audio_buffers = (num_frames * 44) / 15;
            let asrc = gst::ElementFactory::make("audiotestsrc")
                .property("num-buffers", audio_buffers)
                .build()
                .expect("audiotestsrc");
            let acaps = gst::Caps::builder("audio/x-raw")
                .field("rate", 44_100i32)
                .field("channels", 1i32)
                .build();
            let afilter = gst::ElementFactory::make("capsfilter")
                .property("caps", &acaps)
                .build()
                .expect("afilter");
            let aq = gst::ElementFactory::make("queue").build().expect("aq");
            let aenc = gst::ElementFactory::make("avenc_aac")
                .build()
                .expect("aenc");
            let aparse = gst::ElementFactory::make("aacparse")
                .build()
                .expect("aparse");

            gen.add_many([&asrc, &afilter, &aq, &aenc, &aparse])
                .expect("add audio gen elements");
            gst::Element::link_many([&asrc, &afilter, &aq, &aenc, &aparse, &mux])
                .expect("link audio gen branch");
        }

        let bus = gen.bus().expect("gen bus");
        gen.set_state(gst::State::Playing).expect("start gen video");
        while let Some(msg) = bus.timed_pop_filtered(
            Some(gst::ClockTime::from_seconds(15)),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            if matches!(
                msg.view(),
                gst::MessageView::Eos(..) | gst::MessageView::Error(..)
            ) {
                break;
            }
        }
        let _ = gen.set_state(gst::State::Null);
    }

    #[test]
    fn video_export_table_covers_all_supported_video_extensions() {
        for ext in ["mp4", "MP4", "mkv", "mov", "avi"] {
            assert!(
                lookup_video_entry(Path::new(&format!("clip.{ext}"))).is_some(),
                "expected video export table entry for .{ext}"
            );
        }
        assert!(lookup_video_entry(Path::new("song.mp3")).is_none());
        assert!(lookup_video_entry(Path::new("photo.png")).is_none());

        let unsupported = probe_video_export_capabilities(Path::new("notes.txt"));
        assert!(!unsupported.any_supported());
        assert!(!unsupported.fast_cut.reason.is_empty());
        assert!(!unsupported.accurate_cut.reason.is_empty());
    }

    #[test]
    fn fast_cut_end_filter_preserves_headers_and_bframe_references() {
        if gst::init().is_err() {
            return;
        }
        let end = 10_000_000_000;

        let mut header = gst::Buffer::new();
        {
            let m = header.get_mut().expect("mutable header");
            m.set_flags(gst::BufferFlags::HEADER);
            m.set_pts(gst::ClockTime::from_seconds(12));
        }
        assert!(!is_fast_cut_frame_past_end(&header, end));

        // B-frame reference: PTS >= end but DTS < end must be kept.
        let mut bframe_ref = gst::Buffer::new();
        {
            let m = bframe_ref.get_mut().expect("mutable ref");
            m.set_pts(gst::ClockTime::from_mseconds(10_040));
            m.set_dts(gst::ClockTime::from_mseconds(9_960));
        }
        assert!(!is_fast_cut_frame_past_end(&bframe_ref, end));

        // Frame whose PTS and DTS are both >= end is dropped.
        let mut past_end = gst::Buffer::new();
        {
            let m = past_end.get_mut().expect("mutable past_end");
            m.set_pts(gst::ClockTime::from_mseconds(10_080));
            m.set_dts(gst::ClockTime::from_mseconds(10_000));
        }
        assert!(is_fast_cut_frame_past_end(&past_end, end));
    }

    #[test]
    fn exports_trimmed_video_only_mkv_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        for factory in [
            "videotestsrc",
            "capsfilter",
            "x264enc",
            "h264parse",
            "matroskamux",
            "filesink",
            "uridecodebin",
            "queue",
            "videoconvert",
            "fakesink",
        ] {
            if gst::ElementFactory::find(factory).is_none() {
                return;
            }
        }

        let dir = TestDir::new();
        let source = dir.path().join("silent.mkv");
        let caps_probe = probe_video_export_capabilities(&source);
        if !caps_probe.accurate_cut.supported {
            return;
        }

        generate_test_video(&source, "matroskamux", false, 30);

        let destination = dir.path().join("silent_trimmed.mkv");
        let mut range = TrimRange::new(2_000_000_000).expect("2s range");
        range.set_start_ns(500_000_000);
        range.set_end_ns(1_500_000_000);

        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        let outcome = export_video_sync(
            &ExportRequest {
                source,
                destination: destination.clone(),
                range,
                mode: TrimMode::AccurateCut,
                allow_overwrite: false,
            },
            &cancel,
            &progress,
        )
        .expect("silent mkv trim export succeeds");

        assert_eq!(outcome.path, destination);
        assert!(outcome.actual_range_ns.is_none());
        assert!(destination.is_file());
        assert_eq!(f64::from_bits(progress.load(Ordering::Relaxed)), 1.0);
        if let Some(dur_ns) = inspect_media_duration_ns(&destination) {
            assert!(
                (700_000_000..=1_400_000_000).contains(&dur_ns),
                "expected ~1.0 s trimmed MKV duration, got {dur_ns} ns"
            );
        }
    }

    #[test]
    fn exports_trimmed_av_mp4_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        for factory in [
            "videotestsrc",
            "audiotestsrc",
            "capsfilter",
            "x264enc",
            "h264parse",
            "avenc_aac",
            "aacparse",
            "mp4mux",
            "filesink",
            "uridecodebin",
            "queue",
            "videoconvert",
            "audioconvert",
            "audioresample",
            "fakesink",
        ] {
            if gst::ElementFactory::find(factory).is_none() {
                return;
            }
        }

        let dir = TestDir::new();
        let source = dir.path().join("av.mp4");
        let caps_probe = probe_video_export_capabilities(&source);
        if !caps_probe.accurate_cut.supported {
            return;
        }

        generate_test_video(&source, "mp4mux", true, 30);

        let destination = dir.path().join("av_trimmed.mp4");
        let mut range = TrimRange::new(2_000_000_000).expect("2s range");
        range.set_start_ns(500_000_000);
        range.set_end_ns(1_500_000_000);

        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        export_video_sync(
            &ExportRequest {
                source,
                destination: destination.clone(),
                range,
                mode: TrimMode::AccurateCut,
                allow_overwrite: false,
            },
            &cancel,
            &progress,
        )
        .expect("av mp4 trim export succeeds");

        assert!(destination.is_file());
        assert_eq!(f64::from_bits(progress.load(Ordering::Relaxed)), 1.0);
        if let Some(dur_ns) = inspect_media_duration_ns(&destination) {
            assert!(
                (700_000_000..=1_400_000_000).contains(&dur_ns),
                "expected ~1.0 s trimmed MP4 duration, got {dur_ns} ns"
            );
        }
    }

    #[test]
    fn exports_fast_cut_mkv_and_mp4_snapped_to_keyframes_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        for factory in [
            "videotestsrc",
            "audiotestsrc",
            "capsfilter",
            "x264enc",
            "h264parse",
            "avenc_aac",
            "aacparse",
            "mp4mux",
            "matroskamux",
            "filesrc",
            "parsebin",
            "queue",
            "filesink",
            "uridecodebin",
            "fakesink",
        ] {
            if gst::ElementFactory::find(factory).is_none() {
                return;
            }
        }

        let dir = TestDir::new();
        // 3.0 s @ 15 fps with key-int-max=15 -> keyframes at 0.0 s, 1.0 s, 2.0 s.
        let mut range = TrimRange::new(3_000_000_000).expect("3s range");
        range.set_start_ns(1_400_000_000);
        range.set_end_ns(2_500_000_000);

        for (src_name, dst_name, muxer_name, with_audio) in [
            ("fast_silent.mkv", "fast_silent_trimmed.mkv", "matroskamux", false),
            ("fast_av.mp4", "fast_av_trimmed.mp4", "mp4mux", true),
        ] {
            let source = dir.path().join(src_name);
            let caps_probe = probe_video_export_capabilities(&source);
            if !caps_probe.fast_cut.supported {
                continue;
            }
            generate_test_video(&source, muxer_name, with_audio, 45);

            let destination = dir.path().join(dst_name);
            let cancel = AtomicBool::new(false);
            let progress = AtomicU64::new(0);
            let outcome = export_video_sync(
                &ExportRequest {
                    source,
                    destination: destination.clone(),
                    range,
                    mode: TrimMode::FastCut,
                    allow_overwrite: false,
                },
                &cancel,
                &progress,
            )
            .expect("fast cut video export succeeds");

            assert!(destination.is_file());
            assert_eq!(f64::from_bits(progress.load(Ordering::Relaxed)), 1.0);
            let (actual_start, actual_end) = outcome
                .actual_range_ns
                .expect("fast cut reports actual keyframe-snapped bounds");
            assert!(
                actual_start <= 1_400_000_000,
                "{dst_name}: expected keyframe snap at or before 1.4 s, got {actual_start} ns"
            );
            assert!(
                actual_end > actual_start,
                "{dst_name}: expected actual_end ({actual_end}) > actual_start ({actual_start})"
            );
            if let Some(dur_ns) = inspect_media_duration_ns(&destination) {
                assert!(
                    (800_000_000..=2_200_000_000).contains(&dur_ns),
                    "{dst_name}: unexpected fast-cut duration {dur_ns} ns (actual {actual_start}..{actual_end})"
                );
            }
        }
    }
}
