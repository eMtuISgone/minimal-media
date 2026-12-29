//! Playback view widgets and user controls.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gstreamer as gst;
use gtk::gdk;
use gtk::gio;
use gtk::glib::SourceId;
use gtk::prelude::*;
use gtk::{
    Button, CheckButton, EventControllerLegacy, EventControllerScroll, EventControllerScrollFlags,
    FileFilter, Label, Orientation, PropagationPhase, Scale, Separator, ToggleButton,
};
use tracing::warn;

use super::session::{MediaTrack, PlaybackSession, PlaybackStopReason};
use crate::library::{MediaItem, MediaKind};

const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const UNKNOWN_PROGRESS_TEXT: &str = "0:00 / --:--";
const DEFAULT_VOLUME: f64 = 0.7;
const DEFAULT_UNMUTE_VOLUME: f64 = 0.5;
const SCROLL_VOLUME_STEP: f64 = 0.05;

// Signal handlers live on the buttons. Holding a strong group here would
// keep every previous Tracks menu alive after the next rebuild.
type TrackButtons = Rc<RefCell<Vec<gtk::glib::WeakRef<CheckButton>>>>;

fn restore_track(buttons: &TrackButtons, target: gtk::glib::WeakRef<CheckButton>) {
    let buttons = buttons.clone();
    gtk::glib::idle_add_local_once(move || {
        let Some(target) = target.upgrade().filter(|b| b.parent().is_some()) else {
            return;
        };
        let selected = buttons
            .borrow()
            .iter()
            .filter_map(|b| b.upgrade())
            .any(|b| b.is_active());
        if !selected {
            target.set_active(true);
        }
    });
}

type PlaybackChangeCallback = Box<dyn Fn()>;

struct PlayerViewInner {
    stack: gtk::Stack,
    picture: gtk::Picture,
    audio_card: gtk::Box,
    audio_title: Label,
    audio_duration_label: Label,
    status: Label,
    controls: gtk::Box,
    play_pause_button: Button,
    seek_scale: Scale,
    time_label: Label,
    tracks_button: ToggleButton,

    tracks_box: gtk::Box,
    mute_button: Button,
    volume_scale: Scale,
    session: RefCell<Option<PlaybackSession>>,
    poll_source: RefCell<Option<SourceId>>,
    on_playback_change: RefCell<Option<PlaybackChangeCallback>>,
    preview_queue: RefCell<std::collections::VecDeque<(u64, u64)>>,
    desired_playing: Cell<bool>,
    is_scrubbing: Cell<bool>,
    resume_after_scrub: Cell<bool>,
    scrub_target_secs: Cell<Option<f64>>,
    chrome_allowed: Cell<bool>,
    subtitle_request: RefCell<Option<gio::Cancellable>>,
    pending_open: RefCell<Option<gio::Cancellable>>,
    on_interaction: RefCell<Option<PlaybackChangeCallback>>,
    source_version: Cell<Option<crate::library::FileVersion>>,
    known_duration: Cell<Option<gst::ClockTime>>,
    seek_scale_duration: Cell<Option<gst::ClockTime>>,
    last_known_position: Cell<Option<gst::ClockTime>>,
    volume: Cell<f64>,
    muted: Cell<bool>,
}

/// Owns the playback stack page, video picture, audio card, status label,
/// bottom control bar, and active [`PlaybackSession`].
#[derive(Clone)]
pub struct PlayerView {
    inner: Rc<PlayerViewInner>,
}

impl PlayerView {
    pub fn new(image_widget: &impl IsA<gtk::Widget>) -> Self {
        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.add_named(image_widget, Some("image"));

        let playback_page = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .spacing(8)
            .build();
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);

        let audio_card = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .spacing(6)
            .build();
        audio_card.add_css_class("audio-view");
        audio_card.set_visible(false);

        let audio_title = Label::new(None);
        audio_title.add_css_class("audio-title");
        audio_title.set_halign(gtk::Align::Center);
        audio_title.set_justify(gtk::Justification::Center);
        audio_title.set_wrap(true);

        let audio_duration_label = Label::new(None);
        audio_duration_label.add_css_class("audio-duration");
        audio_duration_label.set_halign(gtk::Align::Center);

        audio_card.append(&audio_title);
        audio_card.append(&audio_duration_label);

        let status = Label::new(Some("Open an audio or video file to test playback."));
        status.set_halign(gtk::Align::Center);
        status.set_wrap(true);
        playback_page.append(&picture);
        playback_page.append(&audio_card);
        playback_page.append(&status);
        stack.add_named(&playback_page, Some("playback"));

        let controls = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        controls.add_css_class("playback-controls");

        let play_pause_button = control_button("Pause", "Pause or resume playback (Space)");

