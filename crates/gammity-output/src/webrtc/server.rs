//! The shared UDP port of the WebRTC server and the creation of viewer sessions.
//!
//! One socket serves every viewer. Its receive task owns the routing table: a datagram from
//! a known address goes to that session's queue; a STUN binding request from an unknown
//! address goes to the session whose ICE ufrag its `USERNAME` names (and the address is
//! remembered, at most [`MAX_ADDRS`] per session); everything else is dropped without
//! state. Sessions send on the same socket themselves. A session's queue that is full drops
//! the datagram (RTCP and STUN are retried by the browser).
//!
//! **Candidates.** The answer offers host candidates on the port of `listen`: the addresses
//! of `public_ips`, else the bound address, else the address this machine uses to reach the
//! viewer (looked up in the routing table, nothing is sent). A configured STUN server adds a
//! server-reflexive candidate. gammity is ICE-lite: it never sends checks of its own, it
//! answers the viewer's, so the viewer's own candidates are not needed (no trickle). A
//! viewer behind a relay (TURN, see [`super::ice`]) reaches the host candidates from the
//! relay's address; its checks are routed by their ufrag like any other.
//!
//! **ICE over TCP** (RFC 6544, `tcp_listen`): the same addresses on the TCP port as passive
//! candidates. A connection's first frame (RFC 4571 framing: a 16-bit length before every
//! packet) must be a binding request for a session, else it is closed; after that its frames
//! go to that session like datagrams, and the session's packets for that address go back on
//! it. A connection that does not send its first frame within [`TCP_FIRST_FRAME`] is
//! closed; at most [`MAX_TCP_CONNECTIONS`] connections per viewer slot exist.
//!
//! **Limits.** `max_sessions` over all outputs and `max_sessions_per_ip` per viewer address,
//! taken before the output opens its session.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use std::sync::atomic::{AtomicUsize, Ordering};

use gammity_core::session::REASON_CLIENT_CLOSED;
use str0m::change::SdpOffer;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Mid, Pt};
use str0m::net::{Protocol, TcpType};
use str0m::{Candidate, IceCreds, RtcConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::ice::IceServerConfig;
use super::sdp::H264Option;
use super::session::{Datagram, SessionParams, TcpReply, Viewer};
use super::{Attached, WebRtcRegistry, WhepError, WhepOffer, crypto, lock, stun};
use crate::rtsp::media::VideoCodec;

/// Most addresses one session may receive from (one per candidate pair the browser tries).
const MAX_ADDRS: usize = 8;
/// Datagrams that may wait for one session.
const SESSION_QUEUE: usize = 512;
/// Largest datagram read.
const MAX_DATAGRAM: usize = 2048;
/// How often the STUN server is asked for the public address.
const STUN_INTERVAL: Duration = Duration::from_secs(60);
/// Socket buffers: a burst of a keyframe to many viewers must not be dropped by the kernel.
const SEND_BUFFER: usize = 8 << 20;
const RECV_BUFFER: usize = 2 << 20;
/// Longest an ICE-TCP connection may take to send its first frame.
pub(crate) const TCP_FIRST_FRAME: Duration = Duration::from_secs(10);
/// ICE-TCP connections per viewer slot (`max_sessions`), plus a few for connections that
/// have not said whom they are for yet.
const MAX_TCP_CONNECTIONS: usize = 2;
/// Largest frame accepted on an ICE-TCP connection (browsers send at most a datagram's
/// worth).
const MAX_TCP_FRAME: usize = 4096;
/// Packets that may wait to be written on one ICE-TCP connection.
const TCP_QUEUE: usize = 1024;
/// Payload types of the H.265 Main and Main 10 profiles (and their RTX).
const PT_H265_MAIN: (u8, u8) = (102, 103);
const PT_H265_MAIN10: (u8, u8) = (104, 105);

/// How the server runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebRtcServerConfig {
    /// UDP address to bind.
    pub listen: SocketAddr,
    /// Addresses announced as host candidates (with the bound port).
    pub public_ips: Vec<IpAddr>,
    /// STUN server (`host:port`) for a server-reflexive candidate.
    pub stun_server: Option<String>,
    /// Most viewers over all outputs.
    pub max_sessions: usize,
    /// Most viewers from one address.
    pub max_sessions_per_ip: usize,
    /// TCP address for ICE over TCP (passive candidates), if any.
    pub tcp_listen: Option<SocketAddr>,
    /// STUN and TURN servers for the viewers.
    pub ice_servers: Vec<IceServerConfig>,
}

