//! Per-node policy of a neighbor (`sync`, `dvr`, `transcoding`): where it lives in a config,
//! how the controller's manifest writes it there, and what the DVR and transcoding policies
//! mean for the node that applies them (AD-N11, AD-N13, AD-N16).
//!
//! The policy of every neighbor is controller-managed (AD-N7): the controller distributes it
//! in the manifest of the shared config and every node writes it into the matching entry of
//! its own file, in whichever spelling that entry is written (`nodes[]` or `cluster.nodes`).

use std::sync::Arc;

use crate::model::{
    ClusterNode, Config, DvrFallback, DvrSyncMode, Node, NodeDvr, NodeSync, NodeTranscoding,
};

pub use super::components::effective_sync;

/// Runs `f` on every neighbor entry of `config` in the places a typed change reaches the
/// file: the `neighbor` entries of `nodes[]` and every entry of `cluster.nodes` (those made
/// from `nodes[]` included, so the resolved lists agree without resolving again).
pub fn for_each_neighbor_mut(config: &mut Config, mut f: impl FnMut(&mut ClusterNode)) {
    for node in &mut config.nodes {
        if let Node::Neighbor(n) = node {
            f(n);
        }
    }
    if let Some(cluster) = config.cluster.as_mut() {
        for n in &mut cluster.nodes {
            f(n);
        }
    }
}

/// Sets the `sync` of every neighbor of `config` to `policy(id)` (in either spelling).
/// Returns whether anything changed.
pub fn set_node_syncs(config: &mut Config, policy: impl Fn(&str) -> Option<NodeSync>) -> bool {
    let mut changed = false;
    for_each_neighbor_mut(config, |n| {
        let next = policy(&n.id);
        if n.sync != next {
            n.sync = next;
            changed = true;
        }
    });
    changed
}

/// The `sync` of node `id` of the cluster section of `config`.
#[must_use]
pub fn node_sync<'a>(config: &'a Config, id: &str) -> Option<&'a NodeSync> {
    config.cluster.as_ref()?.node(id)?.sync.as_ref()
}

/// Sets the `dvr` of every neighbor of `config` to `policy(id)` (in either spelling).
/// Returns whether anything changed.
pub fn set_node_dvrs(config: &mut Config, policy: impl Fn(&str) -> Option<NodeDvr>) -> bool {
    let mut changed = false;
    for_each_neighbor_mut(config, |n| {
        let next = policy(&n.id);
        if n.dvr != next {
            n.dvr = next;
            changed = true;
        }
    });
    changed
}

/// The DVR policy of node `id` of the cluster section of `config`.
#[must_use]
pub fn node_dvr<'a>(config: &'a Config, id: &str) -> Option<&'a NodeDvr> {
    config.cluster.as_ref()?.node(id)?.dvr.as_ref()
}

/// Whether node `node` records stream `stream` by its policy (`dvr.record`; absent: every
/// stream). A part of a stream transcoded inline (`<id>~source`) is chosen by the stream it
/// belongs to. Says nothing about whether the stream has `dvr` at all.
#[must_use]
pub fn records(config: &Config, node: &str, stream: &str) -> bool {
    let Some(record) = node_dvr(config, node).and_then(|d| d.record.as_ref()) else {
        return true;
    };
    let owner = crate::inline::owner_id(stream);
    let s = config.stream(owner).or_else(|| config.stream(stream));
    record.matches(
        owner,
        s.and_then(|s| s.category.as_deref()),
        s.map_or(&[][..], |s| s.tags.as_slice()),
    )
}

/// Whether node `node` exchanges archive data with other nodes (`dvr.storage_sync`, default
/// `true`): `false` means it copies nothing and is no source for other nodes.
#[must_use]
pub fn syncs_storage(config: &Config, node: &str) -> bool {
    config
        .cluster
        .as_ref()
        .is_none_or(|c| c.syncs_storage(node))
}

