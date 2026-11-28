//! Timing of an RTSP session: RTP timestamps of every track onto one 90 kHz timeline (with
//! wrap handling and lip sync from RTCP sender reports), decoding timestamps for video with
//! B-frames, RTCP sender/receiver reports and interarrival jitter.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

/// Where the timeline starts (90 kHz ticks): far enough from 0 that the PCR, which runs
/// behind the timestamps, never needs a negative value.
pub(crate) const TIMELINE_BASE: i64 = 10 * 90_000;
/// A track whose timeline strays further than this from the arrival clock is resynced
/// (a camera restarted its timestamps, or a server jumped).
const MAX_DRIFT: i64 = 10 * 90_000;
/// Lip sync corrections smaller than this (90 kHz ticks: 10 ms) are ignored.
const SYNC_THRESHOLD: i64 = 900;

/// One track's mapping from RTP timestamps to the session timeline.
#[derive(Debug)]
struct TrackClock {
    rate: u32,
    last_rtp: Option<u32>,
    /// Extended (unwrapped) RTP timestamp of `last_rtp`.
    ext: i64,
    /// Timeline value = scaled(ext) + offset.
    offset: Option<i64>,
    /// Last sender report: NTP time (32.32) and RTP timestamp.
    sr: Option<(u64, u32)>,
}

impl TrackClock {
    /// The extended value of `rtp` near the last one (does not change the state).
    fn ext_near(&self, rtp: u32) -> i64 {
        match self.last_rtp {
            Some(last) => self.ext + i64::from(rtp.wrapping_sub(last) as i32),
            None => 0,
        }
    }

    fn scaled(&self, ext: i64) -> i64 {
        (i128::from(ext) * 90_000 / i128::from(self.rate.max(1))) as i64
    }
}

/// What [`SessionClock::map`] noticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct MapEvents {
    /// The track was resynced to the arrival clock.
    pub resynced: bool,
}

/// Maps the RTP timestamps of all tracks of a session onto one 90 kHz timeline.
///
/// A track's first packet anchors it to the arrival clock (`now`, 90 kHz since the session
/// started) at [`TIMELINE_BASE`]; after that it follows its own RTP timestamps. Once track 0
/// (the master: video if there is one) and another track both had an RTCP sender report, the
/// other track is moved so that equal NTP times give equal timeline values.
#[derive(Debug)]
pub(crate) struct SessionClock {
    tracks: Vec<TrackClock>,
}

impl SessionClock {
    /// One entry per track with its RTP clock rate; track 0 is the master.
    pub(crate) fn new(rates: &[u32]) -> Self {
        Self {
            tracks: rates
                .iter()
                .map(|&rate| TrackClock {
                    rate,
                    last_rtp: None,
                    ext: 0,
                    offset: None,
                    sr: None,
                })
                .collect(),
        }
    }

    /// The timeline value (90 kHz) of RTP timestamp `rtp` of `track`, received at `now`.
    pub(crate) fn map(&mut self, track: usize, rtp: u32, now: i64) -> (i64, MapEvents) {
        let mut events = MapEvents::default();
        let Some(t) = self.tracks.get_mut(track) else {
            return (TIMELINE_BASE + now, events);
        };
        let ext = t.ext_near(rtp);
        if t.last_rtp.is_none() || ext > t.ext {
            t.ext = ext;
            t.last_rtp = Some(rtp);
        }
        let scaled = t.scaled(ext);
        let arrival = TIMELINE_BASE + now;
        let offset = *t.offset.get_or_insert(arrival - scaled);
        let mut value = scaled + offset;
        if (value - arrival).abs() > MAX_DRIFT {
            t.offset = Some(arrival - scaled);
            value = arrival;
            events.resynced = true;
        }
        (value, events)
    }

    /// Records an RTCP sender report of `track`; returns `true` when it moved a track for lip
    /// sync.
    pub(crate) fn sender_report(&mut self, track: usize, ntp: u64, rtp: u32) -> bool {
        let Some(t) = self.tracks.get_mut(track) else {
            return false;
        };
        t.sr = Some((ntp, rtp));
        let mut moved = false;
        let Some(master) = self.tracks.first() else {
            return false;
        };
        let (Some((ntp_m, rtp_m)), Some(off_m)) = (master.sr, master.offset) else {
            return false;
        };
        if master.last_rtp.is_none() {
            return false;
        }
        let tl_m = master.scaled(master.ext_near(rtp_m)) + off_m;
        for other in self.tracks.iter_mut().skip(1) {
            let (Some((ntp_a, rtp_a)), Some(off_a)) = (other.sr, other.offset) else {
                continue;
            };
            if other.last_rtp.is_none() {
                continue;
            }
            let delta_ntp = ntp_a.wrapping_sub(ntp_m) as i64;
            let delta = ((i128::from(delta_ntp) * 90_000) >> 32) as i64;
            let wanted = tl_m + delta - other.scaled(other.ext_near(rtp_a));
            if (wanted - off_a).abs() > SYNC_THRESHOLD {
                other.offset = Some(wanted);
                moved = true;
            }
        }
        moved
    }
}