        let seek_scale = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 1.0);
        seek_scale.set_hexpand(true);
        seek_scale.set_draw_value(false);
        seek_scale.set_increments(10.0, 10.0);
        seek_scale.set_sensitive(false);

        let time_label = Label::new(Some(UNKNOWN_PROGRESS_TEXT));
        time_label.add_css_class("playback-time");

        let tracks_box = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(8)
            .margin_end(8)
            .build();
        let tracks_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .child(&tracks_box)
            .build();
        tracks_scroll.add_css_class("tracks-popup");
        let tracks_button = ToggleButton::builder()
            .tooltip_text("Tracks · Audio and subtitles")
            .build();
        crate::app::attach_panel(&tracks_button, true, move |_| {
            tracks_scroll.clone().upcast()
        });
        tracks_button.add_css_class("tracks-button");
        tracks_button.update_property(&[gtk::accessible::Property::Label("Tracks")]);
        tracks_button.set_child(Some(&crate::app::icons::Icon::Tracks.widget()));

        let mute_button = Button::from_icon_name("audio-volume-high-symbolic");
        mute_button.add_css_class("flat");
        mute_button.set_tooltip_text(Some("Mute (M)"));
        mute_button.update_property(&[gtk::accessible::Property::Label("Mute")]);

        let volume_scale = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 0.05);
        volume_scale.set_width_request(96);
        volume_scale.set_draw_value(false);
        volume_scale.set_increments(0.05, 0.10);
        volume_scale.set_value(DEFAULT_VOLUME);
        volume_scale.set_tooltip_text(Some("Volume (Scroll / Up / Down)"));

        controls.append(&play_pause_button);
        controls.append(&seek_scale);
        controls.append(&time_label);
        controls.append(&tracks_button);
        controls.append(&mute_button);
        controls.append(&volume_scale);
        controls.set_visible(false);

        let inner = Rc::new(PlayerViewInner {
            stack,
            picture,
            audio_card,
            audio_title,
            audio_duration_label,
            status,
            controls,
            play_pause_button,
            seek_scale,
            time_label,
            tracks_button,

            tracks_box,
            mute_button,
            volume_scale,
            session: RefCell::new(None),
            poll_source: RefCell::new(None),
            on_playback_change: RefCell::new(None),
            preview_queue: RefCell::default(),
            desired_playing: Cell::new(false),
            is_scrubbing: Cell::new(false),
            resume_after_scrub: Cell::new(false),
            scrub_target_secs: Cell::new(None),
            chrome_allowed: Cell::new(true),
            subtitle_request: RefCell::new(None),
            pending_open: RefCell::new(None),
            on_interaction: RefCell::new(None),
            source_version: Cell::new(None),
            known_duration: Cell::new(None),
            seek_scale_duration: Cell::new(None),
            last_known_position: Cell::new(None),
            volume: Cell::new(DEFAULT_VOLUME),
            muted: Cell::new(false),
        });

        let weak = Rc::downgrade(&inner);
        inner.play_pause_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.toggle_play_pause();
            }
        });

        // Scroll wheel over audio/video adjusts volume smoothly without
        // affecting image-viewer zoom (which lives on the separate "image" page).
        let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        let weak_scroll = Rc::downgrade(&inner);
        scroll.connect_scroll(move |_controller, _dx, dy| {
            let Some(inner) = weak_scroll.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            if inner.tracks_button.is_active() {
                return gtk::glib::Propagation::Proceed;
            }
            if dy < 0.0 {
                inner.adjust_volume(SCROLL_VOLUME_STEP);
                return gtk::glib::Propagation::Stop;
            }
            if dy > 0.0 {
                inner.adjust_volume(-SCROLL_VOLUME_STEP);
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        playback_page.add_controller(scroll);

        // Use EventControllerLegacy in Capture phase instead of GestureClick:
        // GtkScale's internal GtkRange gestures immediately claim the pointer
        // sequence on press, which cancels external gestures and fires their
        // `stopped` signal while the button is still held down.
        let scrub_controller = EventControllerLegacy::new();
        scrub_controller.set_propagation_phase(PropagationPhase::Capture);
        let weak_scrub = Rc::downgrade(&inner);
        scrub_controller.connect_event(move |_controller, event| {
            if let Some(inner) = weak_scrub.upgrade() {
                match event.event_type() {
                    gdk::EventType::ButtonPress => {
                        if event
                            .downcast_ref::<gdk::ButtonEvent>()
                            .is_some_and(|button| button.button() == gdk::BUTTON_PRIMARY)
                        {
                            inner.begin_scrub();
                        }
                    }
                    gdk::EventType::ButtonRelease => {
                        if event
                            .downcast_ref::<gdk::ButtonEvent>()
                            .is_some_and(|button| button.button() == gdk::BUTTON_PRIMARY)
                        {
                            inner.end_scrub();
                        }
                    }
                    gdk::EventType::GrabBroken => {
                        inner.end_scrub();
                    }
                    _ => {}
                }
            }
            gtk::glib::Propagation::Proceed
        });
        inner.seek_scale.add_controller(scrub_controller);
        let weak = Rc::downgrade(&inner);
        inner.seek_scale.connect_unmap(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.end_scrub();
            }
        });

        let weak = Rc::downgrade(&inner);
        inner
            .seek_scale
            .connect_change_value(move |_scale, _scroll, value| {
                if let Some(inner) = weak.upgrade() {
                    if inner.is_scrubbing.get() {
                        inner.update_scrub_preview(value);
                    } else {
                        inner.seek_to_seconds(value);
                    }
                }
                gtk::glib::Propagation::Proceed
            });

        let weak = Rc::downgrade(&inner);
        inner.tracks_button.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            if let Some(inner) = weak.upgrade() {
                inner.rebuild_tracks_popover();
            }
        });

        let weak = Rc::downgrade(&inner);
        inner.mute_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.toggle_mute();
            }
        });

        let weak = Rc::downgrade(&inner);
        inner
            .volume_scale
            .connect_change_value(move |_scale, _scroll, value| {
                if let Some(inner) = weak.upgrade() {
                    inner.set_volume(value);
                }
                gtk::glib::Propagation::Proceed
            });

        Self { inner }
    }

    /// Registers a listener invoked whenever playback starts, pauses, seeks,
    /// scrubs, or stops (used by the trim panel to keep its playhead synced).
    pub fn set_on_playback_change(&self, callback: impl Fn() + 'static) {
        *self.inner.on_playback_change.borrow_mut() = Some(Box::new(callback));
    }

    pub fn stack_widget(&self) -> &gtk::Stack {
        &self.inner.stack
    }

    pub fn controls_widget(&self) -> &gtk::Box {
        &self.inner.controls
    }

    pub fn is_active(&self) -> bool {
        self.inner.session.borrow().is_some()
    }

    pub fn is_playing(&self) -> bool {
        self.inner.desired_playing.get() && !self.inner.is_scrubbing.get() && self.is_active()
    }

    pub(crate) fn on_tracks_toggled(&self, callback: impl Fn() + 'static) {
        self.inner
            .tracks_button
            .connect_toggled(move |_| callback());
    }

    pub(crate) fn selecting_subtitle(&self) -> bool {
        self.inner.subtitle_request.borrow().is_some()
    }

    pub fn is_popover_open(&self) -> bool {
        self.inner.tracks_button.is_active()
    }

    pub fn set_chrome_visible(&self, visible: bool) {
        self.inner.chrome_allowed.set(visible);
        self.inner.controls.set_visible(
            visible && (self.is_active() || self.inner.pending_open.borrow().is_some()),
        );
    }

    pub fn show_image(&self) {
        self.inner.stack.set_visible_child_name("image");
        self.inner.controls.set_visible(false);
    }

    pub(crate) fn on_interaction(&self, callback: impl Fn() + 'static) {
        self.inner.on_interaction.replace(Some(Box::new(callback)));
    }
    pub(crate) fn is_scrubbing(&self) -> bool {
        self.inner.is_scrubbing.get()
    }

    #[cfg(feature = "trim")]
    pub(crate) fn interaction_changed(&self) {
        self.inner.interaction_changed();
    }

    #[cfg(feature = "trim")]
    pub(crate) fn finish_preview(&self) {
        self.clear_preview_queue();
        if let Some(session) = self.inner.session.borrow().as_ref() {
            if let Err(error) = session.finish_preview(self.inner.desired_playing.get()) {
                self.inner.status.set_text(&error);
            }
        }
    }

    pub fn open(&self, item: &MediaItem) {
        self.inner.open(item, true, None);
    }

    pub(crate) fn opening(&self) -> bool {
        self.inner.pending_open.borrow().is_some()
    }

    #[cfg(windows)]
    pub(crate) fn reopen(&self, item: &MediaItem, playing: bool, position: Option<u64>) {
        self.inner.open(item, playing, position);
    }

    pub fn toggle_play_pause(&self) {
        self.inner.toggle_play_pause();
    }

    pub fn pause_if_playing(&self) {
        self.inner.pause_if_playing();
    }

    pub fn seek_relative(&self, delta_seconds: f64) {
        self.inner.seek_relative(delta_seconds);
    }

    pub fn seek_to_ns(&self, position_ns: u64) {
        self.inner
            .seek_to_seconds(position_ns as f64 / 1_000_000_000.0);
    }

    pub fn play_segment(&self, start_ns: u64, end_ns: u64) {
        self.inner.preview_queue.borrow_mut().clear();
        self.inner.play_segment(start_ns, end_ns);
    }

    #[cfg(feature = "trim")]
    pub(crate) fn preview_ranges(&self, ranges: impl Iterator<Item = (u64, u64)>) {
        let mut ranges = ranges;
        if let Some((start, end)) = ranges.next() {
            *self.inner.preview_queue.borrow_mut() = ranges.collect();
            self.inner.play_segment(start, end);
        }
    }

    #[cfg(feature = "trim")]
    pub(crate) fn clear_preview_queue(&self) {
        self.inner.preview_queue.borrow_mut().clear();
    }

    pub(crate) fn stream_details(&self) -> Vec<(&'static str, String)> {
        let mut rows = Vec::new();
        if let Some(ns) = self.duration_ns() {
            rows.push(("Duration", format_seconds(ns / 1_000_000_000)));
        }
        if let Some(session) = self.inner.session.borrow().as_ref() {
            session.append_stream_details(&mut rows);
        }
        rows
    }

    #[cfg(feature = "trim")]
    pub(crate) fn has_subtitles(&self) -> bool {
        self.inner
            .session
            .borrow()
            .as_ref()
            .is_some_and(|session| !session.subtitle_tracks().is_empty())
    }

    pub(crate) fn source_version(&self) -> Option<crate::library::FileVersion> {
        self.inner.source_version.get()
    }
    pub fn duration_ns(&self) -> Option<u64> {
        self.inner
            .session
            .borrow()
            .as_ref()
            .and_then(PlaybackSession::duration)
            .filter(|&d| d > gst::ClockTime::ZERO)
            .or_else(|| self.inner.known_duration.get())
            .map(gst::ClockTime::nseconds)
    }

    pub fn position_ns(&self) -> Option<u64> {
        if self.inner.is_scrubbing.get() {
            if let Some(secs) = self.inner.scrub_target_secs.get() {
                return Some((secs * 1_000_000_000.0) as u64);
            }
        }
        self.inner
            .session
            .borrow()
            .as_ref()
            .and_then(PlaybackSession::position)
            .or_else(|| self.inner.last_known_position.get())
            .map(gst::ClockTime::nseconds)
    }

    pub fn adjust_volume(&self, delta: f64) {
        self.inner.adjust_volume(delta);
    }

    pub fn toggle_mute(&self) {
        self.inner.toggle_mute();
    }

    pub fn stop(&self) {
        self.inner.stop();
    }
}

