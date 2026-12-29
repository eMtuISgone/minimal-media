//! GStreamer playback engine for audio and video.
//!
//! GStreamer is initialized only when an audio/video item is opened. The
//! player uses playbin (or playbin3 for an explicit spike comparison), the
//! default audio sink, and gtk4paintablesink for video output.

use std::cell::Cell;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use gst::prelude::*;
use gstreamer as gst;
use gtk::gio::prelude::*;
use tracing::{info, warn};

use crate::library::MediaKind;

static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "smi"];

/// Reason a playback session stopped automatically from the GStreamer bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStopReason {
    Eos,
    SegmentDone,
    Error,
}

/// Metadata describing an audio or subtitle track exposed by `playbin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTrack {
    pub index: i32,
    pub label: String,
    pub active: bool,
}

pub(super) struct PlaybackStart {
    pub volume: f64,
    pub muted: bool,
    pub playing: bool,
    pub position_ns: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct PendingSubtitleRestore {
    select_track: bool,
    position: Option<gst::ClockTime>,
}

#[derive(Debug, Clone, Copy)]
struct PendingSegmentSeek {
    start: gst::ClockTime,
    end: gst::ClockTime,
}

/// An active playback pipeline and its GLib-main-context bus watch.
pub struct PlaybackSession {
    pipeline: gst::Element,
    _bus_watch: gst::bus::BusWatchGuard,
    /// Set by the bus watch when the stream reached EOS. The next
    /// play request then seeks back to the start instead of resuming.
    finished: Rc<Cell<bool>>,
    /// True while the pipeline has an active segment-preview stop boundary.
    segment_active: Rc<Cell<bool>>,
    /// Deferred restore applied on `AsyncDone` after loading an external subtitle.
    pending_subtitle_restore: Rc<Cell<Option<PendingSubtitleRestore>>>,
    /// Deferred segment seek applied on `AsyncDone` when prerolling from `Null`/`Ready`.
    pending_segment_seek: Rc<Cell<Option<PendingSegmentSeek>>>,
    external_subtitle: Option<PathBuf>,
}

impl PlaybackSession {
    /// Creates and starts a playback pipeline for a local audio or video file.
    ///
    /// This is the only entry point that initializes GStreamer. Image-only
    /// sessions never call this function and therefore never call `gst::init`.
    ///
    /// `on_stopped` runs on the GTK main thread when the stream ends (EOS),
    /// reaches a segment preview boundary, or fails, so the caller can bring
    /// its controls back to a coherent state.
    pub fn open(
        item: &crate::library::MediaItem,
        sidecar_subtitle: Option<PathBuf>,
        picture: &gtk::Picture,
        status: &gtk::Label,
        start: PlaybackStart,
        on_timing_changed: impl Fn() + 'static,
        on_stopped: impl Fn(PlaybackStopReason) + 'static,
    ) -> Result<Self, String> {
        let path = &item.path;
        let kind = item.kind;
        initialize_gstreamer()?;
        if kind == MediaKind::Video {
            static LOG_DECODERS: std::sync::Once = std::sync::Once::new();
            LOG_DECODERS.call_once(log_available_va_decoders);
        }

        let playbin_name = selected_playbin_name()?;
        let force_software = force_software_decoders_requested();
        if playbin_name == "playbin3" && force_software {
            warn!(
                "playbin3 ignores the playbin force-sw-decoders flag; software-only comparison is unavailable in this mode"
            );
        }

        let sidecar_uri = sidecar_subtitle.as_deref().map(|sub_path| {
            info!(subtitle = %sub_path.display(), "Auto-loading sidecar subtitle");
            gtk::gio::File::for_path(sub_path).uri()
        });

        let uri = gtk::gio::File::for_path(path).uri();
        let mut builder = gst::ElementFactory::make(playbin_name.as_str())
            .property("uri", uri.as_str())
            .property("volume", start.volume.clamp(0.0, 1.0))
            .property("mute", start.muted);

        if let Some(sub_uri) = sidecar_uri.as_deref() {
            builder = builder.property("suburi", sub_uri);
        }

        let pipeline = builder.build().map_err(|error| {
            format!(
                "Could not create {playbin_name}. Check that the GStreamer playback plugin is installed: {error}"
            )
        })?;

        configure_stream_flags(
            &pipeline,
            kind,
            force_software && playbin_name == "playbin",
            keep_default_flags_requested(),
            sidecar_subtitle.is_some(),
        )?;

        let trace_caps = kind == MediaKind::Video
            && std::env::var("MINIMAL_MEDIA_VIDEO_CAPS").as_deref() == Ok("1");
        if kind == MediaKind::Video {
            // The GTK paintable owns the frame it displays. We never read
            // GstBaseSink's additional last-sample reference.
            let video_sink = gst::ElementFactory::make("gtk4paintablesink")
                .property("enable-last-sample", false)
                .build()
                .map_err(|error| {
                    format!(
                        "Could not create gtk4paintablesink. Install the gst-plugin-gtk4 package: {error}"
                    )
                })?;
            if trace_caps {
                log_video_caps(&video_sink, "sink");
            }
            let paintable = video_sink.property::<gtk::gdk::Paintable>("paintable");
            picture.set_paintable(Some(&paintable));
            pipeline.set_property("video-sink", &video_sink);
        } else {
            picture.set_paintable(None::<&gtk::gdk::Paintable>);
        }

        connect_decoder_logging(&pipeline, trace_caps);

        let bus = pipeline
            .bus()
            .ok_or_else(|| "The GStreamer playbin did not provide a message bus.".to_string())?;
        let status_for_bus = status.clone();
        let finished = Rc::new(Cell::new(false));
        let finished_for_bus = Rc::clone(&finished);
        let segment_active = Rc::new(Cell::new(false));
        let segment_active_for_bus = Rc::clone(&segment_active);
        // Reopening a file and loading subtitles both complete on AsyncDone.
        // Reuse the same cancellation rules for later seeks and track changes.
        let pending_subtitle_restore = Rc::new(Cell::new(start.position_ns.map(|ns| {
            PendingSubtitleRestore {
                select_track: false,
                position: Some(gst::ClockTime::from_nseconds(ns)),
            }
        })));
        let pending_subtitle_for_bus = Rc::clone(&pending_subtitle_restore);
        let pending_segment_seek = Rc::new(Cell::new(None::<PendingSegmentSeek>));
        let pending_segment_for_bus = Rc::clone(&pending_segment_seek);
        // A weak reference avoids a pipeline -> bus -> watch -> pipeline cycle.
        let weak_pipeline = pipeline.downgrade();
        let bus_watch = bus
            .add_watch_local(move |_bus, message| {
                use gst::MessageView;

                match message.view() {
                    MessageView::Error(error) => {
                        let message = format!("Playback error: {}", error.error());
                        warn!(message = %message, debug = ?error.debug(), "GStreamer playback error");
                        pending_subtitle_for_bus.set(None);
                        pending_segment_for_bus.set(None);
                        segment_active_for_bus.set(false);
                        // Release decoders and sinks right away; a later Play
                        // request starts the pipeline again from NULL.
                        if let Some(pipeline) = weak_pipeline.upgrade() {
                            if let Err(state_error) = pipeline.set_state(gst::State::Null) {
                                warn!(error = ?state_error, "Could not set the failed pipeline to NULL");
                            }
                        }
                        status_for_bus.set_text(&message);
                        on_stopped(PlaybackStopReason::Error);
                    }
                    MessageView::Eos(..) => {
                        if let Some(pipeline) = weak_pipeline.upgrade() {
                            if let Err(state_error) = pipeline.set_state(gst::State::Paused) {
                                warn!(error = ?state_error, "Could not pause the pipeline after EOS");
                            }
                        }
                        if segment_active_for_bus.get() {
                            // Non-SEGMENT stop-bounded seeks emit EOS only after
                            // audio and video sinks finish rendering the exact
                            // end boundary (avoiding ~1 s early cutoffs from
                            // buffered queues).
                            info!("GStreamer playback reached end of preview segment");
                            status_for_bus.set_text("Preview finished");
                            on_stopped(PlaybackStopReason::SegmentDone);
                        } else {
                            info!("GStreamer playback reached end of stream");
                            finished_for_bus.set(true);
                            status_for_bus.set_text("Playback finished");
                            on_stopped(PlaybackStopReason::Eos);
                        }
                    }
                    MessageView::DurationChanged(..) => on_timing_changed(),
                    MessageView::AsyncDone(..) => {
                        // Preroll can finish after the user has already paused.
                        on_timing_changed();
                        if let Some(restore) = pending_subtitle_for_bus.take() {
                            if let Some(pipeline) = weak_pipeline.upgrade() {
                                if restore.select_track {
                                    set_text_flag(&pipeline, true);
                                    let count = pipeline.property::<i32>("n-text");
                                    if count > 0 {
                                        pipeline.set_property("current-text", count - 1);
                                    }
                                }
                                if let Some(position) = restore.position {
                                    if let Err(error) = pipeline.seek_simple(
                                        gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                                        position,
                                    ) {
                                        warn!(
                                            %error,
                                            "Could not restore playback position"
                                        );
                                    }
                                }
                            }
                        }
                        if let Some(segment) = pending_segment_for_bus.take() {
                            if let Some(pipeline) = weak_pipeline.upgrade() {
                                if let Err(error) = pipeline.seek(
                                    1.0,
                                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                                    gst::SeekType::Set,
                                    Some(segment.start),
                                    gst::SeekType::Set,
                                    Some(segment.end),
                                ) {
                                    warn!(%error, "Could not apply deferred segment seek");
                                    status_for_bus
                                        .set_text(&format!("Could not seek preview segment: {error}"));
                                    on_stopped(PlaybackStopReason::Error);
                                } else {
                                    segment_active_for_bus.set(true);
                                    if let Err(state_error) =
                                        pipeline.set_state(gst::State::Playing)
                                    {
                                        warn!(
                                            error = ?state_error,
                                            "Could not start deferred segment preview"
                                        );
                                        status_for_bus.set_text(&format!(
                                            "Could not start segment preview: {state_error:?}"
                                        ));
                                        on_stopped(PlaybackStopReason::Error);
                                    }
                                }
                            }
                        }
                    }
                    MessageView::Warning(warning) => {
                        warn!(
                            error = %warning.error(),
                            debug = ?warning.debug(),
                            "GStreamer playback warning"
                        );
                    }
                    _ => {}
                }

                gtk::glib::ControlFlow::Continue
            })
            .map_err(|error| format!("Could not attach the GStreamer bus watch: {error}"))?;

        info!(
            playbin = %playbin_name,
            software_decoders = force_software && playbin_name == "playbin",
            path = %path.display(),
            "Starting GStreamer playback"
        );

        let state = if start.playing {
            gst::State::Playing
        } else {
            gst::State::Paused
        };
        if let Err(error) = pipeline.set_state(state) {
            // Never drop a pipeline that may be PAUSED/PLAYING: tear it down
            // explicitly so decoders and sinks are released.
            if let Err(state_error) = pipeline.set_state(gst::State::Null) {
                warn!(error = ?state_error, "Could not set the pipeline to NULL after a failed start");
            }
            return Err(format!("Could not start playback: {error:?}"));
        }

        status.set_text(match kind {
            MediaKind::Audio => "Audio playback started",
            MediaKind::Video => "Video playback started",
            MediaKind::Image => "",
        });

        Ok(Self {
            pipeline,
            _bus_watch: bus_watch,
            finished,
            segment_active,
            pending_subtitle_restore,
            pending_segment_seek,
            external_subtitle: sidecar_subtitle,
        })
    }

