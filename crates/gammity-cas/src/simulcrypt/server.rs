//! [`EmmgServer`]: where EMM generators connect (one listener per `cas[]` entry with `emmg`).
//!
//! The listener accepts TCP connections from addresses in the allow list (loopback only when
//! the list is empty), runs one [`EmmgSession`] per connection and, with `protocol: "udp"`,
//! also takes `data_provision` messages as UDP datagrams on the same address. Every EMM (or
//! private data) datagram goes out on a broadcast channel that the scrambled services read from
//! without blocking. The protocol has no authentication, so a `client_id` may have only one
//! channel at a time and datagrams are capped in size.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use gammity_config::model::Cidr;
use gammity_core::stats::Counter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::ecmg::Opaque;
use super::emmg::{DataType, EmmgEvent, EmmgMsg, EmmgSession};
use super::tlv::{MAX_MESSAGE, Message};

/// Largest EMM datagram taken (CAS security considerations).
pub const MAX_DATAGRAM: usize = 4096;
/// Room in the broadcast channel of EMM blocks.
const EMM_QUEUE: usize = 1024;
/// Most connections at once per listener.
const MAX_CONNECTIONS: usize = 16;

/// One block of EMM or private data from an EMM generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmmBlock {
    /// The datagram is TS packets (`true`) or sections.
    pub ts_packets: bool,
    /// EMM or private data.
    pub data_type: DataType,
    /// The datagram.
    pub data: Opaque,
}

/// Settings of one listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmmgConfig {
    /// Address to listen on.
    pub listen: SocketAddr,
    /// Also take `data_provision` over UDP.
    pub udp: bool,
    /// Networks allowed to connect (empty: loopback only).
    pub allow: Vec<Cidr>,
    /// Most bandwidth granted per stream, kbit/s.
    pub max_kbps: u32,
}

/// Counters of one listener.
#[derive(Debug, Default)]
pub struct EmmgStats {
    /// Accepted connections.
    pub connections: Counter,
    /// Connections refused (allow list, too many).
    pub refused: Counter,
    /// Open channels now.
    pub channels: Counter,
    /// Datagrams received.
    pub datagrams: Counter,
    /// Bytes of datagrams received.
    pub bytes: Counter,
    /// Datagrams dropped (too large, unknown client).
    pub dropped: Counter,
}

/// One connected EMM generator (for status; no EMM content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmmgClientInfo {
    /// `client_id`.
    pub client_id: u32,
    /// Where it connects from.
    pub peer: SocketAddr,
    /// When its channel opened, Unix milliseconds.
    pub since_ms: u64,
    /// Open streams.
    pub streams: u32,
    /// Bandwidth granted to its streams, kbit/s.
    pub granted_kbps: u32,
    /// Datagrams received.
    pub datagrams: u64,
    /// Bytes of datagrams received.
    pub bytes: u64,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug)]
struct Shared {
    config: EmmgConfig,
    stats: EmmgStats,
    /// The clients with an open channel.
    info: Mutex<std::collections::BTreeMap<u32, EmmgClientInfo>>,
    clients: Mutex<BTreeSet<u32>>,
    /// Channels open per client id, with their `section_TSpkt_flag` (for UDP data).
    channels: Mutex<std::collections::BTreeMap<u32, bool>>,
    tx: broadcast::Sender<Arc<EmmBlock>>,
}

/// See the [module docs](self). Stops when dropped.
#[derive(Debug)]
pub struct EmmgServer {
    shared: Arc<Shared>,
    cancel: CancellationToken,
    local: SocketAddr,
}

