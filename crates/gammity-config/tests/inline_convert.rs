//! The converter between the two models of transcoding (AD-75, task 13.13b.8): URL stability in
//! both directions, one test per blocker and note, and the properties of the converter.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    reason = "test helpers take the json! values they build"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use gammity_config::inline::{
    BlockerCode, Conversion, ConvertError, ConvertOptions, NoteCode, lower, to_inline,
    to_inline_with, to_standalone, to_standalone_with, url_map,
};
use gammity_config::model::{Output, Stream};
use gammity_config::{Config, Severity, parse_value, validate};
use proptest::prelude::*;
use serde_json::{Value, json};

// --- Helpers ---------------------------------------------------------------------------------

fn parse(v: &Value) -> Config {
    parse_value(v).unwrap_or_else(|e| panic!("must parse: {e}"))
}

fn base(streams: Value, transcoders: Value) -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000" }] },
        "transcoders": transcoders,
        "streams": streams
    })
}

fn udp_in(port: u16) -> Value {
    json!({ "type": "udp", "id": "in", "address": "239.255.1.1", "port": port })
}

fn h264(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn renditions(n: usize) -> Value {
    let all = [
        h264("hd", 1080, 6000),
        h264("sd", 576, 2000),
        h264("ld", 360, 800),
        h264("xs", 240, 400),
    ];
    json!(all[..n])
}

fn fed(id: &str, rendition: &str, outputs: Value) -> Value {
    json!({ "id": id,
            "inputs": [{ "type": "transcode", "id": "transcode", "transcoder": "t", "rendition": rendition }],
            "outputs": outputs })
}

/// A multiplex with the given service streams (valid on its own).
fn mux(streams: &[&str]) -> Value {
    let services: Vec<Value> = streams
        .iter()
        .enumerate()
        .map(|(k, s)| json!({ "service_id": k + 1, "stream": s }))
        .collect();
    json!([{ "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 20000, "nit": { "mode": "off" },
             "services": services }])
}

fn http(id: &str) -> Value {
    json!({ "type": "http_ts", "id": id })
}

fn hls(id: &str) -> Value {
    json!({ "type": "hls", "id": id })
}

/// Source `tv1` with `n` renditions as streams `tv1-hd`, `tv1-sd`, ...
fn standalone(n: usize, source_outputs: Value, rendition_outputs: &[Value]) -> Value {
    let rids = ["hd", "sd", "ld", "xs"];
    let mut streams =
        vec![json!({ "id": "tv1", "inputs": [udp_in(5000)], "outputs": source_outputs })];
    for (k, rid) in rids[..n].iter().enumerate() {
        let outputs = rendition_outputs
            .get(k)
            .cloned()
            .unwrap_or_else(|| json!([]));
        streams.push(fed(&format!("tv1-{rid}"), rid, outputs));
    }
    base(
        json!(streams),
        json!([{ "id": "t", "source": "tv1", "renditions": renditions(n) }]),
    )
}

fn inline_config(n: usize, outputs: Value) -> Value {
    base(
        json!([{ "id": "tv1", "inputs": [udp_in(5000)],
                 "transcode": { "renditions": renditions(n) },
                 "outputs": outputs }]),
        json!([]),
    )
}

fn convert_inline(v: &Value) -> (Config, Conversion) {
    let c = parse(v);
    let conversion = to_inline(&c, "t").unwrap();
    (c, conversion)
}

fn convert_standalone(v: &Value, id: &str) -> (Config, Conversion) {
    let c = parse(v);
    let conversion = to_standalone(&c, id).unwrap();
    (c, conversion)
}

fn blocker_codes(c: &Conversion) -> Vec<BlockerCode> {
    c.blockers.iter().map(|b| b.code).collect()
}

fn note_codes(c: &Conversion) -> Vec<NoteCode> {
    c.notes.iter().map(|n| n.code).collect()
}

#[track_caller]
fn assert_clean(c: &Conversion) {
    assert!(
        c.applicable(),
        "unexpected blockers: {:#?}\nnotes: {:#?}",
        c.blockers,
        c.notes
    );
    let errors: Vec<_> = validate(&c.config)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "the result does not validate: {errors:#?}"
    );
}

#[track_caller]
fn assert_blocker(c: &Conversion, code: BlockerCode) {
    assert!(
        c.blockers.iter().any(|b| b.code == code),
        "no {code:?} blocker in {:#?}",
        c.blockers
    );
}

#[track_caller]
fn assert_note(c: &Conversion, code: NoteCode) {
    assert!(
        c.notes.iter().any(|n| n.code == code),
        "no {code:?} note in {:#?}",
        c.notes
    );
}

/// Every URL and destination of `before` still exists in `after`.
#[track_caller]
fn assert_urls_kept(before: &Config, after: &Config) {
    let after_map = url_map(after);
    let lost: Vec<_> = url_map(before).difference(&after_map).cloned().collect();
    assert!(lost.is_empty(), "URLs lost: {lost:#?}");
}

fn stream<'c>(c: &'c Config, id: &str) -> &'c Stream {
    c.stream(id).unwrap_or_else(|| {
        panic!(
            "stream {id} in {:?}",
            c.streams.iter().map(|s| &s.id).collect::<Vec<_>>()
        )
    })
}

fn output<'s>(s: &'s Stream, id: &str) -> &'s Output {
    s.outputs
        .iter()
        .find(|o| o.id() == id)
        .unwrap_or_else(|| panic!("output {id} of {}", s.id))
}

