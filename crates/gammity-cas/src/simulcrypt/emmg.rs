//! The EMMG/PDG <=> MUX interface of ETSI TS 103 197: typed messages and the sans-IO MUX side
//! ([`EmmgSession`]) of one connection.
//!
//! gammity is the MUX: an EMM generator connects, opens a channel (`channel_setup`) and data
//! streams (`stream_setup`), asks for bandwidth (`stream_BW_request`) and sends
//! `data_provision` messages with EMMs or private data, over the TCP connection or as UDP
//! datagrams. Protocol versions 1 to 5 are accepted; the answer uses the version of the
//! request.

use std::collections::BTreeMap;

use super::ecmg::Opaque;
use super::tlv::{Message, ParamError, Params};

/// Message types.
pub mod msg {
    /// `channel_setup`.
    pub const CHANNEL_SETUP: u16 = 0x0011;
    /// `channel_test`.
    pub const CHANNEL_TEST: u16 = 0x0012;
    /// `channel_status`.
    pub const CHANNEL_STATUS: u16 = 0x0013;
    /// `channel_close`.
    pub const CHANNEL_CLOSE: u16 = 0x0014;
    /// `channel_error`.
    pub const CHANNEL_ERROR: u16 = 0x0015;
    /// `stream_setup`.
    pub const STREAM_SETUP: u16 = 0x0111;
    /// `stream_test`.
    pub const STREAM_TEST: u16 = 0x0112;
    /// `stream_status`.
    pub const STREAM_STATUS: u16 = 0x0113;
    /// `stream_close_request`.
    pub const STREAM_CLOSE_REQUEST: u16 = 0x0114;
    /// `stream_close_response`.
    pub const STREAM_CLOSE_RESPONSE: u16 = 0x0115;
    /// `stream_error`.
    pub const STREAM_ERROR: u16 = 0x0116;
    /// `stream_BW_request`.
    pub const STREAM_BW_REQUEST: u16 = 0x0117;
    /// `stream_BW_allocation`.
    pub const STREAM_BW_ALLOCATION: u16 = 0x0118;
    /// `data_provision`.
    pub const DATA_PROVISION: u16 = 0x0211;
}

/// Parameter types.
pub mod param {
    /// `client_id` (4).
    pub const CLIENT_ID: u16 = 0x0001;
    /// `section_TSpkt_flag` (1).
    pub const SECTION_TSPKT_FLAG: u16 = 0x0002;
    /// `data_channel_id` (2).
    pub const DATA_CHANNEL_ID: u16 = 0x0003;
    /// `data_stream_id` (2).
    pub const DATA_STREAM_ID: u16 = 0x0004;
    /// `datagram` (variable).
    pub const DATAGRAM: u16 = 0x0005;
    /// `bandwidth` (2, kbit/s).
    pub const BANDWIDTH: u16 = 0x0006;
    /// `data_type` (1).
    pub const DATA_TYPE: u16 = 0x0007;
    /// `data_id` (2).
    pub const DATA_ID: u16 = 0x0008;
    /// `error_status` (2).
    pub const ERROR_STATUS: u16 = 0x7000;
    /// `error_information` (variable).
    pub const ERROR_INFORMATION: u16 = 0x7001;
}

