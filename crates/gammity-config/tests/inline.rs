//! Inline stream transcoding (AD-75, task 13.13b.1): the config surface, the lowering and the
//! validation of `streams[].transcode` and `outputs[].rendition`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    reason = "test helpers take the json! values they build"
)]

use std::sync::Arc;

use gammity_config::inline::{InlineMap, Role, lower};
use gammity_config::model::{Input, Output, Stream, TranscodeRecord, Video};
use gammity_config::{
    Config, IdKind, Issue, Overlay, Severity, diff, effective, parse_value, rename_id_json,
    validate,
};
use proptest::prelude::*;
use serde_json::{Value, json};

fn config(streams: Value) -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000" }] },
        "streams": streams
    })
}

fn udp(port: u16) -> Value {
    json!({ "type": "udp", "id": "in", "address": "239.255.1.1", "port": port })
}

fn h264(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn ladder() -> Value {
    json!([
        h264("hd", 1080, 6000),
        h264("sd", 576, 2000),
        h264("ld", 360, 800)
    ])
}

fn parse(v: &Value) -> Arc<Config> {
    Arc::new(parse_value(v).unwrap_or_else(|e| panic!("must parse: {e}")))
}

fn lowered(v: &Value) -> (Arc<Config>, Arc<InlineMap>) {
    let l = lower(&parse(v));
    (l.config, l.map)
}

fn stream<'c>(c: &'c Config, id: &str) -> &'c Stream {
    c.stream(id)
        .unwrap_or_else(|| panic!("stream {id} in the lowered config"))
}

fn output_ids(s: &Stream) -> Vec<&str> {
    s.outputs.iter().map(Output::id).collect()
}

fn transcode_input(s: &Stream) -> (&str, &str) {
    match s.inputs.as_slice() {
        [Input::Transcode(t)] => (t.transcoder.as_str(), t.rendition.as_str()),
        other => panic!("{}: expected one transcode input, got {other:?}", s.id),
    }
}

/// Validates and checks that no issue names an internal path or id.
fn issues(v: &Value) -> Vec<Issue> {
    let issues = validate(&parse(v));
    for i in &issues {
        assert!(!i.path.contains('~'), "internal path in {i}");
        assert!(
            !i.message.contains("~source\"")
                && !i.message.contains("~transcode\"")
                && !i.message.contains("transcoders["),
            "internal id in {i}"
        );
    }
    issues
}

fn errors(v: &Value) -> Vec<Issue> {
    issues(v)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect()
}

/// Errors without the check for internal ids (for references the operator typed).
fn raw_errors(v: &Value) -> Vec<Issue> {
    validate(&parse(v))
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect()
}

fn warnings(v: &Value) -> Vec<Issue> {
    issues(v)
        .into_iter()
        .filter(|i| i.severity == Severity::Warning)
        .collect()
}

#[track_caller]
fn assert_issue(list: &[Issue], path: &str, needle: &str) {
    assert!(
        list.iter()
            .any(|i| i.path == path && i.message.contains(needle)),
        "no issue at {path} containing {needle:?} in {list:#?}"
    );
}

// --- Lowering --------------------------------------------------------------------------------

#[test]
fn without_transcode_the_lowering_is_the_config_itself() {
    let file = parse(&config(json!([
        { "id": "a", "inputs": [udp(5000)], "outputs": [{ "type": "hls", "id": "hls" }] }
    ])));
    let l = lower(&file);
    assert!(Arc::ptr_eq(&l.config, &file));
    assert!(l.map.is_empty());
    // A disabled section keeps the stream as it is.
    let file = parse(&config(json!([
        { "id": "a", "inputs": [udp(5000)],
          "transcode": { "enabled": false, "renditions": ladder() },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ])));
    assert!(Arc::ptr_eq(&lower(&file).config, &file));
    assert!(errors(&serde_json::to_value(&*file).unwrap()).is_empty());
}

#[test]
fn one_rendition_is_the_stream_itself() {
    let (c, map) = lowered(&config(json!([
        { "id": "npo1", "name": "NPO 1", "inputs": [udp(5000)],
          "transcode": { "renditions": [h264("hd", 1080, 6000)] },
          "outputs": [{ "type": "hls", "id": "hls" }, { "type": "udp", "id": "iptv", "address": "239.255.2.1", "port": 5000 }] }
    ])));
    let ids: Vec<&str> = c.streams.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["npo1", "npo1~source"]);
    let t = &c.transcoders[0];
    assert_eq!(
        (t.id.as_str(), t.source.as_str()),
        ("npo1~transcode", "npo1~source")
    );
    let primary = stream(&c, "npo1");
    assert_eq!(transcode_input(primary), ("npo1~transcode", "hd"));
    assert_eq!(output_ids(primary), ["hls", "iptv"]);
    assert!(
        primary.outputs[0].variants().is_empty(),
        "one rendition: no ladder"
    );
    assert_eq!(primary.name.as_deref(), Some("NPO 1"));
    assert!(primary.transcode.is_none());
    let source = stream(&c, "npo1~source");
    assert!(matches!(source.inputs.as_slice(), [Input::Udp(_)]));
    assert!(source.outputs.is_empty());
    assert!(source.name.is_none());
    // The map.
    assert_eq!(map.parent_of("npo1~source"), Some("npo1"));
    assert_eq!(map.parent_of("npo1"), Some("npo1"));
    assert_eq!(map.parent_of("npo1~transcode"), Some("npo1"));
    assert_eq!(map.role("npo1~source"), Some(Role::Source));
    assert_eq!(map.role("npo1~transcode"), Some(Role::Transcoder));
    assert_eq!(
        map.role("npo1"),
        Some(Role::Rendition {
            rendition: "hd",
            primary: true
        })
    );
    assert_eq!(map.parts("npo1"), ["npo1", "npo1~source"]);
    assert_eq!(map.source("npo1"), Some("npo1~source"));
    assert_eq!(map.transcoder("npo1"), Some("npo1~transcode"));
    assert!(map.is_hidden("npo1~source") && !map.is_hidden("npo1"));
    // Lowered once, the result lowers to itself.
    assert!(Arc::ptr_eq(&lower(&c).config, &c));
}

