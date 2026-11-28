//! [`NewcamdSession`]: the client side of a newcamd connection as a state machine without I/O.
//!
//! The caller feeds received bytes in with [`NewcamdSession::receive`] and writes what
//! [`NewcamdSession::take_output`] returns to the socket; the session never blocks, sleeps or
//! reads a clock. Time-outs are the caller's job (it knows when it sent what).
//!
//! Handshake: the server sends 14 random bytes; the client logs in (user name and the
//! md5-crypt of the password) under a key derived from them; after `LOGIN_ACK` both sides
//! switch to the session key (derived from the md5-crypt string) and the client asks for the
//! card data. Then ECM and EMM messages flow; each ECM gets a new message id, and the server's
//! answer carries the same id.

use std::fmt;

use super::crypt::{self, KEY_LEN, LOGIN_SALT};
use super::frame::{self, FrameError, FrameReader, Message, Route, cmd};

/// One provider of the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardProvider {
    /// Provider ident (24 bits).
    pub ident: u32,
    /// Shared address of the card for this provider.
    pub sa: [u8; 8],
}

/// What the server reports about its card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardData {
    /// CA system id of the card.
    pub caid: u16,
    /// The server accepts EMMs (card update allowed).
    pub au: bool,
    /// Unique address of the card.
    pub ua: [u8; 8],
    /// Providers on the card.
    pub providers: Vec<CardProvider>,
}

impl CardData {
    /// Encodes the card data as the server sends it.
    pub fn encode(&self) -> Vec<u8> {
        let mut d = vec![u8::from(self.au)];
        d.extend_from_slice(&self.caid.to_be_bytes());
        d.extend_from_slice(&self.ua);
        d.push(u8::try_from(self.providers.len()).unwrap_or(u8::MAX));
        for p in self.providers.iter().take(usize::from(u8::MAX)) {
            d.extend_from_slice(&p.ident.to_be_bytes()[1..]);
            d.extend_from_slice(&p.sa);
        }
        d
    }

    /// Parses the data of a `CARD_DATA` message.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let au = *data.first()? != 0;
        let caid = u16::from_be_bytes([*data.get(1)?, *data.get(2)?]);
        let mut ua = [0u8; 8];
        ua.copy_from_slice(data.get(3..11)?);
        let count = usize::from(*data.get(11)?);
        let rest = data.get(12..)?;
        let providers: Vec<CardProvider> = rest
            .as_chunks::<11>()
            .0
            .iter()
            .take(count)
            .map(|e| {
                let mut sa = [0u8; 8];
                sa.copy_from_slice(&e[3..11]);
                CardProvider {
                    ident: (u32::from(e[0]) << 16) | (u32::from(e[1]) << 8) | u32::from(e[2]),
                    sa,
                }
            })
            .collect();
        (providers.len() == count).then_some(Self {
            caid,
            au,
            ua,
            providers,
        })
    }
}

/// Login settings of a session.
#[derive(Clone)]
pub struct SessionConfig {
    /// User name.
    pub user: String,
    /// Password (plain; md5-crypted before it is sent).
    pub password: String,
    /// The 14-byte DES key of the connection.
    pub des_key: [u8; KEY_LEN],
    /// Client id sent in the service-id field of the login (0: none).
    pub client_id: u16,
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConfig")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// Where the handshake stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the server's 14 random bytes.
    AwaitKey,
    /// Login sent.
    AwaitLogin,
    /// Card data requested.
    AwaitCard,
    /// Logged in, card known.
    Ready,
}

/// Errors of a session. Every error ends the connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// The server refused the login (user name or password, or the DES key, is wrong).
    #[error("login refused by the server")]
    LoginFailed,
    /// The server did not follow the protocol.
    #[error("protocol error: {0}")]
    Protocol(&'static str),
    /// A frame could not be decoded (a wrong DES key shows up here during login).
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// A section does not fit a message, or is malformed.
    #[error("section of {0} bytes cannot be sent")]
    Section(usize),
}

/// What [`NewcamdSession::receive`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Login and card data are done.
    Ready(CardData),
    /// The answer to the ECM with `msg_id`: the control words (even, then odd), or `None`
    /// when the server cannot decode it.
    Ecm {
        /// Message id of the request.
        msg_id: u16,
        /// Even and odd control word.
        cw: Option<[u8; 16]>,
    },
    /// A keepalive from the server (answered already when it was not ours).
    Keepalive,
}

