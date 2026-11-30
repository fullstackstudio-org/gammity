//! Cues for the subtitle burn-in: what the source shows as subtitles, as the renderer needs it.
//!
//! [`CueTap`] looks at the stream that is fed to ffmpeg and reports
//!
//! - the screens of teletext subtitle pages and CEA-608 captions (the extractor of the
//!   segmenter decodes them to styled text, drawn later with the font of the burn-in), and
//! - the bitmaps of DVB subtitles (decoded to region bitmaps, composited as they are, scaled to
//!   the rendition; no OCR is involved),
//!
//! each with the PTS it takes effect at. Which source a burn-in follows is decided by
//! [`choose`] from the tracks the PMT lists.

use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::subtitles::{Available, Extractor, Source, SourceUpdate, Wanted};
use gammity_ts::TsPacket;
use gammity_ts::dvbsub::{DisplaySet, DvbSubDecoder};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::subtitle::ScreenUpdate;

/// Largest DVB subtitle PES accepted (an HD display set with several regions).
const MAX_DVB_PES: usize = 512 << 10;
const PTS_MASK: u64 = (1 << 33) - 1;

/// A change of what a source shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CueEvent {
    /// A text screen (teletext, CEA-608); an empty screen clears.
    Screen {
        /// The source.
        source: Source,
        /// The change, with its PTS.
        update: ScreenUpdate,
    },
    /// A DVB subtitle page (no regions: clears).
    Bitmap {
        /// The source.
        source: Source,
        /// The page.
        set: DisplaySet,
    },
}

impl CueEvent {
    /// The source the event comes from.
    #[must_use]
    pub fn source(&self) -> Source {
        match self {
            Self::Screen { source, .. } | Self::Bitmap { source, .. } => *source,
        }
    }

    /// The PTS the change takes effect at.
    #[must_use]
    pub fn pts(&self) -> u64 {
        match self {
            Self::Screen { update, .. } => update.pts,
            Self::Bitmap { set, .. } => set.pts,
        }
    }
}

/// The source a burn-in with `track` (`auto` or a language code) follows: `auto` takes the
/// first teletext or DVB subtitle track and falls back to a caption channel; a language takes
/// the first track in that language.
#[must_use]
pub fn choose(available: &[Available], track: &str) -> Option<Source> {
    if track == "auto" {
        return available
            .iter()
            .find(|a| !matches!(a.source, Source::Cea608 { .. }))
            .or_else(|| available.first())
            .map(|a| a.source);
    }
    available
        .iter()
        .find(|a| a.language.as_deref() == Some(track))
        .map(|a| a.source)
}

#[derive(Debug)]
struct DvbTrack {
    source: Source,
    pid: u16,
    decoder: DvbSubDecoder,
    /// PTS the page on screen times out at.
    expires: Option<u64>,
}

/// Follows the subtitle sources of a stream; see the module documentation.
#[derive(Debug)]
pub struct CueTap {
    extractor: Extractor,
    demux: PesDemux,
    dvb: Vec<DvbTrack>,
    available: Vec<Available>,
    updates: Vec<SourceUpdate>,
    pes: Vec<Pes>,
    sets: Vec<DisplaySet>,
}

impl Default for CueTap {
    fn default() -> Self {
        Self::new()
    }
}

/// Signed distance on the 33-bit clock.
fn ahead(a: u64, b: u64) -> i64 {
    super::inject::ahead(a, b)
}

impl CueTap {
    /// A tap that decodes every teletext subtitle page, CC1 and every DVB subtitle page the
    /// PMT lists.
    #[must_use]
    pub fn new() -> Self {
        Self {
            extractor: Extractor::new(Wanted {
                all_teletext: true,
                cc: vec![1],
                ..Wanted::default()
            }),
            demux: PesDemux::new(),
            dvb: Vec::new(),
            available: Vec::new(),
            updates: Vec::new(),
            pes: Vec::new(),
            sets: Vec::new(),
        }
    }

