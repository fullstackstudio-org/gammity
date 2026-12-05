//! Table-driven tests of the answer parser and the proposal (no I/O, no clock).

use gammity_config::model::{Config, DiscoverSource, ProvisioningSource};
use gammity_config::{Severity, validate};
use serde_json::{Value, json};

use super::answer::{Answer, MAX_ANSWER_BYTES, Parsed, parse};
use super::propose::{Action, Proposal, apply, known_keys, propose};

#[allow(clippy::needless_pass_by_value)]
fn base(source: Value, streams: Vec<Value>) -> Config {
    let mut s = vec![
        json!({ "id": "tpl", "name": "Template", "enabled": false, "inputs": [],
        "category": "Template category", "description": "kept from the template" }),
    ];
    s.extend(streams);
    serde_json::from_value(json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "source_discover", "id": "channels", "url": "https://hook.example.net/d",
              "allowed_hosts": ["*.example.net", "198.51.100.7"] },
            { "type": "input_resolve", "id": "resolver", "url": "https://hook.example.net/r" }
        ] },
        "provisioning": { "sources": [ source ] },
        "streams": s
    }))
    .expect("config")
}

fn source_json() -> Value {
    json!({ "type": "discover", "id": "prov", "hook": "channels", "template": "tpl",
        "id_prefix": "a-" })
}

fn cfg() -> Config {
    base(source_json(), vec![])
}

fn src(c: &Config) -> DiscoverSource {
    match &c.provisioning.sources[0] {
        ProvisioningSource::Discover(s) => s.clone(),
        ProvisioningSource::Metadata(_) => panic!("a discover source"),
    }
}

fn channel(key: &str, name: &str, url: &str) -> Value {
    json!({ "key": key, "name": name, "category": "News",
        "inputs": [ { "type": "hls", "id": "main", "url": url } ] })
}

