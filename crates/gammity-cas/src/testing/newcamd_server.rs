//! [`FakeNewcamdServer`]: the server side of newcamd for tests.
//!
//! Accepts one account, reports a configurable card and answers ECMs in the test format
//! ([`super::decode_test_ecm`]) after a configurable delay. It can be told to answer empty, to
//! answer with wrong control words, to stay silent, or to stop (closing every connection); a
//! stopped server can be started again on the same address. It records the ECM requests and
//! the EMMs it receives.
//!
//! Test ECMs can carry a channel number (the top byte of their nonce, see
//! [`super::test_ecm_channel`]); [`FakeNewcamdServer::set_empty_channels`] makes the server
//! answer the ECMs of chosen channels empty, like a card that is not subscribed to them.

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use super::{decode_test_ecm, test_ecm_channel};
use crate::newcamd::crypt::KEY_LEN;
use crate::newcamd::frame::{self, FrameReader, Message, cmd};
use crate::newcamd::session::{CardData, server};

/// How the server answers ECMs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeMode {
    /// The control words of the test ECM.
    Normal,
    /// An empty answer ("cannot decode").
    Empty,
    /// Control words with every byte inverted.
    WrongCw,
    /// No answer at all.
    Silent,
}

impl FakeMode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Empty,
            2 => Self::WrongCw,
            3 => Self::Silent,
            _ => Self::Normal,
        }
    }
}

/// Account, card and timing of a fake server.
#[derive(Debug, Clone)]
pub struct FakeNewcamdConfig {
    /// Accepted user name.
    pub user: String,
    /// Accepted password.
    pub password: String,
    /// DES key of the connection.
    pub des_key: [u8; KEY_LEN],
    /// The card reported to clients.
    pub card: CardData,
    /// Delay before an ECM answer.
    pub delay: Duration,
}

#[derive(Debug)]
struct State {
    cfg: FakeNewcamdConfig,
    mode: AtomicU8,
    delay_ms: AtomicU64,
    ecm_requests: AtomicU64,
    connections: AtomicU64,
    logins_ok: AtomicU64,
    logins_failed: AtomicU64,
    emms: Mutex<Vec<Vec<u8>>>,
    ecm_sids: Mutex<Vec<u16>>,
    empty_channels: Mutex<Vec<u8>>,
    ecm_channels: Mutex<Vec<u8>>,
    ecm_times: Mutex<Vec<tokio::time::Instant>>,
    empty_next: AtomicU64,
}

/// See the [module docs](self).
#[derive(Debug)]
pub struct FakeNewcamdServer {
    addr: SocketAddr,
    state: Arc<State>,
    cancel: CancellationToken,
}

impl Drop for FakeNewcamdServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl FakeNewcamdServer {
    /// Starts on a free loopback port.
    pub async fn start(cfg: FakeNewcamdConfig) -> io::Result<Self> {
        Self::start_on(SocketAddr::from(([127, 0, 0, 1], 0)), cfg).await
    }

