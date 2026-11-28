//! The ECMG <=> SCS interface of ETSI TS 103 197 (protocol versions 2 and 3): typed messages
//! and the sans-IO client side ([`EcmgSession`]) of one channel with its streams.
//!
//! gammity is the SCS: it opens one channel per `cas[]` entry and one stream per scrambled
//! service, sends `CW_provision` and receives `ECM_response`. The session never does I/O; the
//! tokio layer ([`super::EcmgClient`]) feeds it decoded messages and the clock, and sends what
//! it queues.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use tokio::time::Instant;

use super::tlv::{Message, ParamError, Params};

/// Message types.
pub mod msg {
    /// `channel_setup`.
    pub const CHANNEL_SETUP: u16 = 0x0001;
    /// `channel_test`.
    pub const CHANNEL_TEST: u16 = 0x0002;
    /// `channel_status`.
    pub const CHANNEL_STATUS: u16 = 0x0003;
    /// `channel_close`.
    pub const CHANNEL_CLOSE: u16 = 0x0004;
    /// `channel_error`.
    pub const CHANNEL_ERROR: u16 = 0x0005;
    /// `stream_setup`.
    pub const STREAM_SETUP: u16 = 0x0101;
    /// `stream_test`.
    pub const STREAM_TEST: u16 = 0x0102;
    /// `stream_status`.
    pub const STREAM_STATUS: u16 = 0x0103;
    /// `stream_close_request`.
    pub const STREAM_CLOSE_REQUEST: u16 = 0x0104;
    /// `stream_close_response`.
    pub const STREAM_CLOSE_RESPONSE: u16 = 0x0105;
    /// `stream_error`.
    pub const STREAM_ERROR: u16 = 0x0106;
    /// `CW_provision`.
    pub const CW_PROVISION: u16 = 0x0201;
    /// `ECM_response`.
    pub const ECM_RESPONSE: u16 = 0x0202;
}

/// Parameter types.
pub mod param {
    /// `Super_CAS_id` (4 bytes).
    pub const SUPER_CAS_ID: u16 = 0x0001;
    /// `section_TSpkt_flag` (1).
    pub const SECTION_TSPKT_FLAG: u16 = 0x0002;
    /// `delay_start` (2, signed, ms).
    pub const DELAY_START: u16 = 0x0003;
    /// `delay_stop` (2, signed, ms).
    pub const DELAY_STOP: u16 = 0x0004;
    /// `transition_delay_start` (2, signed, ms).
    pub const TRANSITION_DELAY_START: u16 = 0x0005;
    /// `transition_delay_stop` (2, signed, ms).
    pub const TRANSITION_DELAY_STOP: u16 = 0x0006;
    /// `ECM_rep_period` (2, ms).
    pub const ECM_REP_PERIOD: u16 = 0x0007;
    /// `max_streams` (2).
    pub const MAX_STREAMS: u16 = 0x0008;
    /// `min_CP_duration` (2, units of 100 ms).
    pub const MIN_CP_DURATION: u16 = 0x0009;
    /// `lead_CW` (1).
    pub const LEAD_CW: u16 = 0x000A;
    /// `CW_per_msg` (1).
    pub const CW_PER_MSG: u16 = 0x000B;
    /// `max_comp_time` (2, ms).
    pub const MAX_COMP_TIME: u16 = 0x000C;
    /// `access_criteria` (variable).
    pub const ACCESS_CRITERIA: u16 = 0x000D;
    /// `ECM_channel_id` (2).
    pub const ECM_CHANNEL_ID: u16 = 0x000E;
    /// `ECM_stream_id` (2).
    pub const ECM_STREAM_ID: u16 = 0x000F;
    /// `nominal_CP_duration` (2, units of 100 ms).
    pub const NOMINAL_CP_DURATION: u16 = 0x0010;
    /// `access_criteria_transfer_mode` (1).
    pub const ACCESS_CRITERIA_TRANSFER_MODE: u16 = 0x0011;
    /// `CP_number` (2).
    pub const CP_NUMBER: u16 = 0x0012;
    /// `CP_duration` (2, units of 100 ms).
    pub const CP_DURATION: u16 = 0x0013;
    /// `CP_CW_combination` (`CP_number` + control word).
    pub const CP_CW_COMBINATION: u16 = 0x0014;
    /// `ECM_datagram` (variable).
    pub const ECM_DATAGRAM: u16 = 0x0015;
    /// `AC_delay_start` (2, signed, ms).
    pub const AC_DELAY_START: u16 = 0x0016;
    /// `AC_delay_stop` (2, signed, ms).
    pub const AC_DELAY_STOP: u16 = 0x0017;
    /// `CW_encryption` (variable).
    pub const CW_ENCRYPTION: u16 = 0x0018;
    /// `ECM_id` (2, mandatory in `stream_setup` from protocol version 2 on).
    pub const ECM_ID: u16 = 0x0019;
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
    /// Unknown `Super_CAS_id` value.
    pub const UNKNOWN_SUPER_CAS_ID: u16 = 0x0005;
    /// Unknown `ECM_channel_id` value.
    pub const UNKNOWN_CHANNEL_ID: u16 = 0x0006;
    /// Unknown `ECM_stream_id` value.
    pub const UNKNOWN_STREAM_ID: u16 = 0x0007;
    /// Too many channels on this ECMG.
    pub const TOO_MANY_CHANNELS: u16 = 0x0008;
    /// Too many ECM streams on this channel.
    pub const TOO_MANY_STREAMS_ON_CHANNEL: u16 = 0x0009;
    /// Too many ECM streams on this ECMG.
    pub const TOO_MANY_STREAMS: u16 = 0x000A;
    /// Not enough control words to compute the ECM.
    pub const NOT_ENOUGH_CW: u16 = 0x000B;
    /// ECMG out of storage capacity.
    pub const OUT_OF_STORAGE: u16 = 0x000C;
    /// ECMG out of computational resources.
    pub const OUT_OF_COMPUTE: u16 = 0x000D;
    /// Unknown `parameter_type` value.
    pub const UNKNOWN_PARAMETER: u16 = 0x000E;
    /// Inconsistent length for a DVB parameter.
    pub const INCONSISTENT_LENGTH: u16 = 0x000F;
    /// Missing mandatory DVB parameter.
    pub const MISSING_PARAMETER: u16 = 0x0010;
    /// Invalid value for a DVB parameter.
    pub const INVALID_VALUE: u16 = 0x0011;
    /// Unknown `ECM_id` value.
    pub const UNKNOWN_ECM_ID: u16 = 0x0012;
    /// `ECM_channel_id` value already in use.
    pub const CHANNEL_ID_IN_USE: u16 = 0x0013;
    /// `ECM_stream_id` value already in use.
    pub const STREAM_ID_IN_USE: u16 = 0x0014;
    /// `ECM_id` value already in use.
    pub const ECM_ID_IN_USE: u16 = 0x0015;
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

/// Bytes that are never printed (control words, ECMs, access criteria).
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Opaque(pub Vec<u8>);

impl fmt::Debug for Opaque {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

impl Drop for Opaque {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(self.0.as_mut_slice());
    }
}

/// What an ECMG says about a channel (`channel_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelStatus {
    /// `ECM_channel_id`.
    pub channel_id: u16,
    /// ECMs come as TS packets (`true`) or as sections.
    pub ts_packets: bool,
    /// `AC_delay_start` (ms).
    pub ac_delay_start: Option<i16>,
    /// `AC_delay_stop` (ms).
    pub ac_delay_stop: Option<i16>,
    /// `delay_start`: when the ECM of a crypto period goes on air, relative to its start (ms).
    pub delay_start: i16,
    /// `delay_stop` (ms).
    pub delay_stop: i16,
    /// `transition_delay_start` (ms).
    pub transition_delay_start: Option<i16>,
    /// `transition_delay_stop` (ms).
    pub transition_delay_stop: Option<i16>,
    /// `ECM_rep_period` (ms).
    pub ecm_rep_period: u16,
    /// `max_streams`.
    pub max_streams: u16,
    /// `min_CP_duration` (units of 100 ms).
    pub min_cp_duration: u16,
    /// `lead_CW`.
    pub lead_cw: u8,
    /// `CW_per_msg`.
    pub cw_per_msg: u8,
    /// `max_comp_time` (ms).
    pub max_comp_time: u16,
}

