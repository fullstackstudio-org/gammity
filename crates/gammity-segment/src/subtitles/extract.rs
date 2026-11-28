//! [`Extractor`]: finds the subtitle sources of a program and decodes them into screen
//! updates, packet by packet.
//!
//! - Teletext: every PID the PMT lists with a teletext descriptor; its subtitle pages
//!   (`teletext_type` 2 and 5) are the available tracks, with their language.
//! - CEA-608: the first video PID (H.264, HEVC, MPEG-2). Only the start of every video PES
//!   is looked at (the SEI or user data comes before the first slice), and the caption data
//!   of the frames is reordered into presentation order before decoding (B-frames).
//! - DVB bitmap subtitles: every PID the PMT lists with a subtitling descriptor; each of
//!   its composition pages is a source. Wanted pages are decoded into display sets
//!   ([`gammity_ts::dvbsub`]) and read by the OCR service ([`gammity_ocr`]) off the stream
//!   path; [`Extractor::poll`] collects the recognised screens in display order. Without
//!   the OCR models the pages stay listed but produce nothing ([`Extractor::ocr_status`]).

use gammity_ocr::OcrClient;
use gammity_ts::cea608::{self, CcCodec, CcTriplet, Cea608Decoder, ChannelProbe};
use gammity_ts::descriptor::tag;
use gammity_ts::dvbsub::{DisplaySet, DvbSubDecoder};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::subtitle::ScreenUpdate;
use gammity_ts::teletext::{PageId, TeletextDecoder};
use gammity_ts::{Codec, KnownDescriptor, PesHeader, Pmt, TsPacket};

use super::Source;
use crate::demux::{Pes, PesDemux};
use crate::psi::PsiTracker;

/// Largest teletext PES accepted.
const MAX_TELETEXT_PES: usize = 64 << 10;
/// Largest DVB subtitle PES accepted (an HD display set with several regions).
const MAX_DVB_PES: usize = 512 << 10;
/// Bytes of a video PES looked at for caption data.
const VIDEO_HEAD: usize = 8 << 10;
/// Frames whose caption data waits for reordering at most.
const MAX_REORDER: usize = 32;
/// Caption channels count as present for this long after their last data (90 kHz).
const CC_LINGER_90K: u64 = 30 * 90_000;

/// A subtitle source the program carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    /// The source.
    pub source: Source,
    /// ISO 639-2 language from the PMT, lowercase.
    pub language: Option<String>,
    /// Subtitles for the hard of hearing (teletext type 5, DVB subtitling types 0x20..).
    pub hearing_impaired: bool,
    /// The PID it comes on.
    pub pid: u16,
}

/// A decoded change of a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceUpdate {
    /// The source.
    pub source: Source,
    /// The change.
    pub update: ScreenUpdate,
}

#[derive(Debug)]
struct TeletextPid {
    pid: u16,
    decoder: TeletextDecoder,
}

#[derive(Debug)]
struct VideoHead {
    pid: u16,
    codec: CcCodec,
    buf: Vec<u8>,
    pts: Option<u64>,
    dts: Option<u64>,
    collecting: bool,
    last_cc: u8,
}

/// What to decode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    /// Every subtitle page the PMT lists.
    pub all_teletext: bool,
    /// These pages too.
    pub pages: Vec<u16>,
    /// These caption channels (1..=4).
    pub cc: Vec<u8>,
    /// Every DVB subtitle page of the PMT (read with OCR).
    pub all_dvb: bool,
    /// These DVB subtitle sources (patterns: `pid` 0 or `composition_page` 0 match any;
    /// see [`Source::matches`]).
    pub dvb: Vec<Source>,
}

/// One DVB subtitle composition page being read.
struct DvbTrack {
    source: Source,
    decoder: DvbSubDecoder,
    client: Option<OcrClient>,
    /// PTS at which the page times out unless a new display set replaces it.
    expires: Option<u64>,
}

