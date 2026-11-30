//! Tests of the mirrored guide in the derivation (task 15L.6): when the source and the
//! section appear, what the section says, and what changes in the running config.

use std::sync::Arc;

use gammity_config::diff::StreamChange;
use gammity_config::model::{Config, EpgCharset};
use gammity_config::{Part, effective};

use super::*;
use crate::dto::{LinkCatalogueEntry, LinkDescriptor, LinkEpgBlock, LinkStreamMeta};

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn config(mirrors: &str, streams: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1, "link": {{ "upstreams": [
            {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }}
        ], "mirrors": {mirrors} }}, "streams": {streams} }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn guide_descriptor(id: &str, eit_in_ts: bool, tvg: Option<&str>) -> Arc<LinkDescriptor> {
    Arc::new(LinkDescriptor {
        v: 1,
        generation: 1,
        stream: LinkStreamMeta {
            id: id.to_owned(),
            tvg_id: tvg.map(str::to_owned),
            ..LinkStreamMeta::default()
        },
        epg: Some(LinkEpgBlock {
            revision: "r1".into(),
            channel: id.to_owned(),
            language: "nld".into(),
            charset: Some("iso-8859-1".into()),
            days: 5,
            eit_in_ts,
            tot_in_ts: true,
        }),
        ..LinkDescriptor::default()
    })
}

fn guide_snapshot(upstream: &str, descriptors: &[(&str, Arc<LinkDescriptor>)]) -> LinkSnapshot {
    let mut snap = LinkSnapshot::default();
    snap.upstreams.insert(
        upstream.to_owned(),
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

fn input(from: &str, extra: &str) -> String {
    format!(r#""inputs": [{{ "type": "gammity", "id": "g", "from": ["{from}"] {extra} }}]"#)
}

fn run(file: &Arc<Config>, snap: &LinkSnapshot) -> effective::Effective {
    effective::merge(file, &derive(file, snap, &DeriveExtra::default()))
}

#[test]
fn the_guide_of_an_upstream_is_derived_only_where_it_is_needed() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }},
                {{ "id": "ch2", {} }},
                {{ "id": "ch3", {} }},
                {{ "id": "nodesc", {} }},
                {{ "id": "off", "enabled": false, {} }},
                {{ "id": "local", "inputs": [{{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }}] }}]"#,
            input("hq", ""),
            input("hq", r#", "mirror": { "epg": false }"#),
            input("hq", ""),
            input("hq", ""),
            input("hq", ""),
        ),
    );
    let snap = guide_snapshot(
        "hq",
        &[
            ("ch1", guide_descriptor("ch1", false, None)),
            ("ch2", guide_descriptor("ch2", false, None)),
            ("ch3", guide_descriptor("ch3", false, None)),
            ("off", guide_descriptor("off", false, None)),
            (
                "nodesc",
                Arc::new(LinkDescriptor {
                    v: 1,
                    ..LinkDescriptor::default()
                }),
            ),
        ],
    );
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    // One source for the upstream, however many streams need it.
    assert_eq!(overlay.epg_sources.len(), 1);
    let source = &overlay.epg_sources[0].source;
    assert_eq!(source.id, "_link_hq");
    assert_eq!(source.link.as_deref(), Some("hq"));
    assert_eq!(
        source.url.as_deref(),
        Some("https://hq.example.net/link/v1/epg.xml.gz")
    );
    let guided: Vec<&str> = overlay
        .parts
        .iter()
        .filter(|p| matches!(p.part, Part::Epg(_)))
        .map(|p| p.stream.as_str())
        .collect();
    // Not for a stream that opted out, one without a guide at the upstream, a disabled one
    // or one without a `gammity` input.
    assert_eq!(guided, vec!["ch1", "ch3"]);
    let e = effective::merge(&file, &overlay);
    let epg = e.config.stream("ch1").unwrap().epg.as_ref().unwrap();
    assert_eq!(
        (epg.source.as_str(), epg.channel.as_str()),
        ("_link_hq", "ch1")
    );
    assert_eq!(epg.language.as_deref(), Some("nld"));
    assert_eq!(epg.schedule_days, Some(5));
    assert_eq!(epg.charset, Some(EpgCharset::Iso8859_1));
    assert!(e.config.epg.sources.iter().any(|s| s.id == "_link_hq"));
    assert!(e.markers.epg_sources.contains_key("_link_hq"));
    assert!(e.config.stream("ch2").unwrap().epg.is_none());
    // The file stays what it is.
    assert!(file.epg.sources.is_empty() && file.stream("ch1").unwrap().epg.is_none());
    // Nobody needs the guide: no source either.
    let none = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch2", {} }}]"#,
            input("hq", r#", "mirror": { "epg": false }"#)
        ),
    );
    assert!(
        derive(&none, &snap, &DeriveExtra::default())
            .epg_sources
            .is_empty()
    );
}