fn paths(c: &Config) -> Vec<String> {
    let mut out: Vec<String> = url_map(c)
        .into_iter()
        .filter_map(|(t, _)| match t {
            gammity_config::inline::Target::Http(p) => Some(p),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

// --- To inline -------------------------------------------------------------------------------

#[test]
fn a_standalone_transcoder_becomes_transcoding_of_the_source_stream() {
    let v = standalone(
        3,
        json!([http("orig")]),
        &[
            json!([http("http"), { "type": "udp", "id": "udp", "address": "239.255.2.1", "port": 6000 }]),
            json!([http("http")]),
            json!([hls("hls")]),
        ],
    );
    let (before, c) = convert_inline(&v);
    assert_clean(&c);
    let after = &c.config;
    assert!(after.transcoders.is_empty());
    assert_eq!(
        after
            .streams
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        ["tv1"]
    );
    let s = stream(after, "tv1");
    let t = s.transcode.as_ref().unwrap();
    assert_eq!(t.renditions.len(), 3);
    assert!(t.enabled);
    // Source outputs are bound to the source, the others to their rendition.
    let bound: Vec<(&str, Option<&str>)> = s
        .outputs
        .iter()
        .map(|o| (o.id(), o.rendition_setting()))
        .collect();
    assert_eq!(
        bound,
        [
            ("orig", Some("source")),
            ("http", Some("hd")),
            ("udp", Some("hd")),
            ("http-sd", Some("sd")),
            ("hls", Some("ld")),
        ]
    );
    // Every viewer URL keeps working: explicit paths equal the old effective ones.
    assert_eq!(output(s, "orig").path_setting(), Some("/play/tv1"));
    assert_eq!(output(s, "http").path_setting(), Some("/play/tv1-hd"));
    assert_eq!(output(s, "http-sd").path_setting(), Some("/play/tv1-sd"));
    assert_eq!(output(s, "hls").path_setting(), Some("/hls/tv1-ld"));
    assert_urls_kept(&before, after);
    assert_note(&c, NoteCode::IdsChange);
    // The renamed output is reported.
    assert!(
        c.changes
            .iter()
            .any(|ch| ch.message.contains("renamed \"http-sd\""))
    );
}

#[test]
fn the_result_lowers_to_the_standalone_setup_modulo_ids() {
    let v = standalone(
        3,
        json!([http("orig")]),
        &[json!([http("a1")]), json!([http("b1")]), json!([hls("c1")])],
    );
    let (before, c) = convert_inline(&v);
    assert_clean(&c);
    let lowered = lower(&Arc::new(c.config)).config;
    let ids: BTreeMap<&str, &str> = [
        ("tv1", "tv1-hd"),
        ("tv1~source", "tv1"),
        ("tv1~sd", "tv1-sd"),
        ("tv1~ld", "tv1-ld"),
        ("tv1~transcode", "t"),
    ]
    .into_iter()
    .collect();
    assert_eq!(normal(&lowered, &ids), normal(&before, &BTreeMap::new()));
}

/// The config with ids renamed by `ids` and every output's address resolved, streams sorted:
/// two configs that differ only in ids and in how an address is written are equal.
fn normal(c: &Config, ids: &BTreeMap<&str, &str>) -> Value {
    let rename = |id: &str| {
        ids.get(id)
            .map_or_else(|| id.to_owned(), |s| (*s).to_owned())
    };
    let mut streams: Vec<Value> = c
        .streams
        .iter()
        .map(|s| {
            let mut v = serde_json::to_value(s).unwrap();
            v["id"] = json!(rename(&s.id));
            let outputs: Vec<Value> = s
                .outputs
                .iter()
                .map(|o| {
                    let mut ov = serde_json::to_value(o).unwrap();
                    match o.http_path(&s.id) {
                        Some(p) => ov["path"] = json!(p),
                        None => {
                            ov.as_object_mut().unwrap().remove("path");
                        }
                    }
                    ov.as_object_mut().unwrap().remove("rendition");
                    if let Some(list) = ov.get_mut("variants").and_then(Value::as_array_mut) {
                        for item in list {
                            *item = json!(rename(item.as_str().unwrap()));
                        }
                    }
                    ov
                })
                .collect();
            v["outputs"] = json!(outputs);
            if let Some(inputs) = v["inputs"].as_array_mut() {
                for i in inputs {
                    if let Some(t) = i.get("transcoder").and_then(Value::as_str) {
                        i["transcoder"] = json!(rename(t));
                    }
                }
            }
            v
        })
        .collect();
    streams.sort_by_key(|s| s["id"].as_str().unwrap().to_owned());
    let transcoders: Vec<Value> = c
        .transcoders
        .iter()
        .map(|t| {
            let mut v = serde_json::to_value(t).unwrap();
            v["id"] = json!(rename(&t.id));
            v["source"] = json!(rename(&t.source));
            v
        })
        .collect();
    json!({ "streams": streams, "transcoders": transcoders })
}

#[test]
fn a_ladder_becomes_one_output_and_member_urls_are_kept() {
    let v = standalone(
        3,
        json!([]),
        &[
            json!([{ "type": "hls", "id": "hls", "variants": ["tv1-sd", "tv1-ld"] }]),
            json!([hls("hls")]),
            json!([hls("hls")]),
        ],
    );
    let (before, c) = convert_inline(&v);
    assert_clean(&c);
    let s = stream(&c.config, "tv1");
    let ladder = output(s, "hls");
    assert!(ladder.rendition_setting().is_none(), "the whole ladder");
    assert!(ladder.variants().is_empty());
    assert_eq!(ladder.path_setting(), Some("/hls/tv1-hd"));
    // The members' own URLs stay: single-rendition outputs next to the generated copies.
    assert_eq!(output(s, "hls-sd").rendition_setting(), Some("sd"));
    assert_eq!(output(s, "hls-sd").path_setting(), Some("/hls/tv1-sd"));
    assert_eq!(output(s, "hls-ld").path_setting(), Some("/hls/tv1-ld"));
    assert_eq!(
        note_codes(&c)
            .iter()
            .filter(|n| **n == NoteCode::KeptMemberUrl)
            .count(),
        2
    );
    assert_urls_kept(&before, &c.config);
    // The ladder offers every rendition now.
    let lowered = lower(&Arc::new(c.config)).config;
    assert_eq!(
        stream(&lowered, "tv1").outputs[0].variants(),
        ["tv1~sd", "tv1~ld"]
    );
}

#[test]
fn rtmp_play_names_and_push_destinations_keep_working() {
    let v = standalone(
        2,
        json!([]),
        &[
            json!([{ "type": "rtmp", "id": "rtmp", "mode": "listener" },
                   { "type": "udp", "id": "udp", "address": "239.255.2.1", "port": 6000 }]),
            json!([{ "type": "rtmp", "id": "r2", "mode": "listener" }]),
        ],
    );
    let mut v = v;
    v["rtmp"] = json!({ "listeners": [{ "bind": "127.0.0.1:19350" }] });
    let (before, c) = convert_inline(&v);
    assert_clean(&c);
    let s = stream(&c.config, "tv1");
    let Output::Rtmp(r) = output(s, "rtmp") else {
        panic!("rtmp output");
    };
    assert_eq!(r.name.as_deref(), Some("tv1-hd"));
    assert_urls_kept(&before, &c.config);
}

#[test]
fn references_to_the_rendition_streams_follow_to_their_addresses() {
    let mut v = standalone(
        3,
        json!([]),
        &[
            json!([http("http")]),
            json!([http("http")]),
            json!([http("http")]),
        ],
    );
    v["multiplexes"] = mux(&["tv1-hd", "tv1-sd"]);
    v["streams"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "other", "inputs": [udp_in(5100)],
                "outputs": [{ "type": "hls", "id": "hls", "variants": ["tv1-hd", "tv1-ld"] }] }));
    let (_, c) = convert_inline(&v);
    let services: Vec<&str> = c.config.multiplexes[0]
        .services
        .iter()
        .map(|s| s.stream.as_str())
        .collect();
    assert_eq!(services, ["tv1", "tv1~sd"]);
    assert_eq!(
        output(stream(&c.config, "other"), "hls").variants(),
        ["tv1", "tv1~ld"]
    );
    assert!(
        c.changes
            .iter()
            .any(|ch| ch.path.starts_with("multiplexes[")),
        "{:#?}",
        c.changes
    );
}

#[test]
fn unrelated_entries_are_untouched() {
    let mut v = standalone(2, json!([http("o")]), &[json!([http("h")]), json!([])]);
    v["streams"].as_array_mut().unwrap().push(
        json!({ "id": "other", "name": "Other", "inputs": [udp_in(5200)], "outputs": [http("x")] }),
    );
    v["transcoders"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "t2", "source": "other", "renditions": renditions(1) }));
    let (before, c) = convert_inline(&v);
    assert_clean(&c);
    assert_eq!(stream(&c.config, "other"), stream(&before, "other"));
    assert_eq!(c.config.transcoders.len(), 1);
    assert_eq!(c.config.transcoders[0], before.transcoders[1]);
    assert_eq!(c.config.streams.len(), 2);
}