enum Cmd {
    Add {
        ufrag: String,
        tx: mpsc::Sender<Datagram>,
    },
    Remove {
        ufrag: String,
    },
}

/// The ICE-TCP port: its address and the sessions by ufrag.
struct Tcp {
    local: SocketAddr,
    routes: Mutex<HashMap<String, mpsc::Sender<Datagram>>>,
    connections: AtomicUsize,
}

#[derive(Default)]
struct Slots {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
}

struct Shared {
    socket: Arc<UdpSocket>,
    local: SocketAddr,
    config: WebRtcServerConfig,
    cancel: CancellationToken,
    cmd: mpsc::UnboundedSender<Cmd>,
    slots: Mutex<Slots>,
    /// Session token -> (base path of the output, session).
    sessions: Mutex<HashMap<String, (String, Arc<gammity_core::Session>)>>,
    srflx: Mutex<Option<SocketAddr>>,
    stun_pending: Mutex<Option<[u8; 12]>>,
    tcp: Option<Tcp>,
}

/// The running WebRTC server; see the module docs. Cheap to clone.
#[derive(Clone)]
pub struct WebRtcServer {
    shared: Arc<Shared>,
    registry: WebRtcRegistry,
}

impl std::fmt::Debug for WebRtcServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRtcServer")
            .field("local", &self.shared.local)
            .finish_non_exhaustive()
    }
}

/// A viewer slot of the server; dropping it frees the slot.
pub(crate) struct Slot {
    shared: Arc<Shared>,
    ip: IpAddr,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut slots = lock(&self.shared.slots);
        slots.total = slots.total.saturating_sub(1);
        if let Some(n) = slots.per_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                slots.per_ip.remove(&self.ip);
            }
        }
    }
}