    /// Returns whether the pipeline is playing or about to be, using the
    /// pending target state while an asynchronous state change is running.
    pub fn is_playing(&self) -> bool {
        let (_, current, pending) = self.pipeline.state(gst::ClockTime::ZERO);
        let effective = if pending == gst::State::VoidPending {
            current
        } else {
            pending
        };
        effective == gst::State::Playing
    }

    /// Pauses the pipeline without tearing down decoders or sinks.
    pub fn pause(&self) -> Result<(), String> {
        self.pipeline
            .set_state(gst::State::Paused)
            .map(|_| ())
            .map_err(|error| format!("Could not pause playback: {error:?}"))
    }

    /// Resumes the pipeline into `PLAYING` state.
    pub fn resume(&self) -> Result<(), String> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map(|_| ())
            .map_err(|error| format!("Could not resume playback: {error:?}"))
    }

    /// Queries the current stream position, if available.
    pub fn position(&self) -> Option<gst::ClockTime> {
        self.pipeline.query_position::<gst::ClockTime>()
    }

    /// Queries the total stream duration, if known.
    pub fn duration(&self) -> Option<gst::ClockTime> {
        self.pipeline.query_duration::<gst::ClockTime>()
    }

    fn cancel_position_restore(&self) {
        if let Some(mut restore) = self.pending_subtitle_restore.get() {
            restore.position = None;
            self.pending_subtitle_restore.set(Some(restore));
        }
    }