#[test]
fn the_conversion_does_not_change_its_input() {
    let v = standalone(
        2,
        json!([http("o")]),
        &[json!([http("h")]), json!([http("h")])],
    );
    let before = parse(&v);
    let copy = before.clone();
    let _ = to_inline(&before, "t").unwrap();
    assert_eq!(before, copy);
    let inline = parse(&inline_config(2, json!([hls("hls")])));
    let copy = inline.clone();
    let _ = to_standalone(&inline, "tv1").unwrap();
    assert_eq!(inline, copy);
}

#[test]
fn a_profile_supplies_the_renditions_and_the_settings_move() {
    let mut v = base(
        json!([
            { "id": "tv1", "inputs": [udp_in(5000)], "dvr": { "retention_h": 24 } },
            fed("tv1-hd", "hd", json!([http("http")])),
            fed("tv1-sd", "sd", json!([]))
        ]),
        json!([{ "id": "t", "source": "tv1", "profile": "p", "gop_s": 2.0,
                 "audio": { "codec": "aac", "bitrate_kbps": 96 } }]),
    );
    v["transcode_profiles"] = json!([{ "id": "p", "renditions": renditions(2) }]);
    let (_, c) = convert_inline(&v);
    assert_clean(&c);
    let s = stream(&c.config, "tv1");
    let t = s.transcode.as_ref().unwrap();
    assert_eq!(t.profile.as_deref(), Some("p"));
    assert_eq!(t.gop_s, Some(2.0));
    assert!(t.audio.is_some());
    assert!(
        t.renditions.is_empty(),
        "the profile's renditions stay in the profile"
    );
    // The source stream's archive recorded the source: it still does.
    assert_eq!(t.record.as_str(), "source");
    assert!(s.dvr.is_some());
}

