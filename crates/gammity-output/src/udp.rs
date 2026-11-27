//! UDP and RTP-over-UDP output: unicast and multicast.
//!
//! One bus chunk (at most 7 packets, 1316 bytes) becomes one datagram. With
//! `packets_per_datagram` below 7 a chunk is split; a chunk is never merged with the next one,
//! so the latency stays at the stream's `flush_ms`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use gammity_config::model::UdpOutput;
use gammity_core::stats::Counter;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus, TsChunk,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::OutputBuildError;
use crate::net;
use crate::rtp::{RTP_HEADER_LEN, RtpState};

/// Send buffer requested when the config does not set one.
const DEFAULT_SNDBUF_KB: u32 = 1024;

/// Counters of a UDP output; they survive restarts of the output.
#[derive(Debug, Default)]
pub struct UdpOutputStats {
    /// Datagrams handed to the kernel.
    pub datagrams: Counter,
    /// Sends that failed (other than "connection refused").
    pub send_errors: Counter,
    /// Sends that failed with "connection refused" (ICMP port unreachable from the peer).
    pub refused: Counter,
}

/// Socket parameters of one UDP output.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UdpParams {
    dest: SocketAddr,
    interface: Option<String>,
    ttl: u8,
    rtp: bool,
    /// TS packets per datagram, 1 to 7.
    packets_per_datagram: usize,
    send_buffer_kb: Option<u32>,
}

/// Creates [`Output`]s that send a stream as UDP or RTP datagrams.
///
/// Keep a clone of [`UdpOutputFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct UdpOutputFactory {
    params: UdpParams,
    stats: Arc<UdpOutputStats>,
}

impl UdpOutputFactory {
    /// Validates the output configuration and builds the factory.
    pub fn new(cfg: &UdpOutput) -> Result<Self, OutputBuildError> {
        if cfg.port == 0 {
            return Err(OutputBuildError::Invalid("UDP port must not be 0".into()));
        }
        if cfg.cbr_kbps.is_some() {
            return Err(OutputBuildError::Unsupported("udp `cbr_kbps`"));
        }
        if !(1..=7).contains(&cfg.packets_per_datagram) {
            return Err(OutputBuildError::Invalid(
                "`packets_per_datagram` must be 1 to 7".into(),
            ));
        }
        if cfg.ttl == 0 {
            return Err(OutputBuildError::Invalid("`ttl` must be at least 1".into()));
        }
        Ok(Self {
            params: UdpParams {
                dest: SocketAddr::new(cfg.address, cfg.port),
                interface: cfg.interface.clone(),
                ttl: cfg.ttl,
                rtp: cfg.rtp,
                packets_per_datagram: usize::from(cfg.packets_per_datagram),
                send_buffer_kb: cfg.socket_buffer_kb,
            },
            stats: Arc::new(UdpOutputStats::default()),
        })
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<UdpOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for UdpOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(UdpOutputTask {
            params: self.params.clone(),
            stats: Arc::clone(&self.stats),
        }))
    }
}

#[derive(Debug)]
struct UdpOutputTask {
    params: UdpParams,
    stats: Arc<UdpOutputStats>,
}

#[async_trait]
impl Output for UdpOutputTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let socket = UdpSocket::from_std(open_socket(&self.params)?)?;
        ctx.set_status(OutputStatus::Running);
        let mut sender = Sender {
            socket,
            rtp: self.params.rtp.then(RtpState::new),
            buf: Vec::with_capacity(RTP_HEADER_LEN + 7 * TS_PACKET_SIZE),
            per_datagram: self.params.packets_per_datagram * TS_PACKET_SIZE,
            stats: &self.stats,
            errors_logged: 0,
        };
        loop {
            match ctx.next().await {
                OutputEvent::Chunk(chunk) => sender.send_chunk(&chunk).await,
                // Lag is counted by the context; there is nothing to repair on UDP.
                OutputEvent::Lagged(_) => {}
                OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
            }
        }
    }
}

struct Sender<'a> {
    socket: UdpSocket,
    rtp: Option<RtpState>,
    /// Scratch buffer for RTP datagrams (header + payload).
    buf: Vec<u8>,
    per_datagram: usize,
    stats: &'a UdpOutputStats,
    errors_logged: u64,
}

