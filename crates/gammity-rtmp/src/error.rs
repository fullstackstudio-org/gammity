//! The error type of every parser and state machine in this crate.

use thiserror::Error;

/// Errors from parsing RTMP data or driving a session.
///
/// Every variant is a protocol error: the connection that produced it should be closed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RtmpError {
    /// The peer asked for an RTMP version other than 3.
    #[error("unsupported RTMP version {0}")]
    UnsupportedVersion(u8),
    /// A Set Chunk Size message carried a size of 0 or above the limit.
    #[error("invalid chunk size {0}")]
    InvalidChunkSize(u32),
    /// A message header announced a length above the limit.
    #[error("message of {0} bytes exceeds the limit")]
    MessageTooLarge(u32),
    /// A compressed chunk header (format 1..3) arrived on a chunk stream without a previous header.
    #[error("chunk stream {0} has no previous header")]
    MissingChunkHeader(u32),
    /// The peer opened too many chunk streams or buffered too many partial messages.
    #[error("chunk stream resource limit exceeded")]
    ResourceLimit,
    /// Input ended in the middle of a value that must be complete.
    #[error("truncated {0}")]
    Truncated(&'static str),
    /// An AMF0 value used a type marker this crate does not support.
    #[error("unsupported AMF0 type marker {0:#04x}")]
    UnsupportedAmfType(u8),
    /// AMF0 objects or arrays were nested deeper than the limit.
    #[error("AMF0 nesting too deep")]
    AmfTooDeep,
    /// A message held more AMF0 values than the decoder's budget allows.
    #[error("too many AMF0 values in one message")]
    AmfTooManyValues,
    /// A command or data message did not have the expected shape.
    #[error("invalid command: {0}")]
    InvalidCommand(&'static str),
    /// A protocol control or User Control message was malformed.
    #[error("invalid control message: {0}")]
    InvalidControl(&'static str),
    /// An FLV audio or video tag body was malformed.
    #[error("invalid FLV tag body: {0}")]
    InvalidFlv(&'static str),
    /// An RTMP URL or stream name could not be parsed.
    #[error("invalid RTMP URL: {0}")]
    InvalidUrl(&'static str),
    /// An API call was made in a session state that does not allow it.
    #[error("invalid session state: {0}")]
    InvalidState(&'static str),
}