/// Error status values.
pub mod status {
    /// Invalid message.
    pub const INVALID_MESSAGE: u16 = 0x0001;
    /// Unsupported protocol version.
    pub const UNSUPPORTED_VERSION: u16 = 0x0002;
    /// Unknown `message_type` value.
    pub const UNKNOWN_MESSAGE_TYPE: u16 = 0x0003;
    /// Message too long.
    pub const MESSAGE_TOO_LONG: u16 = 0x0004;
    /// Unknown `data_stream_id` value.
    pub const UNKNOWN_STREAM_ID: u16 = 0x0005;
    /// Unknown `data_channel_id` value.
    pub const UNKNOWN_CHANNEL_ID: u16 = 0x0006;
    /// Too many channels on this MUX.
    pub const TOO_MANY_CHANNELS: u16 = 0x0007;
    /// Too many data streams on this channel.
    pub const TOO_MANY_STREAMS_ON_CHANNEL: u16 = 0x0008;
    /// Too many data streams on this MUX.
    pub const TOO_MANY_STREAMS: u16 = 0x0009;
    /// Unknown `parameter_type` value.
    pub const UNKNOWN_PARAMETER: u16 = 0x000A;
    /// Inconsistent length for a DVB parameter.
    pub const INCONSISTENT_LENGTH: u16 = 0x000B;
    /// Missing mandatory DVB parameter.
    pub const MISSING_PARAMETER: u16 = 0x000C;
    /// Invalid value for a DVB parameter.
    pub const INVALID_VALUE: u16 = 0x000D;
    /// Unknown `client_id` value.
    pub const UNKNOWN_CLIENT_ID: u16 = 0x000E;
    /// Exceeded bandwidth.
    pub const EXCEEDED_BANDWIDTH: u16 = 0x000F;
    /// Unknown `data_id` value.
    pub const UNKNOWN_DATA_ID: u16 = 0x0010;
    /// `data_channel_id` value already in use.
    pub const CHANNEL_ID_IN_USE: u16 = 0x0011;
    /// `data_stream_id` value already in use.
    pub const STREAM_ID_IN_USE: u16 = 0x0012;
    /// `data_id` value already in use.
    pub const DATA_ID_IN_USE: u16 = 0x0013;
    /// `client_id` value already in use.
    pub const CLIENT_ID_IN_USE: u16 = 0x0014;
    /// Unknown error.
    pub const UNKNOWN_ERROR: u16 = 0x7000;
    /// Unrecoverable error.
    pub const UNRECOVERABLE: u16 = 0x7001;

    /// The status for a parameter problem.
    #[must_use]
    pub fn of(e: super::ParamError) -> u16 {
        match e {
            super::ParamError::UnknownMessage(_) => UNKNOWN_MESSAGE_TYPE,
            super::ParamError::Missing(_) => MISSING_PARAMETER,
            super::ParamError::BadLength(_) => INCONSISTENT_LENGTH,
            super::ParamError::BadValue(_) => INVALID_VALUE,
        }
    }
}

/// `data_type` of a data stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    /// EMMs (0x00).
    Emm,
    /// Private data (0x01).
    Private,
}

impl DataType {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0x00 => Some(Self::Emm),
            0x01 => Some(Self::Private),
            _ => None,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Emm => 0x00,
            Self::Private => 0x01,
        }
    }
}

/// A typed EMMG/PDG <=> MUX message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs)] // The fields are the parameters of the message.
pub enum EmmgMsg {
    /// `channel_setup` (EMMG -> MUX).
    ChannelSetup {
        client_id: u32,
        channel_id: u16,
        ts_packets: bool,
    },
    /// `channel_test` (both ways).
    ChannelTest { client_id: u32, channel_id: u16 },
    /// `channel_status` (both ways).
    ChannelStatus {
        client_id: u32,
        channel_id: u16,
        ts_packets: bool,
    },
    /// `channel_close` (EMMG -> MUX).
    ChannelClose { client_id: u32, channel_id: u16 },
    /// `channel_error` (both ways).
    ChannelError {
        client_id: u32,
        channel_id: u16,
        status: Vec<u16>,
        info: Vec<Opaque>,
    },
    /// `stream_setup` (EMMG -> MUX).
    StreamSetup {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
        data_id: Option<u16>,
        data_type: DataType,
    },
    /// `stream_test` (both ways).
    StreamTest {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
    },
    /// `stream_status` (both ways).
    StreamStatus {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
        data_id: Option<u16>,
        data_type: DataType,
    },
    /// `stream_close_request` (EMMG -> MUX).
    StreamCloseRequest {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
    },
    /// `stream_close_response` (MUX -> EMMG).
    StreamCloseResponse {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
    },
    /// `stream_error` (both ways).
    StreamError {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
        status: Vec<u16>,
        info: Vec<Opaque>,
    },
    /// `stream_BW_request` (EMMG -> MUX).
    StreamBwRequest {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
        bandwidth: Option<u16>,
    },
    /// `stream_BW_allocation` (MUX -> EMMG).
    StreamBwAllocation {
        client_id: u32,
        channel_id: u16,
        stream_id: u16,
        bandwidth: Option<u16>,
    },
    /// `data_provision` (EMMG -> MUX); `channel_id` is optional on TCP in old versions.
    DataProvision {
        client_id: u32,
        channel_id: Option<u16>,
        stream_id: u16,
        data_id: Option<u16>,
        datagrams: Vec<Opaque>,
    },
}

