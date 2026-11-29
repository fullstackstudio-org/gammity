//! Protocol control messages (types 1, 2, 3, 5, 6) and User Control messages (type 4).

use crate::error::RtmpError;
use crate::message_type;

/// Limit type of a Set Peer Bandwidth message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandwidthLimit {
    /// The peer should limit its output to the window size.
    Hard,
    /// The peer may use the smaller of this and its current limit.
    Soft,
    /// Hard if the previous limit was hard, otherwise ignore.
    Dynamic,
}

impl BandwidthLimit {
    fn from_u8(v: u8) -> Result<Self, RtmpError> {
        match v {
            0 => Ok(Self::Hard),
            1 => Ok(Self::Soft),
            2 => Ok(Self::Dynamic),
            _ => Err(RtmpError::InvalidControl("Set Peer Bandwidth limit type")),
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Hard => 0,
            Self::Soft => 1,
            Self::Dynamic => 2,
        }
    }
}

/// A User Control event (message type 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserControlEvent {
    /// The server starts sending data on a message stream.
    StreamBegin(u32),
    /// Playback of a message stream ended.
    StreamEof(u32),
    /// There is no more data on a message stream.
    StreamDry(u32),
    /// The client tells the server its buffer length in milliseconds.
    SetBufferLength {
        /// Message stream id.
        stream_id: u32,
        /// Buffer length in milliseconds.
        buffer_ms: u32,
    },
    /// The stream is a recorded stream.
    StreamIsRecorded(u32),
    /// Ping request with a timestamp to echo.
    PingRequest(u32),
    /// Ping response echoing the request timestamp.
    PingResponse(u32),
    /// An event type this crate does not interpret.
    Other {
        /// Event type.
        event_type: u16,
        /// Event data.
        data: Vec<u8>,
    },
}

/// A decoded protocol control or User Control message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    /// Set Chunk Size.
    SetChunkSize(u32),
    /// Abort the message in progress on a chunk stream.
    Abort(u32),
    /// Acknowledgement with the number of bytes received so far.
    Acknowledgement(u32),
    /// Window Acknowledgement Size.
    WindowAckSize(u32),
    /// Set Peer Bandwidth.
    SetPeerBandwidth {
        /// Window size in bytes.
        window: u32,
        /// Limit type.
        limit: BandwidthLimit,
    },
    /// User Control event.
    UserControl(UserControlEvent),
}

impl ControlMessage {
    /// Decodes a control message of the given type, `Ok(None)` for other message types.
    pub fn decode(type_id: u8, payload: &[u8]) -> Result<Option<Self>, RtmpError> {
        Ok(Some(match type_id {
            message_type::SET_CHUNK_SIZE => {
                Self::SetChunkSize(u32_at(payload, 0, "Set Chunk Size")? & 0x7fff_ffff)
            }
            message_type::ABORT => Self::Abort(u32_at(payload, 0, "Abort")?),
            message_type::ACKNOWLEDGEMENT => {
                Self::Acknowledgement(u32_at(payload, 0, "Acknowledgement")?)
            }
            message_type::WINDOW_ACK_SIZE => {
                Self::WindowAckSize(u32_at(payload, 0, "Window Acknowledgement Size")?)
            }
            message_type::SET_PEER_BANDWIDTH => {
                let window = u32_at(payload, 0, "Set Peer Bandwidth")?;
                let limit = payload
                    .get(4)
                    .copied()
                    .ok_or(RtmpError::InvalidControl("Set Peer Bandwidth"))?;
                Self::SetPeerBandwidth {
                    window,
                    limit: BandwidthLimit::from_u8(limit)?,
                }
            }
            message_type::USER_CONTROL => Self::UserControl(decode_user_control(payload)?),
            _ => return Ok(None),
        }))
    }

    /// The message type id and payload of this message.
    pub fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            Self::SetChunkSize(v) => (message_type::SET_CHUNK_SIZE, v.to_be_bytes().to_vec()),
            Self::Abort(v) => (message_type::ABORT, v.to_be_bytes().to_vec()),
            Self::Acknowledgement(v) => (message_type::ACKNOWLEDGEMENT, v.to_be_bytes().to_vec()),
            Self::WindowAckSize(v) => (message_type::WINDOW_ACK_SIZE, v.to_be_bytes().to_vec()),
            Self::SetPeerBandwidth { window, limit } => {
                let mut p = window.to_be_bytes().to_vec();
                p.push(limit.to_u8());
                (message_type::SET_PEER_BANDWIDTH, p)
            }
            Self::UserControl(ev) => (message_type::USER_CONTROL, encode_user_control(ev)),
        }
    }
}