impl PlayerViewInner {
    fn interaction_changed(&self) {
        if let Some(callback) = self.on_interaction.borrow().as_ref() {
            callback();
        }
    }

    fn notify_playback_change(&self) {
        if let Some(callback) = self.on_playback_change.borrow().as_ref() {
            callback();
        }
    }

    fn open(self: &Rc<Self>, item: &MediaItem, playing: bool, position: Option<u64>) {
        self.stop();
        self.source_version
            .set(crate::library::FileVersion::read(&item.path).ok());
        self.stack.set_visible_child_name("playback");
        self.controls.set_visible(self.chrome_allowed.get());
        self.play_pause_button
            .set_label(if playing { "Pause" } else { "Play" });
        self.play_pause_button.set_sensitive(true);
        self.reset_seek_bar();

        let is_audio = item.kind == MediaKind::Audio;
        self.picture.set_visible(item.kind == MediaKind::Video);
        self.audio_card.set_visible(is_audio);
        if is_audio {
            let file_name = item
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.path.display().to_string());
            self.audio_title.set_text(&file_name);
            self.audio_duration_label.set_text("Audio");
        }

        self.status.set_text(match item.kind {
            MediaKind::Audio => "Starting audio playback…",
            MediaKind::Video => "Starting video playback…",
            MediaKind::Image => "",
        });