    #[cfg(feature = "trim")]
    pub(super) fn finish_preview(&self, playing: bool) -> Result<(), String> {
        let pending = self.pending_segment_seek.take().is_some();
        if self.segment_active.get() {
            let pos = self
                .position()
                .ok_or("Cannot determine preview position.")?;
            self.seek(pos)?;
        }
        if pending && playing {
            self.resume()?;
        }
        Ok(())
    }

    /// Seeks to the exact `position` with a flushing accurate seek.
    ///
    /// If a segment preview was previously active, clears the stop boundary
    /// so playback continues through the rest of the stream.
    pub fn seek(&self, position: gst::ClockTime) -> Result<(), String> {
        self.pending_segment_seek.set(None);
        if self.segment_active.get() {
            self.pipeline
                .seek(
                    1.0,
                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                    gst::SeekType::Set,
                    Some(position),
                    gst::SeekType::Set,
                    Option::<gst::ClockTime>::None,
                )
                .map_err(|error| format!("Could not seek playback: {error}"))?;
        } else if let Err(error) = self
            .pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position)
        {
            // A subtitle reload can still be prerolling. Retry only the latest
            // user request (including a seek to zero) when the pipeline is ready.
            if let Some(mut restore) = self.pending_subtitle_restore.get() {
                restore.position = Some(position);
                self.pending_subtitle_restore.set(Some(restore));
                self.finished.set(false);
                return Ok(());
            }
            return Err(format!("Could not seek playback: {error}"));
        }
        self.segment_active.set(false);
        self.cancel_position_restore();
        self.finished.set(false);
        Ok(())
    }

    /// Plays only the `[start, end]` region using a flushing, accurate
    /// stop-bounded seek. Using EOS (rather than `SeekFlags::SEGMENT`) ensures
    /// the audio and video sinks finish rendering right up to `end` before
    /// pausing.
    pub fn play_segment(
        &mut self,
        start: gst::ClockTime,
        end: gst::ClockTime,
    ) -> Result<(), String> {
        validate_segment_bounds(start, end)?;
        self.cancel_position_restore();

        let (_, current, _) = self.pipeline.state(gst::ClockTime::ZERO);
        if matches!(current, gst::State::Null | gst::State::Ready) {
            // Preroll asynchronously and apply the bounded seek on `AsyncDone`
            // so the GTK main thread never blocks waiting for GStreamer.
            self.finished.set(false);
            self.pending_segment_seek
                .set(Some(PendingSegmentSeek { start, end }));
            self.pipeline
                .set_state(gst::State::Paused)
                .map_err(|error| format!("Could not prepare pipeline for preview: {error:?}"))?;
            return Ok(());
        }

        self.pending_segment_seek.set(None);
        self.pipeline
            .seek(
                1.0,
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                gst::SeekType::Set,
                Some(start),
                gst::SeekType::Set,
                Some(end),
            )
            .map_err(|error| format!("Could not seek preview segment: {error}"))?;

        self.finished.set(false);
        self.segment_active.set(true);
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| format!("Could not start segment preview: {error:?}"))?;
        Ok(())
    }

    /// Sets the output volume in the `0.0..=1.0` linear range.
    pub fn set_volume(&self, volume: f64) {
        self.pipeline.set_property("volume", volume.clamp(0.0, 1.0));
    }

    /// Sets whether audio output is muted.
    pub fn set_muted(&self, muted: bool) {
        self.pipeline.set_property("mute", muted);
    }

    /// Read only the selected tracks from the existing playbin. The optional
    /// playbin3 backend does not expose the legacy track actions.
    pub(super) fn append_stream_details(&self, rows: &mut Vec<(&'static str, String)>) {
        for kind in ["video", "audio"] {
            let count = format!("n-{kind}");
            if self.pipeline.find_property(&count).is_none()
                || self.pipeline.property::<i32>(&count) <= 0
            {
                continue;
            }
            let index = self
                .pipeline
                .property::<i32>(&format!("current-{kind}"))
                .max(0);
            let tags = self
                .pipeline
                .emit_by_name::<Option<gst::TagList>>(&format!("get-{kind}-tags"), &[&index]);
            if let Some(tags) = tags {
                if kind == "video" {
                    if let Some(codec) = tags.get::<gst::tags::VideoCodec>() {
                        rows.push(("Video codec", codec.get().to_owned()));
                    }
                } else if let Some(codec) = tags.get::<gst::tags::AudioCodec>() {
                    rows.push(("Audio codec", codec.get().to_owned()));
                }
                let rate = tags
                    .get::<gst::tags::Bitrate>()
                    .map(|t| t.get())
                    .or_else(|| tags.get::<gst::tags::NominalBitrate>().map(|t| t.get()));
                if let Some(rate) = rate.filter(|r| *r > 0) {
                    let label = if kind == "video" {
                        "Video bitrate"
                    } else {
                        "Audio bitrate"
                    };
                    rows.push((label, format!("{:.0} kb/s", rate as f64 / 1000.0)));
                }
            }

            let pad = self
                .pipeline
                .emit_by_name::<Option<gst::Pad>>(&format!("get-{kind}-pad"), &[&index]);
            let Some(caps) = pad.and_then(|p| p.current_caps()) else {
                continue;
            };
            let Some(s) = caps.structure(0) else { continue };
            if kind == "video" {
                if let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height")) {
                    rows.push(("Resolution", format!("{w} × {h}")));
                }
                if let Ok(fps) = s.get::<gst::Fraction>("framerate") {
                    if fps.numer() > 0 && fps.denom() > 0 {
                        rows.push((
                            "Frame rate",
                            format!("{:.2} fps", fps.numer() as f64 / fps.denom() as f64),
                        ));
                    }
                }
            } else {
                if let Ok(rate) = s.get::<i32>("rate") {
                    rows.push(("Sample rate", format!("{rate} Hz")));
                }
                if let Ok(channels) = s.get::<i32>("channels") {
                    rows.push(("Channels", channels.to_string()));
                }
            }
        }
    }

    // playbin3 uses stream collections instead of playbin's indexed tracks.
    pub(super) fn supports_track_controls(&self) -> bool {
        ["n-audio", "current-audio", "n-text", "current-text"]
            .iter()
            .all(|name| self.pipeline.find_property(name).is_some())
    }

    /// Lists available audio tracks in the current stream.
    pub fn audio_tracks(&self) -> Vec<MediaTrack> {
        if !self.supports_track_controls() {
            return Vec::new();
        }
        let count = self.pipeline.property::<i32>("n-audio").max(0);
        let current = self.pipeline.property::<i32>("current-audio");
        (0..count)
            .map(|index| {
                let tags = self
                    .pipeline
                    .emit_by_name::<Option<gst::TagList>>("get-audio-tags", &[&index]);
                MediaTrack {
                    index,
                    label: format_track_label(index, tags.as_ref(), None),
                    active: current == index || (current < 0 && index == 0),
                }
            })
            .collect()
    }

    /// Switches the active audio track by 0-based index.
    pub fn set_audio_track(&self, index: i32) {
        if self.supports_track_controls() {
            self.pipeline.set_property("current-audio", index);
        }
    }

    /// Lists available embedded or external subtitle tracks.
    pub fn subtitle_tracks(&self) -> Vec<MediaTrack> {
        if !self.supports_track_controls() {
            return Vec::new();
        }
        let count = self.pipeline.property::<i32>("n-text").max(0);
        let current = self.pipeline.property::<i32>("current-text");
        let text_enabled = is_text_flag_enabled(&self.pipeline);
        let external_name = self
            .external_subtitle
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());

        (0..count)
            .map(|index| {
                let tags = self
                    .pipeline
                    .emit_by_name::<Option<gst::TagList>>("get-text-tags", &[&index]);
                let fallback_name = if index == count - 1 {
                    external_name.as_deref()
                } else {
                    None
                };
                MediaTrack {
                    index,
                    label: format_track_label(index, tags.as_ref(), fallback_name),
                    active: text_enabled && (current == index || (current < 0 && index == 0)),
                }
            })
            .collect()
    }

    /// Selects a subtitle track (`Some(index)`), or disables subtitles (`None`)
    /// by unsetting playbin's `text` flag.
    pub fn set_subtitle_track(&self, index: Option<i32>) {
        if !self.supports_track_controls() {
            return;
        }
        if let Some(mut restore) = self.pending_subtitle_restore.get() {
            restore.select_track = false;
            self.pending_subtitle_restore.set(Some(restore));
        }
        match index {
            Some(track_index) => {
                set_text_flag(&self.pipeline, true);
                self.pipeline.set_property("current-text", track_index);
            }
            None => {
                set_text_flag(&self.pipeline, false);
            }
        }
    }

    /// Loads an external subtitle file (`suburi`) and restores the current
    /// playback position and play/pause state asynchronously on `AsyncDone`.
    pub fn set_external_subtitle(&mut self, subtitle_path: &Path) -> Result<(), String> {
        if !self.supports_track_controls() {
            return Err("Track selection requires playbin.".into());
        }
        let was_playing = self.is_playing();
        let saved_position = self
            .pending_subtitle_restore
            .get()
            .and_then(|restore| restore.position)
            .or_else(|| self.position().filter(|pos| *pos > gst::ClockTime::ZERO));
        let sub_uri = gtk::gio::File::for_path(subtitle_path).uri();

        self.pending_segment_seek.set(None);
        self.segment_active.set(false);
        self.pipeline
            .set_state(gst::State::Ready)
            .map_err(|error| format!("Could not reset pipeline for subtitle: {error:?}"))?;
        self.pipeline.set_property("suburi", sub_uri.as_str());
        set_text_flag(&self.pipeline, true);
        self.external_subtitle = Some(subtitle_path.to_path_buf());
        self.pending_subtitle_restore
            .set(Some(PendingSubtitleRestore {
                select_track: true,
                position: saved_position,
            }));

        let target_state = if was_playing {
            gst::State::Playing
        } else {
            gst::State::Paused
        };
        if let Err(error) = self.pipeline.set_state(target_state) {
            self.pending_subtitle_restore.set(None);
            return Err(format!(
                "Could not resume playback with subtitle: {error:?}"
            ));
        }

        Ok(())
    }

    /// Toggles between PLAYING and PAUSED. After EOS, or after a playback
    /// error, it starts again from the beginning. Returns the new playing state.
    pub fn toggle_play_pause(&mut self) -> Result<bool, String> {
        self.pending_segment_seek.set(None);
        if self.finished.get() {
            self.segment_active.set(false);
            self.pipeline
                .seek(
                    1.0,
                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                    gst::SeekType::Set,
                    Some(gst::ClockTime::ZERO),
                    gst::SeekType::Set,
                    Option::<gst::ClockTime>::None,
                )
                .map_err(|error| format!("Could not restart playback: {error}"))?;
            self.pipeline
                .set_state(gst::State::Playing)
                .map_err(|error| format!("Could not restart playback: {error:?}"))?;
            self.finished.set(false);
            return Ok(true);
        }

        let was_playing = self.is_playing();
        if !was_playing && self.segment_active.replace(false) {
            let mut resume_pos = self.position().unwrap_or(gst::ClockTime::ZERO);
            if let Some(duration) = self.duration() {
                if resume_pos.nseconds().saturating_add(50_000_000) >= duration.nseconds() {
                    resume_pos = gst::ClockTime::ZERO;
                }
            }
            self.pipeline
                .seek(
                    1.0,
                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                    gst::SeekType::Set,
                    Some(resume_pos),
                    gst::SeekType::Set,
                    Option::<gst::ClockTime>::None,
                )
                .map_err(|error| format!("Could not clear preview segment boundary: {error}"))?;
        }

        let next_state = if was_playing {
            gst::State::Paused
        } else {
            gst::State::Playing
        };

        self.pipeline
            .set_state(next_state)
            .map_err(|error| format!("Could not change playback state: {error:?}"))?;

        Ok(!was_playing)
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        // Tear down all decoders, sinks and streaming threads before dropping
        // the element. The bus watch is removed with `_bus_watch` afterwards.
        if let Err(error) = self.pipeline.set_state(gst::State::Null) {
            warn!(error = ?error, "Could not set GStreamer pipeline to NULL during teardown");
        }
    }
}