/// Derives decoding timestamps for a video track whose RTP timestamps are presentation times
/// (B-frames arrive out of presentation order).
///
/// Frames wait in a window of [`REORDER_WINDOW`] frames. Each frame leaving the window gets
/// the smallest presentation time not used yet, minus the largest reordering seen so far:
/// without B-frames that is its own PTS (DTS = PTS); with them it is a monotonic decode clock
/// that stays at or below every PTS.
#[derive(Debug, Default)]
pub(crate) struct Reorder<T> {
    window: VecDeque<(i64, T)>,
    heap: BinaryHeap<Reverse<i64>>,
    max_pts: Option<i64>,
    delay: i64,
    last_dts: Option<i64>,
}

/// Frames held back to derive decoding timestamps.
pub(crate) const REORDER_WINDOW: usize = 3;
/// Largest reordering delay accepted (90 kHz ticks: 1 s).
const MAX_REORDER: i64 = 90_000;

impl<T> Reorder<T> {
    pub(crate) fn new() -> Self {
        Self {
            window: VecDeque::new(),
            heap: BinaryHeap::new(),
            max_pts: None,
            delay: 0,
            last_dts: None,
        }
    }

    /// Adds a frame with presentation time `pts`; returns the frame that leaves the window,
    /// with its PTS and DTS.
    pub(crate) fn push(&mut self, pts: i64, frame: T) -> Option<(i64, i64, T)> {
        if let Some(max) = self.max_pts {
            if pts < max {
                self.delay = self.delay.max((max - pts).min(MAX_REORDER));
            }
            self.max_pts = Some(max.max(pts));
        } else {
            self.max_pts = Some(pts);
        }
        self.window.push_back((pts, frame));
        self.heap.push(Reverse(pts));
        if self.window.len() <= REORDER_WINDOW {
            return None;
        }
        let (pts, frame) = self.window.pop_front()?;
        let Reverse(smallest) = self.heap.pop()?;
        let mut dts = (smallest - self.delay).min(pts);
        if let Some(last) = self.last_dts
            && dts <= last
        {
            dts = (last + 1).min(pts);
        }
        self.last_dts = Some(dts);
        Some((pts, dts, frame))
    }

    /// Forgets everything (after a discontinuity).
    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }
}

/// An RTCP packet gammity cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rtcp {
    /// Sender report: SSRC, NTP timestamp (32.32), RTP timestamp.
    SenderReport { ssrc: u32, ntp: u64, rtp: u32 },
    /// The sender left.
    Bye,
}

/// Parses a compound RTCP packet; malformed parts end the walk.
pub(crate) fn parse_rtcp(mut data: &[u8], out: &mut Vec<Rtcp>) {
    while data.len() >= 4 {
        if data[0] >> 6 != 2 {
            return;
        }
        let words = usize::from(u16::from_be_bytes([data[2], data[3]]));
        let len = (words + 1) * 4;
        let Some(packet) = data.get(..len) else {
            return;
        };
        match packet[1] {
            200 if packet.len() >= 20 => {
                let ssrc = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
                let ntp = u64::from_be_bytes([
                    packet[8], packet[9], packet[10], packet[11], packet[12], packet[13],
                    packet[14], packet[15],
                ]);
                let rtp = u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]);
                out.push(Rtcp::SenderReport { ssrc, ntp, rtp });
            }
            203 => out.push(Rtcp::Bye),
            _ => {}
        }
        data = &data[len..];
    }
}

/// Reception state of one track for receiver reports and jitter (RFC 3550 A.3, A.8).
#[derive(Debug, Default)]
pub(crate) struct Reception {
    pub ssrc: Option<u32>,
    base_seq: Option<u16>,
    max_seq: u16,
    cycles: u32,
    received: u32,
    expected_prior: u32,
    received_prior: u32,
    /// Interarrival jitter in RTP units, scaled by 16.
    jitter16: u64,
    transit: Option<i64>,
    /// Middle 32 bits of the NTP time of the last sender report, and when it arrived (ms).
    last_sr: Option<(u32, u64)>,
}