/// Source of random bytes (IV, padding). Injected so tests are deterministic.
pub type RandomFn = fn(&mut [u8]);

/// Random bytes from the operating system.
pub fn os_random(buf: &mut [u8]) {
    if getrandom::fill(buf).is_err() {
        // Not secret (IV and padding); a fixed value only weakens the already weak framing.
        buf.fill(0x5A);
    }
}

/// The client side of a newcamd connection; see the [module docs](self).
pub struct NewcamdSession {
    cfg: SessionConfig,
    phase: Phase,
    key: [u8; 16],
    crypted: String,
    msg_id: u16,
    reader: FrameReader,
    out: Vec<u8>,
    random: RandomFn,
    /// A keepalive we sent and that the server has not answered yet.
    ping: bool,
    card: Option<CardData>,
}

impl fmt::Debug for NewcamdSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewcamdSession")
            .field("phase", &self.phase)
            .field("msg_id", &self.msg_id)
            .finish_non_exhaustive()
    }
}

impl NewcamdSession {
    /// A session waiting for the server's first bytes.
    pub fn new(cfg: SessionConfig) -> Self {
        Self::with_random(cfg, os_random)
    }

    /// A session with its own source of random bytes.
    pub fn with_random(cfg: SessionConfig, random: RandomFn) -> Self {
        let crypted = crypt::md5_crypt(cfg.password.as_bytes(), LOGIN_SALT);
        Self {
            cfg,
            phase: Phase::AwaitKey,
            key: [0; 16],
            crypted,
            msg_id: 0,
            reader: FrameReader::new(),
            out: Vec::new(),
            random,
            ping: false,
            card: None,
        }
    }

    /// The handshake phase.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The card data, once [`Phase::Ready`].
    pub fn card(&self) -> Option<&CardData> {
        self.card.as_ref()
    }

    /// Bytes to write to the socket (empties the buffer).
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn send(&mut self, mut msg: Message, numbered: bool) -> Result<u16, SessionError> {
        if numbered {
            self.msg_id = self.msg_id.wrapping_add(1);
            msg.msg_id = self.msg_id;
        }
        let mut random = [0u8; 16];
        (self.random)(&mut random);
        let f = frame::encode(&msg, &self.key, random)?;
        self.out.extend_from_slice(&f);
        Ok(msg.msg_id)
    }

