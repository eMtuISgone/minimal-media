//! Interactive audio & video trim panel with Cairo timeline/waveform,
//! left/right-click start/end handles, live playback scrubbing, segment
//! preview, mode selection, and safe export.

use crate::library::FileVersion;
use std::cell::{Cell, RefCell};
#[cfg(windows)]
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::cairo::Context;
use gtk::gio;
use gtk::glib::SourceId;
use gtk::prelude::*;
use gtk::{
    AlertDialog, Button, DrawingArea, FileDialog, GestureDrag, Label, Orientation, ProgressBar,
    ToggleButton,
};
use tracing::warn;

use super::export::{
    probe_audio_export_capabilities, ExportJob, ExportRequest, FormatExportCapabilities,
};
use super::model::{
    default_output_path, format_timestamp_tenths, validate_export_extension, Selection, TrimMode,
    TrimRange,
};
use super::video_export::probe_video_export_capabilities;
use super::waveform::{WaveformData, WaveformJob, DEFAULT_WAVEFORM_BUCKETS};
use crate::app::icons::Icon;
use crate::library::MediaKind;
use crate::playback::PlayerView;

const JOB_POLL_INTERVAL: Duration = Duration::from_millis(50);
const PLAYHEAD_POLL_INTERVAL: Duration = Duration::from_millis(80);
const TRIM_SCRUB_SEEK_INTERVAL: Duration = Duration::from_millis(100);
const TIMELINE_PADDING_X: f64 = 8.0;
const AUDIO_TIMELINE_HEIGHT: i32 = 96;
const VIDEO_TIMELINE_HEIGHT: i32 = 64;

type ExportedCallback = Box<dyn Fn(&Path)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragHandle {
    Start,
    End,
}

struct TrimPanelInner {
    root: gtk::Box,
    title_label: Label,
    range_label: Label,
    waveform_area: DrawingArea,
    preview_button: Button,
    reset_button: Button,
    fast_mode_button: ToggleButton,
    accurate_mode_button: ToggleButton,
    mode_note_label: Label,
    export_button: Button,
    cancel_export_button: Button,
    progress_bar: ProgressBar,
    status_label: Label,
    player: PlayerView,
    on_exported: RefCell<Option<ExportedCallback>>,
    open: Cell<bool>,
    chrome_allowed: Cell<bool>,
    source_path: RefCell<Option<PathBuf>>,
    source_kind: Cell<MediaKind>,
    selection: RefCell<Selection>,
    add: Button,
    remove: Button,
    invert: Button,
    capabilities: RefCell<Option<FormatExportCapabilities>>,
    selected_mode: Cell<TrimMode>,
    waveform: RefCell<Option<WaveformData>>,
    waveform_job: RefCell<Option<WaveformJob>>,
    export_job: RefCell<Option<ExportJob>>,
    dialog: crate::app::DialogState,
    after_export: RefCell<Option<Box<dyn FnOnce()>>>,
    #[cfg(windows)]
    reopen_source: Cell<Option<(bool, Option<u64>)>>,
    job_poll_source: RefCell<Option<SourceId>>,
    playhead_poll_source: RefCell<Option<SourceId>>,
    active_handle: Cell<Option<DragHandle>>,
    drag_start_x: Cell<f64>,
    last_scrub_seek: Cell<Option<Instant>>,
}

/// Collapsible trim panel mounted above the bottom playback controls.
#[derive(Clone)]
pub struct TrimPanel {
    inner: Rc<TrimPanelInner>,
}