fn decode_user_control(p: &[u8]) -> Result<UserControlEvent, RtmpError> {
    if p.len() < 2 {
        return Err(RtmpError::InvalidControl("User Control"));
    }
    let event_type = u16::from_be_bytes([p[0], p[1]]);
    let what = "User Control event data";
    Ok(match event_type {
        0 => UserControlEvent::StreamBegin(u32_at(p, 2, what)?),
        1 => UserControlEvent::StreamEof(u32_at(p, 2, what)?),
        2 => UserControlEvent::StreamDry(u32_at(p, 2, what)?),
        3 => UserControlEvent::SetBufferLength {
            stream_id: u32_at(p, 2, what)?,
            buffer_ms: u32_at(p, 6, what)?,
        },
        4 => UserControlEvent::StreamIsRecorded(u32_at(p, 2, what)?),
        6 => UserControlEvent::PingRequest(u32_at(p, 2, what)?),
        7 => UserControlEvent::PingResponse(u32_at(p, 2, what)?),
        _ => UserControlEvent::Other {
            event_type,
            data: p[2..].to_vec(),
        },
    })
}

fn encode_user_control(ev: &UserControlEvent) -> Vec<u8> {
    let (kind, a, b): (u16, u32, Option<u32>) = match ev {
        UserControlEvent::StreamBegin(s) => (0, *s, None),
        UserControlEvent::StreamEof(s) => (1, *s, None),
        UserControlEvent::StreamDry(s) => (2, *s, None),
        UserControlEvent::SetBufferLength {
            stream_id,
            buffer_ms,
        } => (3, *stream_id, Some(*buffer_ms)),
        UserControlEvent::StreamIsRecorded(s) => (4, *s, None),
        UserControlEvent::PingRequest(t) => (6, *t, None),
        UserControlEvent::PingResponse(t) => (7, *t, None),
        UserControlEvent::Other { event_type, data } => {
            let mut p = event_type.to_be_bytes().to_vec();
            p.extend_from_slice(data);
            return p;
        }
    };
    let mut p = kind.to_be_bytes().to_vec();
    p.extend_from_slice(&a.to_be_bytes());
    if let Some(b) = b {
        p.extend_from_slice(&b.to_be_bytes());
    }
    p
}

fn u32_at(p: &[u8], at: usize, what: &'static str) -> Result<u32, RtmpError> {
    p.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(RtmpError::InvalidControl(what))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn control_messages_round_trip() {
        let all = [
            ControlMessage::SetChunkSize(4096),
            ControlMessage::Abort(6),
            ControlMessage::Acknowledgement(2_500_000),
            ControlMessage::WindowAckSize(2_500_000),
            ControlMessage::SetPeerBandwidth {
                window: 2_500_000,
                limit: BandwidthLimit::Dynamic,
            },
            ControlMessage::UserControl(UserControlEvent::StreamBegin(1)),
            ControlMessage::UserControl(UserControlEvent::StreamEof(1)),
            ControlMessage::UserControl(UserControlEvent::StreamDry(1)),
            ControlMessage::UserControl(UserControlEvent::SetBufferLength {
                stream_id: 1,
                buffer_ms: 3000,
            }),
            ControlMessage::UserControl(UserControlEvent::StreamIsRecorded(1)),
            ControlMessage::UserControl(UserControlEvent::PingRequest(1234)),
            ControlMessage::UserControl(UserControlEvent::PingResponse(1234)),
            ControlMessage::UserControl(UserControlEvent::Other {
                event_type: 31,
                data: vec![1, 2, 3],
            }),
        ];
        for m in all {
            let (t, p) = m.encode();
            assert_eq!(ControlMessage::decode(t, &p), Ok(Some(m)));
        }
    }

    #[test]
    fn ping_request_bytes() {
        let (t, p) =
            ControlMessage::UserControl(UserControlEvent::PingRequest(0x0102_0304)).encode();
        assert_eq!(t, 4);
        assert_eq!(p, vec![0, 6, 1, 2, 3, 4]);
    }

    #[test]
    fn non_control_types_are_none() {
        assert_eq!(ControlMessage::decode(20, &[1, 2, 3]), Ok(None));
    }

    proptest! {
        #[test]
        fn random_bytes_never_panic(t in 0u8..=10, bytes in prop::collection::vec(any::<u8>(), 0..16)) {
            let _ = ControlMessage::decode(t, &bytes);
        }
    }
}
