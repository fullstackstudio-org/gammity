//! Putting the overlay planes into the stream that is fed to ffmpeg (AD-62).
//!
//! A plane travels as a DVB subtitle stream (EN 300 743) added to the MPEG-TS on ffmpeg's
//! stdin: one extra PID per rendition that burns text, announced by a rewritten PMT. ffmpeg
//! decodes it like any subtitle stream and, in the filter graph, turns it into video frames
//! (`sub2video`) that the overlay filter blends over the rendition. Because the plane is part
//! of the same input, its timestamps are the source PTS: a change shows from the PTS the
//! injector stamps on it, whatever the worker's own latency, and the heartbeat of the video
//! keeps the overlay filter from waiting for a plane that has nothing new.
//!
//! The injector is a pure packet transform: [`Injector::push`] copies the packets of a chunk,
//! replaces the PMT section by a copy with the plane PIDs added, remembers the PTS of the
//! video, and appends the plane pages the renderer has queued in the [`Outbox`] as PES packets.
//! Pages are stamped `video PTS + lead` unless the renderer asks for a later time (a subtitle
//! cue of the source), so a change applies to the next frames ffmpeg decodes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use gammity_ts::descriptor::{Descriptor, tag};
use gammity_ts::dvbsub::DisplayDefinition;
use gammity_ts::dvbsub::encode::{self as dvb_encode, Region};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::pat::Pat;
use gammity_ts::psi::pmt::{Pmt, PmtStream};
use gammity_ts::{Codec, PesHeader, SectionAssembler, SectionPacketizer, TsPacket};

/// Composition page of every plane stream.
const PAGE: u16 = 1;
/// Page time-out in seconds. Pages are refreshed well before it runs out.
const TIMEOUT_S: u8 = 60;
/// A page is sent again after this long of stream time, so the picture never loses it.
const REFRESH_90K: u64 = 30 * 90_000;
/// Right after the start the current page is sent every 200 ms for 3 s: ffmpeg decides the
/// canvas of the plane while it probes the input.
const PRIME_EVERY_90K: u64 = 18_000;
const PRIME_FOR_90K: u64 = 3 * 90_000;
/// A change is stamped this far ahead of the video (40 ms).
pub const LEAD_90K: u64 = 3_600;
/// How long the stream is held back while subtitles are burned in: a subtitle cue often reaches
/// gammity after the video of its PTS (video is sent well ahead of its presentation time, a
/// teletext page is sent about when it is shown). The cue is read when it arrives and the
/// picture reaches ffmpeg this much later, so the cue is in front of the frames it belongs to.
pub const SUBTITLE_HOLD_90K: u64 = 90_000;
/// A held packet is released at once when the stream clock jumped by more than this (a
/// restart of the source; B-frames only move it by a few frames).
const CLOCK_JUMP_90K: i64 = 5 * 90_000;
const PTS_MASK: u64 = (1 << 33) - 1;

/// One plane stream to add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneSpec {
    /// PID of the stream.
    pub pid: u16,
    /// Width of the picture it covers.
    pub width: u32,
    /// Height of the picture it covers.
    pub height: u32,
}

/// What the renderer wants shown on a plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUpdate {
    /// The plane.
    pub pid: u16,
    /// Everything that is visible on it from now on (empty: nothing).
    pub regions: Vec<Region>,
    /// PTS the page takes effect at, for a change tied to the picture (a subtitle cue). The
    /// injector never stamps a page earlier than the video it has passed on.
    pub at: Option<u64>,
}

/// Where the renderer leaves page updates for the injector.
#[derive(Debug, Default)]
pub struct Outbox {
    pages: Mutex<Vec<PageUpdate>>,
}

impl Outbox {
    /// Queues an update.
    pub fn push(&self, page: PageUpdate) {
        self.pages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(page);
    }

