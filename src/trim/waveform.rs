//! Streaming audio waveform extractor using a dedicated GStreamer pipeline.
//!
//! Runs only while the trim editor requests a waveform. Decodes audio to low
//! sample-rate mono `S16LE` through `appsink` (`sync=false`) and folds samples
//! directly into bounded `(min, max)` peak buckets without retaining PCM data
//! in memory.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gtk::gio::prelude::*;
use tracing::{debug, info, warn};

/// Default number of horizontal min/max peak buckets rendered in the timeline.
pub const DEFAULT_WAVEFORM_BUCKETS: usize = 600;

/// Low mono sample rate used exclusively for envelope peak extraction.
const WAVEFORM_SAMPLE_RATE: i32 = 4_000;
const PULL_TIMEOUT_MS: u64 = 50;
const MAX_DRAIN_BURST: usize = 32;

/// Normalized signed peak pair (`-1.0..=1.0`) for one horizontal waveform slice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveformPeak {
    pub min: f32,
    pub max: f32,
}

impl WaveformPeak {
    fn merge(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

/// Extracted min/max waveform envelope for an audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveformData {
    pub peaks: Vec<WaveformPeak>,
    pub total_samples: u64,
    pub sample_rate: i32,
}

impl WaveformData {
    /// Returns the maximum absolute amplitude across all peaks (`0.0..=1.0`).
    pub fn max_amplitude(&self) -> f32 {
        self.peaks.iter().fold(0.0_f32, |acc, peak| {
            acc.max(peak.min.abs()).max(peak.max.abs())
        })
    }
}

/// Cancellable background waveform extraction handle.
///
/// Dropping this handle signals cancellation so the worker thread tears down
/// its GStreamer pipeline and exits promptly.
pub struct WaveformJob {
    cancel: Arc<AtomicBool>,
    result_rx: Receiver<Result<WaveformData, String>>,
}

impl WaveformJob {
    /// Spawns a single short-lived worker thread to extract waveform peaks for
    /// `path`. Call only when the trim editor is opened.
    pub fn start(
        path: PathBuf,
        target_buckets: usize,
        expected_duration_ns: Option<u64>,
    ) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (result_tx, result_rx) = mpsc::channel();

        thread::Builder::new()
            .name("mm-waveform-extract".to_string())
            .spawn(move || {
                let result = extract_waveform_sync(
                    &path,
                    target_buckets,
                    expected_duration_ns,
                    &worker_cancel,
                );
                let _ = result_tx.send(result);
            })
            .map_err(|error| format!("Could not start waveform worker thread: {error}"))?;

        Ok(Self { cancel, result_rx })
    }

    /// Signals the background worker to stop and tear down its pipeline.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Non-blocking poll for completion from the GTK main thread.
    pub fn try_recv(&self) -> Option<Result<WaveformData, String>> {
        match self.result_rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Waveform worker exited unexpectedly.".to_string()))
            }
        }
    }
}

impl Drop for WaveformJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Ensures the waveform GStreamer pipeline is always moved to `NULL` before
/// dropping, regardless of whether extraction succeeded, failed, or cancelled.
struct PipelineGuard(gst::Pipeline);

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        if let Err(error) = self.0.set_state(gst::State::Null) {
            warn!(error = ?error, "Could not set waveform pipeline to NULL during teardown");
        }
    }
}