fn validate_segment_bounds(start: gst::ClockTime, end: gst::ClockTime) -> Result<(), String> {
    if end <= start {
        return Err("Preview end position must be after the start position.".to_string());
    }
    Ok(())
}

/// Checks whether `path` has a supported external subtitle extension.
pub fn is_subtitle_file(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        SUBTITLE_EXTENSIONS
            .iter()
            .any(|supported| ext.eq_ignore_ascii_case(supported))
    })
}

/// Looks for a sidecar subtitle in the same folder matching `media_path`'s
/// stem (for example `video.srt` or `video.tr.srt`).
#[cfg(test)]
fn find_sidecar_subtitle(media_path: &Path) -> Option<PathBuf> {
    scan_sidecar(media_path, &gtk::gio::Cancellable::new())
}

pub(super) fn scan_sidecar(media_path: &Path, cancel: &gtk::gio::Cancellable) -> Option<PathBuf> {
    let parent = media_path.parent()?;
    let stem = media_path.file_stem()?.to_str()?;

    for ext in SUBTITLE_EXTENSIONS {
        if cancel.is_cancelled() {
            return None;
        }
        let exact = parent.join(format!("{stem}.{ext}"));
        if exact.is_file() {
            return Some(exact);
        }
    }

    let prefix = format!("{stem}.");
    // Only stat plausible subtitles. Keep the first match in lexical
    // order without collecting or sorting the directory.
    std::fs::read_dir(parent)
        .ok()?
        .take_while(|_| !cancel.is_cancelled())
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            if !name.to_str()?.starts_with(&prefix) || !is_subtitle_file(Path::new(&name)) {
                return None;
            }
            let path = entry.path();
            path.is_file().then_some(path)
        })
        .min()
}

