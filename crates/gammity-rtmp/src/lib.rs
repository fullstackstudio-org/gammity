//! Sans-I/O RTMP protocol core (AD-22).
//!
//! This crate implements the parts of RTMP that gammity needs to accept publishers, to pull a
//! stream from an RTMP server (play) and to push a stream to one (publish). It performs no I/O:
//! callers feed received bytes in and take bytes to send out, which keeps every layer testable
//! against recorded byte sequences.
//!
//! - [`handshake`]: the simple (digest-less) C0/C1/C2 and S0/S1/S2 handshake for both sides.
//! - [`chunk`]: [`ChunkReader`] turns a byte stream into complete messages; [`ChunkWriter`]
//!   splits messages into chunks with header compression.
//! - [`control`]: protocol control messages and User Control events.
//! - [`amf0`]: AMF0 values with a bounded decoder.
//! - [`command`]: typed NetConnection/NetStream commands and data messages.
//! - [`flv`]: FLV audio/video tag bodies (AAC, AVC, enhanced RTMP AVC/HEVC/AV1/VP9).
//! - [`url`]: `rtmp://` URL, `tcUrl` and stream-name-with-query parsing.
//! - [`session`]: high-level sessions for the three roles (server accepting a publisher, client
//!   playing, client publishing) that yield [`SessionEvent`]s.
//!
//! Everything that parses outside data returns `Result`, is bounded in size and never panics on
//! arbitrary bytes. Limits: messages up to [`MAX_MESSAGE_SIZE`], chunk sizes up to
//! [`MAX_CHUNK_SIZE`], AMF nesting up to [`amf0::MAX_DEPTH`].
#![forbid(unsafe_code)]

pub mod amf0;
pub mod chunk;
pub mod command;
pub mod control;
pub mod error;
pub mod flv;
pub mod handshake;
pub mod session;
pub mod url;

pub use amf0::{Amf0Object, Amf0Value};
pub use chunk::{ChunkReader, ChunkWriter, Message};
pub use command::{Command, DataMessage};
pub use control::{ControlMessage, UserControlEvent};
pub use error::RtmpError;
pub use flv::{AudioPacket, VideoCodec, VideoFrameType, VideoPacket};
pub use handshake::{ClientHandshake, HandshakeStatus, ServerHandshake};
pub use session::{
    ClientConfig, ClientRole, ClientSession, Media, MediaKind, ServerConfig, ServerSession,
    ServerVideoCodecs, SessionEvent,
};
pub use url::RtmpUrl;

/// Largest message the chunk reader accepts (8 MiB).
pub const MAX_MESSAGE_SIZE: u32 = 8 * 1024 * 1024;
/// Largest chunk size a peer may announce with Set Chunk Size (64 KiB).
pub const MAX_CHUNK_SIZE: u32 = 64 * 1024;
/// Chunk size in effect until a peer announces another one (protocol default).
pub const PROTOCOL_CHUNK_SIZE: u32 = 128;
/// Chunk size our writers announce and use by default.
pub const DEFAULT_OUT_CHUNK_SIZE: u32 = 4096;

/// RTMP message type ids.
pub mod message_type {
    /// Set Chunk Size (protocol control).
    pub const SET_CHUNK_SIZE: u8 = 1;
    /// Abort Message (protocol control).
    pub const ABORT: u8 = 2;
    /// Acknowledgement (protocol control).
    pub const ACKNOWLEDGEMENT: u8 = 3;
    /// User Control Message.
    pub const USER_CONTROL: u8 = 4;
    /// Window Acknowledgement Size (protocol control).
    pub const WINDOW_ACK_SIZE: u8 = 5;
    /// Set Peer Bandwidth (protocol control).
    pub const SET_PEER_BANDWIDTH: u8 = 6;
    /// Audio data (FLV audio tag body).
    pub const AUDIO: u8 = 8;
    /// Video data (FLV video tag body).
    pub const VIDEO: u8 = 9;
    /// Data message, AMF3 encoding (leading 0 byte, then AMF0 in practice).
    pub const DATA_AMF3: u8 = 15;
    /// Command message, AMF3 encoding (leading 0 byte, then AMF0 in practice).
    pub const COMMAND_AMF3: u8 = 17;
    /// Data message, AMF0 encoding.
    pub const DATA_AMF0: u8 = 18;
    /// Command message, AMF0 encoding.
    pub const COMMAND_AMF0: u8 = 20;
}