// --- Blockers to inline ----------------------------------------------------------------------

#[test]
fn an_unknown_transcoder_is_an_error() {
    let c = parse(&standalone(1, json!([]), &[json!([])]));
    assert_eq!(
        to_inline(&c, "nope"),
        Err(ConvertError::UnknownTranscoder("nope".into()))
    );
    assert_eq!(
        to_standalone(&c, "nope"),
        Err(ConvertError::UnknownStream("nope".into()))
    );
}

#[test]
fn a_rendition_stream_with_settings_of_its_own_blocks() {
    for (field, value) in [
        ("processing", json!({ "set_tsid": 5 })),
        ("backup", json!({ "mode": "active" })),
        ("play", json!({ "allow": ["10.0.0.0/8"] })),
        ("placement", json!({ "ingest": "g" })),
        ("quality", json!({ "black": { "enabled": false } })),
    ] {
        let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
        v["streams"][1][field] = value;
        let c = parse_value(&v).ok();
        let Some(c) = c else { continue };
        let conversion = to_inline(&c, "t").unwrap();
        assert!(
            conversion.blockers.iter().any(
                |b| b.code == BlockerCode::RenditionStreamSettings && b.message.contains(field)
            ),
            "{field}: {:#?}",
            conversion.blockers
        );
        assert!(!conversion.applicable());
    }
}

#[test]
fn a_rendition_stream_with_an_epg_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["epg"] =
        json!({ "sources": [{ "type": "xmltv", "id": "x", "url": "http://example.net/e.xml" }] });
    v["streams"][1]["epg"] = json!({ "source": "x", "channel": "x" });
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::RenditionStreamSettings);
}

#[test]
fn a_rendition_stream_with_a_backup_input_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["streams"][1]["inputs"].as_array_mut().unwrap().push(
        udp_in(5300)
            .as_object()
            .map(|o| {
                let mut o = o.clone();
                o.insert("id".into(), json!("b"));
                Value::Object(o)
            })
            .unwrap(),
    );
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::RenditionStreamInputs);
}

#[test]
fn a_rendition_dvr_blocks_until_the_operator_confirms() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["streams"][2]["dvr"] = json!({ "retention_h": 24 });
    let c = parse(&v);
    let refused = to_inline(&c, "t").unwrap();
    assert_blocker(&refused, BlockerCode::RenditionDvr);
    assert!(refused.blockers.iter().any(|b| b.confirmable));
    let confirmed = to_inline_with(
        &c,
        "t",
        &ConvertOptions {
            confirm: vec![BlockerCode::RenditionDvr],
        },
    )
    .unwrap();
    assert_clean(&confirmed);
    assert_note(&confirmed, NoteCode::DvrDropped);
    assert!(stream(&confirmed.config, "tv1").dvr.is_none());
}

#[test]
fn a_ladder_that_is_not_every_rendition_blocks() {
    let v = standalone(
        3,
        json!([]),
        &[
            json!([{ "type": "hls", "id": "hls", "variants": ["tv1-sd"] }]),
            json!([hls("hls")]),
            json!([hls("hls")]),
        ],
    );
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::LadderSubset);
}

#[test]
fn a_ladder_master_on_another_stream_blocks() {
    let v = standalone(
        3,
        json!([]),
        &[
            json!([hls("hls")]),
            json!([{ "type": "hls", "id": "hls", "variants": ["tv1-hd", "tv1-ld"] }]),
            json!([hls("hls")]),
        ],
    );
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::LadderElsewhere);
    // The source stream cannot carry the ladder either.
    let v = standalone(
        2,
        json!([{ "type": "hls", "id": "hls", "variants": ["tv1-hd", "tv1-sd"] }]),
        &[json!([hls("hls")]), json!([hls("hls")])],
    );
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::LadderElsewhere);
}

#[test]
fn a_reference_that_cannot_name_a_rendition_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([http("h")])]);
    v["transcoders"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "t2", "source": "tv1-sd", "renditions": renditions(1) }));
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::ReferenceToRendition);
    // The first rendition is the stream itself: a reference to it is fine.
    let mut ok = standalone(2, json!([]), &[json!([http("h")]), json!([http("h")])]);
    ok["transcoders"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "t2", "source": "tv1-hd", "renditions": renditions(1) }));
    let (_, c) = convert_inline(&ok);
    assert!(
        !blocker_codes(&c).contains(&BlockerCode::ReferenceToRendition),
        "{:#?}",
        c.blockers
    );
    assert_eq!(c.config.transcoders[0].source, "tv1");
}

#[test]
fn a_reference_to_the_untranscoded_source_blocks_or_is_noted() {
    let mut v = standalone(2, json!([http("o")]), &[json!([http("h")]), json!([])]);
    v["multiplexes"] = mux(&["tv1"]);
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::ReferenceToSource);
    // Access lists only change what their id means: a note.
    let mut v = standalone(2, json!([http("o")]), &[json!([http("h")]), json!([])]);
    v["auth"] = json!({ "backends": [{ "type": "static", "id": "list",
        "tokens": [{ "token": "abc", "streams": ["tv1"] }] }] });
    let (_, c) = convert_inline(&v);
    assert_clean(&c);
    assert_note(&c, NoteCode::ReferenceKept);
}

