//! The simple RTMP handshake (version 3, no digest) for servers and clients.
//!
//! C0/S0 are one version byte; C1/S1 are 1536 bytes (time, four zero bytes, random); C2/S2 echo
//! the peer's C1/S1. Our S1 and C1 carry zero bytes in the version field, which tells peers that
//! support the digest handshake (Flash, ffmpeg, OBS) to fall back to the simple one.
//! The random part only has to differ between connections; the caller passes a seed.

use crate::error::RtmpError;

/// RTMP version byte (C0/S0).
pub const RTMP_VERSION: u8 = 3;
/// Size of C1, S1, C2 and S2.
pub const HANDSHAKE_SIZE: usize = 1536;

/// Progress of a handshake after feeding bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeStatus {
    /// More bytes are needed.
    InProgress,
    /// The handshake is complete. `remaining` holds bytes after the handshake (the start of
    /// the chunk stream) that the caller must feed to the chunk reader.
    Done {
        /// Bytes received after the handshake.
        remaining: Vec<u8>,
    },
}

fn fill_c1s1(epoch: u32, seed: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(HANDSHAKE_SIZE);
    b.extend_from_slice(&epoch.to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 0]);
    // xorshift64*: cheap filler, not a security feature in the simple handshake.
    let mut x = seed | 1;
    while b.len() < HANDSHAKE_SIZE {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545_f491_4f6c_dd1d);
        let take = (HANDSHAKE_SIZE - b.len()).min(8);
        b.extend_from_slice(&v.to_be_bytes()[..take]);
    }
    b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerState {
    WaitC0C1,
    WaitC2,
    Done,
}

/// Server side: reads C0+C1, answers S0+S1+S2, then reads C2.
#[derive(Debug)]
pub struct ServerHandshake {
    state: ServerState,
    buf: Vec<u8>,
    epoch: u32,
    seed: u64,
}

impl ServerHandshake {
    /// `epoch` is the S1 time field (ms); `seed` varies the random bytes.
    pub fn new(epoch: u32, seed: u64) -> Self {
        Self {
            state: ServerState::WaitC0C1,
            buf: Vec::new(),
            epoch,
            seed,
        }
    }

    /// Whether the handshake has completed.
    pub fn is_done(&self) -> bool {
        self.state == ServerState::Done
    }

    /// Feeds received bytes; bytes to send are appended to `out`.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<HandshakeStatus, RtmpError> {
        if self.state == ServerState::Done {
            return Err(RtmpError::InvalidState("handshake already done"));
        }
        self.buf.extend_from_slice(input);
        if self.state == ServerState::WaitC0C1 {
            if let Some(&version) = self.buf.first()
                && version != RTMP_VERSION
            {
                return Err(RtmpError::UnsupportedVersion(version));
            }
            if self.buf.len() < 1 + HANDSHAKE_SIZE {
                return Ok(HandshakeStatus::InProgress);
            }
            out.reserve(1 + 2 * HANDSHAKE_SIZE);
            out.push(RTMP_VERSION);
            out.extend_from_slice(&fill_c1s1(self.epoch, self.seed));
            // S2 echoes C1: its time, then our time, then its random bytes.
            let c1 = &self.buf[1..1 + HANDSHAKE_SIZE];
            out.extend_from_slice(&c1[0..4]);
            out.extend_from_slice(&self.epoch.to_be_bytes());
            out.extend_from_slice(&c1[8..]);
            self.buf.drain(..1 + HANDSHAKE_SIZE);
            self.state = ServerState::WaitC2;
        }
        if self.buf.len() < HANDSHAKE_SIZE {
            return Ok(HandshakeStatus::InProgress);
        }
        // C2 content is not verified: digest-capable clients echo differently.
        let remaining = self.buf.split_off(HANDSHAKE_SIZE);
        self.buf = Vec::new();
        self.state = ServerState::Done;
        Ok(HandshakeStatus::Done { remaining })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientState {
    Init,
    WaitS0S1S2,
    Done,
}

/// Client side: sends C0+C1, reads S0+S1+S2, answers C2.
#[derive(Debug)]
pub struct ClientHandshake {
    state: ClientState,
    buf: Vec<u8>,
    epoch: u32,
    seed: u64,
}

impl ClientHandshake {
    /// `epoch` is the C1 time field (ms); `seed` varies the random bytes.
    pub fn new(epoch: u32, seed: u64) -> Self {
        Self {
            state: ClientState::Init,
            buf: Vec::new(),
            epoch,
            seed,
        }
    }

    /// Whether the handshake has completed.
    pub fn is_done(&self) -> bool {
        self.state == ClientState::Done
    }