#[test]
fn a_local_epg_section_wins_and_needs_no_source() {
    let json = format!(
        r#"{{ "version": 1,
            "epg": {{ "sources": [{{ "id": "mine", "path": "/e.xml" }}] }},
            "link": {{ "upstreams": [
                {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }}] }},
            "streams": [{{ "id": "ch1", "epg": {{ "source": "mine", "channel": "x" }}, {} }}] }}"#,
        input("hq", "")
    );
    let file = Arc::new(gammity_config::load_str(&json).unwrap().config);
    let snap = guide_snapshot("hq", &[("ch1", guide_descriptor("ch1", false, None))]);
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    assert!(overlay.epg_sources.is_empty());
    assert!(
        overlay
            .parts
            .iter()
            .all(|p| !matches!(p.part, Part::Epg(_)))
    );
}

#[test]
fn the_eit_flags_follow_whether_the_transport_stream_carries_eit() {
    let file = config(
        "[]",
        &format!(r#"[{{ "id": "ch1", {} }}]"#, input("hq", "")),
    );
    let guide = |eit_in_ts: bool| {
        guide_snapshot("hq", &[("ch1", guide_descriptor("ch1", eit_in_ts, None))])
    };
    let section = |eit_in_ts: bool| {
        run(&file, &guide(eit_in_ts))
            .config
            .stream("ch1")
            .unwrap()
            .epg
            .clone()
            .unwrap()
    };
    // The upstream carries EIT: this server passes it on and generates none of its own.
    let carried = section(true);
    assert_eq!(
        (carried.present_following, carried.schedule),
        (Some(false), Some(false))
    );
    assert!(!carried.generates_eit());
    // It does not: this server generates it from the mirrored guide.
    let missing = section(false);
    assert_eq!((missing.present_following, missing.schedule), (None, None));
    assert!(missing.generates_eit());
    // Flipping it changes what the stream sends, so the stream restarts once.
    let (a, b) = (run(&file, &guide(true)), run(&file, &guide(false)));
    assert_eq!(
        gammity_config::diff(&a.config, &b.config).stream("ch1"),
        Some(StreamChange::Restart)
    );
    // A descriptor that arrives for a stream whose transport stream carries EIT restarts
    // nothing.
    assert_eq!(
        gammity_config::diff(&file, &a.config).stream("ch1"),
        Some(StreamChange::UpdateMeta)
    );
}

#[test]
fn the_guide_id_of_the_playlist_and_the_export_agree() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }}, {{ "id": "ch2", "tvg_id": "mine.nl", {} }}, {{ "id": "ch3", {} }}]"#,
            input("hq", ""),
            input("hq", ""),
            input("hq", r#", "mirror": { "meta": false }"#),
        ),
    );
    let snap = guide_snapshot(
        "hq",
        &[
            ("ch1", guide_descriptor("ch1", false, Some("ch1.example"))),
            ("ch2", guide_descriptor("ch2", false, Some("ch2.example"))),
            ("ch3", guide_descriptor("ch3", false, Some("ch3.example"))),
        ],
    );
    let e = run(&file, &snap);
    // What the playlist writes as `tvg-id` and what the export writes as the channel id.
    let ids = |id: &str| {
        let s = e.config.stream(id).unwrap();
        let epg = s.epg.as_ref().unwrap();
        let tvg = s
            .tvg_id
            .as_deref()
            .or(epg.xmltv_id.as_deref())
            .unwrap_or(&s.id);
        let export = epg.xmltv_id.as_deref().unwrap_or(&epg.channel);
        (tvg.to_owned(), export.to_owned())
    };
    // The id of the upstream's metadata, the stream's own, and the stream id.
    assert_eq!(
        ids("ch1"),
        ("ch1.example".to_owned(), "ch1.example".to_owned())
    );
    assert_eq!(ids("ch2"), ("mine.nl".to_owned(), "mine.nl".to_owned()));
    assert_eq!(ids("ch3"), ("ch3".to_owned(), "ch3".to_owned()));
}