/// Runs a dedicated `uridecodebin -> audioconvert -> audioresample -> appsink`
/// pipeline (`sync=false`) to reduce `path` into bounded min/max peaks.
pub fn extract_waveform_sync(
    path: &Path,
    target_buckets: usize,
    expected_duration_ns: Option<u64>,
    cancel: &AtomicBool,
) -> Result<WaveformData, String> {
    crate::playback::initialize_gstreamer()?;

    let target_buckets = target_buckets.max(1);
    let uri = gtk::gio::File::for_path(path).uri();

    let pipeline = gst::Pipeline::with_name("mm-waveform");
    let uridecodebin = gst::ElementFactory::make("uridecodebin")
        .property("uri", uri.as_str())
        .build()
        .map_err(|error| format!("Could not create uridecodebin for waveform: {error}"))?;
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .map_err(|error| format!("Could not create audioconvert for waveform: {error}"))?;
    let resample = gst::ElementFactory::make("audioresample")
        .build()
        .map_err(|error| format!("Could not create audioresample for waveform: {error}"))?;

    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("channels", 1i32)
        .field("rate", WAVEFORM_SAMPLE_RATE)
        .field("layout", "interleaved")
        .build();
    let appsink_element = gst::ElementFactory::make("appsink")
        .property("sync", false)
        .property("max-buffers", 8u32)
        .property("drop", false)
        .property("caps", &caps)
        .build()
        .map_err(|error| format!("Could not create appsink for waveform: {error}"))?;
    let appsink = appsink_element
        .clone()
        .downcast::<gst_app::AppSink>()
        .map_err(|_| "Created appsink element does not implement AppSink.".to_string())?;

    pipeline
        .add_many([&uridecodebin, &convert, &resample, &appsink_element])
        .map_err(|error| format!("Could not assemble waveform pipeline: {error}"))?;
    gst::Element::link_many([&convert, &resample, &appsink_element])
        .map_err(|error| format!("Could not link waveform audio elements: {error}"))?;

    let audio_seen = Arc::new(AtomicBool::new(false));
    let no_audio_stream = Arc::new(AtomicBool::new(false));

    // Link only the first decoded audio pad; ignore cover art or video streams.
    let convert_weak = convert.downgrade();
    let audio_seen_for_pad = Arc::clone(&audio_seen);
    uridecodebin.connect_pad_added(move |_src, src_pad| {
        let Some(convert) = convert_weak.upgrade() else {
            return;
        };
        let Some(sink_pad) = convert.static_pad("sink") else {
            return;
        };
        if sink_pad.is_linked() {
            return;
        }
        let is_audio = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with("audio/")))
            .unwrap_or(false);
        if !is_audio {
            return;
        }
        match src_pad.link(&sink_pad) {
            Ok(_) => audio_seen_for_pad.store(true, Ordering::Release),
            Err(error) => warn!(%error, "Could not link waveform audio pad"),
        }
    });

    let audio_seen_for_nmp = Arc::clone(&audio_seen);
    let no_audio_for_nmp = Arc::clone(&no_audio_stream);
    uridecodebin.connect_no_more_pads(move |_src| {
        if !audio_seen_for_nmp.load(Ordering::Acquire) {
            no_audio_for_nmp.store(true, Ordering::Release);
        }
    });

    let guard = PipelineGuard(pipeline);
    let bus = guard
        .0
        .bus()
        .ok_or_else(|| "Waveform pipeline did not provide a message bus.".to_string())?;

    info!(path = %path.display(), "Starting audio waveform extraction");
    guard
        .0
        .set_state(gst::State::Playing)
        .map_err(|error| format!("Could not start waveform pipeline: {error:?}"))?;

    let mut reducer = PeakReducer::new(target_buckets, expected_duration_ns, WAVEFORM_SAMPLE_RATE);

    loop {
        if cancel.load(Ordering::Relaxed) {
            debug!(path = %path.display(), "Waveform extraction cancelled");
            return Err("Waveform extraction cancelled.".to_string());
        }
        if no_audio_stream.load(Ordering::Acquire) {
            return Err("No supported audio stream was found in this file.".to_string());
        }

        if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos]) {
            match message.view() {
                gst::MessageView::Error(error) => {
                    let detail = error
                        .debug()
                        .map(|debug| format!("\n{debug}"))
                        .unwrap_or_default();
                    return Err(format!("Waveform decode error: {}{detail}", error.error()));
                }
                gst::MessageView::Eos(..) => {
                    drain_available_samples(&appsink, &mut reducer);
                    break;
                }
                _ => {}
            }
        }

        if let Some(sample) =
            appsink.try_pull_sample(Some(gst::ClockTime::from_mseconds(PULL_TIMEOUT_MS)))
        {
            ingest_sample(&sample, &mut reducer);
            for _ in 0..MAX_DRAIN_BURST {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Waveform extraction cancelled.".to_string());
                }
                match appsink.try_pull_sample(Some(gst::ClockTime::ZERO)) {
                    Some(extra) => ingest_sample(&extra, &mut reducer),
                    None => break,
                }
            }
        } else if appsink.is_eos() {
            drain_available_samples(&appsink, &mut reducer);
            break;
        }
    }

    let data = reducer.finish(WAVEFORM_SAMPLE_RATE);
    info!(
        path = %path.display(),
        peaks = data.peaks.len(),
        samples = data.total_samples,
        "Finished audio waveform extraction"
    );
    Ok(data)
}

fn drain_available_samples(appsink: &gst_app::AppSink, reducer: &mut PeakReducer) {
    while let Some(sample) = appsink.try_pull_sample(Some(gst::ClockTime::ZERO)) {
        ingest_sample(&sample, reducer);
    }
}