    /// Appends C0+C1 to `out`. Call once before feeding bytes.
    pub fn start(&mut self, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        if self.state != ClientState::Init {
            return Err(RtmpError::InvalidState("handshake already started"));
        }
        out.push(RTMP_VERSION);
        out.extend_from_slice(&fill_c1s1(self.epoch, self.seed));
        self.state = ClientState::WaitS0S1S2;
        Ok(())
    }

    /// Feeds received bytes; bytes to send are appended to `out`.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<HandshakeStatus, RtmpError> {
        if self.state != ClientState::WaitS0S1S2 {
            return Err(RtmpError::InvalidState(
                "handshake not waiting for the server",
            ));
        }
        self.buf.extend_from_slice(input);
        if let Some(&version) = self.buf.first()
            && version != RTMP_VERSION
        {
            return Err(RtmpError::UnsupportedVersion(version));
        }
        if self.buf.len() < 1 + 2 * HANDSHAKE_SIZE {
            return Ok(HandshakeStatus::InProgress);
        }
        // C2 echoes S1. S2 is not verified (servers using the digest scheme echo differently).
        out.extend_from_slice(&self.buf[1..1 + HANDSHAKE_SIZE]);
        let remaining = self.buf.split_off(1 + 2 * HANDSHAKE_SIZE);
        self.buf = Vec::new();
        self.state = ClientState::Done;
        Ok(HandshakeStatus::Done { remaining })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn client_and_server_complete_each_other() {
        let mut client = ClientHandshake::new(1, 7);
        let mut server = ServerHandshake::new(2, 9);
        let mut c_out = Vec::new();
        client.start(&mut c_out).expect("start");
        assert_eq!(c_out.len(), 1 + HANDSHAKE_SIZE);
        assert_eq!(&c_out[5..9], &[0, 0, 0, 0]);

        let mut s_out = Vec::new();
        assert_eq!(
            server.push(&c_out, &mut s_out).expect("server"),
            HandshakeStatus::InProgress
        );
        assert_eq!(s_out.len(), 1 + 2 * HANDSHAKE_SIZE);
        // S2 echoes the C1 random bytes.
        assert_eq!(&s_out[1 + HANDSHAKE_SIZE + 8..], &c_out[9..]);

        let mut c2 = Vec::new();
        let status = client.push(&s_out, &mut c2).expect("client");
        assert_eq!(status, HandshakeStatus::Done { remaining: vec![] });
        assert!(client.is_done());
        assert_eq!(&c2[..], &s_out[1..1 + HANDSHAKE_SIZE]);

        c2.extend_from_slice(b"chunk");
        let status = server.push(&c2, &mut Vec::new()).expect("server");
        assert_eq!(
            status,
            HandshakeStatus::Done {
                remaining: b"chunk".to_vec()
            }
        );
        assert!(server.is_done());
    }

    #[test]
    fn byte_by_byte() {
        let mut client = ClientHandshake::new(1, 7);
        let mut server = ServerHandshake::new(2, 9);
        let mut c_out = Vec::new();
        client.start(&mut c_out).expect("start");
        let mut s_out = Vec::new();
        for b in &c_out {
            server.push(&[*b], &mut s_out).expect("server");
        }
        let mut c2 = Vec::new();
        let mut done = false;
        for b in &s_out {
            if let HandshakeStatus::Done { .. } = client.push(&[*b], &mut c2).expect("client") {
                done = true;
            }
        }
        assert!(done);
        let mut last = HandshakeStatus::InProgress;
        for b in &c2 {
            last = server.push(&[*b], &mut Vec::new()).expect("server");
        }
        assert_eq!(last, HandshakeStatus::Done { remaining: vec![] });
    }

    #[test]
    fn wrong_version_is_rejected() {
        let mut server = ServerHandshake::new(0, 0);
        assert_eq!(
            server.push(&[6], &mut Vec::new()),
            Err(RtmpError::UnsupportedVersion(6))
        );
        let mut client = ClientHandshake::new(0, 0);
        client.start(&mut Vec::new()).expect("start");
        assert_eq!(
            client.push(&[0x16, 3, 1], &mut Vec::new()),
            Err(RtmpError::UnsupportedVersion(0x16))
        );
    }

    proptest! {
        #[test]
        fn random_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..4000)) {
            let _ = ServerHandshake::new(0, 1).push(&bytes, &mut Vec::new());
            let mut c = ClientHandshake::new(0, 1);
            c.start(&mut Vec::new()).expect("start");
            let _ = c.push(&bytes, &mut Vec::new());
        }
    }
}