fn entry(id: &str) -> LinkCatalogueEntry {
    LinkCatalogueEntry {
        id: id.to_owned(),
        generation: 1,
        on_air: true,
        ..LinkCatalogueEntry::default()
    }
}

#[test]
fn the_streams_of_a_mirror_rule_and_an_inline_upstream_get_their_guide_too() {
    let file = config(
        r#"[{ "id": "all", "from": ["hq"] }]"#,
        &format!(
            r#"[{{ "id": "inline", "inputs": [{{ "type": "gammity", "id": "g", "url": "https://x.example.net", "peer": "e", "key": "{KEY}" }}] }}]"#
        ),
    );
    let mut snap = guide_snapshot("hq", &[("ch1", guide_descriptor("ch1", true, None))]);
    snap.upstreams.get_mut("hq").unwrap().catalogue = Some(vec![entry("ch1")]);
    snap.upstreams.insert(
        "@inline/g".into(),
        UpstreamSnapshot {
            up: true,
            url: "https://x.example.net".into(),
            descriptors: [("inline".to_owned(), guide_descriptor("inline", false, None))].into(),
            ..UpstreamSnapshot::default()
        },
    );
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    let ids: Vec<&str> = overlay
        .epg_sources
        .iter()
        .map(|s| s.source.id.as_str())
        .collect();
    assert_eq!(ids, vec!["_link_hq", "_link_inline.inline.g"]);
    let e = effective::merge(&file, &overlay);
    let derived = e.config.stream("ch1").unwrap().epg.as_ref().unwrap();
    assert_eq!(derived.source, "_link_hq");
    assert!(!derived.generates_eit());
    let inline = e.config.stream("inline").unwrap().epg.as_ref().unwrap();
    assert_eq!(inline.source, "_link_inline.inline.g");
    assert!(inline.generates_eit());
    assert_eq!(epg_source_id("@a/b"), "_link_inline.a.b");
}

#[test]
fn derived_guide_sources_cannot_be_configured() {
    // The id rule keeps `_` ids out of a file, and so does the `link` field.
    for source in [
        r#"{ "id": "_link_hq", "url": "https://x.example.net/e.xml" }"#,
        r#"{ "id": "mine", "url": "https://x.example.net/e.xml", "link": "hq" }"#,
    ] {
        let json = format!(r#"{{ "version": 1, "epg": {{ "sources": [{source}] }} }}"#);
        assert!(gammity_config::load_str(&json).is_err(), "{source}");
    }
}

#[test]
fn an_input_filter_that_refuses_the_eit_makes_this_server_generate_it() {
    // The upstream carries EIT, but this server's own `gammity` input refuses the p/f part:
    // what arrives is incomplete, so the EIT is generated here from the mirrored guide.
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }}]"#,
            input("hq", r#", "filter": { "drop": ["eit_pf"] }"#)
        ),
    );
    let snap = guide_snapshot("hq", &[("ch1", guide_descriptor("ch1", true, None))]);
    let epg = run(&file, &snap)
        .config
        .stream("ch1")
        .unwrap()
        .epg
        .clone()
        .unwrap();
    assert_eq!((epg.present_following, epg.schedule), (None, None));
    assert!(epg.generates_eit());
}