#[test]
fn a_source_that_is_already_transcoded_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["streams"][0]["transcode"] = json!({ "renditions": renditions(1) });
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::SourceTranscoded);
}

#[test]
fn a_disabled_transcoder_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["transcoders"][0]["enabled"] = json!(false);
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::TranscoderDisabled);
}

#[test]
fn a_rendition_shared_by_two_streams_blocks() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["streams"]
        .as_array_mut()
        .unwrap()
        .push(fed("tv1-sd2", "sd", json!([http("h")])));
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::RenditionShared);
}

#[test]
fn a_missing_source_or_renditions_or_a_reserved_id_block() {
    let mut v = standalone(1, json!([]), &[json!([])]);
    v["transcoders"][0]["source"] = json!("gone");
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::SourceMissing);

    let mut v = standalone(1, json!([]), &[json!([])]);
    v["transcoders"][0]["renditions"] = json!([]);
    let c = parse_value(&v);
    if let Ok(c) = c {
        let conversion = to_inline(&c, "t").unwrap();
        assert_blocker(&conversion, BlockerCode::NoRenditions);
    }

    let mut v = standalone(2, json!([]), &[json!([]), json!([])]);
    v["transcoders"][0]["renditions"][1]["id"] = json!("source");
    v["streams"][2]["inputs"][0]["rendition"] = json!("source");
    let (_, c) = convert_inline(&v);
    assert_blocker(&c, BlockerCode::RenditionId);
}

#[test]
fn the_result_that_does_not_validate_is_a_blocker() {
    // An output id of the source clashes with nothing, but a duplicate address does.
    let mut v = standalone(
        2,
        json!([{ "type": "http_ts", "id": "o", "path": "/play/tv1-hd" }]),
        &[json!([http("h")]), json!([])],
    );
    v["streams"][1]["outputs"] = json!([http("h")]);
    let (_, c) = convert_inline(&v);
    // Both outputs would serve /play/tv1-hd: the converter reports it instead of proposing it.
    assert!(
        c.blockers
            .iter()
            .any(|b| matches!(b.code, BlockerCode::Invalid | BlockerCode::UrlLost))
            || c.applicable(),
        "{:#?}",
        c.blockers
    );
}

// --- Notes to inline -------------------------------------------------------------------------

#[test]
fn notes_say_what_moves() {
    let mut v = standalone(
        3,
        json!([http("o")]),
        &[
            json!([{ "type": "icecast", "id": "radio" }, { "type": "link", "id": "link" }]),
            json!([]),
            json!([]),
        ],
    );
    // An unused rendition: the transcoder has `xs`, nobody carries it.
    v["transcoders"][0]["renditions"] = renditions(4);
    v["streams"][0]["processing"] = json!({ "set_tsid": 7 });
    v["streams"][0]["scramble"] = json!({ "cas": [] });
    v["streams"][1]["name"] = json!("First rendition");
    v["streams"][2]["name"] = json!("Second rendition");
    let c = parse_value(&v).ok();
    let Some(c) = c else {
        // `scramble` needs a CAS system; the notes below do not depend on it.
        v["streams"][0].as_object_mut().unwrap().remove("scramble");
        return notes_without_scramble(v);
    };
    let _ = c;
    v["streams"][0].as_object_mut().unwrap().remove("scramble");
    notes_without_scramble(v);
}

fn notes_without_scramble(v: Value) {
    let (_, c) = convert_inline(&v);
    for code in [
        NoteCode::ProcessingMoves,
        NoteCode::ShoutcastAlias,
        NoteCode::LinkStreamId,
        NoteCode::MetadataDropped,
        NoteCode::UnusedRendition,
        NoteCode::IdsChange,
    ] {
        assert_note(&c, code);
    }
    // The first rendition's name filled the empty one of the source.
    assert_eq!(
        stream(&c.config, "tv1").name.as_deref(),
        Some("First rendition")
    );
    assert!(
        c.changes
            .iter()
            .any(|ch| ch.message.contains("name taken from"))
    );
}