impl ChannelStatus {
    /// The shortest crypto period the ECMG accepts.
    #[must_use]
    pub fn min_cp(&self) -> Duration {
        Duration::from_millis(u64::from(self.min_cp_duration) * 100)
    }
}

/// One control word for one crypto period.
#[derive(Clone, PartialEq, Eq)]
pub struct CpCw {
    /// `CP_number`.
    pub cp: u16,
    /// The control word.
    pub cw: [u8; 8],
}

impl fmt::Debug for CpCw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CpCw({}, <redacted>)", self.cp)
    }
}

impl Drop for CpCw {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.cw);
    }
}

/// A typed ECMG <=> SCS message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs)] // The fields are the parameters named in the variant docs.
pub enum EcmgMsg {
    /// `channel_setup` (SCS -> ECMG).
    ChannelSetup { channel_id: u16, super_cas_id: u32 },
    /// `channel_test` (both ways).
    ChannelTest { channel_id: u16 },
    /// `channel_status` (ECMG -> SCS).
    ChannelStatus(ChannelStatus),
    /// `channel_close` (SCS -> ECMG).
    ChannelClose { channel_id: u16 },
    /// `channel_error` (both ways).
    ChannelError {
        channel_id: u16,
        status: Vec<u16>,
        info: Vec<Opaque>,
    },
    /// `stream_setup` (SCS -> ECMG); `ecm_id` is mandatory in versions 2 and 3.
    StreamSetup {
        channel_id: u16,
        stream_id: u16,
        ecm_id: Option<u16>,
        nominal_cp_duration: u16,
    },
    /// `stream_test` (both ways).
    StreamTest { channel_id: u16, stream_id: u16 },
    /// `stream_status` (ECMG -> SCS).
    StreamStatus {
        channel_id: u16,
        stream_id: u16,
        ecm_id: Option<u16>,
        access_criteria_transfer_mode: bool,
    },
    /// `stream_close_request` (SCS -> ECMG).
    StreamCloseRequest { channel_id: u16, stream_id: u16 },
    /// `stream_close_response` (ECMG -> SCS).
    StreamCloseResponse { channel_id: u16, stream_id: u16 },
    /// `stream_error` (both ways).
    StreamError {
        channel_id: u16,
        stream_id: u16,
        status: Vec<u16>,
        info: Vec<Opaque>,
    },
    /// `CW_provision` (SCS -> ECMG).
    CwProvision {
        channel_id: u16,
        stream_id: u16,
        cp_number: u16,
        cw_encryption: Option<Opaque>,
        cws: Vec<CpCw>,
        cp_duration: Option<u16>,
        access_criteria: Option<Opaque>,
    },
    /// `ECM_response` (ECMG -> SCS).
    EcmResponse {
        channel_id: u16,
        stream_id: u16,
        cp_number: u16,
        datagram: Opaque,
    },
}