impl std::fmt::Debug for DvbTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvbTrack")
            .field("source", &self.source)
            .field("ocr", &self.client.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct DvbPid {
    pid: u16,
    tracks: Vec<DvbTrack>,
}

/// Finds and decodes subtitle sources; see the module documentation.
#[derive(Debug)]
pub struct Extractor {
    wanted: Wanted,
    psi: PsiTracker,
    pmt: Option<Pmt>,
    demux: PesDemux,
    pes: Vec<Pes>,
    teletext: Vec<TeletextPid>,
    video: Option<VideoHead>,
    reorder: Vec<(u64, Vec<CcTriplet>)>,
    decoders: Vec<(u8, Cea608Decoder)>,
    probe: ChannelProbe,
    /// PTS when each caption channel (CC1..CC4) was last seen.
    cc_seen: [Option<u64>; 4],
    triplets: Vec<CcTriplet>,
    available: Vec<Available>,
    dvb: Vec<DvbPid>,
    sets: Vec<DisplaySet>,
    /// Prefix of the OCR track keys (the stream id), for the shared OCR counters.
    ocr_key: String,
    /// Why OCR is not running, when a DVB page is wanted and it cannot.
    ocr_error: Option<String>,
}

impl Extractor {
    /// An extractor decoding `wanted`.
    #[must_use]
    pub fn new(wanted: Wanted) -> Self {
        let decoders = wanted
            .cc
            .iter()
            .map(|&c| (c, Cea608Decoder::new(c)))
            .collect();
        Self {
            wanted,
            psi: PsiTracker::new(),
            pmt: None,
            demux: PesDemux::new(),
            pes: Vec::new(),
            teletext: Vec::new(),
            video: None,
            reorder: Vec::new(),
            decoders,
            probe: ChannelProbe::default(),
            cc_seen: [None; 4],
            triplets: Vec::new(),
            available: Vec::new(),
            dvb: Vec::new(),
            sets: Vec::new(),
            ocr_key: String::new(),
            ocr_error: None,
        }
    }

    /// Names the stream for the OCR counters (`<key>/<pid>/<page>`); set it before the
    /// first packet.
    pub fn set_ocr_key(&mut self, key: &str) {
        self.ocr_key = key.to_owned();
    }

    /// Why OCR is not running for the wanted DVB pages (`None`: running, or nothing wanted).
    #[must_use]
    pub fn ocr_status(&self) -> Option<&str> {
        self.ocr_error.as_deref()
    }

    /// Whether any DVB subtitle page is read with OCR.
    #[must_use]
    pub fn ocr_active(&self) -> bool {
        self.dvb
            .iter()
            .any(|p| p.tracks.iter().any(|t| t.client.is_some()))
    }

    /// Appends the screens OCR finished since the last call (in display order per page);
    /// never blocks.
    pub fn poll(&mut self, out: &mut Vec<SourceUpdate>) {
        let mut updates = Vec::new();
        for p in &mut self.dvb {
            for t in &mut p.tracks {
                if let Some(c) = &mut t.client {
                    c.poll(&mut updates);
                    out.extend(updates.drain(..).map(|update| SourceUpdate {
                        source: t.source,
                        update,
                    }));
                }
            }
        }
    }

    /// Waits up to `limit` for outstanding OCR results (tests and tools).
    pub fn drain(&mut self, limit: std::time::Duration, out: &mut Vec<SourceUpdate>) {
        let mut updates = Vec::new();
        for p in &mut self.dvb {
            for t in &mut p.tracks {
                if let Some(c) = &mut t.client {
                    c.drain(limit, &mut updates);
                    out.extend(updates.drain(..).map(|update| SourceUpdate {
                        source: t.source,
                        update,
                    }));
                }
            }
        }
    }

    /// The subtitle sources of the program: teletext subtitle pages and DVB subtitles from
    /// the PMT, and the caption channels seen in the video recently.
    #[must_use]
    pub fn available(&self) -> &[Available] {
        &self.available
    }

    /// Forgets the decoding state (a discontinuity: the timestamps start over).
    pub fn reset(&mut self) {
        self.demux.reset();
        for t in &mut self.teletext {
            t.decoder.reset();
        }
        for (_, d) in &mut self.decoders {
            d.reset();
        }
        for p in &mut self.dvb {
            for t in &mut p.tracks {
                t.decoder.reset();
                t.expires = None;
            }
        }
        self.reorder.clear();
        if let Some(v) = &mut self.video {
            v.collecting = false;
            v.buf.clear();
        }
    }

    /// Feeds one packet; decoded changes are appended to `out`.
    pub fn push(&mut self, raw: &[u8; TS_PACKET_SIZE], out: &mut Vec<SourceUpdate>) {
        let packet = TsPacket::new(raw);
        let pid = packet.pid();
        if self.psi.is_psi_pid(pid) {
            self.psi.push(raw);
            if self.psi.pmt() != self.pmt.as_ref() {
                self.on_pmt();
            }
            return;
        }
        if self.video.as_ref().is_some_and(|v| v.pid == pid) {
            self.video_packet(&packet, out);
            return;
        }
        if self.dvb.iter().any(|p| p.pid == pid) {
            self.demux.push(raw, &mut self.pes);
            for pes in std::mem::take(&mut self.pes) {
                let Some(p) = self.dvb.iter_mut().find(|p| p.pid == pes.pid) else {
                    continue;
                };
                for t in &mut p.tracks {
                    // A page that timed out before this PES: clear it at its time-out.
                    if let (Some(exp), Some(pts)) = (t.expires, pes.pts)
                        && ahead(pts, exp) >= 0
                    {
                        t.expires = None;
                        if let Some(c) = &mut t.client {
                            c.submit(DisplaySet {
                                pts: exp,
                                timeout_s: 0,
                                display: Default::default(),
                                regions: Vec::new(),
                            });
                        }
                    }
                    t.decoder.push_pes(pes.pts, &pes.data, &mut self.sets);
                    for set in self.sets.drain(..) {
                        t.expires = (!set.is_empty() && set.timeout_s > 0)
                            .then(|| (set.pts + u64::from(set.timeout_s) * 90_000) & PTS_MASK);
                        if let Some(c) = &mut t.client {
                            c.submit(set);
                        }
                    }
                }
            }
            return;
        }
        if self.teletext.iter().any(|t| t.pid == pid) {
            self.demux.push(raw, &mut self.pes);
            for pes in std::mem::take(&mut self.pes) {
                if let Some(t) = self.teletext.iter_mut().find(|t| t.pid == pes.pid) {
                    let mut updates = Vec::new();
                    t.decoder.push_pes(pes.pts, &pes.data, &mut updates);
                    out.extend(updates.into_iter().map(|u| SourceUpdate {
                        source: Source::Teletext { page: u.page },
                        update: u.update,
                    }));
                }
            }
        }
    }

    fn on_pmt(&mut self) {
        self.pmt = self.psi.pmt().cloned();
        let Some(pmt) = &self.pmt else {
            self.teletext.clear();
            self.dvb.clear();
            self.video = None;
            self.demux.set_pids(&[]);
            self.refresh_available();
            return;
        };
        // Teletext PIDs and the pages to follow on each.
        let mut ttx: Vec<(u16, Vec<PageId>)> = Vec::new();
        for s in &pmt.streams {
            if s.codec() != Codec::Teletext {
                continue;
            }
            let mut pages = Vec::new();
            for d in &s.descriptors {
                if d.tag != tag::TELETEXT && d.tag != tag::VBI_TELETEXT {
                    continue;
                }
                let Ok(Some(KnownDescriptor::Teletext(entries))) = d.known() else {
                    continue;
                };
                for e in entries {
                    let page = PageId::from_descriptor(e.magazine, e.page);
                    let listed = page
                        .number()
                        .is_some_and(|n| self.wanted.pages.contains(&n));
                    if listed || (self.wanted.all_teletext && matches!(e.teletext_type, 2 | 5)) {
                        pages.push(page);
                    }
                }
            }
            ttx.push((s.pid, pages));
        }
        // Explicitly wanted pages that no descriptor lists: follow them on the first
        // teletext PID.
        for &n in &self.wanted.pages {
            let Some(page) = PageId::from_number(n) else {
                continue;
            };
            if !ttx.iter().any(|(_, p)| p.contains(&page))
                && let Some((_, p)) = ttx.first_mut()
            {
                p.push(page);
            }
        }
        ttx.retain(|(_, p)| !p.is_empty());
        let mut old = std::mem::take(&mut self.teletext);
        for (pid, mut pages) in ttx {
            pages.sort_unstable();
            pages.dedup();
            let decoder = match old
                .iter()
                .position(|t| t.pid == pid && t.decoder.pages() == pages.as_slice())
            {
                Some(i) => old.swap_remove(i).decoder,
                None => TeletextDecoder::with_pages(pages),
            };
            self.teletext.push(TeletextPid { pid, decoder });
        }
        let pids: Vec<(u16, usize)> = self
            .teletext
            .iter()
            .map(|t| (t.pid, MAX_TELETEXT_PES))
            .chain(self.dvb.iter().map(|p| (p.pid, MAX_DVB_PES)))
            .collect();
        self.demux.set_pids(&pids);
        // The first video stream, for captions.
        let video = pmt.streams.iter().find_map(|s| {
            let codec = match s.codec() {
                Codec::H264 => CcCodec::H264,
                Codec::Hevc => CcCodec::Hevc,
                Codec::Mpeg2Video | Codec::Mpeg1Video => CcCodec::Mpeg2,
                _ => return None,
            };
            Some((s.pid, codec))
        });
        let same = matches!((&self.video, video), (Some(v), Some((pid, codec))) if v.pid == pid && v.codec == codec);
        if !same {
            self.reorder.clear();
            self.video = video.map(|(pid, codec)| VideoHead {
                pid,
                codec,
                buf: Vec::new(),
                pts: None,
                dts: None,
                collecting: false,
                last_cc: 0,
            });
        }
        self.dvb_from_pmt();
        let pids: Vec<(u16, usize)> = self
            .teletext
            .iter()
            .map(|t| (t.pid, MAX_TELETEXT_PES))
            .chain(self.dvb.iter().map(|p| (p.pid, MAX_DVB_PES)))
            .collect();
        self.demux.set_pids(&pids);
        self.refresh_available();
    }

    /// Follows the wanted DVB subtitle pages of the PMT (keeping decoders and OCR clients of
    /// pages that stay).
    fn dvb_from_pmt(&mut self) {
        let Some(pmt) = &self.pmt else {
            self.dvb.clear();
            return;
        };
        let mut old = std::mem::take(&mut self.dvb);
        let mut new: Vec<DvbPid> = Vec::new();
        for s in &pmt.streams {
            for d in &s.descriptors {
                let Ok(Some(KnownDescriptor::Subtitling(entries))) = d.known() else {
                    continue;
                };
                for e in entries {
                    let source = Source::DvbSubtitle {
                        pid: s.pid,
                        composition_page: e.composition_page_id,
                    };
                    let wanted =
                        self.wanted.all_dvb || self.wanted.dvb.iter().any(|w| w.matches(&source));
                    if !wanted {
                        continue;
                    }
                    let reuse = old.iter_mut().find(|p| p.pid == s.pid).and_then(|p| {
                        p.tracks
                            .iter()
                            .position(|t| t.source == source)
                            .map(|i| p.tracks.swap_remove(i))
                    });
                    let track = match reuse {
                        Some(t) => t,
                        None => {
                            let client = match gammity_ocr::service::global() {
                                Ok(svc) => {
                                    self.ocr_error = None;
                                    Some(svc.client(&format!(
                                        "{}/{}/{}",
                                        self.ocr_key, s.pid, e.composition_page_id
                                    )))
                                }
                                Err(reason) => {
                                    self.ocr_error = Some(reason);
                                    None
                                }
                            };
                            DvbTrack {
                                source,
                                decoder: DvbSubDecoder::new(
                                    e.composition_page_id,
                                    Some(e.ancillary_page_id),
                                ),
                                client,
                                expires: None,
                            }
                        }
                    };
                    match new.iter_mut().find(|p| p.pid == s.pid) {
                        Some(p) => p.tracks.push(track),
                        None => new.push(DvbPid {
                            pid: s.pid,
                            tracks: vec![track],
                        }),
                    }
                }
            }
        }
        self.dvb = new;
    }

    fn refresh_available(&mut self) {
        let mut v = Vec::new();
        if let Some(pmt) = &self.pmt {
            for s in &pmt.streams {
                for d in &s.descriptors {
                    match d.known() {
                        Ok(Some(KnownDescriptor::Teletext(entries))) => {
                            for e in entries.iter().filter(|e| matches!(e.teletext_type, 2 | 5)) {
                                let page = PageId::from_descriptor(e.magazine, e.page);
                                let Some(number) = page.number() else {
                                    continue;
                                };
                                let source = Source::Teletext { page: number };
                                if v.iter().any(|a: &Available| a.source == source) {
                                    continue;
                                }
                                v.push(Available {
                                    source,
                                    language: language(e.language.0),
                                    hearing_impaired: e.teletext_type == 5,
                                    pid: s.pid,
                                });
                            }
                        }
                        Ok(Some(KnownDescriptor::Subtitling(entries))) => {
                            for e in entries {
                                v.push(Available {
                                    source: Source::DvbSubtitle {
                                        pid: s.pid,
                                        composition_page: e.composition_page_id,
                                    },
                                    language: language(e.language.0),
                                    hearing_impaired: (0x20..=0x2F).contains(&e.subtitling_type),
                                    pid: s.pid,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(video) = &self.video {
            for (i, seen) in self.cc_seen.iter().enumerate() {
                if seen.is_some() {
                    v.push(Available {
                        source: Source::Cea608 {
                            channel: i as u8 + 1,
                        },
                        language: None,
                        hearing_impaired: false,
                        pid: video.pid,
                    });
                }
            }
        }
        self.available = v;
    }

    fn video_packet(&mut self, packet: &TsPacket<'_>, out: &mut Vec<SourceUpdate>) {
        let Some(v) = self.video.as_mut() else { return };
        if packet.is_scrambled() || packet.tei() {
            v.collecting = false;
            return;
        }
        let Some(payload) = packet.payload() else {
            return;
        };
        let cc = packet.cc();
        if packet.pusi() {
            let finished = v
                .collecting
                .then(|| (v.pts, v.dts, std::mem::take(&mut v.buf)));
            v.collecting = false;
            v.buf.clear();
            if let Ok(h) = PesHeader::parse(payload) {
                let start = h.payload_offset;
                if let Some(es) = payload.get(start..) {
                    v.buf.extend_from_slice(es);
                    v.pts = h.pts;
                    v.dts = h.dts;
                    v.collecting = true;
                    v.last_cc = cc;
                }
            }
            if let Some((pts, dts, buf)) = finished {
                self.frame(pts, dts, &buf, out);
            }
            // The start of the new PES may already be enough; it is scanned when it ends.
            return;
        }
        if !v.collecting {
            return;
        }
        if cc != (v.last_cc + 1) & 0x0F {
            v.collecting = false;
            return;
        }
        v.last_cc = cc;
        let room = VIDEO_HEAD.saturating_sub(v.buf.len());
        v.buf.extend_from_slice(&payload[..payload.len().min(room)]);
    }

    /// The start of one video PES: caption data into the reorder buffer, frames whose turn
    /// has come into the decoders.
    fn frame(
        &mut self,
        pts: Option<u64>,
        dts: Option<u64>,
        es: &[u8],
        out: &mut Vec<SourceUpdate>,
    ) {
        let Some(v) = &self.video else { return };
        let Some(pts) = pts else { return };
        self.triplets.clear();
        cea608::extract(v.codec, es, &mut self.triplets);
        let mut changed = false;
        for t in &self.triplets {
            let before = self.probe.seen();
            self.probe.push(t);
            if self.probe.seen() != before {
                changed = true;
            }
        }
        let seen = self.probe.seen();
        self.probe.clear();
        for (i, slot) in self.cc_seen.iter_mut().enumerate() {
            if seen & 1 << i != 0 {
                changed |= slot.is_none();
                *slot = Some(pts);
            } else if let Some(last) = *slot {
                let age = pts.wrapping_sub(last) & ((1 << 33) - 1);
                if age > CC_LINGER_90K && age < 1 << 32 {
                    *slot = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.refresh_available();
        }
        if self.decoders.is_empty() {
            return;
        }
        if !self.triplets.is_empty() {
            self.reorder.push((pts, std::mem::take(&mut self.triplets)));
        }
        // A frame may be decoded once a frame with a DTS at or after its PTS arrived:
        // every frame presented before it has been decoded by then.
        let clock = dts.unwrap_or(pts);
        self.reorder.sort_by_key(|(p, _)| ahead(*p, clock));
        let mut ready = Vec::new();
        while let Some((p, _)) = self.reorder.first() {
            if ahead(*p, clock) > 0 && self.reorder.len() <= MAX_REORDER {
                break;
            }
            ready.push(self.reorder.remove(0));
        }
        for (p, triplets) in ready {
            for (channel, d) in &mut self.decoders {
                let mut updates = Vec::new();
                for t in &triplets {
                    d.push(t, p, &mut updates);
                }
                d.end_frame(p, &mut updates);
                out.extend(updates.into_iter().map(|u| SourceUpdate {
                    source: Source::Cea608 { channel: *channel },
                    update: u,
                }));
            }
        }
    }
}

/// Signed distance from `clock` to `pts` on the 33-bit clock (positive: `pts` is later).
fn ahead(pts: u64, clock: u64) -> i64 {
    let d = pts.wrapping_sub(clock) & ((1 << 33) - 1);
    if d >= 1 << 32 {
        d as i64 - (1 << 33)
    } else {
        d as i64
    }
}

const PTS_MASK: u64 = (1 << 33) - 1;

fn language(code: [u8; 3]) -> Option<String> {
    let s: String = code
        .iter()
        .map(|&b| char::from(b).to_ascii_lowercase())
        .collect();
    (s.len() == 3 && s.bytes().all(|b| b.is_ascii_lowercase()) && s != "und").then_some(s)
}
