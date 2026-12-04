use serde_json::{Value, json};

use super::*;
use crate::{Issue, model::VideoCodec, parse_value, validate};

fn config(extra: &Value) -> Config {
    let mut base = json!({
        "version": 1,
        "streams": [{
            "id": "ch1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }]
    });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    parse_value(&base).unwrap()
}

fn profile() -> Value {
    json!([{
        "id": "hd", "hw": "none", "gop_s": 4.0, "deinterlace": "on",
        "audio": { "codec": "aac", "bitrate_kbps": 128 },
        "renditions": [
            { "id": "1080p", "video": { "codec": "h264", "width": 1920, "height": 1080,
              "bitrate_kbps": 5000, "preset": "fast", "profile": "high" } },
            { "id": "720p", "video": { "codec": "h264", "width": 1280, "height": 720,
              "bitrate_kbps": 2800 } }
        ]
    }])
}

fn encode(r: &Rendition) -> &VideoEncode {
    match &r.video {
        Video::Encode(e) => e,
        Video::Copy(_) => panic!("rendition {} copies", r.id),
    }
}

fn errors(c: &Config) -> Vec<Issue> {
    validate(c).into_iter().filter(Issue::is_error).collect()
}

#[test]
fn unset_fields_inherit_and_set_fields_override() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "gop_frames": 50, "audio": { "bitrate_kbps": 96 } }]
    }));
    let e = effective(&c, &c.transcoders[0]).unwrap();
    assert_eq!(e.hw, Some(crate::model::HwKind::None));
    // The pair gop_s/gop_frames of the user replaces the profile's pair.
    assert_eq!((e.gop_s, e.gop_frames), (None, Some(50)));
    let audio = e.audio.unwrap();
    assert_eq!(audio.codec, Some(AudioCodec::Aac));
    assert_eq!(audio.bitrate_kbps, Some(96));
    assert_eq!(e.renditions.len(), 2);
    assert_eq!(e.profile.as_deref(), Some("hd"));
    assert_eq!(
        overrides(&c.transcoders[0]),
        vec!["gop_frames", "audio.bitrate_kbps"]
    );
}

#[test]
fn renditions_are_overridden_by_id() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "rendition_overrides": [
                { "id": "720p", "video": { "bitrate_kbps": 2000, "width": null },
                  "audio": { "bitrate_kbps": 64 } }
            ] }]
    }));
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    let e = effective(&c, &c.transcoders[0]).unwrap();
    assert_eq!(
        e.renditions
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["1080p", "720p"]
    );
    // The rendition that is not overridden is the profile's.
    assert_eq!(encode(&e.renditions[0]).bitrate_kbps, Some(5000));
    let hd = encode(&e.renditions[1]);
    assert_eq!(hd.bitrate_kbps, Some(2000));
    // `null` removes what the profile sets; the rest stays.
    assert_eq!(hd.width, None);
    assert_eq!(hd.height, Some(720));
    assert_eq!(
        e.renditions[1].audio.as_ref().unwrap().bitrate_kbps,
        Some(64)
    );
    assert_eq!(
        overrides(&c.transcoders[0]),
        vec![
            "renditions[720p].video.bitrate_kbps",
            "renditions[720p].video.width",
            "renditions[720p].audio.bitrate_kbps"
        ]
    );
}

#[test]
fn a_profile_change_reaches_every_field_that_is_not_overridden() {
    let user = json!([{ "id": "t", "source": "ch1", "profile": "hd",
        "rendition_overrides": [{ "id": "1080p", "video": { "bitrate_kbps": 4500 } }] }]);
    let mut changed = profile();
    changed[0]["gop_s"] = json!(2.0);
    changed[0]["renditions"][0]["video"]["bitrate_kbps"] = json!(6000);
    changed[0]["renditions"][0]["video"]["height"] = json!(1088);
    let c = config(&json!({ "transcode_profiles": changed, "transcoders": user }));
    let e = effective(&c, &c.transcoders[0]).unwrap();
    assert_eq!(e.gop_s, Some(2.0));
    let r = encode(&e.renditions[0]);
    // The override keeps its value; the new height of the profile comes through.
    assert_eq!(r.bitrate_kbps, Some(4500));
    assert_eq!(r.height, Some(1088));
}