    /// Feeds received bytes; returns what happened. An error ends the connection.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Vec<Event>, SessionError> {
        self.reader.push(bytes);
        let mut events = Vec::new();
        loop {
            if self.phase == Phase::AwaitKey {
                let Some(random) = self.reader.take_raw::<KEY_LEN>() else {
                    break;
                };
                self.key = crypt::derive_key(&self.cfg.des_key, &random);
                let mut data = Vec::with_capacity(self.cfg.user.len() + self.crypted.len() + 2);
                data.extend_from_slice(self.cfg.user.as_bytes());
                data.push(0);
                data.extend_from_slice(self.crypted.as_bytes());
                data.push(0);
                let mut login = Message::new(cmd::LOGIN, data);
                login.route.sid = self.cfg.client_id;
                self.send(login, false)?;
                self.phase = Phase::AwaitLogin;
                continue;
            }
            let Some(msg) = self.reader.next(&self.key)? else {
                break;
            };
            match self.phase {
                Phase::AwaitKey => {}
                Phase::AwaitLogin => match msg.command {
                    cmd::LOGIN_ACK => {
                        self.msg_id = msg.msg_id;
                        self.key = crypt::derive_key(&self.cfg.des_key, self.crypted.as_bytes());
                        self.send(Message::new(cmd::CARD_DATA_REQ, Vec::new()), true)?;
                        self.phase = Phase::AwaitCard;
                    }
                    cmd::LOGIN_NAK => return Err(SessionError::LoginFailed),
                    _ => return Err(SessionError::Protocol("expected a login answer")),
                },
                Phase::AwaitCard => {
                    if msg.command == cmd::KEEPALIVE {
                        continue;
                    }
                    if msg.command != cmd::CARD_DATA {
                        return Err(SessionError::Protocol("expected the card data"));
                    }
                    let card = CardData::decode(&msg.data)
                        .ok_or(SessionError::Protocol("malformed card data"))?;
                    self.card = Some(card.clone());
                    self.phase = Phase::Ready;
                    events.push(Event::Ready(card));
                }
                Phase::Ready => match msg.command {
                    cmd::ECM_EVEN | cmd::ECM_ODD => {
                        let cw = match msg.data.len() {
                            0 => None,
                            n if n >= 16 => {
                                let mut cw = [0u8; 16];
                                cw.copy_from_slice(&msg.data[..16]);
                                Some(cw)
                            }
                            _ => return Err(SessionError::Protocol("short ECM answer")),
                        };
                        events.push(Event::Ecm {
                            msg_id: msg.msg_id,
                            cw,
                        });
                    }
                    cmd::KEEPALIVE => {
                        if self.ping {
                            self.ping = false;
                        } else {
                            let mut answer = Message::new(cmd::KEEPALIVE, Vec::new());
                            answer.route = msg.route;
                            self.send(answer, true)?;
                        }
                        events.push(Event::Keepalive);
                    }
                    // EMM acknowledgements, extra card announcements and anything unknown.
                    _ => {}
                },
            }
        }
        Ok(events)
    }

    /// Queues an ECM request; returns its message id. Only in [`Phase::Ready`].
    pub fn send_ecm(&mut self, route: Route, section: &[u8]) -> Result<u16, SessionError> {
        self.send_section(route, section, matches!(section.first(), Some(0x80 | 0x81)))
    }

    /// Queues an EMM (not answered in a way the client needs). Only in [`Phase::Ready`].
    pub fn send_emm(&mut self, route: Route, section: &[u8]) -> Result<u16, SessionError> {
        self.send_section(
            route,
            section,
            matches!(section.first(), Some(&t) if (cmd::EMM_FIRST..=cmd::EMM_LAST).contains(&t)),
        )
    }

    fn send_section(
        &mut self,
        route: Route,
        section: &[u8],
        kind_ok: bool,
    ) -> Result<u16, SessionError> {
        if self.phase != Phase::Ready {
            return Err(SessionError::Protocol("not logged in"));
        }
        let mut msg = Message::section(section)
            .filter(|m| kind_ok && frame::fits(m.data.len()))
            .ok_or(SessionError::Section(section.len()))?;
        msg.route = route;
        self.send(msg, true)
    }

    /// Queues a keepalive. Only in [`Phase::Ready`].
    pub fn send_keepalive(&mut self) -> Result<(), SessionError> {
        if self.phase != Phase::Ready {
            return Err(SessionError::Protocol("not logged in"));
        }
        self.ping = true;
        self.send(Message::new(cmd::KEEPALIVE, Vec::new()), true)?;
        Ok(())
    }
}

/// The server side of the handshake and framing, for the fake server and the cross-checks.
pub mod server {
    use super::*;

    /// The login key for the server's `random` bytes.
    pub fn login_key(des_key: &[u8; KEY_LEN], random: &[u8; KEY_LEN]) -> [u8; 16] {
        crypt::derive_key(des_key, random)
    }

