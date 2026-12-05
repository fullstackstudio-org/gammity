//! Cluster alignment: `settings.align` (defaults) and `streams[].align` (per stream).
//!
//! A stream with an `align` section is played at the same moment on every server of a cluster
//! that runs the channel: each server buffers a little, so the server that receives the
//! channel last sets the pace and the others wait for it (never longer than `max_s`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    cluster::Cluster,
    defaults::{self as d, is_default},
    input::StableMode,
    settings::Settings,
    stream::Stream,
};

/// Smallest `stable.delay_s` an aligned stream gets from its `align.min_s`.
const STABLE_DELAY_MIN_S: u32 = 10;
/// Largest `stable.delay_s`.
const STABLE_DELAY_MAX_S: u32 = 60;

/// How the group target of an aligned channel follows a server that stays behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlignRetarget {
    /// The group target may rise by itself for a server that stays behind (never above
    /// `max_s`, and it never falls by itself).
    #[default]
    Auto,
    /// The target rises only when the operator asks for it.
    Manual,
}

/// Alignment defaults for every aligned stream (`settings.align`); `streams[].align` overrides
/// any of them per stream. Changes apply live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct AlignDefaults {
    /// The buffer (seconds) of the server that receives the channel last: the least delay the
    /// whole group plays with. 1 to 60.
    #[serde(skip_serializing_if = "d::align_min_s::is")]
    #[schemars(transform = d::align_min_s::schema)]
    #[schemars(range(min = 1, max = 60))]
    pub min_s: u32,
    /// The most a server buffers to wait for the others (seconds). A server never buffers
    /// more than this: when it would have to, it runs ahead of the group instead. Must be
    /// above `min_s`. 2 to 120.
    #[serde(skip_serializing_if = "d::align_max_s::is")]
    #[schemars(transform = d::align_max_s::schema)]
    #[schemars(range(min = 2, max = 120))]
    pub max_s: u32,
    /// Whether the group target may rise for a server that stays behind: `auto` (it may; it
    /// never falls by itself) or `manual` (only on request).
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AlignRetarget>)]
    pub retarget: AlignRetarget,
    /// Bit-rate cap (Mbit/s) that bounds the memory of the alignment buffer: it never holds
    /// more than `max_s` times this rate. 1 to 200.
    #[serde(skip_serializing_if = "d::align_max_bitrate_mbps::is")]
    #[schemars(transform = d::align_max_bitrate_mbps::schema)]
    #[schemars(range(min = 1, max = 200))]
    pub max_bitrate_mbps: u32,
    /// A server within this many milliseconds of the schedule counts as aligned. 50 to 2000.
    #[serde(skip_serializing_if = "d::align_tolerance_ms::is")]
    #[schemars(transform = d::align_tolerance_ms::schema)]
    #[schemars(range(min = 50, max = 2000))]
    pub tolerance_ms: u32,
    /// The most the clock servo may speed up or slow down playback to hold the schedule, in
    /// parts per million. 0 turns the servo off. 0 to 20000.
    #[serde(skip_serializing_if = "d::align_slew_ppm::is")]
    #[schemars(transform = d::align_slew_ppm::schema)]
    #[schemars(range(min = 0, max = 20000))]
    pub slew_ppm: u32,
    /// How long (seconds) a server must stay behind before the group target rises (with
    /// `retarget: auto`). 10 to 3600.
    #[serde(skip_serializing_if = "d::align_raise_after_s::is")]
    #[schemars(transform = d::align_raise_after_s::schema)]
    #[schemars(range(min = 10, max = 3600))]
    pub raise_after_s: u32,
    /// The memory (MB, 2^20 bytes) all alignment buffers of this server may hold together.
    /// A stream that would need more than is left plays with its shortest delay and reports
    /// `no_memory` until memory is free again. A node-wide setting: streams cannot override
    /// it. 64 to 65536.
    #[serde(skip_serializing_if = "d::align_memory_mb::is")]
    #[schemars(transform = d::align_memory_mb::schema)]
    #[schemars(range(min = 64, max = 65536))]
    pub memory_mb: u32,
    /// Whether the buffer allows for the lag of the stream's backup inputs: it grows by how
    /// much later than the input on air the latest input delivers the same content (learnt
    /// while each was on air), so a switch between inputs of this server neither repeats
    /// nor skips content. Costs that much more delay and memory.
    #[serde(skip_serializing_if = "d::is_false")]
    pub cover_backups: bool,
}