#[test]
fn three_renditions_with_every_output_type() {
    let v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "transcode": { "renditions": ladder() },
          "outputs": [
            { "type": "hls", "id": "hls", "container": "fmp4" },
            { "type": "dash", "id": "dash" },
            { "type": "udp", "id": "iptv", "address": "239.255.2.1", "port": 5000 },
            { "type": "srt", "id": "srt", "mode": "listener", "port": 9000 },
            { "type": "preview", "id": "preview" },
            { "type": "link", "id": "link" }
          ] }
    ]));
    let (c, map) = lowered(&v);
    let ids: Vec<&str> = c.streams.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["npo1", "npo1~source", "npo1~sd", "npo1~ld"]);
    let primary = stream(&c, "npo1");
    assert_eq!(
        output_ids(primary),
        ["hls", "dash", "iptv", "srt", "preview", "link"]
    );
    for o in &primary.outputs[..2] {
        assert_eq!(o.variants(), ["npo1~sd", "npo1~ld"]);
    }
    for (id, rendition) in [("npo1~sd", "sd"), ("npo1~ld", "ld")] {
        let member = stream(&c, id);
        assert_eq!(transcode_input(member), ("npo1~transcode", rendition));
        assert_eq!(
            output_ids(member),
            ["hls", "dash"],
            "{id}: the ladder copies"
        );
        for o in &member.outputs {
            assert!(o.variants().is_empty());
            assert!(o.rendition_setting().is_none());
        }
        assert_eq!(
            member.outputs[0].http_path(id).as_deref(),
            Some(format!("/hls/{id}").as_str())
        );
        assert_eq!(
            map.role(id),
            Some(Role::Rendition {
                rendition,
                primary: false
            })
        );
    }
    // URLs of the stream do not change.
    assert_eq!(
        primary.outputs[0].http_path("npo1").as_deref(),
        Some("/hls/npo1")
    );
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn outputs_bound_to_the_source_or_one_rendition() {
    let v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "transcode": { "renditions": ladder() },
          "outputs": [
            { "type": "hls", "id": "hls" },
            { "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/npo1-orig" },
            { "type": "srt", "id": "contrib", "mode": "listener", "port": 9000, "rendition": "sd" },
            { "type": "http_ts", "id": "sd", "rendition": "sd" },
            { "type": "hls", "id": "single", "rendition": "ld", "path": "/single/{id}" }
          ] }
    ]));
    let (c, map) = lowered(&v);
    let source = stream(&c, "npo1~source");
    assert_eq!(output_ids(source), ["orig"]);
    assert_eq!(
        source.outputs[0].http_path(&source.id).as_deref(),
        Some("/play/npo1-orig")
    );
    let sd = stream(&c, "npo1~sd");
    assert_eq!(output_ids(sd), ["hls", "contrib", "sd"]);
    assert_eq!(
        sd.outputs[2].http_path(&sd.id).as_deref(),
        Some("/play/npo1~sd"),
        "the default template with the part address"
    );
    let ld = stream(&c, "npo1~ld");
    assert_eq!(output_ids(ld), ["hls", "single"]);
    assert!(ld.outputs[1].variants().is_empty(), "a single variant");
    assert_eq!(output_ids(stream(&c, "npo1")), ["hls"]);
    // Paths of a part map back to the file.
    assert_eq!(
        map.file_path("streams[2].outputs[2].path"),
        "streams[0].outputs[3].path"
    );
    assert_eq!(
        map.file_path("streams[1].outputs[0]"),
        "streams[0].outputs[1]"
    );
    assert_eq!(
        map.file_path("streams[2].inputs[0]"),
        "streams[0].transcode.renditions[1]"
    );
    assert_eq!(
        map.file_path("streams[0].outputs[0].variants[1]"),
        "streams[0].outputs[0]"
    );
    assert_eq!(
        map.file_path("transcoders[0].renditions[2].video"),
        "streams[0].transcode.renditions[2].video"
    );
    assert_eq!(map.file_path("transcoders[0].source"), "streams[0]");
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn the_archive_records_the_output_or_the_source() {
    let stream_with = |record: Option<&str>| {
        let mut transcode = json!({ "renditions": ladder() });
        if let Some(r) = record {
            transcode["record"] = json!(r);
        }
        let mut v = config(json!([
            { "id": "npo1", "inputs": [udp(5000)], "transcode": transcode,
              "dvr": { "retention_h": 24 }, "outputs": [{ "type": "hls", "id": "hls" }] }
        ]));
        v["settings"] = json!({ "dvr": { "dir": "/srv/gammity-dvr" } });
        v
    };
    let (c, _) = lowered(&stream_with(None));
    assert!(stream(&c, "npo1").dvr.is_some());
    assert!(stream(&c, "npo1~source").dvr.is_none());
    let (c, _) = lowered(&stream_with(Some("source")));
    assert!(stream(&c, "npo1").dvr.is_none());
    assert!(stream(&c, "npo1~source").dvr.is_some());
    assert!(stream(&c, "npo1~sd").dvr.is_none());
    for record in [None, Some("source")] {
        let e = errors(&stream_with(record));
        assert!(e.is_empty(), "{e:#?}");
    }
    // The model: `output` is the default and not written.
    let file = parse(&stream_with(Some("output")));
    let t = file.streams[0].transcode.as_ref().unwrap();
    assert_eq!(t.record, TranscodeRecord::Output);
    assert!(!serde_json::to_string(&*file).unwrap().contains("record"));
}

#[test]
fn a_copied_video_passes_through_the_transcoder() {
    let v = config(json!([
        { "id": "radio", "inputs": [udp(5000)],
          "transcode": { "renditions": [
              { "id": "fix", "video": "copy", "audio": { "codec": "aac", "bitrate_kbps": 128 } }
          ] },
          "outputs": [{ "type": "http_ts", "id": "http" }] }
    ]));
    let (c, _) = lowered(&v);
    assert!(matches!(
        c.transcoders[0].renditions[0].video,
        Video::Copy(_)
    ));
    assert_eq!(
        transcode_input(stream(&c, "radio")),
        ("radio~transcode", "fix")
    );
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn a_profile_supplies_the_renditions() {
    let mut v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "transcode": { "profile": "ladder", "gop_s": 4 },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    v["transcode_profiles"] = json!([{ "id": "ladder", "gop_s": 2, "renditions": ladder() }]);
    let (c, _) = lowered(&v);
    let t = &c.transcoders[0];
    assert_eq!(t.profile.as_deref(), Some("ladder"));
    assert!(
        t.renditions.is_empty(),
        "the profile is resolved by the resolver"
    );
    assert_eq!(t.gop_s, Some(4.0));
    let ids: Vec<&str> = c.streams.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["npo1", "npo1~source", "npo1~sd", "npo1~ld"]);
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn on_demand_play_and_nodes_go_on_every_part() {
    let v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)], "on_demand": { "idle_timeout_s": 30 },
          "play": { "require": "none" }, "enabled": true,
          "transcode": { "renditions": ladder() },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    let (c, map) = lowered(&v);
    for id in map.parts("npo1") {
        let s = stream(&c, id);
        assert_eq!(
            s.on_demand.as_ref().map(|o| o.idle_timeout_s),
            Some(30),
            "{id}"
        );
        assert!(s.play.is_some(), "{id}");
        assert!(s.enabled, "{id}");
    }
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
    // A disabled stream disables every part and its transcoder.
    let mut off = v;
    off["streams"][0]["enabled"] = json!(false);
    let (c, map) = lowered(&off);
    assert!(map.parts("npo1").iter().all(|id| !stream(&c, id).enabled));
    assert!(!c.transcoders[0].enabled);
    let issues = issues(&off);
    assert!(issues.is_empty(), "{issues:#?}");
}

#[test]
fn the_xmltv_id_of_a_stream_belongs_to_the_stream_not_to_its_renditions() {
    // The guide goes on every rendition (the EIT they generate), but the channel of an XMLTV
    // export is the stream: the other renditions must not claim its id.
    let mut v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "epg": { "source": "guide", "channel": "ch1", "xmltv_id": "npo1.example.net" },
          "transcode": { "renditions": ladder() },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    v["epg"] = json!({ "sources": [{ "id": "guide", "type": "xmltv", "path": "/guide.xml" }] });
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
    let (c, map) = lowered(&v);
    let xmltv = |id: &str| {
        let epg = stream(&c, id).epg.as_ref().expect("the guide");
        (epg.channel.clone(), epg.xmltv_id.clone())
    };
    assert_eq!(
        xmltv("npo1"),
        ("ch1".to_owned(), Some("npo1.example.net".to_owned()))
    );
    for part in ["npo1~sd", "npo1~ld"] {
        assert_eq!(xmltv(part), ("ch1".to_owned(), None), "{part}");
    }
    assert!(map.is_hidden("npo1~sd"));
}

