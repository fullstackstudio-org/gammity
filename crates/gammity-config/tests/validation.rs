//! One test per semantic validation rule: a bad config and the expected error path.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

fn stream(config: &mut Value, index: usize) -> &mut Value {
    &mut config["streams"][index]
}

#[test]
fn base_config_is_valid() {
    assert_valid(&base());
    assert!(errors(&base()).is_empty());
}

#[test]
fn schema_version_must_be_one() {
    let mut c = base();
    c["version"] = json!(2);
    assert_error(&c, "version", "schema version");
}

#[test]
fn stream_ids_must_be_unique() {
    let mut c = base();
    let second = c["streams"][0].clone();
    c["streams"].as_array_mut().unwrap().push(second);
    assert_error(&c, "streams[1].id", "also appears in streams[0]");
}

#[test]
fn stream_id_must_match_pattern() {
    for bad in ["", "Has Upper", "-lead", "a/b", &"x".repeat(65)] {
        let mut c = base();
        c["streams"][0]["id"] = json!(bad);
        assert_error(&c, "streams[0].id", "invalid id");
    }
    let mut c = base();
    c["streams"][0]["id"] = json!("npo1_hd-2");
    assert_valid(&c);
}

#[test]
fn input_ids_must_be_unique_within_a_stream() {
    let mut c = base();
    let dup = json!({ "id": "i", "type": "file", "path": "/x.ts" });
    stream(&mut c, 0)["inputs"]
        .as_array_mut()
        .unwrap()
        .push(dup);
    assert_error(&c, "streams[0].inputs[1].id", "also appears");
}

#[test]
fn output_ids_must_be_unique_within_a_stream() {
    let mut c = base();
    let dup = json!({ "id": "o", "type": "hls" });
    stream(&mut c, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .push(dup);
    assert_error(&c, "streams[0].outputs[1].id", "also appears");
}

#[test]
fn same_id_in_different_streams_is_fine() {
    let mut c = base();
    let mut second = c["streams"][0].clone();
    second["id"] = json!("b");
    c["streams"].as_array_mut().unwrap().push(second);
    assert_valid(&c);
}

#[test]
fn a_stream_without_inputs_is_valid_with_a_warning() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([]);
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert_warning(&c, "streams[0].inputs", "has no input: it is off air");
    // The key may be left out altogether.
    c["streams"][0].as_object_mut().unwrap().remove("inputs");
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert_warning(&c, "streams[0].inputs", "has no input");
}

#[test]
fn a_stream_without_inputs_but_with_a_fallback_has_no_warning() {
    let no_input_warning = |c: &Value| {
        warnings(c)
            .iter()
            .any(|i| i.path == "streams[0].inputs" && i.message.contains("has no input"))
    };
    let image = json!({ "image": { "url": "https://example.com/s.png" } });
    // Global fallback.
    let mut c = base();
    c["streams"][0]["inputs"] = json!([]);
    c["settings"] = json!({ "failover": { "fallback": image } });
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert!(!no_input_warning(&c));
    // Per-stream fallback.
    let mut c = base();
    c["streams"][0]["inputs"] = json!([]);
    c["streams"][0]["backup"] = json!({ "fallback": image });
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert!(!no_input_warning(&c));
    // A global fallback the stream opts out of: the warning is back.
    let mut c = base();
    c["streams"][0]["inputs"] = json!([]);
    c["settings"] =
        json!({ "failover": { "fallback": { "image": { "url": "https://example.com/s.png" } } } });
    c["streams"][0]["backup"] = json!({ "fallback": "none" });
    assert!(no_input_warning(&c));
}

#[test]
fn two_outputs_cannot_share_a_path() {
    // Both http_ts outputs fall back to /play/<stream id>.
    let mut c = base();
    stream(&mut c, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "o2", "type": "http_ts" }));
    assert_error(&c, "streams[0].outputs[1].path", "/play/a");
}

#[test]
fn paths_collide_across_streams_and_output_types() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([{ "id": "o", "type": "hls", "path": "/shared" }]);
    let mut second = c["streams"][0].clone();
    second["id"] = json!("b");
    second["outputs"] = json!([{ "id": "p", "type": "dash", "path": "/shared" }]);
    c["streams"].as_array_mut().unwrap().push(second);
    assert_error(
        &c,
        "streams[1].outputs[0].path",
        "already used by streams[0].outputs[0]",
    );
}

#[test]
fn disabled_outputs_do_not_claim_paths_or_targets() {
    let mut c = base();
    stream(&mut c, 0)["outputs"].as_array_mut().unwrap().extend([
        json!({ "id": "o2", "type": "http_ts", "enabled": false }),
        json!({ "id": "u1", "type": "udp", "address": "239.0.0.1", "port": 1234 }),
        json!({ "id": "u2", "type": "udp", "address": "239.0.0.1", "port": 1234, "enabled": false }),
    ]);
    assert_valid(&c);
}

#[test]
fn two_outputs_cannot_share_a_udp_target() {
    let mut c = base();
    stream(&mut c, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({ "id": "u1", "type": "udp", "address": "239.0.0.1", "port": 1234 }),
            json!({ "id": "u2", "type": "udp", "address": "239.0.0.1", "port": 1234, "ttl": 8 }),
        ]);
    assert_error(&c, "streams[0].outputs[2].port", "239.0.0.1:1234");
}

#[test]
fn srt_listener_outputs_cannot_share_a_port() {
    let mut c = base();
    stream(&mut c, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({ "id": "s1", "type": "srt", "mode": "listener", "port": 9000 }),
            json!({ "id": "s2", "type": "srt", "mode": "listener", "port": 9000 }),
        ]);
    assert_error(&c, "streams[0].outputs[2].port", "SRT port 9000");
}

#[test]
fn two_listeners_cannot_share_an_address() {
    let mut c = base();
    c["http"]["listeners"] = json!([{ "bind": "127.0.0.1:8000" }, { "bind": "127.0.0.1:8000" }]);
    assert_error(
        &c,
        "http.listeners[1].bind",
        "conflicts with http.listeners[0]",
    );

    // A wildcard address overlaps with any address on the same port.
    c["http"]["listeners"] = json!([{ "bind": "0.0.0.0:8000" }, { "bind": "127.0.0.1:8000" }]);
    assert_error(&c, "http.listeners[1].bind", "conflicts");

    c["http"]["listeners"] = json!([{ "bind": "127.0.0.1:8000" }, { "bind": "127.0.0.1:8001" }]);
    assert_valid(&c);
}

#[test]
fn listener_without_roles_is_rejected() {
    let mut c = base();
    c["http"]["listeners"] = json!([{ "bind": "127.0.0.1:8000", "roles": [] }]);
    assert_error(&c, "http.listeners[0].roles", "at least one role");
}

#[test]
fn missing_api_listener_is_only_a_warning() {
    let mut c = base();
    c["http"]["listeners"] = json!([{ "bind": "0.0.0.0:8080", "roles": ["play"] }]);
    assert_valid(&c);
    assert_warning(&c, "http.listeners", "api role");
    c["http"]["listeners"] = json!([]);
    assert_valid(&c);
    assert_warning(&c, "http.listeners", "api role");
}

#[test]
fn stream_epg_source_must_exist() {
    let mut c = base();
    c["streams"][0]["epg"] = json!({ "source": "nope", "channel": "x" });
    assert_error(&c, "streams[0].epg.source", "is not an EPG source");

    c["epg"] = json!({ "sources": [{ "id": "nl", "url": "https://epg.example.net/nl.xml" }] });
    c["streams"][0]["epg"] = json!({ "source": "nl", "channel": "x" });
    assert_valid(&c);
}

/// The message of the error at `path`.
#[track_caller]
fn error_message(config: &Value, path: &str) -> String {
    errors(config)
        .into_iter()
        .find(|i| i.path == path)
        .unwrap_or_else(|| panic!("no error at {path}"))
        .message
}

#[test]
fn a_url_in_the_epg_source_field_says_to_add_a_source() {
    let mut c = base();
    c["streams"][0]["epg"] = json!({
        "source": "http://epg.example.net/npo1.xml",
        "channel": "x"
    });
    // The path stays the field the value was typed into.
    let message = error_message(&c, "streams[0].epg.source");
    assert_eq!(
        message,
        "epg.source takes the id of an EPG source, not a URL. Add \"http://epg.example.net/npo1.xml\" \
         under Settings \u{2192} EPG sources and use its id here."
    );

    // A file path gets the same advice.
    c["streams"][0]["epg"]["source"] = json!("/var/lib/epg/nl.xml");
    let message = error_message(&c, "streams[0].epg.source");
    assert!(message.contains("not a file path"), "{message}");
    assert!(message.contains("\"/var/lib/epg/nl.xml\""), "{message}");

    // The same in an export.
    c["epg"]["exports"] =
        json!([{ "id": "e", "sources": ["https://epg.example.net/a.xml"], "http": true }]);
    let message = error_message(&c, "epg.exports[0].sources[0]");
    assert!(message.starts_with("epg.exports[].sources takes the id of an EPG source, not a URL"));
}

#[test]
fn an_unknown_epg_source_lists_the_available_ones() {
    let mut c = base();
    c["epg"] = json!({ "sources": [
        { "id": "nl", "url": "https://epg.example.net/nl.xml" },
        { "id": "be", "path": "/a.xml" }
    ] });
    c["streams"][0]["epg"] = json!({ "source": "de", "channel": "x" });
    assert_eq!(
        error_message(&c, "streams[0].epg.source"),
        "\"de\" is not an EPG source. Pick one of those under Settings \u{2192} EPG (nl, be), or add it there first."
    );

    // Without any source the message says to add the first one.
    c["epg"] = json!({});
    assert_eq!(
        error_message(&c, "streams[0].epg.source"),
        "\"de\" is not an EPG source: none is defined yet. Add one under Settings \u{2192} EPG first."
    );

    // With many sources the ids are not listed.
    let many: Vec<Value> = (0..11)
        .map(|i| json!({ "id": format!("s{i}"), "path": "/a.xml" }))
        .collect();
    c["epg"] = json!({ "sources": many });
    let message = error_message(&c, "streams[0].epg.source");
    assert!(!message.contains("s0"), "{message}");
    assert!(
        message.contains("Pick the id of one defined under Settings"),
        "{message}"
    );
}

#[test]
fn other_missing_references_name_what_is_expected_and_where_it_is_defined() {
    // A multiplex service names a stream: the available stream ids are listed.
    let mut c = base();
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "b",
        "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.2", "port": 5000 }],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }));
    c["multiplexes"] = json!([{
        "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 20000,
        "services": [{ "stream": "zz", "service_id": 1 }],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }]);
    assert_eq!(
        error_message(&c, "multiplexes[0].services[0].stream"),
        "\"zz\" is not a stream. Pick one of those under Streams (a, b), or add it there first."
    );

    // An access backend.
    let mut c = base();
    c["auth"] = json!({ "play": { "backend": "missing" } });
    let message = error_message(&c, "auth.play.backend");
    assert!(
        message.contains("is not an access backend: none is defined yet"),
        "{message}"
    );
    assert!(message.contains("Settings \u{2192} Access"), "{message}");
}

#[test]
fn stream_xmltv_ids_must_be_unique() {
    let mut c = base();
    c["epg"] = json!({ "sources": [{ "id": "nl", "path": "/a.xml" }] });
    c["streams"][0]["epg"] = json!({ "source": "nl", "channel": "x", "xmltv_id": "same.nl" });
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "b",
        "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.2", "port": 5000 }],
        "epg": { "source": "nl", "channel": "y", "xmltv_id": "same.nl" }
    }));
    assert_error(
        &c,
        "streams[0].epg.xmltv_id",
        "also the xmltv_id of stream \"b\"",
    );
    assert_error(
        &c,
        "streams[1].epg.xmltv_id",
        "also the xmltv_id of stream \"a\"",
    );
    c["streams"][1]["epg"]["xmltv_id"] = json!("other.nl");
    assert_valid(&c);
    c["streams"][1]["epg"]["xmltv_id"] = json!("");
    assert_error(&c, "streams[1].epg.xmltv_id", "must not be empty");
}