#[test]
fn reset_removes_the_override_and_the_profile_value_returns() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd", "gop_s": 1.0 }]
    }));
    assert_eq!(effective(&c, &c.transcoders[0]).unwrap().gop_s, Some(1.0));
    let mut t = c.transcoders[0].clone();
    t.gop_s = None;
    assert_eq!(effective(&c, &t).unwrap().gop_s, Some(4.0));
    assert!(overrides(&t).is_empty());
}

#[test]
fn a_codec_change_drops_the_settings_of_the_other_encoder() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "rendition_overrides": [{ "id": "1080p", "video": { "codec": "hevc" } }] }]
    }));
    let e = effective(&c, &c.transcoders[0]).unwrap();
    let r = encode(&e.renditions[0]);
    assert_eq!(r.codec, VideoCodec::Hevc);
    assert_eq!(r.preset, None);
    assert_eq!(r.profile, None);
    assert_eq!(r.bitrate_kbps, Some(5000));
}

#[test]
fn own_renditions_replace_the_profile_ladder() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "renditions": [{ "id": "only", "video": "copy" }] }]
    }));
    let e = effective(&c, &c.transcoders[0]).unwrap();
    assert_eq!(e.renditions.len(), 1);
    assert_eq!(e.renditions[0].id, "only");
}

#[test]
fn overrides_that_do_not_apply_are_errors_at_the_override() {
    let cases = [
        (
            json!({ "id": "t", "source": "ch1", "profile": "hd",
                "rendition_overrides": [{ "id": "4k", "video": { "bitrate_kbps": 1 } }] }),
            "has no rendition \"4k\" (it has 1080p, 720p)",
        ),
        (
            json!({ "id": "t", "source": "ch1",
                "renditions": [{ "id": "r", "video": "copy" }],
                "rendition_overrides": [{ "id": "r", "video": { "bitrate_kbps": 1000 } }] }),
            "with renditions of its own",
        ),
        (
            json!({ "id": "t", "source": "ch1", "profile": "hd",
                "rendition_overrides": [{ "id": "720p" }, { "id": "720p" }] }),
            "already overridden",
        ),
        (
            json!({ "id": "t", "source": "ch1", "profile": "hd",
                "rendition_overrides": [{ "id": "720p", "video": { "colour": 1 } }] }),
            "rendition \"720p\" of profile \"hd\" with this override",
        ),
    ];
    for (transcoder, expected) in cases {
        let c = config(&json!({ "transcode_profiles": profile(), "transcoders": [transcoder] }));
        let found = errors(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path.starts_with("transcoders[0].rendition_overrides")
                    && i.message.contains(expected)),
            "{expected}: {found:?}"
        );
    }
}

#[test]
fn validation_names_the_override_as_the_source() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "rendition_overrides": [{ "id": "720p", "video": { "width": 1281 } }] }]
    }));
    let found = errors(&c);
    let issue = found
        .iter()
        .find(|i| i.path == "transcoders[0].rendition_overrides[0].video.width")
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(
        issue
            .message
            .contains("set by the override of rendition \"720p\" of profile \"hd\""),
        "{issue:?}"
    );
}

#[test]
fn a_problem_of_the_profile_is_reported_on_the_profile_only() {
    let mut bad = profile();
    bad[0]["renditions"][1]["video"]["width"] = json!(1279);
    let c = config(&json!({
        "transcode_profiles": bad,
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "rendition_overrides": [{ "id": "720p", "video": { "bitrate_kbps": 2000 } }] }]
    }));
    let found = errors(&c);
    assert!(
        found
            .iter()
            .any(|i| i.path == "transcode_profiles[0].renditions[1].video.width"),
        "{found:?}"
    );
    assert!(
        !found
            .iter()
            .any(|i| i.path.starts_with("transcoders[0].rendition_overrides")),
        "{found:?}"
    );
}