impl Reception {
    /// Records an RTP packet; `arrival` is the arrival time in RTP units of the track.
    pub(crate) fn packet(&mut self, ssrc: u32, seq: u16, timestamp: u32, arrival: i64) {
        self.ssrc = Some(ssrc);
        match self.base_seq {
            None => {
                self.base_seq = Some(seq);
                self.max_seq = seq;
            }
            Some(_) => {
                let delta = seq.wrapping_sub(self.max_seq);
                if delta > 0 && delta < 0x8000 {
                    if seq < self.max_seq {
                        self.cycles = self.cycles.wrapping_add(1);
                    }
                    self.max_seq = seq;
                }
            }
        }
        self.received = self.received.wrapping_add(1);
        let transit = arrival - i64::from(timestamp);
        if let Some(prev) = self.transit {
            let d = (transit - prev).unsigned_abs();
            // J += (|D| - J) / 16, kept scaled by 16.
            let j = self.jitter16 as i64;
            self.jitter16 = (j + d as i64 - ((j + 8) >> 4)).max(0) as u64;
        }
        self.transit = Some(transit);
    }

    /// The interarrival jitter in RTP units.
    pub(crate) fn jitter(&self) -> u32 {
        u32::try_from(self.jitter16 >> 4).unwrap_or(u32::MAX)
    }

    /// Records a sender report (`now_ms`: a monotonic clock in milliseconds).
    pub(crate) fn sender_report(&mut self, ntp: u64, now_ms: u64) {
        self.last_sr = Some(((ntp >> 16) as u32, now_ms));
    }

    fn extended_max(&self) -> u32 {
        (self.cycles << 16) | u32::from(self.max_seq)
    }

