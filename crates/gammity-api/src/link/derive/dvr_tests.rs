//! Tests of the relayed catch-up in the derivation (task 15L.8): when the `dvr` section
//! appears and disappears, who wins, and what restarts (nothing).

use std::sync::Arc;

use gammity_config::diff::StreamChange;
use gammity_config::model::{Config, DvrSyncMode};
use gammity_config::{Part, effective};

use super::*;
use crate::dto::{LinkCatalogueEntry, LinkDescriptor, LinkDvrBlock, LinkStreamMeta};

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn config(mirrors: &str, streams: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1, "link": {{ "upstreams": [
            {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }}
        ], "mirrors": {mirrors} }}, "streams": {streams} }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn described(id: &str, dvr: bool) -> Arc<LinkDescriptor> {
    Arc::new(LinkDescriptor {
        v: 1,
        generation: 1,
        stream: LinkStreamMeta {
            id: id.to_owned(),
            ..LinkStreamMeta::default()
        },
        dvr: dvr.then(|| LinkDvrBlock {
            state: "recording".to_owned(),
            ranges: vec![(1_796_000_000, 1_796_040_000)],
            segment_s: 6,
            base: format!("/link/v1/streams/{id}/dvr/"),
            ..LinkDvrBlock::default()
        }),
        ..LinkDescriptor::default()
    })
}

fn snapshot(descriptors: &[(&str, Arc<LinkDescriptor>)]) -> LinkSnapshot {
    let mut snap = LinkSnapshot::default();
    snap.upstreams.insert(
        "hq".to_owned(),
        UpstreamSnapshot {
            up: true,
            url: "https://hq.example.net/".into(),
            descriptors: descriptors
                .iter()
                .map(|(id, d)| ((*id).to_owned(), Arc::clone(d)))
                .collect(),
            ..UpstreamSnapshot::default()
        },
    );
    snap
}

fn input(extra: &str) -> String {
    format!(r#""inputs": [{{ "type": "gammity", "id": "g", "from": ["hq"] {extra} }}]"#)
}

fn run(file: &Arc<Config>, snap: &LinkSnapshot) -> effective::Effective {
    effective::merge(file, &derive(file, snap, &DeriveExtra::default()))
}

#[test]
fn an_upstream_archive_adds_a_relayed_section_and_restarts_nothing() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }},
                {{ "id": "nodvr", {} }},
                {{ "id": "optout", {} }},
                {{ "id": "mirror", {} }},
                {{ "id": "off", "enabled": false, {} }}]"#,
            input(""),
            input(""),
            input(r#", "mirror": { "dvr": "off" }"#),
            input(r#", "mirror": { "dvr": "mirror" }"#),
            input(""),
        ),
    );
    let snap = snapshot(&[
        ("ch1", described("ch1", true)),
        ("nodvr", described("nodvr", false)),
        ("optout", described("optout", true)),
        ("mirror", described("mirror", true)),
        ("off", described("off", true)),
    ]);
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    let derived: Vec<&str> = overlay
        .parts
        .iter()
        .filter(|p| matches!(p.part, Part::Dvr(_)))
        .map(|p| p.stream.as_str())
        .collect();
    // Only where the upstream shares catch-up, the input relays (or mirrors) it and the
    // stream runs.
    assert_eq!(derived, vec!["ch1", "mirror"]);

    let e = effective::merge(&file, &overlay);
    let dvr = e.config.stream("ch1").unwrap().dvr.clone().unwrap();
    assert!(!dvr.enabled, "a relayed archive records nothing here");
    assert!(dvr.proxies() && dvr.serves());
    let sync = dvr.sync.unwrap();
    assert!(sync.from.is_input());
    assert_eq!(sync.mode, DvrSyncMode::Proxy);
    assert!(e.config.stream("nodvr").unwrap().dvr.is_none());
    assert!(e.config.stream("optout").unwrap().dvr.is_none());
    // `mirror.dvr: "mirror"` keeps a copy here (task 15L.9): an archive of its own, filled by
    // the mirror, kept a week when the upstream names no retention.
    let mirror = e.config.stream("mirror").unwrap().dvr.clone().unwrap();
    assert!(mirror.enabled && mirror.mirrors() && !mirror.records() && !mirror.proxies());
    assert_eq!(mirror.retention_h, Some(MIRROR_RETENTION_H));
    assert!(mirror.sync.unwrap().from.is_input());
    assert!(file.stream("ch1").unwrap().dvr.is_none(), "the file stays");
    // A new section is the only change: no stream restarts.
    let d = gammity_config::diff(&file, &e.config);
    assert_eq!(d.stream("ch1"), Some(StreamChange::ReconcileOutputs));
    assert_eq!(d.stream("nodvr"), Some(StreamChange::Unchanged));
}