#[test]
fn epg_source_needs_exactly_one_of_url_and_path() {
    let mut c = base();
    c["epg"] = json!({ "sources": [{ "id": "nl" }] });
    assert_error(&c, "epg.sources[0]", "a url or a path");
    c["epg"] =
        json!({ "sources": [{ "id": "nl", "url": "https://x.example/a", "path": "/a.xml" }] });
    assert_error(&c, "epg.sources[0]", "mutually exclusive");
    c["epg"] = json!({ "sources": [{ "id": "nl", "url": "ftp://x.example/a" }] });
    assert_error(&c, "epg.sources[0].url", "http");
    c["epg"] = json!({ "sources": [
        { "id": "nl", "path": "/a.xml" }, { "id": "nl", "path": "/b.xml" }
    ] });
    assert_error(&c, "epg.sources[1].id", "also appears");
}

#[test]
fn epg_sources_keep_xmltv_and_eit_fields_apart() {
    let mut c = base();
    // `type` defaults to xmltv, which rejects the eit-only fields.
    c["epg"] = json!({ "sources": [{ "id": "nl", "path": "/a.xml", "stream": "s1" }] });
    assert_error(
        &c,
        "epg.sources[0].stream",
        "only valid for sources of type",
    );
    c["epg"] = json!({ "sources": [{ "id": "nl", "path": "/a.xml", "tables": "other" }] });
    assert_error(
        &c,
        "epg.sources[0].tables",
        "only valid for sources of type",
    );

    // An eit source needs an existing stream (and an existing input of it).
    let stream_id = c["streams"][0]["id"].as_str().unwrap().to_owned();
    c["epg"] = json!({ "sources": [{ "id": "sig", "type": "eit" }] });
    assert_error(&c, "epg.sources[0].stream", "specify the stream");
    c["epg"] = json!({ "sources": [{ "id": "sig", "type": "eit", "stream": "nope" }] });
    assert_error(&c, "epg.sources[0].stream", "is not a stream");
    c["epg"] = json!({ "sources": [
        { "id": "sig", "type": "eit", "stream": stream_id, "input": "nope" }
    ] });
    assert_error(&c, "epg.sources[0].input", "no input");
    c["epg"] = json!({ "sources": [{
        "id": "sig", "type": "eit", "stream": stream_id, "tables": "both",
        "services": [100, 101], "schedule": true, "days": 3
    }] });
    assert_valid(&c);
    c["streams"][0]["enabled"] = json!(false);
    assert_warning(&c, "epg.sources[0].stream", "is disabled");
    c["streams"][0]["enabled"] = json!(true);
    c["epg"]["sources"][0]["days"] = json!(30);
    assert_error(&c, "epg.sources[0].days", "between 1 and 14");
    c["epg"]["sources"][0]["days"] = json!(3);
    c["epg"]["sources"][0]["services"] = json!([]);
    assert_error(&c, "epg.sources[0].services", "non-empty list");
    c["epg"]["sources"][0]["services"] = json!("all");
    c["epg"]["sources"][0]["url"] = json!("https://x.example/a.xml");
    assert_error(&c, "epg.sources[0].url", "only valid for sources of type");
}

#[test]
fn eit_sources_can_read_an_adapter() {
    let mut c = base();
    c["adapters"] = json!([{
        "id": "a1", "adapter": 0, "tune": { "system": "dvbt", "frequency_mhz": 474 }
    }]);
    c["epg"] = json!({ "sources": [{ "id": "dvb", "type": "eit", "adapter": "a1" }] });
    assert_valid(&c);
    c["epg"]["sources"][0]["adapter"] = json!("nope");
    assert_error(&c, "epg.sources[0].adapter", "is not a DVB adapter");
    c["epg"]["sources"][0]["adapter"] = json!("a1");
    c["adapters"][0]["enabled"] = json!(false);
    assert_warning(&c, "epg.sources[0].adapter", "is disabled");
    c["adapters"][0]["enabled"] = json!(true);
    let stream_id = c["streams"][0]["id"].as_str().unwrap().to_owned();
    c["epg"]["sources"][0]["stream"] = json!(stream_id);
    assert_error(&c, "epg.sources[0].adapter", "not both");
    c["epg"] =
        json!({ "sources": [{ "id": "dvb", "type": "eit", "adapter": "a1", "input": "x" }] });
    assert_error(&c, "epg.sources[0].input", "needs a stream");
    c["epg"] = json!({ "sources": [{ "id": "nl", "path": "/a.xml", "adapter": "a1" }] });
    assert_error(
        &c,
        "epg.sources[0].adapter",
        "only valid for sources of type",
    );
}

#[test]
fn epg_id_maps_must_not_contain_empty_ids() {
    let mut c = base();
    c["epg"] = json!({
        "sources": [{ "id": "nl", "path": "/a.xml", "id_map": { "a": "" } }],
        "id_map": { "": "b" }
    });
    assert_error(&c, "epg.sources[0].id_map[\"a\"]", "must not be empty");
    assert_error(&c, "epg.id_map[\"\"]", "must not be empty");
    c["epg"] = json!({
        "sources": [{ "id": "nl", "path": "/a.xml", "id_map": { "a": "b" } }],
        "id_map": { "b": "c" }
    });
    assert_valid(&c);
}

#[test]
fn epg_exports_are_validated() {
    let mut c = base();
    c["epg"] = json!({
        "sources": [{ "id": "nl", "path": "/a.xml" }],
        "exports": [{ "id": "all", "sources": ["nl"], "channels": "all", "http": true }]
    });
    assert_valid(&c);
    assert!(
        !warnings(&c)
            .iter()
            .any(|w| w.message.contains("not supported")),
        "exports are supported"
    );

    c["epg"]["exports"] = json!([
        { "id": "a", "http": true }, { "id": "a", "http": true }
    ]);
    assert_error(&c, "epg.exports[1].id", "also appears in epg.exports[0]");
    c["epg"]["exports"] = json!([{ "id": "Bad Id", "http": true }]);
    assert_error(&c, "epg.exports[0].id", "invalid id");
    c["epg"]["exports"] = json!([{ "id": "e", "sources": ["nope"], "http": true }]);
    assert_error(&c, "epg.exports[0].sources[0]", "is not an EPG source");
    c["epg"]["exports"] = json!([{ "id": "e", "channels": [], "http": true }]);
    assert_error(&c, "epg.exports[0].channels", "non-empty list");
    c["epg"]["exports"] = json!([{ "id": "e", "days": 15, "http": true }]);
    assert_error(&c, "epg.exports[0].days", "between 1 and 14");
    c["epg"]["exports"] = json!([{ "id": "e", "channel_id": "{service_id}.{nope}", "http": true }]);
    assert_error(&c, "epg.exports[0].channel_id", "unknown placeholder");
    c["epg"]["exports"] = json!([{ "id": "e", "channel_id": "{service_id", "http": true }]);
    assert_error(&c, "epg.exports[0].channel_id", "unclosed");
    c["epg"]["exports"] =
        json!([{ "id": "e", "channel_id": "{service_name}-{stream_id}", "http": true }]);
    assert_valid(&c);
    c["epg"]["exports"] = json!([{ "id": "e" }]);
    assert_warning(&c, "epg.exports[0]", "neither a file nor http");
    c["epg"]["exports"] = json!([{ "id": "e", "channel_id": "fixed", "http": true }]);
    assert_warning(&c, "epg.exports[0].channel_id", "no placeholder");
    // Two channels cannot share an output id: statically visible cases are errors.
    c["epg"]["exports"] = json!([{ "id": "e", "http": true, "id_map": { "a": "x", "b": "x" } }]);
    assert_error(&c, "epg.exports[0].id_map[\"b\"]", "both replaced by");
    c["epg"]["exports"] = json!([
        { "id": "e", "file": "/tmp/a.xml" }, { "id": "f", "file": "/tmp/a.xml" }
    ]);
    assert_error(&c, "epg.exports[1].file", "also the file of export");
    c["epg"]["exports"] = json!([]);
    c["epg"]["id_map"] = json!({ "a": "x", "b": "x" });
    assert_error(&c, "epg.id_map[\"b\"]", "both replaced by");
    c["epg"]["exports"] = json!([{ "id": "e", "file": "", "write_interval_s": 0 }]);
    assert_error(&c, "epg.exports[0].file", "must not be empty");
    assert_error(&c, "epg.exports[0].write_interval_s", "at least 1");
}

#[test]
fn pid_map_targets_must_be_unique_and_in_range() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "pid_map": [
        { "from": "video", "to": 256 },
        { "from": "audio", "to": 256 }
    ] });
    assert_error(
        &c,
        "streams[0].processing.pid_map[1].to",
        "also appears in pid_map[0]",
    );

    for bad in [0, 31, 8191] {
        c["streams"][0]["processing"] = json!({ "pid_map": [{ "from": "video", "to": bad }] });
        assert_error(&c, "streams[0].processing.pid_map[0].to", "32..=8190");
    }

    c["streams"][0]["processing"] = json!({ "pid_map": [
        { "from": "video", "to": 32 }, { "from": 4097, "to": 8190 }
    ] });
    assert_valid(&c);
}

#[test]
fn pid_map_target_must_not_collide_with_a_kept_pid() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({
        "keep_pids": [256, 257],
        "pid_map": [{ "from": 256, "to": 257 }]
    });
    assert_error(&c, "streams[0].processing.pid_map[0].to", "keep_pids[1]");
    // A swap is fine: 257 is remapped itself.
    c["streams"][0]["processing"] = json!({
        "keep_pids": [256, 257],
        "pid_map": [{ "from": 256, "to": 257 }, { "from": 257, "to": 256 }]
    });
    assert_valid(&c);
}

#[test]
fn pid_map_sources_must_be_unique() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "pid_map": [
        { "from": "video", "to": 256 }, { "from": "video", "to": 257 }
    ] });
    assert_error(&c, "streams[0].processing.pid_map[1].from", "also appears");
}

#[test]
fn keep_pids_and_drop_pids_exclude_each_other() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "keep_pids": ["video"], "drop_pids": [300] });
    assert_error(&c, "streams[0].processing.keep_pids", "drop_pids");
    c["streams"][0]["processing"] = json!({ "keep_pids": ["video"] });
    assert_valid(&c);
}

#[test]
fn passthrough_only_supports_drop_pids() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({
        "psi": { "mode": "passthrough" },
        "drop_pids": [300],
        "set_pnr": 1,
        "pid_map": [{ "from": "video", "to": 256 }],
        "service": { "name": "x" }
    });
    assert_error(&c, "streams[0].processing.set_pnr", "passthrough");
    assert_error(&c, "streams[0].processing.pid_map", "passthrough");
    assert_error(&c, "streams[0].processing.service", "passthrough");
    c["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" }, "drop_pids": [300] });
    assert_valid(&c);
}

#[test]
fn processing_numbers_are_range_checked() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "set_tsid": 0, "psi": { "pat_interval_ms": 5 } });
    assert_error(&c, "streams[0].processing.set_tsid", "at least 1");
    assert_error(
        &c,
        "streams[0].processing.psi.pat_interval_ms",
        "between 10 and 10000",
    );
    c["streams"][0]["processing"] = json!({ "languages": { "audio": ["nl"] } });
    assert_error(
        &c,
        "streams[0].processing.languages.audio[0]",
        "3 lowercase letters",
    );
}

#[test]
fn no_data_after_ms_is_range_checked() {
    let mut c = base();
    c["settings"]["failover"] = json!({ "no_data_after_ms": 199 });
    c["streams"][0]["backup"] = json!({ "no_data_after_ms": 30_001 });
    assert_error(
        &c,
        "settings.failover.no_data_after_ms",
        "between 200 and 30000",
    );
    assert_error(
        &c,
        "streams[0].backup.no_data_after_ms",
        "between 200 and 30000",
    );
    c["settings"]["failover"] = json!({ "no_data_after_ms": 200 });
    c["streams"][0]["backup"] = json!({ "no_data_after_ms": 30_000 });
    assert_valid(&c);
}