fn statuses(m: &Message) -> Result<Vec<u16>, ParamError> {
    let all: Result<Vec<u16>, ParamError> = m
        .all(param::ERROR_STATUS)
        .map(|v| {
            <[u8; 2]>::try_from(v)
                .map(u16::from_be_bytes)
                .map_err(|_| ParamError::BadLength(param::ERROR_STATUS))
        })
        .collect();
    let all = all?;
    if all.is_empty() {
        return Err(ParamError::Missing(param::ERROR_STATUS));
    }
    Ok(all)
}

fn flag(m: &Message) -> Result<bool, ParamError> {
    match m.u8_of(param::SECTION_TSPKT_FLAG)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ParamError::BadValue(param::SECTION_TSPKT_FLAG)),
    }
}

fn data_type(m: &Message) -> Result<DataType, ParamError> {
    DataType::from_u8(m.u8_of(param::DATA_TYPE)?).ok_or(ParamError::BadValue(param::DATA_TYPE))
}

impl EmmgMsg {
    /// The `message_type`.
    #[must_use]
    pub fn kind(&self) -> u16 {
        match self {
            Self::ChannelSetup { .. } => msg::CHANNEL_SETUP,
            Self::ChannelTest { .. } => msg::CHANNEL_TEST,
            Self::ChannelStatus { .. } => msg::CHANNEL_STATUS,
            Self::ChannelClose { .. } => msg::CHANNEL_CLOSE,
            Self::ChannelError { .. } => msg::CHANNEL_ERROR,
            Self::StreamSetup { .. } => msg::STREAM_SETUP,
            Self::StreamTest { .. } => msg::STREAM_TEST,
            Self::StreamStatus { .. } => msg::STREAM_STATUS,
            Self::StreamCloseRequest { .. } => msg::STREAM_CLOSE_REQUEST,
            Self::StreamCloseResponse { .. } => msg::STREAM_CLOSE_RESPONSE,
            Self::StreamError { .. } => msg::STREAM_ERROR,
            Self::StreamBwRequest { .. } => msg::STREAM_BW_REQUEST,
            Self::StreamBwAllocation { .. } => msg::STREAM_BW_ALLOCATION,
            Self::DataProvision { .. } => msg::DATA_PROVISION,
        }
    }

    /// The `client_id`.
    #[must_use]
    pub fn client_id(&self) -> u32 {
        match self {
            Self::ChannelSetup { client_id, .. }
            | Self::ChannelTest { client_id, .. }
            | Self::ChannelStatus { client_id, .. }
            | Self::ChannelClose { client_id, .. }
            | Self::ChannelError { client_id, .. }
            | Self::StreamSetup { client_id, .. }
            | Self::StreamTest { client_id, .. }
            | Self::StreamStatus { client_id, .. }
            | Self::StreamCloseRequest { client_id, .. }
            | Self::StreamCloseResponse { client_id, .. }
            | Self::StreamError { client_id, .. }
            | Self::StreamBwRequest { client_id, .. }
            | Self::StreamBwAllocation { client_id, .. }
            | Self::DataProvision { client_id, .. } => *client_id,
        }
    }

