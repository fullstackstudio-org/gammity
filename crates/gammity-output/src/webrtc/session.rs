//! One WebRTC viewer: a task that drives the viewer's str0m `Rtc` with the datagrams the
//! shared port routes to it, its timers and the frames of the output.
//!
//! - **Start at a keyframe.** Frames that arrive before ICE and DTLS are up are kept from
//!   the last IDR picture on (the output hands over its GOP cache at attach). When the
//!   connection is up and that picture is at most [`START_BURST`] older than the newest frame,
//!   the kept frames go out at once (a picture right away, at a latency the browser's jitter
//!   buffer absorbs); an older one is dropped and the video starts at the next IDR picture.
//!   Audio starts with the video, so both begin in sync.
//! - **Keyframe requests.** A PLI or FIR means the browser cannot decode what follows; gammity
//!   cannot make a keyframe (it does not encode), so the video pauses until the stream's next
//!   IDR picture and goes on from there. Lost packets are repaired by NACK from str0m's send
//!   buffer.
//! - **Timing.** RTP time stamps are the presentation times of the stream (90 kHz for video,
//!   48 kHz for Opus); frames are written the moment they leave the stream, so the latency is
//!   the network's plus the browser's jitter buffer.
//! - **Payloads.** H.264 and H.265 access units go to str0m's packetisers as Annex B (RFC 6184
//!   and RFC 7798: single NAL units, aggregation and fragmentation units); AV1 temporal units
//!   as OBUs with size fields, which str0m's packetiser turns into the aggregation format of
//!   the AV1 RTP specification (the size fields dropped, `N` set at a sequence header).
//! - **ICE over TCP.** Packets that arrived on an ICE-TCP connection carry its queue; str0m's
//!   packets for that address go back on it, all others leave on the UDP port.
//! - **End.** The session ends when the viewer's ICE consent lapses, when ICE does not
//!   connect within [`CONNECT_TIMEOUT`], on a WHEP `DELETE`, when the session is closed (by
//!   an admin, `max_duration`, the access re-check) or the output stops.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_core::session::{REASON_SHUTDOWN, REASON_STREAM_STOPPED, REASON_TIMEOUT};
use gammity_core::{Session, SessionGuard};
use str0m::media::{Frequency, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::server::wire_addr;
use super::{Attached, MAX_GOP_BYTES, MAX_GOP_FRAMES, WebRtcOutputStats, starts_gop};
use crate::rtsp::media::{Frame, VideoCodec, nal_units};

/// Longest the viewer may take to connect (ICE and DTLS) after the answer.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The oldest keyframe a new viewer starts at, in 90 kHz ticks (500 ms).
pub(crate) const START_BURST: i64 = 45_000;
/// The close reason of a viewer whose connection lapsed.
const REASON_DISCONNECTED: &str = "disconnected";
/// Most ICE-TCP connections one session keeps.
const MAX_TCP_PEERS: usize = 8;

/// The queue of an ICE-TCP connection: packets put here are written to it, framed.
#[derive(Clone)]
pub(crate) struct TcpReply(pub(crate) mpsc::Sender<Vec<u8>>);

impl fmt::Debug for TcpReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TcpReply")
    }
}

/// A packet the shared port (or an ICE-TCP connection) routed to a session.
#[derive(Debug)]
pub(crate) struct Datagram {
    pub(crate) source: SocketAddr,
    pub(crate) at: Instant,
    pub(crate) data: Vec<u8>,
    /// It came on this ICE-TCP connection (`None`: on the UDP port).
    pub(crate) tcp: Option<TcpReply>,
}

