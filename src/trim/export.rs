//! Table-driven GStreamer audio trim export engine (Fast Cut and Accurate Cut).
//!
//! Supported container/codec combinations are defined declaratively in
//! [`AUDIO_EXPORT_TABLE`]. Unsupported combinations or missing system plugins
//! report a clear user-facing reason so the UI can disable them cleanly.
//!
//! Exports always write to a sibling temporary file and atomically rename into
//! place only after EOS succeeds and the pipeline has reached `NULL`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;

use gst::prelude::*;
use gstreamer as gst;
use tracing::debug;

use super::model::{TrimMode, TrimRange};
use super::pipeline::{self, PendingStreamPad, PipelineGuard};

/// Availability status and explanation for one trim mode (`FastCut` / `AccurateCut`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeAvailability {
    pub supported: bool,
    pub reason: String,
}

impl ModeAvailability {
    pub(crate) fn available(note: &str) -> Self {
        Self {
            supported: true,
            reason: note.to_string(),
        }
    }

    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            supported: false,
            reason: reason.into(),
        }
    }
}

/// Export capabilities for a specific source audio or video file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatExportCapabilities {
    pub format_label: &'static str,
    pub fast_cut: ModeAvailability,
    pub accurate_cut: ModeAvailability,
}

impl FormatExportCapabilities {
    pub fn for_mode(&self, mode: TrimMode) -> &ModeAvailability {
        match mode {
            TrimMode::FastCut => &self.fast_cut,
            TrimMode::AccurateCut => &self.accurate_cut,
        }
    }

    pub fn any_supported(&self) -> bool {
        self.fast_cut.supported || self.accurate_cut.supported
    }
}

/// Parameters for a single audio or video trim export operation.
#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub range: TrimRange,
    pub mode: TrimMode,
    pub allow_overwrite: bool,
}

#[derive(Debug, Clone, Copy)]
enum ModeSpec {
    Pipeline {
        /// Ordered tail element stages before `filesink`. Each inner slice
        /// lists candidate GStreamer factory names in priority order.
        stages: &'static [&'static [&'static str]],
        /// Optional capsfilter placed right before `filesink`.
        output_caps: Option<&'static str>,
        /// Required input-side factories checked when probing capability.
        required_input_factories: &'static [&'static str],
        note: &'static str,
    },
    Unsupported(&'static str),
}

#[derive(Debug, Clone, Copy)]
struct AudioExportEntry {
    extensions: &'static [&'static str],
    format_label: &'static str,
    accurate_cut: ModeSpec,
    fast_cut: ModeSpec,
}

/// Declarative container/codec export table for supported audio formats.
const AUDIO_EXPORT_TABLE: &[AudioExportEntry] = &[
    AudioExportEntry {
        extensions: &["mp3"],
        format_label: "MP3",
        accurate_cut: ModeSpec::Pipeline {
            stages: &[&["lamemp3enc"], &["id3v2mux", "id3mux"]],
            output_caps: None,
            required_input_factories: &["uridecodebin", "audioconvert", "audioresample"],
            note: "Exact cut (re-encodes MP3 and preserves ID3 tags and cover art).",
        },
        fast_cut: ModeSpec::Pipeline {
            stages: &[&["id3v2mux", "id3mux"]],
            output_caps: None,
            required_input_factories: &["filesrc", "parsebin", "mpegaudioparse"],
            note: "No re-encoding (cuts at MP3 frame boundaries and preserves ID3 tags).",
        },
    },
    AudioExportEntry {
        extensions: &["flac"],
        format_label: "FLAC",
        accurate_cut: ModeSpec::Pipeline {
            stages: &[&["flacenc"]],
            output_caps: None,
            required_input_factories: &["uridecodebin", "audioconvert", "audioresample"],
            note: "Exact lossless cut (preserves tags and embedded cover art).",
        },
        fast_cut: ModeSpec::Unsupported(
            "Fast Cut is not available for native FLAC; use Accurate Cut (lossless).",
        ),
    },
    AudioExportEntry {
        extensions: &["wav"],
        format_label: "WAV",
        accurate_cut: ModeSpec::Pipeline {
            stages: &[&["wavenc"]],
            output_caps: None,
            required_input_factories: &["uridecodebin", "audioconvert", "audioresample"],
            note: "Exact uncompressed PCM cut.",
        },
        fast_cut: ModeSpec::Pipeline {
            stages: &[&["wavenc"]],
            output_caps: None,
            required_input_factories: &["filesrc", "parsebin", "wavparse"],
            note: "Direct PCM remux without sample conversion.",
        },
    },
    AudioExportEntry {
        extensions: &["ogg"],
        format_label: "Ogg",
        accurate_cut: ModeSpec::Pipeline {
            stages: &[&["vorbisenc"], &["oggmux"]],
            output_caps: None,
            required_input_factories: &["uridecodebin", "audioconvert", "audioresample"],
            note: "Exact cut (re-encodes to Ogg Vorbis and preserves tags).",
        },
        fast_cut: ModeSpec::Pipeline {
            stages: &[&["oggmux"]],
            output_caps: None,
            required_input_factories: &["filesrc", "parsebin", "oggdemux"],
            note: "No re-encoding (remuxes Ogg packets at frame boundaries).",
        },
    },
    AudioExportEntry {
        extensions: &["aac"],
        format_label: "AAC",
        accurate_cut: ModeSpec::Pipeline {
            stages: &[&["avenc_aac", "fdkaacenc", "faac"], &["aacparse"]],
            output_caps: Some("audio/mpeg,mpegversion=4,stream-format=adts"),
            required_input_factories: &["uridecodebin", "audioconvert", "audioresample"],
            note: "Exact cut (re-encodes AAC ADTS stream).",
        },
        fast_cut: ModeSpec::Pipeline {
            stages: &[],
            output_caps: Some("audio/mpeg,stream-format=adts"),
            required_input_factories: &["filesrc", "parsebin", "aacparse"],
            note: "No re-encoding (cuts at AAC ADTS frame boundaries).",
        },
    },
];

/// Probes which trim export modes are supported for `path` given the
/// declarative table and the GStreamer plugins installed on this machine.
pub fn probe_audio_export_capabilities(path: &Path) -> FormatExportCapabilities {
    let Some(entry) = lookup_entry(path) else {
        let message = "Audio export is not supported for this file format.";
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
        fast_cut: probe_mode_spec(entry.fast_cut),
        accurate_cut: probe_mode_spec(entry.accurate_cut),
    }
}

fn lookup_entry(path: &Path) -> Option<&'static AudioExportEntry> {
    let ext = path.extension().and_then(OsStr::to_str)?;
    AUDIO_EXPORT_TABLE.iter().find(|entry| {
        entry
            .extensions
            .iter()
            .any(|supported| ext.eq_ignore_ascii_case(supported))
    })
}

