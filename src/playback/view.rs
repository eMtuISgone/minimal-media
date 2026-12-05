//! Playback view widgets and user controls.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{Button, Label, Orientation};
use tracing::warn;

use super::session::PlaybackSession;
use crate::library::{MediaItem, MediaKind};

struct PlayerViewInner {
    stack: gtk::Stack,
    picture: gtk::Picture,
    status: Label,
    controls: gtk::Box,
    play_pause_button: Button,
    stop_button: Button,
    session: RefCell<Option<PlaybackSession>>,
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
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        let play_pause_button = control_button("Pause", "Pause or resume playback");
        let stop_button = control_button("Stop", "Stop playback and release its pipeline");
        controls.append(&play_pause_button);
        controls.append(&stop_button);
        controls.set_visible(false);

        let inner = Rc::new(PlayerViewInner {
            stack,
            picture,
            status,
            controls,
            play_pause_button,
            stop_button,
            session: RefCell::new(None),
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
    fn open(&self, item: &MediaItem) {
        self.stop();
        self.stack.set_visible_child_name("playback");
        self.controls.set_visible(true);
        self.play_pause_button.set_label("Pause");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(true);

        self.picture.set_visible(item.kind == MediaKind::Video);
        self.status.set_text(match item.kind {
            MediaKind::Audio => "Starting audio playback…",
            MediaKind::Video => "Starting video playback…",
            MediaKind::Image => "",
        });

        let play_button = self.play_pause_button.clone();
        match PlaybackSession::open(
            &item.path,
            item.kind,
            &self.picture,
            &self.status,
            move || play_button.set_label("Play"),
        ) {
            Ok(session) => *self.session.borrow_mut() = Some(session),
            Err(error) => {
                warn!(path = %item.path.display(), %error, "Could not start media playback");
                self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
                self.status.set_text(&error);
                self.play_pause_button.set_sensitive(false);
                self.stop_button.set_sensitive(false);
            }
        }
    }

    fn toggle_play_pause(&self) {
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map(PlaybackSession::toggle_play_pause);

        match result {
            Some(Ok(playing)) => self
                .play_pause_button
                .set_label(if playing { "Pause" } else { "Play" }),
            Some(Err(error)) => {
                warn!(%error, "Could not toggle playback");
                self.status.set_text(&error);
            }
            None => {}
        }
    }

    fn stop(&self) {
        let was_active = self.session.borrow_mut().take().is_some();
        self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
        self.play_pause_button.set_label("Play");
        self.play_pause_button.set_sensitive(true);
        self.stop_button.set_sensitive(was_active);
        if was_active {
            self.status.set_text("Stopped");
        }
    }
}

fn control_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}
