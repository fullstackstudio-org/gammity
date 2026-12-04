use std::sync::Arc;

use gammity_config::effective::merge;
use gammity_config::model::Input;
use gammity_config::{Config, Overlay};
use proptest::prelude::*;

use super::*;
use crate::cluster::table::Entry;

/// Nodes `a`..`d`: `in` = a, b (ingest, dvr); `edge` = c, d (deliver); `solo` = a (every
/// role); `gpu` = b, c (transcode).
fn config(streams: serde_json::Value, transcoders: serde_json::Value) -> Config {
    gammity_config::parse_value(&serde_json::json!({
        "version": 1,
        "cluster": {
            "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
            "nodes": [
                { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller", "ingest", "dvr", "deliver", "transcode"] },
                { "id": "b", "url": "http://127.0.0.1:2", "roles": ["ingest", "dvr", "transcode"] },
                { "id": "c", "url": "http://127.0.0.1:3", "roles": ["deliver", "transcode"] },
                { "id": "d", "url": "http://127.0.0.1:4", "roles": ["deliver"] }
            ],
            "groups": [
                { "id": "in", "nodes": ["a", "b"], "roles": ["ingest", "dvr"] },
                { "id": "edge", "nodes": ["c", "d"], "roles": ["deliver"] },
                { "id": "solo", "nodes": ["a"], "roles": ["ingest", "dvr", "deliver"] },
                { "id": "gpu", "nodes": ["b", "c"], "roles": ["transcode"] }
            ]
        },
        "streams": streams,
        "transcoders": transcoders
    }))
    .unwrap()
}

/// A stream with a UDP input, a multicast push output, an HLS output and a DVR section.
fn tv(placement: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": "tv",
        "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.1", "port": 1234 }],
        "outputs": [
            { "type": "udp", "id": "mc", "address": "239.2.2.2", "port": 1234 },
            { "type": "hls", "id": "hls" }
        ],
        "dvr": { "enabled": true, "retention_h": 2 },
        "placement": placement
    })
}

fn table(entries: &[(&str, &str, Option<&str>, bool)]) -> Table {
    let mut t = Table {
        term: 1,
        generation: 5,
        ..Table::default()
    };
    for (job, node, from, exclusive) in entries {
        t.entries.insert(
            (*job).to_owned(),
            Entry {
                node: (*node).to_owned(),
                generation: 3,
                handover_from: from.map(str::to_owned),
                exclusive: *exclusive,
                since_ms: 0,
                fenced_since_ms: None,
                cause: None,
            },
        );
    }
    t
}

fn run(file: &Config, own: &str, table: &Table, fenced_in: bool) -> StageOutput {
    derive(StageInput {
        file,
        own,
        table,
        fenced_in,
    })
}

fn only(out: &StageOutput) -> &StagedStream {
    assert_eq!(out.stage.streams.len(), 1, "{out:#?}");
    &out.stage.streams[0]
}

fn pulls_from(s: &StagedStream) -> Option<(Vec<String>, Option<String>)> {
    match s.stream.inputs.as_slice() {
        [Input::Gammity(g)] => Some((g.from.clone(), g.stage.clone())),
        _ => None,
    }
}

#[test]
fn the_ingest_node_runs_the_inputs_and_the_push_outputs() {
    let file = config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    );
    let t = table(&[("ingest:tv", "a", None, true)]);
    let out = run(&file, "a", &t, true);
    let s = only(&out);
    assert_eq!(s.stage, "ingest");
    assert_eq!(s.jobs, ["ingest:tv"]);
    assert!(pulls_from(s).is_none(), "configured inputs");
    // Not a deliver node: the HLS output runs on the edge.
    assert_eq!(outputs_of(s), [("mc", "udp")]);
    // Without placement.dvr it records where it is ingested.
    assert!(s.stream.dvr.is_some());
    assert_eq!(
        out.gate_rules.get("tv/mc"),
        Some(&GateRule::Job("ingest:tv".to_owned()))
    );
}

#[test]
fn a_deliver_node_pulls_from_the_ingest_group_with_its_viewer_outputs() {
    let file = config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    );
    let t = table(&[("ingest:tv", "a", None, true)]);
    let s = run(&file, "c", &t, true).stage.streams.remove(0);
    assert_eq!(s.stage, "deliver");
    assert!(s.jobs.is_empty());
    assert_eq!(
        pulls_from(&s),
        Some((vec!["in".to_owned()], Some("ingest".to_owned())))
    );
    assert_eq!(outputs_of(&s), [("hls", "hls")]);
    assert!(s.stream.dvr.is_none() && s.stream.scramble.is_none());
    // The derived config of a consumer does not depend on where the ingest runs: a move
    // changes nothing here, the resolver switches provider.
    let moved = table(&[("ingest:tv", "b", None, true)]);
    assert_eq!(run(&file, "c", &moved, true).stage.streams[0], s);
    // A node that neither ingests nor delivers runs nothing.
    assert!(run(&file, "b", &t, true).stage.streams.is_empty());
}

