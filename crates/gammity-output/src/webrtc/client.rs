//! A small WHEP viewer for tests: a str0m `Rtc` that offers to receive video (str0m's
//! default codecs, or the ones asked for) and Opus audio, connects to the answer over UDP or
//! ICE-TCP and records every frame it receives.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive, TcpType};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;

use super::crypto;

/// One frame the viewer received.
#[derive(Debug, Clone)]
pub struct Received {
    /// It came on the video media.
    pub video: bool,
    /// str0m marked it a keyframe (an IDR picture).
    pub keyframe: bool,
    /// Its RTP time in the clock of its media (90 kHz video, 48 kHz audio).
    pub rtp_time: u64,
    /// When its last packet arrived.
    pub arrived: Instant,
    /// The depacketised frame (Annex B for H.264).
    pub data: Vec<u8>,
}

/// What a viewer saw.
#[derive(Debug, Default)]
pub struct Viewed {
    /// When ICE and DTLS were up.
    pub connected: Option<Instant>,
    /// Every frame, in arrival order.
    pub frames: Vec<Received>,
    /// The connection ended early (ICE disconnected).
    pub disconnected: bool,
    /// When the keyframe request went out.
    pub pli_at: Option<Instant>,
}

/// What a test viewer offers.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    /// Receive video.
    pub video: bool,
    /// Receive audio.
    pub audio: bool,
    /// The video codecs offered (`None`: str0m's defaults: VP8, H.264, H.265, VP9, AV1).
    pub video_codecs: Option<Vec<Codec>>,
    /// Connect over ICE-TCP only (an active TCP candidate, no UDP one).
    pub tcp: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            video: true,
            audio: true,
            video_codecs: None,
            tcp: false,
        }
    }
}

/// The ICE-TCP connection of a viewer.
#[derive(Debug)]
struct TcpLink {
    /// The server's address and our end of the connection.
    peer: SocketAddr,
    local: SocketAddr,
    writer: OwnedWriteHalf,
    frames: mpsc::Receiver<Vec<u8>>,
}

/// A test viewer; see the module docs.
#[derive(Debug)]
pub struct WhepClient {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    pending: Option<SdpPendingOffer>,
    video: Option<Mid>,
    tcp: Option<TcpLink>,
}

impl WhepClient {
    /// A viewer on `127.0.0.1` and its SDP offer (video and/or audio, receive only).
    pub async fn new(video: bool, audio: bool) -> std::io::Result<(Self, String)> {
        Self::with_options(ClientOptions {
            video,
            audio,
            ..ClientOptions::default()
        })
        .await
    }

