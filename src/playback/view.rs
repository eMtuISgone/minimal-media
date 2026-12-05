//! Playback view widgets and user controls.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib::SourceId;
use gtk::prelude::*;
use gtk::{Button, Label, Orientation, Scale};
use gstreamer as gst;
use tracing::warn;

use super::session::{PlaybackSession, PlaybackStopReason};
use crate::library::{MediaItem, MediaKind};

const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const UNKNOWN_PROGRESS_TEXT: &str = "0:00 / --:--";

struct PlayerViewInner {
    stack: gtk::Stack,
    picture: gtk::Picture,
    status: Label,
    controls: gtk::Box,
    play_pause_button: Button,
    stop_button: Button,
    seek_scale: Scale,
    time_label: Label,
    session: RefCell<Option<PlaybackSession>>,
    poll_source: RefCell<Option<SourceId>>,
}

/// Owns the playback stack page, video picture, status label, bottom control
/// bar, and active [`PlaybackSession`].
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
        let status = Label::new(Some("Open an audio or video file to test playback."));
        status.set_halign(gtk::Align::Center);
        status.set_wrap(true);
        playback_page.append(&picture);
        playback_page.append(&status);
        stack.add_named(&playback_page, Some("playback"));

        let controls = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        controls.add_css_class("playback-controls");

        let play_pause_button = control_button("Pause", "Pause or resume playback (Space)");
        let stop_button = control_button("Stop", "Stop playback and release its pipeline");

        let seek_scale = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 1.0);
        seek_scale.set_hexpand(true);
        seek_scale.set_draw_value(false);
        seek_scale.set_increments(1.0, 5.0);
        seek_scale.set_sensitive(false);

        let time_label = Label::new(Some(UNKNOWN_PROGRESS_TEXT));
        time_label.add_css_class("playback-time");

        controls.append(&play_pause_button);
        controls.append(&stop_button);
        controls.append(&seek_scale);
        controls.append(&time_label);
        controls.set_visible(false);

        let inner = Rc::new(PlayerViewInner {
            stack,
            picture,
            status,
            controls,
            play_pause_button,
            stop_button,
            seek_scale,
            time_label,
            session: RefCell::new(None),
            poll_source: RefCell::new(None),
        });

        let weak = Rc::downgrade(&inner);
        inner.play_pause_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.toggle_play_pause();
            }
        });

        let weak = Rc::downgrade(&inner);
        inner.stop_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.stop();
                inner.status.set_text("Stopped");
            }
        });

        let weak = Rc::downgrade(&inner);
        inner.seek_scale.connect_change_value(move |_scale, _scroll, value| {
            if let Some(inner) = weak.upgrade() {
                inner.seek_to_seconds(value);
            }
            gtk::glib::Propagation::Proceed
        });

        Self { inner }
    }

    pub fn stack_widget(&self) -> &gtk::Stack {
        &self.inner.stack
    }

    pub fn controls_widget(&self) -> &gtk::Box {
        &self.inner.controls
    }

    pub fn show_image(&self) {
        self.inner.stack.set_visible_child_name("image");
        self.inner.controls.set_visible(false);
    }

    pub fn open(&self, item: &MediaItem) {
        self.inner.open(item);
    }

    pub fn toggle_play_pause(&self) {
        self.inner.toggle_play_pause();
    }

    pub fn stop(&self) {
        self.inner.stop();
    }
}

impl PlayerViewInner {
    fn open(self: &Rc<Self>, item: &MediaItem) {
        self.stop();
        self.stack.set_visible_child_name("playback");
        self.controls.set_visible(true);
        self.play_pause_button.set_label("Pause");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(true);
        self.reset_seek_bar();

        self.picture.set_visible(item.kind == MediaKind::Video);
        self.status.set_text(match item.kind {
            MediaKind::Audio => "Starting audio playback…",
            MediaKind::Video => "Starting video playback…",
            MediaKind::Image => "",
        });

        let weak = Rc::downgrade(self);
        match PlaybackSession::open(
            &item.path,
            item.kind,
            &self.picture,
            &self.status,
            move |reason| {
                if let Some(inner) = weak.upgrade() {
                    inner.handle_bus_stopped(reason);
                }
            },
        ) {
            Ok(session) => {
                *self.session.borrow_mut() = Some(session);
                self.sync_progress();
                self.start_progress_timer();
            }
            Err(error) => {
                warn!(path = %item.path.display(), %error, "Could not start media playback");
                self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
                self.status.set_text(&error);
                self.play_pause_button.set_sensitive(false);
                self.stop_button.set_sensitive(false);
                self.reset_seek_bar();
            }
        }
    }

