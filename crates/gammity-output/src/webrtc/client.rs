//! A small WHEP viewer for tests: a str0m `Rtc` that offers to receive H.264 video and Opus
//! audio, connects to the answer and records every frame it receives.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;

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

/// A test viewer; see the module docs.
#[derive(Debug)]
pub struct WhepClient {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    pending: Option<SdpPendingOffer>,
    video: Option<Mid>,
}

impl WhepClient {
    /// A viewer on `127.0.0.1` and its SDP offer (video and/or audio, receive only).
    pub async fn new(video: bool, audio: bool) -> std::io::Result<(Self, String)> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let local = socket.local_addr()?;
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(crypto::provider())
            .build(Instant::now());
        if let Ok(c) = Candidate::host(local, "udp") {
            rtc.add_local_candidate(c);
        }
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
}