impl Default for AlignDefaults {
    fn default() -> Self {
        Self {
            min_s: d::align_min_s::get(),
            max_s: d::align_max_s::get(),
            retarget: AlignRetarget::default(),
            max_bitrate_mbps: d::align_max_bitrate_mbps::get(),
            tolerance_ms: d::align_tolerance_ms::get(),
            slew_ppm: d::align_slew_ppm::get(),
            raise_after_s: d::align_raise_after_s::get(),
            memory_mb: d::align_memory_mb::get(),
            cover_backups: false,
        }
    }
}

/// Alignment of one stream (`streams[].align`). Its presence turns alignment on; the empty
/// section `{}` aligns with every server that runs the channel with `align`, with the
/// defaults of `settings.align`. Every value left out comes from `settings.align`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct StreamAlign {
    /// The nodes and groups to align with: ids of `cluster.nodes` and `cluster.groups` (this
    /// node's own id is ignored). Empty: every server that runs the channel with `align`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// Channels with the same key are the same channel on every server. Default: the stream
    /// id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Override of `settings.align.min_s`: the buffer of the server that receives the channel
    /// last.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60))]
    pub min_s: Option<u32>,
    /// Override of `settings.align.max_s`: the most a server buffers to wait for the others;
    /// it never buffers more and runs ahead instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 2, max = 120))]
    pub max_s: Option<u32>,
    /// Override of `settings.align.retarget`: `auto` lets the group target rise for a server
    /// that stays behind, `manual` only on request. It never falls by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retarget: Option<AlignRetarget>,
    /// Override of `settings.align.max_bitrate_mbps`: the memory bound of the buffer.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub max_bitrate_mbps: Option<u32>,
    /// Override of `settings.align.tolerance_ms`: within this of the schedule a server counts
    /// as aligned.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 50, max = 2000))]
    pub tolerance_ms: Option<u32>,
    /// Override of `settings.align.slew_ppm`: the limit of the clock servo.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 20000))]
    pub slew_ppm: Option<u32>,
    /// Override of `settings.align.raise_after_s`: how long a server must be behind before the
    /// group target rises.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 10, max = 3600))]
    pub raise_after_s: Option<u32>,
    /// Override of `settings.align.cover_backups`: whether the buffer allows for the lag of
    /// the stream's backup inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_backups: Option<bool>,
}

/// The alignment of one stream in force: `settings.align` with the stream's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAlign {
    /// The channel key: the explicit `key`, else the stream id (for the lowered part of an
    /// inline transcoded stream the id of the stream it belongs to).
    pub key: String,
    /// The `with` entries as written (nodes and groups; see [`resolve_align_with`]).
    pub with: Vec<String>,
    /// Buffer of the server that receives the channel last (seconds).
    pub min_s: u32,
    /// The most a server buffers to wait for the others (seconds).
    pub max_s: u32,
    /// Whether the group target may rise by itself.
    pub retarget: AlignRetarget,
    /// Memory bound of the buffer (Mbit/s).
    pub max_bitrate_mbps: u32,
    /// Within this of the schedule a server counts as aligned (milliseconds).
    pub tolerance_ms: u32,
    /// Limit of the clock servo (parts per million).
    pub slew_ppm: u32,
    /// How long a server must be behind before the target rises (seconds).
    pub raise_after_s: u32,
    /// Whether the buffer allows for the lag of the backup inputs.
    pub cover_backups: bool,
}

