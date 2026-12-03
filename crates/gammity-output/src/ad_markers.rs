//! SCTE-35 ad markers of the segmented outputs (HLS `ad_markers`, DASH `ad_markers`,
//! `split_at_cues`): the glue between the output task, the cutter and the play endpoint.
//!
//! The output task feeds every chunk to [`AdMarkers::push`] before the cutter sees it (so a
//! split point is known before the keyframe it belongs to is cut) and reports every finished
//! segment with its sequence number to [`AdMarkers::on_segment`]. The endpoint reads the
//! shared [`CueTimeline`] when it renders a playlist or manifest. See
//! [`gammity_segment::scte35`].

use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use gammity_config::model::{DashAdMarkers, HlsAdMarkers};
use gammity_segment::scte35::{CueTimeline, CueTracker, HlsMarkers, SegmentMarks};
use gammity_segment::{Cutter, Segment};

/// Marks are kept for this many segments beyond the window.
const MARGIN: usize = 8;

/// The HLS marker style of an output config.
pub(crate) fn hls_style(cfg: HlsAdMarkers) -> HlsMarkers {
    match cfg {
        HlsAdMarkers::None => HlsMarkers::None,
        HlsAdMarkers::Daterange => HlsMarkers::Daterange,
        HlsAdMarkers::Cue => HlsMarkers::Cue,
        HlsAdMarkers::Both => HlsMarkers::Both,
    }
}

/// Whether a DASH output carries events.
pub(crate) fn dash_events(cfg: DashAdMarkers) -> bool {
    cfg == DashAdMarkers::EventStream
}

/// The marks of the segments, shared with the endpoint.
#[derive(Debug, Clone)]
pub(crate) struct SharedTimeline(Arc<RwLock<CueTimeline>>);

impl SharedTimeline {
    /// The marks of segment `sequence`.
    pub(crate) fn marks(&self, sequence: u64) -> Option<Arc<SegmentMarks>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .marks(sequence)
    }

    /// The ids of the `EXT-X-DATERANGE` tags of the (at most [`MARGIN`]) segments before
    /// `first` whose marks are still kept: the date ranges that left a playlist starting at
    /// `first` recently (`RECENTLY-REMOVED-DATERANGES` of a playlist delta update; ids still
    /// in the playlist are dropped by [`gammity_segment::hls_delta::delta`]). Clients ask for a
    /// delta update only with a copy no older than half the skip boundary (three target
    /// durations), well within the margin.
    pub(crate) fn recent_daterange_ids(&self, first: u64) -> Vec<String> {
        let mut ids = Vec::new();
        for sequence in first.saturating_sub(MARGIN as u64)..first {
            if let Some(m) = self.marks(sequence) {
                ids.extend(
                    gammity_segment::hls_delta::daterange_ids(&m.daterange_tags).map(str::to_owned),
                );
            }
        }
        ids
    }

    /// The HLS lines before segment `sequence` in `style`.
    pub(crate) fn hls_lines(&self, sequence: u64, style: HlsMarkers) -> String {
        self.marks(sequence)
            .map(|m| m.hls_lines(style))
            .unwrap_or_default()
    }
}

/// Finds cues, places them on segments, gives the cutter its split points.
#[derive(Debug)]
pub(crate) struct AdMarkers {
    tracker: CueTracker,
    timeline: SharedTimeline,
    split: bool,
    cues: Vec<gammity_segment::scte35::SegmentCue>,
}

impl AdMarkers {
    /// Markers for a window of `window` segments; `split` asks the cutter to cut at cues.
    pub(crate) fn new(window: usize, split: bool) -> Self {
        Self {
            tracker: CueTracker::new(),
            timeline: SharedTimeline(Arc::new(RwLock::new(CueTimeline::new(window + MARGIN)))),
            split,
            cues: Vec::new(),
        }
    }

    /// Markers that write into an existing timeline (an on-demand output starting again).
    pub(crate) fn resume(timeline: SharedTimeline, split: bool) -> Self {
        Self {
            tracker: CueTracker::new(),
            timeline,
            split,
            cues: Vec::new(),
        }
    }

    /// The shared marks.
    pub(crate) fn timeline(&self) -> SharedTimeline {
        self.timeline.clone()
    }

    /// Looks for cues in a chunk (before the cutter gets it).
    pub(crate) fn push(&mut self, data: &[u8], cutter: &mut Cutter) {
        self.tracker.push(data, &mut self.cues);
        if self.cues.is_empty() {
            return;
        }
        let mut timeline = self
            .timeline
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for cue in self.cues.drain(..) {
            tracing::debug!(pts = cue.pts, kind = ?cue.kind, "SCTE-35 cue for the segmenter");
            if self.split {
                cutter.add_split_point(cue.pts);
            }
            timeline.add_cue(cue);
        }
    }

    /// A segment was finished and got `sequence`.
    pub(crate) fn on_segment(&self, sequence: u64, segment: &Segment) {
        self.timeline
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .on_segment(sequence, segment, SystemTime::now());
    }
}