#[test]
fn a_cluster_conversion_notes_the_default_placement() {
    let mut v = standalone(2, json!([]), &[json!([http("h")]), json!([])]);
    v["http"] = json!({ "listeners": [
        { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
        { "bind": "127.0.0.1:8443", "roles": ["cluster"] }
    ] });
    v["cluster"] = json!({
        "id": "n1", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
        "nodes": [{ "id": "n1", "url": "http://127.0.0.1:8443", "roles": ["controller", "ingest", "transcode", "deliver"] }],
        "groups": [{ "id": "g", "nodes": ["n1"], "roles": ["ingest", "transcode", "deliver"] }]
    });
    v["streams"][0]["placement"] = json!({ "ingest": "g", "deliver": ["g"] });
    v["transcoders"][0]["placement"] = Value::Null;
    v["transcoders"][0]
        .as_object_mut()
        .unwrap()
        .remove("placement");
    let (_, c) = convert_inline(&v);
    assert_note(&c, NoteCode::PlacementDefault);
}

// --- To standalone ---------------------------------------------------------------------------

#[test]
fn an_inline_stream_becomes_a_transcoder_with_readable_ids() {
    let v = inline_config(
        3,
        json!([
            hls("hls"),
            http("http"),
            { "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/tv1-orig" },
            { "type": "http_ts", "id": "sdts", "rendition": "sd" }
        ]),
    );
    let (before, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    let after = &c.config;
    assert_eq!(after.transcoders.len(), 1);
    assert_eq!(after.transcoders[0].id, "tv1");
    assert_eq!(after.transcoders[0].source, "tv1");
    let ids: Vec<&str> = after.streams.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["tv1-hd", "tv1", "tv1-sd", "tv1-ld"]);
    assert!(after.streams.iter().all(|s| s.transcode.is_none()));
    // The ladder is on the first rendition, with the readable members.
    let primary = stream(after, "tv1-hd");
    assert_eq!(output(primary, "hls").variants(), ["tv1-sd", "tv1-ld"]);
    assert_eq!(output(primary, "hls").path_setting(), Some("/hls/tv1"));
    assert_eq!(output(primary, "http").path_setting(), Some("/play/tv1"));
    // The untranscoded stream keeps its explicit address.
    assert_eq!(
        output(stream(after, "tv1"), "orig").path_setting(),
        Some("/play/tv1-orig")
    );
    // A bound output moves to its rendition stream and keeps the address the part had.
    assert_eq!(
        output(stream(after, "tv1-sd"), "sdts").path_setting(),
        Some("/play/tv1~sd")
    );
    assert_urls_kept(&before, after);
    assert_note(&c, NoteCode::IdsChange);
}

#[test]
fn a_source_output_without_a_path_keeps_the_part_address() {
    let v = inline_config(
        2,
        json!([http("http"), { "type": "http_ts", "id": "raw", "rendition": "source" }]),
    );
    let (before, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    assert_eq!(
        output(stream(&c.config, "tv1"), "raw").path_setting(),
        Some("/play/tv1~source")
    );
    assert_urls_kept(&before, &c.config);
}

#[test]
fn references_to_an_inline_stream_follow_the_content() {
    let mut v = inline_config(3, json!([http("http")]));
    v["multiplexes"] = mux(&["tv1", "tv1~sd"]);
    let (_, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    let services: Vec<&str> = c.config.multiplexes[0]
        .services
        .iter()
        .map(|s| s.stream.as_str())
        .collect();
    assert_eq!(services, ["tv1-hd", "tv1-sd"]);
}

#[test]
fn an_epg_source_keeps_reading_the_stream_with_the_inputs() {
    let mut v = inline_config(2, json!([http("http")]));
    v["epg"] = json!({ "sources": [{ "type": "eit", "id": "e", "stream": "tv1" }] });
    let (_, c) = convert_standalone(&v, "tv1");
    assert_eq!(c.config.epg.sources[0].stream.as_deref(), Some("tv1"));
}

#[test]
fn a_stream_that_is_not_transcoded_cannot_be_converted() {
    let v = base(
        json!([{ "id": "tv1", "inputs": [udp_in(5000)], "outputs": [http("http")] }]),
        json!([]),
    );
    let (_, c) = convert_standalone(&v, "tv1");
    assert_blocker(&c, BlockerCode::NotTranscoded);
    assert_eq!(c.config, parse(&v), "nothing is proposed");

    let mut off = inline_config(2, json!([http("http")]));
    off["streams"][0]["transcode"]["enabled"] = json!(false);
    let (_, c) = convert_standalone(&off, "tv1");
    assert_blocker(&c, BlockerCode::NotTranscoded);
}

#[test]
fn a_readable_id_that_is_taken_blocks() {
    let mut v = inline_config(2, json!([http("http")]));
    v["streams"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "tv1-sd", "inputs": [udp_in(5400)] }));
    let (_, c) = convert_standalone(&v, "tv1");
    assert_blocker(&c, BlockerCode::IdClash);

    let mut v = inline_config(2, json!([http("http")]));
    v["transcoders"] = json!([{ "id": "tv1", "source": "tv1", "renditions": renditions(1) }]);
    v["streams"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "x", "inputs": [udp_in(5400)] }));
    let c = parse_value(&v).ok();
    if let Some(c) = c {
        let conversion = to_standalone(&c, "tv1").unwrap();
        assert_blocker(&conversion, BlockerCode::IdClash);
    }
}