#[test]
fn one_node_holding_every_role_runs_one_local_stream_without_a_hop() {
    let file = config(
        serde_json::json!([tv(serde_json::json!({
            "ingest": "solo", "deliver": ["solo"], "dvr": { "group": "solo", "replicas": 1 }
        }))]),
        serde_json::json!([]),
    );
    let t = table(&[
        ("ingest:tv", "a", None, true),
        ("dvr:tv#1", "a", None, false),
    ]);
    let out = run(&file, "a", &t, true);
    let s = only(&out);
    assert_eq!(s.stage, "ingest");
    assert_eq!(s.jobs, ["dvr:tv#1", "ingest:tv"]);
    assert!(pulls_from(s).is_none());
    assert_eq!(outputs_of(s), [("mc", "udp"), ("hls", "hls")]);
    assert!(s.stream.dvr.is_some());
}

#[test]
fn dvr_replicas_pull_and_record() {
    let file = config(
        serde_json::json!([tv(serde_json::json!({
            "ingest": "in", "deliver": ["edge"], "dvr": { "group": "in", "replicas": 2 }
        }))]),
        serde_json::json!([]),
    );
    let t = table(&[
        ("ingest:tv", "a", None, true),
        ("dvr:tv#1", "a", None, false),
        ("dvr:tv#2", "b", None, false),
    ]);
    let a = run(&file, "a", &t, true).stage.streams.remove(0);
    assert_eq!((a.stage.as_str(), a.jobs.len()), ("ingest", 2));
    assert!(a.stream.dvr.is_some());
    // The replicas repair from each other.
    let sync = a.stream.dvr.as_ref().unwrap().sync.as_ref().unwrap();
    assert_eq!(sync.mode, gammity_config::model::DvrSyncMode::Repair);
    assert_eq!(
        sync.from,
        gammity_config::model::DvrSyncFrom::Upstreams(vec!["in".to_owned()])
    );
    let b = run(&file, "b", &t, true).stage.streams.remove(0);
    assert_eq!(b.stage, "dvr");
    assert_eq!(b.jobs, ["dvr:tv#2"]);
    assert!(pulls_from(&b).is_some() && b.stream.dvr.is_some());
    assert!(b.stream.outputs.is_empty(), "b is no deliver node");
    assert!(
        b.stream.on_demand.is_none(),
        "a recording runs all the time"
    );
    // An edge node does not record.
    let c = run(&file, "c", &t, true).stage.streams.remove(0);
    assert!(c.stream.dvr.is_none());
}

#[test]
fn a_replica_on_a_node_without_storage_sync_repairs_nothing() {
    let mut file = config(
        serde_json::json!([tv(serde_json::json!({
            "ingest": "in", "deliver": ["edge"], "dvr": { "group": "in", "replicas": 2 }
        }))]),
        serde_json::json!([]),
    );
    file.cluster.as_mut().unwrap().nodes[1].dvr = Some(gammity_config::model::NodeDvr {
        storage_sync: Some(false),
        retention_h: Some(1),
        ..gammity_config::model::NodeDvr::default()
    });
    let t = table(&[
        ("ingest:tv", "a", None, true),
        ("dvr:tv#1", "a", None, false),
        ("dvr:tv#2", "b", None, false),
    ]);
    // a still repairs (from the group; the ranking leaves b out as a source).
    let a = run(&file, "a", &t, true).stage.streams.remove(0);
    assert!(a.stream.dvr.as_ref().unwrap().sync.is_some());
    // b records, with no repair.
    let b = run(&file, "b", &t, true).stage.streams.remove(0);
    assert_eq!(b.stage, "dvr");
    assert!(b.stream.dvr.as_ref().unwrap().sync.is_none());
    // The merge on b applies the rest of its policy to the staged stream: the retention cap.
    let file_b = {
        let mut f = file.clone();
        f.cluster.as_mut().unwrap().id = "b".to_owned();
        Arc::new(f)
    };
    let staged = run(&file_b, "b", &t, true);
    let merged = merge(
        &file_b,
        &Overlay {
            stage: staged.stage,
            ..Overlay::default()
        },
    );
    let dvr = merged.config.stream("tv").unwrap().dvr.clone().unwrap();
    assert_eq!(dvr.retention_h, Some(1));
    assert!(dvr.enabled && dvr.sync.is_none());
}

#[test]
fn the_old_node_of_a_handover_keeps_ingesting() {
    let file = config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    );
    let t = table(&[("ingest:tv", "b", Some("a"), false)]);
    assert_eq!(only(&run(&file, "a", &t, true)).stage, "ingest");
    assert_eq!(only(&run(&file, "b", &t, true)).stage, "ingest");
}

#[test]
fn an_output_can_move_to_another_stage() {
    let mut s = tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] }));
    s["outputs"][0]["stage"] = "deliver".into();
    s["outputs"][1]["stage"] = "ingest".into();
    let file = config(serde_json::json!([s]), serde_json::json!([]));
    let t = table(&[("ingest:tv", "a", None, false)]);
    let out = run(&file, "a", &t, true);
    assert_eq!(outputs_of(only(&out)), [("hls", "hls")]);
    assert_eq!(out.gate_rules.get("tv/mc"), Some(&GateRule::Open));
    let edge = run(&file, "c", &t, true);
    assert_eq!(outputs_of(only(&edge)), [("mc", "udp")]);
}

