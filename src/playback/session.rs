//! GStreamer playback spike for audio and video.
//!
//! GStreamer is initialized only when an audio/video item is opened. The
//! player uses playbin (or playbin3 for an explicit spike comparison), the
//! default audio sink, and gtk4paintablesink for video output.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use gtk::prelude::*;
use gstreamer as gst;
use gst::prelude::*;
use tracing::{info, warn};

use crate::library::MediaKind;

static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

/// Reason a playback session stopped automatically from the GStreamer bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStopReason {
    Eos,
    Error,
}

/// An active playback pipeline and its GLib-main-context bus watch.
pub struct PlaybackSession {
    pipeline: gst::Element,
    _bus_watch: gst::bus::BusWatchGuard,
    /// Set by the bus watch when the stream reached EOS. The next
    /// play request then seeks back to the start instead of resuming.
    finished: Rc<Cell<bool>>,
}

impl PlaybackSession {
    /// Creates and starts a playback pipeline for a local audio or video file.
    ///
    /// This is the only entry point that initializes GStreamer. Image-only
    /// sessions never call this function and therefore never call `gst::init`.
    ///
    /// `on_stopped` runs on the GTK main thread when the stream ends (EOS) or
    /// fails, so the caller can bring its controls back to a coherent state.
    pub fn open(
        path: &Path,
        kind: MediaKind,
        picture: &gtk::Picture,
        status: &gtk::Label,
        initial_volume: f64,
        initial_muted: bool,
        on_stopped: impl Fn(PlaybackStopReason) + 'static,
    ) -> Result<Self, String> {
        initialize_gstreamer()?;
        if kind == MediaKind::Video {
            log_available_va_decoders();
        }

        let playbin_name = selected_playbin_name()?;
        let force_software = force_software_decoders_requested();
        if playbin_name == "playbin3" && force_software {
            warn!(
                "playbin3 ignores the playbin force-sw-decoders flag; software-only comparison is unavailable in this mode"
            );
        }

        let uri = gtk::gio::File::for_path(path).uri();
        let pipeline = gst::ElementFactory::make(playbin_name.as_str())
            .property("uri", uri.as_str())
            .property("volume", initial_volume.clamp(0.0, 1.0))
            .property("mute", initial_muted)
            .build()
            .map_err(|error| {
                format!(
                    "Could not create {playbin_name}. Check that the GStreamer playback plugin is installed: {error}"
                )
            })?;

        configure_stream_flags(
            &pipeline,
            kind,
            force_software && playbin_name == "playbin",
            keep_default_flags_requested(),
        )?;

        if kind == MediaKind::Video {
            let video_sink = gst::ElementFactory::make("gtk4paintablesink")
                .build()
                .map_err(|error| {
                    format!(
                        "Could not create gtk4paintablesink. Install the gst-plugin-gtk4 package: {error}"
                    )
                })?;
            let paintable = video_sink.property::<gtk::gdk::Paintable>("paintable");
            picture.set_paintable(Some(&paintable));
            pipeline.set_property("video-sink", &video_sink);
        } else {
            picture.set_paintable(None::<&gtk::gdk::Paintable>);
        }

        connect_decoder_logging(&pipeline);

        let bus = pipeline
            .bus()
            .ok_or_else(|| "The GStreamer playbin did not provide a message bus.".to_string())?;
        let status_for_bus = status.clone();
        let finished = Rc::new(Cell::new(false));
        let finished_for_bus = Rc::clone(&finished);
        // A weak reference avoids a pipeline -> bus -> watch -> pipeline cycle.
        let weak_pipeline = pipeline.downgrade();
        let bus_watch = bus
            .add_watch_local(move |_bus, message| {
                use gst::MessageView;

                match message.view() {
                    MessageView::Error(error) => {
                        let detail = error
                            .debug()
                            .map(|debug| format!("\n{debug}"))
                            .unwrap_or_default();
                        let message = format!("Playback error: {}{detail}", error.error());
                        warn!(message = %message, "GStreamer playback error");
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
                        info!("GStreamer playback reached end of stream");
                        if let Some(pipeline) = weak_pipeline.upgrade() {
                            if let Err(state_error) = pipeline.set_state(gst::State::Paused) {
                                warn!(error = ?state_error, "Could not pause the pipeline after EOS");
                            }
                        }
                        finished_for_bus.set(true);
                        status_for_bus.set_text("Playback finished");
                        on_stopped(PlaybackStopReason::Eos);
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

        if let Err(error) = pipeline.set_state(gst::State::Playing) {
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

    /// Queries the current stream position, if available.
    pub fn position(&self) -> Option<gst::ClockTime> {
        self.pipeline.query_position::<gst::ClockTime>()
    }

    /// Queries the total stream duration, if known.
    pub fn duration(&self) -> Option<gst::ClockTime> {
        self.pipeline.query_duration::<gst::ClockTime>()
    }

    /// Seeks to the exact `position` with a flushing accurate seek.
    pub fn seek(&self, position: gst::ClockTime) -> Result<(), String> {
        self.pipeline
            .seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                position,
            )
            .map_err(|error| format!("Could not seek playback: {error}"))?;
        self.finished.set(false);
        Ok(())
    }

    /// Sets the output volume in the `0.0..=1.0` linear range.
    pub fn set_volume(&self, volume: f64) {
        self.pipeline
            .set_property("volume", volume.clamp(0.0, 1.0));
    }

    /// Sets whether audio output is muted.
    pub fn set_muted(&self, muted: bool) {
        self.pipeline.set_property("mute", muted);
    }

    /// Toggles between PLAYING and PAUSED. After EOS, or after a playback
    /// error, it starts again from the beginning. Returns the new playing state.
    pub fn toggle_play_pause(&mut self) -> Result<bool, String> {
        if self.finished.get() {
            self.pipeline
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::ClockTime::ZERO)
                .map_err(|error| format!("Could not restart playback: {error}"))?;
            self.pipeline
                .set_state(gst::State::Playing)
                .map_err(|error| format!("Could not restart playback: {error:?}"))?;
            self.finished.set(false);
            return Ok(true);
        }

        let was_playing = self.is_playing();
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

fn initialize_gstreamer() -> Result<(), String> {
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

fn configure_stream_flags(
    pipeline: &gst::Element,
    kind: MediaKind,
    force_software: bool,
    keep_default_flags: bool,
) -> Result<(), String> {
    let current_flags = pipeline.property_value("flags");
    let flags_class = gst::glib::FlagsClass::with_type(current_flags.type_())
        .ok_or_else(|| "The selected playbin has no introspectable flags type.".to_string())?;
    let mut builder = flags_class
        .builder_with_value(current_flags)
        .ok_or_else(|| "Could not read the selected playbin flags.".to_string())?
        .unset_by_nick("text");

    match kind {
        MediaKind::Audio => {
            builder = builder.set_by_nick("audio").unset_by_nick("video");
        }
        MediaKind::Video => {
            builder = builder.set_by_nick("audio").set_by_nick("video");
            if !keep_default_flags {
                // Experiment (M4 v2): playbin enables these two software video
                // filters by default. Dropping them is a hypothesis for lower
                // CPU on the VA path; compare with MINIMAL_MEDIA_KEEP_DEFAULT_FLAGS=1.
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

fn connect_decoder_logging(pipeline: &gst::Element) {
    // `deep-element-added` is emitted for elements added inside playbin's
    // internal decode bins. Logging their factories shows which decoder the
    // autoplugging process actually selected for the opened stream.
    let _decoder_log_handler = pipeline.connect("deep-element-added", false, |values| {
        let element = values
            .get(2)
            .and_then(|value| value.get::<gst::Element>().ok())?;
        let factory = element.factory()?;
        let klass = factory.klass();
        if klass.contains("Decoder") {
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
    fn video_flags_drop_software_filters_by_default() {
        let Some(pipeline) = playbin() else { return };
        configure_stream_flags(&pipeline, MediaKind::Video, false, false).unwrap();

        assert!(is_set(&pipeline, "audio"));
        assert!(is_set(&pipeline, "video"));
        assert!(!is_set(&pipeline, "text"));
        assert!(!is_set(&pipeline, "deinterlace"));
        assert!(!is_set(&pipeline, "soft-colorbalance"));
        assert!(!is_set(&pipeline, "force-sw-decoders"));
    }

    #[test]
    fn keep_default_flags_leaves_inherited_filters_untouched() {
        let Some(pipeline) = playbin() else { return };
        let deinterlace_before = is_set(&pipeline, "deinterlace");
        let colorbalance_before = is_set(&pipeline, "soft-colorbalance");

        configure_stream_flags(&pipeline, MediaKind::Video, false, true).unwrap();

        assert_eq!(is_set(&pipeline, "deinterlace"), deinterlace_before);
        assert_eq!(is_set(&pipeline, "soft-colorbalance"), colorbalance_before);
        assert!(is_set(&pipeline, "video"));
        assert!(!is_set(&pipeline, "text"));
    }

    #[test]
    fn audio_flags_disable_video_and_software_mode_sets_its_flag() {
        let Some(pipeline) = playbin() else { return };
        configure_stream_flags(&pipeline, MediaKind::Audio, true, false).unwrap();

        assert!(is_set(&pipeline, "audio"));
        assert!(!is_set(&pipeline, "video"));
        assert!(is_set(&pipeline, "force-sw-decoders"));
    }

    #[test]
    fn images_are_rejected() {
        let Some(pipeline) = playbin() else { return };
        assert!(configure_stream_flags(&pipeline, MediaKind::Image, false, false).is_err());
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
}