    /// Starts on `addr` (to restart a stopped server on its old address).
    pub async fn start_on(addr: SocketAddr, cfg: FakeNewcamdConfig) -> io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State {
            delay_ms: AtomicU64::new(u64::try_from(cfg.delay.as_millis()).unwrap_or(u64::MAX)),
            cfg,
            mode: AtomicU8::new(0),
            ecm_requests: AtomicU64::new(0),
            connections: AtomicU64::new(0),
            logins_ok: AtomicU64::new(0),
            logins_failed: AtomicU64::new(0),
            emms: Mutex::new(Vec::new()),
            ecm_sids: Mutex::new(Vec::new()),
            empty_channels: Mutex::new(Vec::new()),
            ecm_channels: Mutex::new(Vec::new()),
            ecm_times: Mutex::new(Vec::new()),
            empty_next: AtomicU64::new(0),
        });
        let cancel = CancellationToken::new();
        let (st, c) = (Arc::clone(&state), cancel.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = c.cancelled() => break,
                    r = listener.accept() => {
                        let Ok((stream, _)) = r else { continue };
                        st.connections.fetch_add(1, Ordering::Relaxed);
                        let (st, c) = (Arc::clone(&st), c.clone());
                        tokio::spawn(async move {
                            tokio::select! {
                                () = c.cancelled() => {}
                                _ = serve(stream, &st) => {}
                            }
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            state,
            cancel,
        })
    }

    /// The listening address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Changes how ECMs are answered.
    pub fn set_mode(&self, mode: FakeMode) {
        let v = match mode {
            FakeMode::Normal => 0,
            FakeMode::Empty => 1,
            FakeMode::WrongCw => 2,
            FakeMode::Silent => 3,
        };
        self.state.mode.store(v, Ordering::Relaxed);
    }

    /// Changes the answer delay.
    pub fn set_delay(&self, delay: Duration) {
        self.state.delay_ms.store(
            u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// ECM requests received.
    pub fn ecm_requests(&self) -> u64 {
        self.state.ecm_requests.load(Ordering::Relaxed)
    }

    /// Answers the ECMs of these channels empty (whatever the mode).
    pub fn set_empty_channels(&self, channels: &[u8]) {
        *lock(&self.state.empty_channels) = channels.to_vec();
    }

    /// Answers the next `n` ECM requests empty (a passing hiccup of the card).
    pub fn set_empty_next(&self, n: u64) {
        self.state.empty_next.store(n, Ordering::Relaxed);
    }

    /// Channel numbers of the test ECMs received, in order (0 for other ECMs).
    pub fn ecm_channels(&self) -> Vec<u8> {
        lock(&self.state.ecm_channels).clone()
    }

    /// When each ECM request arrived, in order.
    pub fn ecm_times(&self) -> Vec<tokio::time::Instant> {
        lock(&self.state.ecm_times).clone()
    }

    /// Service ids of the ECM requests received, in order.
    pub fn ecm_sids(&self) -> Vec<u16> {
        lock(&self.state.ecm_sids).clone()
    }

    /// TCP connections accepted.
    pub fn connections(&self) -> u64 {
        self.state.connections.load(Ordering::Relaxed)
    }

    /// Successful and refused logins.
    pub fn logins(&self) -> (u64, u64) {
        (
            self.state.logins_ok.load(Ordering::Relaxed),
            self.state.logins_failed.load(Ordering::Relaxed),
        )
    }

    /// EMM sections received.
    pub fn emms(&self) -> Vec<Vec<u8>> {
        lock(&self.state.emms).clone()
    }

    /// Stops listening and closes every connection.
    pub fn stop(self) -> SocketAddr {
        self.cancel.cancel();
        self.addr
    }
}

async fn write(stream: &mut TcpStream, key: &[u8; 16], msg: &Message) -> Result<(), io::Error> {
    let mut random = [0u8; 16];
    crate::newcamd::session::os_random(&mut random);
    let f = frame::encode(msg, key, random).map_err(io::Error::other)?;
    stream.write_all(&f).await
}

async fn read(
    stream: &mut TcpStream,
    reader: &mut FrameReader,
    key: &[u8; 16],
) -> Result<Message, io::Error> {
    let mut buf = [0u8; 512];
    loop {
        if let Some(m) = reader.next(key).map_err(io::Error::other)? {
            return Ok(m);
        }
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        reader.push(&buf[..n]);
    }
}

async fn serve(mut stream: TcpStream, st: &State) -> Result<(), io::Error> {
    let cfg = &st.cfg;
    let mut random = [0u8; KEY_LEN];
    crate::newcamd::session::os_random(&mut random);
    stream.write_all(&random).await?;
    let login_key = server::login_key(&cfg.des_key, &random);
    let mut reader = FrameReader::new();
    let login = read(&mut stream, &mut reader, &login_key).await?;
    let Some(session_key) = server::check_login(&login, &cfg.des_key, &cfg.user, &cfg.password)
    else {
        st.logins_failed.fetch_add(1, Ordering::Relaxed);
        write(
            &mut stream,
            &login_key,
            &Message::new(cmd::LOGIN_NAK, Vec::new()),
        )
        .await?;
        return Ok(());
    };
    st.logins_ok.fetch_add(1, Ordering::Relaxed);
    let mut ack = Message::new(cmd::LOGIN_ACK, Vec::new());
    ack.msg_id = login.msg_id;
    write(&mut stream, &login_key, &ack).await?;
    loop {
        let m = read(&mut stream, &mut reader, &session_key).await?;
        match m.command {
            cmd::CARD_DATA_REQ => {
                let mut a = Message::new(cmd::CARD_DATA, cfg.card.encode());
                a.msg_id = m.msg_id;
                write(&mut stream, &session_key, &a).await?;
            }
            cmd::KEEPALIVE => {
                let mut a = Message::new(cmd::KEEPALIVE, Vec::new());
                a.msg_id = m.msg_id;
                write(&mut stream, &session_key, &a).await?;
            }
            cmd::ECM_EVEN | cmd::ECM_ODD => {
                st.ecm_requests.fetch_add(1, Ordering::Relaxed);
                lock(&st.ecm_sids).push(m.route.sid);
                lock(&st.ecm_times).push(tokio::time::Instant::now());
                let mode = FakeMode::from_u8(st.mode.load(Ordering::Relaxed));
                let delay = Duration::from_millis(st.delay_ms.load(Ordering::Relaxed));
                if mode == FakeMode::Silent {
                    continue;
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut section = vec![m.command, m.flags, 0];
                section.extend_from_slice(&m.data);
                let channel = test_ecm_channel(&section).unwrap_or(0);
                lock(&st.ecm_channels).push(channel);
                let hiccup = st
                    .empty_next
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                    .is_ok();
                let mode = if hiccup || lock(&st.empty_channels).contains(&channel) {
                    FakeMode::Empty
                } else {
                    mode
                };
                let data = match (mode, decode_test_ecm(&section)) {
                    (FakeMode::Normal, Some(cw)) => cw.to_vec(),
                    (FakeMode::WrongCw, Some(cw)) => cw.iter().map(|b| !b).collect(),
                    _ => Vec::new(),
                };
                let mut a = Message::new(m.command, data);
                a.msg_id = m.msg_id;
                a.route = m.route;
                write(&mut stream, &session_key, &a).await?;
            }
            cmd::EMM_FIRST..=cmd::EMM_LAST => {
                let mut section = vec![m.command, m.flags, 0];
                section.extend_from_slice(&m.data);
                let len = u16::try_from(m.data.len()).unwrap_or(0);
                section[1] |= u8::try_from(len >> 8).unwrap_or(0) & 0x0F;
                section[2] = (len & 0xFF) as u8;
                lock(&st.emms).push(section);
            }
            _ => {}
        }
    }
}
