//! The media side of one RTSP player: its tracks, their transport (interleaved in the RTSP
//! connection, or UDP to the player's ports), the RTP state, the start at a keyframe and the
//! RTCP sender reports. I/O-free apart from the non-blocking UDP sends; the connection task
//! of [`super::server`] drives it.
//!
//! - **Time.** The first frame sent (a video keyframe, or an audio frame for a player
//!   without video) is the origin: every track's RTP time stamp is its random base plus the
//!   presentation time since the origin, in the track's clock. The origin is also the
//!   wall-clock instant of that first send, which the sender reports map to.
//! - **UDP** goes only to the address of the RTSP connection (the ports the player named in
//!   `client_port`), from a port pair of the server's pool. Datagrams the socket cannot take
//!   right away are dropped (UDP loses packets anyway); nothing waits.
//! - **Pause** stops sending; a resumed player starts again at the next keyframe, with the
//!   same RTP timeline.
//! - **Splice** ([`Player::splice`], the notice stream of the per-viewer limit): the frames
//!   of another source continue the same RTP session. The player waits for that source's
//!   first video keyframe (first audio frame without video) and places it at the later of
//!   the wall-clock time since the origin and the highest time stamp sent so far plus one
//!   frame, so no track goes backwards and the sender reports keep mapping the same clock.
//!   One offset for all tracks keeps the new source's A/V sync. Frames of the new source from
//!   before that point (audio ahead of the keyframe, leading pictures of an open GOP) are
//!   not sent. SSRCs and sequence numbers simply go on.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime};

use bytes::BytesMut;
use tokio::net::UdpSocket;

use super::media::{AudioCodec, Frame, VideoCodec, nal_units};
use super::packetize::Packetizer;
use super::rtcp;

/// The payload format of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Payload {
    H264,
    H265,
    Aac,
    Opus,
}

impl Payload {
    /// The payload format of the video; `None` for AV1, which RTSP play does not send.
    pub(crate) fn video(codec: VideoCodec) -> Option<Self> {
        match codec {
            VideoCodec::H264 => Some(Self::H264),
            VideoCodec::H265 => Some(Self::H265),
            VideoCodec::Av1 => None,
        }
    }

    pub(crate) fn audio(codec: AudioCodec) -> Self {
        match codec {
            AudioCodec::Aac => Self::Aac,
            AudioCodec::Opus => Self::Opus,
        }
    }
}

/// A leased pair of UDP ports; given back to the pool when dropped.
#[derive(Debug)]
pub(crate) struct PortLease {
    pool: Arc<PortPool>,
    port: u16,
    /// The client network that holds it.
    net: IpAddr,
}

impl Drop for PortLease {
    fn drop(&mut self) {
        let mut state = self.pool.lock();
        state.used.remove(&self.port);
        if let Some(n) = state.per_net.get_mut(&self.net) {
            *n -= 1;
            if *n == 0 {
                state.per_net.remove(&self.net);
            }
        }
    }
}

#[derive(Debug, Default)]
struct PoolState {
    next: u16,
    used: HashSet<u16>,
    /// Pairs leased per client network.
    per_net: HashMap<IpAddr, usize>,
}

/// The even/odd UDP port pairs RTP over UDP is sent from (`rtsp.udp_port_min` to
/// `rtsp.udp_port_max`). One client network holds at most an eighth of the pairs (at least
/// [`MIN_LEASES_PER_NET`]), so a few clients cannot take the whole pool.
#[derive(Debug)]
pub(crate) struct PortPool {
    min: u16,
    max: u16,
    per_net_max: usize,
    state: Mutex<PoolState>,
}

/// Pairs a client network may always lease, however small the pool.
pub(crate) const MIN_LEASES_PER_NET: usize = 4;