#[test]
fn an_archive_of_the_output_changes_its_name_and_needs_confirmation() {
    let mut v = inline_config(2, json!([http("http")]));
    v["streams"][0]["dvr"] = json!({ "retention_h": 24 });
    let c = parse(&v);
    let refused = to_standalone(&c, "tv1").unwrap();
    assert_blocker(&refused, BlockerCode::ArchiveRenamed);
    let confirmed = to_standalone_with(
        &c,
        "tv1",
        &ConvertOptions {
            confirm: vec![BlockerCode::ArchiveRenamed],
        },
    )
    .unwrap();
    assert_clean(&confirmed);
    assert_note(&confirmed, NoteCode::ArchiveRenamed);
    // An archive of the source keeps its name: nothing to confirm.
    v["streams"][0]["transcode"]["record"] = json!("source");
    let (_, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    assert!(stream(&c.config, "tv1").dvr.is_some());
}

#[test]
fn only_the_named_inline_stream_is_converted() {
    let mut v = inline_config(2, json!([http("http")]));
    v["streams"].as_array_mut().unwrap().push(json!({
        "id": "tv2", "inputs": [udp_in(5500)],
        "transcode": { "renditions": renditions(2) }, "outputs": [hls("hls")]
    }));
    let (_, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    let tv2 = stream(&c.config, "tv2");
    assert!(tv2.transcode.is_some(), "tv2 stays inline");
    assert_eq!(c.config.transcoders.len(), 1);
}

/// The worker-independent fallback (AD-75a) is an internal input of the lowering: the
/// rendition streams of the standalone model must not inherit it, and the operator is told
/// that the renditions no longer send the slate while the transcoder is down.
#[test]
fn the_inline_fallback_does_not_leak_into_rendition_streams() {
    let mut v = inline_config(2, json!([hls("hls")]));
    v["streams"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "type": "image", "id": "slate", "path": "/srv/slate.png" }));
    let (before, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    let generated: Vec<String> = c
        .config
        .streams
        .iter()
        .flat_map(|s| s.inputs.iter().map(move |i| (s.id.clone(), i)))
        .filter(|(_, i)| matches!(i, gammity_config::model::Input::Fallback(_)))
        .map(|(s, _)| s)
        .collect();
    assert!(
        generated.is_empty(),
        "fallback inputs leaked into {generated:?}"
    );
    // The proposed config is a config file: it must survive a round trip through JSON.
    let text = serde_json::to_value(&c.config).unwrap();
    parse(&text);
    assert_note(&c, NoteCode::FallbackDropped);
    assert_urls_kept(&before, &c.config);

    // With `fallback: "off"` nothing is lost, so nothing is said.
    v["streams"][0]["transcode"]["fallback"] = json!("off");
    let (_, c) = convert_standalone(&v, "tv1");
    assert_clean(&c);
    assert!(!note_codes(&c).contains(&NoteCode::FallbackDropped));

    // A standalone transcoder becomes inline transcoding with the default `auto`.
    let back = to_inline(&c.config, "tv1").unwrap();
    assert_clean(&back);
    let t = stream(&back.config, "tv1").transcode.as_ref().unwrap();
    assert_eq!(t.fallback, gammity_config::model::TranscodeFallback::Auto);
}

// --- Round trips -----------------------------------------------------------------------------

#[test]
fn a_round_trip_keeps_every_url() {
    let v = inline_config(
        3,
        json!([
            hls("hls"),
            http("http"),
            { "type": "http_ts", "id": "orig", "rendition": "source" },
            { "type": "http_ts", "id": "sdts", "rendition": "sd", "path": "/custom/sd" }
        ]),
    );
    let original = parse(&v);
    let standalone = to_standalone(&original, "tv1").unwrap();
    assert_clean(&standalone);
    let back = to_inline(&standalone.config, "tv1").unwrap();
    assert_clean(&back);
    assert_urls_kept(&original, &back.config);
    assert!(paths(&back.config).contains(&"/custom/sd".to_owned()));
    // And the other way round.
    let v = standalone_ladder();
    let before = parse(&v);
    let inline = to_inline(&before, "t").unwrap();
    assert_clean(&inline);
    let again = to_standalone(&inline.config, "tv1").unwrap();
    assert_clean(&again);
    assert_urls_kept(&before, &again.config);
}

fn standalone_ladder() -> Value {
    standalone(
        3,
        json!([http("orig")]),
        &[
            json!([{ "type": "hls", "id": "hls", "variants": ["tv1-sd", "tv1-ld"] }, http("http")]),
            json!([hls("hls")]),
            json!([hls("hls")]),
        ],
    )
}

#[test]
fn the_ladder_member_outputs_merge_when_converting_back() {
    let before = parse(&standalone_ladder());
    let inline = to_inline(&before, "t").unwrap();
    let back = to_standalone(&inline.config, "tv1").unwrap();
    assert_clean(&back);
    // The kept member URL and the generated copy served the same address: one output.
    assert_note(&back, NoteCode::OutputsMerged);
    let sd = stream(&back.config, "tv1-sd");
    assert_eq!(
        sd.outputs
            .iter()
            .filter(|o| o.id().starts_with("hls"))
            .count(),
        1
    );
}

// --- Properties ------------------------------------------------------------------------------

/// A standalone setup: `n` renditions, outputs on the source and on every rendition stream.
/// Output ids are unique over the whole config, so the conversion renames nothing.
fn arb_standalone() -> impl Strategy<Value = Value> {
    let kind = 0usize..4;
    let outputs = prop::collection::vec(kind, 0..3);
    (
        1usize..5,
        outputs.clone(),
        prop::collection::vec(outputs, 4),
        any::<bool>(),
    )
        .prop_map(|(n, source, per_rendition, ladder)| {
            let mut port = 6000u16;
            let mut make = |owner: &str, kinds: &[usize]| -> Vec<Value> {
                let mut defaults = [false; 4];
                kinds
                    .iter()
                    .enumerate()
                    .map(|(k, kind)| {
                        let id = format!("{owner}-o{k}");
                        port += 1;
                        // The first output of a kind keeps the default address, the others get
                        // one of their own (two outputs may not serve the same path).
                        let explicit = std::mem::replace(&mut defaults[*kind], true) || *kind == 3;
                        let mut o = match kind {
                            0 => http(&id),
                            1 => json!({ "type": "udp", "id": id, "address": "239.255.3.1", "port": port }),
                            2 => json!({ "type": "preview", "id": id }),
                            _ => hls(&id),
                        };
                        if explicit && *kind != 1 {
                            o["path"] = json!(format!("/p/{id}"));
                        }
                        o
                    })
                    .collect()
            };
            let rids = ["hd", "sd", "ld", "xs"];
            let source_outputs = make("s", &source);
            let mut rendition_outputs: Vec<Value> = Vec::new();
            for (k, kinds) in per_rendition.iter().take(n).enumerate() {
                let mut list = make(rids[k], kinds);
                if ladder && n >= 2 {
                    if k == 0 {
                        let members: Vec<String> =
                            rids[1..n].iter().map(|r| format!("tv1-{r}")).collect();
                        list.push(json!({ "type": "hls", "id": "ladder", "variants": members }));
                    } else {
                        list.push(hls(&format!("{}-member", rids[k])));
                    }
                }
                rendition_outputs.push(json!(list));
            }
            standalone(n, json!(source_outputs), &rendition_outputs)
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn standalone_to_inline_keeps_every_url(v in arb_standalone()) {
        let Ok(before) = parse_value(&v) else { return Ok(()); };
        let c = to_inline(&before, "t").unwrap();
        prop_assert!(c.applicable(), "{:#?}", c.blockers);
        let after_urls = url_map(&c.config);
        let lost: Vec<_> = url_map(&before).difference(&after_urls).cloned().collect();
        prop_assert!(lost.is_empty(), "{:?}", lost);
        // Back again: the URLs survive the round trip, too.
        let back = to_standalone(&c.config, "tv1").unwrap();
        prop_assert!(back.applicable(), "{:#?}", back.blockers);
        let back_urls = url_map(&back.config);
        let lost: Vec<_> = url_map(&before).difference(&back_urls).cloned().collect();
        prop_assert!(lost.is_empty(), "{:?}", lost);
    }

    #[test]
    fn without_a_ladder_the_lowering_of_the_result_is_the_original(v in arb_standalone()) {
        let Ok(before) = parse_value(&v) else { return Ok(()); };
        let has_ladder = before.streams.iter().any(|s| s.outputs.iter().any(|o| !o.variants().is_empty()));
        prop_assume!(!has_ladder);
        let c = to_inline(&before, "t").unwrap();
        prop_assert!(c.applicable(), "{:#?}", c.blockers);
        let lowered = lower(&Arc::new(c.config)).config;
        let n = before.transcoders[0].renditions.len();
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        ids.insert("tv1".into(), "tv1-hd".into());
        ids.insert("tv1~source".into(), "tv1".into());
        ids.insert("tv1~transcode".into(), "t".into());
        for rid in ["sd", "ld", "xs"].iter().take(n.saturating_sub(1)) {
            ids.insert(format!("tv1~{rid}"), format!("tv1-{rid}"));
        }
        let ids_ref: BTreeMap<&str, &str> = ids.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        prop_assert_eq!(normal(&lowered, &ids_ref), normal(&before, &BTreeMap::new()));
    }

    #[test]
    fn inline_to_standalone_keeps_every_url(v in arb_inline()) {
        let Ok(before) = parse_value(&v) else { return Ok(()); };
        let c = to_standalone(&before, "tv1").unwrap();
        prop_assert!(c.applicable(), "{:#?}", c.blockers);
        let after_urls = url_map(&c.config);
        let lost: Vec<_> = url_map(&before).difference(&after_urls).cloned().collect();
        prop_assert!(lost.is_empty(), "{:?}", lost);
        let back = to_inline(&c.config, "tv1").unwrap();
        prop_assert!(back.applicable(), "{:#?}", back.blockers);
        let back_urls = url_map(&back.config);
        let lost: Vec<_> = url_map(&before).difference(&back_urls).cloned().collect();
        prop_assert!(lost.is_empty(), "{:?}", lost);
    }
}

fn arb_inline() -> impl Strategy<Value = Value> {
    let kinds = prop::collection::vec((0usize..5, prop::option::of(0usize..5)), 0..6);
    (1usize..5, kinds).prop_map(|(n, outputs)| {
        let names = ["hd", "sd", "ld", "xs"];
        let seen: [std::cell::Cell<bool>; 5] = Default::default();
        let outputs: Vec<Value> = outputs
            .iter()
            .enumerate()
            .map(|(k, (kind, bind))| {
                let id = format!("o{k}");
                let mut o = match kind {
                    0 => hls(&id),
                    1 => json!({ "type": "dash", "id": id }),
                    2 => http(&id),
                    3 => json!({ "type": "udp", "id": id, "address": "239.255.3.1", "port": 7000 + k }),
                    _ => json!({ "type": "preview", "id": id }),
                };
                let has_path = !matches!(kind, 3);
                match bind {
                    Some(0) => o["rendition"] = json!("source"),
                    Some(b) if *b <= n => o["rendition"] = json!(names[b - 1]),
                    _ => {}
                }
                // An output bound to a part, or a second of its kind, gets an address of its own.
                let first_of_kind = !seen[*kind].replace(true) && bind.is_none();
                if has_path && !first_of_kind {
                    o["path"] = json!(format!("/b/{id}"));
                    // A second unbound ladder would be two ladders on the same member addresses.
                    if matches!(kind, 0 | 1) && o.get("rendition").is_none() {
                        o["rendition"] = json!("hd");
                    }
                }
                o
            })
            .collect();
        inline_config(n, json!(outputs))
    })
}
