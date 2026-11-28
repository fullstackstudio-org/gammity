//! DVB Simulcrypt in the config (task 8.10): `cas[]` and `scramble` on streams and multiplex
//! services; one test row per validation rule, the diff, the roundtrip and the example.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::PathBuf;

use gammity_config::model::{CasFail, EmmgProtocol, ScrambleAlgorithm, ScramblePids};
use gammity_config::{Section, SectionAction, StreamChange, diff, load_file, parse_value};
use serde_json::{Value, json};
use support::{assert_valid, base, errors, render, warnings};

fn cas(id: &str, port: u16) -> Value {
    json!({
        "id": id, "super_cas_id": "7f010000",
        "ecmg": { "host": "ecmg.example.net", "port": 4000, "channel_id": 1 },
        "emmg": { "listen": format!("127.0.0.1:{port}") }
    })
}

/// `base()` with two CA systems and stream `a` scrambled by `cas1`.
fn with_scramble() -> Value {
    let mut c = base();
    c["cas"] = json!([cas("cas1", 4001), cas("cas2", 4002)]);
    c["streams"][0]["outputs"] = json!([{ "id": "u", "type": "udp", "address": "239.1.2.3",
        "port": 5000 }]);
    c["streams"][0]["scramble"] = json!({ "cas": [{ "id": "cas1" }] });
    c
}

#[test]
fn a_simulcrypt_config_is_valid_and_has_defaults() {
    let mut c = with_scramble();
    c["streams"][0]["scramble"] = json!({
        "pids": "all", "emm": true,
        "cas": [
            { "id": "cas1", "ecm_pid": 1001, "access_criteria": "0102", "ecm_private_data": "aa" },
            { "id": "cas2" }
        ]
    });
    c["cas"][1]["emmg"]["pid"] = json!(1000);
    c["cas"][1]["emmg"]["allow"] = json!(["10.0.0.0/24"]);
    c["cas"][1]["emmg"]["protocol"] = json!("udp");
    assert_valid(&c);
    let parsed = parse_value(&c).unwrap();
    let k = &parsed.cas[0];
    assert_eq!(k.super_cas_id.value(), 0x7F01_0000);
    assert_eq!(k.super_cas_id.ca_system_id(), 0x7F01);
    assert!(k.enabled);
    assert_eq!(k.fail, CasFail::Closed);
    assert_eq!(
        (
            k.ecmg.first_stream_id,
            k.ecmg.cp_s,
            k.ecmg.protocol_version,
            k.ecmg.timeout_s
        ),
        (0, 10, 3, 5)
    );
    let m = k.emmg.as_ref().unwrap();
    assert_eq!(
        (m.protocol, m.max_kbps, m.pid),
        (EmmgProtocol::Tcp, 100, None)
    );
    assert_eq!(
        parsed.cas[1].emmg.as_ref().unwrap().protocol,
        EmmgProtocol::Udp
    );
    let s = parsed.streams[0].scramble.as_ref().unwrap();
    assert_eq!(s.algorithm, ScrambleAlgorithm::Csa);
    assert_eq!(s.pids, ScramblePids::All);
    assert_eq!(s.cas[0].ecm_pid, Some(1001));

    // Roundtrip: canonical JSON parses to the same config, defaults are omitted and the
    // super_cas_id is written in uppercase.
    let text = parsed.to_canonical_json();
    assert!(text.contains("\"super_cas_id\": \"7F010000\""));
    assert!(!text.contains("\"cp_s\""));
    let again = gammity_config::load_str(&text).unwrap().config;
    assert_eq!(again, parsed);
    let minimal = parse_value(&with_scramble()).unwrap();
    assert_eq!(
        minimal.streams[0].scramble.as_ref().unwrap().pids,
        ScramblePids::Av
    );
}

#[test]
fn bad_values_do_not_parse() {
    for (name, mutate) in [
        (
            "super_cas_id length",
            (|c: &mut Value| c["cas"][0]["super_cas_id"] = json!("7F01")) as fn(&mut Value),
        ),
        ("super_cas_id digits", |c| {
            c["cas"][0]["super_cas_id"] = json!("7F01000G")
        }),
        ("algorithm", |c| {
            c["streams"][0]["scramble"]["algorithm"] = json!("aes_cissa")
        }),
        ("unknown key", |c| c["cas"][0]["ecmg"]["nope"] = json!(1)),
        ("fail value", |c| c["cas"][0]["fail"] = json!("half")),
    ] {
        let mut c = with_scramble();
        mutate(&mut c);
        assert!(parse_value(&c).is_err(), "{name}");
    }
}

