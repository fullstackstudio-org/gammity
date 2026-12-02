//! RTSP 1.0 message codec ([`proto`]), authentication ([`auth`]) and server-side helpers
//! ([`server`]).
//!
//! Pure, I/O-free building blocks shared by the RTSP input, the SAT>IP backend and the RTSP
//! playback server. This crate does not depend on other gammity crates.

#![forbid(unsafe_code)]

pub mod auth;
pub mod proto;
pub mod server;
