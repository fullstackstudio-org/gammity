//! End-to-end harness for gammity.
//!
//! Tests start the real `gammity` binary with a temporary config, feed it through loopback
//! (UDP, HTTP, SRT, file), capture what comes out and check it with `gammity-ts`, `ffprobe`
//! and TSDuck. See `docs/testing.md` for how to run them and which tools they use.
//!
//! This crate is test support: panicking on setup errors is the intended failure mode.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

pub mod analyze;
pub mod auth;
pub mod capture;
pub mod config;
pub mod hls;
pub mod process;
pub mod scenario;
pub mod scenario_dvb;
pub mod scenario_eit_source;
pub mod scenario_epg;
pub mod scenario_epg_export;
pub mod scenario_external;
pub mod scenario_mux;
pub mod scenario_processing;
pub mod scenario_satip;
pub mod sender;
pub mod tools;
pub mod verify;
