//! [`FakeEmmgClient`]: an in-process EMM generator for tests. It connects to a MUX (gammity's
//! [`EmmgServer`](crate::simulcrypt::EmmgServer)), opens a channel and one EMM stream, asks
//! for bandwidth and sends `data_provision` messages over TCP or UDP.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

use crate::simulcrypt::ecmg::Opaque;
use crate::simulcrypt::emmg::{DataType, EmmgMsg};
use crate::simulcrypt::tlv::Message;

/// See the [module docs](self).
#[derive(Debug)]
pub struct FakeEmmgClient {
    sock: TcpStream,
    buf: Vec<u8>,
    version: u8,
    client_id: u32,
    channel_id: u16,
    stream_id: u16,
    mux: SocketAddr,
}

impl FakeEmmgClient {
    /// Connects to `mux`, opens channel 1 for `client_id` (`ts_packets`: datagrams are TS
    /// packets) and EMM stream 1, and asks for `kbps`. Returns the client and the bandwidth the
    /// MUX granted.
    pub async fn connect(
        mux: SocketAddr,
        version: u8,
        client_id: u32,
        ts_packets: bool,
        kbps: u16,
    ) -> std::io::Result<(Self, Option<u16>)> {
        let sock = TcpStream::connect(mux).await?;
        let mut c = Self {
            sock,
            buf: Vec::new(),
            version,
            client_id,
            channel_id: 1,
            stream_id: 1,
            mux,
        };
        c.send(&EmmgMsg::ChannelSetup {
            client_id,
            channel_id: 1,
            ts_packets,
        })
        .await?;
        c.expect(crate::simulcrypt::emmg::msg::CHANNEL_STATUS)
            .await?;
        c.send(&EmmgMsg::StreamSetup {
            client_id,
            channel_id: 1,
            stream_id: 1,
            data_id: Some(1),
            data_type: DataType::Emm,
        })
        .await?;
        c.expect(crate::simulcrypt::emmg::msg::STREAM_STATUS)
            .await?;
        c.send(&EmmgMsg::StreamBwRequest {
            client_id,
            channel_id: 1,
            stream_id: 1,
            bandwidth: Some(kbps),
        })
        .await?;
        let m = c
            .expect(crate::simulcrypt::emmg::msg::STREAM_BW_ALLOCATION)
            .await?;
        let granted = match EmmgMsg::from_message(&m) {
            Ok(EmmgMsg::StreamBwAllocation { bandwidth, .. }) => bandwidth,
            _ => None,
        };
        Ok((c, granted))
    }

    async fn send(&mut self, m: &EmmgMsg) -> std::io::Result<()> {
        let bytes = m
            .to_message(self.version)
            .to_bytes()
            .map_err(std::io::Error::other)?;
        self.sock.write_all(&bytes).await
    }

    /// The next message from the MUX (within 5 s).
    pub async fn next(&mut self) -> std::io::Result<Message> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(Some((m, used))) = Message::decode(&self.buf) {
                self.buf.drain(..used);
                return Ok(m);
            }
            let mut chunk = [0u8; 4096];
            let n = tokio::time::timeout_at(deadline, self.sock.read(&mut chunk))
                .await
                .map_err(|_| std::io::Error::other("timeout"))??;
            if n == 0 {
                return Err(std::io::Error::other("closed"));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn expect(&mut self, kind: u16) -> std::io::Result<Message> {
        let m = self.next().await?;
        if m.kind == kind {
            Ok(m)
        } else {
            Err(std::io::Error::other(format!(
                "expected message {kind:#06x}, got {:#06x}",
                m.kind
            )))
        }
    }

    fn provision(&self, datagrams: &[Vec<u8>]) -> EmmgMsg {
        EmmgMsg::DataProvision {
            client_id: self.client_id,
            channel_id: Some(self.channel_id),
            stream_id: self.stream_id,
            data_id: Some(1),
            datagrams: datagrams.iter().map(|d| Opaque(d.clone())).collect(),
        }
    }

    /// Sends `datagrams` in one `data_provision` over TCP.
    pub async fn send_tcp(&mut self, datagrams: &[Vec<u8>]) -> std::io::Result<()> {
        let m = self.provision(datagrams);
        self.send(&m).await
    }

    /// Sends `datagrams` in one `data_provision` as a UDP datagram to the MUX address.
    pub async fn send_udp(&self, datagrams: &[Vec<u8>]) -> std::io::Result<()> {
        let sock = UdpSocket::bind("127.0.0.1:0").await?;
        let bytes = self
            .provision(datagrams)
            .to_message(self.version)
            .to_bytes()
            .map_err(std::io::Error::other)?;
        sock.send_to(&bytes, self.mux).await.map(|_| ())
    }

    /// Sends `channel_test` and returns the answer.
    pub async fn test(&mut self) -> std::io::Result<Message> {
        let m = EmmgMsg::ChannelTest {
            client_id: self.client_id,
            channel_id: self.channel_id,
        };
        self.send(&m).await?;
        self.next().await
    }

    /// Closes the stream and the channel.
    pub async fn close(mut self) -> std::io::Result<()> {
        let m = EmmgMsg::StreamCloseRequest {
            client_id: self.client_id,
            channel_id: self.channel_id,
            stream_id: self.stream_id,
        };
        self.send(&m).await?;
        self.expect(crate::simulcrypt::emmg::msg::STREAM_CLOSE_RESPONSE)
            .await?;
        let m = EmmgMsg::ChannelClose {
            client_id: self.client_id,
            channel_id: self.channel_id,
        };
        self.send(&m).await
    }
}