impl PortPool {
    pub(crate) fn new(min: u16, max: u16) -> Arc<Self> {
        let min = min.saturating_add(min % 2);
        let pairs = if max > min {
            usize::from(max - min).div_ceil(2)
        } else {
            0
        };
        Arc::new(Self {
            min,
            max,
            per_net_max: (pairs / 8).max(MIN_LEASES_PER_NET),
            state: Mutex::new(PoolState {
                next: min,
                ..PoolState::default()
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Binds the next free pair on `ip` for a client of network `net`: the RTP socket on an
    /// even port, RTCP on the next. `None` when the pool is used up, or `net` holds its share.
    pub(crate) fn lease(
        self: &Arc<Self>,
        ip: IpAddr,
        net: IpAddr,
    ) -> Option<(UdpSocket, UdpSocket, PortLease)> {
        if self.max <= self.min {
            return None;
        }
        let pairs = usize::from(self.max - self.min).div_ceil(2);
        for _ in 0..pairs {
            let port = {
                let mut state = self.lock();
                if state.per_net.get(&net).copied().unwrap_or(0) >= self.per_net_max {
                    return None;
                }
                let port = state.next;
                state.next = if port.saturating_add(3) > self.max {
                    self.min
                } else {
                    port + 2
                };
                if port.checked_add(1).is_none_or(|p| p > self.max) || !state.used.insert(port) {
                    continue;
                }
                *state.per_net.entry(net).or_insert(0) += 1;
                port
            };
            let lease = PortLease {
                pool: Arc::clone(self),
                port,
                net,
            };
            if let (Ok(rtp), Ok(rtcp)) = (bind(ip, port), bind(ip, port + 1)) {
                return Some((rtp, rtcp, lease));
            }
        }
        None
    }
}

fn bind(ip: IpAddr, port: u16) -> std::io::Result<UdpSocket> {
    let socket = std::net::UdpSocket::bind(SocketAddr::new(ip, port))?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket)
}

/// How a track reaches the player.
#[derive(Debug)]
pub(crate) enum Transport {
    /// Interleaved in the RTSP connection on these channels.
    Tcp { rtp: u8, rtcp: u8 },
    /// UDP from a leased port pair to the player's ports.
    Udp(UdpPath),
}

/// The UDP side of a track.
#[derive(Debug)]
pub(crate) struct UdpPath {
    pub(crate) rtp: Arc<UdpSocket>,
    pub(crate) rtcp: Arc<UdpSocket>,
    pub(crate) dest_rtp: SocketAddr,
    pub(crate) dest_rtcp: SocketAddr,
    pub(crate) lease: PortLease,
}

impl UdpPath {
    /// The server's port pair.
    pub(crate) fn server_ports(&self) -> (u16, u16) {
        (self.lease.port, self.lease.port + 1)
    }
}

/// Writes one RTP or RTCP packet; returns the bytes that went out (or were queued).
fn send(transport: &Transport, out: &mut BytesMut, rtcp: bool, packet: &[u8]) -> usize {
    match transport {
        Transport::Tcp { rtp, rtcp: rtcp_ch } => {
            let Ok(len) = u16::try_from(packet.len()) else {
                return 0;
            };
            let channel = if rtcp { *rtcp_ch } else { *rtp };
            out.extend_from_slice(&[b'$', channel]);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(packet);
            packet.len() + 4
        }
        Transport::Udp(path) => {
            let (socket, dest) = if rtcp {
                (&path.rtcp, path.dest_rtcp)
            } else {
                (&path.rtp, path.dest_rtp)
            };
            socket.try_send_to(packet, dest).unwrap_or(0)
        }
    }
}

/// One track set up for the player.
#[derive(Debug)]
pub(crate) struct TrackOut {
    pub(crate) track: u8,
    pub(crate) payload: Payload,
    pub(crate) clock: u32,
    pub(crate) rtp_base: u32,
    pub(crate) pkt: Packetizer,
    pub(crate) transport: Transport,
    /// What was sent on this track, for a splice.
    pub(crate) sent: Sent,
}

/// The time line of what a track sent (90 kHz, since the origin).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Sent {
    /// The latest presentation time sent.
    last: Option<i64>,
    /// The smallest step between two frames seen (about one frame duration).
    step: Option<i64>,
}

/// The step assumed when a track has not shown one yet (40 ms).
const DEFAULT_STEP: i64 = 3_600;
/// Steps larger than this (1/10 s) are gaps, not frame durations.
const MAX_STEP: i64 = 9_000;

impl Sent {
    fn note(&mut self, since: i64) {
        match self.last {
            Some(last) if since <= last => {}
            Some(last) => {
                let step = since - last;
                if step <= MAX_STEP {
                    self.step = Some(self.step.map_or(step, |s| s.min(step)));
                }
                self.last = Some(since);
            }
            None => self.last = Some(since),
        }
    }

    /// The earliest time the next frame may take without going back.
    fn next(&self) -> Option<i64> {
        self.last.map(|l| l + self.step.unwrap_or(DEFAULT_STEP))
    }
}

impl TrackOut {
    /// The RTP time stamp `pts_since` (90 kHz) after the origin.
    fn timestamp(&self, pts_since: i64) -> u32 {
        let ticks = i128::from(pts_since) * i128::from(self.clock) / 90_000;
        // Two's complement wrap: RTP time stamps are modulo 2^32.
        self.rtp_base.wrapping_add(ticks as u32)
    }
}

/// The media state of one player.
#[derive(Debug, Default)]
pub(crate) struct Player {
    pub(crate) tracks: Vec<TrackOut>,
    pub(crate) paused: bool,
    started: bool,
    origin: i64,
    /// The wall-clock instant of the first send (the origin).
    start: Option<(Instant, SystemTime)>,
    /// A splice waits for the first frame of the new source.
    splice: bool,
    /// After a splice: the presentation time of the new source's first frame; nothing from
    /// before it is sent.
    floor: Option<i64>,
}

impl Player {
    /// Whether frames go out (a keyframe came after `PLAY`).
    #[cfg(test)]
    pub(crate) fn started(&self) -> bool {
        self.started
    }

    fn has_video(&self) -> bool {
        self.tracks.iter().any(|t| t.track == 0)
    }

    /// Stops sending until the next `PLAY` (and then the next keyframe).
    pub(crate) fn pause(&mut self) {
        self.paused = true;
        self.started = false;
    }

    /// Sends from the next keyframe on.
    pub(crate) fn resume(&mut self) {
        self.paused = false;
    }

    /// The frames from now on come from another source with its own presentation times:
    /// continue the RTP time line at its next keyframe (see the module docs).
    pub(crate) fn splice(&mut self) {
        self.splice = true;
        self.started = false;
    }

    /// Where the first frame of a spliced source goes on the time line (90 kHz since the
    /// origin): not before the wall clock, and after everything any track sent.
    fn splice_point(&self) -> i64 {
        let wall = self.start.map_or(0, |(at, _)| {
            i64::try_from(at.elapsed().as_micros() * 9 / 100).unwrap_or(i64::MAX)
        });
        self.tracks
            .iter()
            .filter_map(|t| t.sent.next())
            .fold(wall, i64::max)
    }

    /// The `RTP-Info` value of the `PLAY` answer: per track its URL, next sequence number
    /// and the RTP time stamp of the start.
    pub(crate) fn rtp_info(&self, base: &str) -> String {
        self.tracks
            .iter()
            .map(|t| {
                let rtptime = match self.start {
                    // A resumed player goes on on the same timeline.
                    Some((at, _)) => t.timestamp(
                        i64::try_from(at.elapsed().as_micros() * 9 / 100).unwrap_or(i64::MAX),
                    ),
                    None => t.rtp_base,
                };
                format!(
                    "url={base}trackID={};seq={};rtptime={rtptime}",
                    t.track, t.pkt.seq
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Sends one frame (if its track is set up and the player has started); returns the
    /// bytes sent or queued.
    pub(crate) fn on_frame(&mut self, frame: &Frame, out: &mut BytesMut) -> usize {
        if self.paused {
            return 0;
        }
        if !self.started {
            let starts = if self.has_video() {
                frame.track == 0 && frame.key
            } else {
                self.tracks.iter().any(|t| t.track == frame.track)
            };
            if !starts {
                return 0;
            }
            self.started = true;
            if self.splice {
                self.splice = false;
                if self.start.is_some() {
                    self.origin = frame.pts - self.splice_point();
                    self.floor = Some(frame.pts);
                }
            }
            if self.start.is_none() {
                self.origin = frame.pts;
                self.start = Some((Instant::now(), SystemTime::now()));
                // A sender report per track right away: a player can line the tracks up
                // from the first packet instead of waiting for the first interval.
                let reports = self.sender_reports(out);
                return reports + self.on_frame(frame, out);
            }
        }
        let Some(t) = self.tracks.iter_mut().find(|t| t.track == frame.track) else {
            return 0;
        };
        let since = frame.pts - self.origin;
        let early = match self.floor {
            // Anything of a spliced source from before its first frame.
            Some(floor) => frame.pts < floor,
            // Audio from before the start.
            None => since < 0 && frame.track != 0,
        };
        if early {
            return 0;
        }
        t.sent.note(since);
        let ts = t.timestamp(since);
        let mut bytes = 0;
        let transport = &t.transport;
        let mut emit = |packet: &[u8]| bytes += send(transport, out, false, packet);
        match t.payload {
            Payload::H264 => t.pkt.h264(ts, nal_units(&frame.data), &mut emit),
            Payload::H265 => t.pkt.h265(ts, nal_units(&frame.data), &mut emit),
            Payload::Aac => t.pkt.aac(ts, &frame.data, &mut emit),
            Payload::Opus => t.pkt.frame(ts, &frame.data, &mut emit),
        }
        bytes
    }

    /// RTCP sender reports for every track (once the player started); returns the bytes.
    pub(crate) fn sender_reports(&self, out: &mut BytesMut) -> usize {
        let Some((at, wall)) = self.start else {
            return 0;
        };
        let elapsed = at.elapsed();
        let ntp = rtcp::ntp(wall + elapsed);
        let since = i64::try_from(elapsed.as_micros() * 9 / 100).unwrap_or(i64::MAX);
        let mut bytes = 0;
        for t in &self.tracks {
            let report = rtcp::sender_report(
                t.pkt.ssrc,
                ntp,
                t.timestamp(since),
                t.pkt.packets,
                t.pkt.octets,
            );
            bytes += send(&t.transport, out, true, &report);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::packetize::parse_rtp;
    use bytes::Bytes;

    fn track(track: u8, payload: Payload, clock: u32, base: u32, rtp: u8) -> TrackOut {
        TrackOut {
            track,
            payload,
            clock,
            rtp_base: base,
            pkt: Packetizer::new(96 + track.min(1), 100 + u32::from(track), 0),
            transport: Transport::Tcp { rtp, rtcp: rtp + 1 },
            sent: Sent::default(),
        }
    }

    fn video(pts: i64, key: bool) -> Frame {
        let mut data = vec![0, 0, 0, 2, if key { 0x65 } else { 0x41 }, 0x88];
        data.extend_from_slice(&[0, 0, 0, 1, 0x06]);
        Frame {
            track: 0,
            pts,
            key,
            data: Bytes::from(data),
        }
    }

    fn audio(pts: i64) -> Frame {
        Frame {
            track: 1,
            pts,
            key: true,
            data: Bytes::from_static(&[0x21, 0x10, 0x04]),
        }
    }

    /// The RTP packets (even channels) in `out`: (channel, packet).
    fn rtp_frames(out: &[u8]) -> Vec<(u8, Vec<u8>)> {
        frames(out)
            .into_iter()
            .filter(|(c, _)| c % 2 == 0)
            .collect()
    }

    /// The interleaved frames in `out`: (channel, packet).
    fn frames(out: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut rest = out;
        let mut v = Vec::new();
        while rest.len() >= 4 {
            assert_eq!(rest[0], b'$');
            let len = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
            v.push((rest[1], rest[4..4 + len].to_vec()));
            rest = &rest[4 + len..];
        }
        v
    }

    #[test]
    fn starts_at_a_keyframe_and_maps_time_per_track() {
        let mut p = Player {
            tracks: vec![
                track(0, Payload::H264, 90_000, 1000, 0),
                track(1, Payload::Aac, 48_000, 5000, 2),
            ],
            ..Player::default()
        };
        let mut out = BytesMut::new();
        // Nothing before the first keyframe.
        assert_eq!(p.on_frame(&video(0, false), &mut out), 0);
        assert_eq!(p.on_frame(&audio(10), &mut out), 0);
        assert!(!p.started());
        // The keyframe is the origin.
        assert!(p.on_frame(&video(90_000, true), &mut out) > 0);
        // Audio from before the start is dropped, after it goes out at its own clock.
        assert_eq!(p.on_frame(&audio(89_000), &mut out), 0);
        p.on_frame(&audio(90_000 + 1920), &mut out);
        p.on_frame(&video(93_600, false), &mut out);
        let sent = rtp_frames(&out);
        assert_eq!(
            sent.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            vec![0, 0, 2, 0, 0]
        );
        let ts: Vec<u32> = sent
            .iter()
            .map(|(_, pkt)| parse_rtp(pkt).unwrap().0.timestamp)
            .collect();
        // Video: base, base + 3600; audio: base + 1920 * 48000 / 90000.
        assert_eq!(ts, vec![1000, 1000, 5000 + 1024, 4600, 4600]);
        // The marker is on the last packet of each access unit.
        let markers: Vec<bool> = sent
            .iter()
            .map(|(_, pkt)| parse_rtp(pkt).unwrap().0.marker)
            .collect();
        assert_eq!(markers, vec![false, true, true, false, true]);
    }

    #[test]
    fn a_splice_continues_every_track_after_what_was_sent() {
        let mut p = Player {
            tracks: vec![
                track(0, Payload::H264, 90_000, 1000, 0),
                track(1, Payload::Aac, 48_000, 5000, 2),
            ],
            ..Player::default()
        };
        let mut out = BytesMut::new();
        // The first source: video at 0, 3600, 7200; audio up to 1920 * 5 (beyond the video).
        p.on_frame(&video(0, true), &mut out);
        p.on_frame(&video(3600, false), &mut out);
        for k in 1..=5 {
            p.on_frame(&audio(1920 * k), &mut out);
        }
        p.on_frame(&video(7200, false), &mut out);
        let before = rtp_frames(&out);
        let last_seq = |ch: u8, sent: &[(u8, Vec<u8>)]| {
            sent.iter()
                .filter(|(c, _)| *c == ch)
                .map(|(_, pkt)| parse_rtp(pkt).unwrap().0.seq)
                .next_back()
                .unwrap()
        };
        let (v_seq, a_seq) = (last_seq(0, &before), last_seq(2, &before));
        out.clear();

        // The new source runs on its own (much earlier) clock and starts with audio and a
        // picture from before its keyframe: none of that goes out.
        p.splice();
        assert_eq!(p.on_frame(&audio(100), &mut out), 0);
        assert_eq!(p.on_frame(&video(50, false), &mut out), 0);
        assert!(p.on_frame(&video(200, true), &mut out) > 0);
        assert_eq!(
            p.on_frame(&audio(150), &mut out),
            0,
            "audio before the keyframe"
        );
        assert_eq!(
            p.on_frame(&video(190, false), &mut out),
            0,
            "a leading picture"
        );
        p.on_frame(&audio(200 + 960), &mut out);
        p.on_frame(&video(200 + 3600, false), &mut out);
        let after = rtp_frames(&out);
        let header = |i: usize| parse_rtp(&after[i].1).unwrap().0;
        // Sequence numbers go on per track.
        assert_eq!(header(0).seq, v_seq.wrapping_add(1));
        let audio_at = after.iter().position(|(c, _)| *c == 2).unwrap();
        assert_eq!(header(audio_at).seq, a_seq.wrapping_add(1));
        // The keyframe comes after everything sent: the latest audio (9600) plus one audio
        // step (1920), in 90 kHz; the audio of the new source keeps its offset to the video.
        let splice = 1920 * 5 + 1920;
        assert_eq!(header(0).timestamp, 1000 + splice);
        assert_eq!(
            header(audio_at).timestamp,
            5000 + u32::try_from((i64::from(splice) + 960) * 48_000 / 90_000).unwrap()
        );
        let last = after.last().unwrap();
        assert_eq!(
            parse_rtp(&last.1).unwrap().0.timestamp,
            1000 + splice + 3600
        );
    }

    #[test]
    fn b_frames_before_the_keyframe_time_wrap() {
        let t = track(0, Payload::H264, 90_000, 10, 0);
        assert_eq!(t.timestamp(-20), u32::MAX - 9);
        assert_eq!(t.timestamp(0), 10);
    }

    #[test]
    fn audio_only_players_start_at_the_first_frame_and_pause_stops_sending() {
        let mut p = Player {
            tracks: vec![track(1, Payload::Opus, 48_000, 0, 0)],
            ..Player::default()
        };
        let mut out = BytesMut::new();
        assert!(p.on_frame(&video(0, true), &mut out) == 0);
        assert!(p.on_frame(&audio(0), &mut out) > 0);
        p.pause();
        assert_eq!(p.on_frame(&audio(1800), &mut out), 0);
        p.resume();
        assert!(p.on_frame(&audio(3600), &mut out) > 0);
        let ts: Vec<u32> = rtp_frames(&out)
            .iter()
            .map(|(_, pkt)| parse_rtp(pkt).unwrap().0.timestamp)
            .collect();
        assert_eq!(ts, vec![0, 1920]);
        assert!(
            p.rtp_info("rtsp://h/x/")
                .starts_with("url=rtsp://h/x/trackID=1;seq=2;rtptime=")
        );
    }

    #[test]
    fn sender_reports_start_with_the_first_frame() {
        let mut p = Player {
            tracks: vec![
                track(0, Payload::H264, 90_000, 0, 0),
                track(1, Payload::Aac, 48_000, 0, 2),
            ],
            ..Player::default()
        };
        let mut out = BytesMut::new();
        assert_eq!(p.sender_reports(&mut out), 0);
        p.on_frame(&video(0, true), &mut out);
        // One report per track (on their RTCP channels) in front of the first packets.
        let sent = frames(&out);
        assert_eq!((sent[0].0, sent[1].0, sent[2].0), (1, 3, 0));
        assert_eq!((sent[0].1[1], sent[1].1[1]), (200, 200));
        out.clear();
        assert!(p.sender_reports(&mut out) > 0);
        assert_eq!(frames(&out).len(), 2);
    }

    #[tokio::test]
    async fn the_port_pool_hands_out_even_pairs_and_takes_them_back() {
        // Find a free even range first (ports in use by others are skipped anyway).
        let pool = PortPool::new(41_001, 41_011);
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let (a, b, lease) = pool.lease(ip, ip).unwrap();
        let (pa, pb) = (
            a.local_addr().unwrap().port(),
            b.local_addr().unwrap().port(),
        );
        assert_eq!(pa % 2, 0);
        assert_eq!(pb, pa + 1);
        assert_eq!(lease.port, pa);
        let mut held = vec![(a, b, lease)];
        // Five pairs; one network may hold four of them, another the rest.
        while let Some(more) = pool.lease(ip, ip) {
            held.push(more);
        }
        assert_eq!(held.len(), MIN_LEASES_PER_NET);
        let other: IpAddr = "192.0.2.7".parse().unwrap();
        held.push(pool.lease(ip, other).expect("the fifth pair"));
        assert!(pool.lease(ip, other).is_none(), "the pool has five pairs");
        held.remove(0);
        assert!(
            pool.lease(ip, ip).is_some(),
            "a returned pair is leased again"
        );
        assert!(PortPool::new(5000, 5000).lease(ip, ip).is_none());
    }

    #[tokio::test]
    async fn one_network_holds_at_most_an_eighth_of_a_large_pool() {
        let pool = PortPool::new(41_100, 41_163);
        assert_eq!(pool.per_net_max, 4);
        let pool = PortPool::new(41_100, 41_227);
        assert_eq!(pool.per_net_max, 8);
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let held: Vec<_> = std::iter::from_fn(|| pool.lease(ip, ip))
            .take(100)
            .collect();
        assert_eq!(held.len(), 8);
        drop(held);
        assert!(pool.lock().per_net.is_empty() && pool.lock().used.is_empty());
    }
}
