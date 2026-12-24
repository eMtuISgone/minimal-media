//! Table-driven GStreamer video trim export engine (Accurate Cut).
//!
//! Supported container/codec combinations are declared in [`VIDEO_EXPORT_TABLE`].
//! Both video+audio and video-only (silent) files are supported. Video Fast Cut
//! (GStreamer stream-copy remuxing) was evaluated in the M8.3 spike and disabled
//! as unreliable; Accurate Cut provides frame-exact trimming across all
//! supported video containers.
//!
//! Exports always write to a sibling temporary file and atomically rename only
//! after EOS succeeds and the pipeline reaches `NULL`.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gst::prelude::*;
use gstreamer as gst;
use gtk::gio::prelude::*;
use tracing::{debug, info};

use super::export::{
    apply_tags_to_tail, compute_export_progress, handle_bus_message, install_trim_range_probe,
    publish_export, resolve_factory, BusOutcome, ExportControl, ExportRequest,
    FormatExportCapabilities, MediaSamples, ModeAvailability, PipelineGuard, BUS_POLL_MS,
};
use super::model::{temporary_export_path, validate_export_extension, TrimMode};
use crate::atomic_output::TempFileGuard;

#[derive(Debug, Clone, Copy)]
struct VideoAccurateSpec {
    video_stages: &'static [&'static [&'static str]],
    audio_stages: &'static [&'static [&'static str]],
    muxers: &'static [&'static str],
    note: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct VideoExportEntry {
    extensions: &'static [&'static str],
    format_label: &'static str,
    accurate_cut: VideoAccurateSpec,
    fast_cut_reason: &'static str,
}

const VIDEO_FAST_CUT_DISABLED_NOTE: &str =
    "Fast Cut is unavailable for video; use Accurate Cut for exact frame trimming.";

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
        fast_cut_reason: VIDEO_FAST_CUT_DISABLED_NOTE,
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
        fast_cut_reason: VIDEO_FAST_CUT_DISABLED_NOTE,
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
        fast_cut_reason: VIDEO_FAST_CUT_DISABLED_NOTE,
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
        fast_cut_reason: VIDEO_FAST_CUT_DISABLED_NOTE,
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
        fast_cut: ModeAvailability::unavailable(entry.fast_cut_reason),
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

fn probe_accurate_spec(spec: VideoAccurateSpec) -> ModeAvailability {
    // Only require core video + muxer elements upfront so video-only (silent)
    // clips remain trimmable even if audio encoder plugins are not installed.
    // Audio plugin availability is still validated when an audio stream is
    // actually discovered in `run_video_accurate_pipeline`.
    for factory in ["uridecodebin", "queue", "videoconvert", "filesink"] {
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
    ModeAvailability::available(spec.note)
}

#[derive(Default)]
struct Streams {
    video: Option<PendingStreamPad>,
    audio: Vec<PendingStreamPad>,
    error: Option<&'static str>,
}

struct PendingStreamPad {
    pad: gst::Pad,
    probe_id: gst::PadProbeId,
}

/// Runs a synchronous video trim export to a sibling temp file, then atomically
/// renames it into `request.destination` after EOS succeeds.
pub fn export_video_sync(
    request: &ExportRequest,
    cancel: &AtomicBool,
    progress_bits: &AtomicU64,
) -> Result<PathBuf, String> {
    export_video_ranges(request, cancel, progress_bits, &[])
}

pub(super) fn export_video_ranges(
    request: &ExportRequest,
    cancel: &dyn ExportControl,
    progress_bits: &AtomicU64,
    ranges: &[super::model::TrimRange],
) -> Result<PathBuf, String> {
    validate_export_extension(&request.source, &request.destination)?;
    if !request.allow_overwrite && fs::symlink_metadata(&request.destination).is_ok() {
        return Err("Destination file already exists; overwrite was not confirmed.".to_string());
    }

    let entry = lookup_video_entry(&request.source)
        .ok_or_else(|| "Video export is not supported for this file format.".to_string())?;
    crate::playback::initialize_gstreamer()?;

    if request.mode != TrimMode::AccurateCut {
        return Err(entry.fast_cut_reason.to_string());
    }

    let availability = probe_accurate_spec(entry.accurate_cut);
    if !availability.supported {
        return Err(availability.reason);
    }

    let temp_path = temporary_export_path(&request.destination)?;
    let mut temp_guard = TempFileGuard::reserve(&temp_path)?;

    info!(
        source = %request.source.display(),
        destination = %request.destination.display(),
        mode = ?request.mode,
        start_ns = request.range.start_ns(),
        end_ns = request.range.end_ns(),
        "Starting video trim export"
    );

    run_video_accurate_pipeline(
        request,
        ranges,
        &temp_path,
        entry.accurate_cut,
        cancel,
        progress_bits,
    )?;

    publish_export(&temp_path, request, cancel)?;
    temp_guard.disarm();
    progress_bits.store(1.0_f64.to_bits(), Ordering::Relaxed);

    info!(
        destination = %request.destination.display(),
        "Completed video trim export"
    );
    Ok(request.destination.clone())
}

fn run_video_accurate_pipeline(
    request: &ExportRequest,
    ranges: &[super::model::TrimRange],
    temp_path: &Path,
    spec: VideoAccurateSpec,
    cancel: &dyn ExportControl,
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

    let pending = Arc::new(Mutex::new(Streams::default()));
    let discovery_done = Arc::new(AtomicBool::new(false));
    let video_progress = Arc::new(AtomicU64::new(0));
    connect_av_discovery(&uridecodebin, &pending, &discovery_done);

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
    let samples = MediaSamples::default();
    let mut linked = false;
    let poll_timeout = gst::ClockTime::from_mseconds(BUS_POLL_MS);

    loop {
        if cancel.cancelled() {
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
                    return samples.validate();
                }
            }
        }

        if !linked {
            if discovery_done.load(Ordering::Acquire) {
                while let Some(tag_msg) = bus.pop_filtered(&[gst::MessageType::Tag]) {
                    let _ = handle_bus_message(&tag_msg, &mut collected_tags)?;
                }

                let streams =
                    std::mem::take(&mut *pending.lock().map_err(|_| "Video discovery failed.")?);
                if let Some(reason) = streams.error {
                    return Err(reason.into());
                }
                let video_pending = streams
                    .video
                    .ok_or("No supported video stream was found in this file.")?;

                let filter_pre_seek = !request.range.is_full_duration();
                let video_entry = attach_stream_branch(
                    &guard.0,
                    &muxer,
                    &["queue", "videoconvert"],
                    spec.video_stages,
                    ranges,
                    Some(&samples),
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
                    !ranges.is_empty(),
                    Arc::clone(&video_progress),
                );
                video_pending.pad.link(&video_sink_pad).map_err(|error| {
                    format!("Could not link video stream to export pipeline: {error}")
                })?;

                for audio_pending in &streams.audio {
                    let audio_entry = attach_stream_branch(
                        &guard.0,
                        &muxer,
                        &["queue", "audioconvert", "audioresample"],
                        spec.audio_stages,
                        ranges,
                        None,
                    )?;
                    let audio_sink_pad = audio_entry
                        .static_pad("sink")
                        .ok_or_else(|| "Audio branch has no sink pad.".to_string())?;
                    install_trim_range_probe(
                        &audio_pending.pad,
                        request.range,
                        filter_pre_seek,
                        !ranges.is_empty(),
                        Arc::new(AtomicU64::new(0)),
                    );
                    audio_pending.pad.link(&audio_sink_pad).map_err(|error| {
                        format!("Could not link audio stream to export pipeline: {error}")
                    })?;
                }

                if collected_tags.n_tags() > 0 {
                    apply_tags_to_tail(std::slice::from_ref(&muxer), &collected_tags);
                }

                video_pending.pad.remove_probe(video_pending.probe_id);
                for audio_pending in streams.audio {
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

    samples.validate()
}

fn connect_av_discovery(
    source: &gst::Element,
    pending: &Arc<Mutex<Streams>>,
    discovery_done: &Arc<AtomicBool>,
) {
    let streams = Arc::clone(pending);
    source.connect("unknown-type", false, move |args| {
        if let Ok(caps) = args[2].get::<gst::Caps>() {
            if caps.structure(0).is_some_and(|s| s.name().starts_with("audio/") || s.name().starts_with("video/")) {
                if let Ok(mut streams) = streams.lock() {
                    streams.error = Some("Missing decoder for a video or audio track. Export stopped to avoid losing it.");
                }
            }
        }
        None
    });
    let pending = Arc::clone(pending);
    source.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let Some(s) = caps.structure(0) else { return };
        let Ok(mut streams) = pending.lock() else {
            return;
        };
        let audio = match s.name().as_str() {
            "audio/x-raw" => true,
            "video/x-raw" if streams.video.is_none() => false,
            name if name.starts_with("video/") || name.starts_with("audio/") => {
                streams.error = Some("Cannot export all video and audio tracks in this file.");
                return;
            }
            _ => return, // Subtitle omission is disclosed before export.
        };
        let Some(probe_id) = pad.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_, _| {
            gst::PadProbeReturn::Ok
        }) else {
            streams.error = Some("Could not prepare all tracks for export.");
            return;
        };
        let stream = PendingStreamPad {
            pad: pad.clone(),
            probe_id,
        };
        if audio {
            streams.audio.push(stream);
        } else {
            streams.video = Some(stream);
        }
    });

    let discovery_for_nmp = Arc::clone(discovery_done);
    source.connect_no_more_pads(move |_src| {
        discovery_for_nmp.store(true, Ordering::Release);
    });
}

fn encoding_stage(factory: &str) -> Result<gst::Element, String> {
    let builder = gst::ElementFactory::make(factory);
    // Prefer quality-based encoding. In qual mode x264 still applies the
    // bitrate as a VBV ceiling (kbit/s), not a target file size.
    let builder = match factory {
        "x264enc" => builder
            .property_from_str("pass", "qual")
            .property("quantizer", 20u32)
            .property("bitrate", 100_000u32)
            .property("rc-lookahead", 16i32),
        "avenc_mpeg4" => builder
            .property_from_str("pass", "quant")
            .property("quantizer", 3.0f32),
        // OpenH264 uses bit/s, VA uses kbit/s.
        "openh264enc" => builder.property("bitrate", 8_000_000u32),
        "vah264enc" => builder.property("bitrate", 8_000u32),
        _ => builder,
    };
    builder
        .build()
        .map_err(|error| format!("Could not create {factory}: {error}"))
}

/// Builds a stream encoding branch (`prefix_elements... -> stages... -> muxer`),
/// adds it to `pipeline`, links it to `muxer`, and synchronizes element states.
fn attach_stream_branch(
    pipeline: &gst::Pipeline,
    muxer: &gst::Element,
    prefix_factories: &[&str],
    stages: &[&[&'static str]],
    ranges: &[super::model::TrimRange],
    video_samples: Option<&MediaSamples>,
) -> Result<gst::Element, String> {
    let mut elements: Vec<gst::Element> = Vec::with_capacity(prefix_factories.len() + stages.len());

    for &factory in prefix_factories {
        let element = gst::ElementFactory::make(factory)
            .build()
            .map_err(|error| format!("Could not create {factory}: {error}"))?;
        // Allow audio to get ahead during encoder lookahead. Retain the
        // byte limit on each queue, even for high channel counts.
        if factory == "queue" && video_samples.is_none() {
            element.set_property("max-size-time", 6_000_000_000u64);
            element.set_property("max-size-buffers", 0u32);
        }
        elements.push(element);
    }

    if !ranges.is_empty() {
        elements.push(super::join::stage(ranges, video_samples.is_none())?);
    }
    for stage in stages {
        let factory = resolve_factory(stage)
            .ok_or_else(|| format!("Missing GStreamer plugin element: {}.", stage.join(" or ")))?;
        elements.push(encoding_stage(factory)?);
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
    // Every linked track must actually produce encoded media before EOS.
    video_samples
        .unwrap_or(&MediaSamples::default())
        .watch(&last.static_pad("src").ok_or("Missing encoder output")?)?;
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
    use super::{export_video_sync, lookup_video_entry, probe_video_export_capabilities};
    use crate::trim::{ExportRequest, TrimMode, TrimRange};
    use gst::prelude::*;
    use gstreamer as gst;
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
        inspect_streams(path).map(|(duration, ..)| duration)
    }

    fn inspect_streams(path: &Path) -> Option<(u64, u64, u64, u64)> {
        use std::sync::Arc;
        let audio = Arc::new(AtomicU64::new(0));
        let video = Arc::new(AtomicU64::new(0));
        let tracks = [video.clone(), audio.clone()];
        let count = Arc::new(AtomicU64::new(0));
        let audio_count = count.clone();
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
            let is_audio = pad.current_caps().is_some_and(|c| {
                c.structure(0)
                    .is_some_and(|s| s.name().starts_with("audio/"))
            });
            if is_audio {
                audio_count.fetch_add(1, Ordering::Relaxed);
            }
            let decoded = tracks[usize::from(is_audio)].clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(t) = info.buffer().and_then(|b| b.duration()) {
                    decoded.fetch_add(t.nseconds(), Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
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
        Some((
            duration?,
            video.load(Ordering::Relaxed),
            audio.load(Ordering::Relaxed),
            count.load(Ordering::Relaxed),
        ))
    }

    fn generate_test_video(path: &Path, muxer_name: &str, audio_tracks: usize, num_frames: i32) {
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

        for _ in 0..audio_tracks {
            // At 44.1 kHz / 1024 samples per buffer, ~44 buffers per second.
            let audio_buffers = (num_frames * 44) / 15;
            let asrc = gst::ElementFactory::make("audiotestsrc")
                .property_from_str("wave", "silence")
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
        assert!(!caps_probe.fast_cut.supported);
        if !caps_probe.accurate_cut.supported {
            return;
        }

        generate_test_video(&source, "matroskamux", 0, 30);

        let destination = dir.path().join("silent_trimmed.mkv");
        let mut range = TrimRange::new(2_000_000_000).expect("2s range");
        range.set_start_ns(500_000_000);
        range.set_end_ns(1_500_000_000);

        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        let saved = export_video_sync(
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

        assert_eq!(saved, destination);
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
    fn configures_quality_for_installed_encoders() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        for factory in ["x264enc", "avenc_mpeg4", "openh264enc", "vah264enc"] {
            if gst::ElementFactory::find(factory).is_none() {
                continue;
            }
            let encoder = super::encoding_stage(factory).unwrap();
            match factory {
                "x264enc" => {
                    assert_eq!(encoder.property::<u32>("quantizer"), 20);
                    assert_eq!(encoder.property::<u32>("bitrate"), 100_000);
                }
                "avenc_mpeg4" => assert_eq!(encoder.property::<f32>("quantizer"), 3.0),
                "openh264enc" => assert_eq!(encoder.property::<u32>("bitrate"), 8_000_000),
                _ => assert_eq!(encoder.property::<u32>("bitrate"), 8_000),
            }
        }
    }

    #[test]
    fn keeps_two_audio_tracks_when_trimming_mkv() {
        if crate::playback::initialize_gstreamer().is_err()
            || [
                "matroskamux",
                "matroskademux",
                "x264enc",
                "avdec_h264",
                "h264parse",
                "avenc_aac",
                "aacparse",
                "avdec_aac",
                "opusenc",
                "opusdec",
                "audiotestsrc",
                "videotestsrc",
            ]
            .iter()
            .any(|f| gst::ElementFactory::find(f).is_none())
        {
            return;
        }
        let dir = TestDir::new();
        let source = dir.path().join("dual.mkv");
        generate_test_video(&source, "matroskamux", 2, 60);
        let destination = dir.path().join("trimmed.mkv");
        let mut range = TrimRange::new(4_000_000_000).unwrap();
        range.set_start_ns(500_000_000);
        range.set_end_ns(2_500_000_000);
        export_video_sync(
            &ExportRequest {
                source,
                destination: destination.clone(),
                range,
                mode: TrimMode::AccurateCut,
                allow_overwrite: false,
            },
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        let (_, video, audio, count) = inspect_streams(&destination).unwrap();
        assert_eq!(count, 2);
        assert!(video.abs_diff(2_000_000_000) < 100_000_000, "{video}");
        assert!(audio.abs_diff(4_000_000_000) < 150_000_000, "{audio}");
    }

    #[test]
    fn joins_video_and_audio_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        let dir = TestDir::new();
        for (ext, mux, audio) in [("mkv", "matroskamux", false), ("mp4", "mp4mux", true)] {
            let source = dir.path().join(format!("input.{ext}"));
            if !probe_video_export_capabilities(&source)
                .accurate_cut
                .supported
                || [
                    "x264enc",
                    "videotestsrc",
                    "audiotestsrc",
                    "avdec_h264",
                    "fakesink",
                ]
                .iter()
                .any(|name| gst::ElementFactory::find(name).is_none())
                || (audio && gst::ElementFactory::find("avenc_aac").is_none())
            {
                continue;
            }
            generate_test_video(&source, mux, usize::from(audio), 60);
            let destination = dir.path().join(format!("joined.{ext}"));
            let mut selection = crate::trim::model::Selection::default();
            selection.reset(Some(4_000_000_000));
            selection.set_boundary(true, 400_000_000);
            selection.set_boundary(false, 1_200_000_000);
            selection.add();
            selection.set_boundary(true, 2_600_000_000);
            selection.set_boundary(false, 3_400_000_000);
            let request = ExportRequest {
                source,
                destination: destination.clone(),
                range: selection.bounds().unwrap(),
                mode: TrimMode::AccurateCut,
                allow_overwrite: false,
            };
            super::export_video_ranges(
                &request,
                &AtomicBool::new(false),
                &AtomicU64::new(0),
                &selection.ranges,
            )
            .unwrap();
            let (ns, v, a, _) = inspect_streams(&destination).unwrap();
            // Decoding both tracks catches clipped frames hidden by the longer track.
            assert!(v.abs_diff(1_600_000_000) < 100_000_000);
            if audio {
                assert!(a.abs_diff(v) < 70_000_000);
            } else {
                assert_eq!(a, 0);
            }
            assert!(
                ns.abs_diff(1_600_000_000) < 100_000_000,
                "{ext} duration {ns}"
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

        generate_test_video(&source, "mp4mux", 1, 30);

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
}