/// `addr` with an IPv4-mapped IPv6 address turned into IPv4.
fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// 16 random bytes in hex.
fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    if getrandom::fill(&mut bytes).is_err() {
        // No random source: the session cannot be made safely. A constant would make
        // tokens guessable, so make them unusable instead.
        return String::new();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl WebRtcServer {
    /// Binds the port and starts the receive task; installs the server in `registry`.
    pub async fn start(config: WebRtcServerConfig, registry: WebRtcRegistry) -> io::Result<Self> {
        let socket = bind(config.listen)?;
        let local = socket.local_addr()?;
        let socket = Arc::new(socket);
        let listener = match config.tcp_listen {
            Some(addr) => Some(bind_tcp(addr)?),
            None => None,
        };
        let tcp = match &listener {
            Some(l) => Some(Tcp {
                local: l.local_addr()?,
                routes: Mutex::default(),
                connections: AtomicUsize::new(0),
            }),
            None => None,
        };
        let (cmd, cmds) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            socket: Arc::clone(&socket),
            local,
            config,
            cancel: CancellationToken::new(),
            cmd,
            slots: Mutex::default(),
            sessions: Mutex::default(),
            srflx: Mutex::new(None),
            stun_pending: Mutex::new(None),
            tcp,
        });
        tokio::spawn(receive(Arc::clone(&shared), cmds));
        if let Some(listener) = listener {
            tokio::spawn(tcp_accept(Arc::clone(&shared), listener));
        }
        if let Some(server) = shared.config.stun_server.clone() {
            tokio::spawn(stun_refresh(Arc::clone(&shared), server));
        }
        let server = Self { shared, registry };
        server.registry.set_server(Some(server.clone()));
        match server.tcp_addr() {
            Some(tcp) => tracing::info!("WebRTC server on udp {local} and tcp {tcp}"),
            None => tracing::info!("WebRTC server on udp {local}"),
        }
        Ok(server)
    }

    /// The bound address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.shared.local
    }

    /// The bound address of the ICE-TCP port, if it runs.
    #[must_use]
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.shared.tcp.as_ref().map(|t| t.local)
    }

    /// The STUN and TURN servers for a viewer with user `user` (see [`super::ice`]).
    #[must_use]
    pub fn ice_links(&self, user: Option<&str>) -> Vec<super::IceLink> {
        super::ice::links(&self.shared.config.ice_servers, user)
    }

    /// The server-reflexive address the STUN server reported, if any.
    #[must_use]
    pub fn reflexive_addr(&self) -> Option<SocketAddr> {
        *lock(&self.shared.srflx)
    }

    /// Viewers right now.
    #[must_use]
    pub fn sessions(&self) -> usize {
        lock(&self.shared.slots).total
    }

    /// Stops the server: every viewer is disconnected and the port is closed.
    pub async fn stop(&self) {
        self.registry.set_server(None);
        self.shared.cancel.cancel();
        let sessions: Vec<_> = lock(&self.shared.sessions).drain().collect();
        for (_, (_, session)) in sessions {
            session.close(gammity_core::session::REASON_SHUTDOWN);
        }
        tracing::info!("WebRTC server on udp {} stopped", self.shared.local);
    }

    /// Takes a viewer slot for `ip`.
    pub(crate) fn admit(&self, ip: IpAddr) -> Result<Slot, WhepError> {
        let ip = ip.to_canonical();
        let mut slots = lock(&self.shared.slots);
        if slots.total >= self.shared.config.max_sessions {
            return Err(WhepError::Full("webrtc.max_sessions"));
        }
        let n = slots.per_ip.entry(ip).or_insert(0);
        if *n >= self.shared.config.max_sessions_per_ip {
            return Err(WhepError::Full("webrtc.max_sessions_per_ip"));
        }
        *n += 1;
        slots.total += 1;
        Ok(Slot {
            shared: Arc::clone(&self.shared),
            ip,
        })
    }

    /// Ends session `token` of the output at `base`.
    pub(crate) fn close(&self, base: &str, token: &str) -> bool {
        let mut sessions = lock(&self.shared.sessions);
        match sessions.get(token) {
            Some((b, session)) if b == base => {
                session.close(REASON_CLIENT_CLOSED);
                sessions.remove(token);
                true
            }
            _ => false,
        }
    }

    /// The host candidates for a viewer at `remote`, the server-reflexive one, and the
    /// passive TCP candidates.
    fn candidates(&self, remote: IpAddr) -> Vec<Candidate> {
        let port = self.shared.local.port();
        let mut hosts: Vec<SocketAddr> = self
            .shared
            .config
            .public_ips
            .iter()
            .map(|ip| SocketAddr::new(*ip, port))
            .collect();
        if hosts.is_empty() {
            let bound = self.shared.local.ip();
            let ip = if bound.is_unspecified() {
                route_to(remote).unwrap_or(bound)
            } else {
                bound
            };
            hosts.push(SocketAddr::new(ip.to_canonical(), port));
        }
        let mut out: Vec<Candidate> = hosts
            .iter()
            .filter_map(|a| Candidate::host(*a, "udp").ok())
            .collect();
        if let Some(srflx) = self.reflexive_addr()
            && let Some(base) = hosts.iter().find(|h| h.is_ipv4() == srflx.is_ipv4())
            && !hosts.contains(&srflx)
            && let Ok(c) = Candidate::server_reflexive(srflx, *base, "udp")
        {
            out.push(c);
        }
        if let Some(tcp) = &self.shared.tcp {
            for host in &hosts {
                let addr = SocketAddr::new(host.ip(), tcp.local.port());
                if let Ok(c) = Candidate::builder()
                    .tcp()
                    .host(addr)
                    .tcptype(TcpType::Passive)
                    .build()
                {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Makes the session of an attached viewer: negotiates the offer, starts the session
    /// task and routes the viewer's datagrams to it. Returns the answer and the token.
    pub(crate) fn start_session(
        &self,
        offer: &WhepOffer,
        attached: Attached,
        slot: Slot,
        base: &str,
    ) -> Result<(String, String), WhepError> {
        let parsed = SdpOffer::from_sdp_string(&offer.sdp)
            .map_err(|e| WhepError::BadOffer(format!("the offer is not a valid SDP: {e}")))?;
        let cert = crypto::certificate().ok_or_else(|| {
            WhepError::Unavailable("no DTLS certificate could be made".to_owned())
        })?;
        let ufrag = random_hex(8);
        let pass = random_hex(16);
        let token = random_hex(16);
        if token.is_empty() || ufrag.is_empty() || pass.is_empty() {
            return Err(WhepError::Unavailable("no random source".to_owned()));
        }
        let now = Instant::now();
        let mut config = RtcConfig::new()
            .set_crypto_provider(crypto::provider())
            .set_dtls_cert(cert)
            .set_ice_lite(true)
            .set_local_ice_credentials(IceCreds {
                ufrag: ufrag.clone(),
                pass,
            })
            .clear_codecs()
            .enable_opus(true, false)
            .set_stats_interval(Some(Duration::from_secs(2)));
        // Only the codec of the stream: gammity does not transcode.
        match attached.codec {
            Some(VideoCodec::H264) => config = config.enable_h264(true),
            Some(VideoCodec::H265) => {
                let codecs = config.codec_config();
                for (pt, rtx, profile) in [
                    (PT_H265_MAIN.0, PT_H265_MAIN.1, 1),
                    (PT_H265_MAIN10.0, PT_H265_MAIN10.1, 2),
                ] {
                    // Main tier, level 6.0: the level only caps what the browser announces.
                    codecs.add_h265(pt.into(), Some(rtx.into()), profile, 0, 180);
                }
            }
            Some(VideoCodec::Av1) => config = config.enable_av1(true),
            None => {}
        }
        let mut rtc = config.build(now);
        let locals = self.candidates(offer.remote.ip());
        let (tcp_locals, udp_locals): (Vec<SocketAddr>, Vec<SocketAddr>) = {
            let (tcp, udp): (Vec<&Candidate>, Vec<&Candidate>) =
                locals.iter().partition(|c| c.proto() == Protocol::Tcp);
            (
                tcp.iter().map(|c| c.addr()).collect(),
                udp.iter().map(|c| c.addr()).collect(),
            )
        };
        for c in locals {
            rtc.add_local_candidate(c);
        }
        let answer = rtc
            .sdp_api()
            .accept_offer(parsed)
            .map_err(|e| WhepError::BadOffer(format!("the offer cannot be answered: {e}")))?;

        // The media the browser wants to receive (str0m reports them as events later).
        let (video, audio) = super::sdp::first_mids(&offer.sdp);
        let video = video.map(|m| Mid::from(m.as_str()));
        let audio = audio.map(|m| Mid::from(m.as_str()));
        let accepted: Vec<PayloadParams> = video
            .and_then(|mid| rtc.writer(mid))
            .map(|w| w.payload_params().copied().collect())
            .unwrap_or_default();
        let h264: Vec<H264Option> = accepted
            .iter()
            .filter(|p| p.spec().codec == Codec::H264)
            .map(|p| H264Option {
                pt: *p.pt(),
                mode: p.spec().format.packetization_mode.unwrap_or(0),
                profile_level_id: p.spec().format.profile_level_id.unwrap_or(0x42_001f),
            })
            .collect();
        let h264_choice = super::sdp::pick_h264(&h264, attached.profile);
        let video_pt: Option<Pt> = match attached.codec {
            Some(VideoCodec::H264) => h264_choice.map(|c| Pt::from(c.pt)),
            Some(VideoCodec::H265) => pick_h265(&accepted, attached.hevc_profile),
            Some(VideoCodec::Av1) => accepted
                .iter()
                .find(|p| p.spec().codec == Codec::Av1)
                .map(|p| p.pt()),
            None => None,
        };
        let opus_pt = audio.and_then(|mid| rtc.writer(mid)).and_then(|w| {
            w.payload_params()
                .find(|p| p.spec().codec == Codec::Opus)
                .map(|p| p.pt())
        });
        if let Some(codec) = attached.codec
            && attached.has_video
            && video.is_some()
            && video_pt.is_none()
        {
            tracing::info!(session = %attached.session.id(), "WebRTC viewer {} refused: its offer does not accept {} video", offer.remote, codec.name());
            return Err(WhepError::CodecNotOffered(not_offered(codec)));
        }
        if video_pt.is_none() && opus_pt.is_none() {
            return Err(WhepError::BadOffer(
                "the offer accepts neither the video of the stream nor Opus audio".to_owned(),
            ));
        }
        if let (Some(VideoCodec::H264), Some(choice), Some(src)) =
            (attached.codec, h264_choice, attached.profile)
            && !super::sdp::profile_fits(choice.profile_level_id, src)
        {
            tracing::warn!(
                session = %attached.session.id(),
                "WebRTC viewer {} accepts H.264 up to {} only, the stream is {}: it may not decode it (use a rendition with a Baseline or Main profile)",
                offer.remote,
                super::sdp::profile_name(choice.profile_level_id),
                super::sdp::profile_name(src),
            );
        }

        let (tx, rx) = mpsc::channel(SESSION_QUEUE);
        if let Some(tcp) = &self.shared.tcp {
            lock(&tcp.routes).insert(ufrag.clone(), tx.clone());
        }
        let _ = self.shared.cmd.send(Cmd::Add {
            ufrag: ufrag.clone(),
            tx,
        });
        lock(&self.shared.sessions).insert(
            token.clone(),
            (base.to_owned(), Arc::clone(&attached.session)),
        );
        let params = SessionParams {
            rtc,
            socket: Arc::clone(&self.shared.socket),
            v6_socket: self.shared.local.is_ipv6(),
            locals: udp_locals,
            tcp_locals,
            datagrams: rx,
            video: video.zip(video_pt),
            audio: audio.zip(opus_pt),
            remote: offer.remote,
        };
        let shared = Arc::clone(&self.shared);
        let cancel = self.shared.cancel.child_token();
        let key = token.clone();
        tokio::spawn(async move {
            let viewer = Viewer::new(params, attached);
            viewer.run(cancel).await;
            drop(slot);
            if let Some(tcp) = &shared.tcp {
                lock(&tcp.routes).remove(&ufrag);
            }
            let _ = shared.cmd.send(Cmd::Remove { ufrag });
            lock(&shared.sessions).remove(&key);
        });
        Ok((answer.to_sdp_string(), token))
    }
}

/// The H.265 payload type to send with: the profile of the stream when the browser accepted
/// it (Main or Main 10), else the first H.265 it accepted.
fn pick_h265(accepted: &[PayloadParams], source: Option<u8>) -> Option<Pt> {
    let profile = |p: &PayloadParams| {
        let f = p.spec().format;
        f.h265_profile_tier_level
            .map(|ptl| ptl.profile().to_id())
            .or_else(|| f.profile_id.and_then(|id| u8::try_from(id).ok()))
            .unwrap_or(1)
    };
    let h265: Vec<&PayloadParams> = accepted
        .iter()
        .filter(|p| p.spec().codec == Codec::H265)
        .collect();
    source
        .and_then(|src| h265.iter().find(|p| profile(p) == src))
        .or_else(|| h265.first())
        .map(|p| p.pt())
}

/// Why an offer with video cannot get the stream's `codec`.
fn not_offered(codec: VideoCodec) -> String {
    let hint = match codec {
        VideoCodec::H264 => "a browser that plays H.264 with packetization-mode 1",
        VideoCodec::H265 => "Safari, or a browser with H.265 decoding for WebRTC",
        VideoCodec::Av1 => "Chrome, Edge or Firefox",
    };
    format!(
        "the stream's video is {}, which this browser does not accept over WebRTC \
         (gammity does not transcode for it): play it with {hint}, or point the output \
         at an H.264 rendition",
        codec.name()
    )
}

/// The local address this machine uses to reach `remote` (no packet is sent).
fn route_to(remote: IpAddr) -> Option<IpAddr> {
    let remote = remote.to_canonical();
    if remote.is_loopback() {
        return Some(remote);
    }
    let any: SocketAddr = if remote.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let probe = std::net::UdpSocket::bind(any).ok()?;
    probe.connect((remote, 9)).ok()?;
    Some(probe.local_addr().ok()?.ip())
}

fn bind(addr: SocketAddr) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        // `[::]` takes IPv4 viewers too.
        let _ = socket.set_only_v6(false);
    }
    let _ = socket.set_send_buffer_size(SEND_BUFFER);
    let _ = socket.set_recv_buffer_size(RECV_BUFFER);
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    UdpSocket::from_std(socket.into())
}

fn bind_tcp(addr: SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        let _ = socket.set_only_v6(false);
    }
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(128)?;
    TcpListener::from_std(socket.into())
}

