//! Tests of the mirrored preview in the derivation (task 15L.7): when the output appears and
//! disappears, who wins, and what restarts (nothing).

use std::sync::Arc;

use gammity_config::diff::StreamChange;
use gammity_config::model::{Config, Output, PreviewSource};
use gammity_config::{Part, effective};

use super::*;
use crate::dto::{LinkCatalogueEntry, LinkDescriptor, LinkPreviewBlock, LinkStreamMeta};

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn config(mirrors: &str, streams: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1, "link": {{ "upstreams": [
            {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }}
        ], "mirrors": {mirrors} }}, "streams": {streams} }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn described(id: &str, preview: bool) -> Arc<LinkDescriptor> {
    Arc::new(LinkDescriptor {
        v: 1,
        generation: 1,
        stream: LinkStreamMeta {
            id: id.to_owned(),
            ..LinkStreamMeta::default()
        },
        preview: preview.then(|| LinkPreviewBlock {
            interval_s: 10,
            width: 320,
            path: format!("/link/v1/streams/{id}/preview.jpg"),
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

fn previews(config: &Config, stream: &str) -> Vec<(String, PreviewSource, bool)> {
    config
        .stream(stream)
        .unwrap()
        .outputs
        .iter()
        .filter_map(|o| match o {
            Output::Preview(p) => Some((p.id.clone(), p.source, p.enabled)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_preview_upstream_adds_exactly_one_output_and_restarts_nothing() {
    let file = config(
        "[]",
        &format!(
            r#"[{{ "id": "ch1", {} }},
                {{ "id": "nopreview", {} }},
                {{ "id": "optout", {} }},
                {{ "id": "off", "enabled": false, {} }},
                {{ "id": "local", "inputs": [{{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }}] }}]"#,
            input(""),
            input(""),
            input(r#", "mirror": { "preview": false }"#),
            input(""),
        ),
    );
    let snap = snapshot(&[
        ("ch1", described("ch1", true)),
        ("nopreview", described("nopreview", false)),
        ("optout", described("optout", true)),
        ("off", described("off", true)),
    ]);
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    let derived: Vec<&str> = overlay
        .parts
        .iter()
        .filter(|p| matches!(p.part, Part::Output(_)))
        .map(|p| p.stream.as_str())
        .collect();
    // Only where the upstream has a preview, the input mirrors it and the stream runs.
    assert_eq!(derived, vec!["ch1"]);
    assert_eq!(overlay.parts[0].origin.providers, vec!["hq".to_owned()]);

    let e = effective::merge(&file, &overlay);
    assert_eq!(
        previews(&e.config, "ch1"),
        vec![("preview".to_owned(), PreviewSource::Link, true)]
    );
    assert!(e.markers.output("ch1", "preview").is_some());
    assert!(previews(&e.config, "nopreview").is_empty());
    assert!(previews(&e.config, "optout").is_empty());
    // The file stays what it is.
    assert!(previews(&file, "ch1").is_empty());
    // A new output is the only change: no stream restarts.
    let d = gammity_config::diff(&file, &e.config);
    assert_eq!(d.stream("ch1"), Some(StreamChange::ReconcileOutputs));
    for other in ["nopreview", "optout", "local"] {
        assert_eq!(d.stream(other), Some(StreamChange::Unchanged), "{other}");
    }
}

#[test]
fn a_preview_that_goes_away_upstream_removes_the_output_again() {
    let file = config("[]", &format!(r#"[{{ "id": "ch1", {} }}]"#, input("")));
    let with = run(&file, &snapshot(&[("ch1", described("ch1", true))]));
    let without = run(&file, &snapshot(&[("ch1", described("ch1", false))]));
    assert_eq!(previews(&with.config, "ch1").len(), 1);
    assert!(previews(&without.config, "ch1").is_empty());
    // Back to the config of the file, and nothing restarts on the way.
    assert_eq!(
        gammity_config::diff(&with.config, &without.config).stream("ch1"),
        Some(StreamChange::ReconcileOutputs)
    );
    assert_eq!(
        gammity_config::diff(&file, &without.config).stream("ch1"),
        Some(StreamChange::Unchanged)
    );
    // The upstream is not known yet: nothing derived.
    let unknown = run(&file, &snapshot(&[]));
    assert!(previews(&unknown.config, "ch1").is_empty());
}

#[test]
fn a_local_preview_output_wins_even_a_disabled_one() {
    let outputs = |preview: &str| {
        format!(
            r#"[{{ "id": "ch1", {}, "outputs": [{preview}] }}]"#,
            input("")
        )
    };
    let snap = snapshot(&[("ch1", described("ch1", true))]);
    for (preview, expected) in [
        (
            r#"{ "type": "preview", "id": "mine" }"#,
            ("mine", PreviewSource::Decode, true),
        ),
        (
            r#"{ "type": "preview", "id": "mine", "enabled": false }"#,
            ("mine", PreviewSource::Decode, false),
        ),
        (
            r#"{ "type": "preview", "id": "mine", "source": "link" }"#,
            ("mine", PreviewSource::Link, true),
        ),
    ] {
        let file = config("[]", &outputs(preview));
        let e = run(&file, &snap);
        assert_eq!(
            previews(&e.config, "ch1"),
            vec![(expected.0.to_owned(), expected.1, expected.2)],
            "{preview}"
        );
        assert!(e.markers.output("ch1", "preview").is_none(), "{preview}");
    }
    // An output of another type that already uses the id keeps it.
    let file = config("[]", &outputs(r#"{ "type": "http_ts", "id": "preview" }"#));
    assert!(previews(&run(&file, &snap).config, "ch1").is_empty());
}

#[test]
fn the_streams_of_a_mirror_rule_get_the_preview_in_their_own_outputs() {
    let file = config(
        r#"[{ "id": "all", "from": ["hq"] },
            { "id": "mine", "from": ["hq"], "include": { "ids": ["c2"] }, "outputs": [{ "type": "preview", "id": "p" }] }]"#,
        "[]",
    );
    let entry = |id: &str| LinkCatalogueEntry {
        id: id.to_owned(),
        generation: 1,
        on_air: true,
        ..LinkCatalogueEntry::default()
    };
    let mut snap = snapshot(&[
        ("c1", described("c1", true)),
        ("c2", described("c2", true)),
        ("c3", described("c3", false)),
    ]);
    snap.upstreams.get_mut("hq").unwrap().catalogue =
        Some(vec![entry("c1"), entry("c2"), entry("c3")]);
    let e = run(&file, &snap);
    // The first rule that matches derives the stream: all three come from "all".
    assert_eq!(
        previews(&e.config, "c1"),
        vec![("preview".to_owned(), PreviewSource::Link, true)]
    );
    assert_eq!(previews(&e.config, "c2").len(), 1);
    assert!(previews(&e.config, "c3").is_empty());

    // A rule whose template has a preview output of its own keeps it.
    let file = config(
        r#"[{ "id": "mine", "from": ["hq"], "outputs": [{ "type": "preview", "id": "p" }] }]"#,
        "[]",
    );
    let e = run(&file, &snap);
    assert_eq!(
        previews(&e.config, "c1"),
        vec![("p".to_owned(), PreviewSource::Decode, true)]
    );
}