fn ingest_sample(sample: &gst::Sample, reducer: &mut PeakReducer) {
    let Some(buffer) = sample.buffer() else {
        return;
    };
    let Ok(map) = buffer.map_readable() else {
        return;
    };
    reducer.push_s16le_bytes(map.as_slice());
}

fn normalize_i16(sample: i16) -> f32 {
    (f32::from(sample) / 32768.0).clamp(-1.0, 1.0)
}

/// Bounded-memory streaming reducer that folds raw PCM samples into at most
/// `2 * target_buckets` peaks in RAM and downsamples cleanly to `target_buckets`
/// at completion.
struct PeakReducer {
    target_buckets: usize,
    samples_per_bucket: u64,
    peaks: Vec<WaveformPeak>,
    current_min: f32,
    current_max: f32,
    current_count: u64,
    total_samples: u64,
}

impl PeakReducer {
    fn new(target_buckets: usize, expected_duration_ns: Option<u64>, sample_rate: i32) -> Self {
        let target_buckets = target_buckets.max(1);
        let initial_span = expected_duration_ns
            .filter(|&ns| ns > 0)
            .map(|ns| {
                let expected_samples =
                    (u128::from(ns) * u128::from(sample_rate.max(1) as u64)) / 1_000_000_000;
                let denominator = u128::from((target_buckets * 2) as u64);
                (expected_samples / denominator).max(1) as u64
            })
            .unwrap_or(1);

        Self {
            target_buckets,
            samples_per_bucket: initial_span,
            peaks: Vec::with_capacity(target_buckets * 2),
            current_min: 0.0,
            current_max: 0.0,
            current_count: 0,
            total_samples: 0,
        }
    }

    fn push_s16le_bytes(&mut self, bytes: &[u8]) {
        for &chunk in bytes.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes(chunk);
            self.push_sample(normalize_i16(sample));
        }
    }

    fn push_sample(&mut self, value: f32) {
        if self.current_count == 0 {
            self.current_min = value;
            self.current_max = value;
        } else {
            self.current_min = self.current_min.min(value);
            self.current_max = self.current_max.max(value);
        }
        self.current_count += 1;
        self.total_samples += 1;

        if self.current_count == self.samples_per_bucket {
            self.peaks.push(WaveformPeak {
                min: self.current_min,
                max: self.current_max,
            });
            self.current_count = 0;

            if self.peaks.len() >= self.target_buckets * 2 {
                self.compact_halving();
            }
        }
    }

    fn compact_halving(&mut self) {
        let pairs = self.peaks.len() / 2;
        for index in 0..pairs {
            let left = self.peaks[index * 2];
            let right = self.peaks[index * 2 + 1];
            self.peaks[index] = left.merge(right);
        }
        self.peaks.truncate(pairs);
        self.samples_per_bucket = self.samples_per_bucket.saturating_mul(2);
    }

    fn finish(mut self, sample_rate: i32) -> WaveformData {
        if self.current_count > 0 {
            self.peaks.push(WaveformPeak {
                min: self.current_min,
                max: self.current_max,
            });
        }

        let peaks = downsample_peaks(&self.peaks, self.target_buckets);
        WaveformData {
            peaks,
            total_samples: self.total_samples,
            sample_rate,
        }
    }
}