impl TrimPanel {
    pub fn new(player: PlayerView) -> Self {
        let root = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .hexpand(true)
            .build();
        root.add_css_class("trim-panel");
        root.set_visible(false);

        let header_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .hexpand(true)
            .build();
        let title_label = Label::new(Some("Trim Media"));
        title_label.add_css_class("trim-title");
        title_label.set_halign(gtk::Align::Start);

        let range_label = Label::new(Some("0:00.0 — 0:00.0"));
        range_label.add_css_class("trim-range-label");
        range_label.set_hexpand(true);
        range_label.set_halign(gtk::Align::Center);

        let close_button = Icon::Close.button("Close", "Close trim editor (Esc)");
        let add = Icon::Add.button(
            "Add range",
            "Add a range in a free gap. Shorten a range first to make space.",
        );
        let remove = Icon::Remove.button("Remove range", "Remove active range");
        let invert = Icon::Invert.button(
            "Invert Selection",
            "Invert Selection · Keep the gaps instead of the selected ranges",
        );
        header_row.append(&title_label);
        header_row.append(&range_label);
        for button in [&add, &remove, &invert] {
            header_row.append(button);
        }
        header_row.append(&close_button);

        let waveform_area = DrawingArea::new();
        waveform_area.set_hexpand(true);
        waveform_area.set_content_height(AUDIO_TIMELINE_HEIGHT);
        waveform_area.set_tooltip_text(Some(
            "Left: start • Right: end • Click a different range to select it",
        ));
        waveform_area.add_css_class("trim-waveform");

        let action_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        let preview_button = flat_button("Preview Selection", "Play all kept ranges in order");
        let reset_button = flat_button("Reset", "Reset trim handles to full duration");

        let fast_mode_button = ToggleButton::with_label("Fast Cut");
        fast_mode_button.add_css_class("flat");
        let accurate_mode_button = ToggleButton::with_label("Accurate Cut");
        accurate_mode_button.add_css_class("flat");
        accurate_mode_button.set_group(Some(&fast_mode_button));

        let spacer = gtk::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let export_button = Button::with_label("Export…");
        export_button.set_tooltip_text(Some("Save trimmed media to a new file"));
        let cancel_export_button = flat_button("Cancel", "Cancel running export");
        cancel_export_button.set_visible(false);

        action_row.append(&preview_button);
        action_row.append(&reset_button);
        action_row.append(&fast_mode_button);
        action_row.append(&accurate_mode_button);
        action_row.append(&spacer);
        action_row.append(&cancel_export_button);
        action_row.append(&export_button);

        let progress_bar = ProgressBar::new();
        progress_bar.set_hexpand(true);
        progress_bar.set_show_text(true);
        progress_bar.set_visible(false);

        let footer_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .hexpand(true)
            .build();
        let mode_note_label = Label::new(None);
        mode_note_label.add_css_class("trim-mode-note");
        mode_note_label.set_halign(gtk::Align::Start);
        mode_note_label.set_hexpand(true);
        mode_note_label.set_wrap(true);

        let status_label = Label::new(None);
        status_label.add_css_class("trim-status");
        status_label.set_halign(gtk::Align::End);
        status_label.set_wrap(true);
        status_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        status_label.set_max_width_chars(60);

        footer_row.append(&mode_note_label);
        footer_row.append(&status_label);

        root.append(&header_row);
        root.append(&waveform_area);
        root.append(&action_row);
        root.append(&progress_bar);
        root.append(&footer_row);

        let inner = Rc::new(TrimPanelInner {
            root,
            title_label,
            range_label,
            waveform_area,
            preview_button,
            reset_button,
            fast_mode_button,
            accurate_mode_button,
            mode_note_label,
            export_button,
            cancel_export_button,
            progress_bar,
            status_label,
            player,
            on_exported: RefCell::new(None),
            open: Cell::new(false),
            chrome_allowed: Cell::new(true),
            source_path: RefCell::new(None),
            source_kind: Cell::new(MediaKind::Audio),
            selection: RefCell::default(),
            add,
            remove,
            invert,
            capabilities: RefCell::new(None),
            selected_mode: Cell::new(TrimMode::AccurateCut),
            waveform: RefCell::new(None),
            waveform_job: RefCell::new(None),
            export_job: RefCell::new(None),
            dialog: Default::default(),
            after_export: RefCell::new(None),
            #[cfg(windows)]
            reopen_source: Cell::new(None),
            job_poll_source: RefCell::new(None),
            playhead_poll_source: RefCell::new(None),
            active_handle: Cell::new(None),
            drag_start_x: Cell::new(0.0),
            last_scrub_seek: Cell::new(None),
        });

        inner.install_signals(&close_button);
        Self { inner }
    }

    pub fn set_on_exported(&self, callback: impl Fn(&Path) + 'static) {
        *self.inner.on_exported.borrow_mut() = Some(Box::new(callback));
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub fn is_open(&self) -> bool {
        self.inner.open.get()
    }

    pub(crate) fn dialog_active(&self) -> bool {
        self.inner.dialog.active()
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.inner.active_handle.get().is_some()
    }
    pub fn is_exporting(&self) -> bool {
        self.inner.export_job.borrow().is_some()
    }

    pub(crate) fn request_close(&self, window: bool) {
        self.inner.request_close(window);
    }

    pub(crate) fn confirm_switch(&self, action: impl FnOnce() + 'static) {
        self.inner
            .confirm_cancel("Switching media", "Cancel Export and Switch", action);
    }

    pub fn set_chrome_visible(&self, visible: bool) {
        self.inner.chrome_allowed.set(visible);
        self.inner.update_visibility();
        if visible && self.inner.open.get() {
            self.inner.waveform_area.queue_draw();
            if self.inner.player.is_playing() {
                self.inner.ensure_playhead_timer();
            }
        }
    }

    /// Opens the trim editor for an audio or video file.
    ///
    /// Audio files extract a streaming Cairo waveform; both audio and video
    /// seek the playback stream live as trim handles are moved.
    pub fn open(&self, path: PathBuf, kind: MediaKind) {
        self.inner.open(path, kind);
    }

    /// Closes the trim editor, cancelling any active waveform/export worker
    /// and removing all timers so idle CPU returns to 0%.
    pub fn close(&self) {
        self.inner.close();
    }
}

impl TrimPanelInner {
    fn update_visibility(&self) {
        self.root
            .set_visible(self.open.get() && self.chrome_allowed.get());
    }

