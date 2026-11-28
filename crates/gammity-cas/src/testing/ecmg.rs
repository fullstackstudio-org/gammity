//! [`FakeEcmg`]: an in-process ECM generator for tests (CAS-AD-11).
//!
//! It speaks the ECMG side of ETSI TS 103 197 over TCP and answers every `CW_provision` with an
//! ECM in the test format of [`super::test_ecm`]: table id `0x80 | (CP_number & 1)` and the
//! control words of the message placed by the parity of their crypto period (even CP in the
//! first half). [`super::FakeNewcamdServer`] decodes the same format, which closes the loop
//! "Simulcrypt scrambling -> softcam descrambling" without any real CA system. Delay and
//! outages are adjustable while it runs.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::simulcrypt::ecmg::{ChannelStatus, EcmgMsg, Opaque};
use crate::simulcrypt::tlv::Message;

/// Settings of a [`FakeEcmg`].
#[derive(Debug, Clone)]
pub struct FakeEcmgConfig {
    /// Protocol version it speaks.
    pub version: u8,
    /// `Super_CAS_id` it accepts (others get `channel_error`).
    pub super_cas_id: u32,
    /// What it reports in `channel_status` (the channel id is taken from the setup).
    pub status: ChannelStatus,
    /// Delay before every `ECM_response`.
    pub delay: Duration,
}

impl FakeEcmgConfig {
    /// Usual parameters: sections, `delay_start` 0, ECM every 100 ms, minimum crypto period
    /// 1 s, `lead_CW` 1, `CW_per_msg` 2.
    #[must_use]
    pub fn new(super_cas_id: u32) -> Self {
        Self {
            version: 3,
            super_cas_id,
            status: ChannelStatus {
                channel_id: 0,
                ts_packets: false,
                ac_delay_start: None,
                ac_delay_stop: None,
                delay_start: 0,
                delay_stop: 0,
                transition_delay_start: None,
                transition_delay_stop: None,
                ecm_rep_period: 100,
                max_streams: 16,
                min_cp_duration: 10,
                lead_cw: 1,
                cw_per_msg: 2,
                max_comp_time: 100,
            },
            delay: Duration::from_millis(10),
        }
    }
}

#[derive(Debug)]
struct Shared {
    config: Mutex<FakeEcmgConfig>,
    down: AtomicBool,
    /// Bumped to drop every open connection.
    epoch: AtomicU64,
    provisions: AtomicU64,
    connections: AtomicU64,
    stream_setups: AtomicU64,
}

/// See the [module docs](self).
#[derive(Debug)]
pub struct FakeEcmg {
    port: u16,
    shared: Arc<Shared>,
    cancel: CancellationToken,
}