fn format_track_label(
    index: i32,
    tags: Option<&gst::TagList>,
    fallback_name: Option<&str>,
) -> String {
    let number = index + 1;
    let title = tags
        .and_then(|list| list.get::<gst::tags::Title>())
        .map(|value| value.get().trim().to_string())
        .filter(|text| !text.is_empty());
    let language = tags
        .and_then(|list| {
            list.get::<gst::tags::LanguageName>()
                .map(|value| value.get().trim().to_string())
                .or_else(|| {
                    list.get::<gst::tags::LanguageCode>()
                        .map(|value| value.get().trim().to_string())
                })
        })
        .filter(|text| !text.is_empty());

    match (language, title, fallback_name) {
        (Some(lang), Some(title), _) if !lang.eq_ignore_ascii_case(&title) => {
            format!("Track {number} — {lang} ({title})")
        }
        (Some(lang), _, _) => format!("Track {number} — {lang}"),
        (None, Some(title), _) => format!("Track {number} — {title}"),
        (None, None, Some(file_name)) => format!("Track {number} — {file_name}"),
        (None, None, None) => format!("Track {number}"),
    }
}

pub(crate) fn initialize_gstreamer() -> Result<(), String> {
    let result = GST_INIT.get_or_init(|| {
        info!("Initializing GStreamer lazily for the first audio/video item");
        gst::init().map_err(|error| error.to_string())
    });
    result.clone()
}

