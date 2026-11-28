//! Messages of newcamd 5.25 and their frames on the wire.
//!
//! A frame is a two-byte big-endian length, then the encrypted message (see [`crypt`]) and
//! the IV. The plain message is a ten-byte header and a payload:
//!
//! ```text
//! 0..2   message id          (echoed by the server in its answer)
//! 2..4   service id
//! 4..6   CAID
//! 6..9   provider id         (24 bits)
//! 9      reserved
//! 10     command             (0x80/0x81 ECM, 0x82..0x8F EMM, 0xE0.. login and card data)
//! 11..13 flags (4 bits) and data length (12 bits)
//! 13..   data
//! ```
//!
//! An ECM or EMM is sent as the section itself: its table id is the command and its section
//! length is the data length.

use super::crypt::{self, CryptError};

/// Largest frame accepted or sent, length bytes included (Security Considerations: newcamd
/// messages are bounded at 400 bytes).
pub const MAX_FRAME: usize = 400;

/// Length of the header before the command.
pub const HEADER_LEN: usize = 10;

/// Commands.
pub mod cmd {
    /// ECM (even table) and its answer.
    pub const ECM_EVEN: u8 = 0x80;
    /// ECM (odd table) and its answer.
    pub const ECM_ODD: u8 = 0x81;
    /// First EMM table id.
    pub const EMM_FIRST: u8 = 0x82;
    /// Last EMM table id.
    pub const EMM_LAST: u8 = 0x8F;
    /// Login (user name and md5-crypt password).
    pub const LOGIN: u8 = 0xE0;
    /// Login accepted.
    pub const LOGIN_ACK: u8 = 0xE1;
    /// Login refused.
    pub const LOGIN_NAK: u8 = 0xE2;
    /// Request for the card data.
    pub const CARD_DATA_REQ: u8 = 0xE3;
    /// Card data.
    pub const CARD_DATA: u8 = 0xE4;
    /// Keepalive (either side; the other side answers with one).
    pub const KEEPALIVE: u8 = 0xFD;
}

/// The addressing part of the header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Route {
    /// Service id (program number).
    pub sid: u16,
    /// CA system id.
    pub caid: u16,
    /// Provider id (24 bits).
    pub provider: u32,
}

/// One plain message.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    /// Message id.
    pub msg_id: u16,
    /// Service, CAID and provider.
    pub route: Route,
    /// Command (table id for ECM and EMM).
    pub command: u8,
    /// The upper four bits of the byte after the command (section syntax flags of an ECM or
    /// EMM; zero otherwise).
    pub flags: u8,
    /// The data after command and length.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the data: it can be an ECM, an EMM, control words or a password.
        f.debug_struct("Message")
            .field("msg_id", &self.msg_id)
            .field("command", &format_args!("{:#04X}", self.command))
            .field("len", &self.data.len())
            .finish_non_exhaustive()
    }
}

impl Message {
    /// A message with `command` and `data`.
    pub fn new(command: u8, data: Vec<u8>) -> Self {
        Self {
            msg_id: 0,
            route: Route::default(),
            command,
            flags: 0,
            data,
        }
    }

    /// A message carrying a whole section (ECM or EMM): table id and flags from the section.
    /// `None` when the section is shorter than its three-byte header.
    pub fn section(section: &[u8]) -> Option<Self> {
        let (&command, rest) = section.split_first()?;
        let (&b1, rest) = rest.split_first()?;
        let (_, data) = rest.split_first()?;
        Some(Self {
            msg_id: 0,
            route: Route::default(),
            command,
            flags: b1 & 0xF0,
            data: data.to_vec(),
        })
    }
}

/// Why a frame was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// Longer than [`MAX_FRAME`].
    #[error("frame of {0} bytes is longer than {MAX_FRAME}")]
    TooLong(usize),
    /// Decryption failed.
    #[error(transparent)]
    Crypt(#[from] CryptError),
    /// The decrypted message is malformed (too short, or its data length is out of range).
    #[error("malformed message")]
    Malformed,
}

/// Plain length of a message with `data_len` data bytes (length bytes included).
fn plain_len(data_len: usize) -> usize {
    2 + HEADER_LEN + 3 + data_len
}

/// Whether a message with `data_len` data bytes fits a frame.
pub fn fits(data_len: usize) -> bool {
    let p = plain_len(data_len);
    data_len <= 0x0FFF && p + crypt::pad_len(p) + 1 + 8 <= MAX_FRAME
}

/// Encodes and encrypts `msg` into a frame. `random` supplies 16 bytes (pad and IV).
pub fn encode(msg: &Message, key: &[u8; 16], random: [u8; 16]) -> Result<Vec<u8>, FrameError> {
    if !fits(msg.data.len()) {
        return Err(FrameError::TooLong(plain_len(msg.data.len())));
    }
    let mut buf = Vec::with_capacity(MAX_FRAME);
    buf.extend_from_slice(&[0, 0]);
    buf.extend_from_slice(&msg.msg_id.to_be_bytes());
    buf.extend_from_slice(&msg.route.sid.to_be_bytes());
    buf.extend_from_slice(&msg.route.caid.to_be_bytes());
    buf.extend_from_slice(&msg.route.provider.to_be_bytes()[1..]);
    buf.push(0);
    buf.push(msg.command);
    let len = u16::try_from(msg.data.len()).unwrap_or(0x0FFF) & 0x0FFF;
    buf.push((msg.flags & 0xF0) | u8::try_from(len >> 8).unwrap_or(0));
    buf.push((len & 0xFF) as u8);
    buf.extend_from_slice(&msg.data);
    let (pad, iv) = random.split_at(8);
    let mut ivb = [0u8; 8];
    ivb.copy_from_slice(iv);
    crypt::encrypt(&mut buf, key, pad, ivb);
    Ok(buf)
}

