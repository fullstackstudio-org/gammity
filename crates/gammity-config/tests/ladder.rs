//! ABR ladders (task 13.9): `variants` of HLS and DASH outputs and their validation.

#![allow(clippy::unwrap_used)]

mod support;

use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base};

/// Stream `a` (the source), transcoder `t1` with renditions `hd`, `sd`, `ld` as streams
/// `hd`, `sd`, `ld`; `hd` has the ladder outputs, every rendition its own HLS and DASH.
fn config() -> Value {
    let mut c = base();
    c["transcoders"] = json!([{
        "id": "t1",
        "source": "a",
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000 } },
            { "id": "sd", "video": { "codec": "h264", "width": 854, "height": 480, "bitrate_kbps": 1500 } },
            { "id": "ld", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800 } }
        ]
    }]);
    let rendition = |id: &str, outputs: Value| {
        json!({
            "id": id,
            "inputs": [{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": id }],
            "outputs": outputs
        })
    };
    let plain = json!([{ "id": "h", "type": "hls" }, { "id": "d", "type": "dash" }]);
    let streams = c["streams"].as_array_mut().unwrap();
    streams.push(rendition(
        "hd",
        json!([
            { "id": "h", "type": "hls", "variants": ["sd", "ld"] },
            { "id": "d", "type": "dash", "variants": ["sd", "ld"] }
        ]),
    ));
    streams.push(rendition("sd", plain.clone()));
    streams.push(rendition("ld", plain));
    c
}

fn hls(c: &mut Value) -> &mut Value {
    &mut c["streams"][1]["outputs"][0]
}

#[test]
fn a_ladder_of_one_transcoder_is_valid() {
    assert_valid(&config());
}

#[test]
fn variants_must_exist_differ_and_have_a_matching_output() {
    let mut c = config();
    hls(&mut c)["variants"] = json!(["nope"]);
    assert_error(&c, "streams[1].outputs[0].variants[0]", "Streams");

    let mut c = config();
    hls(&mut c)["variants"] = json!(["hd"]);
    assert_error(&c, "streams[1].outputs[0].variants[0]", "own stream");

    let mut c = config();
    hls(&mut c)["variants"] = json!(["sd", "sd"]);
    assert_error(&c, "streams[1].outputs[0].variants[1]", "twice");

    // The variant has only TS; the ladder is fMP4.
    let mut c = config();
    hls(&mut c)["container"] = json!("fmp4");
    assert_error(&c, "streams[1].outputs[0].variants[0]", "fMP4");

    let mut c = config();
    c["streams"][2]["outputs"][1]["enabled"] = json!(false);
    assert_error(
        &c,
        "streams[1].outputs[1].variants[0]",
        "no enabled DASH output",
    );
}

#[test]
fn an_unaligned_variant_is_a_warning_for_hls_and_an_error_for_dash() {
    // The untranscoded source as a variant.
    let mut c = config();
    c["streams"][0]["outputs"] =
        json!([{ "id": "h", "type": "hls" }, { "id": "d", "type": "dash" }]);
    hls(&mut c)["variants"] = json!(["sd", "a"]);
    c["streams"][1]["outputs"][1]["variants"] = json!(["a"]);
    assert_warning(&c, "streams[1].outputs[0].variants[1]", "not aligned");
    assert_error(&c, "streams[1].outputs[1].variants[0]", "aligned");

    // A DASH ladder on a stream that no transcoder feeds.
    let mut c = config();
    c["streams"][0]["outputs"] = json!([{ "id": "d", "type": "dash", "variants": ["hd"] }]);
    assert_error(&c, "streams[0].outputs[0].variants", "transcode input");
}

#[test]
fn ladder_members_must_share_the_segment_length() {
    let mut c = config();
    c["streams"][2]["outputs"][1]["segment_s"] = json!(3);
    assert_error(&c, "streams[1].outputs[1].variants[0]", "segment_s 3");
    c["streams"][2]["outputs"][0]["segment_s"] = json!(3);
    assert_warning(&c, "streams[1].outputs[0].variants[0]", "segment_s 3");
}

/// AD-67: a member without the same `drm` would be a clear (or differently keyed)
/// rendition of a protected ladder.
#[test]
fn ladder_members_must_use_the_same_drm() {
    let drm = json!({ "provider": "p", "systems": ["clearkey"] });
    let mut c = config();
    c["drm"] = json!({ "providers": [
        { "id": "p", "type": "static", "keys": [
            { "key_id": "0123456789abcdef0123456789abcdef", "key": "00112233445566778899aabbccddeeff" },
            { "key_id": "fedcba9876543210fedcba9876543210", "key": "ffeeddccbbaa99887766554433221100" }
        ] }
    ] });
    c["settings"] = json!({ "clearkey_licence": {} });
    for s in 1..=2 {
        c["streams"][s]["outputs"][1]["drm"] = drm.clone();
    }
    // `sd` and `ld` have the same drm on their DASH outputs; `ld` has none.
    assert_error(&c, "streams[1].outputs[1].variants[1]", "no drm");
    // Another scheme on a member.
    c["streams"][3]["outputs"][1]["drm"] = json!({ "provider": "p", "scheme": "cbcs" });
    assert_error(&c, "streams[1].outputs[1].variants[1]", "scheme cbcs");
    c["streams"][3]["outputs"][1]["drm"] = json!({ "provider": "p", "rotate_s": 60 });
    assert_error(&c, "streams[1].outputs[1].variants[1]", "rotate_s 60");
    // All the same: no ladder error.
    c["streams"][3]["outputs"][1]["drm"] = drm.clone();
    let issues: Vec<_> = gammity_config::validate::validate(
        &serde_json::from_value::<gammity_config::model::Config>(c).unwrap(),
    )
    .into_iter()
    .filter(|i| i.path.contains("variants"))
    .collect();
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn ladder_members_should_agree_on_split_at_cues() {
    let mut c = config();
    hls(&mut c)["split_at_cues"] = json!(true);
    assert_warning(&c, "streams[1].outputs[0].variants[0]", "split_at_cues");
    c["streams"][2]["outputs"][0]["split_at_cues"] = json!(true);
    c["streams"][3]["outputs"][0]["split_at_cues"] = json!(true);
    assert_valid(&c);
}

#[test]
fn a_ladder_transcoder_must_not_use_open_gops() {
    let mut c = config();
    c["transcoders"][0]["hw"] = json!("none");
    c["transcoders"][0]["open_gop"] = json!(true);
    assert_error(&c, "transcoders[0].open_gop", "ABR ladder");
    // Without variants open GOPs stay allowed (software encoder).
    hls(&mut c).as_object_mut().unwrap().remove("variants");
    c["streams"][1]["outputs"][1]
        .as_object_mut()
        .unwrap()
        .remove("variants");
    assert_valid(&c);
}

#[test]
fn variants_survive_a_round_trip() {
    let c = config();
    let parsed = gammity_config::parse_value(&c).unwrap();
    let back = serde_json::to_value(&parsed).unwrap();
    assert_eq!(
        back["streams"][1]["outputs"][0]["variants"],
        json!(["sd", "ld"])
    );
    assert!(back["streams"][2]["outputs"][0].get("variants").is_none());
}