fn downsample_peaks(peaks: &[WaveformPeak], target_buckets: usize) -> Vec<WaveformPeak> {
    if peaks.len() <= target_buckets || target_buckets == 0 {
        return peaks.to_vec();
    }

    let source_len = peaks.len();
    let mut output = Vec::with_capacity(target_buckets);
    for bucket in 0..target_buckets {
        let start = bucket * source_len / target_buckets;
        let end = ((bucket + 1) * source_len / target_buckets).max(start + 1);
        let mut merged = peaks[start];
        for &peak in &peaks[start + 1..end.min(source_len)] {
            merged = merged.merge(peak);
        }
        output.push(merged);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{
        downsample_peaks, extract_waveform_sync, normalize_i16, PeakReducer, WaveformPeak,
        WAVEFORM_SAMPLE_RATE,
    };
    use gstreamer as gst;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_WAV_TEST_ID: AtomicU64 = AtomicU64::new(1);

    fn write_test_wav(path: &Path, sample_rate: u32, samples: &[i16]) {
        let data_bytes = (samples.len() * 2) as u32;
        let riff_size = 36 + data_bytes;
        let byte_rate = sample_rate * 2;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        bytes.extend_from_slice(&1u16.to_le_bytes()); // Mono
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes()); // Block align
        bytes.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for &sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        fs::write(path, bytes).expect("write synthetic wav file");
    }

    #[test]
    fn normalizes_i16_boundaries_safely() {
        assert_eq!(normalize_i16(0), 0.0);
        assert_eq!(normalize_i16(i16::MIN), -1.0);
        assert!((normalize_i16(i16::MAX) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn peak_reducer_preserves_extremes_across_compaction() {
        let mut reducer = PeakReducer::new(8, None, WAVEFORM_SAMPLE_RATE);
        for index in 0..10_000 {
            let value = if index == 3_333 {
                0.95
            } else if index == 7_777 {
                -0.85
            } else {
                0.1
            };
            reducer.push_sample(value);
        }

        let data = reducer.finish(WAVEFORM_SAMPLE_RATE);
        assert_eq!(data.total_samples, 10_000);
        assert_eq!(data.peaks.len(), 8);
        assert!(data.peaks.iter().any(|peak| (peak.max - 0.95).abs() < 1e-5));
        assert!(data
            .peaks
            .iter()
            .any(|peak| (peak.min - (-0.85)).abs() < 1e-5));
    }

    #[test]
    fn peak_reducer_decodes_s16le_bytes_and_handles_empty_input() {
        let empty = PeakReducer::new(16, None, WAVEFORM_SAMPLE_RATE).finish(WAVEFORM_SAMPLE_RATE);
        assert!(empty.peaks.is_empty());
        assert_eq!(empty.max_amplitude(), 0.0);

        let mut reducer = PeakReducer::new(4, None, WAVEFORM_SAMPLE_RATE);
        let samples = [i16::MIN, 0, 16_384, i16::MAX];
        let mut raw = Vec::new();
        for sample in samples {
            raw.extend_from_slice(&sample.to_le_bytes());
        }
        reducer.push_s16le_bytes(&raw);
        let data = reducer.finish(WAVEFORM_SAMPLE_RATE);
        assert_eq!(data.total_samples, 4);
        assert_eq!(data.peaks.len(), 4);
        assert_eq!(data.peaks[0].min, -1.0);
        assert!((data.peaks[2].max - 0.5).abs() < 1e-4);
    }

    #[test]
    fn downsamples_peak_slices_preserving_envelope() {
        let peaks = vec![
            WaveformPeak {
                min: -0.2,
                max: 0.3,
            },
            WaveformPeak {
                min: -0.9,
                max: 0.1,
            },
            WaveformPeak {
                min: -0.1,
                max: 0.8,
            },
            WaveformPeak {
                min: -0.4,
                max: 0.2,
            },
        ];
        let reduced = downsample_peaks(&peaks, 2);
        assert_eq!(reduced.len(), 2);
        assert_eq!(
            reduced[0],
            WaveformPeak {
                min: -0.9,
                max: 0.3
            }
        );
        assert_eq!(
            reduced[1],
            WaveformPeak {
                min: -0.4,
                max: 0.8
            }
        );
    }

    #[test]
    fn extracts_waveform_from_synthetic_wav_when_gstreamer_plugins_exist() {
        if gst::init().is_err() {
            return;
        }
        for factory in [
            "uridecodebin",
            "audioconvert",
            "audioresample",
            "appsink",
            "wavparse",
        ] {
            if gst::ElementFactory::find(factory).is_none() {
                return;
            }
        }

        let id = NEXT_WAV_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let wav_path = std::env::temp_dir().join(format!(
            "minimal-media-waveform-test-{}-{id}.wav",
            std::process::id()
        ));

        // 0.25 seconds of a 400 Hz square-ish wave at 8 kHz mono.
        let samples: Vec<i16> = (0..2000)
            .map(|i| if (i / 10) % 2 == 0 { 24_000 } else { -24_000 })
            .collect();
        write_test_wav(&wav_path, 8_000, &samples);

        let cancel = AtomicBool::new(false);
        let data = extract_waveform_sync(&wav_path, 32, Some(250_000_000), &cancel)
            .expect("extract synthetic wav waveform");
        let _ = fs::remove_file(&wav_path);

        assert!(!data.peaks.is_empty());
        assert!(data.peaks.len() <= 32);
        assert!(data.total_samples > 0);
        assert!(data.max_amplitude() > 0.5);
    }
}