/// Decrypts and parses one whole frame (length bytes included). The frame is modified.
pub fn decode(frame: &mut [u8], key: &[u8; 16]) -> Result<Message, FrameError> {
    if frame.len() > MAX_FRAME {
        return Err(FrameError::TooLong(frame.len()));
    }
    let plain = crypt::decrypt(frame, key)?;
    let p = frame.get(..plain).ok_or(FrameError::Malformed)?;
    if p.len() < plain_len(0) {
        return Err(FrameError::Malformed);
    }
    let h = &p[2..];
    let len = (usize::from(h[11] & 0x0F) << 8) | usize::from(h[12]);
    let data = h.get(13..13 + len).ok_or(FrameError::Malformed)?;
    Ok(Message {
        msg_id: u16::from_be_bytes([h[0], h[1]]),
        route: Route {
            sid: u16::from_be_bytes([h[2], h[3]]),
            caid: u16::from_be_bytes([h[4], h[5]]),
            provider: (u32::from(h[6]) << 16) | (u32::from(h[7]) << 8) | u32::from(h[8]),
        },
        command: h[10],
        flags: h[11] & 0xF0,
        data: data.to_vec(),
    })
}

/// Collects bytes from the socket and cuts them into frames.
#[derive(Debug, Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    /// An empty reader.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends received bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes waiting.
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Takes `n` raw bytes (the server's 14 random bytes before the first frame), if there.
    pub fn take_raw<const N: usize>(&mut self) -> Option<[u8; N]> {
        if self.buf.len() < N {
            return None;
        }
        let mut out = [0u8; N];
        out.copy_from_slice(&self.buf[..N]);
        self.buf.drain(..N);
        Some(out)
    }

    /// The next whole frame decoded with `key`, `Ok(None)` while incomplete. An error leaves
    /// the reader in an undefined state: the connection must be closed.
    pub fn next(&mut self, key: &[u8; 16]) -> Result<Option<Message>, FrameError> {
        let Some(head) = self.buf.get(..2) else {
            return Ok(None);
        };
        let total = usize::from(u16::from_be_bytes([head[0], head[1]])) + 2;
        if total > MAX_FRAME {
            return Err(FrameError::TooLong(total));
        }
        if self.buf.len() < total {
            return Ok(None);
        }
        let msg = decode(&mut self.buf[..total], key);
        self.buf.drain(..total);
        msg.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::newcamd::crypt::derive_key;
    use proptest::prelude::*;

    fn key() -> [u8; 16] {
        derive_key(&[0x11; 14], b"$1$abcdefgh$G//4keteveJp0qb8z2DxG/")
    }

    #[test]
    fn roundtrip_with_header_and_section() {
        let section = [0x81, 0x70, 0x05, 1, 2, 3, 4, 5];
        let mut m = Message::section(&section).unwrap();
        m.msg_id = 0xBEEF;
        m.route = Route {
            sid: 0x1234,
            caid: 0x7F01,
            provider: 0x00AB_CDEF,
        };
        let mut f = encode(&m, &key(), [3; 16]).unwrap();
        let mut r = FrameReader::new();
        // Arrives in pieces.
        let (a, b) = f.split_at_mut(7);
        r.push(a);
        assert_eq!(r.next(&key()).unwrap(), None);
        r.push(b);
        let got = r.next(&key()).unwrap().unwrap();
        assert_eq!(got, m);
        assert_eq!(got.flags, 0x70);
        assert_eq!(r.buffered(), 0);
        assert!(!format!("{got:?}").contains("1, 2, 3"));
        f[5] ^= 1;
        assert!(decode(&mut f, &key()).is_err());
    }

    #[test]
    fn bounds() {
        assert!(fits(300));
        assert!(!fits(400));
        let m = Message::new(cmd::EMM_FIRST, vec![0; 400]);
        assert!(matches!(
            encode(&m, &key(), [0; 16]),
            Err(FrameError::TooLong(_))
        ));
        let mut r = FrameReader::new();
        r.push(&[0x01, 0x90]);
        assert_eq!(r.next(&key()), Err(FrameError::TooLong(0x192)));
        assert!(Message::section(&[0x80, 0x70]).is_none());
    }

    proptest! {
        /// No panic on arbitrary bytes from the network (the fuzz target of the plan, as a
        /// property test).
        #[test]
        fn arbitrary_input_never_panics(chunks in proptest::collection::vec(
            proptest::collection::vec(any::<u8>(), 0..120), 0..8)) {
            let mut r = FrameReader::new();
            for c in chunks {
                r.push(&c);
                while let Ok(Some(_)) = r.next(&key()) {}
            }
        }

        #[test]
        fn any_message_roundtrips(cmd in any::<u8>(), msg_id in any::<u16>(), sid in any::<u16>(),
            data in proptest::collection::vec(any::<u8>(), 0..300), random in any::<[u8; 16]>()) {
            let mut m = Message::new(cmd, data);
            m.msg_id = msg_id;
            m.route.sid = sid;
            let mut f = encode(&m, &key(), random).unwrap();
            prop_assert!(f.len() <= MAX_FRAME);
            prop_assert_eq!(decode(&mut f, &key()).unwrap(), m);
        }
    }
}