    fn install_signals(self: &Rc<Self>, close_button: &Button) {
        type Action = fn(&mut Selection);
        let actions: [(&Button, Action); 3] = [
            (&self.add, Selection::add),
            (&self.remove, Selection::remove),
            (&self.invert, Selection::invert),
        ];
        for (button, action) in actions {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.player.pause_if_playing();
                    action(&mut inner.selection.borrow_mut());
                    inner.refresh_range_labels_and_controls();
                    inner.waveform_area.queue_draw();
                }
            });
        }
        let weak_player = Rc::downgrade(self);
        self.player.set_on_playback_change(move || {
            if let Some(inner) = weak_player.upgrade() {
                inner.on_playback_changed();
            }
        });

        let weak = Rc::downgrade(self);
        close_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.request_close(false);
            }
        });

        let weak = Rc::downgrade(self);
        self.preview_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.preview_selection();
            }
        });

        let weak = Rc::downgrade(self);
        self.reset_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.reset_range();
            }
        });

        let weak = Rc::downgrade(self);
        self.fast_mode_button.connect_toggled(move |button| {
            if button.is_active() {
                if let Some(inner) = weak.upgrade() {
                    inner.select_mode(TrimMode::FastCut);
                }
            }
        });

        let weak = Rc::downgrade(self);
        self.accurate_mode_button.connect_toggled(move |button| {
            if button.is_active() {
                if let Some(inner) = weak.upgrade() {
                    inner.select_mode(TrimMode::AccurateCut);
                }
            }
        });

        let weak = Rc::downgrade(self);
        self.export_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.open_export_dialog();
            }
        });

        let weak = Rc::downgrade(self);
        self.cancel_export_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.cancel_export();
            }
        });

        let weak = Rc::downgrade(self);
        self.waveform_area
            .set_draw_func(move |_area, context, width, height| {
                if let Some(inner) = weak.upgrade() {
                    inner.draw_timeline(context, width, height);
                }
            });

        // Listen to all mouse buttons so left-click controls the Start handle
        // and right-click controls the End handle directly.
        let drag = GestureDrag::new();
        drag.set_button(0);
        let weak_begin = Rc::downgrade(self);
        drag.connect_drag_begin(move |gesture, start_x, _start_y| {
            if let Some(inner) = weak_begin.upgrade() {
                inner.begin_handle_drag(gesture.current_button(), start_x);
            }
        });
        let weak_update = Rc::downgrade(self);
        drag.connect_drag_update(move |_gesture, offset_x, _offset_y| {
            if let Some(inner) = weak_update.upgrade() {
                inner.update_handle_drag(offset_x);
            }
        });
        let weak_end = Rc::downgrade(self);
        drag.connect_drag_end(move |_gesture, offset_x, _offset_y| {
            if let Some(inner) = weak_end.upgrade() {
                inner.end_handle_drag(offset_x);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(inner) = weak.upgrade() {
                inner.cancel_drag();
            }
        });
        let weak = Rc::downgrade(self);
        self.waveform_area.connect_unmap(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.cancel_drag();
            }
        });
        self.waveform_area.add_controller(drag);
    }

    fn on_playback_changed(self: &Rc<Self>) {
        if !self.open.get() {
            return;
        }
        if let Some(duration) = self.player.duration_ns() {
            let old = self.selection.borrow().duration;
            if old != Some(duration) {
                if self.selection.borrow_mut().update_duration(duration) {
                    self.status_label
                        .set_text("Duration changed. Check the adjusted ranges before exporting.");
                }
                self.refresh_range_labels_and_controls();
            }
        }
        if !self.root.is_visible() {
            return;
        }
        self.waveform_area.queue_draw();
        if self.player.is_playing() {
            self.ensure_playhead_timer();
        }
    }

    fn open(self: &Rc<Self>, media_path: PathBuf, kind: MediaKind) {
        self.stop_jobs_and_timers();
        self.selection.borrow_mut().reset(None);
        self.player.clear_preview_queue();
        self.source_kind.set(kind);
        self.last_scrub_seek.set(None);

        let caps = match kind {
            MediaKind::Video => probe_video_export_capabilities(&media_path),
            MediaKind::Audio | MediaKind::Image => probe_audio_export_capabilities(&media_path),
        };
        let title_prefix = match kind {
            MediaKind::Video => "Trim Video",
            MediaKind::Audio | MediaKind::Image => "Trim Audio",
        };
        self.title_label
            .set_text(&format!("{title_prefix} ({})", caps.format_label));
        self.waveform_area.set_content_height(match kind {
            MediaKind::Video => VIDEO_TIMELINE_HEIGHT,
            MediaKind::Audio | MediaKind::Image => AUDIO_TIMELINE_HEIGHT,
        });

        self.fast_mode_button.set_sensitive(caps.fast_cut.supported);
        self.fast_mode_button
            .set_tooltip_text(Some(&caps.fast_cut.reason));
        self.accurate_mode_button
            .set_sensitive(caps.accurate_cut.supported);
        self.accurate_mode_button
            .set_tooltip_text(Some(&caps.accurate_cut.reason));

        let initial_mode = if caps.fast_cut.supported {
            TrimMode::FastCut
        } else {
            TrimMode::AccurateCut
        };
        self.selected_mode.set(initial_mode);
        self.fast_mode_button
            .set_active(initial_mode == TrimMode::FastCut);
        self.accurate_mode_button
            .set_active(initial_mode == TrimMode::AccurateCut);
        self.mode_note_label
            .set_text(&caps.for_mode(initial_mode).reason);

        *self.capabilities.borrow_mut() = Some(caps);
        *self.source_path.borrow_mut() = Some(media_path.clone());
        *self.waveform.borrow_mut() = None;

        let duration_ns = self.player.duration_ns();
        self.selection.borrow_mut().reset(duration_ns);
        self.refresh_range_labels_and_controls();

        self.progress_bar.set_visible(false);
        self.cancel_export_button.set_visible(false);
        self.open.set(true);
        self.update_visibility();
        self.waveform_area.queue_draw();

        if kind == MediaKind::Audio {
            self.status_label.set_text("Extracting waveform…");
            match WaveformJob::start(media_path, DEFAULT_WAVEFORM_BUCKETS, duration_ns) {
                Ok(job) => {
                    *self.waveform_job.borrow_mut() = Some(job);
                    self.ensure_job_poll_timer();
                }
                Err(error) => {
                    warn!(%error, "Could not start waveform extraction");
                    self.status_label.set_text(&error);
                }
            }
        } else {
            self.status_label
                .set_text("Left-click/drag sets start, right-click/drag sets end.");
        }

        if self.player.is_playing() && self.root.is_visible() {
            self.ensure_playhead_timer();
        }
    }

    fn request_close(self: &Rc<Self>, window: bool) {
        let weak = Rc::downgrade(self);
        self.confirm_cancel("Closing", "Cancel Export and Close", move || {
            let Some(inner) = weak.upgrade() else { return };
            if window {
                if let Some(parent) = inner.root.root().and_downcast::<gtk::Window>() {
                    parent.close();
                }
            } else {
                inner.player.finish_preview();
                inner.close();
            }
        });
    }

    fn confirm_cancel(
        self: &Rc<Self>,
        operation: &str,
        button: &str,
        action: impl FnOnce() + 'static,
    ) {
        if self.dialog.active() || self.after_export.borrow().is_some() {
            return;
        }
        if self.export_job.borrow().is_none() {
            action();
            return;
        }
        let Some(parent) = self.root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = AlertDialog::builder()
            .message("Export in progress")
            .detail(format!("{operation} will request cancellation. If the file is already being published, the save will finish first."))
            .modal(true)
            .cancel_button(0)
            .default_button(0)
            .build();
        dialog.set_buttons(&["Keep Exporting", button]);
        let Some(guard) = self.dialog.begin() else {
            return;
        };
        let weak = Rc::downgrade(self);
        dialog.choose(Some(&parent), None::<&gio::Cancellable>, move |choice| {
            let Some(inner) = weak.upgrade() else { return };
            drop(guard);
            if matches!(choice, Ok(1)) {
                if inner.export_job.borrow().is_some() {
                    inner.after_export.replace(Some(Box::new(action)));
                    inner.cancel_export();
                } else {
                    // Finished while the user was reading the question.
                    action();
                }
            }
        });
    }

    fn close(&self) {
        self.after_export.take();
        #[cfg(windows)]
        self.reopen_source.set(None);
        self.stop_jobs_and_timers();
        self.open.set(false);
        *self.source_path.borrow_mut() = None;
        *self.waveform.borrow_mut() = None;
        *self.capabilities.borrow_mut() = None;
        self.player.clear_preview_queue();
        self.selection.borrow_mut().reset(None);
        self.cancel_drag();
        self.last_scrub_seek.set(None);
        self.progress_bar.set_visible(false);
        self.cancel_export_button.set_visible(false);
        self.status_label.set_text("");
        self.update_visibility();
    }

    fn stop_jobs_and_timers(&self) {
        if let Some(job) = self.waveform_job.borrow_mut().take() {
            job.cancel();
        }
        if let Some(job) = self.export_job.borrow_mut().take() {
            job.cancel();
        }
        if let Some(source_id) = self.job_poll_source.borrow_mut().take() {
            source_id.remove();
        }
        if let Some(source_id) = self.playhead_poll_source.borrow_mut().take() {
            source_id.remove();
        }
    }

    fn select_mode(&self, mode: TrimMode) {
        self.selected_mode.set(mode);
        self.refresh_range_labels_and_controls();
    }

    fn reset_range(&self) {
        self.player.pause_if_playing();
        let duration = self.selection.borrow().duration;
        self.selection.borrow_mut().reset(duration);
        self.refresh_range_labels_and_controls();
        self.waveform_area.queue_draw();
    }

    fn preview_selection(self: &Rc<Self>) {
        // Playback may synchronously report a corrected duration and update the selection.
        let ranges: Vec<_> = self
            .selection
            .borrow()
            .ranges
            .iter()
            .map(|r| (r.start_ns(), r.end_ns()))
            .collect();
        self.player.preview_ranges(ranges.into_iter());
        self.ensure_playhead_timer();
    }

    fn refresh_range_labels_and_controls(&self) {
        let exporting = self.export_job.borrow().is_some();
        let selection = self.selection.borrow();
        let count = selection.ranges.len();
        let multi = count > 1;
        let total = selection.total();
        self.add
            .set_sensitive(!exporting && selection.next_gap().is_some());
        self.remove.set_sensitive(!exporting && multi);
        self.invert.set_sensitive(
            !exporting && selection.current().is_some_and(|r| total < r.duration_ns()),
        );
        if multi && self.selected_mode.get() == TrimMode::FastCut {
            self.accurate_mode_button.set_active(true);
        }
        if let Some(caps) = self.capabilities.borrow().as_ref() {
            self.fast_mode_button
                .set_sensitive(!exporting && !multi && caps.fast_cut.supported);
            self.accurate_mode_button
                .set_sensitive(!exporting && caps.accurate_cut.supported);
            let note = if multi && caps.accurate_cut.supported {
                "Multiple ranges use Accurate Cut."
            } else {
                &caps.for_mode(self.selected_mode.get()).reason
            };
            if self.source_kind.get() == MediaKind::Video {
                self.mode_note_label
                    .set_text(&format!("{note} Subtitles are omitted."));
            } else {
                self.mode_note_label.set_text(note);
            }
        }
        let mode_supported = self
            .capabilities
            .borrow()
            .as_ref()
            .is_some_and(|caps| caps.for_mode(self.selected_mode.get()).supported);

        match selection.current() {
            Some(range) => {
                self.range_label.set_text(&format!(
                    "{}/{}  {} — {}  ·  Total {}",
                    selection.active + 1,
                    count,
                    format_timestamp_tenths(range.start_ns()),
                    format_timestamp_tenths(range.end_ns()),
                    format_timestamp_tenths(total),
                ));
                self.preview_button.set_sensitive(!exporting);
                self.reset_button
                    .set_sensitive(!exporting && !range.is_full_duration());
                self.export_button
                    .set_sensitive(!exporting && mode_supported);
            }
            None => {
                let waiting_text = match self.source_kind.get() {
                    MediaKind::Video => "Waiting for video duration…",
                    MediaKind::Audio | MediaKind::Image => "Waiting for audio duration…",
                };
                let lost = selection.duration.is_some();
                self.range_label.set_text(if lost {
                    "Selection outside media. Reset to select the whole file."
                } else {
                    waiting_text
                });
                self.preview_button.set_sensitive(false);
                self.reset_button.set_sensitive(!exporting && lost);
                self.export_button.set_sensitive(false);
            }
        }
    }

    fn cancel_drag(&self) {
        if self.active_handle.take().is_some() {
            self.player.interaction_changed();
        }
    }

    fn begin_handle_drag(&self, button: u32, start_x: f64) {
        if self.selection.borrow().current().is_none() || self.export_job.borrow().is_some() {
            return;
        }
        let Some(handle) = handle_for_mouse_button(button) else {
            return;
        };
        self.cancel_drag();
        let mut selection = self.selection.borrow_mut();
        let fraction = x_to_fraction(start_x, f64::from(self.waveform_area.width().max(1)));
        if let Some(i) = selection
            .ranges
            .iter()
            .position(|r| fraction > r.start_fraction() && fraction < r.end_fraction())
        {
            if i != selection.active {
                selection.active = i;
                drop(selection);
                self.refresh_range_labels_and_controls();
                self.waveform_area.queue_draw();
                return;
            }
        }
        drop(selection);
        self.active_handle.set(Some(handle));
        self.player.interaction_changed();
        self.drag_start_x.set(start_x);
        self.player.pause_if_playing();
        if let Some(pos_ns) = self.apply_handle_x(handle, start_x) {
            self.maybe_scrub_preview(pos_ns, true);
        }
    }

    fn update_handle_drag(&self, offset_x: f64) {
        let Some(handle) = self.active_handle.get() else {
            return;
        };
        if let Some(pos_ns) = self.apply_handle_x(handle, self.drag_start_x.get() + offset_x) {
            self.maybe_scrub_preview(pos_ns, false);
        }
    }

    fn end_handle_drag(&self, offset_x: f64) {
        let Some(handle) = self.active_handle.take() else {
            return;
        };
        self.player.interaction_changed();
        if let Some(pos_ns) = self.apply_handle_x(handle, self.drag_start_x.get() + offset_x) {
            self.maybe_scrub_preview(pos_ns, true);
        }
    }

    fn apply_handle_x(&self, handle: DragHandle, x: f64) -> Option<u64> {
        let range = self.selection.borrow().current()?;
        let width = f64::from(self.waveform_area.width().max(1));
        let fraction = x_to_fraction(x, width);
        let position_ns = range.position_from_fraction(fraction);
        let applied_ns = self
            .selection
            .borrow_mut()
            .set_boundary(handle == DragHandle::Start, position_ns)?;
        self.refresh_range_labels_and_controls();
        self.waveform_area.queue_draw();
        Some(applied_ns)
    }

    fn maybe_scrub_preview(&self, position_ns: u64, force: bool) {
        let now = Instant::now();
        if !force
            && self
                .last_scrub_seek
                .get()
                .is_some_and(|prev| now.duration_since(prev) < TRIM_SCRUB_SEEK_INTERVAL)
        {
            return;
        }
        self.last_scrub_seek.set(Some(now));
        self.player.seek_to_ns(position_ns);
    }

    fn open_export_dialog(self: &Rc<Self>) {
        let Some(guard) = self.dialog.begin() else {
            return;
        };
        if self.export_job.borrow().is_some() {
            return;
        }
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        if self.selection.borrow().current().is_none() {
            return;
        }

        // Timing notifications may change the selection while either dialog is open.
        let approved = self.selection.borrow().ranges.clone();
        let default_path = default_output_path(&source);
        let default_name = default_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "trimmed.media".to_string());

        let dialog_title = match self.source_kind.get() {
            MediaKind::Video => "Export trimmed video",
            MediaKind::Audio | MediaKind::Image => "Export trimmed audio",
        };
        let dialog = FileDialog::builder()
            .title(dialog_title)
            .initial_name(&default_name)
            .build();
        if let Some(parent) = source.parent().filter(|p| !p.as_os_str().is_empty()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(parent)));
        }

        let parent_window = self
            .root
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok());
        let weak = Rc::downgrade(self);
        dialog.save(
            parent_window.as_ref(),
            None::<&gio::Cancellable>,
            move |result| {
                drop(guard);
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(file) => match file.path() {
                        Some(destination) => inner.confirm_and_start_export(destination, approved),
                        None => inner
                            .status_label
                            .set_text("Only local destination files are supported."),
                    },
                    Err(error) if crate::app::dialog_cancelled(&error) => {}
                    Err(error) => inner
                        .status_label
                        .set_text(&format!("Could not select an export file: {error}")),
                }
            },
        );
    }

    fn confirm_and_start_export(self: &Rc<Self>, destination: PathBuf, approved: Vec<TrimRange>) {
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        if let Err(error) = validate_export_extension(&source, &destination) {
            self.status_label.set_text(&error);
            return;
        }

        let (destination, expected) = match crate::library::checked_destination(&destination) {
            Ok(version) => version,
            Err(e) => {
                self.status_label.set_text(&e);
                return;
            }
        };
        let overwrite = expected.is_some();
        let video = self.source_kind.get() == MediaKind::Video;
        if overwrite || (video && self.player.has_subtitles()) {
            let Some(guard) = self.dialog.begin() else {
                return;
            };
            let mut detail = String::new();
            if overwrite {
                let name = destination
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                detail = format!("\"{name}\" already exists. Replacing it cannot be undone.");
            }
            if video {
                if overwrite {
                    detail.push_str("\n\n");
                }
                detail.push_str("Video and audio will be re-encoded. Quality may change. Subtitles will not be included. Keep the original if you need them.");
            }
            let alert = AlertDialog::builder()
                .message(if overwrite {
                    "Overwrite existing file?"
                } else {
                    "Export without subtitles?"
                })
                .detail(detail)
                .modal(true)
                .cancel_button(0)
                .default_button(0)
                .build();
            alert.set_buttons(&["Cancel", if overwrite { "Overwrite" } else { "Export" }]);

            let parent_window = self
                .root
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok());
            let weak = Rc::downgrade(self);
            alert.choose(
                parent_window.as_ref(),
                None::<&gio::Cancellable>,
                move |choice| {
                    drop(guard);
                    if matches!(choice, Ok(1)) {
                        if let Some(inner) = weak.upgrade() {
                            inner.start_export(destination, expected, approved);
                        }
                    }
                },
            );
        } else {
            self.start_export(destination, None, approved);
        }
    }

    fn start_export(
        self: &Rc<Self>,
        destination: PathBuf,
        expected: Option<FileVersion>,
        approved: Vec<TrimRange>,
    ) {
        if self.selection.borrow().ranges != approved {
            self.status_label
                .set_text("Duration changed. Review the selection and export again.");
            return;
        }
        let allow_overwrite = expected.is_some();
        let Some(version) = self.player.source_version() else {
            self.status_label
                .set_text("Cannot verify the source. Reopen the file.");
            return;
        };
        let files = super::pipeline::ExportFiles {
            source: version,
            destination: expected,
        };
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        let selection = self.selection.borrow();
        let Some(range) = selection.bounds() else {
            return;
        };
        let ranges = approved;
        drop(selection);
        #[cfg(windows)]
        let replacing_source = allow_overwrite
            && (source == destination
                || matches!((fs::canonicalize(&source), fs::canonicalize(&destination)), (Ok(a), Ok(b)) if a == b));
        #[cfg(windows)]
        if replacing_source && self.waveform_job.borrow().is_some() {
            self.status_label
                .set_text("Wait for the waveform to finish or save a new file.");
            return;
        }
        let request = ExportRequest {
            source,
            destination,
            range,
            mode: self.selected_mode.get(),
            allow_overwrite,
        };

        let kind = self.source_kind.get();
        #[cfg(windows)]
        if replacing_source {
            // A paused filesrc may still deny rename on Windows.
            self.reopen_source
                .set(Some((self.player.is_playing(), self.player.position_ns())));
            self.player.stop();
        }
        let job_result =
            ExportJob::start_selection(request, ranges, kind == MediaKind::Video, Some(files));
        match job_result {
            Ok(job) => {
                *self.export_job.borrow_mut() = Some(job);
                self.progress_bar.set_fraction(0.0);
                self.progress_bar.set_text(Some("Exporting… 0%"));
                self.progress_bar.set_visible(true);
                self.cancel_export_button.set_sensitive(true);
                self.cancel_export_button.set_visible(true);
                self.status_label.set_text(match kind {
                    MediaKind::Video => "Exporting trimmed video…",
                    MediaKind::Audio | MediaKind::Image => "Exporting trimmed audio…",
                });
                self.refresh_range_labels_and_controls();
                self.ensure_job_poll_timer();
            }
            Err(error) => {
                #[cfg(windows)]
                self.restore_player();
                warn!(%error, "Could not start trim export");
                self.status_label.set_text(&error);
            }
        }
    }

    #[cfg(windows)]
    fn restore_player(&self) {
        if let Some((playing, position)) = self.reopen_source.take() {
            if let Some(path) = self.source_path.borrow().clone() {
                self.player.reopen(
                    &crate::library::MediaItem {
                        path,
                        kind: self.source_kind.get(),
                    },
                    playing,
                    position,
                );
            }
        }
    }

    fn cancel_export(&self) {
        if let Some(job) = self.export_job.borrow().as_ref() {
            self.cancel_export_button.set_sensitive(false);
            self.status_label.set_text(if job.try_cancel() {
                "Cancelling export…"
            } else {
                "Finishing save… It is too late to cancel."
            });
        }
    }

    fn ensure_job_poll_timer(self: &Rc<Self>) {
        if self.job_poll_source.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let source_id = gtk::glib::timeout_add_local(JOB_POLL_INTERVAL, move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if inner.poll_jobs() {
                gtk::glib::ControlFlow::Continue
            } else {
                *inner.job_poll_source.borrow_mut() = None;
                gtk::glib::ControlFlow::Break
            }
        });
        *self.job_poll_source.borrow_mut() = Some(source_id);
    }

    fn poll_jobs(self: &Rc<Self>) -> bool {
        if !self.open.get() {
            return false;
        }

        let waveform_outcome = self
            .waveform_job
            .borrow()
            .as_ref()
            .and_then(WaveformJob::try_recv);
        if let Some(outcome) = waveform_outcome {
            *self.waveform_job.borrow_mut() = None;
            match outcome {
                Ok(data) => {
                    if self.selection.borrow().duration.is_none()
                        && data.total_samples > 0
                        && data.sample_rate > 0
                    {
                        let estimated_ns = (u128::from(data.total_samples) * 1_000_000_000)
                            / u128::from(data.sample_rate as u64);
                        self.selection.borrow_mut().reset(Some(estimated_ns as u64));
                        self.refresh_range_labels_and_controls();
                    }
                    *self.waveform.borrow_mut() = Some(data);
                    if self.export_job.borrow().is_none() {
                        self.status_label.set_text("Waveform ready.");
                    }
                    self.waveform_area.queue_draw();
                }
                Err(error) => {
                    warn!(%error, "Waveform extraction failed");
                    if self.export_job.borrow().is_none() {
                        self.status_label.set_text(&error);
                    }
                }
            }
        }

        let export_outcome = {
            let job_ref = self.export_job.borrow();
            if let Some(job) = job_ref.as_ref() {
                let fraction = job.progress();
                self.progress_bar.set_fraction(fraction);
                self.progress_bar.set_text(Some(&format!(
                    "Exporting… {}%",
                    (fraction * 100.0).round() as u32
                )));
                job.try_recv()
            } else {
                None
            }
        };

        if let Some(outcome) = export_outcome {
            *self.export_job.borrow_mut() = None;
            self.progress_bar.set_visible(false);
            self.cancel_export_button.set_visible(false);
            self.refresh_range_labels_and_controls();
            #[cfg(windows)]
            if outcome.is_err() {
                self.restore_player();
            } else {
                self.reopen_source.set(None);
            }
            let after_export = self.after_export.take();
            match outcome {
                Ok(saved_path) => {
                    let name = saved_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| saved_path.display().to_string());
                    self.status_label.set_text(&format!("Saved: {name}"));
                    // Defer the completion callback until after this timeout
                    // callback returns so closing/reloading the panel cannot
                    // remove the currently executing GLib timer source.
                    let weak = Rc::downgrade(self);
                    gtk::glib::idle_add_local_once(move || {
                        if let Some(inner) = weak.upgrade() {
                            if let Some(callback) = inner.on_exported.borrow().as_ref() {
                                callback(&saved_path);
                            }
                        }
                    });
                }
                Err(error) => {
                    warn!(%error, "Trim export did not complete");
                    self.status_label.set_text(&error);
                }
            }
            // Run only after the worker has torn down the pipeline and removed
            // its temporary file, and after any successful overwrite reload.
            if let Some(action) = after_export {
                gtk::glib::idle_add_local_once(action);
            }
        }

        self.waveform_job.borrow().is_some() || self.export_job.borrow().is_some()
    }

    fn ensure_playhead_timer(self: &Rc<Self>) {
        if self.playhead_poll_source.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let source_id = gtk::glib::timeout_add_local(PLAYHEAD_POLL_INTERVAL, move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if inner.open.get() && inner.root.is_visible() && inner.player.is_playing() {
                inner.waveform_area.queue_draw();
                gtk::glib::ControlFlow::Continue
            } else {
                inner.waveform_area.queue_draw();
                *inner.playhead_poll_source.borrow_mut() = None;
                gtk::glib::ControlFlow::Break
            }
        });
        *self.playhead_poll_source.borrow_mut() = Some(source_id);
    }

    fn draw_timeline(&self, cr: &Context, width: i32, height: i32) {
        let w = f64::from(width.max(1));
        let h = f64::from(height.max(1));
        let inner_w = (w - 2.0 * TIMELINE_PADDING_X).max(1.0);
        let center_y = h / 2.0;

        // Background
        cr.set_source_rgb(0.063, 0.075, 0.098);
        let _ = cr.paint();

        if self.source_kind.get() == MediaKind::Video {
            // Clean lightweight video timeline bar with subtle graduation ticks.
            let track_h = (h * 0.34).clamp(14.0, 26.0);
            let track_y = (h - track_h) / 2.0;
            cr.set_source_rgb(0.14, 0.17, 0.22);
            cr.rectangle(TIMELINE_PADDING_X, track_y, inner_w, track_h);
            let _ = cr.fill();

            cr.set_source_rgba(0.45, 0.52, 0.62, 0.28);
            cr.set_line_width(1.0);
            for step in 1..10 {
                let tick_x = TIMELINE_PADDING_X + (f64::from(step) / 10.0) * inner_w;
                cr.move_to(tick_x, track_y);
                cr.line_to(tick_x, track_y + track_h);
            }
            let _ = cr.stroke();
        } else {
            // Center baseline
            cr.set_source_rgba(0.35, 0.40, 0.48, 0.35);
            cr.set_line_width(1.0);
            cr.move_to(TIMELINE_PADDING_X, center_y);
            cr.line_to(w - TIMELINE_PADDING_X, center_y);
            let _ = cr.stroke();

            // Audio waveform bars
            if let Some(data) = self.waveform.borrow().as_ref() {
                let peaks = &data.peaks;
                if !peaks.is_empty() {
                    let scale_amp = data.max_amplitude().max(0.05);
                    let max_half_h = (h * 0.42).max(2.0);
                    let count = peaks.len() as f64;
                    let bar_w = (inner_w / count).max(1.0);

                    cr.set_source_rgb(0.70, 0.58, 0.91);
                    for (index, peak) in peaks.iter().enumerate() {
                        let x = TIMELINE_PADDING_X + (index as f64 / count) * inner_w;
                        let top = center_y
                            - f64::from((peak.max / scale_amp).clamp(0.0, 1.0)) * max_half_h;
                        let bottom = center_y
                            - f64::from((peak.min / scale_amp).clamp(-1.0, 0.0)) * max_half_h;
                        let bar_h = (bottom - top).max(1.0);
                        cr.rectangle(x, top, (bar_w - 0.5).max(1.0), bar_h);
                    }
                    let _ = cr.fill();
                }
            }
        }

        let selection = self.selection.borrow();
        let Some(range) = selection.current() else {
            return;
        };
        let mut left = TIMELINE_PADDING_X;
        for (i, r) in selection.ranges.iter().enumerate() {
            let x = fraction_to_x(r.start_fraction(), w);
            let end = fraction_to_x(r.end_fraction(), w);
            cr.set_source_rgba(0.04, 0.05, 0.07, 0.62);
            cr.rectangle(left, 0., x - left, h);
            let _ = cr.fill();
            cr.set_source_rgba(
                0.71,
                0.57,
                0.99,
                if i == selection.active { 0.32 } else { 0.16 },
            );
            cr.rectangle(x, 0., end - x, h);
            let _ = cr.fill();
            left = end;
        }
        cr.set_source_rgba(0.04, 0.05, 0.07, 0.62);
        cr.rectangle(left, 0., w - TIMELINE_PADDING_X - left, h);
        let _ = cr.fill();
        let start_x = fraction_to_x(range.start_fraction(), w);
        let end_x = fraction_to_x(range.end_fraction(), w);

        // Playhead indicator
        if let Some(pos_ns) = self.player.position_ns() {
            let frac = (pos_ns as f64 / range.duration_ns() as f64).clamp(0.0, 1.0);
            let play_x = fraction_to_x(frac, w);
            cr.set_source_rgba(0.95, 0.97, 1.0, 0.85);
            cr.set_line_width(1.5);
            cr.move_to(play_x, 0.0);
            cr.line_to(play_x, h);
            let _ = cr.stroke();
        }

        // Start handle (green/teal)
        draw_handle(cr, start_x, h, (0.30, 0.82, 0.58));
        // End handle (amber)
        draw_handle(cr, end_x, h, (0.95, 0.68, 0.28));
    }
}