fn cluster_config(transcode_placement: Option<Value>) -> Value {
    let mut transcode = json!({ "renditions": ladder() });
    if let Some(p) = transcode_placement {
        transcode["placement"] = p;
    }
    let mut v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "placement": { "ingest": "ingest", "deliver": ["edge"] },
          "transcode": transcode,
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    v["http"] = json!({ "listeners": [
        { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
        { "bind": "127.0.0.1:8443", "roles": ["cluster"] }
    ] });
    v["cluster"] = json!({
        "id": "ingest-1",
        "secret": "0123456789abcdef0123456789abcdef",
        "allow_plaintext": true,
        "nodes": [
            { "id": "ingest-1", "url": "http://127.0.0.1:8443", "roles": ["controller", "ingest"] },
            { "id": "gpu-1", "url": "http://127.0.0.2:8443", "roles": ["controller", "transcode"] },
            { "id": "edge-1", "url": "http://127.0.0.3:8443", "play_url": "https://edge1.example.net",
              "roles": ["controller", "deliver"] }
        ],
        "groups": [
            { "id": "ingest", "nodes": ["ingest-1"], "roles": ["ingest"] },
            { "id": "gpu", "nodes": ["gpu-1"], "roles": ["transcode"] },
            { "id": "edge", "nodes": ["edge-1"], "roles": ["deliver"] }
        ]
    });
    v
}

#[test]
fn placement_goes_on_the_source_and_transcode_placement_on_the_worker() {
    let v = cluster_config(Some(json!({ "group": "gpu", "priority": 5 })));
    let (c, map) = lowered(&v);
    assert!(stream(&c, "npo1~source").placement.is_some());
    assert!(stream(&c, "npo1").placement.is_none());
    let p = c.transcoders[0].placement.as_ref().unwrap();
    assert_eq!((p.group.as_str(), p.priority), ("gpu", 5));
    assert!(!map.streams()[0].placement_defaulted);
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn without_transcode_placement_the_worker_runs_in_the_ingest_group() {
    let v = cluster_config(None);
    let (c, map) = lowered(&v);
    assert_eq!(
        c.transcoders[0]
            .placement
            .as_ref()
            .map(|p| p.group.as_str()),
        Some("ingest")
    );
    assert!(map.streams()[0].placement_defaulted);
    // The ingest group has no transcode role: the error names the field to set.
    let e = errors(&v);
    assert_issue(
        &e,
        "streams[0].transcode.placement",
        "transcode.placement.group",
    );
    assert_eq!(e.len(), 1, "{e:#?}");
    // With the role on the ingest group the default is fine.
    let mut ok = v;
    ok["cluster"]["groups"][0]["roles"] = json!(["ingest", "transcode"]);
    ok["cluster"]["nodes"][0]["roles"] = json!(["controller", "ingest", "transcode"]);
    let e = errors(&ok);
    assert!(e.is_empty(), "{e:#?}");
    // Outside a cluster nothing is defaulted.
    let plain = config(json!([
        { "id": "npo1", "inputs": [udp(5000)], "transcode": { "renditions": ladder() } }
    ]));
    let (c, _) = lowered(&plain);
    assert!(c.transcoders[0].placement.is_none());
}

#[test]
fn processing_is_split_at_the_transcoder() {
    let v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "transcode": { "renditions": ladder() },
          "processing": {
            "psi": { "sdt_interval_ms": 1000, "tdt": "generate" },
            "set_pnr": 7, "set_tsid": 8, "set_onid": 9,
            "service": { "name": "NPO 1", "provider": "NPO" },
            "pid_layout": "normalize",
            "drop_pids": ["teletext"],
            "languages": { "audio": ["nld"] },
            "ca": "strip",
            "scte35": { "insert": true },
            "timestamps": "passthrough"
          },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    let file = parse(&v);
    let p = &file.streams[0].processing;
    let (c, map) = lowered(&v);
    let src = &stream(&c, "npo1~source").processing;
    assert_eq!(src.drop_pids, p.drop_pids);
    assert_eq!(src.languages, p.languages);
    assert_eq!(src.ca, p.ca);
    assert_eq!(src.scte35, p.scte35);
    assert_eq!(src.timestamps, p.timestamps);
    assert_eq!(src.service, p.service);
    assert_eq!(src.set_pnr, Some(7));
    assert_eq!(src.set_tsid, None);
    assert_eq!(src.psi, Default::default(), "the source regenerates PSI");
    assert_eq!(src.pid_layout, Default::default());
    for id in map
        .parts("npo1")
        .into_iter()
        .filter(|id| *id != "npo1~source")
    {
        let r = &stream(&c, id).processing;
        assert_eq!(r.psi, p.psi, "{id}");
        assert_eq!(
            (r.set_pnr, r.set_tsid, r.set_onid),
            (Some(7), Some(8), Some(9))
        );
        assert_eq!(r.service, p.service);
        assert_eq!(r.pid_layout, p.pid_layout);
        assert!(r.drop_pids.is_empty() && r.languages == Default::default());
        assert_eq!(r.ca, Default::default());
        assert!(r.scte35.is_none());
    }
    let e = errors(&v);
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn descriptive_sections_go_on_the_primary_and_scramble_on_renditions_with_outputs() {
    let v = config(json!([
        { "id": "npo1", "name": "NPO 1", "tags": ["nl"], "category": "news",
          "logo": "https://example.net/logo.png", "tvg_id": "npo1.nl",
          "inputs": [udp(5000)], "backup": { "down_after_s": 3 },
          "quality": { "enabled": true },
          "scramble": { "cas": [{ "id": "c" }] },
          "transcode": { "renditions": ladder() },
          "outputs": [
            { "type": "udp", "id": "iptv", "address": "239.255.2.1", "port": 5000 },
            { "type": "udp", "id": "sd", "address": "239.255.2.2", "port": 5000, "rendition": "sd" }
          ] }
    ]));
    let (c, _) = lowered(&v);
    let primary = stream(&c, "npo1");
    assert_eq!(primary.name.as_deref(), Some("NPO 1"));
    assert_eq!(primary.tags, ["nl"]);
    assert_eq!(primary.category.as_deref(), Some("news"));
    assert!(primary.logo.is_some() && primary.tvg_id.is_some());
    assert!(primary.quality != Default::default());
    assert!(primary.scramble.is_some());
    assert_eq!(primary.backup, Default::default());
    let source = stream(&c, "npo1~source");
    assert_eq!(source.backup.down_after_s, Some(3));
    assert!(
        source.scramble.is_none(),
        "the transcoder reads the source in the clear"
    );
    assert!(stream(&c, "npo1~sd").scramble.is_some(), "has an output");
    assert!(stream(&c, "npo1~ld").scramble.is_none(), "has no output");
    for id in ["npo1~source", "npo1~sd", "npo1~ld"] {
        let s = stream(&c, id);
        assert!(
            s.name.is_none() && s.tags.is_empty() && s.category.is_none(),
            "{id}"
        );
    }
}

#[test]
fn hidden_ids_cannot_clash_with_configured_ones() {
    // A `~` never passes the id rule of a configured stream.
    let v = config(json!([{ "id": "a~source", "inputs": [udp(5000)] }]));
    assert_issue(&validate(&parse(&v)), "streams[0].id", "invalid id");
}

// --- Properties --------------------------------------------------------------------------------

fn arb_inline_config() -> impl Strategy<Value = Value> {
    let kinds = prop::collection::vec((0usize..6, prop::option::of(0usize..5)), 0..7);
    (1usize..5, kinds, any::<bool>(), any::<bool>()).prop_map(
        |(n, outputs, enabled, transcode_enabled)| {
            let names = ["hd", "sd", "ld", "xs"];
            let renditions: Vec<Value> = names[..n]
                .iter()
                .map(|id| h264(id, 360, 800))
                .collect();
            let outputs: Vec<Value> = outputs
                .iter()
                .enumerate()
                .map(|(k, (kind, bind))| {
                    let id = format!("o{k}");
                    let mut o = match kind {
                        0 => json!({ "type": "hls", "id": id }),
                        1 => json!({ "type": "dash", "id": id }),
                        2 => json!({ "type": "http_ts", "id": id }),
                        3 => json!({ "type": "udp", "id": id, "address": "239.255.3.1", "port": 6000 + k }),
                        4 => json!({ "type": "preview", "id": id }),
                        _ => json!({ "type": "link", "id": id }),
                    };
                    match bind {
                        Some(0) => o["rendition"] = json!("source"),
                        Some(b) if *b <= n => o["rendition"] = json!(names[b - 1]),
                        _ => {}
                    }
                    o
                })
                .collect();
            config(json!([
                { "id": "plain", "inputs": [udp(4000)], "outputs": [{ "type": "http_ts", "id": "http" }] },
                { "id": "tv", "enabled": enabled, "inputs": [udp(5000)],
                  "transcode": { "enabled": transcode_enabled, "renditions": renditions },
                  "outputs": outputs }
            ]))
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn lowering_is_deterministic_idempotent_and_keeps_every_output(v in arb_inline_config()) {
        let file = parse(&v);
        let a = lower(&file);
        let b = lower(&file);
        prop_assert_eq!(&*a.config, &*b.config);
        prop_assert_eq!(&*a.map, &*b.map);
        // Lowered once there is nothing left to lower.
        prop_assert!(Arc::ptr_eq(&lower(&a.config).config, &a.config));
        prop_assert!(a.config.streams.iter().all(|s| s.transcode.is_none() || !s.transcode.as_ref().unwrap().enabled));
        // Every output of the file runs exactly once outside the ladder copies.
        if file.streams[1].inline_transcode().is_some() {
            for o in &file.streams[1].outputs {
                let carriers: Vec<&Stream> = a.config.streams.iter()
                    .filter(|s| s.outputs.iter().any(|x| x.id() == o.id()))
                    .collect();
                let ladder = o.rendition_setting().is_none()
                    && matches!(o, Output::Hls(_) | Output::Dash(_))
                    && file.streams[1].transcode.as_ref().unwrap().renditions.len() >= 2;
                if ladder {
                    prop_assert_eq!(carriers.len(), file.streams[1].transcode.as_ref().unwrap().renditions.len());
                } else {
                    prop_assert_eq!(carriers.len(), 1);
                }
                for s in carriers {
                    prop_assert!(s.outputs.iter().all(|x| x.rendition_setting().is_none()));
                }
            }
        }
        // No issue ever names an internal path.
        for i in validate(&file) {
            prop_assert!(!i.path.contains('~'), "{}", i);
        }
    }

    #[test]
    fn a_config_without_transcode_lowers_to_itself(n in 0usize..5) {
        let streams: Vec<Value> = (0..n)
            .map(|k| json!({ "id": format!("s{k}"), "inputs": [udp(5000 + u16::try_from(k).unwrap())],
                             "outputs": [{ "type": "hls", "id": "hls" }] }))
            .collect();
        let file = parse(&config(json!(streams)));
        prop_assert!(Arc::ptr_eq(&lower(&file).config, &file));
        prop_assert!(Arc::ptr_eq(&effective::merge(&file, &Overlay::default()).config, &file));
    }
}

// --- The example equals the separate-streams model ----------------------------------------

#[test]
fn the_example_lowers_to_the_hand_written_separate_streams_config() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/transcode-inline.json");
    let text = std::fs::read_to_string(path).unwrap();
    let loaded = gammity_config::load_str(&text).unwrap_or_else(|e| panic!("{e}"));
    assert!(loaded.warnings.is_empty(), "{:#?}", loaded.warnings);
    let file = Arc::new(loaded.config);
    let lowered = lower(&file);
    // The same setup written by hand in the separate-streams model, with readable ids.
    let mut hand: Value = serde_json::from_str(&text).unwrap();
    let news = hand["streams"][0].clone();
    let transcode = news["transcode"].clone();
    let mut transcoder = transcode;
    transcoder["id"] = json!("news-t");
    transcoder["source"] = json!("news-src");
    hand["transcoders"] = json!([transcoder]);
    let input = |rendition: &str| json!([{ "type": "transcode", "id": "transcode", "transcoder": "news-t", "rendition": rendition }]);
    hand["streams"] = json!([
        { "id": "news", "name": news["name"], "inputs": input("hd"),
          "outputs": [
            { "type": "hls", "id": "hls", "variants": ["news-md", "news-sd"] },
            { "type": "http_ts", "id": "http" }
          ] },
        { "id": "news-src", "inputs": news["inputs"],
          "outputs": [{ "type": "http_ts", "id": "orig", "path": "/play/news-orig" }] },
        { "id": "news-md", "inputs": input("md"), "outputs": [{ "type": "hls", "id": "hls" }] },
        { "id": "news-sd", "inputs": input("sd"), "outputs": [{ "type": "hls", "id": "hls" }] }
    ]);
    let hand = gammity_config::load_value(&hand)
        .unwrap_or_else(|e| panic!("the hand-written config: {e}"))
        .config;
    // Modulo the ids.
    let renamed = serde_json::to_string(&*lowered.config)
        .unwrap()
        .replace("news~source", "news-src")
        .replace("news~transcode", "news-t")
        .replace("news~md", "news-md")
        .replace("news~sd", "news-sd");
    let renamed: Config = serde_json::from_str(&renamed).unwrap();
    assert_eq!(
        serde_json::to_value(&renamed).unwrap(),
        serde_json::to_value(&hand).unwrap()
    );
}

// --- Validation ---------------------------------------------------------------------------

fn inline(transcode: Value, outputs: Value) -> Value {
    config(json!([
        { "id": "npo1", "inputs": [udp(5000)], "transcode": transcode, "outputs": outputs }
    ]))
}

#[test]
fn a_rendition_needs_a_transcoded_stream() {
    let v = config(json!([
        { "id": "a", "inputs": [udp(5000)],
          "outputs": [{ "type": "http_ts", "id": "http", "rendition": "sd" }] }
    ]));
    assert_issue(
        &errors(&v),
        "streams[0].outputs[0].rendition",
        "not transcoded",
    );
    let mut v = config(json!([]));
    v["multiplexes"] = json!([
        { "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "services": [],
          "outputs": [{ "type": "http_ts", "id": "http", "rendition": "sd" }] }
    ]);
    assert_issue(
        &errors(&v),
        "multiplexes[0].outputs[0].rendition",
        "only for",
    );
}

#[test]
fn a_rendition_names_a_rendition_or_the_source() {
    let v = inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "http_ts", "id": "http", "rendition": "md" }]),
    );
    let e = errors(&v);
    assert_issue(&e, "streams[0].outputs[0].rendition", "\"md\"");
    assert!(e[0].message.contains("source"), "{e:#?}");
}

