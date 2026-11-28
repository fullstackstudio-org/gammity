//! Subtitles for the segmented outputs: teletext and CEA-608 turned into timed cues, cut
//! along the media segments and serialized per output format.
//!
//! The layers are kept apart so new sources and formats plug in on their own:
//!
//! 1. Sources ([`extract`]): the [`Extractor`] decodes the subtitle sources of the program
//!    (teletext pages, CEA-608 channels) into screen updates
//!    ([`gammity_ts::subtitle::ScreenUpdate`], the format-neutral model).
//! 2. Buffering and timing ([`SubtitlePipeline`]): per source, updates become cues
//!    ([`gammity_ts::subtitle::Cue`]); for every media segment the cues that overlap it are
//!    cut to the segment ([`WindowCue`], times relative to the segment start) and kept in a
//!    [`SubtitleStore`] as a [`SubtitleSegment`] with the same sequence number and duration
//!    as the media segment.
//! 3. Serializers: [`webvtt`] (WebVTT segments for HLS, with `X-TIMESTAMP-MAP`) and
//!    [`wvtt`] (WebVTT in fragmented MP4, ISO/IEC 14496-30, for DASH). They only read
//!    stored segments.
//!
//! A segment's subtitles are cut one media segment later than the segment itself: in a
//! broadcast multiplex the subtitle packets travel up to a second behind the pictures they
//! belong with (video is sent ahead of its presentation time, teletext close to it), so the
//! subtitles of segment N are complete only once segment N+1 has been read. Subtitle
//! playlists therefore end one segment before the media playlists.
//!
//! Timing: a [`Window`] maps a media segment onto the output's timeline. For HLS with TS
//! segments that timeline is the stream's own PTS; for CMAF (HLS-fMP4 and DASH) it is the
//! packager's continuous timeline, and the window carries the offset between the two.

pub mod extract;
pub mod store;
pub mod webvtt;
pub mod wvtt;

use std::sync::Arc;

use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::subtitle::{Cue, Screen, ScreenUpdate};

pub use self::extract::{Available, Extractor, SourceUpdate, Wanted};
pub use self::store::{SubtitleStore, SubtitleStoreConfig};
use crate::cutter::Segment;

/// The 33-bit PTS clock.
const PTS_MASK: u64 = (1 << 33) - 1;
/// A cue that stays on screen longer than this without a change is ended (a page that is
/// never erased should not hang on forever), 90 kHz.
const MAX_CUE_90K: u64 = 30 * 90_000;

/// Where subtitles come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// A teletext subtitle page (`888`).
    Teletext {
        /// Three-digit page number.
        page: u16,
    },
    /// A CEA-608 caption channel (1..=4 for CC1..CC4).
    Cea608 {
        /// Channel.
        channel: u8,
    },
    /// DVB bitmap subtitles (detected only; no text without OCR).
    DvbSubtitle {
        /// The PID.
        pid: u16,
        /// `composition_page_id`.
        composition_page: u16,
    },
}

impl Source {
    /// Short description: `teletext 888`, `CC1`, `DVB subtitles`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Teletext { page } => format!("teletext {page}"),
            Self::Cea608 { channel } => format!("CC{channel}"),
            Self::DvbSubtitle { .. } => "DVB subtitles".to_owned(),
        }
    }

    /// Whether this source can be turned into text.
    #[must_use]
    pub fn is_text(&self) -> bool {
        !matches!(self, Self::DvbSubtitle { .. })
    }

    fn suffix(&self) -> String {
        match self {
            Self::Teletext { page } => page.to_string(),
            Self::Cea608 { channel } => format!("CC{channel}"),
            Self::DvbSubtitle { pid, .. } => format!("PID {pid}"),
        }
    }
}

/// One subtitle track asked for in the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackSpec {
    /// The source.
    pub source: Source,
    /// Language (ISO 639-2) to announce; the one from the PMT when absent.
    pub language: Option<String>,
}

/// Which subtitle tracks an output offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Selection {
    /// Every teletext subtitle page of the PMT, plus CC1 when the video carries it.
    #[default]
    Auto,
    /// No subtitles.
    Off,
    /// These tracks, in this order (also when the stream does not carry them yet: their
    /// segments are then empty).
    Tracks(Vec<TrackSpec>),
}