#[test]
fn a_lapsed_fence_gates_push_outputs_but_stops_tuner_jobs() {
    let file = config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    );
    let t = table(&[("ingest:tv", "a", None, true)]);
    // Only push outputs make it exclusive: the stream keeps running, the gate closes.
    assert_eq!(only(&run(&file, "a", &t, false)).stage, "ingest");
    // A tuner job stops while the node is not fenced in.
    let mut tuned = tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] }));
    tuned["inputs"] = serde_json::json!([{ "type": "dvb", "id": "t", "adapter": "sat1" }]);
    let file = config(serde_json::json!([tuned]), serde_json::json!([]));
    assert!(stops_when_fenced(&file.streams[0]));
    assert!(run(&file, "a", &t, false).stage.streams.is_empty());
    assert_eq!(only(&run(&file, "a", &t, true)).stage, "ingest");
    // Its push output is gated like any other.
    assert_eq!(
        run(&file, "a", &t, false).gate_rules.get("tv/mc"),
        Some(&GateRule::Job("ingest:tv".to_owned()))
    );
}

#[test]
fn a_job_that_waits_to_come_here_keeps_its_stream_with_closed_gates() {
    use crate::cluster::table::{Pending, PendingCode};
    let file = config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    );
    let mut t = table(&[]);
    t.pending.insert(
        "ingest:tv".to_owned(),
        Pending {
            code: PendingCode::Fencing,
            message: String::new(),
            node: None,
            after_generation: 0,
            target: Some("a".to_owned()),
            since_ms: 0,
        },
    );
    // After a controller change: the stream keeps running on its node (no restart), the job
    // is not reported and the gate stays closed (the job is not in the table).
    let out = run(&file, "a", &t, false);
    let s = only(&out);
    assert_eq!(s.stage, "ingest");
    assert!(s.jobs.is_empty());
    assert!(run(&file, "b", &t, true).stage.streams.is_empty());
    // Not for a tuner job: two tuners must not run while the job is fenced.
    let mut tuned = tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] }));
    tuned["inputs"] = serde_json::json!([{ "type": "dvb", "id": "t", "adapter": "sat1" }]);
    let file = config(serde_json::json!([tuned]), serde_json::json!([]));
    assert!(run(&file, "a", &t, true).stage.streams.is_empty());
}

#[test]
fn transcoders_run_on_their_node_with_their_renditions() {
    let file = config(
        serde_json::json!([
            tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] })),
            { "id": "tv-720", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "ladder", "rendition": "720" }],
              "outputs": [{ "type": "hls", "id": "hls" }] }
        ]),
        serde_json::json!([{ "id": "ladder", "source": "tv", "placement": { "group": "gpu" },
            "renditions": [{ "id": "720", "video": { "codec": "h264", "height": 720 } }] }]),
    );
    let t = table(&[
        ("ingest:tv", "a", None, false),
        ("transcode:ladder", "b", None, false),
    ]);
    let b = run(&file, "b", &t, true);
    assert_eq!(b.stage.transcoders, ["ladder"]);
    let ids: Vec<(&str, &str)> = b
        .stage
        .streams
        .iter()
        .map(|s| (s.stream.id.as_str(), s.stage.as_str()))
        .collect();
    // The source is pulled where the transcoder runs; the rendition runs there.
    assert_eq!(ids, [("tv", "deliver"), ("tv-720", "transcode")]);
    assert!(b.stage.streams[0].stream.outputs.is_empty());
    // An edge node pulls the rendition from the transcode group.
    let c = run(&file, "c", &t, true);
    assert!(c.stage.transcoders.is_empty());
    let r = c
        .stage
        .streams
        .iter()
        .find(|s| s.stream.id == "tv-720")
        .unwrap();
    assert_eq!(
        pulls_from(r),
        Some((vec!["gpu".to_owned()], Some("transcode".to_owned())))
    );
    // Elsewhere neither runs.
    let a = run(&file, "a", &t, true);
    assert!(a.stage.streams.iter().all(|s| s.stream.id != "tv-720"));
}

#[test]
fn streams_without_placement_and_servers_without_a_cluster_are_untouched() {
    let mut file = config(
        serde_json::json!([{ "id": "plain", "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.1", "port": 1 }] }]),
        serde_json::json!([]),
    );
    let t = table(&[]);
    assert_eq!(run(&file, "a", &t, true), StageOutput::default());
    let file_arc = Arc::new(file.clone());
    assert!(Arc::ptr_eq(
        &merge(&file_arc, &Overlay::default()).config,
        &file_arc
    ));
    file.cluster = None;
    assert_eq!(run(&file, "a", &t, true), StageOutput::default());
}

#[test]
fn the_merge_runs_only_what_is_staged() {
    let file = Arc::new(config(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
    ));
    // Before any table: nothing placed runs (fail closed).
    let e = merge(&file, &Overlay::default());
    assert!(!e.config.streams[0].enabled);
    let t = table(&[("ingest:tv", "a", None, true)]);
    let stage = run(&file, "c", &t, true).stage;
    let e = merge(
        &file,
        &Overlay {
            stage,
            ..Overlay::default()
        },
    );
    let s = &e.config.streams[0];
    assert!(s.enabled && matches!(s.inputs[0], Input::Gammity(_)));
    assert_eq!(e.markers.staged("tv").unwrap().stage, "deliver");
    assert!(
        e.file.streams[0]
            .inputs
            .iter()
            .all(|i| !matches!(i, Input::Gammity(_)))
    );
}