#[test]
fn rendition_ids_are_unique_valid_and_not_reserved() {
    for (reserved, expected) in [
        ("source", "reserved"),
        ("transcode", "reserved"),
        ("all", "reserved"),
    ] {
        let v = inline(
            json!({ "renditions": [h264("hd", 1080, 6000), h264(reserved, 576, 2000)] }),
            json!([]),
        );
        assert_issue(
            &errors(&v),
            "streams[0].transcode.renditions[1].id",
            expected,
        );
    }
    let v = inline(
        json!({ "renditions": [h264("hd", 1080, 6000), h264("hd", 576, 2000)] }),
        json!([]),
    );
    let e = errors(&v);
    assert_issue(
        &e,
        "streams[0].transcode.renditions[1].id",
        "streams[0].transcode.renditions[0]",
    );
    let v = inline(
        json!({ "renditions": [h264("hd", 1080, 6000), h264("S D", 576, 2000)] }),
        json!([]),
    );
    assert_issue(
        &errors(&v),
        "streams[0].transcode.renditions[1].id",
        "invalid id",
    );
    // A reserved id in the profile.
    let mut v = inline(json!({ "profile": "p" }), json!([]));
    v["transcode_profiles"] = json!([{ "id": "p", "renditions": [h264("all", 576, 2000)] }]);
    assert_issue(&errors(&v), "streams[0].transcode.profile", "reserved");
}