impl Drop for TrimPanelInner {
    fn drop(&mut self) {
        self.stop_jobs_and_timers();
    }
}

fn draw_handle(cr: &Context, x: f64, height: f64, (r, g, b): (f64, f64, f64)) {
    cr.set_source_rgb(r, g, b);
    cr.set_line_width(2.0);
    cr.move_to(x, 0.0);
    cr.line_to(x, height);
    let _ = cr.stroke();

    // Grab tab at the top of the marker line
    cr.rectangle(x - 5.0, 0.0, 10.0, 12.0);
    let _ = cr.fill();
}

fn flat_button(label: &str, tooltip: &str) -> Button {
    let button = Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn fraction_to_x(fraction: f64, width: f64) -> f64 {
    let usable = (width - 2.0 * TIMELINE_PADDING_X).max(1.0);
    TIMELINE_PADDING_X + fraction.clamp(0.0, 1.0) * usable
}

fn x_to_fraction(x: f64, width: f64) -> f64 {
    let usable = (width - 2.0 * TIMELINE_PADDING_X).max(1.0);
    ((x - TIMELINE_PADDING_X) / usable).clamp(0.0, 1.0)
}

fn handle_for_mouse_button(button: u32) -> Option<DragHandle> {
    match button {
        gtk::gdk::BUTTON_PRIMARY => Some(DragHandle::Start),
        gtk::gdk::BUTTON_SECONDARY => Some(DragHandle::End),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fraction_to_x, handle_for_mouse_button, x_to_fraction, DragHandle, TIMELINE_PADDING_X,
    };

    #[test]
    fn maps_timeline_x_and_fractions_reversibly() {
        let width = 416.0;
        assert!((fraction_to_x(0.0, width) - TIMELINE_PADDING_X).abs() < 1e-6);
        assert!((fraction_to_x(1.0, width) - (width - TIMELINE_PADDING_X)).abs() < 1e-6);
        assert!((x_to_fraction(fraction_to_x(0.35, width), width) - 0.35).abs() < 1e-6);
        assert_eq!(x_to_fraction(-50.0, width), 0.0);
        assert_eq!(x_to_fraction(999.0, width), 1.0);
    }

    #[test]
    fn maps_mouse_buttons_to_trim_handles() {
        assert_eq!(
            handle_for_mouse_button(gtk::gdk::BUTTON_PRIMARY),
            Some(DragHandle::Start)
        );
        assert_eq!(
            handle_for_mouse_button(gtk::gdk::BUTTON_SECONDARY),
            Some(DragHandle::End)
        );
        assert_eq!(handle_for_mouse_button(gtk::gdk::BUTTON_MIDDLE), None);
    }
}