impl Selection {
    fn wanted(&self) -> Wanted {
        match self {
            Self::Off => Wanted::default(),
            Self::Auto => Wanted {
                all_teletext: true,
                pages: Vec::new(),
                cc: vec![1],
            },
            Self::Tracks(list) => Wanted {
                all_teletext: false,
                pages: list
                    .iter()
                    .filter_map(|t| match t.source {
                        Source::Teletext { page } => Some(page),
                        _ => None,
                    })
                    .collect(),
                cc: list
                    .iter()
                    .filter_map(|t| match t.source {
                        Source::Cea608 { channel } => Some(channel),
                        _ => None,
                    })
                    .collect(),
            },
        }
    }
}

/// A subtitle track of an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleTrack {
    /// Logical name, stable for the output's lifetime: `sub0`, `sub1`, ...
    pub name: String,
    /// Where it comes from.
    pub source: Source,
    /// ISO 639-2 language, lowercase.
    pub language: Option<String>,
    /// Display name: the language's own name (`Nederlands`), else the ISO 639 code, else
    /// the source (`CC1`); made unique within the output.
    pub label: String,
    /// Subtitles for the hard of hearing.
    pub hearing_impaired: bool,
}

impl SubtitleTrack {
    /// The language as an RFC 5646 tag (`nl` for `nld`), for HLS and DASH.
    #[must_use]
    pub fn language_tag(&self) -> Option<String> {
        self.language.as_deref().map(language_tag)
    }
}

/// ISO 639-2 codes (both forms) with their ISO 639-1 code and native name.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("nld", "nl", "Nederlands"),
    ("dut", "nl", "Nederlands"),
    ("eng", "en", "English"),
    ("deu", "de", "Deutsch"),
    ("ger", "de", "Deutsch"),
    ("fra", "fr", "Français"),
    ("fre", "fr", "Français"),
    ("spa", "es", "Español"),
    ("ita", "it", "Italiano"),
    ("por", "pt", "Português"),
    ("swe", "sv", "Svenska"),
    ("nor", "no", "Norsk"),
    ("dan", "da", "Dansk"),
    ("fin", "fi", "Suomi"),
    ("pol", "pl", "Polski"),
    ("ces", "cs", "Čeština"),
    ("cze", "cs", "Čeština"),
    ("slk", "sk", "Slovenčina"),
    ("slo", "sk", "Slovenčina"),
    ("hun", "hu", "Magyar"),
    ("tur", "tr", "Türkçe"),
    ("ron", "ro", "Română"),
    ("rum", "ro", "Română"),
    ("hrv", "hr", "Hrvatski"),
    ("srp", "sr", "Srpski"),
    ("slv", "sl", "Slovenščina"),
    ("est", "et", "Eesti"),
    ("lav", "lv", "Latviešu"),
    ("lit", "lt", "Lietuvių"),
    ("ell", "el", "Ελληνικά"),
    ("gre", "el", "Ελληνικά"),
    ("rus", "ru", "Русский"),
    ("ukr", "uk", "Українська"),
    ("ara", "ar", "العربية"),
    ("fry", "fy", "Frysk"),
];

/// The native name of an ISO 639-2 language, if known.
#[must_use]
pub fn language_name(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|l| l.0 == code).map(|l| l.2)
}

/// An ISO 639-2 code as an RFC 5646 tag: the ISO 639-1 code when there is one.
#[must_use]
pub fn language_tag(code: &str) -> String {
    LANGUAGES
        .iter()
        .find(|l| l.0 == code)
        .map_or_else(|| code.to_owned(), |l| l.1.to_owned())
}

/// A cue cut to a window: times in 90 kHz ticks from the window start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowCue {
    /// Start, from the window start.
    pub start: u64,
    /// End, from the window start (at most the window duration).
    pub end: u64,
    /// What is shown.
    pub screen: Screen,
}

/// A media segment as the subtitles see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The stream PTS (33 bits) the segment starts at.
    pub raw_start: u64,
    /// Duration, 90 kHz.
    pub duration_90k: u64,
    /// The same instant on the output's timeline (90 kHz): the PTS itself for TS segments,
    /// the packager's timeline for CMAF.
    pub local_start: u64,
    /// Playlists mark a discontinuity before this segment (TS: the cutter's flag; CMAF: a
    /// new period).
    pub discontinuity: bool,
}