#[test]
fn at_least_one_rendition_and_a_known_profile() {
    let v = inline(json!({}), json!([]));
    assert_issue(
        &errors(&v),
        "streams[0].transcode.renditions",
        "at least one rendition",
    );
    let v = inline(json!({ "profile": "nope" }), json!([]));
    let e = errors(&v);
    assert_issue(&e, "streams[0].transcode.profile", "\"nope\"");
    assert_issue(
        &e,
        "streams[0].transcode.renditions",
        "at least one rendition",
    );
    // A known profile with renditions lowers; an unknown one next to own renditions is still
    // reported once.
    let v = inline(
        json!({ "profile": "nope", "renditions": ladder() }),
        json!([]),
    );
    let e = errors(&v);
    assert_eq!(
        e.iter()
            .filter(|i| i.path == "streams[0].transcode.profile")
            .count(),
        1,
        "{e:#?}"
    );
}

#[test]
fn variants_are_refused_on_a_transcoded_stream() {
    let mut v = inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "hls", "id": "hls", "variants": ["other"] }]),
    );
    v["streams"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "other", "inputs": [udp(6000)], "outputs": [{ "type": "hls", "id": "hls" }] }));
    assert_issue(
        &errors(&v),
        "streams[0].outputs[0].variants",
        "remove variants",
    );
}

#[test]
fn psi_passthrough_is_refused_with_transcode() {
    let mut v = inline(json!({ "renditions": ladder() }), json!([]));
    v["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" } });
    assert_issue(&errors(&v), "streams[0].processing.psi.mode", "regenerate");
}

#[test]
fn open_gops_are_refused_for_a_ladder_only() {
    let hls = json!([{ "type": "hls", "id": "hls" }]);
    let v = inline(
        json!({ "hw": "none", "open_gop": true, "renditions": ladder() }),
        hls.clone(),
    );
    assert_issue(&errors(&v), "streams[0].transcode.open_gop", "ABR ladder");
    // One rendition, or the ladder bound to one rendition: no ladder.
    let v = inline(
        json!({ "hw": "none", "open_gop": true, "renditions": [h264("hd", 1080, 6000)] }),
        hls,
    );
    assert!(errors(&v).is_empty());
    let v = inline(
        json!({ "hw": "none", "open_gop": true, "renditions": ladder() }),
        json!([{ "type": "hls", "id": "hls", "rendition": "hd" }]),
    );
    assert!(errors(&v).is_empty());
}

#[test]
fn passed_si_tables_are_warned_about() {
    let mut v = inline(json!({ "renditions": ladder() }), json!([]));
    v["streams"][0]["processing"] = json!({ "psi": { "eit": "pass", "nit": "pass" } });
    let w = warnings(&v);
    assert_issue(
        &w,
        "streams[0].processing.psi.eit",
        "does not survive transcoding",
    );
    assert_issue(
        &w,
        "streams[0].processing.psi.nit",
        "does not survive transcoding",
    );
    // Not for a disabled section.
    v["streams"][0]["transcode"]["enabled"] = json!(false);
    assert!(warnings(&v).iter().all(|i| !i.path.contains("psi")));
}

#[test]
fn a_transcoder_reading_a_transcoded_stream_is_warned_about() {
    let mut v = inline(json!({ "renditions": ladder() }), json!([]));
    v["transcoders"] =
        json!([{ "id": "again", "source": "npo1", "renditions": [h264("x", 360, 500)] }]);
    v["streams"].as_array_mut().unwrap().push(json!({
        "id": "again-x", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "again", "rendition": "x" }]
    }));
    assert_issue(&warnings(&v), "transcoders[0].source", "a second time");
    assert!(errors(&v).is_empty(), "{:#?}", errors(&v));
}

#[test]
fn a_disabled_section_is_still_checked() {
    let v = inline(
        json!({ "enabled": false, "gop_s": 2, "gop_frames": 50, "renditions": ladder() }),
        json!([]),
    );
    let e = errors(&v);
    assert!(
        e.iter().any(|i| i.path.starts_with("streams[0].transcode")),
        "{e:#?}"
    );
    // And the same rule fires for the enabled section, at the same path.
    let v = inline(
        json!({ "gop_s": 2, "gop_frames": 50, "renditions": ladder() }),
        json!([]),
    );
    let enabled = errors(&v);
    assert_eq!(
        e.iter().map(|i| &i.path).collect::<Vec<_>>(),
        enabled.iter().map(|i| &i.path).collect::<Vec<_>>()
    );
}

#[test]
fn issues_of_a_part_are_reported_on_the_stream() {
    // An output of a rendition clashes with a path of another stream.
    let v = config(json!([
        { "id": "other", "inputs": [udp(6000)], "outputs": [{ "type": "http_ts", "id": "http" }] },
        { "id": "npo1", "inputs": [udp(5000)], "on_demand": {},
          "transcode": { "renditions": ladder() },
          "outputs": [
            { "type": "hls", "id": "hls" },
            { "type": "http_ts", "id": "sd", "rendition": "sd", "path": "/play/other" },
            { "type": "udp", "id": "push", "address": "239.255.2.1", "port": 5000, "rendition": "ld" }
          ] }
    ]));
    let e = errors(&v);
    assert_issue(&e, "streams[1].outputs[1].path", "/play/other");
    assert_issue(&e, "streams[1].outputs[2]", "on_demand");
    // An input problem of the stream is reported on its input.
    let mut bad = v.clone();
    bad["streams"][1]["inputs"][0]["port"] = json!(0);
    assert!(
        errors(&bad)
            .iter()
            .any(|i| i.path.starts_with("streams[1].inputs[0]")),
        "{:#?}",
        errors(&bad)
    );
    // Every issue once, even when copies of a ladder output share it.
    let mut seg = v;
    seg["streams"][1]["outputs"][0]["segment_s"] = json!(0);
    let e = errors(&seg);
    assert_eq!(
        e.iter()
            .filter(|i| i.path.starts_with("streams[1].outputs[0]"))
            .count(),
        1,
        "{e:#?}"
    );
}