    fn take(&self) -> Vec<PageUpdate> {
        std::mem::take(&mut *self.pages.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Debug)]
struct Plane {
    spec: PlaneSpec,
    cc: u8,
    version: u8,
    /// The regions on screen.
    regions: Vec<Region>,
    /// Stream time of the last page that went out.
    last_sent: Option<u64>,
}

/// Signed distance on the 33-bit clock: positive when `a` is later than `b`.
#[must_use]
pub fn ahead(a: u64, b: u64) -> i64 {
    let d = a.wrapping_sub(b) & PTS_MASK;
    if d >= 1 << 32 {
        d as i64 - (1 << 33)
    } else {
        d as i64
    }
}

/// Packetizes a PES into TS packets on `pid`, stuffing the last one with an adaptation field.
fn packetize_pes(pid: u16, cc: &mut u8, pes: &[u8], out: &mut Vec<u8>) {
    let mut rest = pes;
    let mut first = true;
    while !rest.is_empty() {
        let take = rest.len().min(TS_PACKET_SIZE - 4);
        let pusi = if first { 0x40 } else { 0 };
        first = false;
        let stuffing = TS_PACKET_SIZE - 4 - take;
        let afc = if stuffing > 0 { 0x30 } else { 0x10 };
        out.extend_from_slice(&[0x47, pusi | ((pid >> 8) as u8 & 0x1F), pid as u8, afc | *cc]);
        if stuffing > 0 {
            out.push((stuffing - 1) as u8);
            if stuffing > 1 {
                out.push(0x00);
                out.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
        }
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        *cc = (*cc + 1) & 0x0F;
    }
}

/// Adds the plane streams to a TS; see the module documentation.
#[derive(Debug)]
pub struct Injector {
    planes: Vec<Plane>,
    outbox: Arc<Outbox>,
    pat: SectionAssembler,
    pmt_pid: Option<u16>,
    pmt: SectionAssembler,
    pmt_in: Vec<u8>,
    pmt_out: Option<Vec<u8>>,
    pmt_cc: u8,
    video_pid: Option<u16>,
    /// PTS of the last video PES start that arrived.
    now: Option<u64>,
    /// PTS of the video that has been passed on (`now` minus the hold).
    now_out: Option<u64>,
    /// Stream time the injector started to prime at.
    started: Option<u64>,
    /// How long packets are held back, 90 kHz (0: not at all).
    hold: u64,
    /// Held packets with the stream time they arrived at.
    queue: VecDeque<(Option<u64>, Vec<u8>)>,
    /// The display size every plane stream announces; a plane's own size when `None`.
    canvas: Option<(u32, u32)>,
}

impl Injector {
    /// An injector for `planes`, fed by `outbox`.
    #[must_use]
    pub fn new(planes: &[PlaneSpec], outbox: Arc<Outbox>) -> Self {
        Self {
            planes: planes
                .iter()
                .map(|&spec| Plane {
                    spec,
                    cc: 0,
                    version: 0,
                    regions: Vec::new(),
                    last_sent: None,
                })
                .collect(),
            outbox,
            pat: SectionAssembler::new(),
            pmt_pid: None,
            pmt: SectionAssembler::new(),
            pmt_in: Vec::new(),
            pmt_out: None,
            pmt_cc: 0,
            video_pid: None,
            now: None,
            now_out: None,
            started: None,
            hold: 0,
            queue: VecDeque::new(),
            canvas: None,
        }
    }

    /// Announces `canvas` (width, height) as the display of every plane stream, which ffmpeg
    /// draws the plane streams on; the regions keep the coordinates of their own picture, which
    /// is the top-left part of a canvas that is larger than it.
    #[must_use]
    pub fn with_canvas(mut self, canvas: (u32, u32)) -> Self {
        self.canvas = Some(canvas);
        self
    }

    /// Holds the stream back by `hold_90k` ticks of stream time, so cues that arrive late
    /// still reach ffmpeg in front of their pictures (see [`SUBTITLE_HOLD_90K`]). The plane
    /// pages are then stamped by the position of the held stream, not of the arriving one.
    #[must_use]
    pub fn with_hold(mut self, hold_90k: u64) -> Self {
        self.hold = hold_90k;
        self
    }

    /// PTS of the video that arrived last (the clock the cues are read on).
    #[must_use]
    pub fn now(&self) -> Option<u64> {
        self.now
    }

    /// Copies the packets of `chunk` to `out` with the PMT rewritten (after the hold, when
    /// there is one), then appends the plane pages that are due.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        let mut staged = Vec::with_capacity(chunk.len());
        for raw in chunk.as_chunks::<TS_PACKET_SIZE>().0 {
            let packet = TsPacket::new(raw);
            let pid = packet.pid();
            if pid == 0 {
                self.on_pat(&packet);
            } else if Some(pid) == self.pmt_pid {
                if self.on_pmt(&packet, &mut staged) {
                    continue;
                }
                if self.pmt_out.is_some() {
                    // A packet of a PMT section in progress: our rewrite replaces it.
                    continue;
                }
            } else if Some(pid) == self.video_pid
                && packet.pusi()
                && let Some(payload) = packet.payload()
                && let Ok(h) = PesHeader::parse(payload)
                && let Some(pts) = h.pts
            {
                self.now = Some(pts & PTS_MASK);
            }
            staged.extend_from_slice(raw);
        }
        self.release(staged, out);
        self.emit(out);
    }

    /// Passes on everything that is still held (the end of a finite source).
    pub fn flush(&mut self, out: &mut Vec<u8>) {
        for (stamp, held) in self.queue.drain(..) {
            out.extend_from_slice(&held);
            self.now_out = stamp.or(self.now_out);
        }
    }

    /// Passes `staged` on, after the hold.
    fn release(&mut self, staged: Vec<u8>, out: &mut Vec<u8>) {
        let Some(now) = self.now.filter(|_| self.hold > 0) else {
            // Nothing to hold: pass everything, also what an earlier hold kept.
            for (_, held) in self.queue.drain(..) {
                out.extend_from_slice(&held);
            }
            out.extend_from_slice(&staged);
            self.now_out = self.now;
            return;
        };
        self.queue.push_back((Some(now), staged));
        while let Some((stamp, _)) = self.queue.front() {
            let age = stamp.map_or(i64::MAX, |s| ahead(now, s));
            // A clock that jumped (a restart of the source) must not keep the stream waiting.
            let jumped = age < -CLOCK_JUMP_90K || age > CLOCK_JUMP_90K + self.hold as i64;
            if age < self.hold as i64 && !jumped {
                break;
            }
            if let Some((stamp, held)) = self.queue.pop_front() {
                out.extend_from_slice(&held);
                self.now_out = stamp.or(self.now_out);
            }
        }
    }

    fn on_pat(&mut self, packet: &TsPacket<'_>) {
        let mut pmt_pid = None;
        self.pat.push(packet, |section| {
            if let Ok(pat) = Pat::parse(section) {
                pmt_pid = pat
                    .entries
                    .iter()
                    .find(|e| e.program_number != 0)
                    .map(|e| e.pid);
            }
        });
        if let Some(p) = pmt_pid
            && self.pmt_pid != Some(p)
        {
            self.pmt_pid = Some(p);
            self.pmt.reset();
            self.pmt_in.clear();
            self.pmt_out = None;
        }
    }

    /// Feeds a PMT packet; when a section completes, writes our rewrite and returns true.
    fn on_pmt(&mut self, packet: &TsPacket<'_>, out: &mut Vec<u8>) -> bool {
        let mut done: Option<Vec<u8>> = None;
        self.pmt
            .push(packet, |section| done = Some(section.to_vec()));
        let Some(section) = done else {
            return false;
        };
        if section != self.pmt_in {
            self.pmt_out = Pmt::parse(&section).ok().and_then(|pmt| self.rewrite(pmt));
            self.pmt_in = section;
        }
        let (Some(pid), Some(rewritten)) = (self.pmt_pid, &self.pmt_out) else {
            return false;
        };
        if let Ok(p) = SectionPacketizer::new(pid) {
            self.pmt_cc = p.packetize(rewritten, self.pmt_cc, out);
            return true;
        }
        false
    }

    /// The PMT section with the plane streams added.
    fn rewrite(&mut self, mut pmt: Pmt) -> Option<Vec<u8>> {
        self.video_pid = pmt
            .streams
            .iter()
            .find(|s| {
                matches!(
                    s.codec(),
                    Codec::H264
                        | Codec::Hevc
                        | Codec::Mpeg2Video
                        | Codec::Mpeg1Video
                        | Codec::Mpeg4Video
                )
            })
            .map(|s| s.pid);
        for plane in &self.planes {
            let mut d = b"und".to_vec();
            d.push(0x10); // normal subtitles, no aspect ratio
            d.extend_from_slice(&PAGE.to_be_bytes());
            d.extend_from_slice(&PAGE.to_be_bytes());
            let descriptor = Descriptor::new(tag::SUBTITLING, d).ok()?;
            pmt.streams.retain(|s| s.pid != plane.spec.pid);
            pmt.streams.push(PmtStream {
                stream_type: 0x06,
                pid: plane.spec.pid,
                descriptors: vec![descriptor],
            });
        }
        pmt.version = (pmt.version + 1) & 0x1F;
        pmt.to_section().ok()
    }

    /// Emits queued updates, and the current page again while priming and every refresh.
    fn emit(&mut self, out: &mut Vec<u8>) {
        let Some(now) = self.now_out else {
            return;
        };
        if self.pmt_out.is_none() {
            // Nobody would know the PIDs yet.
            return;
        }
        let started = *self.started.get_or_insert(now);
        let updates = self.outbox.take();
        for u in updates {
            let Some(plane) = self.planes.iter_mut().find(|p| p.spec.pid == u.pid) else {
                continue;
            };
            plane.regions = u.regions;
            let floor = now.wrapping_add(LEAD_90K) & PTS_MASK;
            let pts = match u.at {
                Some(at) if ahead(at, floor) > 0 => at & PTS_MASK,
                _ => floor,
            };
            Self::send(plane, pts, now, self.canvas, out);
        }
        let priming = ahead(now, started) < PRIME_FOR_90K as i64;
        let every = if priming {
            PRIME_EVERY_90K
        } else {
            REFRESH_90K
        };
        for plane in &mut self.planes {
            let due = plane
                .last_sent
                .is_none_or(|t| ahead(now, t) >= every as i64);
            if due {
                let pts = now.wrapping_add(LEAD_90K) & PTS_MASK;
                Self::send(plane, pts, now, self.canvas, out);
            }
        }
    }

    fn send(plane: &mut Plane, pts: u64, now: u64, canvas: Option<(u32, u32)>, out: &mut Vec<u8>) {
        plane.version = (plane.version + 1) & 0x0F;
        let (w, h) = canvas.unwrap_or((plane.spec.width, plane.spec.height));
        let display = DisplayDefinition {
            width: u16::try_from(w).unwrap_or(u16::MAX),
            height: u16::try_from(h).unwrap_or(u16::MAX),
        };
        let payload =
            dvb_encode::display_set(PAGE, plane.version, TIMEOUT_S, display, &plane.regions);
        let pes = dvb_encode::pes(pts, &payload);
        packetize_pes(plane.spec.pid, &mut plane.cc, &pes, out);
        plane.last_sent = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use gammity_ts::dvbsub::DvbSubDecoder;
    use gammity_ts::dvbsub::Rgba;

    use super::*;

    const VIDEO: u16 = 0x100;
    const PMT: u16 = 0x1000;

    fn ts_packet(pid: u16, cc: u8, pusi: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![
            0x47,
            (u8::from(pusi) << 6) | (pid >> 8) as u8,
            pid as u8,
            0x10 | cc,
        ];
        p.extend_from_slice(payload);
        p.resize(TS_PACKET_SIZE, 0xFF);
        p
    }

    fn psi_packets() -> Vec<u8> {
        let pat = Pat {
            transport_stream_id: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            entries: vec![gammity_ts::PatEntry {
                program_number: 1,
                pid: PMT,
            }],
        }
        .to_section()
        .unwrap();
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO,
            program_descriptors: Vec::new(),
            streams: vec![PmtStream {
                stream_type: 0x1B,
                pid: VIDEO,
                descriptors: Vec::new(),
            }],
        }
        .to_section()
        .unwrap();
        let mut out = Vec::new();
        SectionPacketizer::new(0)
            .unwrap()
            .packetize(&pat, 0, &mut out);
        SectionPacketizer::new(PMT)
            .unwrap()
            .packetize(&pmt, 0, &mut out);
        out
    }

    fn video_packet(pts: u64, cc: u8) -> Vec<u8> {
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
        pes.extend_from_slice(&gammity_ts::pes::encode_timestamp(0x2, pts));
        ts_packet(VIDEO, cc, true, &pes)
    }

    fn region(w: u16, h: u16) -> Region {
        let mut palette = [Rgba::TRANSPARENT; 16];
        palette[1] = Rgba::new(255, 255, 255, 255);
        Region {
            x: 10,
            y: 20,
            width: w,
            height: h,
            pixels: vec![1; usize::from(w) * usize::from(h)],
            palette,
        }
    }

    /// The display sets that came out on `pid`, with their PES PTS.
    fn pages(out: &[u8], pid: u16) -> Vec<(u64, Vec<gammity_ts::dvbsub::DisplaySet>)> {
        let mut demux = gammity_segment::demux::PesDemux::new();
        demux.set_pids(&[(pid, 1 << 20)]);
        let mut pes = Vec::new();
        for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
            demux.push(raw, &mut pes);
        }
        let mut dec = DvbSubDecoder::new(PAGE, None);
        pes.iter()
            .map(|p| {
                let mut sets = Vec::new();
                dec.push_pes(p.pts, &p.data, &mut sets);
                (p.pts.unwrap(), sets)
            })
            .collect()
    }