#[test]
fn segmented_output_idle_s_must_be_at_least_one() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "type": "hls", "id": "h", "on_demand": true, "idle_s": 0 },
        { "type": "dash", "id": "d", "on_demand": true, "idle_s": 0 }
    ]);
    assert_error(&c, "streams[0].outputs[0].idle_s", "at least 1");
    assert_error(&c, "streams[0].outputs[1].idle_s", "at least 1");
    c["streams"][0]["outputs"] = json!([
        { "type": "hls", "id": "h", "on_demand": true },
        { "type": "dash", "id": "d", "on_demand": true, "idle_s": 30 }
    ]);
    assert_valid(&c);
}

fn srt_input(extra: Value) -> Value {
    let mut input =
        json!({ "id": "s", "type": "srt", "mode": "caller", "host": "x.example", "port": 9000 });
    for (k, v) in extra.as_object().unwrap() {
        input[k] = v.clone();
    }
    input
}

#[test]
fn srt_passphrase_must_be_10_to_79_characters() {
    for (len, ok) in [(9, false), (10, true), (79, true), (80, false)] {
        let mut c = base();
        c["streams"][0]["inputs"] = json!([srt_input(json!({ "passphrase": "p".repeat(len) }))]);
        if ok {
            assert_valid(&c);
        } else {
            assert_error(&c, "streams[0].inputs[0].passphrase", "between 10 and 79");
        }
    }
}

#[test]
fn srt_passphrase_rule_applies_to_outputs_too() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "id": "s", "type": "srt", "mode": "listener", "port": 9000, "passphrase": "short" }
    ]);
    assert_error(&c, "streams[0].outputs[0].passphrase", "between 10 and 79");
}

#[test]
fn srt_pbkeylen_requires_passphrase_and_a_valid_value() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([srt_input(json!({ "pbkeylen": 16 }))]);
    assert_error(&c, "streams[0].inputs[0].pbkeylen", "passphrase");

    c["streams"][0]["inputs"] = json!([srt_input(
        json!({ "pbkeylen": 20, "passphrase": "long-enough-pass" })
    )]);
    assert_error(&c, "streams[0].inputs[0].pbkeylen", "16, 24 or 32");

    c["streams"][0]["inputs"] = json!([srt_input(
        json!({ "pbkeylen": 32, "passphrase": "long-enough-pass" })
    )]);
    assert_valid(&c);
}

#[test]
fn srt_caller_needs_a_host() {
    let mut c = base();
    c["streams"][0]["inputs"] =
        json!([{ "id": "s", "type": "srt", "mode": "caller", "port": 9000 }]);
    assert_error(&c, "streams[0].inputs[0].host", "caller");
    c["streams"][0]["inputs"] =
        json!([{ "id": "s", "type": "srt", "mode": "listener", "port": 9000 }]);
    assert_valid(&c);
}

#[test]
fn srt_max_clients_is_listener_only() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "id": "s", "type": "srt", "mode": "caller", "host": "x.example", "port": 9000, "max_clients": 4 }
    ]);
    assert_error(&c, "streams[0].outputs[0].max_clients", "listener");
}

#[test]
fn srt_ip_version_and_link_local() {
    let mut c = base();
    let input = |extra: serde_json::Value| {
        let mut v = json!({
            "id": "s", "type": "srt", "mode": "listener", "interface": "eth0", "port": 9000
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!([v])
    };
    c["streams"][0]["inputs"] = input(json!({ "ip_version": "both", "link_local": true }));
    assert_valid(&c);
    c["streams"][0]["inputs"] = input(json!({ "ip_version": "v6" }));
    assert_valid(&c);
    // fe80:: is IPv6: link_local with the default (v4) is a mistake.
    c["streams"][0]["inputs"] = input(json!({ "link_local": true }));
    assert_error(&c, "streams[0].inputs[0].link_local", "ip_version");
    c["streams"][0]["inputs"] = input(json!({ "ip_version": "v4", "link_local": true }));
    assert_error(&c, "streams[0].inputs[0].link_local", "ip_version");
    // Same for an output; not on the shared port (the address is set once in `srt`).
    c["streams"][0]["inputs"] = json!([]);
    c["streams"][0]["outputs"] = json!([
        { "id": "o", "type": "srt", "mode": "listener", "interface": "eth0", "port": 9000,
          "ip_version": "v6", "link_local": true }
    ]);
    assert_valid(&c);
    c["streams"][0]["outputs"] = json!([
        { "id": "o", "type": "srt", "mode": "listener", "shared": true, "ip_version": "v6" }
    ]);
    assert_error(&c, "streams[0].outputs[0].ip_version", "shared");
}

#[test]
fn ssm_source_requires_a_multicast_address() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "10.0.0.5", "port": 5000, "source": "10.0.0.1" }
    ]);
    assert_error(&c, "streams[0].inputs[0].source", "multicast");

    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "232.1.1.1", "port": 5000, "source": "10.0.0.1" }
    ]);
    assert_valid(&c);

    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "232.1.1.1", "port": 5000, "source": "2001:db8::1" }
    ]);
    assert_error(&c, "streams[0].inputs[0].source", "IP version");
}

#[test]
fn cas_entries_are_typed() {
    let mut c = base();
    c["cas"] = json!([{ "anything": true }]);
    assert!(gammity_config::parse_value(&c).is_err());
}

#[test]
fn auth_backends_are_checked() {
    let mut c = base();
    c["auth"] = json!({
        "backends": [
            { "type": "http", "id": "php", "url": "https://auth.example/check.php",
              "method": "POST", "format": "json", "headers": { "X-Key": "${env:GAMMITY_TEST_UNSET_KEY}" } },
            { "type": "static", "id": "list",
              "tokens": [{ "token": "t0ken-value", "streams": ["a"], "expires": 4_000_000_000_u64 }],
              "users": [{ "name": "viewer", "password": "pw-value", "streams": ["a"] }] }
        ],
        "play": { "backend": "php" },
        "publish": { "backend": "list" }
    });
    assert_valid(&c);
    assert_warning(
        &c,
        "auth.backends[0].headers.X-Key",
        "GAMMITY_TEST_UNSET_KEY",
    );

    let mut bad = c.clone();
    bad["auth"]["backends"][1]["id"] = json!("php");
    assert_error(&bad, "auth.backends[1].id", "also appears");
    let mut bad = c.clone();
    bad["auth"]["backends"][0]["url"] = json!("ftp://x");
    assert_error(&bad, "auth.backends[0].url", "http://");
    let mut bad = c.clone();
    bad["auth"]["backends"][0]["timeout_ms"] = json!(0);
    assert_error(&bad, "auth.backends[0].timeout_ms", "between 1 and 60000");
    let mut bad = c.clone();
    bad["auth"]["backends"][0]["headers"] = json!({ "bad header": "x" });
    assert_error(&bad, "auth.backends[0].headers.bad header", "header name");
    let mut bad = c.clone();
    bad["auth"]["backends"][1]["tokens"][0]["streams"] = json!(["nope"]);
    assert_warning(&bad, "auth.backends[1].tokens[0].streams", "\"nope\"");
    let mut bad = c.clone();
    bad["auth"]["backends"][1]["users"][0]["streams"] = json!(["nope"]);
    assert_warning(&bad, "auth.backends[1].users[0].streams", "\"nope\"");
    let mut bad = c.clone();
    bad["auth"]["play"]["backend"] = json!("missing");
    assert_error(&bad, "auth.play.backend", "is not an access backend");
    let mut bad = c.clone();
    stream(&mut bad, 0)["outputs"][0]["play"] = json!({ "backend": "missing" });
    assert_error(
        &bad,
        "streams[0].outputs[0].play.backend",
        "is not an access backend",
    );
    let mut bad = c.clone();
    stream(&mut bad, 0)["inputs"] = json!([{ "id": "s", "type": "srt", "mode": "listener",
        "port": 9000, "publish": { "backend": "missing", "require": "user" } }]);
    assert_error(
        &bad,
        "streams[0].inputs[0].publish.backend",
        "is not an access backend",
    );
    assert_warning(&bad, "streams[0].inputs[0].publish.require", "not enforced");

    // The old reserved key is gone.
    let mut old = base();
    old["auth"] = json!({ "backend": { "type": "ldap" } });
    assert!(gammity_config::parse_value(&old).is_err());
}

fn udp_stream(id: &str, port: u16) -> Value {
    json!({ "id": id, "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": port }] })
}

#[test]
fn stream_inputs_name_another_existing_stream() {
    let mut c = base();
    c["streams"]
        .as_array_mut()
        .unwrap()
        .push(udp_stream("b", 5001));
    c["streams"][1]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "from-a", "type": "stream", "stream": "a" }));
    assert_valid(&c);

    let mut bad = c.clone();
    bad["streams"][1]["inputs"][1]["stream"] = json!("missing");
    assert_error(&bad, "streams[1].inputs[1].stream", "missing");
    bad["streams"][1]["inputs"][1]["stream"] = json!("b");
    assert_error(&bad, "streams[1].inputs[1].stream", "itself");

    let mut disabled = c.clone();
    disabled["streams"][0]["enabled"] = json!(false);
    assert_warning(&disabled, "streams[1].inputs[1].stream", "disabled");
}

#[test]
fn streams_cannot_read_each_other_in_a_loop() {
    let mut c = base();
    c["streams"]
        .as_array_mut()
        .unwrap()
        .push(udp_stream("b", 5001));
    c["streams"]
        .as_array_mut()
        .unwrap()
        .push(udp_stream("c", 5002));
    // a -> b -> c -> a
    c["streams"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "s", "type": "stream", "stream": "b" }));
    c["streams"][1]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "s", "type": "stream", "stream": "c" }));
    assert_valid(&c);
    let mut looped = c.clone();
    looped["streams"][2]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "s", "type": "stream", "stream": "a" }));
    let found = errors(&looped);
    assert_eq!(found.len(), 1, "one error per loop: {found:?}");
    assert!(found[0].message.contains("loop"), "{found:?}");
    assert!(found[0].message.contains("a -> b -> c -> a") || found[0].message.contains("c -> a"));

    // Through a per-stream fallback as well.
    let mut through = c.clone();
    through["streams"][2]["backup"] = json!({ "fallback": { "stream": "a" } });
    assert_error(&through, "streams[2].backup.fallback.stream", "loop");
    // A disabled input makes no loop.
    looped["streams"][2]["inputs"][1]["enabled"] = json!(false);
    assert_valid(&looped);
}

#[test]
fn fallbacks_are_checked_where_they_are_written() {
    let mut c = base();
    c["streams"]
        .as_array_mut()
        .unwrap()
        .push(udp_stream("slate", 5001));
    c["settings"] = json!({ "failover": { "fallback": { "stream": "slate" } } });
    assert_valid(&c);
    c["settings"]["failover"]["fallback"] = json!({ "stream": "nope" });
    assert_error(&c, "settings.failover.fallback.stream", "nope");
    c["settings"]["failover"]["fallback"] = json!({ "image": {} });
    assert_error(&c, "settings.failover.fallback.image", "path or url");
    c["settings"]["failover"]["fallback"] =
        json!({ "file": { "path": "/srv/clip.ts", "loop": false } });
    assert_error(&c, "settings.failover.fallback.file.loop", "loop");
    c["settings"]["failover"]["fallback"] = json!({ "file": { "path": "clip.ts" } });
    assert_warning(&c, "settings.failover.fallback.file.path", "absolute");
    c["settings"]["failover"]["fallback"] =
        json!({ "gammity": { "from": ["hq"], "stream": "news" } });
    assert_error(&c, "settings.failover.fallback.gammity.from[0]", "hq");
    c["settings"]["failover"]["fallback"] = json!("none");
    assert_valid(&c);

    // Per stream: itself is an error, an own fallback input wins with a warning.
    c["streams"][1]["backup"] = json!({ "fallback": { "stream": "slate" } });
    assert_error(&c, "streams[1].backup.fallback.stream", "itself");
    c["streams"][1]["backup"] =
        json!({ "fallback": { "image": { "url": "https://example.com/s.png" } } });
    c["streams"][1]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "pic", "type": "image", "path": "/srv/slate.png" }));
    assert_warning(&c, "streams[1].backup.fallback", "is not used");
}

