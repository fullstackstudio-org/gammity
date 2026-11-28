//! DVB Simulcrypt head-end protocols (ETSI TS 103 197): the TLV codec ([`tlv`]), the
//! ECMG <=> SCS interface ([`ecmg`], client side [`EcmgClient`]) and the EMMG/PDG <=> MUX
//! interface ([`emmg`], server side [`EmmgServer`]).
//!
//! Every counterpart is untrusted network input: lengths are capped, timeouts guard every step
//! and malformed input never panics. Control words, ECMs and EMMs are never logged or printed
//! (CAS-AD-10).

pub mod client;
pub mod ecmg;
pub mod emmg;
pub mod server;
pub mod tlv;

pub use client::{
    ECM_LATENCY_BUCKETS_MS, EcmLatency, EcmgClient, EcmgConfig, EcmgLink, EcmgStats, EcmgStream,
    StreamEvent,
};
pub use ecmg::{ChannelStatus, CpCw, EcmgMsg, EcmgSession, Opaque};
pub use emmg::{DataType, EmmgMsg, EmmgSession};
pub use server::{EmmBlock, EmmgClientInfo, EmmgConfig, EmmgServer, EmmgStats};
pub use tlv::{Message, TlvError};