impl Drop for FakeEcmg {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl FakeEcmg {
    /// Starts listening on a free loopback port.
    pub async fn start(config: FakeEcmgConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            config: Mutex::new(config),
            down: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            provisions: AtomicU64::new(0),
            connections: AtomicU64::new(0),
            stream_setups: AtomicU64::new(0),
        });
        let cancel = CancellationToken::new();
        let s = Arc::clone(&shared);
        let c = cancel.clone();
        tokio::spawn(async move {
            loop {
                let sock = tokio::select! {
                    () = c.cancelled() => return,
                    r = listener.accept() => match r {
                        Ok((sock, _)) => sock,
                        Err(_) => continue,
                    },
                };
                if s.down.load(Ordering::Relaxed) {
                    drop(sock);
                    continue;
                }
                s.connections.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(serve(sock, Arc::clone(&s), c.clone()));
            }
        });
        Ok(Self {
            port,
            shared,
            cancel,
        })
    }

    /// The TCP port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Takes the generator down (open connections are dropped, new ones refused) or up again.
    pub fn set_down(&self, down: bool) {
        self.shared.down.store(down, Ordering::Relaxed);
        if down {
            self.shared.epoch.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Changes the delay of the answers.
    pub fn set_delay(&self, delay: Duration) {
        self.shared
            .config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .delay = delay;
    }

    /// `CW_provision` messages received.
    #[must_use]
    pub fn provisions(&self) -> u64 {
        self.shared.provisions.load(Ordering::Relaxed)
    }

    /// Connections accepted.
    #[must_use]
    pub fn connections(&self) -> u64 {
        self.shared.connections.load(Ordering::Relaxed)
    }

    /// `stream_setup` messages answered.
    #[must_use]
    pub fn stream_setups(&self) -> u64 {
        self.shared.stream_setups.load(Ordering::Relaxed)
    }
}

/// The test ECM for one `CW_provision`.
#[must_use]
pub fn ecm_for(cp_number: u16, cws: &[crate::simulcrypt::CpCw]) -> Vec<u8> {
    let mut pair = [0u8; 16];
    for c in cws {
        let half = if c.cp % 2 == 0 { 0 } else { 8 };
        pair[half..half + 8].copy_from_slice(&c.cw);
    }
    super::test_ecm(0x80 | (cp_number & 1) as u8, &pair, u32::from(cp_number))
}

async fn serve(mut sock: TcpStream, shared: Arc<Shared>, cancel: CancellationToken) {
    let epoch = shared.epoch.load(Ordering::Relaxed);
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 8192];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut check = tokio::time::interval(Duration::from_millis(20));
    loop {
        let n = tokio::select! {
            () = cancel.cancelled() => return,
            _ = check.tick() => {
                if shared.epoch.load(Ordering::Relaxed) != epoch {
                    return;
                }
                continue;
            }
            out = rx.recv() => {
                if let Some(out) = out
                    && sock.write_all(&out).await.is_err()
                {
                    return;
                }
                continue;
            }
            r = sock.read(&mut chunk) => match r {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            },
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Ok(Some((m, used))) = Message::decode(&buf) {
            buf.drain(..used);
            let config = shared
                .config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let v = config.version;
            let reply = |msg: EcmgMsg| msg.to_message(v).to_bytes().unwrap_or_default();
            let Ok(msg) = EcmgMsg::from_message(&m) else {
                continue;
            };
            let out = match msg {
                EcmgMsg::ChannelSetup {
                    channel_id,
                    super_cas_id,
                } => {
                    if super_cas_id == config.super_cas_id {
                        reply(EcmgMsg::ChannelStatus(ChannelStatus {
                            channel_id,
                            ..config.status
                        }))
                    } else {
                        reply(EcmgMsg::ChannelError {
                            channel_id,
                            status: vec![crate::simulcrypt::ecmg::status::UNKNOWN_SUPER_CAS_ID],
                            info: Vec::new(),
                        })
                    }
                }
                EcmgMsg::ChannelTest { channel_id } => {
                    reply(EcmgMsg::ChannelStatus(ChannelStatus {
                        channel_id,
                        ..config.status
                    }))
                }
                EcmgMsg::StreamSetup {
                    channel_id,
                    stream_id,
                    ecm_id,
                    ..
                } => {
                    shared.stream_setups.fetch_add(1, Ordering::Relaxed);
                    reply(EcmgMsg::StreamStatus {
                        channel_id,
                        stream_id,
                        ecm_id,
                        access_criteria_transfer_mode: false,
                    })
                }
                EcmgMsg::StreamTest {
                    channel_id,
                    stream_id,
                } => reply(EcmgMsg::StreamStatus {
                    channel_id,
                    stream_id,
                    ecm_id: Some(stream_id),
                    access_criteria_transfer_mode: false,
                }),
                EcmgMsg::StreamCloseRequest {
                    channel_id,
                    stream_id,
                } => reply(EcmgMsg::StreamCloseResponse {
                    channel_id,
                    stream_id,
                }),
                EcmgMsg::CwProvision {
                    channel_id,
                    stream_id,
                    cp_number,
                    cws,
                    ..
                } => {
                    shared.provisions.fetch_add(1, Ordering::Relaxed);
                    let ecm = ecm_for(cp_number, &cws);
                    let out = reply(EcmgMsg::EcmResponse {
                        channel_id,
                        stream_id,
                        cp_number,
                        datagram: Opaque(ecm),
                    });
                    let tx = tx.clone();
                    let delay = config.delay;
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        let _ = tx.send(out);
                    });
                    Vec::new()
                }
                EcmgMsg::ChannelClose { .. } => return,
                _ => Vec::new(),
            };
            if !out.is_empty() && sock.write_all(&out).await.is_err() {
                return;
            }
        }
    }
}