    /// Checks a login message against `user`/`password`; returns the session key on success.
    pub fn check_login(
        msg: &Message,
        des_key: &[u8; KEY_LEN],
        user: &str,
        password: &str,
    ) -> Option<[u8; 16]> {
        if msg.command != cmd::LOGIN {
            return None;
        }
        let mut fields = msg.data.split(|&b| b == 0);
        let u = fields.next()?;
        let crypted = std::str::from_utf8(fields.next()?).ok()?;
        let want = crypt::md5_crypt(password.as_bytes(), crypt::crypt_salt(crypted));
        (u == user.as_bytes() && crypted == want)
            .then(|| crypt::derive_key(des_key, crypted.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(buf: &mut [u8]) {
        buf.fill(0x33);
    }

    fn cfg(password: &str) -> SessionConfig {
        SessionConfig {
            user: "user".into(),
            password: password.into(),
            des_key: [0x42; 14],
            client_id: 0,
        }
    }

    fn card() -> CardData {
        CardData {
            caid: 0x7F01,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 0x00_0102,
                sa: [0, 0, 0, 0, 9, 9, 9, 0],
            }],
        }
    }

    /// A scripted server: answers the handshake of `s` and returns the session key.
    fn handshake(s: &mut NewcamdSession, password: &str) -> Result<[u8; 16], SessionError> {
        let random = [0x77u8; 14];
        assert!(s.receive(&random[..5])?.is_empty());
        assert!(s.receive(&random[5..])?.is_empty());
        assert_eq!(s.phase(), Phase::AwaitLogin);
        let lk = server::login_key(&[0x42; 14], &random);
        let mut r = FrameReader::new();
        r.push(&s.take_output());
        let login = r.next(&lk).unwrap().unwrap();
        let Some(sk) = server::check_login(&login, &[0x42; 14], "user", password) else {
            let mut nak = Message::new(cmd::LOGIN_NAK, Vec::new());
            nak.msg_id = 0;
            let f = frame::encode(&nak, &lk, [1; 16]).unwrap();
            s.receive(&f)?;
            unreachable!("a NAK ends the session");
        };
        let mut ack = Message::new(cmd::LOGIN_ACK, Vec::new());
        ack.msg_id = 100;
        assert!(
            s.receive(&frame::encode(&ack, &lk, [1; 16]).unwrap())?
                .is_empty()
        );
        r.push(&s.take_output());
        let req = r.next(&sk).unwrap().unwrap();
        assert_eq!(req.command, cmd::CARD_DATA_REQ);
        assert_eq!(req.msg_id, 101);
        let mut cd = Message::new(cmd::CARD_DATA, card().encode());
        cd.msg_id = req.msg_id;
        let ev = s.receive(&frame::encode(&cd, &sk, [2; 16]).unwrap())?;
        assert_eq!(ev, vec![Event::Ready(card())]);
        Ok(sk)
    }

    #[test]
    fn login_card_ecm_and_keepalive() {
        let mut s = NewcamdSession::with_random(cfg("secret"), fixed);
        let sk = handshake(&mut s, "secret").unwrap();
        assert_eq!(s.card(), Some(&card()));

        let route = Route {
            sid: 7,
            caid: 0x7F01,
            provider: 0x102,
        };
        let id = s.send_ecm(route, &[0x80, 0x70, 0x03, 1, 2, 3]).unwrap();
        let mut r = FrameReader::new();
        r.push(&s.take_output());
        let req = r.next(&sk).unwrap().unwrap();
        assert_eq!((req.msg_id, req.route, req.command), (id, route, 0x80));
        assert_eq!(req.data, vec![1, 2, 3]);

        let mut ans = Message::new(0x80, (0..16).collect());
        ans.msg_id = id;
        let ev = s
            .receive(&frame::encode(&ans, &sk, [5; 16]).unwrap())
            .unwrap();
        let want: [u8; 16] = core::array::from_fn(|i| i as u8);
        assert_eq!(
            ev,
            vec![Event::Ecm {
                msg_id: id,
                cw: Some(want)
            }]
        );
        let mut empty = Message::new(0x81, Vec::new());
        empty.msg_id = id;
        let ev = s
            .receive(&frame::encode(&empty, &sk, [5; 16]).unwrap())
            .unwrap();
        assert_eq!(
            ev,
            vec![Event::Ecm {
                msg_id: id,
                cw: None
            }]
        );

        // A server keepalive is answered; the answer to ours is not.
        let ka = frame::encode(&Message::new(cmd::KEEPALIVE, Vec::new()), &sk, [6; 16]).unwrap();
        assert_eq!(s.receive(&ka).unwrap(), vec![Event::Keepalive]);
        assert!(!s.take_output().is_empty());
        s.send_keepalive().unwrap();
        assert!(!s.take_output().is_empty());
        assert_eq!(s.receive(&ka).unwrap(), vec![Event::Keepalive]);
        assert!(s.take_output().is_empty());

        // Not an ECM, or too long: refused before anything is sent.
        assert!(s.send_ecm(route, &[0x82, 0x70, 0]).is_err());
        assert!(s.send_ecm(route, &[0x80; 500]).is_err());
        assert!(s.send_emm(route, &[0x82, 0x70, 0x01, 9]).is_ok());
    }

    #[test]
    fn wrong_password_is_login_failed() {
        let mut s = NewcamdSession::with_random(cfg("wrong"), fixed);
        assert_eq!(handshake(&mut s, "secret"), Err(SessionError::LoginFailed));
    }

    #[test]
    fn nothing_before_login() {
        let mut s = NewcamdSession::with_random(cfg("x"), fixed);
        assert!(s.send_ecm(Route::default(), &[0x80, 0x70, 0]).is_err());
        assert!(s.send_keepalive().is_err());
    }

    #[test]
    fn card_data_codec() {
        let c = card();
        assert_eq!(CardData::decode(&c.encode()), Some(c));
        assert_eq!(CardData::decode(&[1, 2]), None);
        let mut bad = card().encode();
        bad[11] = 3;
        assert_eq!(CardData::decode(&bad), None);
    }
}