    /// The tracks the PMT lists (and the caption channels seen in the video).
    #[must_use]
    pub fn available(&self) -> &[Available] {
        &self.available
    }

    /// Feeds the packets of a chunk; changes are appended to `out`. Returns whether the list
    /// of tracks changed.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<CueEvent>) -> bool {
        for raw in chunk.as_chunks::<TS_PACKET_SIZE>().0 {
            self.extractor.push(raw, &mut self.updates);
            let pid = TsPacket::new(raw).pid();
            if self.dvb.iter().any(|t| t.pid == pid) {
                self.demux.push(raw, &mut self.pes);
            }
        }
        out.extend(self.updates.drain(..).map(|u| CueEvent::Screen {
            source: u.source,
            update: u.update,
        }));
        for pes in std::mem::take(&mut self.pes) {
            for t in self.dvb.iter_mut().filter(|t| t.pid == pes.pid) {
                t.decoder.push_pes(pes.pts, &pes.data, &mut self.sets);
                for set in self.sets.drain(..) {
                    t.expires = (!set.is_empty() && set.timeout_s > 0)
                        .then(|| (set.pts + u64::from(set.timeout_s) * 90_000) & PTS_MASK);
                    out.push(CueEvent::Bitmap {
                        source: t.source,
                        set,
                    });
                }
            }
        }
        let now = self.extractor.available();
        if now == self.available.as_slice() {
            return false;
        }
        self.available = now.to_vec();
        self.sync_dvb();
        true
    }

    /// Clears DVB pages whose time-out has passed at stream time `now`.
    pub fn tick(&mut self, now: u64, out: &mut Vec<CueEvent>) {
        for t in &mut self.dvb {
            if let Some(exp) = t.expires
                && ahead(now, exp) >= 0
            {
                t.expires = None;
                out.push(CueEvent::Bitmap {
                    source: t.source,
                    set: DisplaySet {
                        pts: exp,
                        timeout_s: 0,
                        display: gammity_ts::dvbsub::DisplayDefinition::default(),
                        regions: Vec::new(),
                    },
                });
            }
        }
    }

    /// Follows the DVB subtitle pages of the PMT.
    fn sync_dvb(&mut self) {
        let mut old = std::mem::take(&mut self.dvb);
        for a in &self.available {
            let Source::DvbSubtitle {
                pid,
                composition_page,
            } = a.source
            else {
                continue;
            };
            let track = match old.iter().position(|t| t.source == a.source) {
                Some(i) => old.swap_remove(i),
                None => DvbTrack {
                    source: a.source,
                    pid,
                    decoder: DvbSubDecoder::new(composition_page, None),
                    expires: None,
                },
            };
            self.dvb.push(track);
        }
        let mut pids: Vec<(u16, usize)> = self.dvb.iter().map(|t| (t.pid, MAX_DVB_PES)).collect();
        pids.sort_unstable();
        pids.dedup();
        self.demux.set_pids(&pids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avail(source: Source, language: Option<&str>) -> Available {
        Available {
            source,
            language: language.map(str::to_owned),
            hearing_impaired: false,
            pid: 0x100,
        }
    }

    #[test]
    fn auto_prefers_a_subtitle_track_over_captions() {
        let tt = Source::Teletext { page: 888 };
        let cc = Source::Cea608 { channel: 1 };
        let dvb = Source::DvbSubtitle {
            pid: 0x200,
            composition_page: 1,
        };
        let list = [
            avail(cc, None),
            avail(tt, Some("nld")),
            avail(dvb, Some("eng")),
        ];
        assert_eq!(choose(&list, "auto"), Some(tt));
        assert_eq!(choose(&list, "eng"), Some(dvb));
        assert_eq!(choose(&list, "nld"), Some(tt));
        assert_eq!(choose(&list, "deu"), None);
        assert_eq!(choose(&[avail(cc, None)], "auto"), Some(cc));
        assert_eq!(choose(&[], "auto"), None);
    }
}
