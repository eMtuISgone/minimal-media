//! Map decoded audio and video onto the same gap-free timeline, before encoding.
//! Each branch retains only the edit list and the current input buffer.
use super::model::TrimRange;
use gst::prelude::*;
use gst::ClockTime;
use gstreamer as gst;
use std::sync::Mutex;

struct Span {
    start: u64,
    end: u64,
    output: u64,
}

struct Join {
    spans: Vec<Span>,
    duration: u64,
    segment: gst::FormattedSegment<ClockTime>,
    audio: Option<(u64, usize)>,
    emitted: bool,
    frame_ns: Option<u64>,
    audio_clock: Option<(u64, u64)>, // timeline anchor and emitted sample frames
}

impl Join {
    fn new(ranges: &[TrimRange]) -> Self {
        let mut duration = 0;
        let spans = ranges
            .iter()
            .map(|r| {
                let output = duration;
                duration += r.selected_duration_ns();
                Span {
                    start: r.start_ns(),
                    end: r.end_ns(),
                    output,
                }
            })
            .collect();
        Self {
            spans,
            duration,
            segment: gst::FormattedSegment::new(),
            audio: None,
            emitted: false,
            frame_ns: None,
            audio_clock: None,
        }
    }

    fn event(&mut self, event: &mut gst::Event) -> Result<bool, &'static str> {
        match event.view() {
            gst::EventView::Segment(s) => {
                self.audio_clock = None;
                self.segment = s
                    .segment()
                    .downcast_ref::<ClockTime>()
                    .ok_or("Expected a timed media stream")?
                    .clone();
                let mut out = gst::FormattedSegment::<ClockTime>::new();
                out.set_duration(ClockTime::from_nseconds(self.duration));
                out.set_stop(ClockTime::from_nseconds(self.duration));
                *event = gst::event::Segment::builder(&out)
                    .seqnum(event.seqnum())
                    .build();
            }
            gst::EventView::Caps(c) => {
                let caps = c
                    .caps()
                    .structure(0)
                    .ok_or("Missing decoded stream format")?;
                if caps.name() == "audio/x-raw" {
                    let rate = caps.get::<i32>("rate").map_err(|_| "Missing audio rate")?;
                    let channels = caps
                        .get::<i32>("channels")
                        .map_err(|_| "Missing audio channels")?;
                    let format = caps
                        .get::<&str>("format")
                        .map_err(|_| "Missing audio format")?;
                    // S24_32 uses a 32-bit container, S24 uses three bytes.
                    let bytes = if format.contains("64") {
                        8
                    } else if format.contains("32") {
                        4
                    } else if format.contains("24")
                        || format.contains("20")
                        || format.contains("18")
                    {
                        3
                    } else if format.contains("16") {
                        2
                    } else if format.contains('8') {
                        1
                    } else {
                        return Err("Unsupported audio sample width");
                    };
                    if rate <= 0 || channels <= 0 {
                        return Err("Invalid audio format");
                    }
                    let spec = (rate as u64, channels as usize * bytes);
                    if self.audio != Some(spec) {
                        self.audio_clock = None;
                    }
                    self.audio = Some(spec);
                } else if caps.name() == "video/x-raw" {
                    self.frame_ns = caps.get::<gst::Fraction>("framerate").ok().and_then(|fps| {
                        let (n, d) = (fps.numer(), fps.denom());
                        (n > 0 && d > 0)
                            .then(|| (1_000_000_000 * d as u64 + n as u64 / 2) / n as u64)
                    });
                }
            }
            gst::EventView::Gap(_) => return Ok(false),
            gst::EventView::Eos(_) if !self.emitted => {
                return Err("No media samples in the selected ranges")
            }
            _ => {}
        }
        Ok(true)
    }

    fn trim(&mut self, buffer: &mut gst::Buffer) -> Result<bool, &'static str> {
        let pts = buffer.pts().ok_or("Missing media timestamp")?;
        let Some(time) = self.segment.to_stream_time(pts) else {
            return Ok(false);
        };
        let start = time.nseconds();
        let first = self.spans.partition_point(|s| s.end <= start);
        let Some(span) = self.spans.get(first) else {
            return Ok(false);
        };
        let mut output = span.output + start.saturating_sub(span.start);
        let duration = if let Some((rate, frame)) = self.audio {
            let samples = buffer.size() / frame;
            let offset = |ns: u64| {
                ((u128::from(ns.saturating_sub(start)) * u128::from(rate) + 500_000_000)
                    / 1_000_000_000)
                    .min(samples as u128) as usize
            };
            let mut kept = 0;
            // A single decoded block can straddle several cuts. Copy only
            // boundary blocks and always split at whole sample frames.
            let mut data = Vec::new();
            for s in &self.spans[first..] {
                let a = offset(s.start);
                if a == samples {
                    break;
                }
                let b = offset(s.end);
                if a >= b {
                    continue;
                }
                if kept == 0 {
                    output = s.output + start.saturating_sub(s.start);
                }
                kept += b - a;
                if a == 0 && b == samples {
                    break;
                }
                let map = buffer
                    .map_readable()
                    .map_err(|_| "Cannot read decoded samples")?;
                data.extend_from_slice(&map[a * frame..b * frame]);
            }
            if kept == 0 {
                return Ok(false);
            }
            if !data.is_empty() {
                *buffer = gst::Buffer::from_mut_slice(data);
            }
            // Round cumulative frame counts, not individual buffer durations.
            // Re-anchor at genuine input discontinuities to retain A/V offset.
            let ns = |samples: u64| {
                ((u128::from(samples) * 1_000_000_000 + u128::from(rate / 2)) / u128::from(rate))
                    as u64
            };
            let (mut anchor, mut frames) = self.audio_clock.unwrap_or((output, 0));
            if (anchor + ns(frames)).abs_diff(output) > 1_000_000_000_u64.div_ceil(rate) + 1 {
                (anchor, frames) = (output, 0);
            }
            output = anchor + ns(frames);
            let next = frames + kept as u64;
            self.audio_clock = Some((anchor, next));
            Some(ns(next) - ns(frames))
        } else if let Some(duration) = buffer.duration().map(|t| t.nseconds()).or(self.frame_ns) {
            let end = start.saturating_add(duration);
            // A long VFR frame may intersect multiple kept ranges. Their
            // fragments are contiguous after the gaps are removed.
            let kept = self.spans[first..]
                .iter()
                .take_while(|s| s.start < end)
                .map(|s| end.min(s.end).saturating_sub(start.max(s.start)))
                .sum::<u64>();
            if kept == 0 {
                return Ok(false);
            }
            Some(kept)
        } else {
            // Unknown VFR duration: only the presentation instant is known.
            if start < span.start {
                return Ok(false);
            }
            None
        };
        let b = buffer.make_mut();
        b.set_pts(ClockTime::from_nseconds(output));
        b.set_dts(None);
        b.set_duration(duration.map(ClockTime::from_nseconds));
        b.set_offset(u64::MAX);
        b.set_offset_end(u64::MAX);
        self.emitted = true;
        Ok(true)
    }

    fn process(&mut self, info: &mut gst::PadProbeInfo) -> Result<bool, &'static str> {
        if let Some(event) = info.event_mut() {
            return self.event(event);
        }
        if let Some(buffer) = info.buffer_mut() {
            return self.trim(buffer);
        }
        if let Some(list) = info.buffer_list_mut() {
            let mut out = gst::BufferList::new();
            for mut b in list.iter_owned() {
                if self.trim(&mut b)? {
                    out.make_mut().add(b);
                }
            }
            *list = out;
            return Ok(!list.is_empty());
        }
        Ok(true)
    }
}