fn answer_of(c: &Config, body: &Value) -> Answer {
    match parse(body.to_string().as_bytes(), c, &src(c)).expect("parse") {
        Parsed::Answer(a) => a,
        Parsed::Unchanged => panic!("unchanged"),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn complete(channels: Vec<Value>) -> Value {
    json!({ "complete": true, "channels": channels })
}

fn run(c: &Config, body: &Value) -> Proposal {
    propose(c, &src(c), &answer_of(c, body))
}

fn applied(c: &Config, p: &Proposal) -> Config {
    let mut next = c.clone();
    apply(&mut next, p, None);
    next
}

fn actions(p: &Proposal) -> Vec<(String, &'static str)> {
    p.items
        .iter()
        .map(|i| (i.key.clone(), i.action.as_str()))
        .collect()
}

fn url(n: &str) -> String {
    format!("https://origin.example.net/{n}/index.m3u8")
}

#[test]
fn first_run_adds_every_channel() {
    let c = cfg();
    let p = run(
        &c,
        &complete(vec![
            channel("news-hd", "Example News", &url("news")),
            channel("Sport.1", "Example Sport", &url("sport")),
        ]),
    );
    assert_eq!(
        actions(&p),
        [("news-hd".into(), "add"), ("Sport.1".into(), "add")]
    );
    assert_eq!(p.items[0].stream, "a-news-hd");
    assert_eq!(p.items[1].stream, "a-sport_1");
    let next = applied(&c, &p);
    let made = next.stream("a-news-hd").expect("stream");
    assert!(made.enabled);
    assert_eq!(made.name.as_deref(), Some("Example News"));
    assert_eq!(made.category.as_deref(), Some("News"));
    // The template's own fields come along, the provider's go on top.
    assert_eq!(made.description.as_deref(), Some("kept from the template"));
    let marker = made.provisioned.as_ref().expect("marker");
    assert_eq!(
        (marker.source.as_str(), marker.key.as_str()),
        ("prov", "news-hd")
    );
    assert!(!marker.missing);
    assert_eq!(made.inputs.len(), 1);
    // The template is untouched and the result is a valid config.
    assert_eq!(next.stream("tpl"), c.stream("tpl"));
    let errors: Vec<_> = validate(&next)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn apply_then_propose_again_is_empty() {
    let c = cfg();
    let body = complete(vec![
        channel("news-hd", "Example News", &url("news")),
        channel("sport", "Example Sport", &url("sport")),
    ]);
    let next = applied(&c, &run(&c, &body));
    let again = run(&next, &body);
    assert!(again.is_empty(), "{again:?}");
    assert!(again.error.is_none());
}

#[test]
fn update_is_limited_to_owned_fields_and_keeps_operator_changes() {
    let c = cfg();
    let body = complete(vec![channel("news-hd", "Example News", &url("news"))]);
    let mut next = applied(&c, &run(&c, &body));
    {
        let s = next
            .streams
            .iter_mut()
            .find(|s| s.id == "a-news-hd")
            .unwrap();
        s.description = Some("operator text".into());
        s.tags = vec!["mine".into()];
        s.name = Some("Operator name".into());
    }
    let mut changed = channel("news-hd", "Example News 2", &url("news"));
    changed["description"] = json!("provider text");
    changed["tags"] = json!(["basic"]);
    let p = run(&next, &complete(vec![changed]));
    assert_eq!(actions(&p), [("news-hd".into(), "update")]);
    // `description` and `tags` are not owned by default: only the name is touched.
    assert_eq!(p.items[0].changes, ["name"]);
    let after = applied(&next, &p);
    let s = after.stream("a-news-hd").unwrap();
    assert_eq!(s.name.as_deref(), Some("Example News 2"));
    assert_eq!(s.description.as_deref(), Some("operator text"));
    assert_eq!(s.tags, ["mine"]);
}

#[test]
fn owned_optional_fields_and_missing_fields() {
    let mut source = source_json();
    source["fields"] = json!(["name", "tags", "service_name", "provider", "description"]);
    let c = base(source, vec![]);
    let mut ch = channel("a", "A", &url("a"));
    ch["tags"] = json!(["x", "y", "x"]);
    ch["service_name"] = json!("A HD");
    ch["provider"] = json!("Example");
    let next = applied(&c, &run(&c, &complete(vec![ch])));
    let s = next.stream("a-a").unwrap();
    assert_eq!(s.tags, ["x", "y"]);
    assert_eq!(s.processing.service.name.as_deref(), Some("A HD"));
    assert_eq!(s.processing.service.provider.as_deref(), Some("Example"));
    // `category` is not owned here, so the template's value stays; `inputs` neither.
    assert_eq!(s.category.as_deref(), Some("Template category"));
    assert!(s.inputs.is_empty());
    // A later answer that does not carry a field leaves it alone.
    let p = run(&next, &complete(vec![json!({ "key": "a" })]));
    assert!(p.is_empty());
}

#[test]
fn nothing_changes_when_nothing_changed() {
    let c = cfg();
    let body = complete(vec![channel("news-hd", "Example News", &url("news"))]);
    let next = applied(&c, &run(&c, &body));
    assert!(run(&next, &body).is_empty());
}

#[test]
fn missing_channel_under_each_on_missing() {
    let body_all = complete(vec![
        channel("a", "A", &url("a")),
        channel("b", "B", &url("b")),
    ]);
    let body_a = complete(vec![channel("a", "A", &url("a"))]);
    for (on_missing, expect) in [("disable", "disable"), ("remove", "remove"), ("keep", "")] {
        let mut source = source_json();
        source["on_missing"] = json!(on_missing);
        let c = base(source, vec![]);
        let next = applied(&c, &run(&c, &body_all));
        let p = run(&next, &body_a);
        if expect.is_empty() {
            assert!(p.is_empty(), "keep: {p:?}");
            continue;
        }
        assert_eq!(actions(&p), [("b".into(), expect)]);
        let after = applied(&next, &p);
        match on_missing {
            "disable" => {
                let s = after.stream("a-b").unwrap();
                assert!(!s.enabled);
                assert!(s.provisioned.as_ref().unwrap().missing);
                assert!(after.stream("a-a").unwrap().enabled);
                // Proposing again is quiet.
                assert!(run(&after, &body_a).is_empty());
            }
            _ => {
                assert!(after.stream("a-b").is_none());
                assert!(after.stream("a-a").is_some());
                assert!(run(&after, &body_a).is_empty());
            }
        }
    }
}

#[test]
fn returning_channel_is_enabled_again() {
    let c = cfg();
    let both = complete(vec![
        channel("a", "A", &url("a")),
        channel("b", "B", &url("b")),
    ]);
    let only_a = complete(vec![channel("a", "A", &url("a"))]);
    let next = applied(&c, &run(&c, &both));
    let gone = applied(&next, &run(&next, &only_a));
    // The channel returns with a new name: enabled and updated in one item.
    let back = complete(vec![
        channel("a", "A", &url("a")),
        channel("b", "B renamed", &url("b")),
    ]);
    let p = run(&gone, &back);
    assert_eq!(actions(&p), [("b".into(), "enable")]);
    assert_eq!(
        p.items[0].changes,
        ["enabled", "provisioned.missing", "name"]
    );
    let after = applied(&gone, &p);
    let s = after.stream("a-b").unwrap();
    assert!(s.enabled);
    assert!(!s.provisioned.as_ref().unwrap().missing);
    assert_eq!(s.name.as_deref(), Some("B renamed"));
    assert!(run(&after, &back).is_empty());
}

#[test]
fn operator_disabled_stream_is_not_enabled_by_return() {
    let c = cfg();
    let body = complete(vec![channel("a", "A", &url("a"))]);
    let mut next = applied(&c, &run(&c, &body));
    next.streams
        .iter_mut()
        .find(|s| s.id == "a-a")
        .unwrap()
        .enabled = false;
    // Not missing, so provisioning leaves the operator's choice alone, present or absent.
    assert!(run(&next, &body).is_empty());
    assert!(
        run(&next, &complete(vec![channel("zz", "Z", &url("z"))]))
            .items
            .iter()
            .all(|i| i.key != "a")
    );
}

#[test]
fn incomplete_answer_never_marks_anything_missing() {
    let c = cfg();
    let body = complete(vec![
        channel("a", "A", &url("a")),
        channel("b", "B", &url("b")),
    ]);
    let next = applied(&c, &run(&c, &body));
    let partial = json!({ "complete": false, "channels": [ channel("a", "A", &url("a")) ] });
    assert!(run(&next, &partial).is_empty());
    let no_flag = json!({ "channels": [ channel("a", "A", &url("a")) ] });
    assert!(run(&next, &no_flag).is_empty());
}

#[test]
fn empty_answer_guard() {
    let c = cfg();
    let body = complete(vec![channel("a", "A", &url("a"))]);
    let next = applied(&c, &run(&c, &body));
    let p = run(&next, &complete(vec![]));
    assert!(p.is_empty());
    assert!(p.error.as_deref().unwrap().contains("confirm_empty"));
    let confirmed = json!({ "complete": true, "confirm_empty": true, "channels": [] });
    let p = run(&next, &confirmed);
    assert_eq!(actions(&p), [("a".into(), "disable")]);
    assert!(p.error.is_none());
    // A source with no streams does not mind an empty answer.
    let p = run(&c, &complete(vec![]));
    assert!(p.is_empty() && p.error.is_none());
}

#[test]
fn id_collisions_get_a_numeric_suffix() {
    let c = base(
        source_json(),
        vec![json!({ "id": "a-news", "enabled": true, "inputs": [] })],
    );
    let p = run(
        &c,
        &complete(vec![
            channel("news", "N", &url("n")),
            channel("News", "N2", &url("n2")),
            channel("NEWS", "N3", &url("n3")),
        ]),
    );
    let ids: Vec<&str> = p.items.iter().map(|i| i.stream.as_str()).collect();
    assert_eq!(ids, ["a-news-2", "a-news-3", "a-news-4"]);
    let next = applied(&c, &p);
    assert_eq!(next.streams.len(), 5);
    assert!(
        run(
            &next,
            &complete(vec![
                channel("news", "N", &url("n")),
                channel("News", "N2", &url("n2")),
                channel("NEWS", "N3", &url("n3")),
            ])
        )
        .is_empty()
    );
    // A long key is cut to 64 characters.
    let long = "k".repeat(64);
    let p = run(&c, &complete(vec![channel(&long, "L", &url("l"))]));
    assert_eq!(p.items[0].stream.len(), 64);
}

#[test]
fn ignored_keys_are_never_proposed() {
    let mut source = source_json();
    source["ignore"] = json!(["skip", "gone"]);
    let c = base(source, vec![]);
    let p = run(
        &c,
        &complete(vec![
            channel("skip", "S", &url("s")),
            channel("a", "A", &url("a")),
        ]),
    );
    assert_eq!(actions(&p), [("a".into(), "add")]);
    // An existing stream of an ignored key is not marked missing either.
    let mut next = applied(&c, &p);
    let mut extra = next.stream("a-a").unwrap().clone();
    extra.id = "a-gone".into();
    extra.provisioned.as_mut().unwrap().key = "gone".into();
    next.streams.push(extra);
    let p = run(&next, &complete(vec![channel("a", "A", &url("a"))]));
    assert!(p.is_empty(), "{p:?}");
}

#[test]
fn streams_of_other_sources_and_operators_are_never_touched() {
    let mut other = json!({ "id": "other-x", "enabled": true, "inputs": [],
        "provisioned": { "source": "other", "key": "a" } });
    other["name"] = json!("Other");
    let own = json!({ "id": "mine", "enabled": true, "inputs": [], "name": "Mine" });
    let c = base(source_json(), vec![other, own]);
    // Channel "a" exists only under another source: it is an add, the other stays.
    let p = run(&c, &complete(vec![channel("a", "A", &url("a"))]));
    assert_eq!(actions(&p), [("a".into(), "add")]);
    assert_eq!(p.managed, 0);
    let next = applied(&c, &p);
    assert_eq!(next.stream("other-x"), c.stream("other-x"));
    assert_eq!(next.stream("mine"), c.stream("mine"));
}

#[test]
fn selected_keys_only() {
    let c = cfg();
    let body = complete(vec![
        channel("a", "A", &url("a")),
        channel("b", "B", &url("b")),
        channel("c", "C", &url("c")),
    ]);
    let p = run(&c, &body);
    let mut next = c.clone();
    apply(&mut next, &p, Some(&["b".to_owned()]));
    assert!(next.stream("a-b").is_some());
    assert!(next.stream("a-a").is_none() && next.stream("a-c").is_none());
    // Applying nothing selected changes nothing; the rest stays proposed.
    let mut none = c.clone();
    apply(&mut none, &p, Some(&[]));
    assert_eq!(none, c);
    let rest = run(&next, &body);
    assert_eq!(actions(&rest), [("a".into(), "add"), ("c".into(), "add")]);
    // Items with problems are never applied.
    let mut blocked = p.clone();
    blocked.items[0].problems.push("does not validate".into());
    let mut next = c;
    apply(&mut next, &blocked, None);
    assert!(next.stream("a-a").is_none() && next.stream("a-b").is_some());
}

#[test]
fn apply_does_not_overwrite_a_draft_that_changed_meanwhile() {
    let c = cfg();
    let p = run(&c, &complete(vec![channel("a", "A", &url("a"))]));
    let mut draft = c;
    let mut squatter = draft.stream("tpl").unwrap().clone();
    squatter.id = "a-a".into();
    draft.streams.push(squatter.clone());
    apply(&mut draft, &p, None);
    assert_eq!(draft.streams.len(), 2);
    assert_eq!(draft.stream("a-a"), Some(&squatter));
}

#[test]
fn forbidden_input_types_and_addresses_are_skipped_with_a_reason() {
    let c = cfg();
    let mk = |input: Value| {
        json!({ "complete": true, "channels": [
            { "key": "bad", "name": "Bad", "inputs": [ input ] },
            channel("good", "Good", &url("good")) ] })
    };
    let cases = [
        (
            json!({ "type": "file", "id": "f", "path": "/etc/passwd" }),
            "cannot come from a hook",
        ),
        (
            json!({ "type": "dvb", "id": "d", "adapter": "x" }),
            "cannot come from a hook",
        ),
        (
            json!({ "type": "stream", "id": "s", "stream": "x" }),
            "cannot come from a hook",
        ),
        (
            json!({ "type": "srt", "id": "s", "mode": "listener", "port": 9000 }),
            "must be a caller",
        ),
        (
            json!({ "type": "rtmp", "id": "r", "mode": "listener", "name": "x" }),
            "must be a caller",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": "http://127.0.0.1/x.m3u8" }),
            "not in allowed_hosts",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": "https://evil.example.org/x.m3u8" }),
            "not in allowed_hosts",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": "ftp://origin.example.net/x" }),
            "must use",
        ),
        (
            json!({ "type": "http", "id": "h", "url": url("x"),
                 "mirrors": ["https://evil.example.org/x"] }),
            "mirrors[0]",
        ),
        (
            json!({ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 1234 }),
            "allowed_hosts",
        ),
        (
            json!({ "type": "hls", "id": "H", "url": url("x") }),
            "inputs[0].id",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": url("x"),
                 "resolve": { "hook": "nope" } }),
            "input_resolve",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": url("x"), "bogus": 1 }),
            "not a valid input",
        ),
    ];
    for (input, why) in cases {
        let a = answer_of(&c, &mk(input.clone()));
        assert_eq!(a.channels.len(), 1, "{input}");
        assert_eq!(a.channels[0].key, "good");
        assert_eq!(a.skipped.count, 1);
        let reason = a.skipped.first_reason.as_deref().unwrap();
        assert!(reason.contains(why), "{input}: {reason}");
        assert!(reason.contains("\"bad\""), "{reason}");
        assert!(
            !reason.contains("127.0.0.1") && !reason.contains("evil"),
            "{reason}"
        );
        assert!(a.skipped.keys.contains("bad"));
    }
}

#[test]
fn allowed_input_types_pass() {
    let c = cfg();
    let inputs = [
        json!({ "type": "http", "id": "h", "url": "https://origin.example.net/x.ts" }),
        json!({ "type": "hls", "id": "h", "url": "https://origin.example.net/x.m3u8",
                "resolve": { "hook": "resolver", "params": { "channel": "x" } } }),
        json!({ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234 }),
        json!({ "type": "udp", "id": "u", "address": "198.51.100.7", "port": 1234 }),
        json!({ "type": "srt", "id": "s", "mode": "caller", "host": "srt.example.net", "port": 9000 }),
        json!({ "type": "rtsp", "id": "r", "url": "rtsp://cam.example.net/live" }),
        json!({ "type": "rtmp", "id": "r", "mode": "caller", "url": "rtmp://origin.example.net/app/x" }),
    ];
    for input in inputs {
        let a = answer_of(
            &c,
            &json!({ "channels": [ { "key": "k", "inputs": [ input ] } ] }),
        );
        assert_eq!(a.skipped.count, 0, "{input}: {:?}", a.skipped);
        assert_eq!(a.channels.len(), 1);
    }
    // Inputs are optional on a channel, but never an empty list.
    let a = answer_of(
        &c,
        &json!({ "channels": [ { "key": "k" }, { "key": "e", "inputs": [] } ] }),
    );
    assert_eq!(a.channels.len(), 1);
    assert_eq!(a.skipped.keys.iter().collect::<Vec<_>>(), ["e"]);
}

#[test]
fn skipped_channel_keeps_its_stream_and_is_not_missing() {
    let c = cfg();
    let body = complete(vec![channel("a", "A", &url("a"))]);
    let next = applied(&c, &run(&c, &body));
    let broken = json!({ "complete": true, "channels": [
        { "key": "a", "inputs": [ { "type": "file", "id": "f", "path": "/x" } ] },
        channel("b", "B", &url("b")) ] });
    let p = run(&next, &broken);
    assert_eq!(actions(&p), [("b".into(), "add")]);
}

#[test]
fn key_pattern_duplicates_and_text_checks() {
    let c = cfg();
    let body = json!({ "channels": [
        { "key": "ok", "name": "Fine" },
        { "key": "ok", "name": "Duplicate" },
        { "key": "bad key" },
        { "key": ".dot" },
        { "key": "k".repeat(65) },
        { "name": "no key" },
        { "key": "ctl", "name": "bad\nname" },
        { "key": "logo", "logo": "file:///etc/passwd" },
        { "key": "tags", "tags": "x" },
        { "key": "empty", "name": "  ", "category": null },
        42
    ] });
    let a = answer_of(&c, &body);
    let keys: Vec<&str> = a.channels.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["ok", "empty"]);
    assert_eq!(a.channels[0].name.as_deref(), Some("Fine"));
    assert_eq!(a.channels[1].name, None);
    assert_eq!(a.skipped.count, 9);
    assert!(
        a.skipped
            .first_reason
            .as_deref()
            .unwrap()
            .contains("more than once")
    );
}