pub(crate) fn resolve_factory(candidates: &[&'static str]) -> Option<&'static str> {
    candidates
        .iter()
        .copied()
        .find(|name| gst::ElementFactory::find(name).is_some())
}

fn probe_mode_spec(spec: ModeSpec) -> ModeAvailability {
    match spec {
        ModeSpec::Unsupported(reason) => ModeAvailability::unavailable(reason),
        ModeSpec::Pipeline {
            stages,
            output_caps,
            required_input_factories,
            note,
        } => {
            if gst::ElementFactory::find("filesink").is_none() {
                return ModeAvailability::unavailable("Missing GStreamer element: filesink.");
            }
            if output_caps.is_some() && gst::ElementFactory::find("capsfilter").is_none() {
                return ModeAvailability::unavailable("Missing GStreamer element: capsfilter.");
            }
            for &factory in required_input_factories {
                if gst::ElementFactory::find(factory).is_none() {
                    return ModeAvailability::unavailable(format!(
                        "Missing GStreamer plugin element: {factory}."
                    ));
                }
            }
            for stage in stages {
                if resolve_factory(stage).is_none() {
                    return ModeAvailability::unavailable(format!(
                        "Missing GStreamer plugin element: {}.",
                        stage.join(" or ")
                    ));
                }
            }
            ModeAvailability::available(note)
        }
    }
}

/// A UI request and the worker compete for a single transition out of RUNNING.
/// Synchronous callers retain their existing caller-owned cancellation flag.
pub(super) trait ExportControl {
    fn cancelled(&self) -> bool;
    fn begin_publish(&self) -> bool;
}

impl ExportControl for AtomicBool {
    fn cancelled(&self) -> bool {
        self.load(Ordering::Acquire)
    }
    fn begin_publish(&self) -> bool {
        !self.cancelled()
    }
}

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const PUBLISHING: u8 = 2;

#[derive(Default)]
struct JobState(AtomicU8);

impl JobState {
    fn cancel(&self) -> bool {
        self.0
            .compare_exchange(RUNNING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            != Err(PUBLISHING)
    }
}

impl ExportControl for JobState {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == CANCELLED
    }
    fn begin_publish(&self) -> bool {
        self.0
            .compare_exchange(RUNNING, PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Observe the primary stream before muxing. A container header or audio
/// track alone must never count as a successful video export.
#[derive(Default)]
pub(super) struct MediaSamples(Arc<AtomicBool>);

impl MediaSamples {
    pub(super) fn watch(&self, pad: &gst::Pad) -> Result<(), String> {
        let seen = self.0.clone();
        pad.add_probe(
            gst::PadProbeType::BUFFER
                | gst::PadProbeType::BUFFER_LIST
                | gst::PadProbeType::EVENT_DOWNSTREAM,
            move |pad, info| {
                // The probe removes itself on the first sample. Forwarding EOS
                // before then makes wavenc emit a RIFF header without a segment.
                if info
                    .event()
                    .is_some_and(|event| event.type_() == gst::EventType::Eos)
                {
                    if let Some(parent) = pad.parent_element() {
                        gst::element_error!(
                            parent,
                            gst::StreamError::Failed,
                            ("No media samples in the selection.")
                        );
                        return gst::PadProbeReturn::Drop;
                    }
                }
                let sample = |buffer: &gst::BufferRef| {
                    buffer.size() > 0
                        && !buffer
                            .flags()
                            .intersects(gst::BufferFlags::GAP | gst::BufferFlags::DECODE_ONLY)
                        && (!buffer.flags().contains(gst::BufferFlags::HEADER)
                            || (buffer.pts().is_some()
                                && buffer.duration().is_some_and(|d| d > gst::ClockTime::ZERO)))
                };
                if info.buffer().is_some_and(|buf| sample(buf))
                    || info
                        .buffer_list()
                        .is_some_and(|list| list.iter().any(sample))
                {
                    seen.store(true, Ordering::Release);
                    return gst::PadProbeReturn::Remove;
                }
                gst::PadProbeReturn::Ok
            },
        )
        .ok_or("Could not monitor exported media")?;
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.0.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err("No media samples in the selection.".into())
        }
    }
}

/// Cancellable background audio or video trim export handle.
///
/// Dropping this handle cancels the export, tears down its GStreamer pipeline,
/// and deletes any incomplete temporary file.
pub struct ExportJob {
    cancel: Arc<JobState>,
    progress_bits: Arc<AtomicU64>,
    result_rx: Receiver<Result<PathBuf, String>>,
}

impl ExportJob {
    /// Starts an asynchronous audio export on a single short-lived worker thread.
    pub fn start(request: ExportRequest) -> Result<Self, String> {
        Self::start_selection(request, vec![], false, None)
    }

    pub fn start_video(request: ExportRequest) -> Result<Self, String> {
        Self::start_selection(request, vec![], true, None)
    }

    pub(super) fn start_selection(
        request: ExportRequest,
        mut ranges: Vec<TrimRange>,
        video: bool,
        approved: Option<pipeline::ExportFiles>,
    ) -> Result<Self, String> {
        let files = match approved {
            Some(files) => files,
            None => pipeline::ExportFiles::capture(&request)?,
        };
        if ranges.len() == 1 {
            ranges.clear();
        }
        if !ranges.is_empty() && request.mode != TrimMode::AccurateCut {
            return Err("Multiple ranges require Accurate Cut.".into());
        }
        Self::start_with_worker(
            if video {
                "mm-video-export"
            } else {
                "mm-audio-export"
            },
            request,
            move |request, cancel, progress| {
                if video {
                    super::video_export::export_video_ranges(
                        request, cancel, progress, &ranges, files,
                    )
                } else {
                    export_audio_ranges(request, cancel, progress, &ranges, files)
                }
            },
        )
    }

    fn start_with_worker(
        thread_name: &str,
        request: ExportRequest,
        runner: impl FnOnce(&ExportRequest, &dyn ExportControl, &AtomicU64) -> Result<PathBuf, String>
            + Send
            + 'static,
    ) -> Result<Self, String> {
        let cancel = Arc::new(JobState::default());
        let worker_cancel = Arc::clone(&cancel);
        let progress_bits = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
        let worker_progress = Arc::clone(&progress_bits);
        let (result_tx, result_rx) = mpsc::channel();

        thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let result = runner(&request, worker_cancel.as_ref(), &worker_progress)
                    .map(|path| crate::library::canonical_media_path(&path).unwrap_or(path));
                let _ = result_tx.send(result);
            })
            .map_err(|error| format!("Could not start export worker thread: {error}"))?;

        Ok(Self {
            cancel,
            progress_bits,
            result_rx,
        })
    }

    /// Requests cancellation; the worker stops the pipeline and deletes the temp file.
    pub fn cancel(&self) {
        self.try_cancel();
    }

    pub(super) fn try_cancel(&self) -> bool {
        self.cancel.cancel()
    }

    /// Returns the latest export progress in `0.0..=1.0`.
    pub fn progress(&self) -> f64 {
        f64::from_bits(self.progress_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// Non-blocking completion poll from the GTK main thread.
    pub fn try_recv(&self) -> Option<Result<PathBuf, String>> {
        match self.result_rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Export worker exited unexpectedly.".to_string()))
            }
        }
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Runs a synchronous audio trim export to a sibling temp file, then atomically
/// renames it into `request.destination` after EOS succeeds.
pub fn export_audio_sync(
    request: &ExportRequest,
    cancel: &AtomicBool,
    progress_bits: &AtomicU64,
) -> Result<PathBuf, String> {
    export_audio_ranges(
        request,
        cancel,
        progress_bits,
        &[],
        pipeline::ExportFiles::capture(request)?,
    )
}

pub(super) fn export_audio_ranges(
    request: &ExportRequest,
    cancel: &dyn ExportControl,
    progress_bits: &AtomicU64,
    ranges: &[super::model::TrimRange],
    files: pipeline::ExportFiles,
) -> Result<PathBuf, String> {
    pipeline::validate_destination(request)?;
    let entry = lookup_entry(&request.source)
        .ok_or_else(|| "Audio export is not supported for this file format.".to_string())?;
    crate::playback::initialize_gstreamer()?;

    let spec = match request.mode {
        TrimMode::FastCut => entry.fast_cut,
        TrimMode::AccurateCut => entry.accurate_cut,
    };
    let availability = probe_mode_spec(spec);
    if !availability.supported {
        return Err(availability.reason);
    }

    let ModeSpec::Pipeline {
        stages,
        output_caps,
        ..
    } = spec
    else {
        return Err(availability.reason);
    };

    pipeline::write_export(request, cancel, progress_bits, files, |temp_path| {
        if entry.extensions.contains(&"ogg") {
            check_ogg_streams(&request.source, cancel)?;
        } else {
            verify_audio_input(&request.source, entry.extensions[0])?;
        }
        run_export_pipeline(
            request,
            ranges,
            temp_path,
            stages,
            output_caps,
            cancel,
            progress_bits,
        )
    })
}

// Check before decoding. After uridecodebin, an incorrectly named container
// can look like ordinary PCM and the first audio pad can hide other tracks.
fn verify_audio_input(path: &Path, extension: &str) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    // Skip leading ID3v2 metadata without reading large cover art into RAM.
    let mut header = [0; 10];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;
    let offset = if header.starts_with(b"ID3") {
        if header[6..].iter().any(|b| b & 0x80 != 0) {
            return Err("Invalid ID3 header.".into());
        }
        let size = header[6..]
            .iter()
            .fold(0u64, |n, &b| (n << 7) | u64::from(b));
        let footer = header[3] == 4 && header[5] & 0x10 != 0;
        10 + size + if footer { 10 } else { 0 }
    } else {
        0
    };
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(65536);
    file.take(65536)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let (_, caps) = gst::SliceTypeFind::type_find(&bytes);
    let matches = caps
        .as_ref()
        .and_then(|c| c.structure(0))
        .is_some_and(|s| match extension {
            "wav" => matches!(s.name().as_str(), "audio/x-wav" | "audio/x-rf64"),
            "flac" => s.name() == "audio/x-flac",
            "mp3" => is_mp3(s),
            "aac" => s.name() == "audio/mpeg" && matches!(s.get::<i32>("mpegversion"), Ok(2 | 4)),
            _ => false,
        });
    if !matches {
        return Err(format!(
            "Cannot verify .{extension} audio. Check the file format and extension."
        ));
    }
    Ok(())
}

fn is_mp3(s: &gst::StructureRef) -> bool {
    s.name() == "audio/mpeg"
        && s.get::<i32>("mpegversion") == Ok(1)
        && s.get::<i32>("layer") == Ok(3)
}

// Decoders can omit unknown streams. Check physical Ogg pages before either
// remuxing or decoding, including chained streams beyond the first EOS.
// Skip packet data; cover art in audio tags is not a separate logical stream.
fn check_ogg_streams(path: &Path, cancel: &dyn ExportControl) -> Result<(), String> {
    use std::io::{BufReader, Read};
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut remaining = file.metadata().map_err(|e| e.to_string())?.len();
    let mut input = BufReader::with_capacity(65536, file);
    let mut serial = None;
    let mut ended = false;
    let invalid = "Cannot verify Ogg streams. The file may be incomplete.";
    while remaining > 0 {
        if cancel.cancelled() {
            return Err("Export cancelled.".into());
        }
        let mut header = [0u8; 27];
        input.read_exact(&mut header).map_err(|_| invalid)?;
        if &header[..5] != b"OggS\x00" {
            return Err(invalid.into());
        }
        let bos = header[5] & 2 != 0;
        let id = [header[14], header[15], header[16], header[17]];
        if serial.is_none() && !bos {
            return Err(invalid.into());
        }
        if serial.is_some_and(|s| s != id || bos || ended) {
            return Err("Cannot trim multiple Ogg streams without losing tracks. Choose a single audio stream file.".into());
        }
        serial = Some(id);
        ended = header[5] & 4 != 0;
        let mut table = [0u8; 255];
        let laces = &mut table[..usize::from(header[26])];
        input.read_exact(laces).map_err(|_| invalid)?;
        let bytes: u64 = laces.iter().map(|&n| u64::from(n)).sum();
        remaining = remaining
            .checked_sub(27 + laces.len() as u64 + bytes)
            .ok_or(invalid)?;
        input
            .seek_relative(bytes as i64)
            .map_err(|e| e.to_string())?;
    }
    if !ended {
        return Err(invalid.into());
    }
    Ok(())
}

// A flushing seek can skip in-band Vorbis headers. Without the setup
// packet oggmux miscounts long blocks. Vorbis also needs one preceding
// packet to decode the first kept block. Hold only that compressed packet.
fn prepare_vorbis_cut(pad: &gst::Pad, range: TrimRange) -> Result<(), String> {
    let Some(caps) = pad.current_caps() else {
        return Ok(());
    };
    let Some(s) = caps.structure(0).filter(|s| s.name() == "audio/x-vorbis") else {
        return Ok(());
    };
    let unsupported = "Cannot verify Vorbis packets. Use Accurate Cut.";
    let headers = s
        .get::<gst::Array>("streamheader")
        .map_err(|_| unsupported)?;
    let headers = headers
        .iter()
        .map(|v| v.get::<gst::Buffer>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| unsupported)?;
    if headers.len() != 3 {
        return Err(unsupported.into());
    }
    let start = gst::ClockTime::from_nseconds(range.start_ns());
    let end = gst::ClockTime::from_nseconds(range.end_ns());
    let ready = AtomicBool::new(false);
    let primed = AtomicBool::new(false);
    let previous = Mutex::new(None::<gst::Buffer>);
    pad.add_probe(
        gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_FLUSH,
        move |pad, info| {
            use gst::PadProbeReturn as Probe;
            if let Some(event) = info.event() {
                ready.store(
                    event.type_() == gst::EventType::FlushStop,
                    Ordering::Release,
                );
                return Probe::Ok;
            }
            if !ready.load(Ordering::Acquire) {
                return Probe::Ok;
            }
            let Some(buf) = info.buffer_mut() else {
                return Probe::Ok;
            };
            if buf.flags().contains(gst::BufferFlags::HEADER) {
                return Probe::Drop;
            }
            let Some(pts) = buf.pts() else {
                return Probe::Drop;
            };
            // Snap both edges to the nearest packet boundary.
            let middle = buf.duration().map_or(pts, |d| pts.saturating_add(d / 2));
            if middle >= end {
                return Probe::Drop;
            }
            if primed.load(Ordering::Relaxed) {
                return Probe::Ok;
            }
            let Ok(mut last) = previous.lock() else {
                return Probe::Drop;
            };
            if middle < start || buf.duration() == Some(gst::ClockTime::ZERO) {
                *last = Some(buf.clone());
                return Probe::Drop;
            }
            let Some(sink) = pad.peer() else {
                return Probe::Drop;
            };
            let mut send = || -> Result<(), gst::FlowError> {
                for header in &headers {
                    let mut h = header.clone();
                    h.make_mut().set_flags(gst::BufferFlags::HEADER);
                    sink.chain(h)?;
                }
                if let Some(mut prior) = last.take() {
                    let b = prior.make_mut();
                    b.set_pts(start);
                    b.set_duration(None);
                    b.set_flags(gst::BufferFlags::DECODE_ONLY);
                    sink.chain(prior)?;
                }
                Ok(())
            };
            if send().is_err() {
                if let Some(parent) = pad.parent_element() {
                    gst::element_error!(
                        parent,
                        gst::StreamError::Failed,
                        ("Could not prime Vorbis cut.")
                    );
                }
                return Probe::Drop;
            }
            // oggmux drops a packet whose timestamp precedes the segment.
            if pts < start {
                buf.make_mut().set_pts(start);
            }
            primed.store(true, Ordering::Relaxed);
            Probe::Ok
        },
    )
    .ok_or(unsupported)?;
    Ok(())
}

fn run_export_pipeline(
    request: &ExportRequest,
    ranges: &[super::model::TrimRange],
    temp_path: &Path,
    stages: &[&[&'static str]],
    output_caps: Option<&str>,
    cancel: &dyn ExportControl,
    progress_bits: &AtomicU64,
) -> Result<(), String> {
    let pipeline = gst::Pipeline::with_name("mm-audio-export");

    // Build source / parser front-end.
    let dynamic_source = match request.mode {
        TrimMode::AccurateCut => {
            let uridecodebin = pipeline::decoder(&request.source)?;
            pipeline.add(&uridecodebin).map_err(|error| {
                format!("Could not add uridecodebin to export pipeline: {error}")
            })?;
            uridecodebin
        }
        TrimMode::FastCut => {
            let filesrc = gst::ElementFactory::make("filesrc")
                .property("location", &request.source)
                .build()
                .map_err(|error| format!("Could not create filesrc: {error}"))?;
            let parsebin = gst::ElementFactory::make("parsebin")
                .build()
                .map_err(|error| format!("Could not create parsebin: {error}"))?;
            pipeline
                .add_many([&filesrc, &parsebin])
                .map_err(|error| format!("Could not add fast-cut input elements: {error}"))?;
            filesrc
                .link(&parsebin)
                .map_err(|error| format!("Could not link filesrc to parsebin: {error}"))?;
            parsebin
        }
    };

    // Build tail elements: [audioconvert, audioresample,] <stages...>, [capsfilter], filesink.
    let mut tail_elements: Vec<gst::Element> = Vec::new();
    if request.mode == TrimMode::AccurateCut {
        let convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|error| format!("Could not create audioconvert: {error}"))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|error| format!("Could not create audioresample: {error}"))?;
        tail_elements.push(convert);
        tail_elements.push(resample);
        if !ranges.is_empty() {
            tail_elements.push(super::join::stage(ranges, true)?);
        }
    }

    let first_stage = tail_elements.len();
    for stage in stages {
        let factory = resolve_factory(stage)
            .ok_or_else(|| format!("Missing GStreamer plugin element: {}.", stage.join(" or ")))?;
        let element = gst::ElementFactory::make(factory)
            .build()
            .map_err(|error| format!("Could not create {factory}: {error}"))?;
        tail_elements.push(element);
    }

    if let Some(caps_str) = output_caps {
        let caps = gst::Caps::from_str(caps_str)
            .map_err(|error| format!("Invalid output caps '{caps_str}': {error}"))?;
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|error| format!("Could not create capsfilter: {error}"))?;
        tail_elements.push(capsfilter);
    }

    // `async=false` lets the pipeline start without waiting on a blocked tail;
    // `sync=false` runs export as fast as CPU/IO allows.
    let filesink = pipeline::output_sink(temp_path)?;
    tail_elements.push(filesink);

    let tail_refs: Vec<&gst::Element> = tail_elements.iter().collect();
    pipeline
        .add_many(&tail_refs)
        .map_err(|error| format!("Could not add export tail elements: {error}"))?;
    gst::Element::link_many(&tail_refs)
        .map_err(|error| format!("Could not link export tail elements: {error}"))?;

    // Encoded audio before the tag/container muxer, or input to a direct
    // remux (including wavenc, which writes its own RIFF header).
    let samples = MediaSamples::default();
    let direct =
        request.mode == TrimMode::FastCut || stages.first().is_some_and(|s| s.contains(&"wavenc"));
    if !direct {
        let pad = tail_elements[first_stage]
            .static_pad("src")
            .ok_or("Missing audio encoder output")?;
        samples.watch(&pad)?;
    }
    let tail_entry = tail_elements
        .first()
        .cloned()
        .ok_or_else(|| "Export pipeline has no output elements.".to_string())?;

    // Block the first discovered audio pad before linking to `tail_entry` so
    // the worker thread can seek `[start_ns, end_ns]` without ever pushing
    // pre-trim buffers or FLUSH events into encoders/muxers/filesink.
    let pending_pad: Arc<Mutex<Option<PendingStreamPad>>> = Arc::new(Mutex::new(None));
    let audio_seen = Arc::new(AtomicBool::new(false));
    let pad_blocked = Arc::new(AtomicBool::new(false));
    let no_audio_stream = Arc::new(AtomicBool::new(false));
    let probe_progress = Arc::new(AtomicU64::new(0.0_f64.to_bits()));

    let pending_for_cb = Arc::clone(&pending_pad);
    let audio_seen_for_cb = Arc::clone(&audio_seen);
    let pad_blocked_for_cb = Arc::clone(&pad_blocked);
    dynamic_source.connect_pad_added(move |_src, src_pad| {
        let is_audio = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with("audio/")))
            .unwrap_or(false);
        if !is_audio || audio_seen_for_cb.swap(true, Ordering::AcqRel) {
            return;
        }

        let blocked_flag = Arc::clone(&pad_blocked_for_cb);
        let probe_id = src_pad.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, move |_pad, info| {
            // Wait for a data buffer, not stream-start. Sticky caps and
            // the initial segment must be available before we seek.
            if info
                .event()
                .is_some_and(|event| event.type_() != gst::EventType::Eos)
            {
                return gst::PadProbeReturn::Pass;
            }
            blocked_flag.store(true, Ordering::Release);
            gst::PadProbeReturn::Ok
        });

        if let (Some(probe_id), Ok(mut slot)) = (probe_id, pending_for_cb.lock()) {
            *slot = Some(PendingStreamPad {
                pad: src_pad.clone(),
                probe_id,
            });
        } else if let Some(parent) = src_pad.parent_element() {
            gst::element_error!(
                parent,
                gst::StreamError::Failed,
                ("Could not prepare the audio track for export.")
            );
        }
    });

    let audio_seen_for_nmp = Arc::clone(&audio_seen);
    let no_audio_for_nmp = Arc::clone(&no_audio_stream);
    dynamic_source.connect_no_more_pads(move |_src| {
        if !audio_seen_for_nmp.load(Ordering::Acquire) {
            no_audio_for_nmp.store(true, Ordering::Release);
        }
    });

    let guard = PipelineGuard(pipeline);
    let bus = guard
        .0
        .bus()
        .ok_or_else(|| "Export pipeline did not provide a message bus.".to_string())?;

    guard
        .0
        .set_state(gst::State::Playing)
        .map_err(|error| format!("Could not start export pipeline: {error:?}"))?;

    let mut collected_tags = gst::TagList::new();
    let mut linked = false;

    loop {
        if cancel.cancelled() {
            debug!(source = %request.source.display(), "Audio trim export cancelled");
            return Err("Export cancelled.".to_string());
        }

        if pipeline::reached_eos(&bus, &mut collected_tags, gst::ClockTime::from_mseconds(25))? {
            break;
        }

        if !linked {
            if no_audio_stream.load(Ordering::Acquire) {
                return Err("No supported audio stream was found in this file.".to_string());
            }

            if pad_blocked.load(Ordering::Acquire) {
                let pending = pending_pad.lock().ok().and_then(|mut slot| slot.take());

                if let Some(PendingStreamPad { pad, probe_id }) = pending {
                    // Drain any tags posted during header parsing before linking.
                    if pipeline::reached_eos(&bus, &mut collected_tags, gst::ClockTime::ZERO)? {
                        break;
                    }
                    // ID3 muxers accept arbitrary data. Require parsed Layer III frames.
                    if request.mode == TrimMode::FastCut
                        && request
                            .source
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
                        && !pad
                            .current_caps()
                            .is_some_and(|caps| caps.structure(0).is_some_and(is_mp3))
                    {
                        return Err("Fast Cut requires MP3 frames.".into());
                    }
                    let sink_pad = tail_entry
                        .static_pad("sink")
                        .or_else(|| tail_entry.compatible_pad(&pad, None))
                        .ok_or_else(|| {
                            "Export pipeline element has no compatible sink pad.".to_string()
                        })?;

                    if request.mode == TrimMode::FastCut && !request.range.is_full_duration() {
                        prepare_vorbis_cut(&pad, request.range)?;
                    }
                    // Drop preroll upstream, before the muxer can receive data without a segment.
                    install_trim_range_probe(
                        &pad,
                        request.range,
                        !request.range.is_full_duration(),
                        !ranges.is_empty(),
                        Arc::clone(&probe_progress),
                    );

                    if direct {
                        samples.watch(&sink_pad)?;
                    }

                    pad.link(&sink_pad).map_err(|error| {
                        format!("Could not link audio stream to export pipeline: {error}")
                    })?;

                    if collected_tags.n_tags() > 0 {
                        apply_tags_to_tail(&tail_elements, &collected_tags);
                    }

                    pad.remove_probe(probe_id);

                    if !request.range.is_full_duration() {
                        pipeline::seek_range(&pad, request.range)?;
                    }
                    linked = true;
                }
            }
        } else {
            pipeline::update_progress(&guard.0, &probe_progress, request.range, progress_bits);
        }
    }

    samples.validate()
}