fn selected_playbin_name() -> Result<String, String> {
    let requested = std::env::var("MINIMAL_MEDIA_PLAYBIN").unwrap_or_else(|_| "playbin".into());
    match requested.as_str() {
        "playbin" | "playbin3" => Ok(requested),
        _ => Err(format!(
            "Invalid MINIMAL_MEDIA_PLAYBIN value '{requested}'. Use 'playbin' or 'playbin3'."
        )),
    }
}

fn force_software_decoders_requested() -> bool {
    matches!(
        std::env::var("MINIMAL_MEDIA_FORCE_SW_DECODERS").as_deref(),
        Ok("1" | "true" | "yes")
    )
}

/// `MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1` keeps playbin's inherited default video
/// flags (including `deinterlace` and `soft-colorbalance`) for A/B comparison.
fn keep_default_flags_requested() -> bool {
    matches!(
        std::env::var("MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS").as_deref(),
        Ok("1" | "true" | "yes")
    )
}

fn describe_flags(value: &gst::glib::Value) -> String {
    gst::glib::FlagsValue::from_value(value)
        .map(|(_, set)| {
            set.iter()
                .map(|flag| flag.nick())
                .collect::<Vec<_>>()
                .join("+")
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn is_text_flag_enabled(pipeline: &gst::Element) -> bool {
    let flags = pipeline.property_value("flags");
    gst::glib::FlagsClass::with_type(flags.type_())
        .is_some_and(|class| class.is_set_by_nick(&flags, "text"))
}

fn set_text_flag(pipeline: &gst::Element, enabled: bool) {
    let current_flags = pipeline.property_value("flags");
    let Some(flags_class) = gst::glib::FlagsClass::with_type(current_flags.type_()) else {
        return;
    };
    let Some(builder) = flags_class.builder_with_value(current_flags) else {
        return;
    };
    let builder = if enabled {
        builder.set_by_nick("text")
    } else {
        builder.unset_by_nick("text")
    };
    if let Some(flags) = builder.build() {
        pipeline.set_property_from_value("flags", &flags);
    }
}

fn configure_stream_flags(
    pipeline: &gst::Element,
    kind: MediaKind,
    force_software: bool,
    keep_default_flags: bool,
    enable_text: bool,
) -> Result<(), String> {
    let current_flags = pipeline.property_value("flags");
    let flags_class = gst::glib::FlagsClass::with_type(current_flags.type_())
        .ok_or_else(|| "The selected playbin has no introspectable flags type.".to_string())?;
    let mut builder = flags_class
        .builder_with_value(current_flags)
        .ok_or_else(|| "Could not read the selected playbin flags.".to_string())?;

    match kind {
        MediaKind::Audio => {
            builder = builder
                .set_by_nick("audio")
                .unset_by_nick("video")
                .unset_by_nick("text");
        }
        MediaKind::Video => {
            builder = builder.set_by_nick("audio").set_by_nick("video");
            builder = if enable_text {
                builder.set_by_nick("text")
            } else {
                builder.unset_by_nick("text")
            };
            if !keep_default_flags {
                // Experiment (M4 v2): playbin enables these two software video
                // filters by default. Dropping them lowers CPU on the VA path;
                // compare with MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1.
                builder = builder
                    .unset_by_nick("deinterlace")
                    .unset_by_nick("soft-colorbalance");
            }
        }
        MediaKind::Image => {
            return Err("Images must not be sent to GStreamer.".to_string());
        }
    }

    if force_software {
        // This nick exists on playbin. The caller deliberately passes false
        // for playbin3, whose flags do not implement this software-only mode.
        builder = builder.set_by_nick("force-sw-decoders");
    }

    let flags = builder
        .build()
        .ok_or_else(|| "The playbin does not support one of the requested flags.".to_string())?;
    pipeline.set_property_from_value("flags", &flags);
    info!(
        flags = %describe_flags(&pipeline.property_value("flags")),
        keep_default_flags,
        "Applied playbin flags"
    );
    Ok(())
}

fn log_available_va_decoders() {
    // These are the VA-API video decoder factories exposed by the GStreamer
    // VA plugin on current Arch-based distributions. `find` queries the
    // runtime GStreamer registry; no VA decoder is assumed to exist.
    const VA_DECODER_FACTORIES: &[&str] = &[
        "vah264dec",
        "vah265dec",
        "vaav1dec",
        "vavp9dec",
        "vavp8dec",
        "vampeg2dec",
    ];

    let mut found = 0usize;
    for name in VA_DECODER_FACTORIES {
        if let Some(factory) = gst::ElementFactory::find(name) {
            found += 1;
            info!(
                factory = %factory.name(),
                klass = %factory.klass(),
                "VA video decoder factory discovered in the GStreamer registry"
            );
        }
    }

    if found == 0 {
        warn!("No known VA video decoder factories were found in the GStreamer registry");
    }
}

// Observe negotiation only. Mapping a frame to inspect it could itself cause a download.
fn log_video_caps(element: &gst::Element, pad_name: &'static str) {
    let Some(pad) = element.static_pad(pad_name) else {
        return;
    };
    let name = element.name();
    pad.connect_caps_notify(move |pad| {
        let Some(caps) = pad.current_caps() else {
            return;
        };
        let Some(video) = caps.structure(0) else {
            return;
        };
        let memory = caps
            .features(0)
            .and_then(|features| features.iter().find_map(|f| f.strip_prefix("memory:")))
            .unwrap_or("SystemMemory");
        info!(
            element = %name,
            pad = pad_name,
            memory,
            format = video.get::<&str>("format").unwrap_or("unknown"),
            drm_format = video.get::<&str>("drm-format").ok(),
            "Negotiated video caps"
        );
    });
}

fn connect_decoder_logging(pipeline: &gst::Element, trace_caps: bool) {
    // `deep-element-added` is emitted for elements added inside playbin's
    // internal decode bins. Logging their factories shows which decoder the
    // autoplugging process actually selected for the opened stream.
    let _decoder_log_handler = pipeline.connect("deep-element-added", false, move |values| {
        let element = values
            .get(2)
            .and_then(|value| value.get::<gst::Element>().ok())?;
        let factory = element.factory()?;
        let klass = factory.klass();
        if klass.contains("Decoder") {
            if trace_caps && klass.contains("Video") {
                log_video_caps(&element, "src");
            }
            info!(
                decoder = %factory.name(),
                klass = %klass,
                "GStreamer instantiated decoder"
            );
        }
        None
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_SUB_TEST_ID: AtomicUsize = AtomicUsize::new(1);

    /// Returns a playbin, or None when GStreamer or its playback plugin is not
    /// installed on the machine running the tests.
    fn playbin() -> Option<gst::Element> {
        gst::init().ok()?;
        gst::ElementFactory::make("playbin").build().ok()
    }

    fn is_set(pipeline: &gst::Element, nick: &str) -> bool {
        let flags = pipeline.property_value("flags");
        gst::glib::FlagsClass::with_type(flags.type_())
            .expect("playbin flags type")
            .is_set_by_nick(&flags, nick)
    }

    #[test]
    fn video_flags_drop_software_filters_and_default_text_off() {
        let Some(pipeline) = playbin() else { return };
        configure_stream_flags(&pipeline, MediaKind::Video, false, false, false).unwrap();

        assert!(is_set(&pipeline, "audio"));
        assert!(is_set(&pipeline, "video"));
        assert!(!is_set(&pipeline, "text"));
        assert!(!is_set(&pipeline, "deinterlace"));
        assert!(!is_set(&pipeline, "soft-colorbalance"));
        assert!(!is_set(&pipeline, "force-sw-decoders"));
    }

    #[test]
    fn video_flags_enable_text_when_sidecar_requested_and_toggle_cleanly() {
        let Some(pipeline) = playbin() else { return };
        configure_stream_flags(&pipeline, MediaKind::Video, false, false, true).unwrap();
        assert!(is_text_flag_enabled(&pipeline));

        set_text_flag(&pipeline, false);
        assert!(!is_text_flag_enabled(&pipeline));

        set_text_flag(&pipeline, true);
        assert!(is_text_flag_enabled(&pipeline));
    }

    #[test]
    fn keep_default_flags_leaves_inherited_filters_untouched() {
        let Some(pipeline) = playbin() else { return };
        let deinterlace_before = is_set(&pipeline, "deinterlace");
        let colorbalance_before = is_set(&pipeline, "soft-colorbalance");

        configure_stream_flags(&pipeline, MediaKind::Video, false, true, false).unwrap();

        assert_eq!(is_set(&pipeline, "deinterlace"), deinterlace_before);
        assert_eq!(is_set(&pipeline, "soft-colorbalance"), colorbalance_before);
        assert!(is_set(&pipeline, "video"));
        assert!(!is_set(&pipeline, "text"));
    }

    #[test]
    fn audio_flags_disable_video_and_software_mode_sets_its_flag() {
        let Some(pipeline) = playbin() else { return };
        configure_stream_flags(&pipeline, MediaKind::Audio, true, false, true).unwrap();

        assert!(is_set(&pipeline, "audio"));
        assert!(!is_set(&pipeline, "video"));
        assert!(!is_set(&pipeline, "text"));
        assert!(is_set(&pipeline, "force-sw-decoders"));
    }

    #[test]
    fn images_are_rejected() {
        let Some(pipeline) = playbin() else { return };
        assert!(configure_stream_flags(&pipeline, MediaKind::Image, false, false, false).is_err());
    }

    #[test]
    fn unstarted_playbin_reports_unknown_position_and_duration() {
        let Some(pipeline) = playbin() else { return };
        assert_eq!(pipeline.query_position::<gst::ClockTime>(), None);
        assert_eq!(pipeline.query_duration::<gst::ClockTime>(), None);
    }

    #[test]
    fn playbin_accepts_volume_and_mute_properties() {
        let Some(pipeline) = playbin() else { return };
        pipeline.set_property("volume", 0.45_f64);
        pipeline.set_property("mute", true);

        let volume = pipeline.property::<f64>("volume");
        let muted = pipeline.property::<bool>("mute");
        assert!((volume - 0.45).abs() < 1e-6);
        assert!(muted);
    }

    #[test]
    fn validates_segment_preview_bounds() {
        let start = gst::ClockTime::from_seconds(5);
        let end = gst::ClockTime::from_seconds(12);
        assert!(validate_segment_bounds(start, end).is_ok());
        assert!(validate_segment_bounds(start, start).is_err());
        assert!(validate_segment_bounds(end, start).is_err());
    }

    #[test]
    fn formats_track_labels_with_tags_or_fallback() {
        assert_eq!(format_track_label(0, None, None), "Track 1");
        assert_eq!(
            format_track_label(1, None, Some("episode01.srt")),
            "Track 2 — episode01.srt"
        );
    }

    #[test]
    fn discovers_exact_and_language_suffixed_sidecar_subtitles() {
        let id = NEXT_SUB_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("minimal-media-sub-test-{id}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let video = dir.join("film.mkv");
        fs::write(&video, b"dummy").unwrap();
        assert_eq!(find_sidecar_subtitle(&video), None);

        let lang_srt = dir.join("film.tr.srt");
        fs::write(&lang_srt, b"1\n00:00:01,000 --> 00:00:02,000\nMerhaba\n").unwrap();
        assert_eq!(find_sidecar_subtitle(&video), Some(lang_srt));

        fs::create_dir(dir.join("film.aa.srt")).unwrap();
        fs::write(dir.join("film.en.txt"), b"ignore").unwrap();
        let english = dir.join("film.en.srt");
        fs::write(&english, b"subtitle").unwrap();
        assert_eq!(find_sidecar_subtitle(&video), Some(english));

        let exact_ass = dir.join("film.ass");
        fs::write(&exact_ass, b"[Script Info]").unwrap();
        assert_eq!(find_sidecar_subtitle(&video), Some(exact_ass));

        let _ = fs::remove_dir_all(&dir);
    }
}