#[test]
fn top_level_rules() {
    let c = cfg();
    let s = src(&c);
    let p = |bytes: &[u8]| parse(bytes, &c, &s);
    assert_eq!(p(b"").unwrap(), Parsed::Unchanged);
    assert_eq!(p(b" \n").unwrap(), Parsed::Unchanged);
    assert_eq!(p(br#"{"unchanged": true}"#).unwrap(), Parsed::Unchanged);
    // Unknown fields are ignored; `unchanged: false` is a normal answer.
    let Parsed::Answer(a) = p(
        br#"{"unchanged": false, "future": 1, "etag": "e1", "channels": [
        {"key": "a", "future_field": [1,2]}]}"#,
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(a.etag.as_deref(), Some("e1"));
    assert!(!a.complete && !a.confirm_empty);
    assert_eq!(a.channels.len(), 1);
    assert!(p(b"not json").is_err());
    assert!(p(b"[]").is_err());
    assert!(p(br#"{"complete": "yes", "channels": []}"#).is_err());
    assert!(p(br#"{"complete": true}"#).is_err());
    assert!(p(br#"{"channels": {}}"#).is_err());
    assert!(p(br#"{"etag": 5, "channels": []}"#).is_err());
    let big = vec![b' '; MAX_ANSWER_BYTES + 1];
    assert!(p(&big).unwrap_err().contains("larger"));
}

#[test]
fn max_channels_refuses_the_answer() {
    let mut source = source_json();
    source["max_channels"] = json!(2);
    let c = base(source, vec![]);
    let list: Vec<Value> = (0..3).map(|i| json!({ "key": format!("k{i}") })).collect();
    let err = parse(complete(list).to_string().as_bytes(), &c, &src(&c)).unwrap_err();
    assert!(err.contains("max_channels"));
    let list: Vec<Value> = (0..2).map(|i| json!({ "key": format!("k{i}") })).collect();
    assert!(parse(complete(list).to_string().as_bytes(), &c, &src(&c)).is_ok());
}

#[test]
fn disabled_source_and_missing_template_propose_nothing() {
    let mut source = source_json();
    source["enabled"] = json!(false);
    let c = base(source, vec![]);
    let p = run(&c, &complete(vec![channel("a", "A", &url("a"))]));
    assert!(p.is_empty() && p.error.is_none());
    let mut c = cfg();
    c.streams.retain(|s| s.id != "tpl");
    let p = run(&c, &complete(vec![channel("a", "A", &url("a"))]));
    assert!(p.is_empty());
    assert!(p.error.as_deref().unwrap().contains("template"));
}

#[test]
fn missing_percentage_and_known_keys() {
    let c = cfg();
    let all: Vec<Value> = (0..4)
        .map(|i| channel(&format!("k{i}"), "N", &url("n")))
        .collect();
    let next = applied(&c, &run(&c, &complete(all.clone())));
    let mut keys = known_keys(&next, &src(&next));
    keys.sort();
    assert_eq!(keys, ["k0", "k1", "k2", "k3"]);
    let p = run(&next, &complete(all[..3].to_vec()));
    assert_eq!(p.managed, 4);
    assert_eq!(p.count(Action::Disable), 1);
    assert_eq!(p.missing_pct(), 25);
    assert_eq!(run(&next, &complete(all)).missing_pct(), 0);
}

#[test]
fn proposals_are_deterministic() {
    let c = cfg();
    let body = complete(vec![
        channel("b", "B", &url("b")),
        channel("a", "A", &url("a")),
    ]);
    assert_eq!(run(&c, &body), run(&c, &body));
    // The order is the answer's order.
    assert_eq!(run(&c, &body).items[0].key, "b");
}

#[test]
fn env_and_file_references_are_refused_in_every_input_type() {
    let c = cfg();
    let reference = "${env:GAMMITY_SECRET_NAME}";
    let file = "${file:/etc/shadow}";
    let cases = [
        json!({ "type": "http", "id": "h", "url": url("x"),
                "headers": { "Authorization": reference } }),
        json!({ "type": "hls", "id": "h", "url": url("x"),
                "headers": { "X-Token": reference } }),
        json!({ "type": "rtsp", "id": "r", "url": "rtsp://cam.example.net/live",
                "username": "u", "password": reference }),
        json!({ "type": "srt", "id": "s", "mode": "caller", "host": "srt.example.net",
                "port": 9000, "passphrase": reference }),
        json!({ "type": "rtmp", "id": "r", "mode": "caller",
                "url": "rtmp://origin.example.net/app/x", "key": reference }),
        json!({ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234,
                "interface": reference }),
        // Any string field, and nested values: the sweep is not limited to secret fields.
        json!({ "type": "hls", "id": "h", "url": url("x"), "user_agent": file }),
        json!({ "type": "http", "id": "h", "url": format!("{}?t={reference}", url("x")) }),
        json!({ "type": "http", "id": "h", "url": url("x"), "headers": { reference: "v" } }),
    ];
    for input in cases {
        let body = complete(vec![
            json!({ "key": "bad", "inputs": [ input ] }),
            channel("good", "Good", &url("good")),
        ]);
        let a = answer_of(&c, &body);
        assert_eq!(a.channels.len(), 1, "{input}");
        assert_eq!(a.channels[0].key, "good");
        assert!(a.skipped.keys.contains("bad"), "{input}");
        let reason = a.skipped.first_reason.as_deref().unwrap();
        assert!(reason.contains("reference"), "{input}: {reason}");
        assert!(
            !reason.contains("GAMMITY_SECRET_NAME")
                && !reason.contains("env:")
                && !reason.contains("shadow"),
            "the reason echoes the reference: {reason}"
        );
    }
    // Outside the inputs too.
    let a = answer_of(
        &c,
        &complete(vec![json!({ "key": "bad", "name": reference })]),
    );
    assert!(a.channels.is_empty());
    let reason = a.skipped.first_reason.unwrap();
    assert!(reason.contains("`name`"), "{reason}");
    // And in the etag the request sends back.
    let err = parse(
        json!({ "etag": reference, "channels": [] })
            .to_string()
            .as_bytes(),
        &c,
        &src(&c),
    )
    .unwrap_err();
    assert!(!err.contains("GAMMITY"), "{err}");
}

#[test]
fn address_options_after_a_hash_are_refused() {
    let c = cfg();
    for input in [
        json!({ "type": "http", "id": "h", "url": format!("{}#ua=x", url("x")) }),
        json!({ "type": "hls", "id": "h", "url": url("x"),
                "mirrors": [format!("{}#timeout=1", url("y"))] }),
        json!({ "type": "rtsp", "id": "r", "url": "rtsp://cam.example.net/live#x=1" }),
    ] {
        let a = answer_of(
            &c,
            &complete(vec![json!({ "key": "k", "inputs": [ input ] })]),
        );
        assert!(a.channels.is_empty(), "{input}");
        let reason = a.skipped.first_reason.unwrap();
        assert!(reason.contains("after `#`"), "{reason}");
    }
}

#[test]
fn a_malformed_input_is_named_without_its_value() {
    let c = cfg();
    let cases = [
        (
            json!({ "type": "udp", "id": "u", "address": "239.255.0.1",
                    "port": "SECRET-VALUE-1" }),
            "invalid type",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": url("x"), "SECRET-VALUE-2": 1 }),
            "unknown field",
        ),
        (
            json!({ "type": "SECRET-VALUE-3", "id": "h" }),
            "unknown variant",
        ),
        (
            json!({ "type": "udp", "id": "u", "port": 1 }),
            "missing field `address`",
        ),
    ];
    for (input, kind) in cases {
        let a = answer_of(
            &c,
            &complete(vec![json!({ "key": "k", "inputs": [ input ] })]),
        );
        let reason = a.skipped.first_reason.unwrap();
        assert!(reason.contains("inputs[0]"), "{reason}");
        assert!(reason.contains(kind), "{input}: {reason}");
        assert!(!reason.contains("SECRET-VALUE"), "{reason}");
    }
}

#[test]
fn host_names_that_resolve_inside_are_skipped_unless_listed() {
    use std::collections::BTreeMap;
    use std::net::IpAddr;

    use super::answer::{names_to_resolve, screen_names};

    let c = cfg();
    let body = complete(vec![
        channel("metadata", "M", "https://metadata.example.net/x.m3u8"),
        channel("loop", "L", "https://loop.example.net/x.m3u8"),
        json!({ "key": "srt", "inputs": [ { "type": "srt", "id": "s", "mode": "caller",
            "host": "srt.example.net", "port": 9000 } ] }),
        channel("gone", "G", "https://gone.example.net/x.m3u8"),
        json!({ "key": "mirror", "inputs": [ { "type": "http", "id": "h",
            "url": "https://public.example.net/x.ts",
            "mirrors": ["https://loop.example.net/x.ts"] } ] }),
        channel("public", "P", "https://public.example.net/x.m3u8"),
        channel("literal", "Lit", "https://198.51.100.7/x.m3u8"),
    ]);
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    let resolved: BTreeMap<String, Option<Vec<IpAddr>>> = [
        ("metadata.example.net", Some(vec![ip("169.254.169.254")])),
        (
            "loop.example.net",
            Some(vec![ip("198.51.100.1"), ip("127.0.0.1")]),
        ),
        ("srt.example.net", Some(vec![ip("::1")])),
        ("gone.example.net", None),
        ("public.example.net", Some(vec![ip("198.51.100.1")])),
    ]
    .into_iter()
    .map(|(n, v)| (n.to_owned(), v))
    .collect();

    // Without allowed_hosts every name is resolved, literal addresses never.
    let mut a = answer_of(&c, &body);
    let names = names_to_resolve(&a, &[]);
    assert_eq!(names.len(), 5, "{names:?}");
    assert!(!names.iter().any(|n| n.starts_with("198.")));
    screen_names(&mut a, &[], &resolved);
    let kept: Vec<&str> = a.channels.iter().map(|ch| ch.key.as_str()).collect();
    assert_eq!(kept, ["public", "literal"]);
    assert_eq!(a.skipped.count, 5);
    for key in ["metadata", "loop", "srt", "gone", "mirror"] {
        assert!(a.skipped.keys.contains(key), "{key}");
    }
    let reason = a.skipped.first_reason.as_deref().unwrap();
    assert!(
        reason.contains("\"metadata\"") && reason.contains("resolves to a local"),
        "{reason}"
    );
    assert!(!reason.contains("169.254"), "{reason}");

    // A `*.suffix` pattern matches names only: they are still resolved and screened, so a
    // matching name that resolves to a metadata service or loopback is skipped all the same.
    let pattern = ["*.example.net".to_owned()];
    let mut a = answer_of(&c, &body);
    assert_eq!(names_to_resolve(&a, &pattern).len(), 5);
    screen_names(&mut a, &pattern, &resolved);
    let kept: Vec<&str> = a.channels.iter().map(|ch| ch.key.as_str()).collect();
    assert_eq!(kept, ["public", "literal"]);

    // A host listed exactly is neither resolved nor refused.
    let listed: Vec<String> = [
        "metadata.example.net",
        "loop.example.net",
        "srt.example.net",
        "gone.example.net",
        "public.example.net",
    ]
    .map(str::to_owned)
    .to_vec();
    let mut a = answer_of(&c, &body);
    assert!(names_to_resolve(&a, &listed).is_empty());
    screen_names(&mut a, &listed, &BTreeMap::new());
    assert_eq!(a.channels.len(), 7);
}

#[test]
fn a_duplicated_marker_is_never_removed_silently() {
    let marked = |id: &str, key: &str| {
        json!({ "id": id, "inputs": [ { "type": "hls", "id": "main", "url": url(key) } ],
                "provisioned": { "source": "prov", "key": key } })
    };
    let source = json!({ "type": "discover", "id": "prov", "hook": "channels",
        "template": "tpl", "id_prefix": "a-", "on_missing": "remove" });
    let c = base(
        source,
        vec![
            marked("a-old", "old"),
            marked("copy-of-old", "old"),
            marked("a-other", "other"),
        ],
    );
    let p = run(&c, &complete(vec![channel("keep", "Keep", &url("keep"))]));
    let old = p.items.iter().find(|i| i.key == "old").expect("old");
    assert_eq!(old.action, Action::Remove);
    assert_eq!(old.stream, "a-old");
    assert!(old.problems[0].contains("2 streams"), "{:?}", old.problems);
    let other = p.items.iter().find(|i| i.key == "other").expect("other");
    assert!(other.problems.is_empty());
    let next = applied(&c, &p);
    assert!(next.stream("a-old").is_some() && next.stream("copy-of-old").is_some());
    assert!(next.stream("a-other").is_none());

    // A remove without problems takes only the managed (first) stream, as propose sees it.
    let mut forced = p.clone();
    for item in &mut forced.items {
        item.problems.clear();
    }
    let mut next = c;
    apply(&mut next, &forced, Some(&["old".to_owned()]));
    assert!(next.stream("a-old").is_none());
    assert!(next.stream("copy-of-old").is_some());
}

#[test]
fn every_input_of_an_answer_carries_the_address_guard() {
    let c = cfg();
    // A guard the answer sends itself does not count: it is replaced.
    let a = answer_of(
        &c,
        &json!({ "channels": [ { "key": "k", "inputs": [
            { "type": "http", "id": "h", "url": "https://origin.example.net/x.ts",
              "guard": { "allowed_hosts": ["*"] } },
            { "type": "hls", "id": "l", "url": "https://origin.example.net/x.m3u8" },
            { "type": "rtsp", "id": "r", "url": "rtsp://cam.example.net/live" },
            { "type": "srt", "id": "s", "mode": "caller", "host": "srt.example.net",
              "port": 9000 },
            { "type": "rtmp", "id": "m", "mode": "caller",
              "url": "rtmp://origin.example.net/app/x" }
        ] } ] }),
    );
    assert_eq!(a.skipped.count, 0, "{:?}", a.skipped);
    let inputs = a.channels[0].inputs.as_ref().expect("inputs");
    assert_eq!(inputs.len(), 5);
    for input in inputs {
        let guard = input.guard().expect("guard");
        assert_eq!(guard.allowed_hosts, ["*.example.net", "198.51.100.7"]);
    }
    // The guarded stream is a valid config and keeps its guard when applied.
    let next = applied(&c, &run(&c, &complete(vec![channel("g", "G", &url("g"))])));
    let made = next.stream("a-g").expect("stream");
    assert!(made.inputs[0].guard().is_some());
    let errors: Vec<_> = validate(&next)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn sensitive_input_fields_need_the_template() {
    let mk = |input: Value| {
        json!({ "channels": [
            { "key": "bad", "inputs": [ input ] },
            channel("good", "Good", &url("good")) ] })
    };
    let c = cfg();
    let cases = [
        (
            json!({ "type": "http", "id": "h", "url": url("x"), "tls_verify": false }),
            "inputs[0].tls_verify",
        ),
        (
            json!({ "type": "rtsp", "id": "r", "url": "rtsps://cam.example.net/live",
                    "tls_verify": false }),
            "inputs[0].tls_verify",
        ),
        (
            json!({ "type": "hls", "id": "h", "url": url("x"),
                    "descramble": { "type": "biss", "key": "1234567890ABCDEF" } }),
            "inputs[0].descramble",
        ),
        (
            json!({ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234,
                    "interface": "eth0" }),
            "inputs[0].interface",
        ),
        (
            json!({ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234,
                    "source": "198.51.100.9" }),
            "inputs[0].source",
        ),
        (
            json!({ "type": "srt", "id": "s", "mode": "caller", "host": "srt.example.net",
                    "port": 9000, "interface": "eth0" }),
            "inputs[0].interface",
        ),
        (
            json!({ "type": "srt", "id": "s", "mode": "caller", "bonding": "broadcast",
                    "paths": [ { "host": "127.0.0.1", "port": 9000 },
                               { "host": "srt.example.net", "port": 9000 } ] }),
            "cannot be bonded",
        ),
    ];
    for (input, why) in cases {
        let a = answer_of(&c, &mk(input.clone()));
        assert_eq!(a.channels.len(), 1, "{input}: {:?}", a.skipped);
        assert_eq!(a.skipped.count, 1, "{input}");
        let reason = a.skipped.first_reason.as_deref().unwrap();
        assert!(reason.contains(why), "{input}: {reason}");
        for value in ["eth0", "1234567890", "198.51.100.9", "127.0.0.1"] {
            assert!(!reason.contains(value), "{reason}");
        }
    }

    // A template that sets a field lets the answer set it too.
    let mut c = cfg();
    c.streams[0] = serde_json::from_value(json!({ "id": "tpl", "enabled": false, "inputs": [
        { "type": "http", "id": "t", "url": "https://origin.example.net/t.ts",
          "tls_verify": false },
        { "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234,
          "interface": "eth0" } ] }))
    .expect("template");
    for input in [
        json!({ "type": "http", "id": "h", "url": url("x"), "tls_verify": false }),
        json!({ "type": "udp", "id": "u", "address": "239.255.0.2", "port": 1234,
                "interface": "eth1" }),
    ] {
        let a = answer_of(&c, &mk(input.clone()));
        assert_eq!(a.skipped.count, 0, "{input}: {:?}", a.skipped);
    }
    // Only the fields the template sets.
    let a = answer_of(
        &c,
        &mk(
            json!({ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234,
                    "source": "198.51.100.9" }),
        ),
    );
    assert_eq!(a.skipped.count, 1);
}

#[test]
fn the_verdict_on_a_name_matches_the_screen() {
    use std::net::IpAddr;

    use super::answer::{NameRefusal, name_refusal};

    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    assert_eq!(
        name_refusal(Some(&Some(vec![ip("127.0.0.1")]))),
        Some(NameRefusal::Internal)
    );
    assert_eq!(
        name_refusal(Some(&Some(vec![ip("198.51.100.7"), ip("169.254.169.254")]))),
        Some(NameRefusal::Internal)
    );
    assert_eq!(name_refusal(Some(&Some(vec![ip("198.51.100.7")]))), None);
    assert_eq!(
        name_refusal(Some(&Some(Vec::new()))),
        Some(NameRefusal::Unresolved)
    );
    assert_eq!(name_refusal(Some(&None)), Some(NameRefusal::Unresolved));
    assert_eq!(name_refusal(None), Some(NameRefusal::Unresolved));
    assert_eq!(NameRefusal::Unresolved.text(), "could not be resolved");
}
