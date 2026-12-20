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
        }
    }

    fn event(&mut self, event: &mut gst::Event) -> Result<bool, &'static str> {
        match event.view() {
            gst::EventView::Segment(s) => {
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
                    self.audio = Some((rate as u64, channels as usize * bytes));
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
            (kept as u64 * 1_000_000_000 + rate / 2) / rate
        } else {
            let end = start.saturating_add(buffer.duration().map_or(1, |t| t.nseconds()));
            let kept = end.min(span.end).saturating_sub(start.max(span.start));
            if kept == 0 {
                return Ok(false);
            }
            kept
        };
        let b = buffer.make_mut();
        b.set_pts(ClockTime::from_nseconds(output));
        b.set_dts(None);
        b.set_duration(ClockTime::from_nseconds(duration));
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