proptest! {
    /// For any table: at most one node runs the ingest of a stream (or two during a
    /// non-exclusive handover), every deliver node gets the viewer outputs exactly once, a
    /// pull never targets a group of the node's own stage, and derivation is deterministic.
    #[test]
    fn derivation_is_total_and_consistent(
        ingest in prop::option::of(0usize..4),
        handover in prop::option::of(0usize..4),
        dvr in prop::collection::vec(0usize..4, 0..3),
        exclusive in any::<bool>(),
        fenced_in in any::<bool>(),
    ) {
        let nodes = ["a", "b", "c", "d"];
        let file = config(
            serde_json::json!([tv(serde_json::json!({
                "ingest": "in", "deliver": ["edge"], "dvr": { "group": "in", "replicas": 2 }
            }))]),
            serde_json::json!([]),
        );
        let mut entries: Vec<(String, &str, Option<&str>, bool)> = Vec::new();
        if let Some(i) = ingest {
            let from = handover.filter(|h| *h != i && !exclusive).map(|h| nodes[h]);
            entries.push(("ingest:tv".to_owned(), nodes[i], from, exclusive));
        }
        for (n, node) in dvr.iter().enumerate() {
            entries.push((format!("dvr:tv#{}", n + 1), nodes[*node], None, false));
        }
        let refs: Vec<(&str, &str, Option<&str>, bool)> =
            entries.iter().map(|(j, n, f, e)| (j.as_str(), *n, *f, *e)).collect();
        let t = table(&refs);
        let mut ingesting = 0;
        for own in nodes {
            let out = run(&file, own, &t, fenced_in);
            prop_assert_eq!(&out, &run(&file, own, &t, fenced_in));
            prop_assert!(out.stage.streams.len() <= 1);
            let deliver = own == "c" || own == "d";
            match out.stage.streams.first() {
                Some(s) if s.stage == "ingest" => {
                    ingesting += 1;
                    prop_assert!(s.jobs.contains(&"ingest:tv".to_owned()));
                    prop_assert!(pulls_from(s).is_none());
                }
                Some(s) => {
                    prop_assert_eq!(
                        pulls_from(s),
                        Some((vec!["in".to_owned()], Some("ingest".to_owned())))
                    );
                    let hls = s.stream.outputs.iter().filter(|o| o.id() == "hls").count();
                    prop_assert_eq!(hls, usize::from(deliver));
                    prop_assert!(s.stream.outputs.iter().all(|o| o.id() != "mc"));
                }
                None => prop_assert!(!deliver),
            }
            // The gate of the push output follows the ingest job.
            prop_assert_eq!(
                out.gate_rules.get("tv/mc"),
                Some(&GateRule::Job("ingest:tv".to_owned()))
            );
        }
        let limit = if handover.is_some() && !exclusive { 2 } else { 1 };
        prop_assert!(ingesting <= limit);
    }
}

#[test]
fn an_hls_output_that_uploads_is_a_push_output_of_the_ingest() {
    let mut s = tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] }));
    s["outputs"] = serde_json::json!([
        { "type": "hls", "id": "cdn", "push": { "url": "https://origin.example/live" } },
        { "type": "hls", "id": "hls" },
        { "type": "rtmp", "id": "play", "mode": "listener", "name": "tv" }
    ]);
    let file = config(serde_json::json!([s]), serde_json::json!([]));
    let t = table(&[("ingest:tv", "a", None, true)]);
    let a = run(&file, "a", &t, true);
    assert_eq!(outputs_of(only(&a)), [("cdn", "hls")]);
    assert_eq!(
        a.gate_rules.get("tv/cdn"),
        Some(&GateRule::Job("ingest:tv".to_owned()))
    );
    // An RTMP listener is not a push output: it serves players on every deliver node.
    assert!(!a.gate_rules.contains_key("tv/play"));
    let c = run(&file, "c", &t, true);
    assert_eq!(outputs_of(only(&c)), [("hls", "hls"), ("play", "rtmp")]);
}

#[test]
fn a_dvr_replica_moving_off_a_deliver_node_does_not_flip_on_demand() {
    let mut s = tv(serde_json::json!({
        "ingest": "in", "deliver": ["edge"], "dvr": { "group": "edge", "replicas": 1 }
    }));
    s["on_demand"] = serde_json::json!({});
    let file = config(serde_json::json!([s]), serde_json::json!([]));
    let with = table(&[
        ("ingest:tv", "a", None, true),
        ("dvr:tv#1", "c", None, false),
    ]);
    let without = table(&[
        ("ingest:tv", "a", None, true),
        ("dvr:tv#1", "d", None, false),
    ]);
    let c1 = run(&file, "c", &with, true).stage.streams.remove(0);
    let c2 = run(&file, "c", &without, true).stage.streams.remove(0);
    assert!(c1.stream.on_demand.is_none() && c2.stream.on_demand.is_none());
    assert_eq!(
        gammity_config::diff::stream_change(&c1.stream, &c2.stream),
        gammity_config::StreamChange::ReconcileOutputs
    );
}