type Row = (&'static str, fn(&mut Value), &'static str, &'static str);

#[test]
fn validation_errors() {
    let rows: &[Row] = &[
        (
            "duplicate cas id",
            |c| c["cas"][1]["id"] = json!("cas1"),
            "cas[1].id",
            "also appears in cas[0]",
        ),
        (
            "bad cas id",
            |c| c["cas"][0]["id"] = json!("bad id"),
            "cas[0].id",
            "",
        ),
        (
            "empty ecmg host",
            |c| c["cas"][0]["ecmg"]["host"] = json!(" "),
            "cas[0].ecmg.host",
            "must not be empty",
        ),
        (
            "ecmg port 0",
            |c| c["cas"][0]["ecmg"]["port"] = json!(0),
            "cas[0].ecmg.port",
            "port 0",
        ),
        (
            "first_stream_id",
            |c| c["cas"][0]["ecmg"]["first_stream_id"] = json!(2),
            "cas[0].ecmg.first_stream_id",
            "between 0 and 1",
        ),
        (
            "cp_s too long",
            |c| c["cas"][0]["ecmg"]["cp_s"] = json!(3601),
            "cas[0].ecmg.cp_s",
            "between 1 and 3600",
        ),
        (
            "cp_s zero",
            |c| c["cas"][0]["ecmg"]["cp_s"] = json!(0),
            "cas[0].ecmg.cp_s",
            "between 1 and 3600",
        ),
        (
            "protocol version",
            |c| c["cas"][0]["ecmg"]["protocol_version"] = json!(4),
            "cas[0].ecmg.protocol_version",
            "between 2 and 3",
        ),
        (
            "timeout",
            |c| c["cas"][0]["ecmg"]["timeout_s"] = json!(0),
            "cas[0].ecmg.timeout_s",
            "at least 1",
        ),
        (
            "emmg listen without port",
            |c| c["cas"][0]["emmg"]["listen"] = json!("10.0.0.5"),
            "cas[0].emmg.listen",
            "address with a port",
        ),
        (
            "emmg on every interface without allow",
            |c| c["cas"][0]["emmg"]["listen"] = json!("0.0.0.0:4001"),
            "cas[0].emmg.allow",
            "allow list",
        ),
        (
            "emmg on every v6 interface without allow",
            |c| c["cas"][0]["emmg"]["listen"] = json!("[::]:4001"),
            "cas[0].emmg.allow",
            "allow list",
        ),
        (
            "same emmg listen twice",
            |c| c["cas"][1]["emmg"]["listen"] = json!("127.0.0.1:4001"),
            "cas[1].emmg.listen",
            "also the emmg.listen of cas[0]",
        ),
        (
            "emm pid range",
            |c| c["cas"][0]["emmg"]["pid"] = json!(8191),
            "cas[0].emmg.pid",
            "between 32 and 8190",
        ),
        (
            "emm private data",
            |c| c["cas"][0]["emmg"]["private_data"] = json!("abc"),
            "cas[0].emmg.private_data",
            "hex digits",
        ),
        (
            "emm max_kbps",
            |c| c["cas"][0]["emmg"]["max_kbps"] = json!(0),
            "cas[0].emmg.max_kbps",
            "at least 1",
        ),
        (
            "unknown cas",
            |c| c["streams"][0]["scramble"]["cas"][0]["id"] = json!("nope"),
            "streams[0].scramble.cas[0].id",
            "does not exist in cas",
        ),
        (
            "cas listed twice",
            |c| c["streams"][0]["scramble"]["cas"] = json!([{ "id": "cas1" }, { "id": "cas1" }]),
            "streams[0].scramble.cas[1].id",
            "already listed",
        ),
        (
            "no cas",
            |c| c["streams"][0]["scramble"]["cas"] = json!([]),
            "streams[0].scramble.cas",
            "at least one",
        ),
        (
            "ecm pid range",
            |c| c["streams"][0]["scramble"]["cas"][0]["ecm_pid"] = json!(16),
            "streams[0].scramble.cas[0].ecm_pid",
            "between 32 and 8190",
        ),
        (
            "two cas on one ecm pid",
            |c| {
                c["streams"][0]["scramble"]["cas"] = json!([
                    { "id": "cas1", "ecm_pid": 1001 }, { "id": "cas2", "ecm_pid": 1001 }]);
            },
            "streams[0].scramble.cas[1].ecm_pid",
            "also the ECM PID of",
        ),
        (
            "ecm pid on a pid_map target",
            |c| {
                c["streams"][0]["processing"] = json!({ "pid_map": [{ "from": 256, "to": 1001 }] });
                c["streams"][0]["scramble"]["cas"][0]["ecm_pid"] = json!(1001);
            },
            "streams[0].scramble.cas[0].ecm_pid",
            "pid_map target",
        ),
        (
            "ecm pid on the emm pid",
            |c| {
                c["cas"][0]["emmg"]["pid"] = json!(1001);
                c["streams"][0]["scramble"] = json!({ "emm": true,
                    "cas": [{ "id": "cas2", "ecm_pid": 1001 }, { "id": "cas1" }] });
            },
            "streams[0].scramble.cas[1].id",
            "also the ECM PID",
        ),
        (
            "access criteria",
            |c| c["streams"][0]["scramble"]["cas"][0]["access_criteria"] = json!("0g"),
            "streams[0].scramble.cas[0].access_criteria",
            "hex digits",
        ),
        (
            "ecm private data",
            |c| c["streams"][0]["scramble"]["cas"][0]["ecm_private_data"] = json!("1"),
            "streams[0].scramble.cas[0].ecm_private_data",
            "hex digits",
        ),
        (
            "hls output on a scrambled stream",
            |c| {
                c["streams"][0]["outputs"] = json!([{ "id": "h", "type": "hls" }]);
            },
            "streams[0].outputs[0]",
            "hls output cannot carry",
        ),
        (
            "dash output on a scrambled stream",
            |c| c["streams"][0]["outputs"] = json!([{ "id": "d", "type": "dash" }]),
            "streams[0].outputs[0]",
            "dash output cannot carry",
        ),
        (
            "preview on a scrambled stream",
            |c| c["streams"][0]["outputs"] = json!([{ "id": "p", "type": "preview" }]),
            "streams[0].outputs[0]",
            "preview output cannot carry",
        ),
        (
            "biss on top of simulcrypt",
            |c| {
                c["streams"][0]["outputs"][0]["scramble"] =
                    json!({ "type": "biss", "key": "0123456789AB" });
            },
            "streams[0].outputs[0].scramble",
            "already scrambled",
        ),
        (
            "psi passthrough",
            |c| c["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" } }),
            "streams[0].processing.psi.mode",
            "regenerated PSI",
        ),
        (
            "scrambled stream in a multiplex",
            |c| {
                c["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
                    "services": [{ "stream": "a", "service_id": 1 }],
                    "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000 }] }]);
            },
            "multiplexes[0].services[0].stream",
            "scrambled with Simulcrypt",
        ),
        (
            "multiplex ECM PID outside the CA range",
            |c| {
                c["streams"][0].as_object_mut().unwrap().remove("scramble");
                c["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
                    "services": [{ "stream": "a", "service_id": 1,
                                   "scramble": { "cas": [{ "id": "cas1", "ecm_pid": 300 }] } }],
                    "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000 }] }]);
            },
            "multiplexes[0].services[0].scramble.cas[0].ecm_pid",
            "CA range",
        ),
        (
            "two services with one ECM PID",
            |c| {
                c["streams"][0].as_object_mut().unwrap().remove("scramble");
                let mut b = c["streams"][0].clone();
                b["id"] = json!("b");
                c["streams"].as_array_mut().unwrap().push(b);
                c["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
                    "services": [
                        { "stream": "a", "service_id": 1,
                          "scramble": { "cas": [{ "id": "cas1", "ecm_pid": 8000 }] } },
                        { "stream": "b", "service_id": 2,
                          "scramble": { "cas": [{ "id": "cas1", "ecm_pid": 8000 }] } }],
                    "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000 }] }]);
            },
            "multiplexes[0].services[1].scramble.cas[0].ecm_pid",
            "also the ECM PID",
        ),
        (
            "BISS on a multiplex with scrambled services",
            |c| {
                c["streams"][0].as_object_mut().unwrap().remove("scramble");
                c["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
                    "services": [{ "stream": "a", "service_id": 1,
                                   "scramble": { "cas": [{ "id": "cas1" }] } }],
                    "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000,
                                  "scramble": { "type": "biss", "key": "0123456789AB" } }] }]);
            },
            "multiplexes[0].outputs[0].scramble",
            "no BISS on top",
        ),
    ];
    for (name, mutate, path, needle) in rows {
        let mut c = with_scramble();
        mutate(&mut c);
        let found = errors(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path == *path && i.message.contains(needle)),
            "{name}: expected an error at {path} containing {needle:?}, got:\n{}",
            render(&found)
        );
    }
}