#[test]
fn urls_must_be_http() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([{ "id": "h", "type": "http", "url": "rtmp://x.example/a" }]);
    assert_error(&c, "streams[0].inputs[0].url", "http");
    c["streams"][0]["inputs"] = json!([{ "id": "h", "type": "hls", "url": "https://" }]);
    assert_error(&c, "streams[0].inputs[0].url", "host");
}

#[test]
fn rtsp_inputs() {
    let mut c = base();
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "rtsp://admin:pw@cam.example:554/s1" }]);
    assert_valid(&c);
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "http://cam.example/s1" }]);
    assert_error(&c, "streams[0].inputs[0].url", "rtsp://");
    c["streams"][0]["inputs"] = json!([{ "id": "r", "type": "rtsp", "url": "rtsp://user@/s1" }]);
    assert_error(&c, "streams[0].inputs[0].url", "host");
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "rtsps://cam.example/s1", "transport": "udp" }]);
    assert_error(&c, "streams[0].inputs[0].transport", "tcp");
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "rtsp://cam.example/s1", "username": "a:b" }]);
    assert_error(&c, "streams[0].inputs[0].username", "':'");
    c["streams"][0]["inputs"] = json!([{ "id": "r", "type": "rtsp", "url": "rtsp://cam.example/s1", "username": "u", "password": "${env:bad-name}" }]);
    assert_error(&c, "streams[0].inputs[0].password", "invalid reference");
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "rtsp://cam.example/s1", "tls_verify": false }]);
    assert_warning(&c, "streams[0].inputs[0].tls_verify", "rtsps://");
    c["streams"][0]["inputs"] = json!([{ "id": "r", "type": "rtsp", "url": "rtsp://cam.example/s1", "user_agent": "a\nb" }]);
    assert_error(&c, "streams[0].inputs[0].user_agent", "control");
}

#[test]
fn users_need_unique_names_and_argon2id_hashes() {
    let mut c = base();
    c["users"] = json!([
        { "name": "a", "password_hash": "plaintext", "role": "admin" },
        { "name": "a", "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2g", "role": "observer" }
    ]);
    assert_error(&c, "users[0].password_hash", "argon2id");
    assert_error(&c, "users[1].name", "also appears in users[0]");
    assert!(
        !errors(&c)
            .iter()
            .any(|i| i.path == "users[1].password_hash"),
        "a well-formed hash is accepted"
    );
}

#[test]
fn totp_secrets_recovery_codes_and_require_2fa_are_checked() {
    let hash = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2g";
    let mut c = base();
    c["users"] = json!([
        { "name": "a", "password_hash": hash, "role": "admin",
          "totp": { "secret": "not base32!", "recovery_codes": ["abc"] } },
        { "name": "b", "password_hash": hash, "role": "admin",
          "totp": { "secret": "MZXW6" } }
    ]);
    assert_error(&c, "users[0].totp.secret", "base32");
    assert_error(&c, "users[0].totp.recovery_codes[0]", "SHA-256");
    assert_error(&c, "users[1].totp.secret", "16 bytes");
    c["users"] = json!([
        { "name": "a", "password_hash": hash, "role": "admin",
          "totp": { "secret": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", "recovery_codes": ["a".repeat(64)] } },
        { "name": "o", "password_hash": hash, "role": "operator" },
        { "name": "v", "password_hash": hash, "role": "stream" }
    ]);
    assert_valid(&c);
    // A read-only config cannot store the 2FA that require_2fa asks for: a warning naming the
    // users concerned (never the stream role).
    c["auth"] = json!({ "require_2fa": "all" });
    c["settings"] = json!({ "config_writable": false });
    assert_warning(&c, "auth.require_2fa", "o");
    let w = warnings(&c);
    let text = &w
        .iter()
        .find(|i| i.path == "auth.require_2fa")
        .unwrap()
        .message;
    assert_eq!(text.rsplit(": ").next(), Some("o"), "{text}");
    c["auth"] = json!({ "require_2fa": true });
    let text = c.to_string();
    assert!(
        gammity_config::load_str(&text).is_err(),
        "true is not a value of require_2fa"
    );
}

#[test]
fn api_tokens_need_a_sha256_hex_hash() {
    let mut c = base();
    c["api_tokens"] = json!([{ "name": "ci", "token_hash": "abc", "role": "observer" }]);
    assert_error(&c, "api_tokens[0].token_hash", "SHA-256");
    c["api_tokens"] = json!([{ "name": "ci", "token_hash": "a".repeat(64), "role": "observer" }]);
    assert_valid(&c);
}

#[test]
fn malformed_secret_references_are_errors() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([srt_input(json!({ "passphrase": "${env:}" }))]);
    assert_error(&c, "streams[0].inputs[0].passphrase", "invalid reference");
    c["streams"][0]["inputs"] = json!([
        { "id": "h", "type": "http", "url": "https://x.example/a", "headers": { "X-Key": "pre${env:A}" } }
    ]);
    assert_error(
        &c,
        "streams[0].inputs[0].headers.X-Key",
        "invalid reference",
    );
}

#[test]
fn unset_environment_reference_warns_but_is_valid() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([srt_input(
        json!({ "passphrase": "${env:GAMMITY_TEST_SURELY_UNSET_VAR}" })
    )]);
    assert_valid(&c);
    assert_warning(
        &c,
        "streams[0].inputs[0].passphrase",
        "GAMMITY_TEST_SURELY_UNSET_VAR",
    );
}

#[test]
fn preview_settings_for_the_wrong_mode_warn() {
    let mut c = base();
    c["streams"][0]["outputs"] =
        json!([{ "id": "p", "type": "preview", "mode": "on_demand", "interval_s": 5 }]);
    assert_valid(&c);
    assert_warning(&c, "streams[0].outputs[0].interval_s", "mode = \"enabled\"");
    c["streams"][0]["outputs"] =
        json!([{ "id": "p", "type": "preview", "mode": "enabled", "cache_s": 99 }]);
    assert_warning(&c, "streams[0].outputs[0].cache_s", "on_demand");
    c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview", "mode": "disabled" }]);
    assert!(
        warnings(&c)
            .iter()
            .all(|w| w.path != "streams[0].outputs[0].interval_s")
    );
}

#[test]
fn a_relayed_preview_needs_a_gammity_input_and_ignores_the_decoder_settings() {
    let gammity = json!({ "id": "g", "type": "gammity", "from": ["hq"] });
    let upstream = json!({ "id": "hq", "url": "https://hq.example.net", "peer": "edge",
        "key": "0123456789abcdef0123456789abcdef" });
    // Without a `gammity` input there is no upstream to take the picture from.
    let mut c = base();
    c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview", "source": "link" }]);
    assert_error(
        &c,
        "streams[0].outputs[0].source",
        "needs a `gammity` input",
    );
    // With one it is valid, and the settings that only the decoder uses warn when set.
    let mut c = base();
    c["link"] = json!({ "upstreams": [upstream] });
    c["streams"][0]["inputs"] = json!([gammity]);
    c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview", "source": "link" }]);
    assert_valid(&c);
    assert!(
        warnings(&c)
            .iter()
            .all(|w| !w.path.starts_with("streams[0].outputs[0]")),
        "the defaults do not warn"
    );
    c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview", "source": "link",
        "mode": "on_demand", "width": 640, "quality": 2 }]);
    assert_valid(&c);
    assert_warning(&c, "streams[0].outputs[0].mode", "source \"link\"");
    assert_warning(&c, "streams[0].outputs[0].width", "source \"link\"");
    assert_warning(&c, "streams[0].outputs[0].quality", "source \"link\"");
    // The same settings are normal for a decoded picture.
    c["streams"][0]["outputs"] =
        json!([{ "id": "p", "type": "preview", "mode": "on_demand", "width": 640, "quality": 2 }]);
    assert_valid(&c);
    assert!(
        warnings(&c)
            .iter()
            .all(|w| !w.path.starts_with("streams[0].outputs[0]"))
    );
}

#[test]
fn output_paths_must_be_well_formed() {
    for bad in ["no-slash", "/a b", "/a/../b", "/a?x=1", "/{nope}"] {
        let mut c = base();
        c["streams"][0]["outputs"] = json!([{ "id": "o", "type": "hls", "path": bad }]);
        assert_error(&c, "streams[0].outputs[0].path", "");
    }
    let mut c = base();
    c["streams"][0]["outputs"] = json!([{ "id": "o", "type": "hls", "path": "/live/{id}/hd" }]);
    assert_valid(&c);
}

#[test]
fn numeric_limits_are_enforced() {
    let mut c = base();
    c["settings"] = json!({ "threads": 0, "flush_ms": 0, "stream_bus_chunks": 4 });
    assert_error(&c, "settings.threads", "at least 1");
    assert_error(&c, "settings.flush_ms", "between 1 and 1000");
    assert_error(&c, "settings.stream_bus_chunks", "at least 16");

    let mut c = base();
    c["streams"][0]["outputs"] = json!([{ "id": "u", "type": "udp", "address": "239.0.0.1", "port": 1234, "packets_per_datagram": 8 }]);
    assert_error(
        &c,
        "streams[0].outputs[0].packets_per_datagram",
        "between 1 and 7",
    );

    let mut c = base();
    c["streams"][0]["inputs"][0]["pnr"] = json!(0);
    assert_error(&c, "streams[0].inputs[0].pnr", "at least 1");

    let mut c = base();
    c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview", "quality": 40 }]);
    assert_error(&c, "streams[0].outputs[0].quality", "between 1 and 31");
}

#[test]
fn all_errors_are_reported_at_once() {
    let mut c = base();
    c["version"] = json!(9);
    c["cas"] = json!([{ "id": "c", "super_cas_id": "7F010000",
        "ecmg": { "host": "", "port": 1, "channel_id": 1 } }]);
    c["streams"][0]["id"] = json!("BAD");
    let found = errors(&c);
    assert!(found.len() >= 3, "{found:?}");
}

#[test]
fn failover_values_are_checked() {
    let mut c = base();
    stream(&mut c, 0)["inputs"][0]["priority"] = json!(0);
    assert_error(&c, "streams[0].inputs[0].priority", "");
    let mut c = base();
    stream(&mut c, 0)["backup"] = json!({ "down_after_s": 0 });
    assert_error(&c, "streams[0].backup.down_after_s", "");
    let mut c = base();
    stream(&mut c, 0)["backup"] = json!({ "fail_on": [] });
    assert_error(&c, "streams[0].backup.fail_on", "at least one");
    let mut c = base();
    c["settings"] = json!({ "failover": { "fail_on": ["no_data", "no_data"] } });
    assert_error(&c, "settings.failover.fail_on[1]", "duplicate");
    let mut c = base();
    c["settings"] = json!({ "failover": { "down_after_s": 1, "warm_standby": true } });
    stream(&mut c, 0)["backup"] = json!({ "mode": "passive", "return_after_s": 0 });
    stream(&mut c, 0)["inputs"][0]["priority"] = json!(3);
    assert_valid(&c);
}

#[test]
fn udp_output_options_are_checked() {
    let mut c = base();
    let udp = |extra: Value| {
        let mut o = json!({ "id": "u", "type": "udp", "address": "239.0.0.1", "port": 1234 });
        for (k, v) in extra.as_object().into_iter().flatten() {
            o[k] = v.clone();
        }
        json!([o])
    };
    c["streams"][0]["outputs"] = udp(json!({
        "cbr_kbps": 8000, "cbr_buffer_ms": 300, "ts_size": 204, "sap": true, "join": true,
        "reload": "04:30", "dscp": 46
    }));
    assert_valid(&c);
    c["streams"][0]["outputs"] = udp(json!({ "ts_size": 200 }));
    assert_error(&c, "streams[0].outputs[0].ts_size", "188 or 204");
    c["streams"][0]["outputs"] = udp(json!({ "reload": "4:30" }));
    assert_error(&c, "streams[0].outputs[0].reload", "HH:MM");
    c["streams"][0]["outputs"] = udp(json!({ "dscp": 64 }));
    assert_error(&c, "streams[0].outputs[0].dscp", "");
    c["streams"][0]["outputs"] = udp(json!({ "address": "192.0.2.1", "sap": true }));
    assert_error(&c, "streams[0].outputs[0].sap", "multicast");
    c["streams"][0]["outputs"] = udp(json!({ "address": "192.0.2.1", "join": true }));
    assert_error(&c, "streams[0].outputs[0].join", "multicast");
    c["streams"][0]["outputs"] = udp(json!({ "cbr_buffer_ms": 300 }));
    assert_warning(&c, "streams[0].outputs[0].cbr_buffer_ms", "cbr_kbps");
}

