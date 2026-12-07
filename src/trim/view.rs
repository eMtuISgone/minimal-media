//! Interactive audio & video trim panel with Cairo timeline/waveform,
//! draggable start/end handles, live video frame scrubbing, segment preview,
//! mode selection, and safe export.

use std::cell::{Cell, RefCell};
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
use tracing::{info, warn};

use super::export::{
    probe_audio_export_capabilities, ExportJob, ExportRequest, FormatExportCapabilities,
};
use super::model::{
    default_output_path, format_timestamp_tenths, validate_export_extension, TrimMode, TrimRange,
};
use super::video_export::probe_video_export_capabilities;
use super::waveform::{WaveformData, WaveformJob, DEFAULT_WAVEFORM_BUCKETS};
use crate::library::MediaKind;
use crate::playback::PlayerView;

const JOB_POLL_INTERVAL: Duration = Duration::from_millis(50);
const PLAYHEAD_POLL_INTERVAL: Duration = Duration::from_millis(80);
const VIDEO_SCRUB_SEEK_INTERVAL: Duration = Duration::from_millis(100);
const HANDLE_HIT_RADIUS_PX: f64 = 14.0;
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
    range: Cell<Option<TrimRange>>,
    capabilities: RefCell<Option<FormatExportCapabilities>>,
    selected_mode: Cell<TrimMode>,
    waveform: RefCell<Option<WaveformData>>,
    waveform_job: RefCell<Option<WaveformJob>>,
    export_job: RefCell<Option<ExportJob>>,
    job_poll_source: RefCell<Option<SourceId>>,
    playhead_poll_source: RefCell<Option<SourceId>>,
    active_handle: Cell<Option<DragHandle>>,
    drag_start_x: Cell<f64>,
    last_video_seek: Cell<Option<Instant>>,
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

        let close_button = flat_button("Close", "Close trim editor (Esc)");
        header_row.append(&title_label);
        header_row.append(&range_label);
        header_row.append(&close_button);

        let waveform_area = DrawingArea::new();
        waveform_area.set_hexpand(true);
        waveform_area.set_content_height(AUDIO_TIMELINE_HEIGHT);
        waveform_area.add_css_class("trim-waveform");

        let action_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        let preview_button = flat_button("Preview Selection", "Play only the selected trim range");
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
            range: Cell::new(None),
            capabilities: RefCell::new(None),
            selected_mode: Cell::new(TrimMode::AccurateCut),
            waveform: RefCell::new(None),
            waveform_job: RefCell::new(None),
            export_job: RefCell::new(None),
            job_poll_source: RefCell::new(None),
            playhead_poll_source: RefCell::new(None),
            active_handle: Cell::new(None),
            drag_start_x: Cell::new(0.0),
            last_video_seek: Cell::new(None),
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

    pub fn is_exporting(&self) -> bool {
        self.inner.export_job.borrow().is_some()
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
    /// Audio files extract a streaming Cairo waveform; video files open a
    /// lightweight timeline immediately with live frame scrubbing on drag.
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
        let weak_player = Rc::downgrade(self);
        self.player.set_on_playback_change(move || {
            if let Some(inner) = weak_player.upgrade() {
                inner.on_playback_changed();
            }
        });

        let weak = Rc::downgrade(self);
        close_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.close();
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

        let drag = GestureDrag::new();
        let weak_begin = Rc::downgrade(self);
        drag.connect_drag_begin(move |_gesture, start_x, _start_y| {
            if let Some(inner) = weak_begin.upgrade() {
                inner.begin_handle_drag(start_x);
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
        self.waveform_area.add_controller(drag);
    }

    fn on_playback_changed(self: &Rc<Self>) {
        if !self.open.get() || !self.root.is_visible() {
            return;
        }
        self.waveform_area.queue_draw();
        if self.player.is_playing() {
            self.ensure_playhead_timer();
        }
    }

    fn open(self: &Rc<Self>, media_path: PathBuf, kind: MediaKind) {
        self.stop_jobs_and_timers();
        self.source_kind.set(kind);
        self.last_video_seek.set(None);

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
        self.range.set(duration_ns.and_then(TrimRange::new));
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
                    if self.range.get().is_none() {
                        self.ensure_job_poll_timer();
                    }
                }
            }
        } else {
            self.status_label
                .set_text("Drag handles to preview frames and select trim range.");
            if self.range.get().is_none() {
                self.ensure_job_poll_timer();
            }
        }

        if self.player.is_playing() && self.root.is_visible() {
            self.ensure_playhead_timer();
        }
    }

    fn close(&self) {
        self.stop_jobs_and_timers();
        self.open.set(false);
        *self.source_path.borrow_mut() = None;
        *self.waveform.borrow_mut() = None;
        *self.capabilities.borrow_mut() = None;
        self.range.set(None);
        self.active_handle.set(None);
        self.last_video_seek.set(None);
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
        if let Some(caps) = self.capabilities.borrow().as_ref() {
            self.mode_note_label.set_text(&caps.for_mode(mode).reason);
        }
        self.refresh_range_labels_and_controls();
    }

    fn reset_range(&self) {
        if let Some(mut range) = self.range.get() {
            range.reset();
            self.range.set(Some(range));
            self.refresh_range_labels_and_controls();
            self.waveform_area.queue_draw();
        }
    }

    fn preview_selection(self: &Rc<Self>) {
        let Some(range) = self.range.get() else {
            return;
        };
        self.player.play_segment(range.start_ns(), range.end_ns());
        self.ensure_playhead_timer();
    }

    fn refresh_range_labels_and_controls(&self) {
        let exporting = self.export_job.borrow().is_some();
        let mode_supported = self
            .capabilities
            .borrow()
            .as_ref()
            .is_some_and(|caps| caps.for_mode(self.selected_mode.get()).supported);

        match self.range.get() {
            Some(range) => {
                self.range_label.set_text(&format!(
                    "{} — {} ({})",
                    format_timestamp_tenths(range.start_ns()),
                    format_timestamp_tenths(range.end_ns()),
                    format_timestamp_tenths(range.selected_duration_ns()),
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
                self.range_label.set_text(waiting_text);
                self.preview_button.set_sensitive(false);
                self.reset_button.set_sensitive(false);
                self.export_button.set_sensitive(false);
            }
        }
    }

    fn begin_handle_drag(&self, start_x: f64) {
        let Some(range) = self.range.get() else {
            return;
        };
        let width = f64::from(self.waveform_area.width().max(1));
        let handle = pick_drag_handle(start_x, width, range.start_fraction(), range.end_fraction());
        self.active_handle.set(Some(handle));
        self.drag_start_x.set(start_x);
        if self.source_kind.get() == MediaKind::Video {
            self.player.pause_if_playing();
        }
        if let Some(pos_ns) = self.apply_handle_x(handle, start_x) {
            self.maybe_preview_video_frame(pos_ns, true);
        }
    }

    fn update_handle_drag(&self, offset_x: f64) {
        let Some(handle) = self.active_handle.get() else {
            return;
        };
        if let Some(pos_ns) = self.apply_handle_x(handle, self.drag_start_x.get() + offset_x) {
            self.maybe_preview_video_frame(pos_ns, false);
        }
    }

    fn end_handle_drag(&self, offset_x: f64) {
        let Some(handle) = self.active_handle.take() else {
            return;
        };
        if let Some(pos_ns) = self.apply_handle_x(handle, self.drag_start_x.get() + offset_x) {
            self.maybe_preview_video_frame(pos_ns, true);
        }
    }

    fn apply_handle_x(&self, handle: DragHandle, x: f64) -> Option<u64> {
        let mut range = self.range.get()?;
        let width = f64::from(self.waveform_area.width().max(1));
        let fraction = x_to_fraction(x, width);
        let position_ns = range.position_from_fraction(fraction);
        let applied_ns = match handle {
            DragHandle::Start => {
                range.set_start_ns(position_ns);
                range.start_ns()
            }
            DragHandle::End => {
                range.set_end_ns(position_ns);
                range.end_ns()
            }
        };
        self.range.set(Some(range));
        self.refresh_range_labels_and_controls();
        self.waveform_area.queue_draw();
        Some(applied_ns)
    }

    fn maybe_preview_video_frame(&self, position_ns: u64, force: bool) {
        if self.source_kind.get() != MediaKind::Video {
            return;
        }
        let now = Instant::now();
        if !force
            && self
                .last_video_seek
                .get()
                .is_some_and(|prev| now.duration_since(prev) < VIDEO_SCRUB_SEEK_INTERVAL)
        {
            return;
        }
        self.last_video_seek.set(Some(now));
        self.player.seek_to_ns(position_ns);
    }

    fn open_export_dialog(self: &Rc<Self>) {
        if self.export_job.borrow().is_some() {
            return;
        }
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        if self.range.get().is_none() {
            return;
        }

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
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(file) => match file.path() {
                        Some(destination) => inner.confirm_and_start_export(destination),
                        None => inner
                            .status_label
                            .set_text("Only local destination files are supported."),
                    },
                    Err(error) => info!(%error, "Trim export dialog cancelled or failed"),
                }
            },
        );
    }

    fn confirm_and_start_export(self: &Rc<Self>, destination: PathBuf) {
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        if let Err(error) = validate_export_extension(&source, &destination) {
            self.status_label.set_text(&error);
            return;
        }

        if fs::symlink_metadata(&destination).is_ok() {
            let file_name = destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| destination.display().to_string());
            let alert = AlertDialog::builder()
                .message("Overwrite existing file?")
                .detail(format!(
                    "\"{file_name}\" already exists. Replacing it cannot be undone."
                ))
                .modal(true)
                .cancel_button(0)
                .default_button(0)
                .build();
            alert.set_buttons(&["Cancel", "Overwrite"]);

            let parent_window = self
                .root
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok());
            let weak = Rc::downgrade(self);
            alert.choose(
                parent_window.as_ref(),
                None::<&gio::Cancellable>,
                move |choice| {
                    if matches!(choice, Ok(1)) {
                        if let Some(inner) = weak.upgrade() {
                            inner.start_export(destination, true);
                        }
                    }
                },
            );
        } else {
            self.start_export(destination, false);
        }
    }

    fn start_export(self: &Rc<Self>, destination: PathBuf, allow_overwrite: bool) {
        let Some(source) = self.source_path.borrow().clone() else {
            return;
        };
        let Some(range) = self.range.get() else {
            return;
        };

        let request = ExportRequest {
            source,
            destination,
            range,
            mode: self.selected_mode.get(),
            allow_overwrite,
        };

        let kind = self.source_kind.get();
        let job_result = match kind {
            MediaKind::Video => ExportJob::start_video(request),
            MediaKind::Audio | MediaKind::Image => ExportJob::start(request),
        };

        match job_result {
            Ok(job) => {
                *self.export_job.borrow_mut() = Some(job);
                self.progress_bar.set_fraction(0.0);
                self.progress_bar.set_text(Some("Exporting… 0%"));
                self.progress_bar.set_visible(true);
                self.cancel_export_button.set_visible(true);
                self.status_label.set_text(match kind {
                    MediaKind::Video => "Exporting trimmed video…",
                    MediaKind::Audio | MediaKind::Image => "Exporting trimmed audio…",
                });
                self.refresh_range_labels_and_controls();
                self.ensure_job_poll_timer();
            }
            Err(error) => {
                warn!(%error, "Could not start trim export");
                self.status_label.set_text(&error);
            }
        }
    }

    fn cancel_export(&self) {
        if let Some(job) = self.export_job.borrow().as_ref() {
            job.cancel();
            self.status_label.set_text("Cancelling export…");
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

        if self.range.get().is_none() {
            if let Some(duration_ns) = self.player.duration_ns() {
                self.range.set(TrimRange::new(duration_ns));
                self.refresh_range_labels_and_controls();
                self.waveform_area.queue_draw();
            }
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
                    if self.range.get().is_none() && data.total_samples > 0 && data.sample_rate > 0
                    {
                        let estimated_ns = (u128::from(data.total_samples) * 1_000_000_000)
                            / u128::from(data.sample_rate as u64);
                        self.range.set(TrimRange::new(estimated_ns as u64));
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
            match outcome {
                Ok(export) => {
                    let saved_path = export.path;
                    let name = saved_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| saved_path.display().to_string());
                    let status_text = match export.actual_range_ns {
                        Some((actual_start, actual_end)) => format!(
                            "Saved: {name} (actual {} — {})",
                            format_timestamp_tenths(actual_start),
                            format_timestamp_tenths(actual_end),
                        ),
                        None => format!("Saved: {name}"),
                    };
                    self.status_label.set_text(&status_text);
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
        }

        self.waveform_job.borrow().is_some()
            || self.export_job.borrow().is_some()
            || self.range.get().is_none()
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

                    cr.set_source_rgb(0.42, 0.67, 0.94);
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

        let Some(range) = self.range.get() else {
            return;
        };

        let start_x = fraction_to_x(range.start_fraction(), w);
        let end_x = fraction_to_x(range.end_fraction(), w);

        // Dim excluded regions outside [start, end]
        cr.set_source_rgba(0.04, 0.05, 0.07, 0.62);
        if start_x > TIMELINE_PADDING_X {
            cr.rectangle(TIMELINE_PADDING_X, 0.0, start_x - TIMELINE_PADDING_X, h);
        }
        if end_x < w - TIMELINE_PADDING_X {
            cr.rectangle(end_x, 0.0, (w - TIMELINE_PADDING_X) - end_x, h);
        }
        let _ = cr.fill();

        // Selection highlight
        let tint_alpha = if self.source_kind.get() == MediaKind::Video {
            0.22
        } else {
            0.10
        };
        cr.set_source_rgba(0.35, 0.72, 0.98, tint_alpha);
        cr.rectangle(start_x, 0.0, (end_x - start_x).max(0.0), h);
        let _ = cr.fill();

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

fn pick_drag_handle(x: f64, width: f64, start_frac: f64, end_frac: f64) -> DragHandle {
    let start_x = fraction_to_x(start_frac, width);
    let end_x = fraction_to_x(end_frac, width);
    let dist_start = (x - start_x).abs();
    let dist_end = (x - end_x).abs();

    if dist_start <= HANDLE_HIT_RADIUS_PX && dist_start <= dist_end {
        DragHandle::Start
    } else if dist_end <= HANDLE_HIT_RADIUS_PX {
        DragHandle::End
    } else if dist_start <= dist_end {
        DragHandle::Start
    } else {
        DragHandle::End
    }
}

#[cfg(test)]
mod tests {
    use super::{fraction_to_x, pick_drag_handle, x_to_fraction, DragHandle, TIMELINE_PADDING_X};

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
    fn selects_nearest_trim_handle_for_drag() {
        let width = 500.0;
        assert_eq!(pick_drag_handle(80.0, width, 0.2, 0.8), DragHandle::Start);
        assert_eq!(pick_drag_handle(410.0, width, 0.2, 0.8), DragHandle::End);
        assert_eq!(pick_drag_handle(200.0, width, 0.2, 0.8), DragHandle::Start);
        assert_eq!(pick_drag_handle(310.0, width, 0.2, 0.8), DragHandle::End);
    }
}