/// What the server hands a new session.
pub(crate) struct SessionParams {
    pub(crate) rtc: Rtc,
    pub(crate) socket: Arc<UdpSocket>,
    pub(crate) v6_socket: bool,
    /// The local UDP candidate addresses, for the destination of received datagrams.
    pub(crate) locals: Vec<SocketAddr>,
    /// The local TCP candidate addresses.
    pub(crate) tcp_locals: Vec<SocketAddr>,
    pub(crate) datagrams: mpsc::Receiver<Datagram>,
    pub(crate) video: Option<(Mid, Pt)>,
    pub(crate) audio: Option<(Mid, Pt)>,
    pub(crate) remote: SocketAddr,
}

/// One viewer; see the module docs.
pub(crate) struct Viewer {
    rtc: Rtc,
    socket: Arc<UdpSocket>,
    v6_socket: bool,
    locals: Vec<SocketAddr>,
    tcp_locals: Vec<SocketAddr>,
    /// The ICE-TCP connections of the viewer, by its address.
    tcp_peers: HashMap<SocketAddr, TcpReply>,
    datagrams: mpsc::Receiver<Datagram>,
    video: Option<(Mid, Pt)>,
    /// The codec of the stream's video.
    codec: Option<VideoCodec>,
    audio: Option<(Mid, Pt)>,
    remote: SocketAddr,
    session: Arc<Session>,
    guard: SessionGuard,
    frames: mpsc::Receiver<Arc<Frame>>,
    stats: Arc<WebRtcOutputStats>,
    /// The stream has video: audio waits for the first keyframe.
    stream_video: bool,
    connected: bool,
    /// The video waits for an IDR picture.
    waiting_key: bool,
    /// Audio and video have started.
    started: bool,
    /// Frames kept until the connection is up (from an IDR picture on).
    pending: Vec<Arc<Frame>>,
    pending_bytes: usize,
    egress_bytes: HashMap<Mid, u64>,
    keyframe_requests: u64,
    rtt: Option<Duration>,
    loss: Option<f32>,
}

impl Viewer {
    pub(crate) fn new(p: SessionParams, attached: Attached) -> Self {
        let stream_video = attached.has_video;
        // Without video the cache holds nothing to start at.
        let pending = if stream_video {
            attached.gop
        } else {
            Vec::new()
        };
        Self {
            rtc: p.rtc,
            socket: p.socket,
            v6_socket: p.v6_socket,
            locals: p.locals,
            tcp_locals: p.tcp_locals,
            tcp_peers: HashMap::new(),
            datagrams: p.datagrams,
            video: p.video,
            codec: attached.codec,
            audio: p.audio,
            remote: p.remote,
            session: attached.session,
            guard: attached.guard,
            frames: attached.frames,
            stats: attached.stats,
            stream_video,
            connected: false,
            waiting_key: true,
            started: false,
            pending_bytes: pending.iter().map(|f| f.data.len()).sum(),
            pending,
            egress_bytes: HashMap::new(),
            keyframe_requests: 0,
            rtt: None,
            loss: None,
        }
    }

    /// Runs the session until it ends; see the module docs.
    pub(crate) async fn run(mut self, server: CancellationToken) {
        let born = Instant::now();
        let deadline = tokio::time::Instant::from_std(born + CONNECT_TIMEOUT);
        let session_cancel = self.session.cancel_token().clone();
        let reason = loop {
            let timeout = match self.drive().await {
                Ok(t) => t,
                Err(reason) => break reason,
            };
            let wake = tokio::time::Instant::from_std(timeout);
            let wake = if self.connected {
                wake
            } else {
                wake.min(deadline)
            };
            tokio::select! {
                // Timers first: a busy stream must never hold back RTCP, retransmissions and
                // ICE consent (the timer is only ready when it is due).
                biased;
                () = server.cancelled() => break REASON_SHUTDOWN,
                () = session_cancel.cancelled() => break "",
                () = tokio::time::sleep_until(wake) => {
                    if !self.connected && tokio::time::Instant::now() >= deadline {
                        break REASON_TIMEOUT;
                    }
                    if let Err(e) = self.rtc.handle_input(Input::Timeout(Instant::now())) {
                        tracing::debug!(session = %self.session.id(), "WebRTC session failed: {e}");
                        break REASON_DISCONNECTED;
                    }
                }
                d = self.datagrams.recv() => match d {
                    Some(d) => self.receive(&d),
                    None => break REASON_SHUTDOWN,
                },
                f = self.frames.recv() => match f {
                    Some(f) => self.on_frame(f),
                    None => break REASON_STREAM_STOPPED,
                },
            }
        };
        self.rtc.disconnect();
        if !reason.is_empty() {
            self.session.close(reason);
        }
        let why = self.session.close_reason().unwrap_or(reason).to_owned();
        tracing::info!(
            session = %self.session.id(),
            stream = %self.session.stream(),
            "WebRTC viewer {} left after {:.0?}: {why} ({} frames, {} bytes, rtt {:?}, loss {:?}, {} keyframe requests)",
            self.remote,
            born.elapsed(),
            self.session.chunks_sent.get(),
            self.session.bytes_sent.get(),
            self.rtt,
            self.loss,
            self.keyframe_requests,
        );
        drop(self.guard);
    }