#[test]
fn srt_filter_and_bandwidth_options_are_checked() {
    let mut c = base();
    let out = |extra: Value| {
        let mut o = json!({ "id": "s", "type": "srt", "mode": "caller", "host": "x.example", "port": 9000 });
        for (k, v) in extra.as_object().into_iter().flatten() {
            o[k] = v.clone();
        }
        json!([o])
    };
    c["streams"][0]["outputs"] = out(json!({
        "packetfilter": "fec,cols:10,rows:5", "inputbw_kbps": 8000, "oheadbw": 25, "statsout_s": 10
    }));
    assert_valid(&c);
    c["streams"][0]["outputs"] = out(json!({ "packetfilter": "fec,cols" }));
    assert_error(&c, "streams[0].outputs[0].packetfilter", "key:value");
    c["streams"][0]["outputs"] = out(json!({ "maxbw_kbps": 10000, "oheadbw": 25 }));
    assert_error(&c, "streams[0].outputs[0].oheadbw", "maxbw_kbps");
    c["streams"][0]["outputs"] = out(json!({ "oheadbw": 200 }));
    assert_error(&c, "streams[0].outputs[0].oheadbw", "");
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "srt", "mode": "listener", "port": 9001,
        "packetfilter": "fec,cols:10,rows:5", "statsout_s": 5
    }]);
    c["streams"][0]["outputs"] = json!([]);
    assert_valid(&c);
}

#[test]
fn modulator_outputs_are_checked() {
    let mut c = base();
    stream(&mut c, 0)["outputs"] = json!([{
        "id": "qam", "type": "modulator", "device": "/dev/dvb/adapter1/mod0",
        "frequency_mhz": 122.0, "modulation": "qam256", "symbol_rate_kbd": 6900,
        "attenuation_db": 3, "gain": 100, "input_bitrate_kbps": 50000
    }]);
    assert_valid(&c);
    assert!(warnings(&c).is_empty(), "{:?}", warnings(&c));
    fn out(c: &mut Value) -> &mut Value {
        &mut c["streams"][0]["outputs"][0]
    }

    let mut bad = c.clone();
    out(&mut bad)["device"] = json!("adapter1/mod0");
    assert_error(&bad, "streams[0].outputs[0].device", "under /dev");
    let mut bad = c.clone();
    out(&mut bad)["device"] = json!("/dev/../etc/passwd");
    assert_error(&bad, "streams[0].outputs[0].device", "..");
    let mut bad = c.clone();
    out(&mut bad)["frequency_mhz"] = json!(2000.0);
    assert_error(
        &bad,
        "streams[0].outputs[0].frequency_mhz",
        "between 47 and 1002",
    );
    let mut bad = c.clone();
    out(&mut bad)["modulation"] = json!("qpsk");
    assert_error(&bad, "streams[0].outputs[0].modulation", "DVB-C needs");
    let mut bad = c.clone();
    out(&mut bad)["attenuation_db"] = json!(32);
    assert_error(
        &bad,
        "streams[0].outputs[0].attenuation_db",
        "between 0 and 31",
    );
    let mut bad = c.clone();
    out(&mut bad)["symbol_rate_kbd"] = json!(10);
    assert_error(
        &bad,
        "streams[0].outputs[0].symbol_rate_kbd",
        "between 1000 and 7100",
    );
    let mut bad = c.clone();
    out(&mut bad)["bandwidth_mhz"] = json!(8);
    assert_error(&bad, "streams[0].outputs[0].bandwidth_mhz", "DVB-T");
    // An off-raster frequency only warns: other cards may accept it.
    let mut warn = c.clone();
    out(&mut warn)["frequency_mhz"] = json!(115.0);
    assert_valid(&warn);
    assert_warning(
        &warn,
        "streams[0].outputs[0].frequency_mhz",
        "114 MHz + N x 8 MHz",
    );

    // DVB-T: its own rules, and no driver implements it yet.
    let mut t = c.clone();
    *out(&mut t) = json!({
        "id": "qam", "type": "modulator", "device": "/dev/dvb/adapter1/mod0",
        "standard": "dvb_t", "frequency_mhz": 474.0, "modulation": "qam64", "bandwidth_mhz": 8
    });
    assert_valid(&t);
    assert_warning(&t, "streams[0].outputs[0].standard", "unavailable");
    let mut bad = t.clone();
    out(&mut bad)["bandwidth_mhz"] = json!(5);
    assert_error(&bad, "streams[0].outputs[0].bandwidth_mhz", "6, 7 or 8");
    let mut bad = t.clone();
    out(&mut bad)["modulation"] = json!("qam256");
    assert_error(&bad, "streams[0].outputs[0].modulation", "DVB-T needs");
    let mut bad = t.clone();
    out(&mut bad)["symbol_rate_kbd"] = json!(6900);
    assert_error(&bad, "streams[0].outputs[0].symbol_rate_kbd", "DVB-C");

    // Drivers that are not implemented warn.
    let mut warn = c.clone();
    out(&mut warn)["backend"] = json!("hides");
    assert_warning(&warn, "streams[0].outputs[0].backend", "not implemented");

    // Unknown fields are refused.
    let mut bad = c.clone();
    out(&mut bad)["symbol_rate"] = json!(6900);
    assert!(gammity_config::parse_value(&bad).is_err());
}

#[test]
fn subtitles_forms_and_rules() {
    use gammity_config::model::{Output, SubtitleFormat, SubtitleMode, SubtitleTracks};
    let with = |subs: Value, kind: &str| {
        let mut c = base();
        stream(&mut c, 0)["outputs"] = json!([{ "id": "o", "type": kind, "subtitles": subs }]);
        c
    };
    for (subs, kind) in [
        (json!("auto"), "hls"),
        (json!("off"), "dash"),
        (
            json!([{ "source": "teletext", "page": 888, "language": "nld" },
                   { "source": "cea608", "channel": 1 }]),
            "hls",
        ),
        (
            json!({ "tracks": [{ "source": "cea608", "channel": 2, "language": "eng" }],
                    "formats": ["webvtt"] }),
            "dash",
        ),
        (json!({ "tracks": "auto" }), "hls"),
    ] {
        assert_valid(&with(subs, kind));
    }
    // The long form keeps its defaults when parsed.
    let c = gammity_config::parse_value(&with(json!({ "tracks": "off" }), "hls")).unwrap();
    let Output::Hls(o) = &c.streams[0].outputs[0] else {
        panic!("not hls")
    };
    assert_eq!(
        o.subtitles.tracks(),
        SubtitleTracks::Mode(SubtitleMode::Off)
    );
    assert_eq!(o.subtitles.formats(), [SubtitleFormat::Webvtt]);
    assert!(o.subtitles.is_off());

    assert_error(
        &with(json!([{ "source": "teletext", "page": 950 }]), "hls"),
        "streams[0].outputs[0].subtitles[0].page",
        "100 to 899",
    );
    assert_error(
        &with(json!([{ "source": "cea608", "channel": 5 }]), "hls"),
        "streams[0].outputs[0].subtitles[0].channel",
        "1 to 4",
    );
    assert_error(
        &with(
            json!({ "tracks": [{ "source": "cea608", "channel": 1, "language": "NL" }] }),
            "dash",
        ),
        "streams[0].outputs[0].subtitles.tracks[0].language",
        "ISO 639-2",
    );
    assert_error(
        &with(
            json!([{ "source": "teletext", "page": 888 }, { "source": "teletext", "page": 888 }]),
            "hls",
        ),
        "streams[0].outputs[0].subtitles[1]",
        "twice",
    );
}

#[test]
fn subtitle_formats_rules() {
    use gammity_config::model::{Output, SubtitleFormat};
    let with = |formats: Value, kind: &str| {
        let mut c = base();
        stream(&mut c, 0)["outputs"] = json!([{
            "id": "o", "type": kind,
            "subtitles": { "tracks": "auto", "formats": formats }
        }]);
        c
    };
    let path = "streams[0].outputs[0].subtitles";
    // Every format on DASH, srt on HLS: no error and no warning about subtitles.
    for (formats, kind) in [
        (json!(["webvtt", "ttml", "srt"]), "dash"),
        (json!(["ttml"]), "dash"),
        (json!(["srt"]), "dash"),
        (json!(["webvtt", "srt"]), "hls"),
    ] {
        let c = with(formats, kind);
        assert_valid(&c);
        assert!(
            warnings(&c).iter().all(|i| !i.path.starts_with(path)),
            "{c}"
        );
    }
    let c = gammity_config::parse_value(&with(json!(["ttml", "srt"]), "dash")).unwrap();
    let Output::Dash(o) = &c.streams[0].outputs[0] else {
        panic!("not dash")
    };
    assert_eq!(
        o.subtitles.formats(),
        [SubtitleFormat::Ttml, SubtitleFormat::Srt]
    );

    // Duplicates are an error, on both kinds of output.
    for kind in ["hls", "dash"] {
        assert_error(
            &with(json!(["srt", "webvtt", "srt"]), kind),
            &format!("{path}.formats[2]"),
            "twice",
        );
    }
    // HLS has no TTML rendition: accepted, with a warning.
    let hls = with(json!(["webvtt", "ttml"]), "hls");
    assert_valid(&hls);
    assert_warning(&hls, &format!("{path}.formats"), "ttml is ignored by HLS");
    // An unknown format is refused when parsing.
    assert!(gammity_config::parse_value(&with(json!(["ttml2"]), "dash")).is_err());
}

#[test]
fn dvb_tracks_inserts_and_ocr_settings() {
    use gammity_config::model::{Output, SubtitleInsert};
    let with = |output: Value| {
        let mut c = base();
        stream(&mut c, 0)["outputs"] = json!([output]);
        c
    };
    // A DVB track read with OCR; settings.subtitles.
    let mut c = with(json!({ "id": "o", "type": "hls", "subtitles": [{ "source": "dvb" }] }));
    c["settings"] = json!({ "subtitles": { "ocr": true, "ocr_threads": 2 } });
    assert_valid(&c);
    let parsed = gammity_config::parse_value(&c).unwrap();
    assert!(parsed.settings.subtitles.ocr);
    assert_eq!(parsed.settings.subtitles.ocr_threads, 2);
    assert_eq!(
        gammity_config::parse_value(&base())
            .unwrap()
            .settings
            .subtitles
            .ocr_threads,
        1
    );
    assert_error(
        &with(
            json!({ "id": "o", "type": "dash", "subtitles": [{ "source": "dvb", "ocr": false }] }),
        ),
        "streams[0].outputs[0].subtitles[0].ocr",
        "must be true",
    );
    assert_error(
        &with(json!({ "id": "o", "type": "hls", "subtitles": [{ "source": "dvb", "pid": 8191 }] })),
        "streams[0].outputs[0].subtitles[0].pid",
        "32 to 8190",
    );

    // Inserts on TS outputs.
    let udp = |insert: Value| {
        with(
            json!({ "id": "o", "type": "udp", "address": "127.0.0.1", "port": 1234,
                     "subtitles": { "insert": insert } }),
        )
    };
    let ok = udp(json!([
        { "as": "teletext", "from": { "source": "dvb" } },
        { "as": "dvb", "from": { "source": "teletext", "page": 888 }, "language": "nld", "pid": 1280 }
    ]));
    assert_valid(&ok);
    let parsed = gammity_config::parse_value(&ok).unwrap();
    let Output::Udp(o) = &parsed.streams[0].outputs[0] else {
        panic!("not udp")
    };
    assert!(matches!(
        o.subtitles.insert[0],
        SubtitleInsert::Teletext { page: 888, .. }
    ));
    let path = "streams[0].outputs[0].subtitles.insert";
    assert_error(
        &udp(json!([{ "as": "teletext", "from": { "source": "teletext", "page": 888 } }])),
        &format!("{path}[0].from"),
        "teletext already",
    );
    assert_error(
        &udp(json!([{ "as": "dvb", "from": { "source": "dvb" } }])),
        &format!("{path}[0].from"),
        "DVB subtitles already",
    );
    assert_error(
        &udp(
            json!([{ "as": "teletext", "page": 950, "from": { "source": "cea608", "channel": 1 } }]),
        ),
        &format!("{path}[0].page"),
        "100 to 899",
    );
    assert_error(
        &udp(json!([
            { "as": "teletext", "from": { "source": "cea608", "channel": 1 }, "pid": 1280 },
            { "as": "dvb", "from": { "source": "cea608", "channel": 1 }, "pid": 1280 }
        ])),
        &format!("{path}[1].pid"),
        "used twice",
    );
    assert_valid(&with(json!({ "id": "o", "type": "http_ts",
        "subtitles": { "insert": [{ "as": "dvb", "from": { "source": "cea608", "channel": 1 } }] } })));
    // HLS with TS segments can carry inserts; fMP4 and DASH cannot.
    let insert = json!([{ "as": "teletext", "from": { "source": "dvb" } }]);
    assert_valid(&with(json!({ "id": "o", "type": "hls",
        "subtitles": { "tracks": "auto", "insert": insert } })));
    assert_error(
        &with(json!({ "id": "o", "type": "hls", "container": "fmp4",
            "subtitles": { "tracks": "auto", "insert": insert } })),
        path,
        "cannot carry",
    );
    assert_error(
        &with(
            json!({ "id": "o", "type": "dash", "subtitles": { "tracks": "auto", "insert": insert } }),
        ),
        path,
        "cannot carry",
    );
    // An unknown `as` is refused when parsing.
    assert!(
        gammity_config::parse_value(&udp(
            json!([{ "as": "cea608", "from": { "source": "dvb" } }])
        ))
        .is_err()
    );
}