/// The alignment in force for `stream`, or `None` when it has no `align` section.
#[must_use]
pub fn effective_align(stream: &Stream, settings: &Settings) -> Option<EffectiveAlign> {
    let a = stream.align.as_ref()?;
    let g = &settings.align;
    Some(EffectiveAlign {
        key: a
            .key
            .clone()
            .unwrap_or_else(|| crate::inline::owner_id(&stream.id).to_owned()),
        with: a.with.clone(),
        min_s: a.min_s.unwrap_or(g.min_s),
        max_s: a.max_s.unwrap_or(g.max_s),
        retarget: a.retarget.unwrap_or(g.retarget),
        max_bitrate_mbps: a.max_bitrate_mbps.unwrap_or(g.max_bitrate_mbps),
        tolerance_ms: a.tolerance_ms.unwrap_or(g.tolerance_ms),
        slew_ppm: a.slew_ppm.unwrap_or(g.slew_ppm),
        raise_after_s: a.raise_after_s.unwrap_or(g.raise_after_s),
        cover_backups: a.cover_backups.unwrap_or(g.cover_backups),
    })
}

/// The other nodes an `align.with` list names: a group expands to its nodes, a node id stays,
/// this node's own id (`cluster.id`) is removed, unknown names are dropped and duplicates
/// removed, in order of first appearance. An empty `with` gives an empty list, which means
/// "every server that runs the channel with `align`". Without a `cluster` the result is empty.
#[must_use]
pub fn resolve_align_with(cluster: Option<&Cluster>, with: &[String]) -> Vec<String> {
    let Some(cluster) = cluster else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut add = |id: &str| {
        let known = cluster.nodes.iter().any(|n| n.id == id);
        if known && id != cluster.id && !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    };
    for name in with {
        if let Some(group) = cluster.groups.iter().find(|g| g.id == *name) {
            for node in &group.nodes {
                add(node);
            }
        } else {
            add(name);
        }
    }
    out
}

/// The buffer (seconds) of a `stable` input of an aligned stream. A `stable.delay_s` that
/// equals its default (not written in the file) follows `align.min_s`, within the 10 to 60
/// that `stable` accepts; an explicit other value stays.
#[must_use]
pub fn aligned_stable_delay_s(stable: &StableMode, align: &EffectiveAlign) -> u32 {
    if d::stable_delay_s::is(&stable.delay_s) {
        align.min_s.clamp(STABLE_DELAY_MIN_S, STABLE_DELAY_MAX_S)
    } else {
        stable.delay_s
    }
}

