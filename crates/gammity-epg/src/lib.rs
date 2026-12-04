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
//! - [`assemble`], [`eit_source`]: sources of type `eit`, which collect the EIT of a stream's
//!   input into the store.
//!
//! - [`hook_source`]: sources of type `hook`, whose guide a hook of the application delivers as
//!   gammity EPG JSON (`epg.fetch`).
//! - [`remote`]: the hook that lets the application fetch the document of a source itself (the
//!   guide of a gammity upstream, over the signed link).
//! - [`export`], [`xmltv_write`]: XMLTV exports of any combination of sources, to a file and/or
//!   kept ready for HTTP, with channel id templates and replacement.
//!
//! A loader publishes a [`SourceData`] with [`EpgStore::publish`]; an exporter or the EIT
//! generator reads with [`EpgStore::channels`] and follows a channel with
//! [`EpgStore::watch`].

pub mod assemble;
pub mod demand;
pub mod eit;
pub mod eit_source;
pub mod export;
pub mod generator;
pub mod hook_source;
pub mod idmap;
pub mod manager;
pub mod model;
pub mod remote;
pub mod schedule;
pub mod source;
pub mod store;
pub mod xmltv;
pub mod xmltv_write;

pub use demand::{DAY_S, Demand, demands};
pub use eit_source::{AdapterSources, EitInputs, EitTarget as EitSourceTarget};
pub use export::{
    ChannelFilter, ExportManager, ExportSpec, ExportState, ExportStatus, Rendered, StreamLink,
};
pub use generator::{Clock, EitGenerator, EitTarget, SystemClock};
pub use hook_source::{EpgHook, EpgHookAnswer, EpgHookRequest, EpgHooks};
pub use idmap::{IdTable, SourceIdMap, apply_tables};
pub use manager::{EpgManager, SourceTest, test_source};
pub use model::{Channel, ChannelSnapshot, DvbService, LangText, NowNext, Programme, SystemValue};
pub use remote::{RemoteAnswer, RemoteBody, RemoteDocument, RemoteFetch, RemoteFetchers};
pub use schedule::{EitBuild, EitSettings};
pub use source::{LoadError, LoadSpec, Loaded, Location};
pub use store::{
    ChannelEntry, ChannelWatch, EitStatus, EpgStore, SourceData, SourceInfo, SourceState,
    SourceStatus,
};
pub use xmltv::{Limits, parse_time};

/// Formats Unix seconds as an RFC 3339 UTC timestamp (`2026-01-31T20:30:00Z`).
#[must_use]
pub fn format_rfc3339(unix_seconds: i64) -> String {
    jiff::Timestamp::from_second(unix_seconds)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// Formats Unix seconds as an HTTP date (`Sun, 06 Nov 1994 08:49:37 GMT`).
#[must_use]
pub fn format_http_date(unix_seconds: i64) -> String {
    jiff::Timestamp::from_second(unix_seconds)
        .map(|t| t.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

/// Parses an HTTP date in the preferred (IMF-fixdate) form into Unix seconds.
#[must_use]
pub fn parse_http_date(text: &str) -> Option<i64> {
    let broken = jiff::fmt::strtime::parse("%a, %d %b %Y %H:%M:%S GMT", text.trim()).ok()?;
    let datetime = broken.to_datetime().ok()?;
    let timestamp = jiff::tz::Offset::UTC.to_timestamp(datetime).ok()?;
    Some(timestamp.as_second())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates_round_trip() {
        assert_eq!(
            format_http_date(784_111_777),
            "Sun, 06 Nov 1994 08:49:37 GMT"
        );
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("yesterday"), None);
    }
}