/// Guards `pad` against pre-seek data and out-of-range frames while
/// tracking export progress reliably even when downstream muxers reset output
/// timestamps to zero:
/// 1. When `filter_pre_seek` is true, drops all buffers, buffer lists, pre-seek
///    segments, premature EOS, and the `FlushStart`/`FlushStop` pair until
///    `FlushStop` arrives so encoders/muxers/filesink only see post-seek data.
/// 2. After `FlushStop` (or immediately for full-duration exports), waits for
///    the post-seek `Segment` event before letting buffers through, preserves
///    codec `HEADER` buffers, drops non-header frames outside `[start_ns, end_ns]`,
///    and updates `probe_progress` from accepted buffer PTS and duration.
pub(crate) fn install_trim_range_probe(
    pad: &gst::Pad,
    range: TrimRange,
    filter_pre_seek: bool,
    joining: bool,
    probe_progress: Arc<AtomicU64>,
) {
    // A decoded PTS can include a container offset (e.g. reordered H.264).
    // For joins, only gate preroll here. Join maps PTS through the segment
    // before checking the kept intervals on the source timeline.
    let filter_bounds = filter_pre_seek && !joining;
    let flush_completed = AtomicBool::new(!filter_pre_seek);
    let segment = Mutex::new((!filter_pre_seek).then(gst::FormattedSegment::<gst::ClockTime>::new));
    let accumulated_ns = AtomicU64::new(0);
    let start_ns = range.start_ns();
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

        let Ok(mut current) = segment.lock() else {
            return gst::PadProbeReturn::Drop;
        };
        if let Some(event) = info.event() {
            if let gst::EventView::Segment(s) = event.view() {
                *current = s.segment().downcast_ref::<gst::ClockTime>().cloned();
            }
            return gst::PadProbeReturn::Ok;
        }
        let Some(segment) = current.as_ref() else {
            return gst::PadProbeReturn::Drop;
        };
        let keep = |buffer: &gst::BufferRef| {
            if filter_bounds && is_buffer_out_of_range(buffer, segment, start_ns, end_ns) {
                return false;
            }
            record_buffer_progress(buffer, segment, range, &accumulated_ns, &probe_progress);
            true
        };
        if let Some(buffer) = info.buffer() {
            if !keep(buffer) {
                return gst::PadProbeReturn::Drop;
            }
        } else if let Some(list) = info.buffer_list_mut() {
            if !filter_list(list, keep) {
                return gst::PadProbeReturn::Drop;
            }
        }

        gst::PadProbeReturn::Ok
    });
}

