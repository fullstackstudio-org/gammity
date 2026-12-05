//! `record.done`: one event per finished recording unit, delivered through the notify class
//! (R3-8).
//!
//! The DVR I/O threads announce every extent they seal through a bounded channel
//! ([`gammity_dvr::DvrHandle::subscribe_sealed`]); they never wait for it. A task here reads
//! that channel and hands the event to every enabled `record_done` endpoint whose `streams` and
//! `units` filters match, with [`NotifySender::try_send`]: queued on disk by the notify engine,
//! delivered in order, at least once.
//!
//! Finished per-programme files (`streams[].dvr.programme_files`) are announced with unit
//! `programme` by the programme writer ([`crate::dvr_programme_files`]) through
//! [`deliver_programme`].

use std::sync::Arc;

use gammity_config::model::{Config, HookEndpoint, RecordDoneHook, RecordUnit};
use gammity_dvr::SealedExtent;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::notify::NotifyRegistry;
use crate::ApiState;
use crate::session_stats::record::rfc3339_ms;

/// Notifications that can wait for this task before the DVR starts dropping them.
const CHANNEL: usize = 1024;

/// Whether an endpoint wants `unit` of `stream`: its `units`, or by default `programme` for a
/// stream that writes programme files and `extent` for any other.
fn wants(e: &RecordDoneHook, cfg: &Config, stream: &str, unit: RecordUnit) -> bool {
    if e.units.is_empty() {
        let programmes = cfg
            .stream(stream)
            .and_then(|s| s.dvr.as_ref())
            .and_then(|d| d.programme_files())
            .is_some();
        unit == if programmes {
            RecordUnit::Programme
        } else {
            RecordUnit::Extent
        }
    } else {
        e.units.contains(&unit)
    }
}

/// Whether `stream` passes a `streams` filter: ids or `tag:<tag>`; empty is all.
fn stream_matches(filter: &[String], cfg: &Config, stream: &str) -> bool {
    filter.is_empty()
        || filter.iter().any(|f| match f.strip_prefix("tag:") {
            Some(tag) => cfg
                .stream(stream)
                .is_some_and(|s| s.tags.iter().any(|t| t == tag)),
            None => f == stream,
        })
}

/// The event of a sealed extent.
pub(crate) fn extent_event(sealed: &SealedExtent) -> Value {
    json!({
        "event": "record.done",
        "unit": RecordUnit::Extent.as_str(),
        "stream": sealed.archive,
        "archive": sealed.archive,
        "from": rfc3339_ms(sealed.from_ms),
        "to": rfc3339_ms(sealed.to_ms),
        "duration_ms": sealed.to_ms.saturating_sub(sealed.from_ms).max(0),
        "bytes": sealed.bytes,
        "path": sealed.path,
        "sha256": sealed.sha256,
    })
}

/// Queues the event `make` builds for every endpoint that wants `unit` of `stream`; returns
/// how many it reached.
fn deliver_unit(
    registry: &NotifyRegistry,
    cfg: &Config,
    stream: &str,
    unit: RecordUnit,
    make: impl FnOnce() -> Value,
) -> usize {
    let mut make = Some(make);
    let mut event = None;
    let mut queued = 0;
    for def in &cfg.hooks.endpoints {
        let HookEndpoint::RecordDone(e) = def else {
            continue;
        };
        if !e.enabled || !wants(e, cfg, stream, unit) || !stream_matches(&e.streams, cfg, stream) {
            continue;
        }
        let event = event.get_or_insert_with(|| make.take().map_or(Value::Null, |f| f()));
        if registry.sender(&e.id).try_send(event.clone()) {
            queued += 1;
        }
    }
    queued
}

/// Queues the event of `sealed` for every endpoint that wants it; returns how many it reached.
fn deliver(registry: &NotifyRegistry, cfg: &Config, sealed: &SealedExtent) -> usize {
    deliver_unit(registry, cfg, &sealed.archive, RecordUnit::Extent, || {
        extent_event(sealed)
    })
}

/// Queues `event` (a `record.done` event with unit `programme`, built by the programme writer)
/// for every endpoint that wants the programmes of `stream`; returns how many it reached.
pub(crate) fn deliver_programme(
    registry: &NotifyRegistry,
    cfg: &Config,
    stream: &str,
    event: Value,
) -> usize {
    deliver_unit(registry, cfg, stream, RecordUnit::Programme, || event)
}

/// Starts the delivery of `record.done` events to the `record_done` endpoints of the running
/// config.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(dvr) = state.dvr() else { return };
    let mut sealed = dvr.subscribe_sealed(CHANNEL);
    let store = state.config().clone();
    let registry = Arc::clone(state.hook_notify());
    runtime.spawn(async move {
        loop {
            let extent = tokio::select! {
                () = cancel.cancelled() => return,
                e = sealed.recv() => match e {
                    Some(e) => e,
                    None => return,
                },
            };
            deliver(&registry, &store.config(), &extent);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed() -> SealedExtent {
        SealedExtent {
            archive: "news".into(),
            path: "news/2026-12-03/180000.ts".into(),
            from_ms: 1_764_784_800_000,
            to_ms: 1_764_785_400_000,
            bytes: 301_234_567,
            sha256: "ab".repeat(32),
        }
    }

    #[test]
    fn the_event_carries_the_unit_the_range_and_the_checksum() {
        let e = extent_event(&sealed());
        assert_eq!(e["event"], "record.done");
        assert_eq!(e["unit"], "extent");
        assert_eq!(e["stream"], "news");
        assert_eq!(e["archive"], "news");
        assert_eq!(e["duration_ms"], 600_000);
        assert_eq!(e["bytes"], 301_234_567);
        assert_eq!(e["path"], "news/2026-12-03/180000.ts");
        assert_eq!(e["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(e["from"], "2025-12-03T18:00:00.000Z");
        assert_eq!(e["to"], "2025-12-03T18:10:00.000Z");
    }

    fn config() -> Config {
        serde_json::from_value(json!({
            "version": 1,
            "epg": { "sources": [{ "id": "g", "type": "xmltv", "path": "/x.xml" }] },
            "streams": [
                { "id": "plain", "dvr": { "retention_h": 1 },
                  "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }] },
                { "id": "files", "dvr": { "retention_h": 1, "programme_files": {} },
                  "epg": { "source": "g", "channel": "c" },
                  "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }] },
                { "id": "off", "dvr": { "retention_h": 1, "programme_files": { "enabled": false } },
                  "epg": { "source": "g", "channel": "c" },
                  "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5002 }] }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn the_default_unit_is_the_programme_where_programme_files_are_written() {
        let cfg = config();
        let hook: RecordDoneHook = serde_json::from_value(json!({
            "id": "r", "url": "http://127.0.0.1:1/x"
        }))
        .unwrap();
        assert!(wants(&hook, &cfg, "plain", RecordUnit::Extent));
        assert!(!wants(&hook, &cfg, "plain", RecordUnit::Programme));
        assert!(wants(&hook, &cfg, "files", RecordUnit::Programme));
        assert!(!wants(&hook, &cfg, "files", RecordUnit::Extent));
        assert!(wants(&hook, &cfg, "off", RecordUnit::Extent));
        // Explicit units are taken as they are.
        let both: RecordDoneHook = serde_json::from_value(json!({
            "id": "r", "url": "http://127.0.0.1:1/x", "units": ["extent", "programme"]
        }))
        .unwrap();
        for stream in ["plain", "files"] {
            assert!(wants(&both, &cfg, stream, RecordUnit::Extent));
            assert!(wants(&both, &cfg, stream, RecordUnit::Programme));
        }
    }
}