/// [`config`] with multiplexes.
fn with_muxes(
    streams: serde_json::Value,
    transcoders: serde_json::Value,
    muxes: serde_json::Value,
) -> Config {
    let mut c = config(streams, transcoders);
    c.multiplexes = serde_json::from_value(muxes).unwrap();
    c
}

/// A multiplex `m` with a UDP push and an HTTP-TS output, services from `streams`.
fn mux(streams: &[&str], extra: serde_json::Value) -> serde_json::Value {
    let mut m = serde_json::json!({
        "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000,
        "network_id": 1, "network_name": "n",
        "services": streams.iter().enumerate()
            .map(|(i, s)| serde_json::json!({ "stream": s, "service_id": i + 1 }))
            .collect::<Vec<_>>(),
        "outputs": [
            { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 },
            { "type": "http_ts", "id": "play" }
        ]
    });
    for (k, v) in extra.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

#[test]
fn a_placed_multiplex_runs_on_its_node_and_pulls_its_sources() {
    let unplaced = serde_json::json!({
        "id": "local", "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.3", "port": 1234 }]
    });
    let elsewhere = serde_json::json!({
        "id": "far", "on_demand": {},
        "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.4", "port": 1234 }],
        "outputs": [{ "type": "udp", "id": "mc", "address": "239.2.2.4", "port": 1234 }],
        "cluster": { "nodes": ["a"] }
    });
    let file = with_muxes(
        serde_json::json!([
            tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] })),
            unplaced,
            elsewhere
        ]),
        serde_json::json!([]),
        serde_json::json!([mux(
            &["tv", "local", "far"],
            serde_json::json!({ "placement": { "group": "edge" } })
        )]),
    );
    let t = table(&[("ingest:tv", "a", None, true), ("mux:m", "d", None, true)]);
    // The multiplex runs on d; the gate of its push output follows its job.
    let out = run(&file, "d", &t, true);
    assert_eq!(out.stage.muxes.len(), 1);
    assert_eq!(out.stage.muxes[0].id, "m");
    assert_eq!(out.stage.muxes[0].jobs, ["mux:m"]);
    assert_eq!(
        out.gate_rules.get("mux:m/mc"),
        Some(&GateRule::Job("mux:m".to_owned()))
    );
    assert!(!out.gate_rules.contains_key("mux:m/play"));
    // tv is pulled from the ingest group (d delivers it anyway); far is pulled from the node
    // that runs it, without its own outputs and all the time; local runs here as it is.
    let tv = out
        .stage
        .streams
        .iter()
        .find(|s| s.stream.id == "tv")
        .unwrap();
    assert_eq!(
        pulls_from(tv),
        Some((vec!["in".to_owned()], Some("ingest".to_owned())))
    );
    assert!(
        format!("{:?}", tv.origin).contains("multiplex source"),
        "{tv:?}"
    );
    let far = out
        .stage
        .streams
        .iter()
        .find(|s| s.stream.id == "far")
        .unwrap();
    assert_eq!(
        pulls_from(far),
        Some((vec!["a".to_owned()], Some("any".to_owned())))
    );
    assert!(far.stream.outputs.is_empty());
    assert!(far.stream.on_demand.is_none());
    assert!(
        far.stream.dvr.is_none(),
        "no archive where a multiplex reads it"
    );
    assert!(!out.stage.streams.iter().any(|s| s.stream.id == "local"));
    // On c (also in the group, not assigned) the multiplex does not run, and nothing is
    // pulled for it.
    let out = run(&file, "c", &t, true);
    assert!(out.stage.muxes.is_empty());
    assert!(!out.stage.streams.iter().any(|s| s.stream.id == "far"));
    assert_eq!(
        out.gate_rules.get("mux:m/mc"),
        Some(&GateRule::Job("mux:m".to_owned())),
        "every node knows the rule"
    );
    // The merge: disabled where it does not run, enabled where it does.
    let file = Arc::new(file);
    let on_c = merge(
        &file,
        &Overlay {
            stage: run(&file, "c", &t, true).stage,
            ..Overlay::default()
        },
    );
    assert!(!on_c.config.multiplex("m").unwrap().enabled);
    let on_d = merge(
        &file,
        &Overlay {
            stage: run(&file, "d", &t, true).stage,
            ..Overlay::default()
        },
    );
    assert!(on_d.config.multiplex("m").unwrap().enabled);
    assert_eq!(on_d.markers.staged_muxes["m"].jobs, ["mux:m"]);
    assert!(on_d.config.stream("far").unwrap().enabled);
}

#[test]
fn a_multiplex_on_the_ingest_node_reads_the_stream_locally() {
    let file = with_muxes(
        serde_json::json!([tv(
            serde_json::json!({ "ingest": "in", "deliver": ["edge"] })
        )]),
        serde_json::json!([]),
        serde_json::json!([mux(
            &["tv"],
            serde_json::json!({ "placement": { "group": "in" } })
        )]),
    );
    let t = table(&[("ingest:tv", "a", None, true), ("mux:m", "a", None, true)]);
    let out = run(&file, "a", &t, true);
    assert_eq!(out.stage.muxes.len(), 1);
    let s = only(&out);
    assert_eq!(s.stage, "ingest");
    assert!(pulls_from(s).is_none());
}