        if is_audio {
            self.start_session(item, None, playing, position);
            return;
        }
        self.play_pause_button.set_sensitive(false);
        let item = item.clone();
        let path = item.path.clone();
        let cancel = gio::Cancellable::new();
        self.pending_open.replace(Some(cancel.clone()));
        let worker = cancel.clone();
        let weak = Rc::downgrade(self);
        gtk::glib::MainContext::default().spawn_local(async move {
            let sidecar = gio::spawn_blocking(move || super::session::scan_sidecar(&path, &worker))
                .await
                .ok()
                .flatten();
            let Some(inner) = weak.upgrade() else { return };
            if cancel.is_cancelled() {
                return;
            }
            inner.pending_open.take();
            inner.start_session(&item, sidecar, playing, position);
        });
    }

    fn start_session(
        self: &Rc<Self>,
        item: &MediaItem,
        sidecar: Option<PathBuf>,
        playing: bool,
        position: Option<u64>,
    ) {
        self.play_pause_button.set_sensitive(true);
        let weak = Rc::downgrade(self);
        let timing = weak.clone();
        match PlaybackSession::open(
            item,
            sidecar,
            &self.picture,
            &self.status,
            super::session::PlaybackStart {
                volume: ui_volume_to_linear(self.volume.get()),
                muted: self.muted.get(),
                playing,
                position_ns: position,
            },
            move || {
                if let Some(inner) = timing.upgrade() {
                    if !inner.is_scrubbing.get() {
                        inner.sync_progress();
                    }
                }
            },
            move |reason| {
                if let Some(inner) = weak.upgrade() {
                    inner.handle_bus_stopped(reason);
                }
            },
        ) {
            Ok(session) => {
                self.tracks_button.set_visible(
                    item.kind == MediaKind::Video && session.supports_track_controls(),
                );
                *self.session.borrow_mut() = Some(session);
                self.desired_playing.set(playing);
                self.sync_progress();
                if playing {
                    self.start_progress_timer();
                }
                self.notify_playback_change();
            }
            Err(error) => {
                warn!(path = %item.path.display(), %error, "Could not start media playback");
                self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
                self.status.set_text(&error);
                self.play_pause_button.set_sensitive(false);
                self.tracks_button.set_visible(false);
                self.desired_playing.set(false);
                self.reset_seek_bar();
                self.notify_playback_change();
            }
        }
    }

    fn begin_scrub(&self) {
        self.preview_queue.borrow_mut().clear();
        if self.session.borrow().is_none() || !self.seek_scale.is_sensitive() {
            return;
        }
        if self.is_scrubbing.replace(true) {
            return;
        }

        self.interaction_changed();
        let was_playing = self.desired_playing.get();
        self.resume_after_scrub.set(was_playing);
        self.scrub_target_secs.set(None);
        self.stop_progress_timer();

        if was_playing {
            if let Some(session) = self.session.borrow().as_ref() {
                if let Err(error) = session.pause() {
                    warn!(%error, "Could not pause playback while scrubbing");
                }
            }
            self.play_pause_button.set_label("Play");
        }
        self.notify_playback_change();
    }

    fn update_scrub_preview(&self, seconds: f64) {
        let Some(duration) = self.known_duration.get() else {
            return;
        };
        let clamped = clamp_seek_seconds(seconds, duration);
        self.scrub_target_secs.set(Some(clamped));
        let target = gst::ClockTime::from_nseconds((clamped * 1_000_000_000.0) as u64);
        self.time_label
            .set_text(&format_progress(Some(target), Some(duration)));
        self.notify_playback_change();
    }

    fn end_scrub(self: &Rc<Self>) {
        if !self.is_scrubbing.replace(false) {
            return;
        }

        self.interaction_changed();
        let should_resume = self.resume_after_scrub.replace(false);
        let pending_target = self.scrub_target_secs.take();

        if let Some(target_secs) = pending_target {
            self.seek_to_seconds(target_secs);
        }

        if should_resume {
            let resume_result = self.session.borrow().as_ref().map(PlaybackSession::resume);
            match resume_result {
                Some(Ok(())) => {
                    self.desired_playing.set(true);
                    self.play_pause_button.set_label("Pause");
                    self.start_progress_timer();
                }
                Some(Err(error)) => {
                    warn!(%error, "Could not resume playback after scrubbing");
                    self.desired_playing.set(false);
                    self.play_pause_button.set_label("Play");
                    self.status.set_text(&error);
                }
                None => {}
            }
        }
        self.notify_playback_change();
    }

    fn pause_if_playing(&self) {
        self.preview_queue.borrow_mut().clear();
        if !self.desired_playing.get() {
            return;
        }
        if let Some(session) = self.session.borrow().as_ref() {
            if let Err(error) = session.pause() {
                warn!(%error, "Could not pause playback for frame preview");
                return;
            }
            self.desired_playing.set(false);
            self.stop_progress_timer();
            self.play_pause_button.set_label("Play");
            self.notify_playback_change();
        }
    }

    fn toggle_play_pause(self: &Rc<Self>) {
        self.preview_queue.borrow_mut().clear();
        if self.is_scrubbing.get() {
            return;
        }
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map(PlaybackSession::toggle_play_pause);

        match result {
            Some(Ok(playing)) => {
                self.desired_playing.set(playing);
                self.play_pause_button
                    .set_label(if playing { "Pause" } else { "Play" });
                if playing {
                    self.sync_progress();
                    self.start_progress_timer();
                } else {
                    self.stop_progress_timer();
                }
                self.notify_playback_change();
            }
            Some(Err(error)) => {
                warn!(%error, "Could not toggle playback");
                self.status.set_text(&error);
            }
            None => {}
        }
    }

    fn play_segment(self: &Rc<Self>, start_ns: u64, end_ns: u64) {
        let start = gst::ClockTime::from_nseconds(start_ns);
        let end = gst::ClockTime::from_nseconds(end_ns);
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map(|session| session.play_segment(start, end));

        match result {
            Some(Ok(())) => {
                self.desired_playing.set(true);
                self.play_pause_button.set_label("Pause");
                self.last_known_position.set(Some(start));
                self.sync_progress();
                self.start_progress_timer();
                self.notify_playback_change();
            }
            Some(Err(error)) => {
                self.handle_bus_stopped(PlaybackStopReason::Error);
                warn!(%error, "Could not start segment preview");
                self.status.set_text(&error);
            }
            None => {}
        }
    }

    fn stop(&self) {
        self.source_version.set(None);
        if let Some(pending) = self.pending_open.take() {
            pending.cancel();
        }
        self.cancel_subtitle_request();
        self.tracks_button.set_active(false);
        self.clear_tracks();
        self.preview_queue.borrow_mut().clear();
        self.is_scrubbing.set(false);
        self.resume_after_scrub.set(false);
        self.scrub_target_secs.set(None);
        self.desired_playing.set(false);
        self.stop_progress_timer();
        let was_active = self.session.borrow_mut().take().is_some();
        self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
        self.audio_card.set_visible(false);
        self.audio_title.set_text("");
        self.audio_duration_label.set_text("");
        self.play_pause_button.set_label("Play");
        self.play_pause_button.set_sensitive(true);
        self.tracks_button.set_visible(false);
        self.reset_seek_bar();
        if was_active {
            self.status.set_text("Stopped");
        }
        self.notify_playback_change();
    }

    fn handle_bus_stopped(self: &Rc<Self>, reason: PlaybackStopReason) {
        if reason == PlaybackStopReason::SegmentDone && self.desired_playing.get() {
            let next = self.preview_queue.borrow_mut().pop_front();
            if let Some((start, end)) = next {
                self.play_segment(start, end);
                return;
            }
        }
        self.preview_queue.borrow_mut().clear();
        self.is_scrubbing.set(false);
        self.resume_after_scrub.set(false);
        self.scrub_target_secs.set(None);
        self.desired_playing.set(false);
        self.stop_progress_timer();
        self.play_pause_button.set_label("Play");
        match reason {
            PlaybackStopReason::Eos => self.sync_progress_to_end(),
            PlaybackStopReason::SegmentDone => self.sync_progress(),
            PlaybackStopReason::Error => self.reset_seek_bar(),
        }
        self.notify_playback_change();
    }

    fn clear_tracks(&self) {
        while let Some(child) = self.tracks_box.first_child() {
            self.tracks_box.remove(&child);
        }
    }

    fn rebuild_tracks_popover(self: &Rc<Self>) {
        self.clear_tracks();

        let (audio_tracks, subtitle_tracks) = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            (session.audio_tracks(), session.subtitle_tracks())
        };

        self.populate_tracks(&audio_tracks, &subtitle_tracks);
    }

    fn populate_tracks(
        self: &Rc<Self>,
        audio_tracks: &[MediaTrack],
        subtitle_tracks: &[MediaTrack],
    ) {
        if !audio_tracks.is_empty() {
            let audio_header = Label::new(Some("Audio"));
            audio_header.set_halign(gtk::Align::Start);
            audio_header.add_css_class("tracks-section-title");
            self.tracks_box.append(&audio_header);

            let audio_buttons: TrackButtons = Rc::new(RefCell::new(Vec::new()));
            let mut audio_group: Option<CheckButton> = None;
            for track in audio_tracks {
                let button = CheckButton::with_label(&track.label);
                button.set_active(track.active);
                if let Some(group) = audio_group.as_ref() {
                    button.set_group(Some(group));
                } else {
                    audio_group = Some(button.clone());
                }
                audio_buttons.borrow_mut().push(button.downgrade());

                let weak = Rc::downgrade(self);
                let buttons_ref = Rc::clone(&audio_buttons);
                let index = track.index;
                button.connect_toggled(move |btn| {
                    if btn.is_active() {
                        if let Some(inner) = weak.upgrade() {
                            if let Some(session) = inner.session.borrow().as_ref() {
                                session.set_audio_track(index);
                            }
                        }
                    } else {
                        // Clicking the active radio CheckButton in GTK4 toggles it off;
                        // keep the selected audio stream checked unless another track took over.
                        restore_track(&buttons_ref, btn.downgrade());
                    }
                });
                self.tracks_box.append(&button);
            }

            self.tracks_box
                .append(&Separator::new(Orientation::Horizontal));
        }

        let sub_header = Label::new(Some("Subtitles"));
        sub_header.set_halign(gtk::Align::Start);
        sub_header.add_css_class("tracks-section-title");
        self.tracks_box.append(&sub_header);

        let any_sub_active = subtitle_tracks.iter().any(|track| track.active);
        let off_button = CheckButton::with_label("Off");
        off_button.set_active(!any_sub_active);
        let subtitle_buttons: TrackButtons = Rc::new(RefCell::new(vec![off_button.downgrade()]));

        let weak_off = Rc::downgrade(self);
        let off_buttons_ref = Rc::clone(&subtitle_buttons);
        off_button.connect_toggled(move |btn| {
            if btn.is_active() {
                if let Some(inner) = weak_off.upgrade() {
                    if let Some(session) = inner.session.borrow().as_ref() {
                        session.set_subtitle_track(None);
                    }
                }
            } else {
                restore_track(&off_buttons_ref, btn.downgrade());
            }
        });
        self.tracks_box.append(&off_button);

        for track in subtitle_tracks {
            let button = CheckButton::with_label(&track.label);
            button.set_group(Some(&off_button));
            button.set_active(track.active);
            subtitle_buttons.borrow_mut().push(button.downgrade());

            let weak = Rc::downgrade(self);
            let off_clone = off_button.downgrade();
            let buttons_ref = Rc::clone(&subtitle_buttons);
            let index = track.index;
            button.connect_toggled(move |btn| {
                if btn.is_active() {
                    if let Some(inner) = weak.upgrade() {
                        if let Some(session) = inner.session.borrow().as_ref() {
                            session.set_subtitle_track(Some(index));
                        }
                    }
                } else {
                    // If the user unchecked the active subtitle directly, fall back to "Off".
                    restore_track(&buttons_ref, off_clone.clone());
                }
            });
            self.tracks_box.append(&button);
        }

        let open_sub_button = Button::with_label("Load Subtitle File…");
        open_sub_button.add_css_class("flat");
        let weak_open = Rc::downgrade(self);
        open_sub_button.connect_clicked(move |_| {
            if let Some(inner) = weak_open.upgrade() {
                inner.tracks_button.set_active(false);
                inner.open_subtitle_dialog();
            }
        });
        self.tracks_box.append(&open_sub_button);
    }

    fn cancel_subtitle_request(&self) {
        let pending = self.subtitle_request.take();
        if let Some(request) = pending {
            request.cancel();
        }
    }

    fn open_subtitle_dialog(self: &Rc<Self>) {
        if self.subtitle_request.borrow().is_some() || self.session.borrow().is_none() {
            return;
        }
        let request = gio::Cancellable::new();
        self.subtitle_request.replace(Some(request.clone()));
        let guard = request.clone();
        let filter = FileFilter::new();
        filter.set_name(Some("Subtitle files (*.srt, *.ass, *.vtt)"));
        for pattern in ["*.srt", "*.ass", "*.ssa", "*.vtt", "*.sub", "*.smi"] {
            filter.add_pattern(pattern);
        }

        let filters = gio::ListStore::new::<FileFilter>();
        filters.append(&filter);

        let dialog = gtk::FileDialog::builder()
            .title("Select subtitle file")
            .filters(&filters)
            .build();

        let parent_window = self
            .controls
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        dialog.open(parent_window.as_ref(), Some(&request), move |result| {
            if guard.is_cancelled() {
                return;
            }
            if let Some(inner) = weak.upgrade() {
                inner.subtitle_request.take();
                match result {
                    Ok(file) => match file.path() {
                        Some(path) => inner.load_external_subtitle(path),
                        None => inner
                            .status
                            .set_text("Only local subtitle files are supported."),
                    },
                    Err(error) if crate::app::dialog_cancelled(&error) => {}
                    Err(error) => inner
                        .status
                        .set_text(&format!("Could not select subtitles: {error}")),
                }
            }
        });
    }

    fn load_external_subtitle(self: &Rc<Self>, subtitle_path: PathBuf) {
        let result = {
            let mut session = self.session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            session.set_external_subtitle(&subtitle_path)
        };

        match result {
            Ok(()) => {
                let file_name = subtitle_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "subtitle".to_string());
                self.status
                    .set_text(&format!("Subtitle loaded: {file_name}"));
                self.tracks_button.set_active(false);
                if self.desired_playing.get() {
                    self.start_progress_timer();
                }
            }
            Err(error) => {
                warn!(path = %subtitle_path.display(), %error, "Could not load external subtitle");
                self.status.set_text(&error);
            }
        }
    }

    fn reset_seek_bar(&self) {
        self.known_duration.set(None);
        self.seek_scale_duration.set(None);
        self.last_known_position.set(None);
        self.seek_scale.set_sensitive(false);
        self.seek_scale.set_range(0.0, 1.0);
        self.seek_scale.set_value(0.0);
        self.time_label.set_text(UNKNOWN_PROGRESS_TEXT);
    }

    fn start_progress_timer(self: &Rc<Self>) {
        if self.poll_source.borrow().is_some() {
            return;
        }

        let weak = Rc::downgrade(self);
        let source_id = gtk::glib::timeout_add_local(PROGRESS_POLL_INTERVAL, move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if inner.on_progress_tick() {
                gtk::glib::ControlFlow::Continue
            } else {
                *inner.poll_source.borrow_mut() = None;
                gtk::glib::ControlFlow::Break
            }
        });
        *self.poll_source.borrow_mut() = Some(source_id);
    }

    fn stop_progress_timer(&self) {
        if let Some(source_id) = self.poll_source.borrow_mut().take() {
            source_id.remove();
        }
    }

    fn on_progress_tick(&self) -> bool {
        if !self.desired_playing.get() || self.is_scrubbing.get() || self.session.borrow().is_none()
        {
            return false;
        }
        self.sync_progress();
        true
    }

    fn sync_progress(&self) {
        let (queried_position, queried_duration) = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                self.reset_seek_bar();
                return;
            };
            (session.position(), session.duration())
        };

        let duration_changed = queried_duration
            .filter(|&d| d > gst::ClockTime::ZERO)
            .is_some_and(|duration| self.known_duration.replace(Some(duration)) != Some(duration));
        if let Some(position) = queried_position {
            self.last_known_position.set(Some(position));
        }

        let effective_duration = self.known_duration.get();
        let effective_position = queried_position.or_else(|| self.last_known_position.get());
        self.apply_progress(effective_position, effective_duration);
        if duration_changed {
            self.notify_playback_change();
        }
    }

    fn sync_progress_to_end(&self) {
        let queried_duration = self
            .session
            .borrow()
            .as_ref()
            .and_then(PlaybackSession::duration);
        if let Some(duration) = queried_duration.filter(|&d| d > gst::ClockTime::ZERO) {
            self.known_duration.set(Some(duration));
        }
        let duration = self.known_duration.get();
        self.last_known_position.set(duration);
        self.apply_progress(duration, duration);
    }

    fn apply_progress(&self, position: Option<gst::ClockTime>, duration: Option<gst::ClockTime>) {
        match duration {
            Some(duration) if duration > gst::ClockTime::ZERO => {
                let duration_secs = duration.nseconds() as f64 / 1_000_000_000.0;
                let position_secs = position.map_or(0.0, |pos| {
                    (pos.nseconds() as f64 / 1_000_000_000.0).clamp(0.0, duration_secs)
                });
                if self.seek_scale_duration.get() != Some(duration) {
                    self.seek_scale.set_range(0.0, duration_secs);
                    self.seek_scale_duration.set(Some(duration));
                    if self.audio_card.is_visible() {
                        self.audio_duration_label
                            .set_text(&format!("Duration: {}", format_seconds(duration.seconds())));
                    }
                }
                self.seek_scale.set_value(position_secs);
                self.seek_scale.set_sensitive(true);
            }
            _ => {
                if self.seek_scale_duration.take().is_some() || self.seek_scale.is_sensitive() {
                    self.seek_scale.set_sensitive(false);
                    self.seek_scale.set_range(0.0, 1.0);
                    self.seek_scale.set_value(0.0);
                }
            }
        }
        self.time_label
            .set_text(&format_progress(position, duration));
    }

    fn seek_to_seconds(self: &Rc<Self>, seconds: f64) {
        self.preview_queue.borrow_mut().clear();
        let seek_result = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let duration = session
                .duration()
                .filter(|&d| d > gst::ClockTime::ZERO)
                .or_else(|| self.known_duration.get());
            let Some(duration) = duration else {
                return;
            };
            if duration == gst::ClockTime::ZERO {
                return;
            }
            self.known_duration.set(Some(duration));

            let clamped = clamp_seek_seconds(seconds, duration);
            let target = gst::ClockTime::from_nseconds((clamped * 1_000_000_000.0) as u64);
            match session.seek(target) {
                Ok(()) => Ok((target, duration, clamped)),
                Err(error) => Err(error),
            }
        };

        match seek_result {
            Ok((target, duration, clamped)) => {
                self.last_known_position.set(Some(target));
                self.seek_scale.set_sensitive(true);
                self.seek_scale.set_value(clamped);
                self.time_label
                    .set_text(&format_progress(Some(target), Some(duration)));
                if self.desired_playing.get() && !self.is_scrubbing.get() {
                    self.start_progress_timer();
                }
                self.notify_playback_change();
            }
            Err(error) => {
                warn!(%error, "Could not seek playback");
                self.status.set_text(&error);
            }
        }
    }

    fn seek_relative(self: &Rc<Self>, delta_seconds: f64) {
        self.preview_queue.borrow_mut().clear();
        let (current_secs, duration_secs) = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let duration = session
                .duration()
                .filter(|&d| d > gst::ClockTime::ZERO)
                .or_else(|| self.known_duration.get());
            let Some(duration) = duration else {
                return;
            };
            self.known_duration.set(Some(duration));

            let current = session
                .position()
                .or_else(|| self.last_known_position.get())
                .unwrap_or(gst::ClockTime::ZERO);
            (
                current.nseconds() as f64 / 1_000_000_000.0,
                duration.nseconds() as f64 / 1_000_000_000.0,
            )
        };

        let target_secs = compute_relative_seek_seconds(current_secs, duration_secs, delta_seconds);
        self.seek_to_seconds(target_secs);
    }

    fn set_volume(&self, volume: f64) {
        let clamped = clamp_volume(volume);
        self.volume.set(clamped);
        self.volume_scale.set_value(clamped);
        if let Some(session) = self.session.borrow().as_ref() {
            session.set_volume(ui_volume_to_linear(clamped));
        }
        if clamped > 0.0 && self.muted.get() {
            self.set_muted(false);
        }
    }

    fn adjust_volume(&self, delta: f64) {
        self.set_volume(self.volume.get() + delta);
    }

    fn toggle_mute(&self) {
        let next_muted = !self.muted.get();
        if !next_muted && self.volume.get() == 0.0 {
            self.set_volume(DEFAULT_UNMUTE_VOLUME);
        }
        self.set_muted(next_muted);
    }

    fn set_muted(&self, muted: bool) {
        self.muted.set(muted);
        let label = if muted { "Unmute" } else { "Mute" };
        self.mute_button.set_icon_name(if muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        });
        self.mute_button
            .set_tooltip_text(Some(&format!("{label} (M)")));
        self.mute_button
            .update_property(&[gtk::accessible::Property::Label(label)]);
        if muted {
            self.mute_button.add_css_class("is-muted");
        } else {
            self.mute_button.remove_css_class("is-muted");
        }
        if let Some(session) = self.session.borrow().as_ref() {
            session.set_muted(muted);
        }
    }
}