    fn toggle_play_pause(self: &Rc<Self>) {
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map(PlaybackSession::toggle_play_pause);

        match result {
            Some(Ok(playing)) => {
                self.play_pause_button
                    .set_label(if playing { "Pause" } else { "Play" });
                if playing {
                    self.sync_progress();
                    self.start_progress_timer();
                } else {
                    self.stop_progress_timer();
                }
            }
            Some(Err(error)) => {
                warn!(%error, "Could not toggle playback");
                self.status.set_text(&error);
            }
            None => {}
        }
    }

    fn stop(&self) {
        self.stop_progress_timer();
        let was_active = self.session.borrow_mut().take().is_some();
        self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
        self.play_pause_button.set_label("Play");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(was_active);
        self.reset_seek_bar();
        if was_active {
            self.status.set_text("Stopped");
        }
    }

    fn handle_bus_stopped(&self, reason: PlaybackStopReason) {
        self.stop_progress_timer();
        self.play_pause_button.set_label("Play");
        match reason {
            PlaybackStopReason::Eos => self.sync_progress_to_end(),
            PlaybackStopReason::Error => self.reset_seek_bar(),
        }
    }

    fn reset_seek_bar(&self) {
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
        let is_playing = self
            .session
            .borrow()
            .as_ref()
            .is_some_and(PlaybackSession::is_playing);
        if !is_playing {
            return false;
        }
        self.sync_progress();
        true
    }

    fn sync_progress(&self) {
        let (position, duration) = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                self.reset_seek_bar();
                return;
            };
            (session.position(), session.duration())
        };

        self.apply_progress(position, duration);
    }

    fn sync_progress_to_end(&self) {
        let duration = self
            .session
            .borrow()
            .as_ref()
            .and_then(PlaybackSession::duration);
        self.apply_progress(duration, duration);
    }

    fn apply_progress(&self, position: Option<gst::ClockTime>, duration: Option<gst::ClockTime>) {
        match duration {
            Some(duration) if duration > gst::ClockTime::ZERO => {
                let duration_secs = duration.nseconds() as f64 / 1_000_000_000.0;
                let position_secs = position.map_or(0.0, |pos| {
                    (pos.nseconds() as f64 / 1_000_000_000.0).clamp(0.0, duration_secs)
                });
                self.seek_scale.set_range(0.0, duration_secs);
                self.seek_scale.set_value(position_secs);
                self.seek_scale.set_sensitive(true);
            }
            _ => {
                self.seek_scale.set_sensitive(false);
                self.seek_scale.set_range(0.0, 1.0);
                self.seek_scale.set_value(0.0);
            }
        }
        self.time_label
            .set_text(&format_progress(position, duration));
    }

    fn seek_to_seconds(&self, seconds: f64) {
        let seek_result = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let Some(duration) = session.duration() else {
                return;
            };
            if duration == gst::ClockTime::ZERO {
                return;
            }
            let max_seconds = duration.nseconds() as f64 / 1_000_000_000.0;
            let clamped = if seconds.is_finite() {
                seconds.clamp(0.0, max_seconds)
            } else {
                0.0
            };
            let target = gst::ClockTime::from_nseconds((clamped * 1_000_000_000.0) as u64);
            match session.seek(target) {
                Ok(()) => Ok((target, duration)),
                Err(error) => Err(error),
            }
        };

        match seek_result {
            Ok((target, duration)) => {
                self.time_label
                    .set_text(&format_progress(Some(target), Some(duration)));
            }
            Err(error) => {
                warn!(%error, "Could not seek playback");
                self.status.set_text(&error);
            }
        }
    }
}

impl Drop for PlayerViewInner {
    fn drop(&mut self) {
        self.stop_progress_timer();
    }
}

fn control_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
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
    use super::{format_progress, format_seconds};
    use gstreamer as gst;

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
}