fn i16_of(m: &Message, kind: u16) -> Result<i16, ParamError> {
    m.u16_of(kind).map(|v| v as i16)
}

fn opt_i16(m: &Message, kind: u16) -> Result<Option<i16>, ParamError> {
    m.opt_u16(kind).map(|v| v.map(|v| v as i16))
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

fn infos(m: &Message) -> Vec<Opaque> {
    m.all(param::ERROR_INFORMATION)
        .map(|v| Opaque(v.to_vec()))
        .collect()
}

impl EcmgMsg {
    /// The `message_type`.
    #[must_use]
    pub fn kind(&self) -> u16 {
        match self {
            Self::ChannelSetup { .. } => msg::CHANNEL_SETUP,
            Self::ChannelTest { .. } => msg::CHANNEL_TEST,
            Self::ChannelStatus(_) => msg::CHANNEL_STATUS,
            Self::ChannelClose { .. } => msg::CHANNEL_CLOSE,
            Self::ChannelError { .. } => msg::CHANNEL_ERROR,
            Self::StreamSetup { .. } => msg::STREAM_SETUP,
            Self::StreamTest { .. } => msg::STREAM_TEST,
            Self::StreamStatus { .. } => msg::STREAM_STATUS,
            Self::StreamCloseRequest { .. } => msg::STREAM_CLOSE_REQUEST,
            Self::StreamCloseResponse { .. } => msg::STREAM_CLOSE_RESPONSE,
            Self::StreamError { .. } => msg::STREAM_ERROR,
            Self::CwProvision { .. } => msg::CW_PROVISION,
            Self::EcmResponse { .. } => msg::ECM_RESPONSE,
        }
    }

    /// The `ECM_channel_id`.
    #[must_use]
    pub fn channel_id(&self) -> u16 {
        match self {
            Self::ChannelStatus(s) => s.channel_id,
            Self::ChannelSetup { channel_id, .. }
            | Self::ChannelTest { channel_id }
            | Self::ChannelClose { channel_id }
            | Self::ChannelError { channel_id, .. }
            | Self::StreamSetup { channel_id, .. }
            | Self::StreamTest { channel_id, .. }
            | Self::StreamStatus { channel_id, .. }
            | Self::StreamCloseRequest { channel_id, .. }
            | Self::StreamCloseResponse { channel_id, .. }
            | Self::StreamError { channel_id, .. }
            | Self::CwProvision { channel_id, .. }
            | Self::EcmResponse { channel_id, .. } => *channel_id,
        }
    }

    /// The generic message for protocol `version`.
    #[must_use]
    pub fn to_message(&self, version: u8) -> Message {
        use param as p;
        let mut m = Message::new(version, self.kind());
        m.push_u16(p::ECM_CHANNEL_ID, self.channel_id());
        match self {
            Self::ChannelSetup { super_cas_id, .. } => m.push_u32(p::SUPER_CAS_ID, *super_cas_id),
            Self::ChannelTest { .. } | Self::ChannelClose { .. } => {}
            Self::ChannelStatus(s) => {
                m.push_u8(p::SECTION_TSPKT_FLAG, u8::from(s.ts_packets));
                if let Some(v) = s.ac_delay_start {
                    m.push_u16(p::AC_DELAY_START, v as u16);
                }
                if let Some(v) = s.ac_delay_stop {
                    m.push_u16(p::AC_DELAY_STOP, v as u16);
                }
                m.push_u16(p::DELAY_START, s.delay_start as u16);
                m.push_u16(p::DELAY_STOP, s.delay_stop as u16);
                if let Some(v) = s.transition_delay_start {
                    m.push_u16(p::TRANSITION_DELAY_START, v as u16);
                }
                if let Some(v) = s.transition_delay_stop {
                    m.push_u16(p::TRANSITION_DELAY_STOP, v as u16);
                }
                m.push_u16(p::ECM_REP_PERIOD, s.ecm_rep_period);
                m.push_u16(p::MAX_STREAMS, s.max_streams);
                m.push_u16(p::MIN_CP_DURATION, s.min_cp_duration);
                m.push_u8(p::LEAD_CW, s.lead_cw);
                m.push_u8(p::CW_PER_MSG, s.cw_per_msg);
                m.push_u16(p::MAX_COMP_TIME, s.max_comp_time);
            }
            Self::ChannelError { status, info, .. } => {
                for s in status {
                    m.push_u16(p::ERROR_STATUS, *s);
                }
                for i in info {
                    m.push(p::ERROR_INFORMATION, i.0.clone());
                }
            }
            Self::StreamSetup {
                stream_id,
                ecm_id,
                nominal_cp_duration,
                ..
            } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
                if let Some(e) = ecm_id {
                    m.push_u16(p::ECM_ID, *e);
                }
                m.push_u16(p::NOMINAL_CP_DURATION, *nominal_cp_duration);
            }
            Self::StreamTest { stream_id, .. }
            | Self::StreamCloseRequest { stream_id, .. }
            | Self::StreamCloseResponse { stream_id, .. } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
            }
            Self::StreamStatus {
                stream_id,
                ecm_id,
                access_criteria_transfer_mode,
                ..
            } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
                if let Some(e) = ecm_id {
                    m.push_u16(p::ECM_ID, *e);
                }
                m.push_u8(
                    p::ACCESS_CRITERIA_TRANSFER_MODE,
                    u8::from(*access_criteria_transfer_mode),
                );
            }
            Self::StreamError {
                stream_id,
                status,
                info,
                ..
            } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
                for s in status {
                    m.push_u16(p::ERROR_STATUS, *s);
                }
                for i in info {
                    m.push(p::ERROR_INFORMATION, i.0.clone());
                }
            }
            Self::CwProvision {
                stream_id,
                cp_number,
                cw_encryption,
                cws,
                cp_duration,
                access_criteria,
                ..
            } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
                m.push_u16(p::CP_NUMBER, *cp_number);
                if let Some(e) = cw_encryption {
                    m.push(p::CW_ENCRYPTION, e.0.clone());
                }
                for c in cws {
                    let mut v = Vec::with_capacity(10);
                    v.extend_from_slice(&c.cp.to_be_bytes());
                    v.extend_from_slice(&c.cw);
                    m.push(p::CP_CW_COMBINATION, v);
                }
                if let Some(d) = cp_duration {
                    m.push_u16(p::CP_DURATION, *d);
                }
                if let Some(a) = access_criteria {
                    m.push(p::ACCESS_CRITERIA, a.0.clone());
                }
            }
            Self::EcmResponse {
                stream_id,
                cp_number,
                datagram,
                ..
            } => {
                m.push_u16(p::ECM_STREAM_ID, *stream_id);
                m.push_u16(p::CP_NUMBER, *cp_number);
                m.push(p::ECM_DATAGRAM, datagram.0.clone());
            }
        }
        m
    }

    /// Reads a typed message. Unknown parameters are skipped; an unknown message type, a
    /// missing parameter or a parameter of the wrong length is an error with the matching
    /// [`status`].
    pub fn from_message(m: &Message) -> Result<Self, ParamError> {
        use param as p;
        let ch = || m.u16_of(p::ECM_CHANNEL_ID);
        let st = || m.u16_of(p::ECM_STREAM_ID);
        Ok(match m.kind {
            msg::CHANNEL_SETUP => Self::ChannelSetup {
                channel_id: ch()?,
                super_cas_id: m.u32_of(p::SUPER_CAS_ID)?,
            },
            msg::CHANNEL_TEST => Self::ChannelTest { channel_id: ch()? },
            msg::CHANNEL_STATUS => Self::ChannelStatus(ChannelStatus {
                channel_id: ch()?,
                ts_packets: match m.u8_of(p::SECTION_TSPKT_FLAG)? {
                    0 => false,
                    1 => true,
                    _ => return Err(ParamError::BadValue(p::SECTION_TSPKT_FLAG)),
                },
                ac_delay_start: opt_i16(m, p::AC_DELAY_START)?,
                ac_delay_stop: opt_i16(m, p::AC_DELAY_STOP)?,
                delay_start: i16_of(m, p::DELAY_START)?,
                delay_stop: i16_of(m, p::DELAY_STOP)?,
                transition_delay_start: opt_i16(m, p::TRANSITION_DELAY_START)?,
                transition_delay_stop: opt_i16(m, p::TRANSITION_DELAY_STOP)?,
                ecm_rep_period: m.u16_of(p::ECM_REP_PERIOD)?,
                max_streams: m.u16_of(p::MAX_STREAMS)?,
                min_cp_duration: m.u16_of(p::MIN_CP_DURATION)?,
                lead_cw: m.u8_of(p::LEAD_CW)?,
                cw_per_msg: m.u8_of(p::CW_PER_MSG)?,
                max_comp_time: m.u16_of(p::MAX_COMP_TIME)?,
            }),
            msg::CHANNEL_CLOSE => Self::ChannelClose { channel_id: ch()? },
            msg::CHANNEL_ERROR => Self::ChannelError {
                channel_id: ch()?,
                status: statuses(m)?,
                info: infos(m),
            },
            msg::STREAM_SETUP => Self::StreamSetup {
                channel_id: ch()?,
                stream_id: st()?,
                ecm_id: m.opt_u16(p::ECM_ID)?,
                nominal_cp_duration: m.u16_of(p::NOMINAL_CP_DURATION)?,
            },
            msg::STREAM_TEST => Self::StreamTest {
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_STATUS => Self::StreamStatus {
                channel_id: ch()?,
                stream_id: st()?,
                ecm_id: m.opt_u16(p::ECM_ID)?,
                access_criteria_transfer_mode: m.u8_of(p::ACCESS_CRITERIA_TRANSFER_MODE)? != 0,
            },
            msg::STREAM_CLOSE_REQUEST => Self::StreamCloseRequest {
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_CLOSE_RESPONSE => Self::StreamCloseResponse {
                channel_id: ch()?,
                stream_id: st()?,
            },
            msg::STREAM_ERROR => Self::StreamError {
                channel_id: ch()?,
                stream_id: st()?,
                status: statuses(m)?,
                info: infos(m),
            },
            msg::CW_PROVISION => {
                let cws: Result<Vec<CpCw>, ParamError> = m
                    .all(p::CP_CW_COMBINATION)
                    .map(|v| {
                        if v.len() != 10 {
                            return Err(ParamError::BadLength(p::CP_CW_COMBINATION));
                        }
                        let mut cw = [0u8; 8];
                        cw.copy_from_slice(&v[2..10]);
                        Ok(CpCw {
                            cp: u16::from_be_bytes([v[0], v[1]]),
                            cw,
                        })
                    })
                    .collect();
                let cws = cws?;
                if cws.is_empty() {
                    return Err(ParamError::Missing(p::CP_CW_COMBINATION));
                }
                Self::CwProvision {
                    channel_id: ch()?,
                    stream_id: st()?,
                    cp_number: m.u16_of(p::CP_NUMBER)?,
                    cw_encryption: m.get(p::CW_ENCRYPTION).map(|v| Opaque(v.to_vec())),
                    cws,
                    cp_duration: m.opt_u16(p::CP_DURATION)?,
                    access_criteria: m.get(p::ACCESS_CRITERIA).map(|v| Opaque(v.to_vec())),
                }
            }
            msg::ECM_RESPONSE => Self::EcmResponse {
                channel_id: ch()?,
                stream_id: st()?,
                cp_number: m.u16_of(p::CP_NUMBER)?,
                datagram: Opaque(m.bytes_of(p::ECM_DATAGRAM)?),
            },
            other => return Err(ParamError::UnknownMessage(other)),
        })
    }
}

/// State of the channel of an [`EcmgSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelState {
    /// `channel_setup` sent, waiting for `channel_status`.
    SettingUp,
    /// Open with these parameters.
    Open(ChannelStatus),
    /// Closed (by error, by the ECMG or by us); the connection must be dropped.
    Closed,
}

