//! RTSP 1.0 message codec ([`proto`]) and authentication ([`auth`]).
//!
//! Pure, I/O-free building blocks shared by the RTSP input and the SAT>IP backend. This crate
//! does not depend on other gammity crates.

#![forbid(unsafe_code)]

pub mod auth;
pub mod proto;
