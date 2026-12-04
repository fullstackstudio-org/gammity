//! The gammity server as a library: config-to-runtime wiring, the engine that applies config
//! changes, HTTP listeners and `gammity run`. The `gammity` binary adds the CLI on top.

pub mod align;
pub mod build_info;
pub mod docs;
pub mod dvb;
pub mod dvr;
pub mod engine;
pub mod epg;
pub mod first_start;
pub mod http;
pub mod logging;
pub mod mux;
pub mod rlimit;
pub mod rtmp;
pub mod rtsp;
pub mod run;
pub mod term;
pub mod transcode;
pub mod update_check;
pub mod webrtc;
pub mod wiring;