#[test]
fn a_stream_transcoded_inline_takes_a_profile_with_overrides() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "streams": [{
            "id": "ch1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }],
            "transcode": { "profile": "hd", "hw": "auto",
                "rendition_overrides": [{ "id": "1080p", "video": { "bitrate_kbps": 4000 } }] }
        }]
    }));
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    let st = c.streams[0].transcode.as_ref().unwrap();
    let ladder = st.effective_renditions(&c);
    assert_eq!(encode(&ladder[0]).bitrate_kbps, Some(4000));
    let t = transcoder_of("ch1~transcode", "ch1", true, st);
    let e = effective(&c, &t).unwrap();
    assert_eq!(e.hw, Some(crate::model::HwKind::Auto));
    assert_eq!(e.gop_s, Some(4.0));
    // The lowered stream carries the overrides to its internal transcoder.
    let (lowered, _) = crate::inline::lower_config(&c).unwrap();
    let internal = lowered
        .transcoders
        .iter()
        .find(|t| t.profile.as_deref() == Some("hd"))
        .unwrap();
    assert_eq!(internal.rendition_overrides.len(), 1);

    // A dormant section is checked too.
    let mut off = serde_json::to_value(&c).unwrap();
    off["streams"][0]["transcode"]["enabled"] = json!(false);
    off["streams"][0]["transcode"]["rendition_overrides"][0]["id"] = json!("nope");
    let c = parse_value(&off).unwrap();
    assert!(
        errors(&c)
            .iter()
            .any(|i| i.path == "streams[0].transcode.rendition_overrides[0]"),
        "{:?}",
        errors(&c)
    );
}

#[test]
fn a_profile_in_use_cannot_go_and_its_users_are_listed() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd" }],
        "streams": [{
            "id": "ch1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }],
            "transcode": { "profile": "hd" }
        }]
    }));
    let names: Vec<String> = users(&c, "hd").iter().map(ToString::to_string).collect();
    assert_eq!(names, ["stream ch1", "transcoder t"]);
    let mut gone = c;
    gone.transcode_profiles.clear();
    let found = errors(&gone);
    assert!(
        found
            .iter()
            .any(|i| i.path == "transcoders[0].profile" && i.message.contains("\"hd\"")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|i| i.path == "streams[0].transcode.profile"),
        "{found:?}"
    );
    assert!(matches!(
        effective(&gone, &gone.transcoders[0]),
        Err(ProfileError::UnknownProfile(_))
    ));
}

/// A cluster of `a` (this node) and `b`, where `b` has the transcoding policy `policy`.
fn cluster(policy: &Value) -> Value {
    json!({
        "id": "a", "secret": "test-cluster-secret-0123456789abcdef", "allow_plaintext": true,
        "nodes": [
            { "id": "a", "url": "http://127.0.0.1:1" },
            { "id": "b", "url": "http://127.0.0.1:2", "transcoding": policy }
        ]
    })
}

fn rendition<'a>(t: &'a Transcoder, id: &str) -> &'a VideoEncode {
    encode(t.renditions.iter().find(|r| r.id == id).unwrap())
}