fn filter_list(list: &mut gst::BufferList, keep: impl Fn(&gst::BufferRef) -> bool) -> bool {
    let mut filtered = gst::BufferList::new();
    for buffer in list.iter_owned().filter(|b| keep(b)) {
        filtered.make_mut().add(buffer);
    }
    *list = filtered;
    !list.is_empty()
}

fn is_buffer_out_of_range(
    buffer: &gst::BufferRef,
    segment: &gst::FormattedSegment<gst::ClockTime>,
    start_ns: u64,
    end_ns: u64,
) -> bool {
    if buffer.flags().contains(gst::BufferFlags::HEADER) {
        return false;
    }
    let Some(pts) = buffer.pts() else {
        return false;
    };
    // Include frames straddling either edge. Container PTS may be offset
    // and preroll may even precede stream time zero.
    let Some(time) = segment.to_stream_time_full(pts) else {
        return false;
    };
    let start = match time {
        gst::Signed::Positive(t) => i128::from(t.nseconds()),
        gst::Signed::Negative(t) => -i128::from(t.nseconds()),
    };
    start >= i128::from(end_ns)
        || buffer
            .duration()
            .is_some_and(|d| start + i128::from(d.nseconds()) <= i128::from(start_ns))
}

fn record_buffer_progress(
    buffer: &gst::BufferRef,
    segment: &gst::FormattedSegment<gst::ClockTime>,
    range: TrimRange,
    accumulated_ns: &AtomicU64,
    progress_bits: &AtomicU64,
) {
    if buffer.flags().contains(gst::BufferFlags::HEADER) {
        return;
    }
    let dur_ns = buffer.duration().map_or(0, gst::ClockTime::nseconds);
    let acc_ns = accumulated_ns
        .fetch_add(dur_ns, Ordering::Relaxed)
        .saturating_add(dur_ns);
    let pts_elapsed = buffer
        .pts()
        .and_then(|t| segment.to_stream_time(t))
        .map(|pts| {
            pts.nseconds()
                .saturating_add(dur_ns)
                .saturating_sub(range.start_ns())
        })
        .unwrap_or(0);
    let fraction = compute_export_progress_elapsed(pts_elapsed.max(acc_ns), range);
    progress_bits.store(fraction.to_bits(), Ordering::Relaxed);
}