impl Drop for EmmgServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl EmmgServer {
    /// Binds the listener (and the UDP socket) and starts accepting. EMM blocks go to `tx`.
    pub async fn start(
        config: EmmgConfig,
        tx: broadcast::Sender<Arc<EmmBlock>>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(config.listen).await?;
        let local = listener.local_addr()?;
        let udp = if config.udp {
            Some(UdpSocket::bind(local).await?)
        } else {
            None
        };
        let shared = Arc::new(Shared {
            config,
            stats: EmmgStats::default(),
            info: Mutex::new(std::collections::BTreeMap::new()),
            clients: Mutex::new(BTreeSet::new()),
            channels: Mutex::new(std::collections::BTreeMap::new()),
            tx,
        });
        let cancel = CancellationToken::new();
        tokio::spawn(accept(listener, Arc::clone(&shared), cancel.clone()));
        if let Some(udp) = udp {
            tokio::spawn(udp_loop(udp, Arc::clone(&shared), cancel.clone()));
        }
        Ok(Self {
            shared,
            cancel,
            local,
        })
    }

    /// A broadcast channel for EMM blocks of the right size.
    #[must_use]
    pub fn channel() -> broadcast::Sender<Arc<EmmBlock>> {
        broadcast::channel(EMM_QUEUE).0
    }

    /// The address the listener is bound to.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &EmmgStats {
        &self.shared.stats
    }

    /// The EMM generators with an open channel, by `client_id`.
    #[must_use]
    pub fn clients(&self) -> Vec<EmmgClientInfo> {
        self.shared
            .info
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// The settings it runs with.
    #[must_use]
    pub fn config(&self) -> &EmmgConfig {
        &self.shared.config
    }
}

fn allowed(config: &EmmgConfig, ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    if config.allow.is_empty() {
        ip.is_loopback()
    } else {
        config.allow.iter().any(|c| c.contains(ip))
    }
}

async fn accept(listener: TcpListener, shared: Arc<Shared>, cancel: CancellationToken) {
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    loop {
        let (sock, peer) = tokio::select! {
            () = cancel.cancelled() => return,
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(error = %e, "EMMG listener accept failed");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let busy = active.load(std::sync::atomic::Ordering::Relaxed) >= MAX_CONNECTIONS;
        if !allowed(&shared.config, peer.ip()) || busy {
            shared.stats.refused.inc();
            tracing::warn!(peer = %peer, "EMMG connection refused");
            drop(sock);
            continue;
        }
        shared.stats.connections.inc();
        let shared = Arc::clone(&shared);
        let cancel = cancel.clone();
        let active = Arc::clone(&active);
        active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::spawn(async move {
            let why = connection(sock, peer, &shared, &cancel).await;
            active.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(peer = %peer, reason = %why, "EMMG connection ended");
        });
    }
}

fn deliver(
    shared: &Shared,
    client: Option<u32>,
    data_type: DataType,
    ts_packets: bool,
    datagrams: Vec<Opaque>,
) {
    for d in datagrams {
        if d.0.len() > MAX_DATAGRAM || d.0.is_empty() {
            shared.stats.dropped.inc();
            continue;
        }
        shared.stats.datagrams.inc();
        shared.stats.bytes.add(d.0.len() as u64);
        if let Some(c) = client
            && let Some(i) = shared
                .info
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&c)
        {
            i.datagrams += 1;
            i.bytes += d.0.len() as u64;
        }
        let _ = shared.tx.send(Arc::new(EmmBlock {
            ts_packets,
            data_type,
            data: d,
        }));
    }
}