fn rtmp_config(input: Value) -> Value {
    let mut c = base();
    c["rtmp"] = json!({ "listeners": [{ "bind": "127.0.0.1:19350" }] });
    c["streams"][0]["inputs"] = json!([input]);
    c
}

#[test]
fn rtmp_listener_inputs_need_the_rtmp_server() {
    let mut c = rtmp_config(json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k1" }));
    assert_valid(&c);
    c["rtmp"] = json!({});
    assert_error(&c, "streams[0].inputs[0].mode", "rtmp.listeners");
}

#[test]
fn short_rtmp_stream_keys_get_a_warning() {
    let c = rtmp_config(json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k1" }));
    assert_warning(&c, "streams[0].inputs[0].key", "shorter than 16");
    let c = rtmp_config(
        json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "a-long-random-key-0123" }),
    );
    assert!(
        warnings(&c)
            .iter()
            .all(|w| w.path != "streams[0].inputs[0].key"),
        "{:?}",
        warnings(&c)
    );
}

#[test]
fn rtmp_listener_inputs_need_a_key_or_a_restricting_policy() {
    let open = json!({ "type": "rtmp", "id": "r", "mode": "listener" });
    let c = rtmp_config(open.clone());
    assert_error(&c, "streams[0].inputs[0].key", "anybody could publish");
    // A non-empty allow list or a backend restricts publishers.
    let mut allowed = open.clone();
    allowed["publish"] = json!({ "allow": ["10.0.0.0/8"] });
    assert_valid(&rtmp_config(allowed));
    let mut c = rtmp_config(open.clone());
    c["auth"] = json!({ "publish": { "allow": ["192.0.2.0/24"] } });
    assert_valid(&c);
    let mut c = rtmp_config(open.clone());
    c["auth"] = json!({ "backends": [{ "type": "static", "id": "b", "tokens": [{ "token": "t" }] }],
                        "publish": { "backend": "b" } });
    assert_valid(&c);
    // `require` is not enforced for publishers, so it does not count.
    let mut required = open;
    required["publish"] = json!({ "require": "user" });
    let c = rtmp_config(required);
    assert_error(&c, "streams[0].inputs[0].key", "anybody could publish");
    assert_warning(&c, "streams[0].inputs[0].publish.require", "not enforced");
}

#[test]
fn rtmp_publish_names_are_unique_and_well_formed() {
    let mut c = rtmp_config(json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k" }));
    let mut second = c["streams"][0].clone();
    second["id"] = json!("other");
    second["inputs"][0]["name"] = json!("s1");
    c["streams"].as_array_mut().unwrap().push(second);
    let first_id = c["streams"][0]["id"].as_str().unwrap().to_owned();
    c["streams"][1]["inputs"][0]["name"] = json!(first_id);
    assert_error(
        &c,
        "streams[1].inputs[0].name",
        "already used by streams[0].inputs[0]",
    );
    c["streams"][1]["inputs"][0]["name"] = json!("bad/name");
    assert_error(&c, "streams[1].inputs[0].name", "publish name");
}

#[test]
fn rtmp_caller_inputs_need_a_url_with_a_stream_and_no_listener_settings() {
    let url = "rtmp://origin.example.com/live/main?key=k";
    // A caller does not use the RTMP server.
    let mut c = base();
    c["streams"][0]["inputs"] =
        json!([{ "type": "rtmp", "id": "r", "mode": "caller", "url": url }]);
    assert_valid(&c);
    for (bad, what) in [
        ("http://origin/live/main", "rtmp://"),
        ("rtmp://origin/live", "no stream name"),
        ("rtmp://origin", "no application"),
        ("rtmp://u:p@origin/live/main", "user info"),
        ("rtmp://origin:0/live/main", "invalid port"),
    ] {
        let mut c = base();
        c["streams"][0]["inputs"] =
            json!([{ "type": "rtmp", "id": "r", "mode": "caller", "url": bad }]);
        assert_error(&c, "streams[0].inputs[0].url", what);
    }
    let mut c = base();
    c["streams"][0]["inputs"] = json!([{ "type": "rtmp", "id": "r", "mode": "caller" }]);
    assert_error(&c, "streams[0].inputs[0].url", "required");
    let mut c = base();
    c["streams"][0]["inputs"] = json!([{ "type": "rtmp", "id": "r", "mode": "caller", "url": url,
                                         "name": "n", "key": "k" }]);
    assert_error(&c, "streams[0].inputs[0].name", "listener mode");
    assert_error(&c, "streams[0].inputs[0].key", "listener mode");
    // A url on a listener input is a mistake too.
    let c = rtmp_config(
        json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k",
                                "url": url }),
    );
    assert_error(&c, "streams[0].inputs[0].url", "caller mode");
}

fn rtmp_output_config(output: Value) -> Value {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([output]);
    c
}

#[test]
fn rtmp_outputs_need_a_url_and_a_stream_key() {
    let ok = json!({ "type": "rtmp", "id": "yt", "url": "rtmp://a.rtmp.youtube.com/live2",
                     "key": "abcd-1234" });
    assert_valid(&rtmp_output_config(ok.clone()));
    // The stream name in the url instead of a key.
    let named = rtmp_output_config(
        json!({ "type": "rtmp", "id": "yt", "url": "rtmps://live.example.com/app/name?k=1" }),
    );
    assert_valid(&named);
    // ... but that stream name shows in the config API.
    assert_warning(&named, "streams[0].outputs[0].url", "put the stream key");
    // Both are two stream names; neither is none.
    let mut both = ok.clone();
    both["url"] = json!("rtmp://h/live2/name");
    assert_error(
        &rtmp_output_config(both),
        "streams[0].outputs[0].url",
        "key",
    );
    assert_error(
        &rtmp_output_config(json!({ "type": "rtmp", "id": "yt", "url": "rtmp://h/live2" })),
        "streams[0].outputs[0].key",
        "required",
    );
    let mut bad = ok.clone();
    bad["url"] = json!("srt://h:1/x");
    assert_error(
        &rtmp_output_config(bad),
        "streams[0].outputs[0].url",
        "rtmp://",
    );
    let mut bad = ok.clone();
    bad["reconnect_s"] = json!(0);
    assert_error(
        &rtmp_output_config(bad),
        "streams[0].outputs[0].reconnect_s",
        "at least 1",
    );
    // It pushes data, which an on-demand stream does not do.
    let mut c = rtmp_output_config(ok);
    c["streams"][0]["on_demand"] = json!({});
    assert_error(&c, "streams[0].outputs[0]", "on_demand");
}

#[test]
fn rtmp_server_settings_are_checked() {
    let mut c = rtmp_config(json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k" }));
    c["rtmp"]["app"] = json!("li/ve");
    c["rtmp"]["max_connections"] = json!(0);
    c["rtmp"]["listeners"] = json!([
        { "bind": "127.0.0.1:19350" },
        { "bind": "0.0.0.0:19350" },
        { "bind": "127.0.0.1:0", "tls": { "cert": "", "key": "/k.pem" } }
    ]);
    assert_error(&c, "rtmp.app", "letters");
    assert_error(&c, "rtmp.max_connections", "at least 1");
    assert_error(
        &c,
        "rtmp.listeners[1].bind",
        "conflicts with rtmp.listeners[0]",
    );
    assert_error(&c, "rtmp.listeners[2].bind", "port 0");
    assert_error(&c, "rtmp.listeners[2].tls.cert", "must not be empty");
    let http_bind = base()["http"]["listeners"][0]["bind"].clone();
    let mut c = rtmp_config(json!({ "type": "rtmp", "id": "r", "mode": "listener", "key": "k" }));
    c["rtmp"]["listeners"] = json!([{ "bind": http_bind }]);
    assert_error(
        &c,
        "rtmp.listeners[0].bind",
        "conflicts with http.listeners[0]",
    );
}

#[test]
fn hls_encryption_warns_without_an_https_play_listener() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "type": "hls", "id": "h", "encryption": { "method": "aes-128", "rotate_s": 10 } }
    ]);
    assert_valid(&c);
    assert_warning(&c, "streams[0].outputs[0].encryption", "HTTPS");
    // An HTTPS listener with the play role silences it.
    c["http"]["listeners"] = json!([
        { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
        { "bind": "127.0.0.1:8443", "roles": ["play"],
          "tls": { "cert": "/etc/ssl/a.pem", "key": "/etc/ssl/a.key" } }
    ]);
    assert!(
        !warnings(&c)
            .iter()
            .any(|w| w.path == "streams[0].outputs[0].encryption"),
        "{}",
        support::render(&warnings(&c))
    );
    // 0 (one key) is allowed.
    c["streams"][0]["outputs"][0]["encryption"] = json!({ "method": "aes-128", "rotate_s": 0 });
    assert_valid(&c);
}

#[test]
fn hls_encryption_method_must_be_known() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "type": "hls", "id": "h", "encryption": { "method": "sample-aes" } }
    ]);
    assert!(gammity_config::parse_value(&c).is_err());
    c["streams"][0]["outputs"][0]["encryption"] = json!({ "method": "aes-128" });
    let parsed = gammity_config::parse_value(&c).unwrap();
    let gammity_config::model::Output::Hls(o) = &parsed.streams[0].outputs[0] else {
        panic!("hls output");
    };
    assert_eq!(o.encryption.as_ref().unwrap().rotate_s, 3600, "default");
}

