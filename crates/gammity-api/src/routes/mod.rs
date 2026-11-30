//! REST route handlers grouped by area. `router.rs` wires them to paths.

pub(crate) mod adapters;
pub(crate) mod audit;
pub(crate) mod bulk;
pub(crate) mod cas;
pub(crate) mod cluster;
pub(crate) mod config;
pub(crate) mod dvr;
pub(crate) mod dvr_urls;
pub(crate) mod epg;
pub(crate) mod geoip;
pub(crate) mod history;
pub(crate) mod image;
pub(crate) mod import;
pub(crate) mod monitoring;
pub(crate) mod multiplexes;
pub(crate) mod mutate;
pub(crate) mod packages;
pub(crate) mod preview;
pub(crate) mod rtmp;
pub(crate) mod servers;
pub(crate) mod stats;
pub(crate) mod streams;
pub(crate) mod subscribers;
pub(crate) mod transcoders;
pub mod update;
pub(crate) mod users;