#[test]
fn a_multiplex_with_simulcrypt_stops_when_its_node_is_not_fenced_in() {
    let mut m = mux(
        &["tv"],
        serde_json::json!({ "placement": { "group": "in" } }),
    );
    m["services"][0]["scramble"] = serde_json::json!({ "cas": [{ "id": "c1" }] });
    let file = with_muxes(
        serde_json::json!([tv(serde_json::json!({ "ingest": "in" }))]),
        serde_json::json!([]),
        serde_json::json!([m]),
    );
    let t = table(&[("ingest:tv", "a", None, true), ("mux:m", "b", None, true)]);
    assert_eq!(run(&file, "b", &t, true).stage.muxes.len(), 1);
    assert!(run(&file, "b", &t, false).stage.muxes.is_empty());
    // A gated-only multiplex keeps running with its gate closed.
    let file = with_muxes(
        serde_json::json!([tv(serde_json::json!({ "ingest": "in" }))]),
        serde_json::json!([]),
        serde_json::json!([mux(
            &["tv"],
            serde_json::json!({ "placement": { "group": "in" } })
        )]),
    );
    assert_eq!(run(&file, "b", &t, false).stage.muxes.len(), 1);
}

#[test]
fn a_rendition_stream_is_pulled_for_a_multiplex_from_the_transcode_group() {
    let hd = serde_json::json!({
        "id": "tv-hd",
        "inputs": [{ "type": "transcode", "id": "r", "transcoder": "ladder", "rendition": "hd" }]
    });
    let file = with_muxes(
        serde_json::json!([tv(serde_json::json!({ "ingest": "in" })), hd]),
        serde_json::json!([{ "id": "ladder", "source": "tv", "placement": { "group": "gpu" },
            "renditions": [{ "id": "hd", "video": { "codec": "h264", "height": 720 } }] }]),
        serde_json::json!([mux(
            &["tv-hd"],
            serde_json::json!({ "placement": { "group": "in" } })
        )]),
    );
    let t = table(&[
        ("ingest:tv", "a", None, false),
        ("transcode:ladder", "c", None, false),
        ("mux:m", "b", None, true),
    ]);
    let out = run(&file, "b", &t, true);
    let r = out
        .stage
        .streams
        .iter()
        .find(|s| s.stream.id == "tv-hd")
        .unwrap();
    assert_eq!(
        pulls_from(r),
        Some((vec!["gpu".to_owned()], Some("transcode".to_owned())))
    );
    assert!(
        r.stream.dvr.is_none(),
        "no archive where a multiplex reads it"
    );
    assert!(r.stream.outputs.is_empty());
}

#[test]
fn a_multiplex_named_to_one_node_runs_there_unfenced() {
    let file = with_muxes(
        serde_json::json!([tv(serde_json::json!({ "ingest": "in" }))]),
        serde_json::json!([]),
        serde_json::json!([mux(
            &["tv"],
            serde_json::json!({ "cluster": { "nodes": ["c"] } })
        )]),
    );
    let t = table(&[("ingest:tv", "a", None, true)]);
    for own in ["a", "c"] {
        let mut file = file.clone();
        file.cluster.as_mut().unwrap().id = own.to_owned();
        let file = Arc::new(file);
        let out = run(&file, own, &t, false);
        assert!(out.stage.muxes.is_empty(), "not a placed multiplex");
        assert!(out.gate_rules.keys().all(|k| !k.starts_with("mux:")));
        let merged = merge(
            &file,
            &Overlay {
                stage: out.stage,
                ..Overlay::default()
            },
        );
        assert_eq!(
            merged.config.multiplex("m").unwrap().enabled,
            own == "c",
            "runs on its node only, fence or not"
        );
        assert!(merged.markers.staged_muxes.is_empty());
    }
}

#[test]
fn a_deliver_node_in_the_multiplex_group_does_not_flip_on_demand_when_it_moves() {
    let mut s = tv(serde_json::json!({ "ingest": "in", "deliver": ["edge"] }));
    s["on_demand"] = serde_json::json!({});
    s["dvr"] = serde_json::Value::Null;
    let file = with_muxes(
        serde_json::json!([s]),
        serde_json::json!([]),
        serde_json::json!([mux(
            &["tv"],
            serde_json::json!({ "placement": { "group": "edge" } })
        )]),
    );
    let with = table(&[("ingest:tv", "a", None, true), ("mux:m", "c", None, true)]);
    let without = table(&[("ingest:tv", "a", None, true), ("mux:m", "d", None, true)]);
    let pulled = |t: &Table| {
        run(&file, "c", t, true)
            .stage
            .streams
            .into_iter()
            .find(|s| s.stream.id == "tv")
            .unwrap()
    };
    let (c1, c2) = (pulled(&with), pulled(&without));
    assert!(c1.stream.on_demand.is_none() && c2.stream.on_demand.is_none());
    assert_eq!(c1.stream, c2.stream, "the move changes nothing on c");
}