#[test]
fn hls_low_latency_part_length_and_combinations() {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "type": "hls", "id": "h", "segment_s": 2, "low_latency": {} }
    ]);
    assert_valid(&c);
    let parsed = gammity_config::parse_value(&c).unwrap();
    let gammity_config::model::Output::Hls(o) = &parsed.streams[0].outputs[0] else {
        panic!("hls output");
    };
    assert_eq!(o.low_latency.as_ref().unwrap().part_ms, 500, "default");
    // The range.
    c["streams"][0]["outputs"][0]["segment_s"] = json!(6);
    for bad in [0, 199, 2001] {
        c["streams"][0]["outputs"][0]["low_latency"] = json!({ "part_ms": bad });
        assert_error(
            &c,
            "streams[0].outputs[0].low_latency.part_ms",
            "between 200 and 2000",
        );
    }
    // At most half a segment: 2 s segments allow 1000 ms parts, not 1001.
    c["streams"][0]["outputs"][0]["segment_s"] = json!(2);
    c["streams"][0]["outputs"][0]["low_latency"] = json!({ "part_ms": 1000 });
    assert_valid(&c);
    c["streams"][0]["outputs"][0]["low_latency"] = json!({ "part_ms": 1001 });
    assert_error(
        &c,
        "streams[0].outputs[0].low_latency.part_ms",
        "half of segment_s",
    );
    // Not with encryption.
    c["streams"][0]["outputs"][0]["low_latency"] = json!({ "part_ms": 500 });
    c["streams"][0]["outputs"][0]["encryption"] = json!({ "method": "aes-128" });
    assert_error(&c, "streams[0].outputs[0].low_latency", "encryption");
    c["streams"][0]["outputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("encryption");
    // Both containers have parts.
    c["streams"][0]["outputs"][0]["container"] = json!("fmp4");
    assert_valid(&c);
    c["streams"][0]["outputs"][0]["container"] = json!("ts");
    assert_valid(&c);
    // Unknown fields are refused.
    c["streams"][0]["outputs"][0]["container"] = json!("ts");
    c["streams"][0]["outputs"][0]["low_latency"] = json!({ "part_ms": 500, "parts": 3 });
    assert!(gammity_config::parse_value(&c).is_err());
}

#[test]
fn icecast_outputs_have_a_default_path_and_a_checked_language() {
    let mut c = base();
    stream(&mut c, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "radio", "type": "icecast", "language": "nld", "genre": "Talk" }));
    assert_valid(&c);

    // The default path is /radio/<stream id>: a second one collides.
    let mut dup = c.clone();
    stream(&mut dup, 0)["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "radio2", "type": "icecast" }));
    assert_error(&dup, "streams[0].outputs[2].path", "/radio/a");

    for bad in ["NL", "nl", "dutch", "n1d"] {
        let mut c = c.clone();
        stream(&mut c, 0)["outputs"][1]["language"] = json!(bad);
        assert_error(&c, "streams[0].outputs[1].language", "ISO 639-2");
    }
    let mut c2 = c.clone();
    stream(&mut c2, 0)["outputs"][1]["name"] = json!("two\nlines");
    assert_error(&c2, "streams[0].outputs[1].name", "single line");
    let mut c3 = c.clone();
    stream(&mut c3, 0)["outputs"][1]["max_clients"] = json!(0);
    assert_error(&c3, "streams[0].outputs[1].max_clients", "at least 1");
    let mut c4 = c;
    stream(&mut c4, 0)["outputs"][1]["bogus"] = json!(1);
    assert!(gammity_config::parse_value(&c4).is_err());
}

// ---- HTTP push (task 16.7) ----

fn push_config(output: Value) -> Value {
    let mut c = base();
    c["streams"][0]["outputs"] = json!([output]);
    c
}

#[test]
fn hls_and_dash_push_defaults_and_roundtrip() {
    let c = push_config(json!({
        "type": "hls", "id": "h",
        "push": { "url": "https://origin.example.net/live/a" }
    }));
    assert_valid(&c);
    let parsed = gammity_config::parse_value(&c).unwrap();
    let gammity_config::model::Output::Hls(o) = &parsed.streams[0].outputs[0] else {
        panic!("hls output");
    };
    let push = o.push.as_ref().unwrap();
    assert_eq!(push.method, gammity_config::model::PushMethod::Put);
    assert_eq!((push.timeout_s, push.retries, push.queue), (10, 3, 64));
    assert!(!push.delete_old && push.auth.is_none());
    // Defaults are not written back.
    let written = serde_json::to_value(&parsed).unwrap();
    assert_eq!(
        written["streams"][0]["outputs"][0]["push"],
        json!({ "url": "https://origin.example.net/live/a" })
    );
    let c = push_config(json!({
        "type": "dash", "id": "d",
        "push": { "url": "https://origin.example.net/dash", "method": "POST", "delete_old": true }
    }));
    assert_valid(&c);
}

#[test]
fn push_url_must_be_http_and_plain_http_gets_a_warning() {
    let mut c = push_config(json!({
        "type": "hls", "id": "h", "push": { "url": "ftp://x/y" }
    }));
    assert_error(&c, "streams[0].outputs[0].push.url", "http");
    c["streams"][0]["outputs"][0]["push"]["url"] = json!("http://origin.example.net/");
    assert_valid(&c);
    assert_warning(&c, "streams[0].outputs[0].push.url", "not encrypted");
    c["streams"][0]["outputs"][0]["push"]["url"] = json!("https://user:pw@origin.example.net/");
    assert_warning(
        &c,
        "streams[0].outputs[0].push.url",
        "credentials in the URL",
    );
}

#[test]
fn push_limits_and_headers_are_checked() {
    let mut c = push_config(json!({
        "type": "hls", "id": "h",
        "push": { "url": "https://o.example.net/", "timeout_s": 0, "queue": 0, "retries": 99,
                  "headers": { "Host": "x", "Authorization": "y", "bad name": "z" } }
    }));
    c["streams"][0]["outputs"][0]["push"]["auth"] = json!({ "type": "bearer", "token": "t" });
    for (path, needle) in [
        ("streams[0].outputs[0].push.timeout_s", "at least 1"),
        ("streams[0].outputs[0].push.queue", "between 1"),
        ("streams[0].outputs[0].push.retries", "between 0"),
        ("streams[0].outputs[0].push.headers.Host", "set by gammity"),
        (
            "streams[0].outputs[0].push.headers.Authorization",
            "set by `auth`",
        ),
        (
            "streams[0].outputs[0].push.headers.bad name",
            "valid header name",
        ),
    ] {
        assert_error(&c, path, needle);
    }
}

#[test]
fn push_auth_variants_are_validated() {
    let mut c = push_config(json!({
        "type": "dash", "id": "d",
        "push": { "url": "https://o.example.net/", "auth": {
            "type": "sigv4", "region": "eu west", "access_key": "AK",
            "secret_key": "${env:GAMMITY_PUSH_VALIDATION_UNSET}"
        } }
    }));
    assert_error(&c, "streams[0].outputs[0].push.auth.region", "region");
    assert_warning(
        &c,
        "streams[0].outputs[0].push.auth.secret_key",
        "GAMMITY_PUSH_VALIDATION_UNSET",
    );
    c["streams"][0]["outputs"][0]["push"]["auth"] = json!({
        "type": "sigv4", "region": "eu-west-1", "access_key": "AK", "secret_key": "SK"
    });
    assert_valid(&c);
    c["streams"][0]["outputs"][0]["push"]["auth"] =
        json!({ "type": "basic", "username": "a:b", "password": "p" });
    assert_error(&c, "streams[0].outputs[0].push.auth.username", "colon");
    // Unknown keys are refused, as everywhere.
    c["streams"][0]["outputs"][0]["push"]["auth"] = json!({ "type": "basic", "user": "a" });
    assert!(gammity_config::parse_value(&c).is_err());
}

#[test]
fn http_push_output_is_validated_and_cannot_be_on_demand() {
    let c = push_config(json!({
        "type": "http_push", "id": "p", "url": "https://ingest.example.net/in"
    }));
    assert_valid(&c);
    let parsed = gammity_config::parse_value(&c).unwrap();
    let gammity_config::model::Output::HttpPush(o) = &parsed.streams[0].outputs[0] else {
        panic!("http_push output");
    };
    assert_eq!(o.method, gammity_config::model::PushMethod::Post);
    assert_eq!((o.timeout_s, o.reconnect_s), (10, 5));
    let mut bad = c.clone();
    bad["streams"][0]["outputs"][0]["url"] = json!("srt://x");
    assert_error(&bad, "streams[0].outputs[0].url", "http");
    bad["streams"][0]["outputs"][0]["url"] = json!("https://x/");
    bad["streams"][0]["outputs"][0]["reconnect_s"] = json!(0);
    assert_error(&bad, "streams[0].outputs[0].reconnect_s", "at least 1");
    // A stream that runs on demand cannot have outputs that push.
    let mut c = c;
    c["streams"][0]["on_demand"] = json!({ "idle_timeout_s": 30 });
    assert_error(&c, "streams[0].outputs[0]", "on_demand");
    let mut c = push_config(json!({
        "type": "hls", "id": "h", "push": { "url": "https://o.example.net/" }
    }));
    c["streams"][0]["on_demand"] = json!({ "idle_timeout_s": 30 });
    assert_error(&c, "streams[0].outputs[0]", "hls push");
}

#[test]
fn push_credentials_are_redacted() {
    let c = push_config(json!({
        "type": "hls", "id": "h",
        "push": {
            "url": "https://u:pw@o.example.net/live?sig=abc",
            "headers": { "X-Key": "k" },
            "auth": { "type": "sigv4", "region": "r", "access_key": "AKIDEXAMPLE",
                       "secret_key": "SECRETEXAMPLE", "session_token": "TOKENEXAMPLE" }
        }
    }));
    let mut shown = c;
    gammity_config::redact::redact(&mut shown);
    let text = shown.to_string();
    for secret in [
        "u:pw",
        "sig=abc",
        "\"k\"",
        "AKIDEXAMPLE",
        "SECRETEXAMPLE",
        "TOKENEXAMPLE",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    // The basic password and bearer token are redacted too; the user name is not.
    let mut c = push_config(json!({
        "type": "http_push", "id": "p", "url": "https://o.example.net/",
        "auth": { "type": "basic", "username": "me", "password": "PASSWORDEXAMPLE" }
    }));
    gammity_config::redact::redact(&mut c);
    assert!(!c.to_string().contains("PASSWORDEXAMPLE"));
    assert!(c.to_string().contains("\"me\""));
}

fn rtmp_play_config(output: Value) -> Value {
    let mut c = base();
    c["rtmp"] = json!({ "listeners": [{ "bind": "127.0.0.1:19350" }] });
    c["streams"][0]["outputs"] = json!([output]);
    c
}

#[test]
fn rtmp_listener_outputs_need_the_rtmp_server_and_no_push_fields() {
    let ok = json!({ "type": "rtmp", "id": "play", "mode": "listener",
                     "ad_markers": "cue_point", "max_clients": 10 });
    let mut c = rtmp_play_config(ok.clone());
    assert_valid(&c);
    c["rtmp"] = json!({});
    assert_error(&c, "streams[0].outputs[0].mode", "rtmp.listeners");
    for (field, value) in [
        ("url", json!("rtmp://h/live")),
        ("key", json!("abcdefgh")),
        ("reconnect_s", json!(7)),
    ] {
        let mut bad = ok.clone();
        bad[field] = value;
        assert_error(
            &rtmp_play_config(bad),
            &format!("streams[0].outputs[0].{field}"),
            "push mode",
        );
    }
    // An allow list is enforced for players; `user` cannot be met (no login over RTMP).
    let mut allowed = ok.clone();
    allowed["play"] = json!({ "allow": ["10.0.0.0/8", "192.0.2.1-192.0.2.9"] });
    assert_valid(&rtmp_play_config(allowed));
    let mut user = ok.clone();
    user["play"] = json!({ "require": "user" });
    assert_error(
        &rtmp_play_config(user),
        "streams[0].outputs[0].play.require",
        "no login",
    );
    // It waits for clients, so an on-demand stream may have it.
    let mut c = rtmp_play_config(ok.clone());
    c["streams"][0]["on_demand"] = json!({});
    assert_valid(&c);
    let mut bad = ok;
    bad["max_clients"] = json!(0);
    assert_error(
        &rtmp_play_config(bad),
        "streams[0].outputs[0].max_clients",
        "at least 1",
    );
}

#[test]
fn rtmp_push_outputs_refuse_listener_fields() {
    for (field, value) in [
        ("name", json!("x")),
        ("max_clients", json!(3)),
        ("play", json!({ "require": "user" })),
    ] {
        let mut o = json!({ "type": "rtmp", "id": "yt", "url": "rtmp://h/live2", "key": "abcd" });
        o[field] = value;
        assert_error(
            &rtmp_output_config(o),
            &format!("streams[0].outputs[0].{field}"),
            "listener mode",
        );
    }
}

#[test]
fn rtmp_play_names_are_unique_and_well_formed() {
    let mut c = rtmp_play_config(json!({ "type": "rtmp", "id": "play", "mode": "listener" }));
    let mut second = c["streams"][0].clone();
    second["id"] = json!("other");
    c["streams"].as_array_mut().unwrap().push(second);
    // The default name is the stream id.
    assert_valid(&c);
    let first_id = c["streams"][0]["id"].as_str().unwrap().to_owned();
    c["streams"][1]["outputs"][0]["name"] = json!(first_id);
    assert_error(
        &c,
        "streams[1].outputs[0].name",
        "already used by streams[0].outputs[0]",
    );
    c["streams"][1]["outputs"][0]["name"] = json!("bad/name");
    assert_error(&c, "streams[1].outputs[0].name", "play name");
    // Play names and publish names are separate namespaces.
    let mut c = rtmp_play_config(json!({ "type": "rtmp", "id": "play", "mode": "listener" }));
    c["streams"][0]["inputs"] =
        json!([{ "type": "rtmp", "id": "r", "mode": "listener", "key": "a-long-random-key-0123" }]);
    assert_valid(&c);
}

#[test]
fn stable_mode_is_checked() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([
        { "id": "a", "type": "hls", "url": "http://cdn-a.test/live.m3u8",
          "mirrors": ["http://cdn-b.test/live.m3u8"],
          "stable": { "delay_s": 20, "redundant": ["b"] } },
        { "id": "b", "type": "hls", "url": "http://cdn-c.test/live.m3u8", "enabled": false },
        { "id": "f", "type": "file", "path": "/x.ts" }
    ]);
    assert_valid(&c);

    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["stable"]["delay_s"] = json!(5);
    assert_error(&bad, "streams[0].inputs[0].stable.delay_s", "");
    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["stable"]["max_delay_s"] = json!(20);
    assert_error(
        &bad,
        "streams[0].inputs[0].stable.max_delay_s",
        "larger than delay_s",
    );
    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["stable"]["redundant"] = json!(["a"]);
    assert_error(&bad, "streams[0].inputs[0].stable.redundant[0]", "itself");
    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["stable"]["redundant"] = json!(["nope"]);
    assert_error(&bad, "streams[0].inputs[0].stable.redundant[0]", "no input");
    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["stable"]["redundant"] = json!(["f"]);
    assert_error(
        &bad,
        "streams[0].inputs[0].stable.redundant[0]",
        "can be merged",
    );
    let mut bad = c.clone();
    bad["streams"][0]["inputs"][0]["mirrors"] = json!(["ftp://x"]);
    assert_error(&bad, "streams[0].inputs[0].mirrors[0]", "");
    let mut udp = c.clone();
    udp["streams"][0]["inputs"][1] =
        json!({ "id": "b", "type": "udp", "address": "239.255.0.1", "port": 1234 });
    assert_warning(
        &udp,
        "streams[0].inputs[0].stable.redundant[0]",
        "bound twice",
    );
    udp["streams"][0]["inputs"][1]["enabled"] = json!(false);
    assert!(warnings(&udp).is_empty());
}