    #[test]
    fn the_pmt_gets_the_plane_streams_and_the_rest_passes() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[
                PlaneSpec {
                    pid: 0x1F40,
                    width: 640,
                    height: 360,
                },
                PlaneSpec {
                    pid: 0x1F41,
                    width: 320,
                    height: 180,
                },
            ],
            outbox,
        );
        let mut input = psi_packets();
        input.extend(video_packet(900_000, 0));
        let mut out = Vec::new();
        inj.push(&input, &mut out);
        // The PAT passes, the PMT is ours.
        let mut asm = SectionAssembler::new();
        let mut pmt = None;
        for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
            let p = TsPacket::new(raw);
            if p.pid() == PMT {
                asm.push(&p, |s| pmt = Pmt::parse(s).ok());
            }
        }
        let pmt = pmt.expect("rewritten PMT");
        assert_eq!(pmt.version, 1);
        let pids: Vec<u16> = pmt.streams.iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![VIDEO, 0x1F40, 0x1F41]);
        assert!(
            pmt.streams[1..]
                .iter()
                .all(|s| s.codec() == Codec::DvbSubtitle)
        );
        // The video packet is still there, once.
        let video = out
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .filter(|r| TsPacket::new(r).pid() == VIDEO)
            .count();
        assert_eq!(video, 1);
        assert_eq!(inj.now(), Some(900_000));
    }

    #[test]
    fn a_page_is_stamped_just_ahead_of_the_video_and_decodes() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 640,
                height: 360,
            }],
            Arc::clone(&outbox),
        );
        let mut out = Vec::new();
        let mut input = psi_packets();
        input.extend(video_packet(900_000, 0));
        inj.push(&input, &mut out);
        out.clear();
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: vec![region(40, 12)],
            at: None,
        });
        inj.push(&video_packet(903_600, 1), &mut out);
        let got = pages(&out, 0x1F40);
        assert_eq!(got.len(), 1, "one page");
        assert_eq!(got[0].0, 903_600 + LEAD_90K);
        let set = &got[0].1[0];
        assert_eq!((set.display.width, set.display.height), (640, 360));
        assert_eq!(set.regions.len(), 1);
        assert_eq!((set.regions[0].x, set.regions[0].y), (10, 20));
    }

    #[test]
    fn a_cue_in_the_future_keeps_its_time_and_a_late_one_is_moved_up() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 640,
                height: 360,
            }],
            Arc::clone(&outbox),
        );
        let mut out = Vec::new();
        let mut input = psi_packets();
        input.extend(video_packet(1_000_000, 0));
        inj.push(&input, &mut out);
        out.clear();
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: vec![region(8, 8)],
            at: Some(1_090_000),
        });
        inj.push(&video_packet(1_003_600, 1), &mut out);
        assert_eq!(pages(&out, 0x1F40)[0].0, 1_090_000);
        out.clear();
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: Vec::new(),
            at: Some(500_000),
        });
        inj.push(&video_packet(1_007_200, 2), &mut out);
        let got = pages(&out, 0x1F40);
        assert_eq!(got[0].0, 1_007_200 + LEAD_90K);
        assert!(got[0].1[0].is_empty(), "an empty page clears the plane");
    }

    #[test]
    fn the_page_is_primed_and_refreshed_with_new_versions() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 640,
                height: 360,
            }],
            outbox,
        );
        let mut out = Vec::new();
        let mut input = psi_packets();
        input.extend(video_packet(0, 0));
        inj.push(&input, &mut out);
        // Every 200 ms of stream time for 3 s, then every 30 s.
        let mut cc = 1;
        let mut t = 0u64;
        while t < 100 * 90_000 {
            t += 3_600;
            inj.push(&video_packet(t, cc), &mut out);
            cc = (cc + 1) & 0xF;
        }
        let got = pages(&out, 0x1F40);
        let primed = got
            .iter()
            .filter(|(pts, _)| *pts < 3 * 90_000 + 20_000)
            .count();
        let later = got.len() - primed;
        assert!((14..=17).contains(&primed), "{primed}");
        assert!((3..=4).contains(&later), "{later}");
    }

    #[test]
    fn nothing_is_sent_before_the_pmt_and_the_video_are_known() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 64,
                height: 64,
            }],
            Arc::clone(&outbox),
        );
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: vec![region(8, 8)],
            at: None,
        });
        let mut out = Vec::new();
        inj.push(&video_packet(100, 0), &mut out);
        assert!(pages(&out, 0x1F40).is_empty());
    }

    /// The PTS of every video PES in `out`.
    fn video_pts(out: &[u8]) -> Vec<u64> {
        out.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .filter_map(|raw| {
                let p = TsPacket::new(raw);
                (p.pid() == VIDEO && p.pusi())
                    .then(|| PesHeader::parse(p.payload()?).ok()?.pts)
                    .flatten()
            })
            .collect()
    }

    #[test]
    fn a_hold_keeps_the_video_back_so_a_late_cue_still_arrives_in_front_of_its_pictures() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 640,
                height: 360,
            }],
            Arc::clone(&outbox),
        )
        .with_hold(90_000);
        let mut out = Vec::new();
        let mut cc = 0;
        let mut pts = 1_000_000u64;
        inj.push(&psi_packets(), &mut out);
        // Two seconds of video, one frame per push.
        while pts < 1_000_000 + 2 * 90_000 {
            inj.push(&video_packet(pts, cc), &mut out);
            cc = (cc + 1) & 0xF;
            pts += 3_600;
        }
        let latest = pts - 3_600;
        let passed = video_pts(&out);
        let last_passed = *passed.last().unwrap();
        // The newest second is still held back (a frame of slack for the rounding).
        assert!(
            ahead(latest, last_passed) >= 90_000 - 3_600,
            "{}",
            ahead(latest, last_passed)
        );
        assert!(ahead(latest, last_passed) <= 90_000 + 3_600);
        // A cue 0.5 s in the past of the arriving video is still in front of the held video.
        out.clear();
        let cue = latest - 45_000;
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: vec![region(8, 8)],
            at: Some(cue),
        });
        inj.push(&video_packet(pts, cc), &mut out);
        let page = pages(&out, 0x1F40);
        assert_eq!(page.len(), 1, "{}", page.len());
        assert_eq!(page[0].0, cue, "stamped with the cue's own PTS");
        // In the byte stream the page comes after the video that was passed on before it:
        // every video PES that follows it in `out` is at or after the cue.
        let first_plane = out
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .position(|r| TsPacket::new(r).pid() == 0x1F40)
            .unwrap();
        let after: Vec<u64> = video_pts(&out[(first_plane + 1) * TS_PACKET_SIZE..]);
        assert!(after.iter().all(|&p| ahead(p, cue) >= 0));
        // A cue that is later than the hold is moved up to the held position.
        out.clear();
        outbox.push(PageUpdate {
            pid: 0x1F40,
            regions: Vec::new(),
            at: Some(latest - 200_000),
        });
        inj.push(&video_packet(pts + 3_600, (cc + 1) & 0xF), &mut out);
        let page = pages(&out, 0x1F40);
        assert!(ahead(page[0].0, latest - 90_000 - 3_600) >= 0);
    }

    #[test]
    fn a_source_restart_does_not_keep_the_stream_waiting() {
        let outbox = Arc::new(Outbox::default());
        let mut inj = Injector::new(
            &[PlaneSpec {
                pid: 0x1F40,
                width: 64,
                height: 64,
            }],
            outbox,
        )
        .with_hold(90_000);
        let mut out = Vec::new();
        inj.push(&psi_packets(), &mut out);
        let mut cc = 0;
        for i in 0..10u64 {
            inj.push(&video_packet(5_000_000 + i * 3_600, cc), &mut out);
            cc = (cc + 1) & 0xF;
        }
        out.clear();
        // The clock starts over a minute earlier: everything held is let go.
        inj.push(&video_packet(100_000, cc), &mut out);
        assert!(video_pts(&out).contains(&100_000) || !video_pts(&out).is_empty());
        assert_eq!(inj.queue.len(), 1);
    }

    #[test]
    fn the_33_bit_clock_wraps() {
        assert_eq!(ahead(10, PTS_MASK - 5), 16);
        assert_eq!(ahead(PTS_MASK - 5, 10), -16);
        assert_eq!(ahead(100, 100), 0);
    }
}