#[test]
fn a_scrambled_multiplex_service_is_valid() {
    let mut c = with_scramble();
    c["streams"][0].as_object_mut().unwrap().remove("scramble");
    c["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
        "network_id": 2, "network_name": "Example",
        "services": [{ "stream": "a", "service_id": 1,
                       "scramble": { "emm": true, "cas": [{ "id": "cas1", "ecm_pid": 7950 }] } }],
        "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000 }] }]);
    let found = errors(&c);
    assert!(found.is_empty(), "{}", render(&found));
}

#[test]
fn a_changed_service_scramble_replaces_only_that_service() {
    let mut old = with_scramble();
    old["streams"][0]
        .as_object_mut()
        .unwrap()
        .remove("scramble");
    let mut b = old["streams"][0].clone();
    b["id"] = json!("b");
    old["streams"].as_array_mut().unwrap().push(b);
    old["multiplexes"] = json!([{ "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 20000,
        "network_id": 2, "network_name": "Example",
        "services": [
            { "stream": "a", "service_id": 1, "scramble": { "cas": [{ "id": "cas1" }] } },
            { "stream": "b", "service_id": 2 }],
        "outputs": [{ "id": "u", "type": "udp", "address": "239.9.9.9", "port": 5000 }] }]);
    let mut new = old.clone();
    new["multiplexes"][0]["services"][0]["scramble"]["cas"][0]["ecm_pid"] = json!(7950);
    let d = diff(&parse_value(&old).unwrap(), &parse_value(&new).unwrap());
    let m = d.multiplex("m").expect("the multiplex changes");
    assert_eq!(m.change, gammity_config::MuxChange::UpdateLive);
    assert_eq!(m.services.len(), 1, "{:?}", m.services);
    assert_eq!(m.services[0].service_id, 1);
    assert_eq!(
        m.services[0].change,
        gammity_config::ServiceChange::Replaced
    );
}

#[test]
fn validation_warnings() {
    let rows: &[Row] = &[
        (
            "disabled cas",
            |c| c["cas"][0]["enabled"] = json!(false),
            "streams[0].scramble.cas[0].id",
            "is disabled",
        ),
        (
            "emm without emmg",
            |c| {
                c["cas"][0].as_object_mut().unwrap().remove("emmg");
                c["streams"][0]["scramble"]["emm"] = json!(true);
            },
            "streams[0].scramble.emm",
            "no EMMs are sent",
        ),
    ];
    for (name, mutate, path, needle) in rows {
        let mut c = with_scramble();
        mutate(&mut c);
        assert_valid(&c);
        let found = warnings(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path == *path && i.message.contains(needle)),
            "{name}: expected a warning at {path} containing {needle:?}, got:\n{}",
            render(&found)
        );
    }
}