/// What node `own` does with a catch-up request for a range of `stream` only another node
/// holds (AD-N16): its own `dvr.fallback`, else `cluster.dvr_fallback`, else `proxy`; with
/// neither written, an archive with `dvr.encryption` is redirected (the relay is clear).
/// `off` outside a cluster.
#[must_use]
pub fn dvr_fallback(config: &Config, own: &str, stream: &str) -> DvrFallback {
    let encrypted = config
        .stream(stream)
        .and_then(|s| s.dvr.as_ref())
        .is_some_and(|d| d.encryption.is_some());
    fallback_for(config, own, encrypted)
}

/// [`dvr_fallback`] for an archive that is (or is not) encrypted.
#[must_use]
pub fn fallback_for(config: &Config, own: &str, encrypted: bool) -> DvrFallback {
    let Some(cluster) = config.cluster.as_ref() else {
        return DvrFallback::Off;
    };
    let written = cluster
        .node(own)
        .and_then(|n| n.dvr.as_ref())
        .and_then(|d| d.fallback)
        .or(cluster.dvr_fallback);
    match written {
        Some(mode) => mode,
        None if encrypted => DvrFallback::Redirect,
        None => DvrFallback::default(),
    }
}

/// The DVR policy of node `own` applied to `config` (AD-N11): every stream with `dvr` that
/// the policy does not record stops recording here (`enabled: false`, no `sync`; its catch-up
/// is served by the fallback, like on a node that only delivers); one it records keeps at
/// most the node's `retention_h`; with `storage_sync: false` a `sync` that copies archive data
/// (`repair`, `mirror`) is removed (`proxy` copies nothing and stays). Pure; the same `Arc`
/// when nothing changes (always without a policy).
#[must_use]
pub fn apply_dvr_policy(config: &Arc<Config>, own: &str) -> Arc<Config> {
    let Some(policy) = node_dvr(config, own) else {
        return Arc::clone(config);
    };
    let storage_sync = policy.storage_sync.unwrap_or(true);
    let mut changed: Option<Config> = None;
    for (i, s) in config.streams.iter().enumerate() {
        let Some(dvr) = s.dvr.as_ref() else {
            continue;
        };
        let mut next = dvr.clone();
        if records(config, own, &s.id) {
            if let Some(cap) = policy.retention_h {
                next.retention_h = Some(next.retention_h.map_or(cap, |h| h.min(cap)));
            }
            if !storage_sync
                && next
                    .sync
                    .as_ref()
                    .is_some_and(|y| matches!(y.mode, DvrSyncMode::Repair | DvrSyncMode::Mirror))
            {
                next.sync = None;
            }
        } else {
            next.enabled = false;
            next.sync = None;
        }
        if next != *dvr {
            changed.get_or_insert_with(|| (**config).clone()).streams[i].dvr = Some(next);
        }
    }
    changed.map_or_else(|| Arc::clone(config), Arc::new)
}

/// Sets the `transcoding` of every neighbor of `config` to `policy(id)` (in either spelling).
/// Returns whether anything changed.
pub fn set_node_transcodings(
    config: &mut Config,
    policy: impl Fn(&str) -> Option<NodeTranscoding>,
) -> bool {
    let mut changed = false;
    for_each_neighbor_mut(config, |n| {
        let next = policy(&n.id);
        if n.transcoding != next {
            n.transcoding = next;
            changed = true;
        }
    });
    changed
}

/// The transcoding policy of node `id` of the cluster section of `config`.
#[must_use]
pub fn node_transcoding<'a>(config: &'a Config, id: &str) -> Option<&'a NodeTranscoding> {
    config.cluster.as_ref()?.node(id)?.transcoding.as_ref()
}