/// The subtitles of one media segment, for every track of the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleSegment {
    /// Sequence number (that of the media segment).
    pub sequence: u64,
    /// Duration, 90 kHz (that of the media segment).
    pub duration_90k: u64,
    /// Start on the output's timeline, 90 kHz.
    pub local_start: u64,
    /// The segment starts a new timeline.
    pub discontinuity: bool,
    /// Discontinuities up to and including this segment (HLS discontinuity sequence).
    pub discontinuities: u64,
    /// Cues per track (index as in [`SubtitleStore::tracks`]; tracks added later have no
    /// entry, which means no cues).
    pub cues: Vec<Vec<WindowCue>>,
}

impl SubtitleSegment {
    /// The cues of track `index`.
    #[must_use]
    pub fn track_cues(&self, index: usize) -> &[WindowCue] {
        self.cues.get(index).map_or(&[], Vec::as_slice)
    }
}

/// Signed distance from `from` to `to` on the 33-bit clock.
fn ahead(to: u64, from: u64) -> i64 {
    let d = to.wrapping_sub(from) & PTS_MASK;
    if d >= 1 << 32 {
        d as i64 - (1 << 33)
    } else {
        d as i64
    }
}

/// Turns the screen updates of one source into cues.
#[derive(Debug, Default)]
struct CueBuffer {
    open: Option<(u64, Screen)>,
    closed: Vec<Cue>,
}

impl CueBuffer {
    fn update(&mut self, u: ScreenUpdate) {
        if let Some((start, screen)) = &self.open {
            if *screen == u.screen {
                return;
            }
            let start = *start;
            if ahead(u.pts, start) > 0 {
                let end = if ahead(u.pts, start) > MAX_CUE_90K as i64 {
                    (start + MAX_CUE_90K) & PTS_MASK
                } else {
                    u.pts
                };
                if let Some((_, screen)) = self.open.take() {
                    self.closed.push(Cue { start, end, screen });
                }
            }
        }
        self.open = (!u.screen.is_empty()).then_some((u.pts, u.screen));
    }

    /// The cues overlapping `w`, cut to it.
    fn window(&self, w: &Window) -> Vec<WindowCue> {
        let dur = w.duration_90k as i64;
        let open = self.open.as_ref().map(|(start, screen)| {
            let limit = (*start + MAX_CUE_90K) & PTS_MASK;
            let end = (w.raw_start + w.duration_90k) & PTS_MASK;
            let end = if ahead(end, limit) > 0 { limit } else { end };
            (*start, end, screen)
        });
        let mut out: Vec<WindowCue> = self
            .closed
            .iter()
            .map(|c| (c.start, c.end, &c.screen))
            .chain(open)
            .filter_map(|(start, end, screen)| {
                let s = ahead(start, w.raw_start).max(0);
                let e = ahead(end, w.raw_start).min(dur);
                (e > s).then(|| WindowCue {
                    start: s as u64,
                    end: e as u64,
                    screen: screen.clone(),
                })
            })
            .collect();
        out.sort_by_key(|c| c.start);
        out
    }

    /// Drops the cues that end before `t`.
    fn prune(&mut self, t: u64) {
        self.closed.retain(|c| ahead(c.end, t) > 0);
    }

    fn clear(&mut self) {
        self.open = None;
        self.closed.clear();
    }
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    sequence: u64,
    window: Window,
}

/// Decodes, times and stores the subtitles of one output; see the module documentation.
#[derive(Debug)]
pub struct SubtitlePipeline {
    selection: Selection,
    extractor: Extractor,
    buffers: Vec<(Source, CueBuffer)>,
    pending: Option<Pending>,
    store: Arc<SubtitleStore>,
    updates: Vec<SourceUpdate>,
}

impl SubtitlePipeline {
    /// A pipeline for `selection` storing into `store`.
    #[must_use]
    pub fn new(selection: Selection, store: Arc<SubtitleStore>) -> Self {
        let extractor = Extractor::new(selection.wanted());
        let mut p = Self {
            selection,
            extractor,
            buffers: Vec::new(),
            pending: None,
            store,
            updates: Vec::new(),
        };
        p.refresh_tracks();
        p
    }