async fn connection(
    mut sock: TcpStream,
    peer: SocketAddr,
    shared: &Shared,
    cancel: &CancellationToken,
) -> String {
    let mut session = EmmgSession::new(shared.config.max_kbps);
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = vec![0u8; 16 * 1024];
    let mut client: Option<u32> = None;
    let why = loop {
        let n = tokio::select! {
            () = cancel.cancelled() => break "stopped".to_owned(),
            r = sock.read(&mut chunk) => match r {
                Ok(0) => break "closed by the EMMG".to_owned(),
                Ok(n) => n,
                Err(e) => break format!("read failed: {e}"),
            },
        };
        buf.extend_from_slice(&chunk[..n]);
        let mut failed = None;
        loop {
            match Message::decode(&buf) {
                Ok(None) => break,
                Ok(Some((m, used))) => {
                    buf.drain(..used);
                    let in_use = |c: u32| {
                        shared
                            .clients
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .contains(&c)
                    };
                    for ev in session.on_message(&m, in_use) {
                        match ev {
                            EmmgEvent::ChannelOpen {
                                client_id,
                                ts_packets,
                                ..
                            } => {
                                shared
                                    .clients
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(client_id);
                                shared
                                    .channels
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(client_id, ts_packets);
                                shared.stats.channels.inc();
                                shared
                                    .info
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(
                                        client_id,
                                        EmmgClientInfo {
                                            client_id,
                                            peer,
                                            since_ms: now_ms(),
                                            streams: 0,
                                            granted_kbps: 0,
                                            datagrams: 0,
                                            bytes: 0,
                                        },
                                    );
                                client = Some(client_id);
                            }
                            EmmgEvent::Data {
                                data_type,
                                ts_packets,
                                datagrams,
                            } => deliver(shared, client, data_type, ts_packets, datagrams),
                            EmmgEvent::Closed => failed = Some("channel closed".to_owned()),
                        }
                    }
                }
                Err(e) => {
                    failed = Some(format!("bad message: {e}"));
                    break;
                }
            }
        }
        if buf.len() > MAX_MESSAGE {
            failed = Some("message too long".to_owned());
        }
        if let Some(c) = client
            && let Some(i) = shared
                .info
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&c)
        {
            i.streams = u32::try_from(session.stream_count()).unwrap_or(u32::MAX);
            i.granted_kbps = session.granted_kbps();
        }
        let mut out = Vec::new();
        for m in session.take_outgoing() {
            let _ = m.encode(&mut out);
        }
        if !out.is_empty()
            && let Err(e) = sock.write_all(&out).await
        {
            break format!("write failed: {e}");
        }
        if let Some(why) = failed {
            break why;
        }
    };
    if let Some(c) = client {
        shared
            .clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&c);
        shared
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&c);
        shared
            .info
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&c);
        shared.stats.channels.dec();
    }
    why
}

async fn udp_loop(sock: UdpSocket, shared: Arc<Shared>, cancel: CancellationToken) {
    let mut buf = vec![0u8; MAX_MESSAGE];
    loop {
        let (n, peer) = tokio::select! {
            () = cancel.cancelled() => return,
            r = sock.recv_from(&mut buf) => match r {
                Ok(x) => x,
                Err(_) => continue,
            },
        };
        if !allowed(&shared.config, peer.ip()) {
            shared.stats.refused.inc();
            continue;
        }
        let Ok(Some((m, _))) = Message::decode(&buf[..n]) else {
            shared.stats.dropped.inc();
            continue;
        };
        let Ok(EmmgMsg::DataProvision {
            client_id,
            datagrams,
            ..
        }) = EmmgMsg::from_message(&m)
        else {
            shared.stats.dropped.inc();
            continue;
        };
        // Data over UDP belongs to a channel opened over TCP.
        let flag = shared
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&client_id)
            .copied();
        match flag {
            Some(ts_packets) => deliver(
                &shared,
                Some(client_id),
                DataType::Emm,
                ts_packets,
                datagrams,
            ),
            None => shared.stats.dropped.inc(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_defaults_to_loopback() {
        let mut c = EmmgConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            udp: false,
            allow: Vec::new(),
            max_kbps: 100,
        };
        assert!(allowed(&c, "127.0.0.1".parse().unwrap()));
        assert!(allowed(&c, "::1".parse().unwrap()));
        assert!(!allowed(&c, "10.0.0.1".parse().unwrap()));
        c.allow = vec!["10.0.0.0/24".parse().unwrap()];
        assert!(allowed(&c, "10.0.0.9".parse().unwrap()));
        assert!(allowed(&c, "::ffff:10.0.0.9".parse().unwrap()));
        assert!(!allowed(&c, "127.0.0.1".parse().unwrap()));
    }
}