#[test]
fn a_placed_multiplex_with_only_a_scrambled_service_is_fenced_like_a_tuner_job() {
    let mut m = mux(
        &["tv"],
        serde_json::json!({ "placement": { "group": "in" } }),
    );
    m["outputs"] = serde_json::json!([{ "type": "http_ts", "id": "play" }]);
    m["services"][0]["scramble"] = serde_json::json!({ "cas": [{ "id": "c1" }] });
    let file = with_muxes(
        serde_json::json!([tv(serde_json::json!({ "ingest": "in" }))]),
        serde_json::json!([]),
        serde_json::json!([m]),
    );
    let t = table(&[("ingest:tv", "a", None, true), ("mux:m", "b", None, true)]);
    assert_eq!(run(&file, "b", &t, true).stage.muxes.len(), 1);
    assert!(run(&file, "b", &t, false).stage.muxes.is_empty());
}

// ---- inline transcoding (AD-75) --------------------------------------------------------

/// Nodes `a`..`d`: `in` = a (ingest), `gpu` = b (transcode), `edge` = c (deliver), `arch` = d
/// (dvr), `all` = a (every role). One stream `tv` transcoded inline into `hd` (primary) and
/// `sd`, with a multicast push output, an HLS ladder, an archive and `extra` outputs.
fn inline_file(placement: serde_json::Value, extra_outputs: serde_json::Value) -> Config {
    let mut outputs = vec![
        serde_json::json!({ "type": "udp", "id": "mc", "address": "239.255.2.2", "port": 1234 }),
        serde_json::json!({ "type": "hls", "id": "hls" }),
    ];
    outputs.extend(extra_outputs.as_array().cloned().unwrap_or_default());
    gammity_config::parse_value(&serde_json::json!({
        "version": 1,
        "cluster": {
            "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
            "nodes": [
                { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller", "ingest", "dvr", "deliver", "transcode"] },
                { "id": "b", "url": "http://127.0.0.1:2", "roles": ["transcode"] },
                { "id": "c", "url": "http://127.0.0.1:3", "roles": ["deliver"] },
                { "id": "d", "url": "http://127.0.0.1:4", "roles": ["dvr"] }
            ],
            "groups": [
                { "id": "in", "nodes": ["a"], "roles": ["ingest", "transcode"] },
                { "id": "gpu", "nodes": ["b"], "roles": ["transcode"] },
                { "id": "edge", "nodes": ["c"], "roles": ["deliver"] },
                { "id": "arch", "nodes": ["d"], "roles": ["dvr"] },
                { "id": "all", "nodes": ["a"], "roles": ["ingest", "dvr", "deliver", "transcode"] }
            ]
        },
        "streams": [{
            "id": "tv",
            "inputs": [{ "type": "udp", "id": "in", "address": "239.255.1.1", "port": 1234 }],
            "outputs": outputs,
            "dvr": { "enabled": true, "retention_h": 2 },
            "transcode": {
                "renditions": [
                    { "id": "hd", "video": { "codec": "h264", "height": 720 } },
                    { "id": "sd", "video": { "codec": "h264", "height": 360 } }
                ]
            },
            "placement": placement
        }]
    }))
    .unwrap()
}

/// `(stream id, stage, jobs)` of everything staged, by id.
fn staged(out: &StageOutput) -> Vec<(String, String, Vec<String>)> {
    let mut v: Vec<(String, String, Vec<String>)> = out
        .stage
        .streams
        .iter()
        .map(|s| (s.stream.id.clone(), s.stage.clone(), s.jobs.clone()))
        .collect();
    v.sort();
    v
}

fn find<'o>(out: &'o StageOutput, id: &str) -> &'o StagedStream {
    out.stage
        .streams
        .iter()
        .find(|s| s.stream.id == id)
        .unwrap_or_else(|| panic!("{id} is not staged: {out:#?}"))
}

fn s(v: &str) -> String {
    v.to_owned()
}

#[test]
fn one_node_holding_every_role_runs_the_whole_inline_chain_without_a_hop() {
    // Without transcode.placement the transcoder runs in the ingest group.
    let file = inline_file(
        serde_json::json!({ "ingest": "all", "deliver": ["all"] }),
        serde_json::json!([]),
    );
    let t = table(&[
        ("ingest:tv~source", "a", None, false),
        ("transcode:tv~transcode", "a", None, true),
    ]);
    let out = run(&file, "a", &t, true);
    assert_eq!(out.stage.transcoders, ["tv~transcode"]);
    assert_eq!(
        staged(&out),
        [
            (s("tv"), s("transcode"), vec![s("transcode:tv~transcode")]),
            (
                s("tv~sd"),
                s("transcode"),
                vec![s("transcode:tv~transcode")]
            ),
            (s("tv~source"), s("ingest"), vec![s("ingest:tv~source")]),
        ]
    );
    // No link hop anywhere: every part reads what it reads standalone.
    assert!(out.stage.streams.iter().all(|s| pulls_from(s).is_none()));
    let tv = find(&out, "tv");
    assert_eq!(outputs_of(tv), [("mc", "udp"), ("hls", "hls")]);
    // It records where it is transcoded (no placement.dvr).
    assert!(tv.stream.dvr.is_some());
    // The source part has no outputs of its own.
    assert!(find(&out, "tv~source").stream.outputs.is_empty());
    // The push output of the stream follows the transcode job.
    assert_eq!(
        out.gate_rules.get("tv/mc"),
        Some(&GateRule::Job("transcode:tv~transcode".to_owned()))
    );
    // The merge runs every part, the file stays as it is.
    let file = Arc::new(file);
    let e = merge(
        &file,
        &Overlay {
            stage: out.stage.clone(),
            ..Overlay::default()
        },
    );
    for id in ["tv", "tv~source", "tv~sd"] {
        let s = e.config.stream(id).unwrap();
        assert!(s.enabled, "{id}");
        assert!(
            s.inputs.iter().all(|i| !matches!(i, Input::Gammity(_))),
            "{id}"
        );
    }
    assert!(
        e.config
            .transcoders
            .iter()
            .any(|t| t.id == "tv~transcode" && t.enabled)
    );
    assert_eq!(e.markers.staged("tv~source").unwrap().stage, "ingest");
    assert!(e.file.streams[0].transcode.is_some());
}