#[test]
fn the_merge_order_is_profile_then_node_then_user() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "transcoders": [{ "id": "t", "source": "ch1", "profile": "hd",
            "audio": { "bitrate_kbps": 96 },
            "rendition_overrides": [ { "id": "1080p", "video": { "bitrate_kbps": 3500 } } ] }],
        "cluster": cluster(&json!({ "profiles": [ { "id": "hd", "hw": "nvenc", "on_full": "cpu",
            "rendition_overrides": [
                { "id": "1080p", "video": { "bitrate_kbps": 3000, "width": 1280, "height": 720 } },
                { "id": "720p", "audio": { "bitrate_kbps": 64 } } ] } ] }))
    }));
    // (A test cluster has no cluster listener; that is all validation finds.)
    let found: Vec<Issue> = errors(&c)
        .into_iter()
        .filter(|i| i.path != "http.listeners")
        .collect();
    assert!(found.is_empty(), "{found:?}");
    // On a node without a policy: profile, then user.
    assert!(crate::nodes::policy::for_node(&c, "a").is_none());
    let on_a = effective(&c, &c.transcoders[0]).unwrap();
    assert_eq!(on_a.hw, Some(crate::model::HwKind::None));
    assert_eq!(rendition(&on_a, "1080p").bitrate_kbps, Some(3500));
    assert_eq!(rendition(&on_a, "1080p").width, Some(1920));
    // On b: the node's values replace the profile's, the user's win over both.
    let view = crate::nodes::policy::for_node(&c, "b").unwrap();
    let on_b = effective(&view, &view.transcoders[0]).unwrap();
    assert_eq!(on_b.hw, Some(crate::model::HwKind::Nvenc));
    assert_eq!(on_b.on_full, Some(crate::model::OnFull::Cpu));
    let hd = rendition(&on_b, "1080p");
    assert_eq!(hd.bitrate_kbps, Some(3500), "the user's override wins");
    assert_eq!((hd.width, hd.height), (Some(1280), Some(720)), "the node's");
    assert_eq!(hd.preset.as_deref(), Some("fast"), "the profile's");
    // Audio: profile, node (per rendition), then the user's transcoder-level audio is the
    // base the rendition's audio replaces, as without a node.
    let sd = on_b.renditions.iter().find(|r| r.id == "720p").unwrap();
    assert_eq!(sd.audio.as_ref().unwrap().bitrate_kbps, Some(64));
    // The rendition ids and their order never change per node.
    let ids = |t: &Transcoder| {
        t.renditions
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&on_a), ids(&on_b));
    // A user that sets `hw` itself keeps it on every node.
    let mut own_hw = c.clone();
    own_hw.transcoders[0].hw = Some(crate::model::HwKind::None);
    let view = crate::nodes::policy::for_node(&own_hw, "b").unwrap();
    assert_eq!(
        effective(&view, &view.transcoders[0]).unwrap().hw,
        Some(crate::model::HwKind::None)
    );
    // Only profiles change: the transcoders and streams of the view are the file's.
    let view = crate::nodes::policy::for_node(&c, "b").unwrap();
    assert_eq!(view.transcoders, c.transcoders);
    assert_eq!(view.streams, c.streams);
}

#[test]
fn node_profile_reuses_the_override_rules() {
    let c = config(&json!({ "transcode_profiles": profile() }));
    let p = &c.transcode_profiles[0];
    let over = |v: Value| -> crate::model::NodeProfileOverride {
        serde_json::from_value(json!({ "id": "hd", "rendition_overrides": v })).unwrap()
    };
    let lighter = node_profile(
        p,
        &over(json!([{ "id": "720p", "video": { "bitrate_kbps": 1500 } }])),
    )
    .unwrap();
    assert_eq!(encode(&lighter.renditions[1]).bitrate_kbps, Some(1500));
    assert_eq!(lighter.id, "hd");
    let unknown = node_profile(
        p,
        &over(json!([{ "id": "4k", "video": { "bitrate_kbps": 1 } }])),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        unknown,
        "rendition_overrides[0]: profile \"hd\" has no rendition \"4k\" (it has 1080p, 720p)"
    );
    let copy = node_profile(p, &over(json!([{ "id": "720p", "video": "copy" }])))
        .unwrap_err()
        .to_string();
    assert!(copy.contains("cannot make it copy the video"), "{copy}");
    // The lenient form leaves out what does not apply.
    let lenient = node_profile_lenient(p, &over(json!([{ "id": "720p", "video": "copy" }])));
    assert_eq!(lenient, *p);
}