#[test]
fn an_archive_that_goes_away_upstream_removes_the_section_again() {
    let file = config("[]", &format!(r#"[{{ "id": "ch1", {} }}]"#, input("")));
    let with = run(&file, &snapshot(&[("ch1", described("ch1", true))]));
    let without = run(&file, &snapshot(&[("ch1", described("ch1", false))]));
    assert!(with.config.stream("ch1").unwrap().dvr.is_some());
    assert!(without.config.stream("ch1").unwrap().dvr.is_none());
    assert_eq!(
        gammity_config::diff(&with.config, &without.config).stream("ch1"),
        Some(StreamChange::ReconcileOutputs)
    );
}

#[test]
fn a_local_dvr_section_wins() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {}, "dvr": {{ "retention_h": 24 }} }}]"#,
            input("")
        ),
    );
    let e = run(&file, &snapshot(&[("ch1", described("ch1", true))]));
    let dvr = e.config.stream("ch1").unwrap().dvr.clone().unwrap();
    assert!(dvr.enabled && dvr.sync.is_none());
}

#[test]
fn a_derived_mirror_keeps_what_the_upstream_keeps() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }}]"#,
            input(r#", "mirror": { "dvr": "mirror" }"#)
        ),
    );
    let mut d = (*described("ch1", true)).clone();
    if let Some(b) = d.dvr.as_mut() {
        b.retention_h = Some(48);
        // Not shared as a raw archive: derived all the same (the mirror reports
        // `not_shared` and never relays instead).
        b.mirror = false;
    }
    let e = run(&file, &snapshot(&[("ch1", Arc::new(d))]));
    let dvr = e.config.stream("ch1").unwrap().dvr.clone().unwrap();
    assert!(dvr.mirrors() && dvr.enabled);
    assert_eq!(dvr.retention_h, Some(48));
    let issues = gammity_config::validate(&e.config);
    assert!(
        !gammity_config::has_errors(&issues),
        "a derived mirror is a valid section: {issues:?}"
    );
}

#[test]
fn the_streams_of_a_mirror_rule_relay_unless_the_rule_has_a_dvr() {
    let entry = |id: &str| LinkCatalogueEntry {
        id: id.to_owned(),
        generation: 1,
        on_air: true,
        ..LinkCatalogueEntry::default()
    };
    let mut snap = snapshot(&[
        ("c1", described("c1", true)),
        ("c2", described("c2", false)),
    ]);
    snap.upstreams.get_mut("hq").unwrap().catalogue = Some(vec![entry("c1"), entry("c2")]);
    let file = config(r#"[{ "id": "all", "from": ["hq"] }]"#, "[]");
    let e = run(&file, &snap);
    assert!(
        e.config
            .stream("c1")
            .unwrap()
            .dvr
            .as_ref()
            .unwrap()
            .proxies()
    );
    assert!(e.config.stream("c2").unwrap().dvr.is_none());
    let file = config(
        r#"[{ "id": "all", "from": ["hq"], "dvr": { "retention_h": 2 } }]"#,
        "[]",
    );
    let e = run(&file, &snap);
    assert!(
        !e.config
            .stream("c1")
            .unwrap()
            .dvr
            .as_ref()
            .unwrap()
            .proxies()
    );
}