#[test]
fn an_inline_stream_ingests_transcodes_delivers_and_records_on_four_nodes() {
    let mut file = inline_file(
        serde_json::json!({ "ingest": "in", "deliver": ["edge"], "dvr": { "group": "arch" } }),
        serde_json::json!([]),
    );
    file.streams[0].transcode.as_mut().unwrap().placement =
        Some(gammity_config::model::TranscoderPlacement {
            group: "gpu".to_owned(),
            priority: 0,
            cpu: None,
            zone: None,
            gpu_upgrade: true,
        });
    let t = table(&[
        ("ingest:tv~source", "a", None, false),
        ("transcode:tv~transcode", "b", None, true),
        ("dvr:tv~source#1", "d", None, false),
    ]);
    // a ingests the untranscoded source and sends nothing itself.
    let a = run(&file, "a", &t, true);
    assert_eq!(
        staged(&a),
        [(s("tv~source"), s("ingest"), vec![s("ingest:tv~source")])]
    );
    let src = find(&a, "tv~source");
    assert!(pulls_from(src).is_none() && src.stream.outputs.is_empty());
    assert!(src.stream.dvr.is_none());
    // b transcodes: it pulls the source from the ingest group and runs the renditions.
    let b = run(&file, "b", &t, true);
    assert_eq!(b.stage.transcoders, ["tv~transcode"]);
    assert_eq!(
        staged(&b),
        [
            (s("tv"), s("transcode"), vec![s("transcode:tv~transcode")]),
            (
                s("tv~sd"),
                s("transcode"),
                vec![s("transcode:tv~transcode")]
            ),
            (s("tv~source"), s("deliver"), vec![]),
        ]
    );
    assert_eq!(
        pulls_from(find(&b, "tv~source")),
        Some((vec![s("in")], Some(s("ingest"))))
    );
    assert!(find(&b, "tv~source").stream.on_demand.is_none());
    // The archive is recorded on the DVR node, not where it is transcoded.
    assert!(find(&b, "tv").stream.dvr.is_none());
    // c delivers the ladder: both renditions from the transcode group, never the source.
    let c = run(&file, "c", &t, true);
    assert_eq!(
        staged(&c),
        [
            (s("tv"), s("deliver"), vec![]),
            (s("tv~sd"), s("deliver"), vec![]),
        ]
    );
    for id in ["tv", "tv~sd"] {
        assert_eq!(
            pulls_from(find(&c, id)),
            Some((vec![s("gpu")], Some(s("transcode")))),
            "{id}"
        );
    }
    assert_eq!(outputs_of(find(&c, "tv")), [("hls", "hls")]);
    assert!(
        find(&c, "tv").stream.dvr.is_none(),
        "a deliver node does not record"
    );
    // d records the primary rendition, pulled from the transcode group.
    let d = run(&file, "d", &t, true);
    assert_eq!(
        staged(&d),
        [(s("tv"), s("dvr"), vec![s("dvr:tv~source#1")])]
    );
    let rec = find(&d, "tv");
    assert_eq!(
        pulls_from(rec),
        Some((vec![s("gpu")], Some(s("transcode"))))
    );
    assert!(rec.stream.dvr.is_some() && rec.stream.outputs.is_empty());
    // A move of the transcoder changes nothing for the consumers (the resolver follows it).
    let moved = table(&[
        ("ingest:tv~source", "a", None, false),
        ("transcode:tv~transcode", "a", None, true),
        ("dvr:tv~source#1", "d", None, false),
    ]);
    assert_eq!(run(&file, "c", &moved, true), c);
    assert_eq!(run(&file, "d", &moved, true).stage, d.stage);
}

#[test]
fn a_deliver_node_pulls_the_source_only_for_an_output_bound_to_it() {
    let file = inline_file(
        serde_json::json!({ "ingest": "in", "deliver": ["edge"] }),
        serde_json::json!([{ "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/tv-orig" }]),
    );
    let t = table(&[
        ("ingest:tv~source", "a", None, false),
        ("transcode:tv~transcode", "a", None, true),
    ]);
    let c = run(&file, "c", &t, true);
    let src = find(&c, "tv~source");
    assert_eq!(src.stage, "deliver");
    assert_eq!(pulls_from(src), Some((vec![s("in")], Some(s("ingest")))));
    assert_eq!(outputs_of(src), [("orig", "http_ts")]);
    // The transcoder defaults to the ingest group, so the renditions come from there too.
    assert_eq!(
        pulls_from(find(&c, "tv")),
        Some((vec![s("in")], Some(s("transcode"))))
    );
}