fn node_errors(policy: &Value) -> Vec<(String, String)> {
    let c = config(&json!({
        "transcode_profiles": [
            profile()[0].clone(),
            { "id": "passthrough", "renditions": [ { "id": "src", "video": "copy" } ] }
        ],
        "cluster": cluster(policy)
    }));
    validate(&c)
        .into_iter()
        .filter(|i| i.path.starts_with("cluster.nodes[1].transcoding"))
        .map(|i| (i.path, i.message))
        .collect()
}

#[test]
fn node_overrides_are_validated_at_the_node() {
    assert!(
        node_errors(&json!({ "profiles": [ { "id": "hd", "hw": "none",
            "rendition_overrides": [ { "id": "720p", "video": { "bitrate_kbps": 1500 } } ] } ] }))
        .is_empty()
    );
    // A profile that does not exist.
    let e = node_errors(&json!({ "profiles": [ { "id": "sd", "hw": "none" } ] }));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].0, "cluster.nodes[1].transcoding.profiles[0].id");
    assert!(e[0].1.contains("\"sd\""), "{}", e[0].1);
    // A rendition the profile does not have.
    let e = node_errors(&json!({ "profiles": [ { "id": "hd",
        "rendition_overrides": [ { "id": "4k", "video": { "bitrate_kbps": 1 } } ] } ] }));
    assert_eq!(
        e,
        [(
            "cluster.nodes[1].transcoding.profiles[0].rendition_overrides[0]".to_owned(),
            "profile \"hd\" has no rendition \"4k\" (it has 1080p, 720p)".to_owned()
        )]
    );
    // The same profile twice.
    let e = node_errors(&json!({ "profiles": [ { "id": "hd", "hw": "none" },
        { "id": "hd", "on_full": "cpu" } ] }));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].0, "cluster.nodes[1].transcoding.profiles[1].id");
    assert!(
        e[0].1
            .contains("already changed for this node in profiles[0]")
    );
    // Copy and encode do not switch per node.
    let e = node_errors(&json!({ "profiles": [ { "id": "hd",
        "rendition_overrides": [ { "id": "720p", "video": "copy" } ] } ] }));
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(
        e[0].1.contains("a node cannot make it copy the video"),
        "{}",
        e[0].1
    );
    let e = node_errors(&json!({ "profiles": [ { "id": "passthrough",
        "rendition_overrides": [ { "id": "src", "video": { "codec": "h264" } } ] } ] }));
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].1.contains("a node cannot encode it"), "{}", e[0].1);
    // A merged rendition that is no valid video is reported like a user's override.
    let e = node_errors(&json!({ "profiles": [ { "id": "hd",
        "rendition_overrides": [ { "id": "720p", "video": { "bitrate_kbps": 0 } } ] } ] }));
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(
        e[0].0
            .starts_with("cluster.nodes[1].transcoding.profiles[0].rendition_overrides[0]"),
        "{e:?}"
    );
    assert!(
        e[0].1.contains("set by the override of rendition"),
        "{}",
        e[0].1
    );
    // An entry that changes nothing is a warning.
    let c = config(&json!({ "transcode_profiles": profile(),
        "cluster": cluster(&json!({ "profiles": [ { "id": "hd" } ] })) }));
    assert!(validate(&c).iter().any(|i| !i.is_error()
        && i.path == "cluster.nodes[1].transcoding.profiles[0]"
        && i.message.contains("changes nothing")));
}

#[test]
fn a_node_written_in_nodes_reports_at_its_own_path() {
    let c = config(&json!({
        "transcode_profiles": profile(),
        "cluster": { "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
            "allow_plaintext": true, "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" } ] },
        "nodes": [ { "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "transcoding": { "profiles": [ { "id": "nope", "hw": "none" } ] } } ]
    }));
    let found = errors(&c);
    assert!(
        found
            .iter()
            .any(|i| i.path == "nodes[0].transcoding.profiles[0].id"),
        "{found:?}"
    );
}