/// Accepts ICE-TCP connections (see the module docs).
async fn tcp_accept(shared: Arc<Shared>, listener: TcpListener) {
    let Some(tcp) = &shared.tcp else { return };
    let cap = shared
        .config
        .max_sessions
        .saturating_mul(MAX_TCP_CONNECTIONS)
        .saturating_add(16);
    loop {
        let got = tokio::select! {
            () = shared.cancel.cancelled() => return,
            got = listener.accept() => got,
        };
        let (stream, peer) = match got {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("WebRTC TCP port: {e}");
                // Out of file descriptors and the like: do not spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        if tcp.connections.fetch_add(1, Ordering::Relaxed) >= cap {
            tcp.connections.fetch_sub(1, Ordering::Relaxed);
            tracing::debug!("WebRTC TCP connection from {peer} refused: too many connections");
            continue;
        }
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            tcp_connection(&shared, stream, canonical(peer)).await;
            if let Some(tcp) = &shared.tcp {
                tcp.connections.fetch_sub(1, Ordering::Relaxed);
            }
        });
    }
}

/// Reads one RFC 4571 frame into `buf`; `false` at the end of the stream or on a frame that
/// is empty or too large.
async fn read_frame(rd: &mut tokio::net::tcp::OwnedReadHalf, buf: &mut Vec<u8>) -> bool {
    let mut len = [0u8; 2];
    if rd.read_exact(&mut len).await.is_err() {
        return false;
    }
    let len = usize::from(u16::from_be_bytes(len));
    if len == 0 || len > MAX_TCP_FRAME {
        return false;
    }
    buf.resize(len, 0);
    rd.read_exact(buf).await.is_ok()
}

