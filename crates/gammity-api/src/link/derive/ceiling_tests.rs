//! The `mirror` ceiling of an upstream entry: what a `gammity` input takes over from it can
//! be less than the input asks for, never more, and an upstream without a ceiling changes
//! nothing.

use std::sync::Arc;

use gammity_config::model::{Config, DvrSyncMode, GammityDvrMirror, MirrorCeiling};
use gammity_config::{Part, effective};

use super::*;
use crate::dto::{LinkDescriptor, LinkDvrBlock, LinkPreviewBlock, LinkStreamMeta};

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn config(upstream_extra: &str, input_extra: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1, "link": {{ "upstreams": [
            {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" {upstream_extra} }}
        ] }}, "streams": [
            {{ "id": "ch1", "inputs": [{{ "type": "gammity", "id": "g", "from": ["hq"] {input_extra} }}] }}
        ] }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn snapshot(file: &Config) -> LinkSnapshot {
    let descriptor = Arc::new(LinkDescriptor {
        v: 1,
        generation: 1,
        stream: LinkStreamMeta {
            id: "ch1".to_owned(),
            ..LinkStreamMeta::default()
        },
        dvr: Some(LinkDvrBlock {
            state: "recording".to_owned(),
            ranges: vec![(1_796_000_000, 1_796_040_000)],
            segment_s: 6,
            base: "/link/v1/streams/ch1/dvr/".to_owned(),
            ..LinkDvrBlock::default()
        }),
        preview: Some(LinkPreviewBlock {
            interval_s: 10,
            width: 320,
            path: "/link/v1/streams/ch1/preview.jpg".to_owned(),
        }),
        ..LinkDescriptor::default()
    });
    let mut snap = LinkSnapshot::default();
    snap.upstreams.insert(
        "hq".to_owned(),
        UpstreamSnapshot {
            up: true,
            url: "https://hq.example.net/".into(),
            descriptors: [("ch1".to_owned(), descriptor)].into(),
            ceiling: file.link.upstream("hq").unwrap().mirror,
            ..UpstreamSnapshot::default()
        },
    );
    snap
}

fn run(file: &Arc<Config>) -> effective::Effective {
    effective::merge(
        file,
        &derive(file, &snapshot(file), &DeriveExtra::default()),
    )
}

fn dvr_mode(e: &effective::Effective) -> Option<DvrSyncMode> {
    e.config
        .stream("ch1")
        .unwrap()
        .dvr
        .as_ref()
        .and_then(|d| d.sync.as_ref())
        .map(|s| s.mode)
}

fn previews(e: &effective::Effective) -> usize {
    e.config
        .stream("ch1")
        .unwrap()
        .outputs
        .iter()
        .filter(|o| matches!(o, gammity_config::model::Output::Preview(_)))
        .count()
}

#[test]
fn the_default_ceiling_changes_nothing() {
    // The same config with and without the default ceiling spelled out derives the same.
    let plain = run(&config("", r#", "mirror": { "dvr": "mirror" }"#));
    let spelled = run(&config(
        r#", "mirror": { "dvr": "mirror" }"#,
        r#", "mirror": { "dvr": "mirror" }"#,
    ));
    assert_eq!(dvr_mode(&plain), Some(DvrSyncMode::Mirror));
    assert_eq!(dvr_mode(&spelled), Some(DvrSyncMode::Mirror));
    assert_eq!(previews(&plain), 1);
    let relayed = run(&config("", ""));
    assert_eq!(dvr_mode(&relayed), Some(DvrSyncMode::Proxy));
}

#[test]
fn a_ceiling_lowers_the_archive_and_never_raises_it() {
    let capped = run(&config(
        r#", "mirror": { "dvr": "proxy" }"#,
        r#", "mirror": { "dvr": "mirror" }"#,
    ));
    assert_eq!(dvr_mode(&capped), Some(DvrSyncMode::Proxy));
    // The input asks for less than the ceiling allows: it keeps what it asks.
    let narrower = run(&config(
        r#", "mirror": { "dvr": "mirror" }"#,
        r#", "mirror": { "dvr": "proxy" }"#,
    ));
    assert_eq!(dvr_mode(&narrower), Some(DvrSyncMode::Proxy));
    // Archive off at the upstream: the derived `dvr` section goes.
    let off = run(&config(
        r#", "mirror": { "dvr": "off" }"#,
        r#", "mirror": { "dvr": "mirror" }"#,
    ));
    assert_eq!(dvr_mode(&off), None);
    assert!(off.config.stream("ch1").unwrap().dvr.is_none());
    // An input that opted out stays out under a ceiling that allows more.
    let opted_out = run(&config("", r#", "mirror": { "dvr": "off" }"#));
    assert_eq!(dvr_mode(&opted_out), None);
}

#[test]
fn a_ceiling_switches_the_other_facilities_off() {
    let file = config(r#", "mirror": { "preview": false }"#, "");
    let e = run(&file);
    assert_eq!(
        previews(&e),
        0,
        "no preview output while the ceiling refuses it"
    );
    let overlay = derive(&file, &snapshot(&file), &DeriveExtra::default());
    assert!(
        !overlay
            .parts
            .iter()
            .any(|p| matches!(p.part, Part::Output(_)))
    );
    // The archive is still relayed: the ceiling only took the preview.
    assert_eq!(dvr_mode(&e), Some(DvrSyncMode::Proxy));
}

#[test]
fn effective_mirror_is_the_input_capped_by_the_upstream() {
    let file = config(
        r#", "mirror": { "epg": false, "dvr": "proxy" }"#,
        r#", "mirror": { "dvr": "mirror" }"#,
    );
    let snap = snapshot(&file);
    let Some(gammity_config::model::Input::Gammity(g)) = file.stream("ch1").unwrap().inputs.first()
    else {
        panic!("a gammity input");
    };
    let m = effective_mirror(g, &snap.upstreams["hq"]);
    assert!(m.meta && !m.epg && m.preview);
    assert_eq!(m.dvr, GammityDvrMirror::Proxy);
    // Everything allowed: the input's own `mirror`, unchanged.
    let open = UpstreamSnapshot {
        ceiling: MirrorCeiling::default(),
        ..UpstreamSnapshot::default()
    };
    assert_eq!(effective_mirror(g, &open), g.mirror);
}