/// `config` as node `node` runs its transcoding (AD-N13): every profile the node's policy
/// changes, changed ([`crate::profile::node_profiles`]). Users of the profiles then merge their
/// own settings on top, as anywhere. `None` when the node changes nothing (no policy, or
/// none that changes a profile of `config`).
#[must_use]
pub fn for_node(config: &Config, node: &str) -> Option<Config> {
    let policy = node_transcoding(config, node)?;
    let profiles = crate::profile::node_profiles(config, policy)?;
    let mut out = config.clone();
    out.transcode_profiles = profiles;
    Some(out)
}

/// The transcoding policy of node `own` applied to `config`: the profiles as the node runs
/// them ([`for_node`]). Only profiles change, never a stream or a transcoder, so a change of
/// the policy restarts the transcoders whose settings change and nothing else. Pure; the same
/// `Arc` when nothing changes (always without a policy).
#[must_use]
pub fn apply_transcoding_policy(config: &Arc<Config>, own: &str) -> Arc<Config> {
    for_node(config, own).map_or_else(|| Arc::clone(config), Arc::new)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::model::{NodeSelection, NoneKeyword};

    /// Node `b` of a two-node cluster with DVR policy `policy` (`null`: none), and streams
    /// `news` (tag `important`), `cam` (category `cams`) and `enc` (encrypted).
    fn dvr_config(policy: &str, cluster_extra: &str) -> Arc<Config> {
        let input = r#"[ { "id": "i", "type": "udp", "address": "239.255.0.1" } ]"#;
        Arc::new(
            crate::parse_str(&format!(
                r#"{{ "version": 1,
                "cluster": {{ "id": "b", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true, {cluster_extra}
                  "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1" }},
                             {{ "id": "b", "url": "http://127.0.0.1:2", "dvr": {policy} }} ] }},
                "streams": [
                  {{ "id": "news", "tags": ["important"], "inputs": {input},
                     "dvr": {{ "retention_h": 168, "sync": {{ "from": ["a"], "mode": "repair" }} }} }},
                  {{ "id": "cam", "category": "cams", "inputs": {input},
                     "dvr": {{ "max_size_gb": 10, "sync": {{ "from": ["a"], "mode": "proxy" }} }} }},
                  {{ "id": "enc", "inputs": {input},
                     "dvr": {{ "retention_h": 24, "encryption": {{ "method": "aes-128" }} }} }},
                  {{ "id": "live", "inputs": {input} }} ] }}"#
            ))
            .unwrap(),
        )
    }

    fn dvr_of<'a>(c: &'a Config, id: &str) -> &'a crate::model::StreamDvr {
        c.stream(id).unwrap().dvr.as_ref().unwrap()
    }

    #[test]
    fn without_a_policy_the_config_is_the_same_arc() {
        let c = dvr_config("null", "");
        assert!(Arc::ptr_eq(&apply_dvr_policy(&c, "b"), &c));
        // The policy of another node does not apply here.
        let c = dvr_config(r#"{ "record": "none" }"#, "");
        assert!(Arc::ptr_eq(&apply_dvr_policy(&c, "a"), &c));
        // A policy that changes nothing keeps the same Arc too.
        let c = dvr_config(r#"{ "record": "all", "storage_sync": true }"#, "");
        assert!(Arc::ptr_eq(&apply_dvr_policy(&c, "b"), &c));
    }

    #[test]
    fn a_stream_the_policy_does_not_record_stops_recording_here() {
        let c = dvr_config(r#"{ "record": { "tags": ["important"] } }"#, "");
        let out = apply_dvr_policy(&c, "b");
        assert!(dvr_of(&out, "news").enabled);
        assert!(dvr_of(&out, "news").sync.is_some());
        for id in ["cam", "enc"] {
            let d = dvr_of(&out, id);
            assert!(!d.enabled && d.sync.is_none(), "{id}: {d:?}");
        }
        assert!(out.stream("live").unwrap().dvr.is_none());
        assert!(records(&c, "b", "news") && !records(&c, "b", "cam"));
        // By category and id, `all` and `none`.
        let c = dvr_config(
            r#"{ "record": { "categories": ["cams"], "ids": ["enc"] } }"#,
            "",
        );
        let out = apply_dvr_policy(&c, "b");
        assert!(!dvr_of(&out, "news").enabled);
        assert!(dvr_of(&out, "cam").enabled && dvr_of(&out, "enc").enabled);
        let none = apply_dvr_policy(&dvr_config(r#"{ "record": "none" }"#, ""), "b");
        assert!(
            none.streams
                .iter()
                .filter_map(|s| s.dvr.as_ref())
                .all(|d| !d.enabled)
        );
        // The part of a stream transcoded inline is chosen by the stream it belongs to.
        let c = dvr_config(r#"{ "record": { "tags": ["important"] } }"#, "");
        assert!(records(&c, "b", "news~source") && !records(&c, "b", "cam~source"));
        // The stream configs themselves are not rewritten.
        assert!(dvr_of(&c, "cam").enabled);
    }

    #[test]
    fn retention_is_a_ceiling() {
        let c = dvr_config(r#"{ "retention_h": 120 }"#, "");
        let out = apply_dvr_policy(&c, "b");
        assert_eq!(dvr_of(&out, "news").retention_h, Some(120), "168 is capped");
        assert_eq!(dvr_of(&out, "enc").retention_h, Some(24), "24 stays");
        assert_eq!(
            dvr_of(&out, "cam").retention_h,
            Some(120),
            "a size-bound archive gets the ceiling"
        );
        assert_eq!(dvr_of(&out, "cam").max_size_gb, Some(10));
        // Idempotent.
        assert_eq!(*apply_dvr_policy(&out, "b"), *out);
    }

    #[test]
    fn without_storage_sync_nothing_is_copied() {
        let c = dvr_config(r#"{ "storage_sync": false }"#, "");
        assert!(!syncs_storage(&c, "b") && syncs_storage(&c, "a"));
        let out = apply_dvr_policy(&c, "b");
        assert!(dvr_of(&out, "news").sync.is_none(), "repair is removed");
        assert!(dvr_of(&out, "news").enabled);
        assert_eq!(
            dvr_of(&out, "cam").sync.as_ref().map(|s| s.mode),
            Some(DvrSyncMode::Proxy),
            "proxy copies nothing and stays"
        );
    }

    #[test]
    fn the_fallback_is_the_nodes_then_the_clusters_then_proxy() {
        let c = dvr_config("null", "");
        assert_eq!(dvr_fallback(&c, "b", "cam"), DvrFallback::Proxy);
        // Nothing written: an encrypted archive is redirected.
        assert_eq!(dvr_fallback(&c, "b", "enc"), DvrFallback::Redirect);
        // Written at the cluster: that, also for an encrypted archive.
        let c = dvr_config("null", r#""dvr_fallback": "off","#);
        assert_eq!(dvr_fallback(&c, "b", "cam"), DvrFallback::Off);
        let c = dvr_config("null", r#""dvr_fallback": "proxy","#);
        assert_eq!(dvr_fallback(&c, "b", "enc"), DvrFallback::Proxy);
        // The node's own wins.
        let c = dvr_config(r#"{ "fallback": "redirect" }"#, r#""dvr_fallback": "off","#);
        assert_eq!(dvr_fallback(&c, "b", "cam"), DvrFallback::Redirect);
        assert_eq!(dvr_fallback(&c, "a", "cam"), DvrFallback::Off);
        let c = dvr_config(r#"{ "fallback": "proxy" }"#, "");
        assert_eq!(dvr_fallback(&c, "b", "enc"), DvrFallback::Proxy);
        // Outside a cluster: off.
        let plain = crate::parse_str(r#"{ "version": 1 }"#).unwrap();
        assert_eq!(dvr_fallback(&plain, "b", "cam"), DvrFallback::Off);
    }

    #[test]
    fn the_merge_applies_the_policy_of_this_node() {
        let c = dvr_config(r#"{ "record": "none" }"#, "");
        let e = crate::effective::merge(&c, &crate::Overlay::default());
        assert!(
            e.config
                .streams
                .iter()
                .filter_map(|s| s.dvr.as_ref())
                .all(|d| !d.enabled)
        );
        // The file is untouched.
        assert!(dvr_of(&e.file, "news").enabled);
        // Without a policy the merge is the file itself.
        let c = dvr_config("null", "");
        assert!(Arc::ptr_eq(
            &crate::effective::merge(&c, &crate::Overlay::default()).config,
            &c
        ));
    }

    #[test]
    fn a_dvr_policy_lands_in_either_spelling_and_travels_in_the_manifest() {
        let mut c = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" } ] },
                "nodes": [ { "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2" } ] }"#,
        )
        .unwrap();
        let policy = NodeDvr {
            storage_sync: Some(false),
            ..NodeDvr::default()
        };
        assert!(set_node_dvrs(&mut c, |id| (id == "b").then(|| policy.clone())));
        assert!(!set_node_dvrs(&mut c, |id| (id == "b").then(|| policy.clone())));
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["nodes"][0]["dvr"]["storage_sync"], false);
        let manifest = crate::shared::Manifest::of(c.cluster.as_ref().unwrap());
        assert_eq!(manifest.node_dvr("b"), Some(policy.clone()));
        let mut other = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "b", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" },
                             { "id": "b", "url": "http://127.0.0.1:2" } ] } }"#,
        )
        .unwrap();
        manifest.write_into(&mut other);
        assert_eq!(node_dvr(&other, "b"), Some(&policy));
        assert!(!syncs_storage(&other, "b"));
    }

    /// Node `b` (this node) of a two-node cluster with transcoding policy `policy` (`null`:
    /// none), a profile `hd` and a stream `tv` transcoded inline with it.
    fn transcoding_config(policy: &str) -> Arc<Config> {
        Arc::new(
            crate::parse_str(&format!(
                r#"{{ "version": 1,
                "transcode_profiles": [ {{ "id": "hd", "hw": "nvenc", "renditions": [
                    {{ "id": "hd", "video": {{ "codec": "h264", "height": 1080, "bitrate_kbps": 6000 }} }},
                    {{ "id": "sd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 900 }} }} ] }} ],
                "cluster": {{ "id": "b", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1" }},
                             {{ "id": "b", "url": "http://127.0.0.1:2", "transcoding": {policy} }} ] }},
                "streams": [
                  {{ "id": "tv", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ],
                     "transcode": {{ "profile": "hd" }} }} ] }}"#
            ))
            .unwrap(),
        )
    }

    #[test]
    fn without_a_transcoding_policy_the_config_is_the_same_arc() {
        let c = transcoding_config("null");
        assert!(Arc::ptr_eq(&apply_transcoding_policy(&c, "b"), &c));
        // The policy of another node does not apply here.
        let c = transcoding_config(r#"{ "profiles": [ { "id": "hd", "hw": "none" } ] }"#);
        assert!(Arc::ptr_eq(&apply_transcoding_policy(&c, "a"), &c));
        // A policy that changes nothing keeps the same Arc, so does one for a missing profile.
        let c = transcoding_config(r#"{ "profiles": [ { "id": "hd", "hw": "nvenc" } ] }"#);
        assert!(Arc::ptr_eq(&apply_transcoding_policy(&c, "b"), &c));
        let c = transcoding_config(r#"{ "profiles": [ { "id": "gone", "hw": "none" } ] }"#);
        assert!(Arc::ptr_eq(&apply_transcoding_policy(&c, "b"), &c));
    }

    #[test]
    fn the_merge_applies_the_transcoding_policy_of_this_node_and_restarts_only_transcoders() {
        let before = transcoding_config("null");
        let after = transcoding_config(
            r#"{ "profiles": [ { "id": "hd", "hw": "none",
                 "rendition_overrides": [ { "id": "hd", "video": { "height": 720, "bitrate_kbps": 3000 } } ] } ] }"#,
        );
        let e = crate::effective::merge(&after, &crate::Overlay::default());
        let p = e.config.transcode_profile("hd").unwrap();
        assert_eq!(p.hw, Some(crate::model::HwKind::None));
        let crate::model::Video::Encode(hd) = &p.renditions[0].video else {
            panic!("hd copies");
        };
        assert_eq!((hd.height, hd.bitrate_kbps), (Some(720), Some(3000)));
        // The file is untouched.
        assert_eq!(
            e.file.transcode_profile("hd").unwrap().hw,
            Some(crate::model::HwKind::Nvenc)
        );
        // The diff of the node's effective configs: the transcoders (and the cluster section,
        // live), no stream and no input.
        let old = crate::effective::merge(&before, &crate::Overlay::default());
        let d = crate::diff::diff(&old.config, &e.config);
        assert_eq!(d.changed_streams().count(), 0, "{:?}", d.streams);
        assert!(
            d.sections
                .iter()
                .all(|s| s.action == crate::diff::SectionAction::Live),
            "{:?}",
            d.sections
        );
        assert!(
            d.sections
                .iter()
                .any(|s| s.fields.contains(&"transcode_profiles".to_owned())),
            "{:?}",
            d.sections
        );
        // The parts of the inline stream are the same: rendition ids never change per node.
        let ids = |c: &Config| c.streams.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&old.config), ids(&e.config));
    }

    #[test]
    fn a_transcoding_policy_lands_in_either_spelling_and_travels_in_the_manifest() {
        let mut c = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" } ] },
                "nodes": [ { "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2" } ] }"#,
        )
        .unwrap();
        let policy: NodeTranscoding = serde_json::from_value(
            serde_json::json!({ "profiles": [ { "id": "hd", "hw": "none" } ] }),
        )
        .unwrap();
        assert!(set_node_transcodings(&mut c, |id| (id == "b").then(|| policy.clone())));
        assert!(!set_node_transcodings(&mut c, |id| (id == "b").then(|| policy.clone())));
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["nodes"][0]["transcoding"]["profiles"][0]["hw"], "none");
        let manifest = crate::shared::Manifest::of(c.cluster.as_ref().unwrap());
        assert_eq!(manifest.node_transcoding("b"), Some(policy.clone()));
        let mut other = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "b", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" },
                             { "id": "b", "url": "http://127.0.0.1:2" } ] } }"#,
        )
        .unwrap();
        manifest.write_into(&mut other);
        assert_eq!(node_transcoding(&other, "b"), Some(&policy));
        // A manifest without it removes it again.
        crate::shared::Manifest::default().write_into(&mut other);
        assert_eq!(node_transcoding(&other, "b"), None);
    }

    #[test]
    fn a_policy_lands_in_either_spelling() {
        let mut c = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" } ] },
                "nodes": [ { "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2" } ] }"#,
        )
        .unwrap();
        let none = NodeSync {
            streams: Some(NodeSelection::None(NoneKeyword::None)),
            ..NodeSync::default()
        };
        assert!(set_node_syncs(&mut c, |id| (id == "b").then(|| none.clone())));
        assert!(!set_node_syncs(&mut c, |id| (id == "b").then(|| none.clone())));
        assert_eq!(node_sync(&c, "b"), Some(&none));
        assert_eq!(node_sync(&c, "a"), None);
        // The policy is written into `nodes[]`, where the node is written.
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["nodes"][0]["sync"]["streams"], "none");
        assert!(json["cluster"]["nodes"][0].get("sync").is_none());
        let back = crate::load::parse_value(&json).unwrap();
        assert_eq!(node_sync(&back, "b"), Some(&none));
    }
}