    /// Sends what str0m has to send and handles its events; returns its next timer.
    async fn drive(&mut self) -> Result<Instant, &'static str> {
        loop {
            if !self.rtc.is_alive() {
                return Err(REASON_DISCONNECTED);
            }
            let out = match self.rtc.poll_output() {
                Ok(out) => out,
                Err(e) => {
                    tracing::debug!(session = %self.session.id(), "WebRTC session failed: {e}");
                    return Err(REASON_DISCONNECTED);
                }
            };
            match out {
                Output::Timeout(t) => return Ok(t),
                Output::Transmit(t) => self.send(&t).await,
                Output::Event(e) => self.on_event(e)?,
            }
        }
    }

    async fn send(&self, t: &Transmit) {
        if t.proto == Protocol::Tcp {
            // A full queue drops the packet like a lost datagram (NACK repairs media).
            if let Some(peer) = self.tcp_peers.get(&t.destination) {
                let _ = peer.0.try_send(t.contents.to_vec());
            }
            return;
        }
        let to = wire_addr(t.destination, self.v6_socket);
        if let Err(e) = self.socket.send_to(&t.contents, to).await {
            tracing::trace!(session = %self.session.id(), "WebRTC send to {to}: {e}");
        }
    }

    fn on_event(&mut self, e: Event) -> Result<(), &'static str> {
        match e {
            Event::Connected => {
                self.connected = true;
                tracing::debug!(session = %self.session.id(), "WebRTC viewer {} connected", self.remote);
                self.flush_pending();
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                return Err(REASON_DISCONNECTED);
            }
            Event::KeyframeRequest(r) if self.video.is_some_and(|(mid, _)| mid == r.mid) => {
                self.keyframe_requests += 1;
                self.stats.keyframe_requests.inc();
                // Nothing that follows decodes until the next IDR picture.
                self.waiting_key = true;
            }
            Event::MediaEgressStats(s) => {
                self.egress_bytes.insert(s.mid, s.bytes);
                self.session
                    .bytes_sent
                    .set(self.egress_bytes.values().sum());
                if s.rtt.is_some() {
                    self.rtt = s.rtt;
                }
                if s.loss.is_some() {
                    self.loss = s.loss;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The local address a packet from `source` was sent to.
    fn destination(locals: &[SocketAddr], source: SocketAddr) -> SocketAddr {
        locals
            .iter()
            .find(|l| l.is_ipv4() == source.is_ipv4())
            .or_else(|| locals.first())
            .copied()
            .unwrap_or(source)
    }

    fn receive(&mut self, d: &Datagram) {
        let Ok(contents) = d.data.as_slice().try_into() else {
            return;
        };
        let (proto, destination) = match &d.tcp {
            Some(reply) => {
                if !self.tcp_peers.contains_key(&d.source) {
                    if self.tcp_peers.len() >= MAX_TCP_PEERS {
                        // Connections that went away free their place.
                        self.tcp_peers.retain(|_, r| !r.0.is_closed());
                    }
                    if self.tcp_peers.len() >= MAX_TCP_PEERS {
                        return;
                    }
                    self.tcp_peers.insert(d.source, reply.clone());
                }
                (Protocol::Tcp, Self::destination(&self.tcp_locals, d.source))
            }
            None => (Protocol::Udp, Self::destination(&self.locals, d.source)),
        };
        let input = Input::Receive(
            d.at,
            Receive {
                proto,
                source: d.source,
                destination,
                contents,
            },
        );
        if let Err(e) = self.rtc.handle_input(input) {
            tracing::trace!(session = %self.session.id(), "WebRTC datagram from {}: {e}", d.source);
        }
    }

    fn on_frame(&mut self, frame: Arc<Frame>) {
        if self.connected {
            self.write(&frame);
            return;
        }
        if !self.stream_video {
            return;
        }
        let idr = starts_gop(self.codec, &frame);
        if idr {
            self.pending.clear();
            self.pending_bytes = 0;
        }
        if !self.pending.is_empty() || idr {
            self.pending_bytes += frame.data.len();
            self.pending.push(frame);
            if self.pending.len() > MAX_GOP_FRAMES || self.pending_bytes > MAX_GOP_BYTES {
                self.pending.clear();
                self.pending_bytes = 0;
            }
        }
    }

    /// The connection is up: start at the kept keyframe if it is recent, else at the next.
    fn flush_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        let first = pending.iter().find(|f| f.track == 0).map(|f| f.pts);
        let last = pending.iter().rev().find(|f| f.track == 0).map(|f| f.pts);
        if let (Some(first), Some(last)) = (first, last)
            && last - first <= START_BURST
        {
            for f in &pending {
                self.write(f);
            }
        }
    }

    fn write(&mut self, frame: &Frame) {
        let (mid, pt, time, data): (Mid, Pt, MediaTime, Vec<u8>) = if frame.track == 0 {
            let Some((mid, pt)) = self.video else {
                return;
            };
            if self.waiting_key {
                if !starts_gop(self.codec, frame) {
                    self.session.dropped_chunks.inc();
                    return;
                }
                self.waiting_key = false;
                self.started = true;
            }
            let pts = u64::try_from(frame.pts).unwrap_or(0);
            let data = match self.codec {
                // Section 5 OBUs: what the AV1 packetiser takes.
                Some(VideoCodec::Av1) => frame.data.to_vec(),
                _ => annex_b(&frame.data),
            };
            (mid, pt, MediaTime::new(pts, Frequency::NINETY_KHZ), data)
        } else {
            let Some((mid, pt)) = self.audio else {
                return;
            };
            if self.stream_video && self.video.is_some() && !self.started {
                return;
            }
            let pts = u64::try_from(frame.pts).unwrap_or(0);
            (
                mid,
                pt,
                MediaTime::new(pts * 48_000 / 90_000, Frequency::FORTY_EIGHT_KHZ),
                frame.data.to_vec(),
            )
        };
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        match writer.write(pt, Instant::now(), time, data) {
            Ok(()) => self.session.chunks_sent.inc(),
            Err(e) => {
                tracing::debug!(session = %self.session.id(), "WebRTC write failed: {e}");
                self.session.dropped_chunks.inc();
            }
        }
    }
}

/// Length-prefixed NAL units to Annex B (what str0m's H.264 and H.265 packetisers split).
pub(crate) fn annex_b(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in nal_units(data) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_prefixed_to_annex_b() {
        let data = [0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 1, 0x68];
        assert_eq!(
            annex_b(&data),
            vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68]
        );
        // A truncated unit is left out, nothing panics.
        assert_eq!(annex_b(&[0, 0, 0, 9, 1]), Vec::<u8>::new());
    }
}