/// One ICE-TCP connection: its first frame names the session, the rest goes to it; the
/// session's packets for this address come back through the queue and are written framed.
async fn tcp_connection(shared: &Shared, stream: TcpStream, peer: SocketAddr) {
    let Some(tcp) = &shared.tcp else { return };
    let _ = stream.set_nodelay(true);
    let (mut rd, mut wr) = stream.into_split();
    let mut buf = Vec::with_capacity(MAX_TCP_FRAME);
    let first = tokio::time::timeout(TCP_FIRST_FRAME, read_frame(&mut rd, &mut buf)).await;
    if !matches!(first, Ok(true)) {
        return;
    }
    let Some(session) = stun::local_ufrag(&buf).and_then(|u| lock(&tcp.routes).get(u).cloned())
    else {
        tracing::debug!(
            "WebRTC TCP connection from {peer} closed: not a binding request for a session"
        );
        return;
    };
    let (reply, mut outgoing) = mpsc::channel::<Vec<u8>>(TCP_QUEUE);
    let done = shared.cancel.child_token();
    let writer_done = done.clone();
    let writer = tokio::spawn(async move {
        let mut framed = Vec::with_capacity(MAX_DATAGRAM + 2);
        loop {
            let packet = tokio::select! {
                () = writer_done.cancelled() => return,
                p = outgoing.recv() => match p {
                    Some(p) => p,
                    None => return,
                },
            };
            let Ok(len) = u16::try_from(packet.len()) else {
                continue;
            };
            framed.clear();
            framed.extend_from_slice(&len.to_be_bytes());
            framed.extend_from_slice(&packet);
            if wr.write_all(&framed).await.is_err() {
                writer_done.cancel();
                return;
            }
        }
    });
    let reply = TcpReply(reply);
    loop {
        let datagram = Datagram {
            source: peer,
            at: Instant::now(),
            data: std::mem::take(&mut buf),
            tcp: Some(reply.clone()),
        };
        if session.send(datagram).await.is_err() {
            // The session ended.
            break;
        }
        let more = tokio::select! {
            () = done.cancelled() => false,
            more = read_frame(&mut rd, &mut buf) => more,
        };
        if !more {
            break;
        }
    }
    done.cancel();
    let _ = writer.await;
}

