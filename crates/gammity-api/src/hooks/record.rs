//! `record.done`: one event per finished recording unit, delivered through the notify class
//! (R3-8).
//!
//! The DVR I/O threads announce every extent they seal through a bounded channel
//! ([`gammity_dvr::DvrHandle::subscribe_sealed`]); they never wait for it. A task here reads
//! that channel and hands the event to every enabled `record_done` endpoint whose `streams` and
//! `units` filters match, with [`NotifySender::try_send`]: queued on disk by the notify engine,
//! delivered in order, at least once.
//!
//! Only extents are announced for now. `programme` is accepted in `units` (the config format is
//! final) but nothing produces such events until the release that has per-programme files.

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

/// The units an endpoint wants: its `units`, or by default the units this build produces.
fn wanted_units(e: &RecordDoneHook) -> Vec<RecordUnit> {
    if e.units.is_empty() {
        vec![RecordUnit::Extent]
    } else {
        e.units.clone()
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

/// Queues the event of `sealed` for every endpoint that wants it; returns how many it reached.
fn deliver(registry: &NotifyRegistry, cfg: &Config, sealed: &SealedExtent) -> usize {
    let mut event = None;
    let mut queued = 0;
    for def in &cfg.hooks.endpoints {
        let HookEndpoint::RecordDone(e) = def else {
            continue;
        };
        if !e.enabled
            || !wanted_units(e).contains(&RecordUnit::Extent)
            || !stream_matches(&e.streams, cfg, &sealed.archive)
        {
            continue;
        }
        let event = event.get_or_insert_with(|| extent_event(sealed));
        if registry.sender(&e.id).try_send(event.clone()) {
            queued += 1;
        }
    }
    queued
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

    #[test]
    fn the_default_units_are_the_ones_this_build_produces() {
        let hook: RecordDoneHook = serde_json::from_value(json!({
            "id": "r", "url": "http://127.0.0.1:1/x"
        }))
        .unwrap();
        assert_eq!(wanted_units(&hook), vec![RecordUnit::Extent]);
    }
}