impl Drop for PlayerViewInner {
    fn drop(&mut self) {
        self.cancel_subtitle_request();
        self.stop_progress_timer();
    }
}

fn control_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn clamp_seek_seconds(seconds: f64, duration: gst::ClockTime) -> f64 {
    let max_seconds = duration.nseconds() as f64 / 1_000_000_000.0;
    if seconds.is_finite() {
        seconds.clamp(0.0, max_seconds)
    } else {
        0.0
    }
}

fn clamp_volume(volume: f64) -> f64 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Maps UI volume `v` (`0.0..=1.0`) to playbin's linear amplitude with a cubic
/// curve (`v^3`) per AGENTS.md §5.2 for perceptually smooth loudness steps.
fn ui_volume_to_linear(volume: f64) -> f64 {
    let clamped = clamp_volume(volume);
    clamped * clamped * clamped
}

fn compute_relative_seek_seconds(current_secs: f64, duration_secs: f64, delta_seconds: f64) -> f64 {
    let max_secs = if duration_secs.is_finite() && duration_secs > 0.0 {
        duration_secs
    } else {
        0.0
    };
    let current = if current_secs.is_finite() {
        current_secs.clamp(0.0, max_secs)
    } else {
        0.0
    };
    let delta = if delta_seconds.is_finite() {
        delta_seconds
    } else {
        0.0
    };
    (current + delta).clamp(0.0, max_secs)
}