    /// The store.
    #[must_use]
    pub fn store(&self) -> &Arc<SubtitleStore> {
        &self.store
    }

    /// The subtitle sources the stream carries (also those the selection leaves out).
    #[must_use]
    pub fn available(&self) -> &[Available] {
        self.extractor.available()
    }

    /// Feeds a finished media segment numbered `sequence`. `window` places it on the
    /// output's timeline (`None` when the segment is not published, for example while the
    /// CMAF packager waits for parameter sets).
    pub fn push(&mut self, segment: &Segment, sequence: u64, window: Option<Window>) {
        if segment.discontinuity {
            self.flush();
            self.extractor.reset();
            for (_, b) in &mut self.buffers {
                b.clear();
            }
        }
        for part in &segment.parts {
            for raw in part.as_chunks::<TS_PACKET_SIZE>().0 {
                self.extractor.push(raw, &mut self.updates);
            }
        }
        for u in std::mem::take(&mut self.updates) {
            match self.buffers.iter_mut().find(|(s, _)| *s == u.source) {
                Some((_, b)) => b.update(u.update),
                None => {
                    let mut b = CueBuffer::default();
                    b.update(u.update);
                    self.buffers.push((u.source, b));
                }
            }
        }
        self.refresh_tracks();
        self.flush();
        self.pending = window.map(|window| Pending { sequence, window });
    }

    /// Stores the subtitles of the pending segment.
    fn flush(&mut self) {
        let Some(p) = self.pending.take() else { return };
        let tracks = self.store.tracks();
        let cues = tracks
            .iter()
            .map(|t| {
                self.buffers
                    .iter()
                    .find(|(s, _)| *s == t.source)
                    .map(|(_, b)| b.window(&p.window))
                    .unwrap_or_default()
            })
            .collect();
        self.store.push(SubtitleSegment {
            sequence: p.sequence,
            duration_90k: p.window.duration_90k,
            local_start: p.window.local_start,
            discontinuity: p.window.discontinuity,
            discontinuities: 0,
            cues,
        });
        let end = (p.window.raw_start + p.window.duration_90k) & PTS_MASK;
        for (_, b) in &mut self.buffers {
            b.prune(end);
        }
    }

    /// Adds the tracks the selection asks for and the stream now offers.
    fn refresh_tracks(&mut self) {
        let available = self.extractor.available();
        let lang_of = |source: &Source| {
            available
                .iter()
                .find(|a| a.source == *source)
                .map(|a| (a.language.clone(), a.hearing_impaired))
        };
        let wanted: Vec<(Source, Option<String>, bool)> = match &self.selection {
            Selection::Off => Vec::new(),
            Selection::Auto => available
                .iter()
                .filter(|a| match a.source {
                    Source::Teletext { .. } => true,
                    Source::Cea608 { channel } => channel == 1,
                    Source::DvbSubtitle { .. } => false,
                })
                .map(|a| (a.source, a.language.clone(), a.hearing_impaired))
                .collect(),
            Selection::Tracks(list) => list
                .iter()
                .map(|t| {
                    let (lang, hi) = lang_of(&t.source).unwrap_or((None, false));
                    (t.source, t.language.clone().or(lang), hi)
                })
                .collect(),
        };
        self.store.add_tracks(&wanted);
    }
}

/// Builds the label of a new track, unique among `existing`.
fn label(
    source: &Source,
    language: Option<&str>,
    hearing_impaired: bool,
    existing: &[SubtitleTrack],
) -> String {
    let base = language
        .map(|l| language_name(l).map_or_else(|| l.to_owned(), str::to_owned))
        .unwrap_or_else(|| source.describe());
    let taken = |s: &str| existing.iter().any(|t| t.label == s);
    if !taken(&base) {
        return base;
    }
    let with = if hearing_impaired {
        format!("{base} (hard of hearing)")
    } else {
        format!("{base} ({})", source.suffix())
    };
    if !taken(&with) {
        return with;
    }
    format!("{base} ({})", source.suffix())
}

#[cfg(test)]
mod tests;