/// The most a `stable` input of an aligned stream may buffer when it catches up
/// (`stable.max_delay_s`). Written, it stays (validation keeps it below `align.max_s`);
/// unwritten, it is twice the delay as usual but at most `align.max_s - 1`, so stable buffer
/// and alignment buffer together never hold more than `align.max_s`.
#[must_use]
pub fn aligned_stable_max_delay_s(stable: &StableMode, align: &EffectiveAlign) -> u32 {
    let delay = aligned_stable_delay_s(stable, align);
    stable.max_delay_s.unwrap_or_else(|| {
        delay
            .saturating_mul(2)
            .min(align.max_s.saturating_sub(1))
            .max(delay)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn stream(json: &str) -> Stream {
        serde_json::from_str(json).unwrap()
    }

    fn cluster() -> Cluster {
        serde_json::from_str(
            r#"{
                "id": "a1", "secret": "0123456789abcdef0123456789abcdef",
                "allow_plaintext": true,
                "nodes": [
                    {"id": "a1", "url": "http://10.0.0.1:8443"},
                    {"id": "a2", "url": "http://10.0.0.2:8443"},
                    {"id": "b1", "url": "http://10.0.0.3:8443"}
                ],
                "groups": [ {"id": "site-a", "nodes": ["a1", "a2"]}, {"id": "all", "nodes": ["a2", "b1", "a1"]} ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn no_align_is_none() {
        let s = stream(r#"{"id": "news"}"#);
        assert_eq!(effective_align(&s, &Settings::default()), None);
    }

    #[test]
    fn empty_align_takes_the_defaults() {
        let s = stream(r#"{"id": "news", "align": {}}"#);
        let e = effective_align(&s, &Settings::default()).unwrap();
        assert_eq!(
            e,
            EffectiveAlign {
                key: "news".into(),
                with: Vec::new(),
                min_s: 2,
                max_s: 30,
                retarget: AlignRetarget::Auto,
                max_bitrate_mbps: 20,
                tolerance_ms: 100,
                slew_ppm: 200,
                raise_after_s: 60,
                cover_backups: false,
            }
        );
    }

    #[test]
    fn overrides_beat_settings_and_key_is_explicit() {
        let mut settings = Settings::default();
        settings.align.min_s = 4;
        settings.align.retarget = AlignRetarget::Manual;
        let s = stream(
            r#"{"id": "news", "align": {"with": ["a2"], "key": "k", "max_s": 45, "slew_ppm": 0}}"#,
        );
        let e = effective_align(&s, &settings).unwrap();
        assert_eq!(e.key, "k");
        assert_eq!(e.with, vec!["a2".to_owned()]);
        assert_eq!((e.min_s, e.max_s, e.slew_ppm), (4, 45, 0));
        assert_eq!(e.retarget, AlignRetarget::Manual);
        assert!(!e.cover_backups);
        let s = stream(r#"{"id": "news", "align": {"cover_backups": true}}"#);
        assert!(effective_align(&s, &settings).unwrap().cover_backups);
    }

    #[test]
    fn lowered_part_aligns_under_its_owner() {
        let s = stream(r#"{"id": "npo1~source", "align": {}}"#);
        let e = effective_align(&s, &Settings::default()).unwrap();
        assert_eq!(e.key, "npo1");
    }

    #[test]
    fn with_resolves_groups_nodes_and_drops_self_unknown_duplicates() {
        let c = cluster();
        let w = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(resolve_align_with(Some(&c), &w(&[])), Vec::<String>::new());
        assert_eq!(resolve_align_with(Some(&c), &w(&["site-a"])), w(&["a2"]));
        assert_eq!(
            resolve_align_with(Some(&c), &w(&["b1", "all", "a1", "ghost", "b1"])),
            w(&["b1", "a2"])
        );
        assert_eq!(resolve_align_with(None, &w(&["a2"])), Vec::<String>::new());
    }

    #[test]
    fn stable_delay_follows_min_s_only_at_default() {
        let mut align = effective_align(
            &stream(r#"{"id": "n", "align": {"min_s": 3}}"#),
            &Settings::default(),
        )
        .unwrap();
        let default: StableMode = serde_json::from_str("{}").unwrap();
        assert_eq!(aligned_stable_delay_s(&default, &align), 10);
        align.min_s = 25;
        assert_eq!(aligned_stable_delay_s(&default, &align), 25);
        align.min_s = 60;
        assert_eq!(aligned_stable_delay_s(&default, &align), 60);
        let explicit: StableMode = serde_json::from_str(r#"{"delay_s": 20}"#).unwrap();
        assert_eq!(aligned_stable_delay_s(&explicit, &align), 20);
    }

    #[test]
    fn stable_max_delay_stays_below_max_s_unless_written() {
        let mut align = effective_align(
            &stream(r#"{"id": "n", "align": {"min_s": 3, "max_s": 30}}"#),
            &Settings::default(),
        )
        .unwrap();
        let default: StableMode = serde_json::from_str("{}").unwrap();
        // Twice the delay (10 s) fits below 30 s.
        assert_eq!(aligned_stable_max_delay_s(&default, &align), 20);
        // Twice would be 24 s: capped at max_s - 1.
        align.min_s = 12;
        align.max_s = 20;
        assert_eq!(aligned_stable_max_delay_s(&default, &align), 19);
        let explicit: StableMode = serde_json::from_str(r#"{"max_delay_s": 25}"#).unwrap();
        assert_eq!(aligned_stable_max_delay_s(&explicit, &align), 25);
    }
}