fn format_seconds(total_seconds: u64) -> String {
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes}:{seconds:02}")
}

fn format_progress(position: Option<gst::ClockTime>, duration: Option<gst::ClockTime>) -> String {
    match duration {
        Some(duration) if duration > gst::ClockTime::ZERO => {
            let duration_secs = duration.seconds();
            let position_secs = position.map_or(0, |pos| pos.seconds().min(duration_secs));
            format!(
                "{} / {}",
                format_seconds(position_secs),
                format_seconds(duration_secs)
            )
        }
        _ => {
            let position_text = position
                .map(|pos| format_seconds(pos.seconds()))
                .unwrap_or_else(|| "0:00".to_string());
            format!("{position_text} / --:--")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_seek_seconds, clamp_volume, compute_relative_seek_seconds, format_progress,
        format_seconds, ui_volume_to_linear, DEFAULT_VOLUME,
    };
    use gstreamer as gst;

    #[test]
    #[ignore = "Requires an isolated GTK display"]
    fn track_widgets_are_released_on_rebuild() {
        use gtk::prelude::*;
        gtk::init().unwrap();
        let view = super::PlayerView::new(&gtk::Label::new(None));
        let tracks = [true, false].map(|active| super::MediaTrack {
            index: i32::from(!active),
            label: "Track".into(),
            active,
        });
        for _ in 0..10 {
            view.inner.populate_tracks(&tracks, &tracks);
            let mut buttons = Vec::new();
            let mut next = view.inner.tracks_box.first_child();
            while let Some(child) = next {
                next = child.next_sibling();
                if let Ok(button) = child.downcast::<gtk::CheckButton>() {
                    buttons.push(button.downgrade());
                    if button.is_active() {
                        button.set_active(false);
                    }
                }
            }
            assert_eq!(buttons.len(), 5);
            view.inner.clear_tracks();
            assert!(buttons.iter().all(|b| b.upgrade().is_none()));
            while gtk::glib::MainContext::default().iteration(false) {}
        }
    }

    #[test]
    fn formats_timestamps_as_minutes_and_padded_seconds() {
        assert_eq!(format_seconds(0), "0:00");
        assert_eq!(format_seconds(9), "0:09");
        assert_eq!(format_seconds(75), "1:15");
        assert_eq!(format_seconds(3723), "62:03");
    }

    #[test]
    fn formats_known_and_unknown_progress_cleanly() {
        let pos = Some(gst::ClockTime::from_seconds(65));
        let dur = Some(gst::ClockTime::from_seconds(180));
        assert_eq!(format_progress(pos, dur), "1:05 / 3:00");
        assert_eq!(format_progress(None, dur), "0:00 / 3:00");
        assert_eq!(format_progress(pos, None), "1:05 / --:--");
        assert_eq!(format_progress(None, None), "0:00 / --:--");
    }

    #[test]
    fn clamps_reported_position_to_duration() {
        let pos = Some(gst::ClockTime::from_seconds(200));
        let dur = Some(gst::ClockTime::from_seconds(180));
        assert_eq!(format_progress(pos, dur), "3:00 / 3:00");
    }

    #[test]
    fn clamps_seek_seconds_safely() {
        let dur = gst::ClockTime::from_seconds(120);
        assert_eq!(clamp_seek_seconds(45.5, dur), 45.5);
        assert_eq!(clamp_seek_seconds(-5.0, dur), 0.0);
        assert_eq!(clamp_seek_seconds(999.0, dur), 120.0);
        assert_eq!(clamp_seek_seconds(f64::NAN, dur), 0.0);
    }

    #[test]
    fn clamps_relative_seek_within_stream_bounds() {
        assert_eq!(compute_relative_seek_seconds(15.0, 60.0, 10.0), 25.0);
        assert_eq!(compute_relative_seek_seconds(55.0, 60.0, 10.0), 60.0);
        assert_eq!(compute_relative_seek_seconds(4.0, 60.0, -10.0), 0.0);
        assert_eq!(compute_relative_seek_seconds(10.0, 0.0, 10.0), 0.0);
    }

    #[test]
    fn clamps_volume_values_safely() {
        assert_eq!(clamp_volume(0.65), 0.65);
        assert_eq!(clamp_volume(1.5), 1.0);
        assert_eq!(clamp_volume(-0.2), 0.0);
        assert_eq!(clamp_volume(f64::NAN), 0.0);
    }

    #[test]
    fn maps_ui_volume_with_cubic_curve() {
        assert_eq!(ui_volume_to_linear(0.0), 0.0);
        assert!((ui_volume_to_linear(0.5) - 0.125).abs() < 1e-6);
        assert!((DEFAULT_VOLUME - 0.7).abs() < 1e-6);
        assert!((ui_volume_to_linear(DEFAULT_VOLUME) - 0.343).abs() < 1e-6);
        assert_eq!(ui_volume_to_linear(1.0), 1.0);
        assert_eq!(ui_volume_to_linear(1.5), 1.0);
        assert_eq!(ui_volume_to_linear(-0.3), 0.0);
        assert_eq!(ui_volume_to_linear(f64::NAN), 0.0);
    }
}