impl Sender<'_> {
    async fn send_chunk(&mut self, chunk: &TsChunk) {
        for payload in chunk.data().chunks(self.per_datagram) {
            let result = match &mut self.rtp {
                Some(rtp) => {
                    self.buf.clear();
                    self.buf.extend_from_slice(&rtp.next_header(chunk.recv()));
                    self.buf.extend_from_slice(payload);
                    self.socket.send(&self.buf).await
                }
                None => self.socket.send(payload).await,
            };
            match result {
                Ok(_) => self.stats.datagrams.inc(),
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => self.stats.refused.inc(),
                Err(e) => {
                    self.stats.send_errors.inc();
                    // Log the first error and then one in a thousand, so a dead interface
                    // does not flood the log at line rate.
                    if self.errors_logged.is_multiple_of(1000) {
                        tracing::warn!("UDP send failed: {e}");
                    }
                    self.errors_logged += 1;
                }
            }
        }
    }
}

/// Opens, configures and connects the (non-blocking) sending socket.
fn open_socket(p: &UdpParams) -> io::Result<std::net::UdpSocket> {
    let domain = if p.dest.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    set_send_buffer(&socket, p.send_buffer_kb);

    let multicast = p.dest.ip().is_multicast();
    let mut bind_ip: IpAddr = match p.dest {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    match (p.dest.ip(), p.interface.as_deref()) {
        (IpAddr::V4(_), iface) => {
            if multicast {
                socket.set_multicast_ttl_v4(u32::from(p.ttl))?;
                socket.set_multicast_loop_v4(true)?;
            } else {
                socket.set_ttl_v4(u32::from(p.ttl))?;
            }
            if let Some(spec) = iface {
                let ip = net::interface_ipv4(spec)?;
                if multicast {
                    socket.set_multicast_if_v4(&ip)?;
                } else {
                    // The source address of unicast follows the bind address.
                    bind_ip = ip.into();
                }
            }
        }
        (IpAddr::V6(_), iface) => {
            if multicast {
                socket.set_multicast_hops_v6(u32::from(p.ttl))?;
                socket.set_multicast_loop_v6(true)?;
            } else {
                socket.set_unicast_hops_v6(u32::from(p.ttl))?;
            }
            if let Some(spec) = iface {
                if multicast {
                    socket.set_multicast_if_v6(net::interface_index(spec)?)?;
                } else {
                    bind_device(&socket, spec)?;
                }
            }
        }
    }
    socket.bind(&SocketAddr::new(bind_ip, 0).into())?;
    socket.connect(&p.dest.into())?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn bind_device(socket: &Socket, name: &str) -> io::Result<()> {
    socket.bind_device(Some(name.as_bytes()))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn bind_device(_socket: &Socket, _name: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "binding an IPv6 unicast output to an interface needs Linux",
    ))
}

/// Asks for the configured (or default) send buffer. Best effort; the kernel clamps it to
/// `net.core.wmem_max`.
fn set_send_buffer(socket: &Socket, kb: Option<u32>) {
    let wanted = kb.unwrap_or(DEFAULT_SNDBUF_KB) as usize * 1024;
    if let Err(e) = socket.set_send_buffer_size(wanted) {
        tracing::warn!("cannot set the send buffer to {wanted} bytes: {e}");
        return;
    }
    // Linux reports twice the requested size (bookkeeping overhead), so compare with half.
    if let Ok(got) = socket.send_buffer_size()
        && kb.is_some()
        && got / 2 < wanted / 2
    {
        tracing::warn!(
            "send buffer is {got} bytes, less than the {wanted} requested; raise net.core.wmem_max"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn cfg(v: serde_json::Value) -> UdpOutput {
        let mut base = serde_json::json!({ "id": "u", "address": "127.0.0.1", "port": 5000 });
        for (k, val) in v.as_object().into_iter().flatten() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn validates_config() {
        assert!(UdpOutputFactory::new(&cfg(serde_json::json!({}))).is_ok());
        assert!(UdpOutputFactory::new(&cfg(serde_json::json!({"port": 0}))).is_err());
        assert!(
            UdpOutputFactory::new(&cfg(serde_json::json!({"packets_per_datagram": 8}))).is_err()
        );
        assert!(matches!(
            UdpOutputFactory::new(&cfg(serde_json::json!({"cbr_kbps": 4000}))),
            Err(OutputBuildError::Unsupported(_))
        ));
    }
}