/// Routing state of the receive task.
#[derive(Default)]
struct Routes {
    by_addr: HashMap<SocketAddr, String>,
    by_ufrag: HashMap<String, (mpsc::Sender<Datagram>, Vec<SocketAddr>)>,
}

impl Routes {
    fn apply(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Add { ufrag, tx } => {
                self.by_ufrag.insert(ufrag, (tx, Vec::new()));
            }
            Cmd::Remove { ufrag } => {
                if let Some((_, addrs)) = self.by_ufrag.remove(&ufrag) {
                    for a in addrs {
                        if self.by_addr.get(&a) == Some(&ufrag) {
                            self.by_addr.remove(&a);
                        }
                    }
                }
            }
        }
    }

    /// The session queue for a datagram from `source`.
    fn route(&mut self, source: SocketAddr, packet: &[u8]) -> Option<&mpsc::Sender<Datagram>> {
        if let Some(ufrag) = self.by_addr.get(&source) {
            return self.by_ufrag.get(ufrag).map(|(tx, _)| tx);
        }
        let ufrag = stun::local_ufrag(packet)?;
        let (tx, addrs) = self.by_ufrag.get_mut(ufrag)?;
        if addrs.len() >= MAX_ADDRS {
            return None;
        }
        addrs.push(source);
        self.by_addr.insert(source, ufrag.to_owned());
        Some(tx)
    }
}

