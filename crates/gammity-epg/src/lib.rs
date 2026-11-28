//! Electronic programme guide (EIT/XMLTV) handling.
//!
//! - [`xmltv`]: a streaming XMLTV parser.
//! - [`source`]: loading one XMLTV source (file or URL, plain or gzip) with limits and
//!   conditional requests.
//! - [`store`]: the shared [`EpgStore`] that holds the channels and programmes of every source
//!   and the status of every source, with per-channel change notification.
//! - [`manager`]: [`EpgManager`], which keeps the sources of the config loaded and fresh and
//!   reloads only the sources a config change touches.
//! - [`model`], [`demand`], [`idmap`]: the data model, what the streams and exports need, and
//!   the channel id replacement tables.
//!
//! Sources of type `eit` (task 4.4) and XMLTV exports (task 4.5) plug into the same store: a
//! loader publishes a [`SourceData`] with [`EpgStore::publish`], an exporter or the EIT
//! generator reads with [`EpgStore::channels`] and follows a channel with [`EpgStore::watch`].

pub mod demand;
pub mod eit;
pub mod generator;
pub mod idmap;
pub mod manager;
pub mod model;
pub mod schedule;
pub mod source;
pub mod store;
pub mod xmltv;

pub use demand::{DAY_S, Demand, demands};
pub use generator::{Clock, EitGenerator, EitTarget, SystemClock};
pub use idmap::{IdTable, SourceIdMap, apply_tables};
pub use manager::EpgManager;
pub use model::{Channel, ChannelSnapshot, LangText, NowNext, Programme, SystemValue};
pub use schedule::{EitBuild, EitSettings};
pub use source::{LoadError, LoadSpec, Loaded, Location};
pub use store::{
    ChannelEntry, ChannelWatch, EpgStore, SourceData, SourceInfo, SourceState, SourceStatus,
};
pub use xmltv::{Limits, parse_time};

/// Formats Unix seconds as an RFC 3339 UTC timestamp (`2026-01-31T20:30:00Z`).
#[must_use]
pub fn format_rfc3339(unix_seconds: i64) -> String {
    jiff::Timestamp::from_second(unix_seconds)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}