#[test]
fn only_rendition_addresses_can_be_referenced() {
    let mut v = inline(json!({ "renditions": ladder() }), json!([]));
    v["multiplexes"] = json!([
        { "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "nit": { "mode": "off" },
          "services": [
            { "service_id": 1, "stream": "npo1~sd" },
            { "service_id": 2, "stream": "npo1~source" },
            { "service_id": 3, "stream": "npo1~hd" },
            { "service_id": 4, "stream": "npo1~transcode" }
          ] }
    ]);
    v["transcoders"] =
        json!([{ "id": "t", "source": "npo1~sd", "renditions": [h264("x", 360, 500)] }]);
    let e = raw_errors(&v);
    assert!(
        e.iter()
            .all(|i| i.path != "multiplexes[0].services[0].stream"),
        "{e:#?}"
    );
    assert_issue(
        &e,
        "multiplexes[0].services[1].stream",
        "rendition \"source\"",
    );
    assert_issue(&e, "multiplexes[0].services[2].stream", "first rendition");
    assert_issue(
        &e,
        "multiplexes[0].services[3].stream",
        "\"npo1~sd\", \"npo1~ld\"",
    );
    assert_issue(&e, "transcoders[0].source", "itself");
    // An unknown stream lists no internal part as a choice.
    v["multiplexes"][0]["services"] = json!([{ "service_id": 1, "stream": "nope" }]);
    let e = raw_errors(&v);
    let unknown = e
        .iter()
        .find(|i| i.path == "multiplexes[0].services[0].stream")
        .unwrap();
    assert!(!unknown.message.contains('~'), "{unknown}");
}

#[test]
fn rendition_parts_fail_over_to_their_fallback_whatever_the_failover_settings() {
    use gammity_config::model::BackupMode;
    for (stream_mode, warm) in [("disabled", true), ("passive", true), ("active", false)] {
        let mut v = config(json!([
            { "id": "npo1",
              "inputs": [udp(5000),
                         { "type": "image", "id": "slate", "path": "/srv/slate.png" }],
              "backup": { "mode": stream_mode, "warm_standby": warm },
              "transcode": { "renditions": ladder() },
              "outputs": [{ "type": "hls", "id": "hls" }] }
        ]));
        v["settings"] = json!({ "failover": { "warm_standby": true, "warm_on_degraded": true } });
        let (c, _) = lowered(&v);
        // The stream's own redundancy stays in front of the transcoder.
        assert_eq!(
            stream(&c, "npo1~source").backup.warm_standby,
            Some(warm),
            "{stream_mode}"
        );
        for id in ["npo1", "npo1~sd", "npo1~ld"] {
            let b = &stream(&c, id).backup;
            assert!(
                stream(&c, id)
                    .inputs
                    .iter()
                    .any(|i| matches!(i, Input::Fallback(_))),
                "{id} has its fallback"
            );
            assert_eq!(b.mode, Some(BackupMode::Active), "{stream_mode}: {id}");
            assert_eq!(b.warm_standby, Some(false), "{stream_mode}: {id}");
            assert_eq!(b.warm_on_degraded, Some(false), "{stream_mode}: {id}");
        }
    }
}

#[test]
fn a_fallback_needs_an_absolute_path_or_a_url() {
    let with = |slate: Value| {
        config(json!([
            { "id": "npo1", "inputs": [udp(5000), slate],
              "transcode": { "renditions": ladder() },
              "outputs": [{ "type": "hls", "id": "hls" }] }
        ]))
    };
    let has_fallback = |v: &Value| {
        let (c, _) = lowered(v);
        stream(&c, "npo1~sd")
            .inputs
            .iter()
            .any(|i| matches!(i, Input::Fallback(_)))
    };
    let relative = with(json!({ "type": "image", "id": "slate", "path": "slates/slate.png" }));
    assert!(!has_fallback(&relative));
    assert_issue(
        &warnings(&relative),
        "streams[0].inputs[1].path",
        "not an absolute path",
    );
    for slate in [
        json!({ "type": "image", "id": "slate", "path": "/srv/slate.png" }),
        json!({ "type": "image", "id": "slate", "url": "https://slates.example/slate.png" }),
    ] {
        let v = with(slate);
        assert!(has_fallback(&v));
        assert!(
            warnings(&v).iter().all(|i| !i.message.contains("absolute")),
            "{:#?}",
            warnings(&v)
        );
    }
}

#[test]
fn the_internal_transcoder_cannot_feed_a_transcode_input() {
    let mut v = inline(json!({ "renditions": ladder() }), json!([]));
    v["streams"].as_array_mut().unwrap().push(json!({
        "id": "copy",
        "inputs": [{ "type": "transcode", "id": "t", "transcoder": "npo1~transcode",
                     "rendition": "sd" }]
    }));
    let e = raw_errors(&v);
    assert_issue(
        &e,
        "streams[1].inputs[0].transcoder",
        "is the transcoder of stream \"npo1\"",
    );
}

#[test]
fn an_output_of_the_source_on_a_scrambled_stream_is_warned_about() {
    let mut v = inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/orig" }]),
    );
    v["streams"][0]["scramble"] = json!({ "cas": [{ "id": "c" }] });
    let all = validate(&parse(&v));
    assert_issue(&all, "streams[0].outputs[0].rendition", "in the clear");
}

// --- Effective config, diff, rename, schema -------------------------------------------------

#[test]
fn the_effective_config_is_the_lowered_one_with_inline_markers() {
    let file = parse(&inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "hls", "id": "hls" }]),
    ));
    let e = effective::merge(&file, &Overlay::default());
    assert!(!Arc::ptr_eq(&e.config, &file));
    assert!(Arc::ptr_eq(&e.file, &file));
    assert_eq!(e.config.streams.len(), 4);
    assert_eq!(e.inline.parts("npo1").len(), 4);
    for id in ["npo1~source", "npo1~sd", "npo1~ld"] {
        let origin = e.markers.stream(id).expect(id);
        assert_eq!(origin.origin, effective::ORIGIN_INLINE);
        assert!(origin.reason.contains("\"npo1\""));
    }
    assert!(
        e.markers.stream("npo1").is_none(),
        "the stream itself is not derived"
    );
    // The file stays as written.
    assert!(file.streams[0].transcode.is_some());
    assert_eq!(file.streams.len(), 1);
    // `of_file` and `placed` lower as well.
    let of = effective::Effective::of_file(Arc::clone(&file));
    assert_eq!(*of.config, *e.config);
    assert_eq!(*effective::placed(&file), *e.config);
}