#[test]
fn rtsp_outputs_need_the_server_and_unique_path_names() {
    let mut c = base();
    stream(&mut c, 0)["outputs"] = json!([{ "type": "rtsp", "id": "r" }]);
    assert_error(&c, "streams[0].outputs[0].type", "rtsp.listeners");
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:8554" }] });
    assert_valid(&c);
    stream(&mut c, 0)["outputs"] = json!([
        { "type": "rtsp", "id": "a", "name": "tv" },
        { "type": "rtsp", "id": "b", "name": "tv" }
    ]);
    assert_error(&c, "streams[0].outputs[1].name", "already used");
    stream(&mut c, 0)["outputs"] = json!([{ "type": "rtsp", "id": "a", "name": "a/b" }]);
    assert_error(&c, "streams[0].outputs[0].name", "letters, digits");
    stream(&mut c, 0)["outputs"] =
        json!([{ "type": "rtsp", "id": "a", "play": { "require": "user" } }]);
    assert_error(
        &c,
        "streams[0].outputs[0].play.require",
        "no dashboard login",
    );
}

#[test]
fn the_rtsp_server_settings_are_checked() {
    let mut c = base();
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:8554" }],
                        "udp_port_min": 30000, "udp_port_max": 30001 });
    assert_error(&c, "rtsp.udp_port_max", "at least 4 ports");
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:8554" }], "session_timeout_s": 5 });
    assert_error(&c, "rtsp.session_timeout_s", "10 to 3600");
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:8554" }, { "bind": "0.0.0.0:8554" }] });
    assert_error(
        &c,
        "rtsp.listeners[1].bind",
        "conflicts with rtsp.listeners[0]",
    );
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:1935" }] });
    c["rtmp"] = json!({ "listeners": [{ "bind": "127.0.0.1:1935" }] });
    assert_error(
        &c,
        "rtsp.listeners[0].bind",
        "conflicts with rtmp.listeners[0]",
    );
}

#[test]
fn fixed_channel_id_is_fine_for_a_single_service_export() {
    let mut c = base();
    let stream_id = c["streams"][0]["id"].as_str().unwrap().to_owned();
    let fixed = |services: Value| {
        json!({
            "sources": [{ "id": "eit", "type": "eit", "stream": stream_id, "services": services }],
            "exports": [{ "id": "e", "sources": ["eit"], "channel_id": "news", "http": true }]
        })
    };
    let no_placeholder_warning = |c: &Value| {
        !warnings(c)
            .iter()
            .any(|w| w.path == "epg.exports[0].channel_id" && w.message.contains("no placeholder"))
    };
    c["epg"] = fixed(json!([12]));
    assert_valid(&c);
    assert!(no_placeholder_warning(&c), "one service, one channel");
    c["epg"] = fixed(json!([12, 13]));
    assert_warning(&c, "epg.exports[0].channel_id", "no placeholder");
    c["epg"] = fixed(json!("all"));
    assert_warning(&c, "epg.exports[0].channel_id", "no placeholder");
}

fn with_webrtc(webrtc: Value) -> Value {
    let mut c = base();
    c["webrtc"] = webrtc;
    c["streams"][0]["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "type": "webrtc", "id": "rt" }));
    c
}

#[test]
fn webrtc_tcp_listen_must_not_take_another_listener() {
    assert_valid(&with_webrtc(json!({ "tcp_listen": "0.0.0.0:8189" })));
    assert_error(
        &with_webrtc(json!({ "tcp_listen": "0.0.0.0:0" })),
        "webrtc.tcp_listen",
        "port 0",
    );
    assert_error(
        &with_webrtc(json!({ "tcp_listen": "0.0.0.0:8000" })),
        "webrtc.tcp_listen",
        "already used by http.listeners[0]",
    );
}

#[test]
fn webrtc_ice_servers_need_valid_urls_and_credentials() {
    let ok = with_webrtc(json!({ "ice_servers": [
        { "urls": ["stun:stun.example.net:3478"] },
        { "urls": ["turn:turn.example.net:3478?transport=udp"], "secret": "s" },
        { "urls": ["turns:turn.example.net:443?transport=tcp"], "username": "u", "password": "p" },
    ] }));
    assert_valid(&ok);
    assert_error(
        &with_webrtc(
            json!({ "ice_servers": [{ "urls": ["http://turn.example.net"] , "secret": "s" }] }),
        ),
        "webrtc.ice_servers[0].urls[0]",
        "must be stun:",
    );
    assert_error(
        &with_webrtc(json!({ "ice_servers": [{ "urls": ["turn:turn.example.net"] }] })),
        "webrtc.ice_servers[0]",
        "needs credentials",
    );
    assert_error(
        &with_webrtc(
            json!({ "ice_servers": [{ "urls": ["turn:turn.example.net"], "username": "u" }] }),
        ),
        "webrtc.ice_servers[0]",
        "go together",
    );
    assert_error(
        &with_webrtc(
            json!({ "ice_servers": [{ "urls": ["turn:turn.example.net"], "username": "u", "password": "p", "secret": "s" }] }),
        ),
        "webrtc.ice_servers[0]",
        "not both",
    );
    assert_warning(
        &with_webrtc(
            json!({ "ice_servers": [{ "urls": ["stun:stun.example.net"], "secret": "s" }] }),
        ),
        "webrtc.ice_servers[0]",
        "only used for turn:",
    );
}
fn bonded(mode: &str, bonding: &str, paths: Value) -> Value {
    json!({ "id": "b", "type": "srt", "mode": mode, "bonding": bonding, "paths": paths })
}

#[test]
fn srt_bonding_with_two_paths_is_valid() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "broadcast",
        json!([
            { "host": "a.example", "port": 9000, "interface": "eth0" },
            { "host": "b.example", "port": 9000, "interface": "eth1" }
        ])
    )]);
    c["streams"][0]["outputs"] = json!([bonded(
        "listener",
        "backup",
        json!([{ "port": 9100 }, { "host": "10.0.0.1", "port": 9101 }])
    )]);
    assert_valid(&c);
}

#[test]
fn srt_bonding_needs_two_paths_and_paths_need_bonding() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "backup",
        json!([{ "host": "a.example", "port": 9000 }])
    )]);
    assert_error(&c, "streams[0].inputs[0].paths", "at least two paths");

    let mut input = srt_input(json!({}));
    input["paths"] = json!([{ "host": "a.example", "port": 9000 }]);
    c["streams"][0]["inputs"] = json!([input]);
    assert_error(&c, "streams[0].inputs[0].paths", "needs `bonding`");
}

#[test]
fn srt_bonding_paths_replace_host_and_port() {
    let mut c = base();
    let mut input = bonded(
        "caller",
        "broadcast",
        json!([{ "host": "a.example", "port": 9000 }, { "host": "b.example", "port": 9000 }]),
    );
    input["host"] = json!("x.example");
    input["port"] = json!(9000);
    c["streams"][0]["inputs"] = json!([input]);
    assert_error(&c, "streams[0].inputs[0].host", "move it into `paths`");
    assert_error(&c, "streams[0].inputs[0].port", "move it into `paths`");
}

#[test]
fn srt_bonding_checks_every_path() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "backup",
        json!([{ "port": 9000 }, { "host": "b.example", "port": 0, "weight": 40000 }])
    )]);
    assert_error(&c, "streams[0].inputs[0].paths[0].host", "required");
    assert_error(&c, "streams[0].inputs[0].paths[1].port", "port 0");
    assert_error(&c, "streams[0].inputs[0].paths[1].weight", "at most 32767");

    c["streams"][0]["inputs"] = json!([bonded(
        "listener",
        "broadcast",
        json!([{ "host": "not-an-ip", "port": 9000 }, { "port": 9000 }])
    )]);
    assert_error(&c, "streams[0].inputs[0].paths[0].host", "local IP address");
    assert_error(&c, "streams[0].inputs[0].paths[1].port", "already used");

    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "broadcast",
        json!([
            { "host": "a.example", "port": 9000, "interface": "eth1" },
            { "host": "a.example", "port": 9000, "interface": "eth1", "weight": 3 }
        ])
    )]);
    assert_error(&c, "streams[0].inputs[0].paths[1]", "same path");

    // One remote address over two interfaces is two paths.
    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "broadcast",
        json!([
            { "host": "a.example", "port": 9000, "interface": "eth0" },
            { "host": "a.example", "port": 9000, "interface": "eth1" }
        ])
    )]);
    assert_valid(&c);
}

#[test]
fn srt_bonding_weight_only_counts_for_backup_callers() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([bonded(
        "caller",
        "broadcast",
        json!([{ "host": "a.example", "port": 9000, "weight": 10 }, { "host": "b.example", "port": 9000 }])
    )]);
    assert_warning(
        &c,
        "streams[0].inputs[0].paths[0].weight",
        "only \"backup\"",
    );
}

#[test]
fn srt_bonding_is_not_possible_on_the_shared_port() {
    let mut c = base();
    let mut out = bonded(
        "listener",
        "broadcast",
        json!([{ "port": 9100 }, { "port": 9101 }]),
    );
    out["shared"] = json!(true);
    c["streams"][0]["outputs"] = json!([out]);
    assert_error(&c, "streams[0].outputs[0].bonding", "shared SRT port");
}