pub(crate) fn apply_tags_to_tail(tail_elements: &[gst::Element], tags: &gst::TagList) {
    for element in tail_elements {
        if let Some(setter) = element.dynamic_cast_ref::<gst::TagSetter>() {
            setter.merge_tags(tags, gst::TagMergeMode::Keep);
        }
    }
}

fn compute_export_progress_elapsed(elapsed_ns: u64, range: TrimRange) -> f64 {
    let selected = range.selected_duration_ns();
    if selected == 0 {
        return 1.0;
    }
    (elapsed_ns as f64 / selected as f64).clamp(0.0, 1.0)
}

pub(crate) fn compute_export_progress(position_ns: u64, range: TrimRange) -> f64 {
    compute_export_progress_elapsed(position_ns.saturating_sub(range.start_ns()), range)
}

#[cfg(test)]
mod tests {
    use super::{
        compute_export_progress, compute_export_progress_elapsed, export_audio_sync,
        is_buffer_out_of_range, lookup_entry, probe_audio_export_capabilities, ExportRequest,
        ModeSpec,
    };
    use crate::trim::{TrimMode, TrimRange};
    use gst::prelude::*;
    use gstreamer as gst;
    use gtk::gio::prelude::FileExt;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_EXPORT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_EXPORT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "minimal-media-export-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create export test dir");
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

    fn write_test_wav(path: &Path, sample_rate: u32, samples: &[i16]) {
        let data_bytes = (samples.len() * 2) as u32;
        let riff_size = 36 + data_bytes;
        let byte_rate = sample_rate * 2;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for &sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        fs::write(path, bytes).expect("write test wav");
    }

    fn inspect_audio_file_tags_and_duration(path: &Path) -> Option<(gst::TagList, Option<u64>)> {
        let uri = gtk::gio::File::for_path(path).uri();
        let pipeline = gst::Pipeline::with_name("mm-export-inspect");
        let decode = gst::ElementFactory::make("uridecodebin")
            .property("uri", uri.as_str())
            .build()
            .ok()?;
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .ok()?;
        pipeline.add_many([&decode, &sink]).ok()?;
        let sink_weak = sink.downgrade();
        decode.connect_pad_added(move |_src, pad| {
            let Some(sink) = sink_weak.upgrade() else {
                return;
            };
            if let Some(sink_pad) = sink.static_pad("sink").filter(|p| !p.is_linked()) {
                let _ = pad.link(&sink_pad);
            }
        });

        let bus = pipeline.bus()?;
        pipeline.set_state(gst::State::Playing).ok()?;
        let mut tags = gst::TagList::new();
        let mut duration = None;
        while let Some(msg) = bus.timed_pop_filtered(
            Some(gst::ClockTime::from_seconds(5)),
            &[
                gst::MessageType::Tag,
                gst::MessageType::Eos,
                gst::MessageType::Error,
            ],
        ) {
            match msg.view() {
                gst::MessageView::Tag(t) => {
                    tags = tags.merge(&t.tags(), gst::TagMergeMode::Keep);
                    if duration.is_none() {
                        duration = pipeline
                            .query_duration::<gst::ClockTime>()
                            .map(gst::ClockTime::nseconds);
                    }
                }
                gst::MessageView::Eos(..) => {
                    if duration.is_none() {
                        duration = pipeline
                            .query_duration::<gst::ClockTime>()
                            .map(gst::ClockTime::nseconds);
                    }
                    break;
                }
                gst::MessageView::Error(..) => break,
                _ => {}
            }
        }
        let _ = pipeline.set_state(gst::State::Null);
        Some((tags, duration))
    }

    #[test]
    fn cancellation_and_publication_are_mutually_exclusive() {
        use super::{ExportControl, JobState};
        let cancelled = JobState::default();
        assert!(cancelled.cancel());
        assert!(cancelled.cancel());
        assert!(cancelled.cancelled());
        assert!(!cancelled.begin_publish());
        let committed = JobState::default();
        assert!(committed.begin_publish());
        assert!(!committed.cancel());
        assert!(!committed.cancelled());
    }

    #[test]
    fn reject_header_only_streams_and_accept_short_samples() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        let pad = gst::Pad::builder(gst::PadDirection::Src).build();
        pad.set_active(true).unwrap();
        let samples = super::MediaSamples::default();
        samples.watch(&pad).unwrap();
        pad.push_event(gst::event::StreamStart::new("test"));
        let segment = gst::FormattedSegment::<gst::ClockTime>::new();
        pad.push_event(gst::event::Segment::new(&segment));
        let mut header = gst::Buffer::with_size(256).unwrap();
        header.make_mut().set_flags(gst::BufferFlags::HEADER);
        let _ = pad.push(header);
        assert!(samples.validate().is_err());
        let _ = pad.push(gst::Buffer::with_size(1).unwrap());
        assert!(samples.validate().is_ok());
        pad.set_active(false).unwrap();
    }

    #[test]
    fn export_table_covers_all_supported_audio_extensions() {
        for ext in ["mp3", "MP3", "flac", "wav", "ogg", "aac"] {
            assert!(
                lookup_entry(Path::new(&format!("sample.{ext}"))).is_some(),
                "expected table entry for .{ext}"
            );
        }
        assert!(lookup_entry(Path::new("video.mkv")).is_none());
        assert!(lookup_entry(Path::new("notes.txt")).is_none());

        let flac = lookup_entry(Path::new("song.flac")).expect("flac entry");
        assert!(matches!(flac.fast_cut, ModeSpec::Unsupported(_)));

        let unsupported = probe_audio_export_capabilities(Path::new("notes.txt"));
        assert!(!unsupported.any_supported());
        assert!(!unsupported.fast_cut.reason.is_empty());
        assert!(!unsupported.accurate_cut.reason.is_empty());
    }

    #[test]
    fn computes_export_progress_fraction_safely() {
        let mut range = TrimRange::new(20_000_000_000).expect("valid range");
        range.set_start_ns(5_000_000_000);
        range.set_end_ns(15_000_000_000);

        assert_eq!(compute_export_progress(2_000_000_000, range), 0.0);
        assert!((compute_export_progress(10_000_000_000, range) - 0.5).abs() < 1e-6);
        assert_eq!(compute_export_progress(18_000_000_000, range), 1.0);
        assert!((compute_export_progress_elapsed(5_000_000_000, range) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn range_filter_preserves_header_buffers_and_drops_out_of_bounds_frames() {
        if gst::init().is_err() {
            return;
        }
        let start = 5_000_000_000;
        let end = 10_000_000_000;

        let segment = gst::FormattedSegment::new();
        let is_buffer_out_of_range =
            |buf: &gst::Buffer, a, b| super::is_buffer_out_of_range(buf, &segment, a, b);
        let mut header_buf = gst::Buffer::new();
        {
            let buf_mut = header_buf.get_mut().expect("mutable header buffer");
            buf_mut.set_flags(gst::BufferFlags::HEADER);
            buf_mut.set_pts(gst::ClockTime::ZERO);
            buf_mut.set_duration(gst::ClockTime::from_mseconds(20));
        }
        assert!(!is_buffer_out_of_range(&header_buf, start, end));

        let mut before_buf = gst::Buffer::new();
        {
            let buf_mut = before_buf.get_mut().expect("mutable before buffer");
            buf_mut.set_pts(gst::ClockTime::from_seconds(1));
            buf_mut.set_duration(gst::ClockTime::from_mseconds(20));
        }
        assert!(is_buffer_out_of_range(&before_buf, start, end));

        let mut inside_buf = gst::Buffer::new();
        {
            let buf_mut = inside_buf.get_mut().expect("mutable inside buffer");
            buf_mut.set_pts(gst::ClockTime::from_seconds(6));
            buf_mut.set_duration(gst::ClockTime::from_mseconds(20));
        }
        assert!(!is_buffer_out_of_range(&inside_buf, start, end));

        let mut after_buf = gst::Buffer::new();
        {
            let buf_mut = after_buf.get_mut().expect("mutable after buffer");
            buf_mut.set_pts(gst::ClockTime::from_seconds(10));
            buf_mut.set_duration(gst::ClockTime::from_mseconds(20));
        }
        assert!(is_buffer_out_of_range(&after_buf, start, end));
    }

    #[test]
    fn filters_mixed_lists_on_the_stream_timeline() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        let mut segment = gst::FormattedSegment::new();
        segment.set_start(gst::ClockTime::from_seconds(105));
        segment.set_time(gst::ClockTime::from_seconds(5));
        let mut list = gst::BufferList::new();
        for ms in [104_000, 104_990, 105_500, 106_000] {
            let mut b = gst::Buffer::new();
            b.make_mut().set_pts(gst::ClockTime::from_mseconds(ms));
            b.make_mut().set_duration(gst::ClockTime::from_mseconds(20));
            list.make_mut().add(b);
        }
        assert!(super::filter_list(&mut list, |b| !is_buffer_out_of_range(
            b,
            &segment,
            5_000_000_000,
            6_000_000_000
        )));
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.get(0).unwrap().pts(),
            Some(gst::ClockTime::from_mseconds(104_990))
        );
    }

    #[test]
    fn joins_only_kept_wav_samples_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        let dir = TestDir::new();
        let source = dir.path().join("ramp.wav");
        if !probe_audio_export_capabilities(&source)
            .accurate_cut
            .supported
        {
            return;
        }
        let samples: Vec<i16> = (0..16000).collect();
        write_test_wav(&source, 8000, &samples);
        let mut selection = crate::trim::model::Selection::default();
        selection.reset(Some(2_000_000_000));
        selection.set_boundary(true, 125_000_000);
        selection.set_boundary(false, 625_000_000);
        selection.add();
        selection.set_boundary(true, 1_375_000_000);
        selection.set_boundary(false, 1_875_000_000);
        let destination = dir.path().join("joined.wav");
        let request = ExportRequest {
            source,
            destination: destination.clone(),
            range: selection.bounds().unwrap(),
            mode: TrimMode::AccurateCut,
            allow_overwrite: false,
        };
        super::export_audio_ranges(
            &request,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
            &selection.ranges,
            crate::trim::pipeline::ExportFiles::capture(&request).unwrap(),
        )
        .unwrap();
        let bytes = fs::read(destination).unwrap();
        let idx = bytes.windows(4).position(|w| w == b"data").unwrap() + 4;
        let len = u32::from_le_bytes(bytes[idx..idx + 4].try_into().unwrap()) as usize;
        assert_eq!(len, 16000);
        let (samples, remainder) = bytes[idx + 4..idx + 4 + len].as_chunks::<2>();
        assert!(remainder.is_empty());
        let pcm = samples.iter().copied().map(i16::from_le_bytes);
        assert!(pcm.eq((1000..5000).chain(11000..15000)));
    }

    #[test]
    fn empty_selection_beyond_real_eof_never_replaces_source() {
        let dir = TestDir::new();
        let source = dir.path().join("short.wav");
        if crate::playback::initialize_gstreamer().is_err()
            || !probe_audio_export_capabilities(&source)
                .accurate_cut
                .supported
            || gst::ElementFactory::find("wavparse").is_none()
        {
            return;
        }
        write_test_wav(&source, 8000, &[123i16; 8000]);
        let original = fs::read(&source).unwrap();
        let mut range = TrimRange::new(6_000_000_000).unwrap();
        range.set_start_ns(5_000_000_000);
        let job = super::ExportJob::start(ExportRequest {
            source: source.clone(),
            destination: source.clone(),
            range,
            mode: TrimMode::AccurateCut,
            allow_overwrite: true,
        })
        .unwrap();
        let result = job
            .result_rx
            .recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn exports_trimmed_wav_in_accurate_and_fast_modes_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        let dir = TestDir::new();
        let source = dir.path().join("tone.wav");
        let caps = probe_audio_export_capabilities(&source);
        if !caps.accurate_cut.supported || !caps.fast_cut.supported {
            return;
        }

        // 1.0 second of 8 kHz mono PCM (16,000 bytes of audio + 44-byte header).
        let samples: Vec<i16> = (0..8_000)
            .map(|i| if (i / 10) % 2 == 0 { 12_000 } else { -12_000 })
            .collect();
        write_test_wav(&source, 8_000, &samples);

        let mut range = TrimRange::new(1_000_000_000).expect("1s range");
        range.set_start_ns(250_000_000);
        range.set_end_ns(750_000_000);

        for (mode, name) in [
            (TrimMode::AccurateCut, "tone_accurate.wav"),
            (TrimMode::FastCut, "tone_fast.wav"),
            // Last, replace the input. The pipeline must have released the file.
            (TrimMode::AccurateCut, "tone.wav"),
        ] {
            let destination = dir.path().join(name);
            let cancel = AtomicBool::new(false);
            let progress = AtomicU64::new(0);
            let request = ExportRequest {
                source: source.clone(),
                destination: destination.clone(),
                range,
                mode,
                allow_overwrite: destination == source,
            };

            export_audio_sync(&request, &cancel, &progress).expect("wav export succeeds");
            assert!(destination.is_file());
            let size = fs::metadata(&destination).expect("output metadata").len();
            // 0.5 s at 8 kHz * 2 bytes = ~8044 bytes; allow small framing variance.
            assert!(
                (7_000..=9_500).contains(&size),
                "unexpected {mode:?} wav output size: {size}"
            );
            assert_eq!(f64::from_bits(progress.load(Ordering::Relaxed)), 1.0);
        }
    }

    #[test]
    fn flac_export_preserves_tags_and_cover_art_when_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        for factory in [
            "audiotestsrc",
            "capsfilter",
            "flacenc",
            "filesink",
            "uridecodebin",
            "audioconvert",
            "audioresample",
            "fakesink",
        ] {
            if gst::ElementFactory::find(factory).is_none() {
                return;
            }
        }

        let dir = TestDir::new();
        let source = dir.path().join("tagged.flac");

        // Build a valid 1x1 PNG in memory via GdkPixbuf (works headless).
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 1, 1)
            .expect("create 1x1 pixbuf");
        let cover_png = pixbuf
            .save_to_bufferv("png", &[])
            .expect("encode 1x1 cover png");

        // Generate a ~1.0 s FLAC file containing Title, Artist, and PNG cover art.
        let gen_pipeline = gst::Pipeline::with_name("mm-gen-flac");
        let src = gst::ElementFactory::make("audiotestsrc")
            .property("num-buffers", 44i32)
            .build()
            .expect("audiotestsrc");
        let caps = gst::Caps::builder("audio/x-raw")
            .field("rate", 44_100i32)
            .field("channels", 1i32)
            .build();
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .expect("capsfilter");
        let flacenc = gst::ElementFactory::make("flacenc")
            .build()
            .expect("flacenc");
        let sink = gst::ElementFactory::make("filesink")
            .property("location", &source)
            .property("sync", false)
            .build()
            .expect("filesink");

        gen_pipeline
            .add_many([&src, &filter, &flacenc, &sink])
            .expect("add gen elements");
        gst::Element::link_many([&src, &filter, &flacenc, &sink]).expect("link gen elements");

        let mut cover_buf = gst::Buffer::with_size(cover_png.len()).expect("alloc cover buffer");
        cover_buf
            .get_mut()
            .expect("mutable cover buffer")
            .copy_from_slice(0, &cover_png)
            .expect("copy cover png");
        let cover_caps = gst::Caps::builder("image/png").build();
        let cover_sample = gst::Sample::builder()
            .buffer(&cover_buf)
            .caps(&cover_caps)
            .build();

        let mut tags = gst::TagList::new();
        tags.make_mut()
            .add::<gst::tags::Title>(&"Minimal Media Test", gst::TagMergeMode::Replace);
        tags.make_mut()
            .add::<gst::tags::Artist>(&"Tester", gst::TagMergeMode::Replace);
        tags.make_mut()
            .add::<gst::tags::Image>(&cover_sample, gst::TagMergeMode::Replace);
        flacenc
            .dynamic_cast_ref::<gst::TagSetter>()
            .expect("flacenc implements TagSetter")
            .merge_tags(&tags, gst::TagMergeMode::Replace);

        let bus = gen_pipeline.bus().expect("gen bus");
        gen_pipeline
            .set_state(gst::State::Playing)
            .expect("start gen flac");
        while let Some(msg) = bus.timed_pop_filtered(
            Some(gst::ClockTime::from_seconds(5)),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            if matches!(
                msg.view(),
                gst::MessageView::Eos(..) | gst::MessageView::Error(..)
            ) {
                break;
            }
        }
        let _ = gen_pipeline.set_state(gst::State::Null);

        let destination = dir.path().join("tagged_trimmed.flac");
        let mut range = TrimRange::new(1_000_000_000).expect("1s range");
        range.set_start_ns(200_000_000);
        range.set_end_ns(700_000_000);

        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        export_audio_sync(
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
        .expect("flac trim export succeeds");

        let (out_tags, out_duration) =
            inspect_audio_file_tags_and_duration(&destination).expect("inspect exported flac");
        assert_eq!(
            out_tags
                .get::<gst::tags::Title>()
                .map(|v| v.get().to_string()),
            Some("Minimal Media Test".to_string())
        );
        assert_eq!(
            out_tags
                .get::<gst::tags::Artist>()
                .map(|v| v.get().to_string()),
            Some("Tester".to_string())
        );
        let out_cover = out_tags
            .get::<gst::tags::Image>()
            .expect("cover art image tag survived");
        let out_cover_sample = out_cover.get();
        let out_cover_map = out_cover_sample
            .buffer()
            .expect("cover buffer")
            .map_readable()
            .expect("map cover buffer");
        assert_eq!(out_cover_map.as_slice(), cover_png.as_slice());

        if let Some(dur_ns) = out_duration {
            assert!(
                (350_000_000..=650_000_000).contains(&dur_ns),
                "expected ~500ms trimmed FLAC duration, got {dur_ns} ns"
            );
        }
    }
}

#[cfg(test)]
mod ogg_tests {
    use super::*;
    #[test]
    fn reject_extra_or_chained_streams_before_join() {
        let path = crate::atomic_output::temporary_path(&std::env::temp_dir().join("ogg"))
            .unwrap()
            .with_extension("ogg");
        let _guard = crate::atomic_output::TempFileGuard::reserve(&path).unwrap();
        let mut page = [0u8; 27];
        page[..4].copy_from_slice(b"OggS");
        page[5] = 6;
        std::fs::write(&path, page).unwrap();
        let cancel = AtomicBool::new(false);
        check_ogg_streams(&path, &cancel).unwrap();
        std::fs::write(&path, [page, page].concat()).unwrap();
        assert!(check_ogg_streams(&path, &cancel).is_err());
        std::fs::write(&path, &page[..23]).unwrap();
        assert!(check_ogg_streams(&path, &cancel).is_err());
    }
}