pub(super) fn stage(ranges: &[TrimRange], audio: bool) -> Result<gst::Element, String> {
    let caps = if audio {
        gst::Caps::builder("audio/x-raw")
            .field("layout", "interleaved")
            .build()
    } else {
        gst::Caps::builder("video/x-raw").build()
    };
    let element = gst::ElementFactory::make("capsfilter")
        .property("caps", caps)
        .build()
        .map_err(|e| e.to_string())?;
    let pad = element
        .static_pad("src")
        .ok_or("Missing output pad for joining ranges")?;
    let join = Mutex::new(Join::new(ranges));
    let mask = gst::PadProbeType::BUFFER
        | gst::PadProbeType::BUFFER_LIST
        | gst::PadProbeType::EVENT_DOWNSTREAM;
    pad.add_probe(mask, move |pad, info| {
        match join
            .lock()
            .map_err(|_| "Failed to join ranges")
            .and_then(|mut j| j.process(info))
        {
            Ok(true) => gst::PadProbeReturn::Ok,
            Ok(false) => gst::PadProbeReturn::Drop,
            Err(reason) => {
                if let Some(parent) = pad.parent_element() {
                    gst::element_error!(parent, gst::StreamError::Failed, ("{}", reason));
                }
                gst::PadProbeReturn::Drop
            }
        }
    })
    .ok_or("Cannot install range joiner")?;
    Ok(element)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join() -> Join {
        let mut first = TrimRange::new(600_000_000).unwrap();
        first.set_end_ns(200_000_000);
        let mut last = TrimRange::new(600_000_000).unwrap();
        last.set_start_ns(300_000_000);
        Join::new(&[first, last])
    }

    fn buffer(start: u64, size: usize) -> gst::Buffer {
        let mut b = gst::Buffer::with_size(size).unwrap();
        b.make_mut().set_pts(ClockTime::from_nseconds(start));
        b
    }

    #[test]
    fn unknown_video_duration_and_long_vfr_frame() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        let mut j = join();
        let mut b = buffer(310_000_000, 1);
        assert!(j.trim(&mut b).unwrap());
        assert_eq!(b.duration(), None);
        assert_eq!(b.pts(), Some(ClockTime::from_mseconds(210)));
        assert!(!j.trim(&mut buffer(250_000_000, 1)).unwrap());
        let mut b = buffer(150_000_000, 1);
        b.make_mut().set_duration(ClockTime::from_mseconds(200));
        assert!(j.trim(&mut b).unwrap());
        assert_eq!(b.duration(), Some(ClockTime::from_mseconds(100)));
        let caps = gst::Caps::builder("video/x-raw")
            .field("framerate", gst::Fraction::new(25, 1))
            .build();
        let mut event = gst::event::Caps::new(&caps);
        j.event(&mut event).unwrap();
        let mut b = buffer(180_000_000, 1);
        assert!(j.trim(&mut b).unwrap());
        assert_eq!(b.duration(), Some(ClockTime::from_mseconds(20)));
    }

    #[test]
    fn audio_rounding_stays_contiguous_over_many_cuts() {
        if crate::playback::initialize_gstreamer().is_err() {
            return;
        }
        let ranges: Vec<_> = (0..32)
            .map(|i| {
                let mut r = TrimRange::new(8_000_000_000).unwrap();
                r.set_start_ns(i * 250_000_000 + 11_000);
                r.set_end_ns(i * 250_000_000 + 125_011_000);
                r
            })
            .collect();
        let mut j = Join::new(&ranges);
        j.audio = Some((48000, 2));
        let mut end = 0;
        for i in 0..800 {
            let mut b = buffer(i * 10_000_000, 480 * 2);
            if j.trim(&mut b).unwrap() {
                assert_eq!(b.pts().unwrap().nseconds(), end);
                end += b.duration().unwrap().nseconds();
            }
        }
        assert_eq!(end, 4_000_000_000);
    }
}