#[test]
fn a_change_of_the_transcoding_is_reported_on_the_parent() {
    let base = inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "hls", "id": "hls" }]),
    );
    let mut changed = base.clone();
    changed["streams"][0]["transcode"]["gop_s"] = json!(4);
    let (old, new) = (parse(&base), parse(&changed));
    // At runtime (lowered): only the worker, named on the parent.
    let (lo, ln) = (lower(&old).config, lower(&new).config);
    let d = diff(&lo, &ln);
    assert!(d.changed_streams().next().is_none(), "{:?}", d.streams);
    let section = d
        .sections
        .iter()
        .find(|s| s.section == gammity_config::Section::Transcoders)
        .unwrap();
    assert_eq!(section.fields, ["streams[npo1].transcode"]);
    // Between file configs: the same field.
    let d = diff(&old, &new);
    let section = d
        .sections
        .iter()
        .find(|s| s.section == gammity_config::Section::Transcoders)
        .unwrap();
    assert_eq!(section.fields, ["streams[npo1].transcode"]);
    // Switching transcoding on restarts the stream once (its inputs move to the source).
    let plain = config(
        json!([{ "id": "npo1", "inputs": [udp(5000)], "outputs": [{ "type": "hls", "id": "hls" }] }]),
    );
    let d = diff(&parse(&plain), &lower(&old).config);
    assert_eq!(
        d.stream("npo1"),
        Some(gammity_config::StreamChange::Restart)
    );
    assert_eq!(
        d.stream("npo1~source"),
        Some(gammity_config::StreamChange::Add)
    );
}

#[test]
fn renaming_a_stream_follows_into_its_rendition_addresses() {
    let mut v = inline(
        json!({ "renditions": ladder() }),
        json!([{ "type": "hls", "id": "hls" }]),
    );
    v["streams"].as_array_mut().unwrap().push(json!({
        "id": "other", "inputs": [udp(6000)],
        "outputs": [{ "type": "hls", "id": "hls", "variants": ["npo1~sd"] }]
    }));
    v["streams"].as_array_mut().unwrap().push(json!({
        "id": "npo10", "inputs": [udp(7000)], "transcode": { "renditions": ladder() }
    }));
    v["multiplexes"] = json!([
        { "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "nit": { "mode": "off" },
          "services": [{ "service_id": 1, "stream": "npo1~sd" }, { "service_id": 2, "stream": "npo10~sd" }] }
    ]);
    let before = issues(&v);
    assert!(
        before.iter().all(|i| i.severity != Severity::Error),
        "{before:#?}"
    );
    let changed = rename_id_json(&mut v, &IdKind::Stream, "npo1", "tv1");
    assert_eq!(v["streams"][0]["id"], "tv1");
    assert_eq!(v["multiplexes"][0]["services"][0]["stream"], "tv1~sd");
    assert_eq!(
        v["multiplexes"][0]["services"][1]["stream"], "npo10~sd",
        "another stream"
    );
    assert_eq!(v["streams"][1]["outputs"][0]["variants"][0], "tv1~sd");
    assert!(
        changed.iter().any(|p| p.starts_with("multiplexes[m]")),
        "{changed:?}"
    );
    let after = errors(&v);
    assert!(after.is_empty(), "{after:#?}");
}

#[test]
fn the_new_fields_round_trip_and_stay_out_of_existing_configs() {
    let v = inline(
        json!({ "profile": null, "record": "source", "hw": "none",
                "placement": null, "renditions": ladder() }),
        json!([
            { "type": "hls", "id": "hls" },
            { "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/orig" }
        ]),
    );
    let c = parse(&v);
    let text = serde_json::to_string(&*c).unwrap();
    let back: Config = serde_json::from_str(&text).unwrap();
    assert_eq!(back, *c);
    assert!(text.contains("\"rendition\":\"source\""));
    // A config without the new fields serialises without them.
    let plain = parse(&config(json!([
        { "id": "a", "inputs": [udp(5000)], "outputs": [{ "type": "hls", "id": "hls" }] }
    ])));
    let text = plain.to_canonical_json();
    assert!(
        !text.contains("transcode") && !text.contains("rendition"),
        "{text}"
    );
    // Unknown keys in the section are refused.
    let mut bad = v;
    bad["streams"][0]["transcode"]["source"] = json!("x");
    assert!(parse_value(&bad).is_err());
}

#[test]
fn separate_streams_is_off_by_default_and_on_for_existing_transcoders() {
    let plain = parse(&config(json!([])));
    assert!(!plain.settings.transcoding.separate_streams);
    assert!(!plain.settings.transcoding.separate_streams_in_use(&plain));
    assert!(!plain.to_canonical_json().contains("separate_streams"));
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/transcode.json");
    let existing = gammity_config::load_file(path).unwrap();
    assert!(
        existing.warnings.is_empty(),
        "existing setups keep working: {:#?}",
        existing.warnings
    );
    let c = &existing.config;
    assert!(!c.settings.transcoding.separate_streams);
    assert!(c.settings.transcoding.separate_streams_in_use(c));
    let mut on = config(json!([]));
    on["settings"] = json!({ "transcoding": { "separate_streams": true } });
    let on = parse(&on);
    assert!(on.settings.transcoding.separate_streams_in_use(&on));
}

#[test]
fn an_eit_source_reads_the_inputs_of_a_transcoded_stream() {
    let mut v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "epg": { "source": "air", "channel": "npo1" },
          "transcode": { "renditions": ladder() },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    v["epg"] = json!({ "sources": [
        { "id": "air", "type": "eit", "stream": "npo1", "input": "in" }
    ] });
    assert!(errors(&v).is_empty(), "{:#?}", errors(&v));
    v["epg"]["sources"][0]["input"] = json!("nope");
    assert_issue(&errors(&v), "epg.sources[0].input", "has no input \"nope\"");
}