    /// Appends a receiver report (RR with one report block) from `our_ssrc` about this track.
    /// Nothing when no packet was received yet.
    pub(crate) fn receiver_report(&mut self, our_ssrc: u32, now_ms: u64, out: &mut Vec<u8>) {
        let (Some(ssrc), Some(base)) = (self.ssrc, self.base_seq) else {
            return;
        };
        let expected = self
            .extended_max()
            .wrapping_sub(u32::from(base))
            .wrapping_add(1);
        let lost = i64::from(expected) - i64::from(self.received);
        let lost24 = lost.clamp(-0x80_0000, 0x7F_FFFF) as i32 as u32 & 0x00FF_FFFF;
        let expected_interval = expected.wrapping_sub(self.expected_prior);
        let received_interval = self.received.wrapping_sub(self.received_prior);
        self.expected_prior = expected;
        self.received_prior = self.received;
        let lost_interval = i64::from(expected_interval) - i64::from(received_interval);
        let fraction = if expected_interval == 0 || lost_interval <= 0 {
            0
        } else {
            ((lost_interval << 8) / i64::from(expected_interval)).min(255) as u32
        };
        let (lsr, dlsr) = match self.last_sr {
            Some((lsr, at)) => {
                let delay = now_ms.saturating_sub(at);
                (
                    lsr,
                    ((delay * 65_536) / 1000).min(u64::from(u32::MAX)) as u32,
                )
            }
            None => (0, 0),
        };
        out.extend_from_slice(&[0x81, 201, 0, 7]);
        out.extend_from_slice(&our_ssrc.to_be_bytes());
        out.extend_from_slice(&ssrc.to_be_bytes());
        out.extend_from_slice(&((fraction << 24) | lost24).to_be_bytes());
        out.extend_from_slice(&self.extended_max().to_be_bytes());
        out.extend_from_slice(&self.jitter().to_be_bytes());
        out.extend_from_slice(&lsr.to_be_bytes());
        out.extend_from_slice(&dlsr.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_follows_rtp_and_handles_wrap() {
        let mut c = SessionClock::new(&[90_000, 48_000]);
        let start = u32::MAX - 3000;
        let (v0, _) = c.map(0, start, 0);
        assert_eq!(v0, TIMELINE_BASE);
        // Past the 32-bit wrap of the RTP timestamp.
        let (v1, e) = c.map(0, start.wrapping_add(9000), 9000);
        assert_eq!(v1, TIMELINE_BASE + 9000);
        assert!(!e.resynced);
        // Audio: 48 kHz scaled to 90 kHz, anchored on arrival.
        let (a0, _) = c.map(1, 1000, 9000);
        assert_eq!(a0, TIMELINE_BASE + 9000);
        let (a1, _) = c.map(1, 1000 + 48_000, 99_000);
        assert_eq!(a1, a0 + 90_000);
        // A late packet maps behind without moving the state.
        let (late, _) = c.map(0, start.wrapping_add(6000), 9500);
        assert_eq!(late, TIMELINE_BASE + 6000);
    }

    #[test]
    fn jumps_resync_to_the_arrival_clock() {
        let mut c = SessionClock::new(&[90_000]);
        c.map(0, 0, 0);
        let (v, e) = c.map(0, 2_000_000_000, 90_000);
        assert!(e.resynced);
        assert_eq!(v, TIMELINE_BASE + 90_000);
        let (v, e) = c.map(0, 2_000_000_000 + 3600, 93_600);
        assert!(!e.resynced);
        assert_eq!(v, TIMELINE_BASE + 93_600);
    }

    #[test]
    fn sender_reports_align_tracks() {
        // Video and audio share a wallclock; audio arrived 300 ms "late" so its anchor is off.
        let mut c = SessionClock::new(&[90_000, 48_000]);
        c.map(0, 90_000, 0); // video at NTP 1.0 s
        c.map(1, 48_000, 27_000); // audio at NTP 1.0 s too, arriving 300 ms later
        let ntp = |secs: f64| (secs * 4_294_967_296.0) as u64;
        assert!(!c.sender_report(0, ntp(1.0), 90_000));
        assert!(c.sender_report(1, ntp(1.0), 48_000));
        let (v, _) = c.map(0, 90_000 + 90_000, 90_000);
        let (a, _) = c.map(1, 48_000 + 48_000, 90_000);
        assert_eq!(v, a, "same NTP time, same timeline value");
        // A second identical report changes nothing.
        assert!(!c.sender_report(1, ntp(2.0), 96_000));
    }

    #[test]
    fn reorder_without_b_frames_is_dts_equals_pts() {
        let mut r = Reorder::new();
        let mut out = Vec::new();
        for i in 0..10i64 {
            if let Some(f) = r.push(i * 3600, i) {
                out.push(f);
            }
        }
        assert_eq!(out.len(), 10 - REORDER_WINDOW);
        assert!(out.iter().all(|(pts, dts, _)| pts == dts));
    }

    #[test]
    fn reorder_with_b_frames_gives_monotonic_dts_below_pts() {
        // Decode order I0 P3 B1 B2 P6 B4 B5 ...
        let order = [0i64, 3, 1, 2, 6, 4, 5, 9, 7, 8, 12, 10, 11];
        let mut r = Reorder::new();
        let mut out = Vec::new();
        for &f in &order {
            if let Some(x) = r.push(f * 3600, f) {
                out.push(x);
            }
        }
        let mut last = i64::MIN;
        for (pts, dts, _) in &out {
            assert!(dts <= pts, "{out:?}");
            assert!(*dts > last, "{out:?}");
            last = *dts;
        }
    }

    #[test]
    fn rtcp_parse_and_receiver_report() {
        let mut sr = vec![0x80, 200, 0, 6];
        sr.extend_from_slice(&0x1234u32.to_be_bytes());
        sr.extend_from_slice(&0x0000_0001_8000_0000u64.to_be_bytes());
        sr.extend_from_slice(&5000u32.to_be_bytes());
        sr.extend_from_slice(&[0; 8]); // packet and octet counts
        sr.extend_from_slice(&[0x81, 203, 0, 1, 0, 0, 0x12, 0x34]); // BYE
        let mut out = Vec::new();
        parse_rtcp(&sr, &mut out);
        assert_eq!(
            out,
            [
                Rtcp::SenderReport {
                    ssrc: 0x1234,
                    ntp: 0x0000_0001_8000_0000,
                    rtp: 5000
                },
                Rtcp::Bye
            ]
        );
        // Truncated and garbage input.
        for d in [
            &[][..],
            &[0x80, 200, 0, 9, 1],
            &[0x40; 8],
            &[0x80, 200, 0xFF, 0xFF],
        ] {
            parse_rtcp(d, &mut out);
        }

        let mut rx = Reception::default();
        for (seq, ts) in [(65534u16, 0u32), (65535, 3000), (1, 9000)] {
            rx.packet(0x1234, seq, ts, i64::from(ts));
        }
        let mut rr = Vec::new();
        rx.receiver_report(0xAAAA, 0, &mut rr);
        assert_eq!(rr.len(), 32);
        assert_eq!(&rr[..4], &[0x81, 201, 0, 7]);
        // Extended highest sequence number: one wrap, then 1.
        assert_eq!(
            u32::from_be_bytes([rr[16], rr[17], rr[18], rr[19]]),
            0x1_0001
        );
        // Cumulative loss: seq 0 is missing.
        assert_eq!(
            u32::from_be_bytes([rr[12], rr[13], rr[14], rr[15]]) & 0xFF_FFFF,
            1
        );
        assert_eq!(rx.jitter(), 0, "perfectly timed packets");
    }
}
