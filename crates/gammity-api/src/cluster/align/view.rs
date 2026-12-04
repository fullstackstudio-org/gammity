//! `GET /api/v1/cluster/align`: this server's aligned streams and the sets they belong to.

use std::time::Duration;

use crate::cluster::ClusterService;
use crate::dto::{AlignMemberView, AlignSetView, AlignStreamView, ClusterAlign};

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn ms_i(us: i64) -> i64 {
    us / 1000
}

/// The view of `svc`.
#[must_use]
pub fn cluster_align(svc: &ClusterService) -> ClusterAlign {
    let align = svc.align();
    let mut streams: Vec<AlignStreamView> = align
        .local()
        .map(|s| s.streams())
        .unwrap_or_default()
        .iter()
        .map(|l| {
            let f = &l.status.facts;
            AlignStreamView {
                stream: l.stream.clone(),
                key: l.key.clone(),
                state: f.state.as_str().to_owned(),
                reason: f.reason.map(|r| r.as_str().to_owned()),
                reason_ms: f.reason_ms,
                input: l.status.input.clone(),
                generation: f.generation,
                delay_ms: f.delay.map(ms),
                target_delay_ms: f.target_delay.map(ms),
                error_ms: f.error_ns.map(|ns| ns / 1_000_000),
                floor_ms: ms(f.floor),
                max_ms: ms(f.max),
                buffer_bytes: u64::try_from(f.buffer_bytes).unwrap_or(u64::MAX),
                steps_wait: f.counters.steps_wait,
                steps_drop: f.counters.steps_drop,
                gaps: f.counters.gaps,
            }
        })
        .collect();
    streams.sort_by(|a, b| a.stream.cmp(&b.stream));
    let sets = align
        .sets()
        .into_iter()
        .map(|p| AlignSetView {
            key: p.key,
            generation: p.generation,
            target_ms: p.target_us.map(ms_i),
            members: p
                .members
                .into_iter()
                .map(|m| AlignMemberView {
                    node: m.node,
                    state: m.state,
                    reason: m.reason,
                    lag_ms: m.lag_us.map(ms_i),
                    delay_ms: m.delay_us.map(ms_i),
                    error_ms: m.error_us.map(ms_i),
                    present: m.present,
                })
                .collect(),
        })
        .collect();
    ClusterAlign {
        controller: svc.controller().info().id,
        decider: align.is_decider(),
        streams,
        sets,
    }
}