async fn receive(shared: Arc<Shared>, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
    let mut routes = Routes::default();
    let mut buf = vec![0u8; MAX_DATAGRAM];
    loop {
        tokio::select! {
            () = shared.cancel.cancelled() => break,
            Some(cmd) = cmds.recv() => routes.apply(cmd),
            got = shared.socket.recv_from(&mut buf) => {
                let (n, source) = match got {
                    Ok(v) => v,
                    Err(e) => {
                        // ICMP errors of earlier sends (a viewer gone) surface here on some
                        // systems; they concern no one in particular.
                        tracing::trace!("WebRTC port: {e}");
                        continue;
                    }
                };
                let packet = &buf[..n];
                let source = canonical(source);
                if let Some(tx) = routes.route(source, packet) {
                    let _ = tx.try_send(Datagram {
                        source,
                        at: Instant::now(),
                        data: packet.to_vec(),
                        tcp: None,
                    });
                    continue;
                }
                if let Some(id) = stun::success_id(packet) {
                    let mut pending = lock(&shared.stun_pending);
                    if *pending == Some(id) {
                        *pending = None;
                        drop(pending);
                        if let Some(mapped) = stun::mapped_address(packet) {
                            let mapped = canonical(mapped);
                            let mut srflx = lock(&shared.srflx);
                            if *srflx != Some(mapped) {
                                tracing::info!("WebRTC public address (STUN): {mapped}");
                                *srflx = Some(mapped);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Asks the STUN server for the public address of the port, every [`STUN_INTERVAL`].
async fn stun_refresh(shared: Arc<Shared>, server: String) {
    let mut tick = tokio::time::interval(STUN_INTERVAL);
    loop {
        tokio::select! {
            () = shared.cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let target = match tokio::net::lookup_host(&server).await {
            Ok(mut addrs) => {
                addrs.find(|a| a.is_ipv4() == shared.local.is_ipv4() || shared.local.is_ipv6())
            }
            Err(e) => {
                tracing::warn!("WebRTC STUN server {server}: {e}");
                continue;
            }
        };
        let Some(target) = target else { continue };
        let mut id = [0u8; 12];
        if getrandom::fill(&mut id).is_err() {
            continue;
        }
        *lock(&shared.stun_pending) = Some(id);
        let target = wire_addr(target, shared.local.is_ipv6());
        if let Err(e) = shared
            .socket
            .send_to(&stun::binding_request(id), target)
            .await
        {
            tracing::warn!("WebRTC STUN server {server}: {e}");
        }
    }
}

/// `addr` as the socket wants it: IPv4 addresses as IPv4-mapped IPv6 on an IPv6 socket.
pub(crate) fn wire_addr(addr: SocketAddr, v6_socket: bool) -> SocketAddr {
    match (addr, v6_socket) {
        (SocketAddr::V4(v4), true) => {
            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
        }
        _ => addr,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn routes_learn_addresses_from_binding_requests_only() {
        let mut routes = Routes::default();
        let (tx, _rx) = mpsc::channel(4);
        routes.apply(Cmd::Add {
            ufrag: "abcd".into(),
            tx,
        });
        let a: SocketAddr = "192.0.2.1:5000".parse().unwrap();
        // RTP from an unknown address: dropped.
        assert!(routes.route(a, &[0x80; 40]).is_none());
        // A binding request for another ufrag: dropped.
        let mut req = stun::binding_request([1; 12]).to_vec();
        let user = b"zzzz:peer";
        req[2..4].copy_from_slice(&16u16.to_be_bytes());
        req.extend_from_slice(&[0x00, 0x06, 0x00, 0x09]);
        req.extend_from_slice(user);
        req.extend_from_slice(&[0, 0, 0]);
        assert!(routes.route(a, &req).is_none());
        // For ours: routed, and the address is known from now on.
        req[24..28].copy_from_slice(b"abcd");
        assert!(routes.route(a, &req).is_some());
        assert!(routes.route(a, &[0x80; 40]).is_some());
        // At most MAX_ADDRS addresses per session.
        for port in 1..20 {
            let other = SocketAddr::new(a.ip(), port);
            let _ = routes.route(other, &req);
        }
        assert_eq!(routes.by_ufrag["abcd"].1.len(), MAX_ADDRS);
        routes.apply(Cmd::Remove {
            ufrag: "abcd".into(),
        });
        assert!(routes.by_addr.is_empty());
        assert!(routes.route(a, &[0x80; 40]).is_none());
    }

    #[test]
    fn the_route_to_a_loopback_viewer_is_loopback() {
        assert_eq!(
            route_to("127.0.0.1".parse().unwrap()),
            Some("127.0.0.1".parse().unwrap())
        );
        assert_eq!(
            route_to("::ffff:127.0.0.1".parse().unwrap()),
            Some("127.0.0.1".parse().unwrap())
        );
    }

    #[test]
    fn ipv4_goes_mapped_on_an_ipv6_socket() {
        let a: SocketAddr = "192.0.2.1:5000".parse().unwrap();
        assert_eq!(wire_addr(a, false), a);
        assert_eq!(
            wire_addr(a, true),
            "[::ffff:192.0.2.1]:5000".parse::<SocketAddr>().unwrap()
        );
    }
}