#[test]
fn listening_everywhere_with_an_allow_list_is_fine() {
    let mut c = with_scramble();
    c["cas"][0]["emmg"]["listen"] = json!("0.0.0.0:4001");
    c["cas"][0]["emmg"]["allow"] = json!(["10.0.0.0/24"]);
    assert_valid(&c);
}

fn sections(old: &Value, new: &Value) -> Vec<(Section, SectionAction, Vec<String>)> {
    diff(&parse_value(old).unwrap(), &parse_value(new).unwrap())
        .sections
        .into_iter()
        .map(|s| (s.section, s.action, s.fields))
        .collect()
}

#[test]
fn cas_changes_reconnect_without_restarting_streams() {
    let old = with_scramble();
    let mut changed = old.clone();
    changed["cas"][0]["ecmg"]["host"] = json!("other.example.net");
    let mut added = old.clone();
    added["cas"].as_array_mut().unwrap().push(cas("cas3", 4003));
    let mut removed = old.clone();
    removed["cas"].as_array_mut().unwrap().remove(1);
    for (name, new, fields) in [
        ("changed", &changed, vec!["cas[cas1]"]),
        ("added", &added, vec!["cas[cas3]"]),
        ("removed", &removed, vec!["cas[cas2]"]),
    ] {
        let found = sections(&old, new);
        let cas: Vec<_> = found
            .iter()
            .filter(|(s, _, _)| *s == Section::Cas)
            .collect();
        assert_eq!(cas.len(), 1, "{name}");
        assert_eq!(cas[0].1, SectionAction::ReconnectCas, "{name}");
        assert_eq!(cas[0].2, fields, "{name}");
        let d = diff(&parse_value(&old).unwrap(), &parse_value(new).unwrap());
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged), "{name}");
    }
    assert_eq!(Section::Cas.as_str(), "cas");
    assert!(sections(&old, &old.clone()).is_empty());
}

#[test]
fn stream_scramble_changes_restart_the_stream() {
    let old = with_scramble();
    let mut other = old.clone();
    other["streams"][0]["scramble"]["pids"] = json!("all");
    let mut gone = old.clone();
    gone["streams"][0]
        .as_object_mut()
        .unwrap()
        .remove("scramble");
    for (name, new) in [("changed", &other), ("removed", &gone)] {
        let d = diff(&parse_value(&old).unwrap(), &parse_value(new).unwrap());
        assert_eq!(d.stream("a"), Some(StreamChange::Restart), "{name}");
    }
}

#[test]
fn the_simulcrypt_example_is_valid() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/simulcrypt.json");
    let loaded = load_file(&path).unwrap();
    let found: Vec<_> = gammity_config::validate(&loaded.config)
        .into_iter()
        .filter(|i| i.severity == gammity_config::Severity::Error)
        .collect();
    assert!(found.is_empty(), "{}", render(&found));
    assert!(!loaded.config.cas.is_empty());
    let _ = errors;
}