    /// The generic message for protocol `version`.
    #[must_use]
    pub fn to_message(&self, version: u8) -> Message {
        use param as p;
        let mut m = Message::new(version, self.kind());
        m.push_u32(p::CLIENT_ID, self.client_id());
        let errors = |m: &mut Message, status: &[u16], info: &[Opaque]| {
            for s in status {
                m.push_u16(p::ERROR_STATUS, *s);
            }
            for i in info {
                m.push(p::ERROR_INFORMATION, i.0.clone());
            }
        };
        match self {
            Self::ChannelSetup {
                channel_id,
                ts_packets,
                ..
            }
            | Self::ChannelStatus {
                channel_id,
                ts_packets,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                m.push_u8(p::SECTION_TSPKT_FLAG, u8::from(*ts_packets));
            }
            Self::ChannelTest { channel_id, .. } | Self::ChannelClose { channel_id, .. } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
            }
            Self::ChannelError {
                channel_id,
                status,
                info,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                errors(&mut m, status, info);
            }
            Self::StreamSetup {
                channel_id,
                stream_id,
                data_id,
                data_type,
                ..
            }
            | Self::StreamStatus {
                channel_id,
                stream_id,
                data_id,
                data_type,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                m.push_u16(p::DATA_STREAM_ID, *stream_id);
                if let Some(d) = data_id {
                    m.push_u16(p::DATA_ID, *d);
                }
                m.push_u8(p::DATA_TYPE, data_type.to_u8());
            }
            Self::StreamTest {
                channel_id,
                stream_id,
                ..
            }
            | Self::StreamCloseRequest {
                channel_id,
                stream_id,
                ..
            }
            | Self::StreamCloseResponse {
                channel_id,
                stream_id,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                m.push_u16(p::DATA_STREAM_ID, *stream_id);
            }
            Self::StreamError {
                channel_id,
                stream_id,
                status,
                info,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                m.push_u16(p::DATA_STREAM_ID, *stream_id);
                errors(&mut m, status, info);
            }
            Self::StreamBwRequest {
                channel_id,
                stream_id,
                bandwidth,
                ..
            }
            | Self::StreamBwAllocation {
                channel_id,
                stream_id,
                bandwidth,
                ..
            } => {
                m.push_u16(p::DATA_CHANNEL_ID, *channel_id);
                m.push_u16(p::DATA_STREAM_ID, *stream_id);
                if let Some(b) = bandwidth {
                    m.push_u16(p::BANDWIDTH, *b);
                }
            }
            Self::DataProvision {
                channel_id,
                stream_id,
                data_id,
                datagrams,
                ..
            } => {
                if let Some(c) = channel_id {
                    m.push_u16(p::DATA_CHANNEL_ID, *c);
                }
                m.push_u16(p::DATA_STREAM_ID, *stream_id);
                if let Some(d) = data_id {
                    m.push_u16(p::DATA_ID, *d);
                }
                for d in datagrams {
                    m.push(p::DATAGRAM, d.0.clone());
                }
            }
        }
        m
    }

    /// Reads a typed message (unknown parameters are skipped).
    pub fn from_message(m: &Message) -> Result<Self, ParamError> {
        use param as p;
        let client_id = m.u32_of(p::CLIENT_ID)?;
        let ch = || m.u16_of(p::DATA_CHANNEL_ID);
        let st = || m.u16_of(p::DATA_STREAM_ID);
        Ok(match m.kind {
            msg::CHANNEL_SETUP => Self::ChannelSetup {
                client_id,
                channel_id: ch()?,
                ts_packets: flag(m)?,
            },
            msg::CHANNEL_TEST => Self::ChannelTest {
                client_id,
                channel_id: ch()?,
            },
            msg::CHANNEL_STATUS => Self::ChannelStatus {
                client_id,
                channel_id: ch()?,
                ts_packets: flag(m)?,
            },
            msg::CHANNEL_CLOSE => Self::ChannelClose {
                client_id,
                channel_id: ch()?,
            },
            msg::CHANNEL_ERROR => Self::ChannelError {
                client_id,
                channel_id: ch()?,
                status: statuses(m)?,
                info: m
                    .all(p::ERROR_INFORMATION)
                    .map(|v| Opaque(v.to_vec()))
                    .collect(),
            },
            msg::STREAM_SETUP => Self::StreamSetup {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
                data_id: m.opt_u16(p::DATA_ID)?,
                data_type: data_type(m)?,
            },
            msg::STREAM_TEST => Self::StreamTest {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_STATUS => Self::StreamStatus {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
                data_id: m.opt_u16(p::DATA_ID)?,
                data_type: data_type(m)?,
            },
            msg::STREAM_CLOSE_REQUEST => Self::StreamCloseRequest {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_CLOSE_RESPONSE => Self::StreamCloseResponse {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_ERROR => Self::StreamError {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
                status: statuses(m)?,
                info: m
                    .all(p::ERROR_INFORMATION)
                    .map(|v| Opaque(v.to_vec()))
                    .collect(),
            },
            msg::STREAM_BW_REQUEST => Self::StreamBwRequest {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
                bandwidth: m.opt_u16(p::BANDWIDTH)?,
            },
            msg::STREAM_BW_ALLOCATION => Self::StreamBwAllocation {
                client_id,
                channel_id: ch()?,
                stream_id: st()?,
                bandwidth: m.opt_u16(p::BANDWIDTH)?,
            },
            msg::DATA_PROVISION => {
                let datagrams: Vec<Opaque> =
                    m.all(p::DATAGRAM).map(|v| Opaque(v.to_vec())).collect();
                if datagrams.is_empty() {
                    return Err(ParamError::Missing(p::DATAGRAM));
                }
                Self::DataProvision {
                    client_id,
                    channel_id: m.opt_u16(p::DATA_CHANNEL_ID)?,
                    stream_id: st()?,
                    data_id: m.opt_u16(p::DATA_ID)?,
                    datagrams,
                }
            }
            other => return Err(ParamError::UnknownMessage(other)),
        })
    }
}

/// Lowest and highest accepted protocol version.
pub const VERSIONS: std::ops::RangeInclusive<u8> = 1..=5;

/// What [`EmmgSession`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmmgEvent {
    /// A channel opened for `client_id`.
    ChannelOpen {
        /// `client_id`.
        client_id: u32,
        /// `data_channel_id`.
        channel_id: u16,
        /// Datagrams are TS packets (`true`) or sections.
        ts_packets: bool,
    },
    /// Data arrived on a stream.
    Data {
        /// `data_type` of the stream.
        data_type: DataType,
        /// Datagrams are TS packets (`true`) or sections.
        ts_packets: bool,
        /// The datagrams.
        datagrams: Vec<Opaque>,
    },
    /// The channel closed; the connection ends.
    Closed,
}

#[derive(Debug, Clone, Copy)]
struct Stream {
    data_type: DataType,
    data_id: Option<u16>,
    /// Bandwidth granted by `stream_BW_allocation`, kbit/s.
    granted: Option<u16>,
}

/// The MUX side of one EMMG connection, without I/O.
#[derive(Debug)]
pub struct EmmgSession {
    /// Highest bandwidth granted per stream, kbit/s.
    max_kbps: u16,
    /// Version of the client, once known.
    version: u8,
    channel: Option<(u32, u16, bool)>,
    streams: BTreeMap<u16, Stream>,
    out: Vec<Message>,
}

impl EmmgSession {
    /// A session granting at most `max_kbps` per stream.
    #[must_use]
    pub fn new(max_kbps: u32) -> Self {
        Self {
            max_kbps: u16::try_from(max_kbps).unwrap_or(u16::MAX),
            version: 2,
            channel: None,
            streams: BTreeMap::new(),
            out: Vec::new(),
        }
    }

    /// The open channel: `(client_id, data_channel_id, ts_packets)`.
    #[must_use]
    pub fn channel(&self) -> Option<(u32, u16, bool)> {
        self.channel
    }

    /// Open streams.
    #[must_use]
    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    /// Bandwidth granted to the open streams, kbit/s (streams that never asked count with
    /// nothing).
    #[must_use]
    pub fn granted_kbps(&self) -> u32 {
        self.streams
            .values()
            .filter_map(|s| s.granted)
            .map(u32::from)
            .sum()
    }

    /// The `data_type` of open stream `id`.
    #[must_use]
    pub fn stream_type(&self, id: u16) -> Option<DataType> {
        self.streams.get(&id).map(|s| s.data_type)
    }

    /// Messages to send, in order.
    pub fn take_outgoing(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.out)
    }

    fn send(&mut self, m: &EmmgMsg) {
        self.out.push(m.to_message(self.version));
    }

    fn channel_error(&mut self, client_id: u32, channel_id: u16, code: u16) {
        let m = EmmgMsg::ChannelError {
            client_id,
            channel_id,
            status: vec![code],
            info: Vec::new(),
        };
        self.send(&m);
    }

    fn stream_error(&mut self, client_id: u32, channel_id: u16, stream_id: u16, code: u16) {
        let m = EmmgMsg::StreamError {
            client_id,
            channel_id,
            stream_id,
            status: vec![code],
            info: Vec::new(),
        };
        self.send(&m);
    }

    /// Handles one message. `client_in_use` tells whether another connection already has a
    /// channel for a `client_id` (one channel per `client_id`).
    pub fn on_message(
        &mut self,
        m: &Message,
        client_in_use: impl Fn(u32) -> bool,
    ) -> Vec<EmmgEvent> {
        if !VERSIONS.contains(&m.version) {
            let client = m
                .get(param::CLIENT_ID)
                .and_then(|v| <[u8; 4]>::try_from(v).ok())
                .map_or(0, u32::from_be_bytes);
            self.channel_error(client, 0, status::UNSUPPORTED_VERSION);
            return Vec::new();
        }
        self.version = m.version;
        let typed = match EmmgMsg::from_message(m) {
            Ok(t) => t,
            Err(e) => {
                let (client, ch) = self.channel.map_or((0, 0), |(c, ch, _)| (c, ch));
                self.channel_error(client, ch, status::of(e));
                return Vec::new();
            }
        };
        if let EmmgMsg::ChannelSetup {
            client_id,
            channel_id,
            ts_packets,
        } = typed
        {
            if self.channel.is_some() {
                self.channel_error(client_id, channel_id, status::TOO_MANY_CHANNELS);
                return Vec::new();
            }
            if client_in_use(client_id) {
                self.channel_error(client_id, channel_id, status::CLIENT_ID_IN_USE);
                return Vec::new();
            }
            self.channel = Some((client_id, channel_id, ts_packets));
            self.send(&EmmgMsg::ChannelStatus {
                client_id,
                channel_id,
                ts_packets,
            });
            return vec![EmmgEvent::ChannelOpen {
                client_id,
                channel_id,
                ts_packets,
            }];
        }
        let Some((client, channel, ts_packets)) = self.channel else {
            self.channel_error(typed.client_id(), 0, status::UNKNOWN_CHANNEL_ID);
            return Vec::new();
        };
        if typed.client_id() != client {
            self.channel_error(typed.client_id(), channel, status::UNKNOWN_CLIENT_ID);
            return Vec::new();
        }
        let ch_ok = |c: u16| c == channel;
        match typed {
            EmmgMsg::ChannelSetup { .. } => Vec::new(),
            EmmgMsg::ChannelTest { channel_id, .. } => {
                if ch_ok(channel_id) {
                    self.send(&EmmgMsg::ChannelStatus {
                        client_id: client,
                        channel_id,
                        ts_packets,
                    });
                } else {
                    self.channel_error(client, channel_id, status::UNKNOWN_CHANNEL_ID);
                }
                Vec::new()
            }
            EmmgMsg::ChannelClose { .. } => {
                self.channel = None;
                self.streams.clear();
                vec![EmmgEvent::Closed]
            }
            EmmgMsg::ChannelError { .. } | EmmgMsg::StreamError { .. } => Vec::new(),
            EmmgMsg::StreamSetup {
                channel_id,
                stream_id,
                data_id,
                data_type,
                ..
            } => {
                if !ch_ok(channel_id) {
                    self.channel_error(client, channel_id, status::UNKNOWN_CHANNEL_ID);
                } else if let std::collections::btree_map::Entry::Vacant(e) =
                    self.streams.entry(stream_id)
                {
                    e.insert(Stream {
                        data_type,
                        data_id,
                        granted: None,
                    });
                    self.send(&EmmgMsg::StreamStatus {
                        client_id: client,
                        channel_id,
                        stream_id,
                        data_id,
                        data_type,
                    });
                } else {
                    self.stream_error(client, channel_id, stream_id, status::STREAM_ID_IN_USE);
                }
                Vec::new()
            }
            EmmgMsg::StreamTest {
                channel_id,
                stream_id,
                ..
            } => {
                match self.streams.get(&stream_id).copied() {
                    Some(s) if ch_ok(channel_id) => self.send(&EmmgMsg::StreamStatus {
                        client_id: client,
                        channel_id,
                        stream_id,
                        data_id: s.data_id,
                        data_type: s.data_type,
                    }),
                    _ => {
                        self.stream_error(client, channel_id, stream_id, status::UNKNOWN_STREAM_ID);
                    }
                }
                Vec::new()
            }
            EmmgMsg::StreamCloseRequest {
                channel_id,
                stream_id,
                ..
            } => {
                if self.streams.remove(&stream_id).is_some() {
                    self.send(&EmmgMsg::StreamCloseResponse {
                        client_id: client,
                        channel_id,
                        stream_id,
                    });
                } else {
                    self.stream_error(client, channel_id, stream_id, status::UNKNOWN_STREAM_ID);
                }
                Vec::new()
            }
            EmmgMsg::StreamBwRequest {
                channel_id,
                stream_id,
                bandwidth,
                ..
            } => {
                if let Some(s) = self.streams.get_mut(&stream_id) {
                    let granted = bandwidth.map_or(self.max_kbps, |b| b.min(self.max_kbps));
                    s.granted = Some(granted);
                    self.send(&EmmgMsg::StreamBwAllocation {
                        client_id: client,
                        channel_id,
                        stream_id,
                        bandwidth: Some(granted),
                    });
                } else {
                    self.stream_error(client, channel_id, stream_id, status::UNKNOWN_STREAM_ID);
                }
                Vec::new()
            }
            EmmgMsg::DataProvision {
                channel_id,
                stream_id,
                datagrams,
                ..
            } => {
                let channel_id = channel_id.unwrap_or(channel);
                match self.streams.get(&stream_id).copied() {
                    Some(s) if ch_ok(channel_id) => vec![EmmgEvent::Data {
                        data_type: s.data_type,
                        ts_packets,
                        datagrams,
                    }],
                    _ => {
                        self.stream_error(client, channel_id, stream_id, status::UNKNOWN_STREAM_ID);
                        Vec::new()
                    }
                }
            }
            EmmgMsg::ChannelStatus { .. }
            | EmmgMsg::StreamStatus { .. }
            | EmmgMsg::StreamCloseResponse { .. }
            | EmmgMsg::StreamBwAllocation { .. } => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_message() -> Vec<EmmgMsg> {
        let (c, ch, st) = (0x7F01_0001, 1, 2);
        vec![
            EmmgMsg::ChannelSetup {
                client_id: c,
                channel_id: ch,
                ts_packets: false,
            },
            EmmgMsg::ChannelTest {
                client_id: c,
                channel_id: ch,
            },
            EmmgMsg::ChannelStatus {
                client_id: c,
                channel_id: ch,
                ts_packets: true,
            },
            EmmgMsg::ChannelClose {
                client_id: c,
                channel_id: ch,
            },
            EmmgMsg::ChannelError {
                client_id: c,
                channel_id: ch,
                status: vec![status::UNKNOWN_CLIENT_ID],
                info: vec![Opaque(vec![1])],
            },
            EmmgMsg::StreamSetup {
                client_id: c,
                channel_id: ch,
                stream_id: st,
                data_id: Some(5),
                data_type: DataType::Emm,
            },
            EmmgMsg::StreamTest {
                client_id: c,
                channel_id: ch,
                stream_id: st,
            },
            EmmgMsg::StreamStatus {
                client_id: c,
                channel_id: ch,
                stream_id: st,
                data_id: None,
                data_type: DataType::Private,
            },
            EmmgMsg::StreamCloseRequest {
                client_id: c,
                channel_id: ch,
                stream_id: st,
            },
            EmmgMsg::StreamCloseResponse {
                client_id: c,
                channel_id: ch,
                stream_id: st,
            },
            EmmgMsg::StreamError {
                client_id: c,
                channel_id: ch,
                stream_id: st,
                status: vec![status::EXCEEDED_BANDWIDTH],
                info: Vec::new(),
            },
            EmmgMsg::StreamBwRequest {
                client_id: c,
                channel_id: ch,
                stream_id: st,
                bandwidth: Some(500),
            },
            EmmgMsg::StreamBwAllocation {
                client_id: c,
                channel_id: ch,
                stream_id: st,
                bandwidth: None,
            },
            EmmgMsg::DataProvision {
                client_id: c,
                channel_id: Some(ch),
                stream_id: st,
                data_id: Some(5),
                datagrams: vec![Opaque(vec![0x82, 0x70, 0x00]), Opaque(vec![0x83, 0x70, 0])],
            },
        ]
    }

    #[test]
    fn every_message_roundtrips() {
        for version in [2, 3] {
            for m in every_message() {
                let bytes = m.to_message(version).to_bytes().unwrap();
                let (g, _) = Message::decode(&bytes).unwrap().unwrap();
                assert_eq!(EmmgMsg::from_message(&g).unwrap(), m);
            }
        }
    }

    #[test]
    fn session_opens_channel_and_streams_and_delivers_data() {
        let free = |_: u32| false;
        let mut s = EmmgSession::new(100);
        let send = |s: &mut EmmgSession, m: EmmgMsg| s.on_message(&m.to_message(3), free);
        // Nothing before the channel.
        let ev = send(
            &mut s,
            EmmgMsg::StreamTest {
                client_id: 1,
                channel_id: 1,
                stream_id: 1,
            },
        );
        assert!(ev.is_empty());
        assert_eq!(s.take_outgoing()[0].kind, msg::CHANNEL_ERROR);

        let ev = send(
            &mut s,
            EmmgMsg::ChannelSetup {
                client_id: 1,
                channel_id: 7,
                ts_packets: false,
            },
        );
        assert_eq!(
            ev,
            vec![EmmgEvent::ChannelOpen {
                client_id: 1,
                channel_id: 7,
                ts_packets: false
            }]
        );
        let out = s.take_outgoing();
        assert_eq!((out[0].kind, out[0].version), (msg::CHANNEL_STATUS, 3));
        send(
            &mut s,
            EmmgMsg::StreamSetup {
                client_id: 1,
                channel_id: 7,
                stream_id: 3,
                data_id: Some(3),
                data_type: DataType::Emm,
            },
        );
        assert_eq!(s.take_outgoing()[0].kind, msg::STREAM_STATUS);
        send(
            &mut s,
            EmmgMsg::StreamBwRequest {
                client_id: 1,
                channel_id: 7,
                stream_id: 3,
                bandwidth: Some(500),
            },
        );
        let out = s.take_outgoing();
        let granted = EmmgMsg::from_message(&out[0]).unwrap();
        assert!(matches!(
            granted,
            EmmgMsg::StreamBwAllocation {
                bandwidth: Some(100),
                ..
            }
        ));
        let ev = send(
            &mut s,
            EmmgMsg::DataProvision {
                client_id: 1,
                channel_id: Some(7),
                stream_id: 3,
                data_id: Some(3),
                datagrams: vec![Opaque(vec![0x82, 0x70, 0])],
            },
        );
        assert!(matches!(
            &ev[..],
            [EmmgEvent::Data {
                data_type: DataType::Emm,
                ts_packets: false,
                ..
            }]
        ));
        // Unknown stream and wrong client.
        send(
            &mut s,
            EmmgMsg::DataProvision {
                client_id: 1,
                channel_id: Some(7),
                stream_id: 9,
                data_id: None,
                datagrams: vec![Opaque(vec![0])],
            },
        );
        assert_eq!(s.take_outgoing()[0].kind, msg::STREAM_ERROR);
        send(
            &mut s,
            EmmgMsg::ChannelTest {
                client_id: 2,
                channel_id: 7,
            },
        );
        assert_eq!(s.take_outgoing()[0].kind, msg::CHANNEL_ERROR);
        // Unknown message type and unsupported version.
        s.on_message(
            &Message::new(3, 0x0999).with(param::CLIENT_ID, 1u32.to_be_bytes()),
            free,
        );
        let e = EmmgMsg::from_message(&s.take_outgoing()[0]).unwrap();
        assert!(
            matches!(e, EmmgMsg::ChannelError { ref status, .. } if status == &[status::UNKNOWN_MESSAGE_TYPE])
        );
        s.on_message(&Message::new(9, msg::CHANNEL_TEST), free);
        let e = EmmgMsg::from_message(&s.take_outgoing()[0]).unwrap();
        assert!(
            matches!(e, EmmgMsg::ChannelError { ref status, .. } if status == &[status::UNSUPPORTED_VERSION])
        );
        // Close.
        let ev = send(
            &mut s,
            EmmgMsg::ChannelClose {
                client_id: 1,
                channel_id: 7,
            },
        );
        assert_eq!(ev, vec![EmmgEvent::Closed]);
    }

    #[test]
    fn one_channel_per_client_id() {
        let mut s = EmmgSession::new(100);
        let ev = s.on_message(
            &EmmgMsg::ChannelSetup {
                client_id: 1,
                channel_id: 7,
                ts_packets: false,
            }
            .to_message(2),
            |c| c == 1,
        );
        assert!(ev.is_empty());
        let e = EmmgMsg::from_message(&s.take_outgoing()[0]).unwrap();
        assert!(
            matches!(e, EmmgMsg::ChannelError { ref status, .. } if status == &[status::CLIENT_ID_IN_USE])
        );
    }
}