/// State of one ECM stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    /// Waiting for the channel to open.
    Pending,
    /// `stream_setup` sent.
    SettingUp,
    /// Open; `CW_provision` may be sent.
    Open,
    /// `stream_close_request` sent.
    Closing,
}

#[derive(Debug, Clone)]
struct StreamEntry {
    state: StreamState,
    ecm_id: u16,
    nominal_cp: u16,
}

/// What the session reports to its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// The channel opened (or reopened) with these parameters.
    ChannelOpen(ChannelStatus),
    /// A stream is open.
    StreamOpen(u16),
    /// A stream was closed (answer to our request, or after an error).
    StreamClosed(u16),
    /// An ECM for crypto period `cp` of `stream`.
    Ecm {
        /// `ECM_stream_id`.
        stream: u16,
        /// `CP_number`.
        cp: u16,
        /// The ECM datagram (sections or TS packets, see [`ChannelStatus::ts_packets`]).
        datagram: Opaque,
    },
    /// The ECMG reported an error on a stream (it stays open unless the error says otherwise).
    StreamError {
        /// `ECM_stream_id`.
        stream: u16,
        /// The error status values.
        status: Vec<u16>,
    },
    /// The channel failed; the connection must be dropped and set up again.
    Failed(String),
}

/// The SCS side of one ECMG channel and its streams, without I/O.
///
/// Feed it with [`EcmgSession::on_message`] and [`EcmgSession::tick`]; take what it wants to
/// send with [`EcmgSession::take_outgoing`]. A dropped connection is a new session (with the
/// same streams added again).
#[derive(Debug)]
pub struct EcmgSession {
    version: u8,
    channel_id: u16,
    super_cas_id: u32,
    timeout: Duration,
    state: ChannelState,
    streams: BTreeMap<u16, StreamEntry>,
    out: Vec<Message>,
    /// When the last message from the ECMG arrived.
    last_rx: Instant,
    /// When we last sent `channel_test`, if no answer came since.
    test_sent: Option<Instant>,
    /// When `channel_setup` was sent.
    setup_sent: Instant,
}