    /// A viewer on `127.0.0.1` with `options`, and its SDP offer.
    pub async fn with_options(options: ClientOptions) -> std::io::Result<(Self, String)> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let local = socket.local_addr()?;
        let mut config = RtcConfig::new().set_crypto_provider(crypto::provider());
        if let Some(codecs) = &options.video_codecs {
            config = config
                .clear_codecs()
                .enable_opus(true, false)
                .enable_h264(codecs.contains(&Codec::H264))
                .enable_h265(codecs.contains(&Codec::H265))
                .enable_av1(codecs.contains(&Codec::Av1))
                .enable_vp8(codecs.contains(&Codec::Vp8));
        }
        let mut rtc = config.build(Instant::now());
        if options.tcp {
            // RFC 6544: an active candidate has the discard port.
            let active = SocketAddr::new(local.ip(), 9);
            if let Ok(c) = Candidate::builder()
                .tcp()
                .host(active)
                .tcptype(TcpType::Active)
                .build()
            {
                rtc.add_local_candidate(c);
            }
        } else if let Ok(c) = Candidate::host(local, "udp") {
            rtc.add_local_candidate(c);
        }
        let (video, audio) = (options.video, options.audio);
        let mut change = rtc.sdp_api();
        let video_mid = video
            .then(|| change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
        if audio {
            change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        }
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| std::io::Error::other("nothing to offer"))?;
        Ok((
            Self {
                rtc,
                socket,
                local,
                pending: Some(pending),
                video: video_mid,
                tcp: None,
            },
            offer.to_sdp_string(),
        ))
    }

    /// Takes the server's answer.
    pub fn accept(&mut self, answer: &str) -> Result<(), String> {
        let answer = SdpAnswer::from_sdp_string(answer).map_err(|e| e.to_string())?;
        let pending = self.pending.take().ok_or("no offer is pending")?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| e.to_string())
    }

    /// Receives for `duration`; asks for a keyframe (PLI) once, `pli_after` after the first
    /// video frame.
    pub async fn watch(mut self, duration: Duration, pli_after: Option<Duration>) -> Viewed {
        let mut viewed = Viewed::default();
        let end = Instant::now() + duration;
        let mut first_video: Option<Instant> = None;
        let mut pli_sent = false;
        let mut buf = vec![0u8; 2048];
        loop {
            let timeout = loop {
                match self.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => break t,
                    Ok(Output::Transmit(t)) if t.proto == Protocol::Tcp => {
                        self.send_tcp(t.source, t.destination, &t.contents).await;
                    }
                    Ok(Output::Transmit(t)) => {
                        let _ = self.socket.send_to(&t.contents, t.destination).await;
                    }
                    Ok(Output::Event(e)) => match e {
                        Event::Connected => viewed.connected = Some(Instant::now()),
                        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                            viewed.disconnected = true;
                            return viewed;
                        }
                        Event::MediaData(d) => {
                            let video = Some(d.mid) == self.video;
                            if video && first_video.is_none() {
                                first_video = Some(Instant::now());
                            }
                            viewed.frames.push(Received {
                                video,
                                keyframe: d.is_keyframe(),
                                rtp_time: d.time.numer(),
                                arrived: d.network_time,
                                data: d.data.to_vec(),
                            });
                        }
                        _ => {}
                    },
                    Err(_) => return viewed,
                }
            };
            let now = Instant::now();
            if now >= end {
                return viewed;
            }
            if let (Some(after), Some(first), Some(mid)) = (pli_after, first_video, self.video)
                && !pli_sent
                && now >= first + after
                && let Some(mut w) = self.rtc.writer(mid)
            {
                pli_sent = w.request_keyframe(None, KeyframeRequestKind::Pli).is_ok();
                if pli_sent {
                    viewed.pli_at = Some(Instant::now());
                }
            }
            let wait = timeout
                .min(end)
                .saturating_duration_since(now)
                .min(Duration::from_millis(50));
            if let Some(link) = &mut self.tcp {
                match tokio::time::timeout(wait, link.frames.recv()).await {
                    Ok(Some(frame)) => {
                        let Ok(contents) = frame.as_slice().try_into() else {
                            continue;
                        };
                        let _ = self.rtc.handle_input(Input::Receive(
                            Instant::now(),
                            Receive {
                                proto: Protocol::Tcp,
                                source: link.peer,
                                destination: link.local,
                                contents,
                            },
                        ));
                    }
                    Ok(None) => {
                        viewed.disconnected = true;
                        return viewed;
                    }
                    Err(_) => {
                        let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                    }
                }
                continue;
            }
            match tokio::time::timeout(wait, self.socket.recv_from(&mut buf)).await {
                Ok(Ok((n, source))) => {
                    let Ok(contents) = buf[..n].try_into() else {
                        continue;
                    };
                    let _ = self.rtc.handle_input(Input::Receive(
                        Instant::now(),
                        Receive {
                            proto: Protocol::Udp,
                            source,
                            destination: self.local,
                            contents,
                        },
                    ));
                }
                Ok(Err(_)) | Err(_) => {
                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
    }

    /// Sends `packet` on the ICE-TCP connection to `to` (RFC 4571 framing), connecting first.
    async fn send_tcp(&mut self, from: SocketAddr, to: SocketAddr, packet: &[u8]) {
        if self.tcp.as_ref().is_none_or(|l| l.peer != to) {
            let Ok(stream) = TcpStream::connect(to).await else {
                return;
            };
            let (mut rd, writer) = stream.into_split();
            let (tx, frames) = mpsc::channel(4096);
            tokio::spawn(async move {
                loop {
                    let mut len = [0u8; 2];
                    if rd.read_exact(&mut len).await.is_err() {
                        return;
                    }
                    let mut frame = vec![0u8; usize::from(u16::from_be_bytes(len))];
                    if rd.read_exact(&mut frame).await.is_err() || tx.send(frame).await.is_err() {
                        return;
                    }
                }
            });
            self.tcp = Some(TcpLink {
                peer: to,
                local: from,
                writer,
                frames,
            });
        }
        if let Some(link) = &mut self.tcp
            && let Ok(len) = u16::try_from(packet.len())
        {
            let mut framed = len.to_be_bytes().to_vec();
            framed.extend_from_slice(packet);
            let _ = link.writer.write_all(&framed).await;
        }
    }
}