#[test]
fn every_rendition_carries_the_guide_of_the_stream() {
    let v = config(json!([
        { "id": "npo1", "inputs": [udp(5000)],
          "epg": { "source": "x", "channel": "npo1" },
          "transcode": { "renditions": ladder() },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    let (c, _) = lowered(&v);
    for id in ["npo1", "npo1~sd", "npo1~ld"] {
        let epg = stream(&c, id)
            .epg
            .as_ref()
            .unwrap_or_else(|| panic!("{id}"));
        assert_eq!((epg.source.as_str(), epg.channel.as_str()), ("x", "npo1"));
    }
    assert!(stream(&c, "npo1~source").epg.is_none());
}

// --- AD-75a: fallback while the transcoder is down -----------------------------------------

fn slate_image(id: &str) -> Value {
    json!({ "type": "image", "id": id, "path": "/srv/slate.png" })
}

fn fallback_of(s: &Stream) -> Option<(&str, &str, &gammity_config::model::FallbackSource)> {
    s.inputs.iter().find_map(|i| match i {
        Input::Fallback(f) => Some((f.transcoder.as_str(), f.rendition.as_str(), &f.source)),
        _ => None,
    })
}

#[test]
fn every_encoded_rendition_gets_the_fallback_of_the_stream() {
    let v = config(json!([
        { "id": "npo1",
          "inputs": [udp(5000), slate_image("early"), { "type": "file", "id": "vod", "path": "/srv/loop.ts" }],
          "transcode": { "renditions": [
            h264("hd", 1080, 6000), h264("sd", 576, 2000),
            { "id": "audio", "video": "copy" }
          ] },
          "outputs": [{ "type": "hls", "id": "hls" }] }
    ]));
    let (c, _) = lowered(&v);
    for (id, rendition) in [("npo1", "hd"), ("npo1~sd", "sd")] {
        let s = stream(&c, id);
        let (t, r, source) = fallback_of(s).unwrap_or_else(|| panic!("{id}"));
        assert_eq!((t, r), ("npo1~transcode", rendition));
        // The lowest-priority candidate: the looping file, the last input.
        assert!(
            matches!(source, gammity_config::model::FallbackSource::File(f) if f.path == "/srv/loop.ts"),
            "{source:?}"
        );
        // After the rendition in priority.
        assert_eq!(s.inputs[0].kind(), "transcode");
        assert_eq!(s.inputs[1].priority(), Some(2));
    }
    // A copied video has no fallback; the source part has none either.
    assert!(fallback_of(stream(&c, "npo1~audio")).is_none());
    assert!(fallback_of(stream(&c, "npo1~source")).is_none());
    // No warning about a backup that bypasses the transcoder, no internal path.
    let w = warnings(&v);
    assert!(w.iter().all(|w| !w.message.contains("bypasses")), "{w:#?}");
    assert!(errors(&v).is_empty(), "{:#?}", errors(&v));
}

#[test]
fn without_a_candidate_or_with_fallback_off_there_is_no_fallback() {
    let plain = config(json!([
        { "id": "npo1", "inputs": [udp(5000), { "type": "file", "id": "once", "path": "/a.ts", "loop": false }],
          "transcode": { "renditions": ladder() } }
    ]));
    let (c, _) = lowered(&plain);
    assert!(c.streams.iter().all(|s| fallback_of(s).is_none()));
    let off = config(json!([
        { "id": "npo1", "inputs": [udp(5000), slate_image("slate")],
          "transcode": { "fallback": "off", "renditions": ladder() } }
    ]));
    let (c, _) = lowered(&off);
    assert!(c.streams.iter().all(|s| fallback_of(s).is_none()));
    // `auto` is the default and stays out of the file.
    let auto = parse(&config(json!([
        { "id": "npo1", "inputs": [udp(5000)], "transcode": { "fallback": "auto", "renditions": ladder() } }
    ])));
    assert!(!auto.to_canonical_json().contains("fallback"));
}

#[test]
fn without_a_fallback_input_the_stream_or_global_fallback_is_rendered() {
    use gammity_config::model::FallbackSource;
    // The global fallback, when the stream has none of its own.
    let mut global = config(json!([
        { "id": "npo1", "inputs": [udp(5000)], "transcode": { "renditions": ladder() } }
    ]));
    global["settings"] = json!({ "failover": { "fallback": { "image": { "path": "/srv/global.png", "text": "Back soon" } } } });
    let (c, _) = lowered(&global);
    for id in ["npo1", "npo1~sd", "npo1~ld"] {
        let (_, _, source) = fallback_of(stream(&c, id)).unwrap_or_else(|| panic!("{id}"));
        assert!(
            matches!(source, FallbackSource::Image(i) if i.path.as_deref() == Some("/srv/global.png")
                && i.text.as_deref() == Some("Back soon")),
            "{id}: {source:?}"
        );
    }
    // The stream's own `backup.fallback` wins over the global one.
    let mut own = global.clone();
    own["streams"][0]["backup"] = json!({ "fallback": { "file": { "path": "/srv/loop.ts" } } });
    let (c, _) = lowered(&own);
    let (_, _, source) = fallback_of(stream(&c, "npo1")).unwrap();
    assert!(
        matches!(source, FallbackSource::File(f) if f.path == "/srv/loop.ts"),
        "{source:?}"
    );
    // An input of the stream still wins over both.
    let mut input = global.clone();
    input["streams"][0]["inputs"] = json!([udp(5000), slate_image("slate")]);
    let (c, _) = lowered(&input);
    let (_, _, source) = fallback_of(stream(&c, "npo1")).unwrap();
    assert!(
        matches!(source, FallbackSource::Image(i) if i.path.as_deref() == Some("/srv/slate.png")),
        "{source:?}"
    );
    // A fallback the renderer cannot draw (another stream), `none` and `fallback: off`: none.
    let mut other = global.clone();
    other["settings"]["failover"]["fallback"] = json!({ "stream": "slate" });
    other["streams"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "slate", "inputs": [udp(5001)] }));
    let (c, _) = lowered(&other);
    assert!(fallback_of(stream(&c, "npo1")).is_none());
    let mut opted_out = global.clone();
    opted_out["streams"][0]["backup"] = json!({ "fallback": "none" });
    let (c, _) = lowered(&opted_out);
    assert!(fallback_of(stream(&c, "npo1")).is_none());
    let mut off = global.clone();
    off["streams"][0]["transcode"]["fallback"] = json!("off");
    let (c, _) = lowered(&off);
    assert!(c.streams.iter().all(|s| fallback_of(s).is_none()));
}

#[test]
fn a_loop_through_a_transcoder_is_an_error() {
    // A reads the transcoded B, whose source reads A.
    let inline = config(json!([
        { "id": "a", "inputs": [{ "type": "stream", "id": "in", "stream": "b" }] },
        { "id": "b", "inputs": [{ "type": "stream", "id": "in", "stream": "a" }],
          "transcode": { "renditions": ladder() } }
    ]));
    let e = errors(&inline);
    assert!(
        e.iter().any(|i| i.message.contains("loop")
            && i.path.starts_with("streams[")
            && i.message.contains("a -> b")),
        "{e:#?}"
    );
    // The same with a transcoder of `transcoders[]`: c reads the rendition r, whose
    // transcoder transcodes c.
    let mut standalone = config(json!([
        { "id": "c", "inputs": [{ "type": "stream", "id": "in", "stream": "r" }] },
        { "id": "r", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "tc", "rendition": "hd" }] }
    ]));
    standalone["transcoders"] =
        json!([{ "id": "tc", "source": "c", "renditions": [h264("hd", 1080, 6000)] }]);
    let e = raw_errors(&standalone);
    assert!(
        e.iter()
            .any(|i| i.message.contains("loop") && i.message.contains("c -> r -> c")),
        "{e:#?}"
    );
    // Without the way back there is no loop.
    let fine = config(json!([
        { "id": "a", "inputs": [{ "type": "stream", "id": "in", "stream": "b" }] },
        { "id": "b", "inputs": [udp(5000)], "transcode": { "renditions": ladder() } }
    ]));
    assert!(
        errors(&fine).iter().all(|i| !i.message.contains("loop")),
        "{:#?}",
        errors(&fine)
    );
}

#[test]
fn a_config_file_cannot_name_the_internal_fallback_input() {
    let v = config(json!([
        { "id": "a", "inputs": [
            { "type": "fallback", "id": "x", "enabled": true, "priority": 2, "transcoder": "t",
              "rendition": "hd", "source": { "file": { "id": "f", "path": "/a.ts" } } }
        ] }
    ]));
    assert!(parse_value(&v).is_err());
    let schema = gammity_config::json_schema_pretty();
    assert!(!schema.contains("FallbackInput"));
    assert!(schema.contains("\"auto\""));
}