impl EcmgSession {
    /// A session that opens channel `channel_id` for `super_cas_id`; `channel_setup` is queued.
    #[must_use]
    pub fn new(
        version: u8,
        channel_id: u16,
        super_cas_id: u32,
        timeout: Duration,
        now: Instant,
    ) -> Self {
        let mut s = Self {
            version,
            channel_id,
            super_cas_id,
            timeout,
            state: ChannelState::SettingUp,
            streams: BTreeMap::new(),
            out: Vec::new(),
            last_rx: now,
            test_sent: None,
            setup_sent: now,
        };
        s.send(&EcmgMsg::ChannelSetup {
            channel_id,
            super_cas_id,
        });
        s
    }

    fn send(&mut self, m: &EcmgMsg) {
        self.out.push(m.to_message(self.version));
    }

    /// The channel state.
    #[must_use]
    pub fn state(&self) -> ChannelState {
        self.state
    }

    /// The state of stream `id`.
    #[must_use]
    pub fn stream_state(&self, id: u16) -> Option<StreamState> {
        self.streams.get(&id).map(|s| s.state)
    }

    /// Messages to send, in order.
    pub fn take_outgoing(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.out)
    }

    /// Adds stream `id` (with `ECM_id` `ecm_id` in protocol version 3 and a nominal crypto
    /// period in units of 100 ms); set up now or as soon as the channel is open.
    pub fn add_stream(&mut self, id: u16, ecm_id: u16, nominal_cp: u16) {
        self.streams.insert(
            id,
            StreamEntry {
                state: StreamState::Pending,
                ecm_id,
                nominal_cp,
            },
        );
        if matches!(self.state, ChannelState::Open(_)) {
            self.setup_stream(id);
        }
    }

    fn setup_stream(&mut self, id: u16) {
        let Some(e) = self.streams.get_mut(&id) else {
            return;
        };
        e.state = StreamState::SettingUp;
        let m = EcmgMsg::StreamSetup {
            channel_id: self.channel_id,
            stream_id: id,
            ecm_id: Some(e.ecm_id),
            nominal_cp_duration: e.nominal_cp,
        };
        self.send(&m);
    }

    /// Closes stream `id` (`stream_close_request`); it is forgotten on the answer.
    pub fn close_stream(&mut self, id: u16) {
        match self.streams.get_mut(&id) {
            Some(e) if e.state == StreamState::Open || e.state == StreamState::SettingUp => {
                e.state = StreamState::Closing;
                let m = EcmgMsg::StreamCloseRequest {
                    channel_id: self.channel_id,
                    stream_id: id,
                };
                self.send(&m);
            }
            Some(_) => {
                self.streams.remove(&id);
            }
            None => {}
        }
    }

    /// Sends `CW_provision` on an open stream. Returns `false` (and sends nothing) when the
    /// stream is not open.
    pub fn provision(
        &mut self,
        stream: u16,
        cp_number: u16,
        cws: Vec<CpCw>,
        cp_duration: Option<u16>,
        access_criteria: Option<Vec<u8>>,
    ) -> bool {
        if self.stream_state(stream) != Some(StreamState::Open) {
            return false;
        }
        let m = EcmgMsg::CwProvision {
            channel_id: self.channel_id,
            stream_id: stream,
            cp_number,
            cw_encryption: None,
            cws,
            cp_duration,
            access_criteria: access_criteria.map(Opaque),
        };
        self.send(&m);
        true
    }

    /// Closes the channel politely (`channel_close`).
    pub fn close(&mut self) {
        if self.state != ChannelState::Closed {
            let m = EcmgMsg::ChannelClose {
                channel_id: self.channel_id,
            };
            self.send(&m);
            self.state = ChannelState::Closed;
        }
    }

    fn fail(&mut self, why: String) -> Vec<SessionEvent> {
        self.state = ChannelState::Closed;
        vec![SessionEvent::Failed(why)]
    }

    /// Keepalive and timeouts: `channel_test` after `timeout / 2` of silence; the channel fails
    /// when setup or a test is not answered within `timeout`.
    pub fn tick(&mut self, now: Instant) -> Vec<SessionEvent> {
        match self.state {
            ChannelState::Closed => Vec::new(),
            ChannelState::SettingUp => {
                if now.duration_since(self.setup_sent) >= self.timeout {
                    self.fail("no channel_status from the ECMG".to_owned())
                } else {
                    Vec::new()
                }
            }
            ChannelState::Open(_) => {
                if let Some(sent) = self.test_sent {
                    if now.duration_since(sent) >= self.timeout {
                        return self.fail("the ECMG did not answer channel_test".to_owned());
                    }
                } else if now.duration_since(self.last_rx) >= self.timeout / 2 {
                    self.test_sent = Some(now);
                    let m = EcmgMsg::ChannelTest {
                        channel_id: self.channel_id,
                    };
                    self.send(&m);
                }
                Vec::new()
            }
        }
    }

    /// Handles a message from the ECMG.
    pub fn on_message(&mut self, m: &Message, now: Instant) -> Vec<SessionEvent> {
        self.last_rx = now;
        self.test_sent = None;
        if m.version != self.version {
            let status = status::UNSUPPORTED_VERSION;
            self.send_channel_error(status);
            return self.fail(format!(
                "the ECMG speaks protocol version {} instead of {}",
                m.version, self.version
            ));
        }
        let typed = match EcmgMsg::from_message(m) {
            Ok(t) => t,
            Err(e) => {
                self.send_channel_error(status::of(e));
                return Vec::new();
            }
        };
        if typed.channel_id() != self.channel_id {
            self.send_channel_error(status::UNKNOWN_CHANNEL_ID);
            return Vec::new();
        }
        match typed {
            EcmgMsg::ChannelStatus(s) => {
                let first = self.state == ChannelState::SettingUp;
                self.state = ChannelState::Open(s);
                let ev = vec![SessionEvent::ChannelOpen(s)];
                if first {
                    let pending: Vec<u16> = self
                        .streams
                        .iter()
                        .filter(|(_, e)| e.state == StreamState::Pending)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in pending {
                        self.setup_stream(id);
                    }
                }
                ev
            }
            // A test from the ECMG only proves the connection; `channel_status` is not a
            // message an SCS sends, so there is nothing to answer.
            EcmgMsg::ChannelTest { .. } => Vec::new(),
            EcmgMsg::ChannelError { status, .. } => {
                let text = status
                    .iter()
                    .map(|s| format!("{s:#06x}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.fail(format!("channel_error from the ECMG ({text})"))
            }
            EcmgMsg::ChannelClose { .. } => self.fail("the ECMG closed the channel".to_owned()),
            EcmgMsg::StreamStatus { stream_id, .. } => match self.streams.get_mut(&stream_id) {
                Some(e) if e.state == StreamState::SettingUp || e.state == StreamState::Open => {
                    let was_open = e.state == StreamState::Open;
                    e.state = StreamState::Open;
                    if was_open {
                        Vec::new()
                    } else {
                        vec![SessionEvent::StreamOpen(stream_id)]
                    }
                }
                Some(_) => Vec::new(),
                None => {
                    self.send_stream_error(stream_id, status::UNKNOWN_STREAM_ID);
                    Vec::new()
                }
            },
            EcmgMsg::StreamCloseResponse { stream_id, .. } => {
                self.streams.remove(&stream_id);
                vec![SessionEvent::StreamClosed(stream_id)]
            }
            EcmgMsg::StreamTest { stream_id, .. } => {
                if !self.streams.contains_key(&stream_id) {
                    self.send_stream_error(stream_id, status::UNKNOWN_STREAM_ID);
                }
                Vec::new()
            }
            EcmgMsg::StreamError {
                stream_id, status, ..
            } => vec![SessionEvent::StreamError {
                stream: stream_id,
                status,
            }],
            EcmgMsg::EcmResponse {
                stream_id,
                cp_number,
                datagram,
                ..
            } => {
                if self.stream_state(stream_id) == Some(StreamState::Open) {
                    vec![SessionEvent::Ecm {
                        stream: stream_id,
                        cp: cp_number,
                        datagram,
                    }]
                } else {
                    self.send_stream_error(stream_id, status::UNKNOWN_STREAM_ID);
                    Vec::new()
                }
            }
            // Messages only an SCS sends.
            EcmgMsg::ChannelSetup { .. }
            | EcmgMsg::StreamSetup { .. }
            | EcmgMsg::StreamCloseRequest { .. }
            | EcmgMsg::CwProvision { .. } => {
                self.send_channel_error(status::INVALID_MESSAGE);
                Vec::new()
            }
        }
    }

    fn send_channel_error(&mut self, code: u16) {
        let m = EcmgMsg::ChannelError {
            channel_id: self.channel_id,
            status: vec![code],
            info: Vec::new(),
        };
        self.send(&m);
    }

    fn send_stream_error(&mut self, stream: u16, code: u16) {
        let m = EcmgMsg::StreamError {
            channel_id: self.channel_id,
            stream_id: stream,
            status: vec![code],
            info: Vec::new(),
        };
        self.send(&m);
    }

    /// The `super_CAS_id` of the channel.
    #[must_use]
    pub fn super_cas_id(&self) -> u32 {
        self.super_cas_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> ChannelStatus {
        ChannelStatus {
            channel_id: 1,
            ts_packets: false,
            ac_delay_start: Some(-10),
            ac_delay_stop: None,
            delay_start: -200,
            delay_stop: 0,
            transition_delay_start: None,
            transition_delay_stop: Some(5),
            ecm_rep_period: 100,
            max_streams: 10,
            min_cp_duration: 10,
            lead_cw: 1,
            cw_per_msg: 2,
            max_comp_time: 100,
        }
    }

    fn every_message() -> Vec<EcmgMsg> {
        vec![
            EcmgMsg::ChannelSetup {
                channel_id: 1,
                super_cas_id: 0x7F01_0000,
            },
            EcmgMsg::ChannelTest { channel_id: 1 },
            EcmgMsg::ChannelStatus(status()),
            EcmgMsg::ChannelClose { channel_id: 1 },
            EcmgMsg::ChannelError {
                channel_id: 1,
                status: vec![status::UNKNOWN_SUPER_CAS_ID, status::UNKNOWN_ERROR],
                info: vec![Opaque(b"why".to_vec())],
            },
            EcmgMsg::StreamSetup {
                channel_id: 1,
                stream_id: 2,
                ecm_id: Some(3),
                nominal_cp_duration: 100,
            },
            EcmgMsg::StreamTest {
                channel_id: 1,
                stream_id: 2,
            },
            EcmgMsg::StreamStatus {
                channel_id: 1,
                stream_id: 2,
                ecm_id: Some(3),
                access_criteria_transfer_mode: true,
            },
            EcmgMsg::StreamCloseRequest {
                channel_id: 1,
                stream_id: 2,
            },
            EcmgMsg::StreamCloseResponse {
                channel_id: 1,
                stream_id: 2,
            },
            EcmgMsg::StreamError {
                channel_id: 1,
                stream_id: 2,
                status: vec![status::NOT_ENOUGH_CW],
                info: Vec::new(),
            },
            EcmgMsg::CwProvision {
                channel_id: 1,
                stream_id: 2,
                cp_number: 7,
                cw_encryption: None,
                cws: vec![CpCw { cp: 7, cw: [1; 8] }, CpCw { cp: 8, cw: [2; 8] }],
                cp_duration: Some(100),
                access_criteria: Some(Opaque(vec![1, 2])),
            },
            EcmgMsg::EcmResponse {
                channel_id: 1,
                stream_id: 2,
                cp_number: 7,
                datagram: Opaque(vec![0x80, 0x70, 0x01, 0xAA]),
            },
        ]
    }

    #[test]
    fn every_message_roundtrips_in_version_3() {
        for m in every_message() {
            let bytes = m.to_message(3).to_bytes().unwrap();
            let (generic, _) = Message::decode(&bytes).unwrap().unwrap();
            assert_eq!(EcmgMsg::from_message(&generic).unwrap(), m, "{m:?}");
        }
    }

    #[test]
    fn ecm_id_is_sent_in_version_2_too() {
        // TSDuck's tsecmg refuses a version 2 stream_setup without ECM_id.
        let m = EcmgMsg::StreamSetup {
            channel_id: 1,
            stream_id: 2,
            ecm_id: Some(3),
            nominal_cp_duration: 100,
        };
        let g = m.to_message(2);
        assert!(g.get(param::ECM_ID).is_some());
        assert_eq!(EcmgMsg::from_message(&g).unwrap(), m);
    }

    #[test]
    fn unknown_parameters_are_skipped_and_errors_have_a_status() {
        let mut g = EcmgMsg::ChannelTest { channel_id: 1 }.to_message(3);
        g.push(0x6000, vec![1, 2, 3]);
        assert_eq!(
            EcmgMsg::from_message(&g).unwrap(),
            EcmgMsg::ChannelTest { channel_id: 1 }
        );
        let e = EcmgMsg::from_message(&Message::new(3, 0x0999)).unwrap_err();
        assert_eq!(status::of(e), status::UNKNOWN_MESSAGE_TYPE);
        let e = EcmgMsg::from_message(&Message::new(3, msg::CHANNEL_TEST)).unwrap_err();
        assert_eq!(status::of(e), status::MISSING_PARAMETER);
        let bad = Message::new(3, msg::CHANNEL_TEST).with(param::ECM_CHANNEL_ID, vec![1]);
        assert_eq!(
            status::of(EcmgMsg::from_message(&bad).unwrap_err()),
            status::INCONSISTENT_LENGTH
        );
    }

    #[test]
    fn debug_never_shows_control_words_or_ecms() {
        for m in every_message() {
            let text = format!("{m:?}");
            assert!(!text.contains("[1, 1"), "{text}");
            assert!(!text.contains("170"), "{text}");
        }
    }

    #[test]
    fn session_sets_up_streams_after_the_channel_and_reports_ecms() {
        let t0 = Instant::now();
        let mut s = EcmgSession::new(3, 1, 0x7F01_0000, Duration::from_secs(5), t0);
        s.add_stream(0, 0, 100);
        let out = s.take_outgoing();
        assert_eq!(
            out.len(),
            1,
            "only channel_setup before the channel is open"
        );
        assert_eq!(out[0].kind, msg::CHANNEL_SETUP);
        let ev = s.on_message(&EcmgMsg::ChannelStatus(status()).to_message(3), t0);
        assert_eq!(ev, vec![SessionEvent::ChannelOpen(status())]);
        let out = s.take_outgoing();
        assert_eq!(out[0].kind, msg::STREAM_SETUP);
        assert!(!s.provision(0, 0, vec![], None, None), "not open yet");
        let ev = s.on_message(
            &EcmgMsg::StreamStatus {
                channel_id: 1,
                stream_id: 0,
                ecm_id: Some(0),
                access_criteria_transfer_mode: false,
            }
            .to_message(3),
            t0,
        );
        assert_eq!(ev, vec![SessionEvent::StreamOpen(0)]);
        assert!(s.provision(0, 5, vec![CpCw { cp: 5, cw: [9; 8] }], Some(100), None));
        assert_eq!(s.take_outgoing()[0].kind, msg::CW_PROVISION);
        let ev = s.on_message(
            &EcmgMsg::EcmResponse {
                channel_id: 1,
                stream_id: 0,
                cp_number: 5,
                datagram: Opaque(vec![1, 2]),
            }
            .to_message(3),
            t0,
        );
        assert!(matches!(
            &ev[..],
            [SessionEvent::Ecm {
                stream: 0,
                cp: 5,
                ..
            }]
        ));
        // An ECM for an unknown stream is answered with stream_error.
        let ev = s.on_message(
            &EcmgMsg::EcmResponse {
                channel_id: 1,
                stream_id: 9,
                cp_number: 5,
                datagram: Opaque(vec![1]),
            }
            .to_message(3),
            t0,
        );
        assert!(ev.is_empty());
        let out = s.take_outgoing();
        assert_eq!(out[0].kind, msg::STREAM_ERROR);
        // Close.
        s.close_stream(0);
        assert_eq!(s.take_outgoing()[0].kind, msg::STREAM_CLOSE_REQUEST);
        let ev = s.on_message(
            &EcmgMsg::StreamCloseResponse {
                channel_id: 1,
                stream_id: 0,
            }
            .to_message(3),
            t0,
        );
        assert_eq!(ev, vec![SessionEvent::StreamClosed(0)]);
        assert_eq!(s.stream_state(0), None);
    }

    #[test]
    fn session_keepalive_and_timeouts() {
        let t0 = Instant::now();
        let timeout = Duration::from_secs(4);
        let mut s = EcmgSession::new(3, 1, 1, timeout, t0);
        let _ = s.take_outgoing();
        assert!(s.tick(t0 + Duration::from_secs(3)).is_empty());
        assert!(matches!(
            &s.tick(t0 + timeout)[..],
            [SessionEvent::Failed(_)]
        ));

        let mut s = EcmgSession::new(3, 1, 1, timeout, t0);
        s.on_message(&EcmgMsg::ChannelStatus(status()).to_message(3), t0);
        let _ = s.take_outgoing();
        assert!(s.tick(t0 + Duration::from_secs(1)).is_empty());
        assert!(s.take_outgoing().is_empty());
        s.tick(t0 + Duration::from_secs(2));
        assert_eq!(s.take_outgoing()[0].kind, msg::CHANNEL_TEST);
        // Answered: no failure.
        s.on_message(
            &EcmgMsg::ChannelStatus(status()).to_message(3),
            t0 + Duration::from_secs(3),
        );
        assert!(s.tick(t0 + Duration::from_secs(4)).is_empty());
        // Not answered: failure.
        s.tick(t0 + Duration::from_secs(5));
        assert_eq!(s.take_outgoing()[0].kind, msg::CHANNEL_TEST);
        assert!(matches!(
            &s.tick(t0 + Duration::from_secs(9))[..],
            [SessionEvent::Failed(_)]
        ));
        assert_eq!(s.state(), ChannelState::Closed);
    }

    #[test]
    fn wrong_version_and_channel_errors_fail_the_channel() {
        let t0 = Instant::now();
        let mut s = EcmgSession::new(3, 1, 1, Duration::from_secs(5), t0);
        let ev = s.on_message(&EcmgMsg::ChannelStatus(status()).to_message(2), t0);
        assert!(matches!(&ev[..], [SessionEvent::Failed(_)]));
        let mut s = EcmgSession::new(3, 1, 1, Duration::from_secs(5), t0);
        let ev = s.on_message(
            &EcmgMsg::ChannelError {
                channel_id: 1,
                status: vec![status::UNKNOWN_SUPER_CAS_ID],
                info: Vec::new(),
            }
            .to_message(3),
            t0,
        );
        assert!(matches!(&ev[..], [SessionEvent::Failed(w)] if w.contains("0x0005")));
    }
}
