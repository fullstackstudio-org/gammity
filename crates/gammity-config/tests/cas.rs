//! Conditional access: the config shape, one test row per validation rule, the diff, the
//! redaction and the example.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use std::path::PathBuf;

use gammity_config::{
    Config, Section, SectionAction, StreamChange, diff, load_file, load_str, parse_value,
    redact::{self, REDACTED},
};
use serde_json::{Value, json};
use support::{assert_valid, assert_warning, base, errors, warnings};

const KEY12: &str = "0123456789AB";
const KEY16: &str = "0123456789ABCDEF";
const DES: &str = "0102030405060708091011121314151617181920212223242526272829";

fn cam(id: &str) -> Value {
    json!({
        "id": id, "type": "newcamd", "host": "cam.example.net", "port": 15050,
        "user": "user", "password": "pw", "des_key": &DES[..28]
    })
}

/// `base()` with one softcam `cam1` and the input of stream `a` descrambled by it.
fn with_cam() -> Value {
    let mut c = base();
    c["softcam"] = json!([cam("cam1")]);
    c["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "cam", "cams": ["cam1"] });
    c
}

fn config(v: &Value) -> Config {
    parse_value(v).unwrap()
}

#[test]
fn valid_cas_config_has_no_errors() {
    let mut c = with_cam();
    c["streams"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "b", "type": "file", "path": "/x.ts",
            "descramble": { "type": "biss", "key": KEY12 } }));
    c["streams"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "e", "type": "file", "path": "/y.ts",
            "descramble": { "type": "biss_e", "esw": KEY16, "id": "01234567890123" } }));
    c["streams"][0]["outputs"] = json!([
        { "id": "u", "type": "udp", "address": "239.1.2.3", "port": 5000,
          "scramble": { "type": "biss", "key": KEY12 } },
        { "id": "s", "type": "srt", "mode": "listener", "port": 9000,
          "scramble": { "type": "biss", "key": KEY16, "checksum": "none", "pids": "all" } }
    ]);
    assert_valid(&c);
}

#[test]
fn caid_is_four_hex_digits_in_any_case_and_uppercase_out() {
    let mut c = with_cam();
    c["softcam"][0]["caid"] = json!("0b00");
    let parsed = config(&c);
    assert_eq!(parsed.softcam[0].caid.unwrap().value(), 0x0B00);
    assert_eq!(parsed.softcam[0].caid.unwrap().0, 0x0B00);
    assert!(parsed.to_canonical_json().contains("\"caid\": \"0B00\""));
    for bad in ["B00", "0B000", "0G00", ""] {
        c["softcam"][0]["caid"] = json!(bad);
        assert!(parse_value(&c).is_err(), "{bad:?}");
    }
}

#[test]
fn softcam_fields_have_defaults() {
    let parsed = config(&with_cam());
    let s = &parsed.softcam[0];
    assert!(s.enabled);
    assert_eq!(
        (s.timeout_s, s.ecm_timeout_ms, s.reconnect_delay_s),
        (8, 3000, 5)
    );
    assert!(!s.split_cam && !s.emm);
    assert_eq!((s.shift_ms, s.skip_ecm), (0, 0));
    let text = parsed.to_canonical_json();
    for omitted in ["timeout_s", "ecm_timeout_ms", "split_cam", "enabled"] {
        assert!(!text.contains(omitted), "{omitted}");
    }
}

#[test]
fn softcam_connection_settings_are_required() {
    for key in ["password", "user", "host", "port"] {
        let mut c = with_cam();
        c["softcam"][0].as_object_mut().unwrap().remove(key);
        assert!(parse_value(&c).is_err(), "{key} must be required");
    }
    let mut c = with_cam();
    c["softcam"][0]["type"] = json!("cccam");
    assert!(parse_value(&c).is_err());
}

/// `type` and `des_key` are optional: the type is `newcamd`, and without a key the standard
/// newcamd key `01 02 ... 14` is used.
#[test]
fn softcam_type_and_des_key_have_defaults() {
    let mut c = with_cam();
    let cam = c["softcam"][0].as_object_mut().unwrap();
    cam.remove("type");
    cam.remove("des_key");
    let parsed = parse_value(&c).expect("type and des_key may be left out");
    assert_eq!(
        parsed.softcam[0].kind,
        gammity_config::model::SoftcamType::Newcamd
    );
    assert!(parsed.softcam[0].des_key.is_none());
    assert!(!parsed.to_canonical_json().contains("des_key"));
    assert_eq!(
        gammity_config::model::DEFAULT_NEWCAMD_DES_KEY,
        "0102030405060708091011121314"
    );
}

/// The key may be typed with spaces; anything else than 14 hex bytes is a problem.
#[test]
fn des_key_accepts_spaces_and_rejects_the_rest() {
    let mut c = with_cam();
    c["softcam"][0]["des_key"] = json!("01 02 03 04 05 06 07 08 09 10 11 12 13 14");
    assert_valid(&c);
    for bad in ["", "0102", "01 02 03", "zz".repeat(14).as_str()] {
        let mut c = with_cam();
        c["softcam"][0]["des_key"] = json!(bad);
        let found = errors(&c);
        assert!(
            found.iter().any(|i| i.path == "softcam[0].des_key"),
            "{bad:?}: {}",
            support::render(&found)
        );
    }
}

/// One row per rule: (mutation, error path, message fragment).
type Row = (&'static str, fn(&mut Value), &'static str, &'static str);

#[test]
fn validation_errors() {
    let rows: &[Row] = &[
        (
            "softcam id pattern",
            |c| c["softcam"][0]["id"] = json!("Bad Id"),
            "softcam[0].id",
            "invalid id",
        ),
        (
            "softcam id unique",
            |c| {
                let mut second = cam("cam2");
                second["id"] = json!("cam1");
                c["softcam"].as_array_mut().unwrap().push(second);
            },
            "softcam[1].id",
            "also appears in softcam[0]",
        ),
        (
            "softcam host",
            |c| c["softcam"][0]["host"] = json!(""),
            "softcam[0].host",
            "must not be empty",
        ),
        (
            "softcam port",
            |c| c["softcam"][0]["port"] = json!(0),
            "softcam[0].port",
            "port 0",
        ),
        (
            "des_key length",
            |c| c["softcam"][0]["des_key"] = json!("0102"),
            "softcam[0].des_key",
            "28 hex digits",
        ),
        (
            "des_key hex",
            |c| c["softcam"][0]["des_key"] = json!("zz".repeat(14)),
            "softcam[0].des_key",
            "28 hex digits",
        ),
        (
            "timeout_s",
            |c| c["softcam"][0]["timeout_s"] = json!(0),
            "softcam[0].timeout_s",
            "at least 1",
        ),
        (
            "ecm_timeout_ms",
            |c| c["softcam"][0]["ecm_timeout_ms"] = json!(99),
            "softcam[0].ecm_timeout_ms",
            "at least 100",
        ),
        (
            "softcam shift_ms",
            |c| c["softcam"][0]["shift_ms"] = json!(10_001),
            "softcam[0].shift_ms",
            "between 0 and 10000",
        ),
        (
            "softcam skip_ecm",
            |c| c["softcam"][0]["skip_ecm"] = json!(101),
            "softcam[0].skip_ecm",
            "between 0 and 100",
        ),
        (
            "cam unknown",
            |c| c["streams"][0]["inputs"][0]["descramble"]["cams"] = json!(["nope"]),
            "streams[0].inputs[0].descramble.cams[0]",
            "is not a softcam",
        ),
        (
            "cam duplicate",
            |c| c["streams"][0]["inputs"][0]["descramble"]["cams"] = json!(["cam1", "cam1"]),
            "streams[0].inputs[0].descramble.cams[1]",
            "already listed",
        ),
        (
            "cam empty list",
            |c| c["streams"][0]["inputs"][0]["descramble"]["cams"] = json!([]),
            "streams[0].inputs[0].descramble.cams",
            "at least one softcam",
        ),
        (
            "cam ecm_pid low",
            |c| c["streams"][0]["inputs"][0]["descramble"]["ecm_pid"] = json!(0x1F),
            "streams[0].inputs[0].descramble.ecm_pid",
            "between 32 and 8190",
        ),
        (
            "cam ecm_pid high",
            |c| c["streams"][0]["inputs"][0]["descramble"]["ecm_pid"] = json!(0x1FFF),
            "streams[0].inputs[0].descramble.ecm_pid",
            "between 32 and 8190",
        ),
        (
            "cam shift_ms",
            |c| c["streams"][0]["inputs"][0]["descramble"]["shift_ms"] = json!(10_001),
            "streams[0].inputs[0].descramble.shift_ms",
            "between 0 and 10000",
        ),
        (
            "cam skip_ecm",
            |c| c["streams"][0]["inputs"][0]["descramble"]["skip_ecm"] = json!(101),
            "streams[0].inputs[0].descramble.skip_ecm",
            "between 0 and 100",
        ),
        (
            "cam return_after_s too short",
            |c| c["streams"][0]["inputs"][0]["descramble"]["return_after_s"] = json!(5),
            "streams[0].inputs[0].descramble.return_after_s",
            "between 10 and 3600",
        ),
        (
            "ci on a non-dvb input",
            |c| c["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "ci" }),
            "streams[0].inputs[0].descramble.type",
            "only allowed on a dvb input",
        ),
        (
            "biss key length",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss", "key": "0123" })
            },
            "streams[0].inputs[0].descramble.key",
            "12 or 16 hex digits",
        ),
        (
            "biss key hex",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss", "key": "0123456789XY" });
            },
            "streams[0].inputs[0].descramble.key",
            "12 or 16 hex digits",
        ),
        (
            "biss_e esw length",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss_e", "esw": KEY12, "id": "01234567890123" });
            },
            "streams[0].inputs[0].descramble.esw",
            "16 hex digits",
        ),
        (
            "biss_e id length",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss_e", "esw": KEY16, "id": "0123" });
            },
            "streams[0].inputs[0].descramble.id",
            "14 or 16 hex digits",
        ),
        (
            "descramble env reference syntax",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss", "key": "${nope}" });
            },
            "streams[0].inputs[0].descramble.key",
            "invalid reference",
        ),
        (
            "adapter default biss key",
            |c| {
                c["adapters"] = json!([{ "id": "a1", "descramble": { "type": "biss", "key": "12" },
                    "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
            },
            "adapters[0].descramble.key",
            "hex digits",
        ),
        (
            "output scramble key is still validated",
            |c| {
                c["streams"][0]["outputs"] = json!([{ "id": "s", "type": "srt", "mode": "listener",
                    "port": 9000, "scramble": { "type": "biss", "key": "abc" } }]);
            },
            "streams[0].outputs[0].scramble.key",
            "12 or 16 hex digits",
        ),
    ];
    for (name, mutate, path, needle) in rows {
        let mut c = with_cam();
        mutate(&mut c);
        let found = errors(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path == *path && i.message.contains(needle)),
            "{name}: expected an error at {path} containing {needle:?}, got:\n{}",
            support::render(&found)
        );
    }
}

#[test]
fn validation_warnings() {
    let rows: &[Row] = &[
        (
            "disabled softcam",
            |c| c["softcam"][0]["enabled"] = json!(false),
            "streams[0].inputs[0].descramble.cams[0]",
            "is disabled",
        ),
        (
            "ci default without a ci section",
            |c| {
                c["adapters"] = json!([{ "id": "a1", "descramble": { "type": "ci" },
                    "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
            },
            "adapters[0].descramble.type",
            "no enabled ci section",
        ),
        (
            "descramble with psi passthrough",
            |c| {
                c["streams"][0]["inputs"][0]["descramble"] =
                    json!({ "type": "biss", "key": KEY12 });
                c["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" } });
            },
            "streams[0].inputs[0].descramble",
            "the CA descriptors stay in the PMT",
        ),
        (
            "adapter default with psi passthrough",
            |c| {
                c["adapters"] = json!([{ "id": "a1", "descramble": { "type": "biss", "key": KEY12 },
                    "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
                c["streams"][0]["inputs"] = json!([{ "id": "i", "type": "dvb", "adapter": "a1" }]);
                c["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" } });
            },
            "streams[0].inputs[0].adapter",
            "the CA descriptors stay in the PMT",
        ),
    ];
    for (name, mutate, path, needle) in rows {
        let mut c = with_cam();
        mutate(&mut c);
        let found = warnings(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path == *path && i.message.contains(needle)),
            "{name}: expected a warning at {path} containing {needle:?}, got:\n{}",
            support::render(&found)
        );
    }
}

#[test]
fn cam_descrambling_is_supported() {
    let found = warnings(&with_cam());
    assert!(
        !found.iter().any(|i| i.message.contains("not supported")),
        "cam descrambling is supported now, got:\n{}",
        support::render(&found)
    );
}

#[test]
fn ci_is_accepted_on_a_dvb_input() {
    let mut c = base();
    c["adapters"] = json!([{ "id": "a1",
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
    c["streams"][0]["inputs"] =
        json!([{ "id": "i", "type": "dvb", "adapter": "a1", "descramble": { "type": "ci" } }]);
    assert_valid(&c);
    assert_warning(
        &c,
        "streams[0].inputs[0].descramble.type",
        "no enabled ci section",
    );
    // With a ci section nothing is left to warn about.
    c["adapters"][0]["ci"] = json!({ "max_services": 2, "ca_delay_s": 3 });
    assert_valid(&c);
    let found = support::warnings(&c);
    assert!(
        !found.iter().any(|p| p.path.contains("descramble")),
        "{found:?}"
    );
}

#[test]
fn input_descramble_prefers_the_input_then_the_adapter() {
    let mut c = base();
    c["adapters"] = json!([{ "id": "a1", "descramble": { "type": "biss", "key": KEY12 },
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
    c["streams"][0]["inputs"] = json!([
        { "id": "own", "type": "dvb", "adapter": "a1", "descramble": { "type": "biss", "key": KEY16 } },
        { "id": "dflt", "type": "dvb", "adapter": "a1" },
        { "id": "udp", "type": "udp", "address": "239.1.1.1", "port": 5000 }
    ]);
    let cfg = config(&c);
    let inputs = &cfg.streams[0].inputs;
    let key = |d: Option<&gammity_config::model::Descramble>| match d {
        Some(gammity_config::model::Descramble::Biss(b)) => b.key.raw().to_owned(),
        _ => String::new(),
    };
    assert_eq!(key(cfg.input_descramble(&inputs[0])), KEY16);
    assert_eq!(key(cfg.input_descramble(&inputs[1])), KEY12);
    assert!(cfg.input_descramble(&inputs[2]).is_none());
    assert!(inputs[1].descramble().is_none());
}

#[test]
fn unknown_fields_are_rejected() {
    let mut c = with_cam();
    c["streams"][0]["inputs"][0]["descramble"]["bogus"] = json!(1);
    assert!(parse_value(&c).is_err());
    c["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "ci", "bogus": 1 });
    assert!(parse_value(&c).is_err());
}

#[test]
fn udp_url_shorthand_still_works_with_descramble() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([{ "id": "i", "type": "udp",
        "url": "udp://239.1.1.1:5000", "descramble": { "type": "biss", "key": KEY12 } }]);
    let cfg = config_expanded(&c);
    assert!(cfg.streams[0].inputs[0].descramble().is_some());
    c["streams"][0]["inputs"] = json!([{ "id": "i", "type": "srt",
        "url": "srt://host.example.net:9000", "descramble": { "type": "biss", "key": KEY12 } }]);
    let cfg = config_expanded(&c);
    assert!(cfg.streams[0].inputs[0].descramble().is_some());
}

fn config_expanded(v: &Value) -> Config {
    load_str(&v.to_string()).unwrap().config
}

// ---- roundtrip ---------------------------------------------------------------------------

fn full() -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000" }] },
        "adapters": [{
            "id": "a1",
            "tune": { "system": "dvbt2", "frequency_mhz": 498.0, "bandwidth_mhz": 8.0 },
            "descramble": { "type": "biss", "key": "${env:A1_BISS}", "checksum": "none" }
        }],
        "softcam": [{
            "id": "cam1", "name": "Main", "type": "newcamd", "host": "cam.example.net",
            "port": 15050, "user": "u", "password": "${env:CAM_PW}",
            "des_key": "${env:CAM_DES}", "caid": "0B00", "timeout_s": 10,
            "ecm_timeout_ms": 2500, "reconnect_delay_s": 9, "split_cam": true, "emm": true,
            "shift_ms": 40, "skip_ecm": 2
        }],
        "streams": [{
            "id": "a",
            "inputs": [
                { "id": "sat", "type": "dvb", "adapter": "a1" },
                { "id": "cam", "type": "udp", "address": "239.1.1.1", "port": 5000,
                  "descramble": { "type": "cam", "cams": ["cam1"], "caid": "0B00",
                      "ecm_pid": 256, "shift_ms": 5, "skip_ecm": 1, "on_missing_key": "pass" } },
                { "id": "e", "type": "file", "path": "/x.ts",
                  "descramble": { "type": "biss_e", "esw": "${env:ESW}", "id": "${env:BID}" } },
                { "id": "ci", "type": "dvb", "adapter": "a1", "descramble": { "type": "ci" } }
            ],
            "processing": { "ca": "strip" },
            "outputs": [
                { "id": "u", "type": "udp", "address": "239.1.2.3", "port": 5000,
                  "scramble": { "type": "biss", "key": "${env:OUT_BISS}", "checksum": "none", "pids": "all" } },
                { "id": "s", "type": "srt", "mode": "listener", "port": 9000,
                  "scramble": { "type": "biss", "key": "${env:OUT_BISS}" } }
            ]
        }]
    })
}

#[test]
fn all_new_sections_roundtrip_byte_identically() {
    let value = full();
    let parsed = config(&value);
    let text = parsed.to_canonical_json();
    let again = gammity_config::parse_str(&text).unwrap();
    assert_eq!(again, parsed);
    assert_eq!(again.to_canonical_json(), text);
    // The serialized document is the input document: nothing was added, nothing dropped, and
    // the `${env:..}` references are intact.
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
    assert!(text.contains("\"${env:CAM_DES}\"") && text.contains("\"${env:A1_BISS}\""));
}

// ---- diff --------------------------------------------------------------------------------

fn sections(old: &Value, new: &Value) -> Vec<(Section, SectionAction, Vec<String>)> {
    diff(&config(old), &config(new))
        .sections
        .into_iter()
        .map(|s| (s.section, s.action, s.fields))
        .collect()
}

#[test]
fn softcam_changes_reconnect_without_restarting_streams() {
    let old = with_cam();
    let mut changed = old.clone();
    changed["softcam"][0]["host"] = json!("other.example.net");
    let mut added = old.clone();
    added["softcam"].as_array_mut().unwrap().push(cam("cam2"));
    let mut removed = old.clone();
    removed["softcam"] = json!([]);
    removed["streams"][0]["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("descramble");
    for (name, new, fields) in [
        ("changed", &changed, vec!["softcam[cam1]"]),
        ("added", &added, vec!["softcam[cam2]"]),
        ("removed", &removed, vec!["softcam[cam1]"]),
    ] {
        let found = sections(&old, new);
        let cam_sections: Vec<_> = found
            .iter()
            .filter(|(s, _, _)| *s == Section::Softcam)
            .collect();
        assert_eq!(cam_sections.len(), 1, "{name}");
        assert_eq!(cam_sections[0].1, SectionAction::ReconnectCam, "{name}");
        assert_eq!(cam_sections[0].2, fields, "{name}");
    }
    assert_eq!(Section::Softcam.as_str(), "softcam");
    let d = diff(&config(&old), &config(&changed));
    assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    assert!(d.needs(SectionAction::ReconnectCam));
    assert!(!d.is_empty());
    assert!(sections(&old, &old.clone()).is_empty());
}

#[test]
fn input_descramble_and_processing_ca_restart_the_stream() {
    let old = with_cam();
    let mut other_cam = old.clone();
    other_cam["streams"][0]["inputs"][0]["descramble"]["caid"] = json!("0B00");
    let mut ca = old.clone();
    ca["streams"][0]["processing"] = json!({ "ca": "pass" });
    for (name, new) in [("descramble", &other_cam), ("processing.ca", &ca)] {
        let d = diff(&config(&old), &config(new));
        assert_eq!(d.stream("a"), Some(StreamChange::Restart), "{name}");
    }
}

#[test]
fn output_scramble_change_only_reconciles_outputs() {
    let mut old = base();
    old["streams"][0]["outputs"] = json!([{ "id": "u", "type": "udp", "address": "239.1.2.3",
        "port": 5000, "scramble": { "type": "biss", "key": KEY12 } }]);
    let mut new = old.clone();
    new["streams"][0]["outputs"][0]["scramble"]["key"] = json!(KEY16);
    let d = diff(&config(&old), &config(&new));
    assert_eq!(d.stream("a"), Some(StreamChange::ReconcileOutputs));
}

#[test]
fn adapter_descramble_restarts_streams_on_the_default_only() {
    let adapter = |key: &str| {
        json!([{ "id": "a1", "descramble": { "type": "biss", "key": key },
            "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }])
    };
    let mut old = base();
    old["adapters"] = adapter(KEY12);
    old["streams"] = json!([
        { "id": "dflt", "inputs": [{ "id": "i", "type": "dvb", "adapter": "a1" }],
          "outputs": [{ "id": "o", "type": "http_ts" }] },
        { "id": "own", "inputs": [{ "id": "i", "type": "dvb", "adapter": "a1",
              "descramble": { "type": "biss", "key": KEY16 } }],
          "outputs": [{ "id": "o", "type": "http_ts" }] },
        { "id": "udp", "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
          "outputs": [{ "id": "o", "type": "http_ts" }] }
    ]);
    let mut new = old.clone();
    new["adapters"] = adapter(KEY16);
    let d = diff(&config(&old), &config(&new));
    assert_eq!(d.stream("dflt"), Some(StreamChange::Restart));
    assert_eq!(d.stream("own"), Some(StreamChange::Unchanged));
    assert_eq!(d.stream("udp"), Some(StreamChange::Unchanged));
    // The adapter is not retuned for this alone.
    assert_eq!(d.adapter("a1"), Some(gammity_config::AdapterChange::Live));
}

// ---- redaction ---------------------------------------------------------------------------

fn secrets_doc() -> Value {
    let mut v = full();
    v["softcam"][0]["password"] = json!("cam-password-xyz");
    v["softcam"][0]["des_key"] = json!(&DES[..28]);
    v["adapters"][0]["descramble"]["key"] = json!("aaaaaaaaaaaa");
    v["streams"][0]["inputs"][2]["descramble"]["esw"] = json!("bbbbbbbbbbbbbbbb");
    v["streams"][0]["inputs"][2]["descramble"]["id"] = json!("cccccccccccccc");
    v["streams"][0]["inputs"][1]["descramble"] = json!({ "type": "biss", "key": "dddddddddddd" });
    v["streams"][0]["outputs"][0]["scramble"]["key"] = json!("eeeeeeeeeeee");
    v
}

#[test]
fn observers_never_see_cas_secrets() {
    let mut shown = secrets_doc();
    redact::redact(&mut shown);
    let text = shown.to_string();
    for secret in [
        "cam-password-xyz",
        &DES[..28],
        "aaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbb",
        "cccccccccccccc",
        "dddddddddddd",
        "eeeeeeeeeeee",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    assert_eq!(
        shown["streams"][0]["outputs"][1]["scramble"]["key"], "${env:OUT_BISS}",
        "env refs stay"
    );
    // Ids and structure that are not secrets stay visible.
    assert_eq!(shown["streams"][0]["inputs"][2]["id"], "e");
    assert_eq!(
        shown["streams"][0]["inputs"][2]["descramble"]["id"],
        REDACTED
    );
    assert_eq!(
        shown["streams"][0]["inputs"][2]["descramble"]["type"],
        "biss_e"
    );
    assert_eq!(
        shown["streams"][0]["inputs"][1]["descramble"]["key"],
        REDACTED
    );
    assert_eq!(
        shown["streams"][0]["outputs"][0]["scramble"]["key"],
        REDACTED
    );
    assert_eq!(shown["softcam"][0]["id"], "cam1");
}

#[test]
fn restore_puts_cas_secrets_back() {
    let original = secrets_doc();
    let mut shown = original.clone();
    redact::redact(&mut shown);
    assert!(!redact::placeholders(&shown).is_empty());
    let issues = redact::restore(&mut shown, &original, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(shown, original);
    assert!(redact::placeholders(&shown).is_empty());
}

#[test]
fn restore_matches_inputs_by_id_not_by_the_descramble_id() {
    let original = secrets_doc();
    let mut shown = original.clone();
    redact::redact(&mut shown);
    // Reorder the inputs: matching follows the input id; the redacted `id` inside the
    // descramble object is just a secret.
    shown["streams"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let issues = redact::restore(&mut shown, &original, "");
    assert!(issues.is_empty(), "{issues:?}");
    let e = shown["streams"][0]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "e")
        .unwrap();
    assert_eq!(e["descramble"]["id"], "cccccccccccccc");
    assert_eq!(e["descramble"]["esw"], "bbbbbbbbbbbbbbbb");
}

#[test]
fn a_placeholder_without_stored_counterpart_is_an_error_with_a_path() {
    let original = secrets_doc();
    let mut incoming = json!({ "streams": [{ "id": "new", "inputs": [
        { "id": "n", "type": "file", "path": "/x", "descramble": { "type": "biss", "key": "***" } }
    ] }] });
    let issues = redact::restore(&mut incoming, &original, "");
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].path, "streams[0].inputs[0].descramble.key");
}

#[test]
fn key_and_id_stay_visible_outside_cas_objects() {
    let mut v = json!({
        "settings": { "tls": { "key": "/etc/gammity/key.pem" } },
        "streams": [{ "id": "visible", "inputs": [{ "id": "visible-input" }] }]
    });
    let before = v.clone();
    redact::redact(&mut v);
    assert_eq!(v, before);
}

// ---- example -----------------------------------------------------------------------------

#[test]
fn descramble_example_loads() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/descramble.json");
    let loaded = load_file(path).unwrap();
    assert_eq!(loaded.config.streams.len(), 2);
    assert!(loaded.warnings.iter().all(|w| !w.is_error()));
    assert!(loaded.config.streams[0].inputs[0].descramble().is_some());
    assert!(loaded.config.streams[0].inputs[1].descramble().is_none());
}

/// `with_cam()` with adapter `a1` (softcam default) and a `dvb` input on it as the first input.
fn with_adapter_cam(pnr: Option<u16>) -> Value {
    let mut c = with_cam();
    c["adapters"] = json!([{ "id": "a1", "descramble": { "type": "cam", "cams": ["cam1"] },
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
    let mut input = json!({ "id": "sat", "type": "dvb", "adapter": "a1" });
    if let Some(pnr) = pnr {
        input["pnr"] = json!(pnr);
    }
    c["streams"][0]["inputs"] = json!([input]);
    c
}

#[test]
fn an_adapter_may_default_to_softcam_descrambling() {
    let c = with_adapter_cam(Some(1));
    assert_valid(&c);
    assert!(
        warnings(&c).iter().all(|w| !w.message.contains("pnr")),
        "pnr is set"
    );
    // The effective descrambling of the input is the adapter's, in one place.
    let cfg = config(&c);
    let input = &cfg.streams[0].inputs[0];
    assert!(input.descramble().is_none());
    match cfg.input_descramble(input) {
        Some(gammity_config::model::Descramble::Cam(cam)) => assert_eq!(cam.cams, ["cam1"]),
        other => panic!("expected the adapter's cam default, got {other:?}"),
    }
}

#[test]
fn the_softcams_of_an_adapter_default_must_exist() {
    let mut c = with_adapter_cam(Some(1));
    c["adapters"][0]["descramble"]["cams"] = json!(["nope"]);
    assert!(
        errors(&c)
            .iter()
            .any(|i| i.path == "adapters[0].descramble.cams[0]"),
        "{:?}",
        errors(&c)
    );
}

fn rename(old: &str, new: &str) -> gammity_config::IdRename {
    gammity_config::IdRename {
        kind: gammity_config::IdKind::Softcam,
        old: old.into(),
        new: new.into(),
    }
}

/// A config as a client sees it: secrets redacted.
fn redacted(original: &Value) -> Value {
    let mut shown = original.clone();
    redact::redact(&mut shown);
    shown
}

/// Two softcams with different secrets.
fn two_cams() -> Value {
    let mut original = with_cam();
    let mut a = cam("cam1");
    a["password"] = json!("pw-of-a");
    let mut b = cam("cam2");
    b["password"] = json!("pw-of-b");
    original["softcam"] = json!([a, b]);
    original
}

/// A softcam renamed in the dashboard still sends `***` for its password and DES key: the
/// client names the rename, the placeholders are matched against the old id, and the
/// references follow. Without the rename the placeholder is refused.
#[test]
fn a_renamed_softcam_keeps_its_redacted_secrets_and_its_references_follow() {
    let original = two_cams();
    let mut renamed = redacted(&original);
    renamed["softcam"][0]["id"] = json!("renamed");
    gammity_config::rename_ids_json(&mut renamed, &[rename("cam1", "renamed")], false);

    // No renames: the placeholders have no stored counterpart.
    let mut without = renamed.clone();
    assert!(!redact::restore_renamed(&mut without, &original, &[]).is_empty());

    let mut with = renamed.clone();
    let issues = redact::restore_renamed(&mut with, &original, &[rename("cam1", "renamed")]);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(with["softcam"][0]["password"], "pw-of-a");
    assert_eq!(
        with["softcam"][0]["des_key"],
        original["softcam"][0]["des_key"]
    );
    assert_eq!(with["softcam"][1], original["softcam"][1]);
    assert_eq!(
        with["streams"][0]["inputs"][0]["descramble"]["cams"],
        json!(["renamed"])
    );
    assert!(parse_value(&with).is_ok());
}

/// A rename plus a swap of the entries: each keeps its own secrets, and only with the rename.
#[test]
fn a_rename_with_a_changed_order_does_not_swap_secrets() {
    let original = two_cams();
    let mut moved = redacted(&original);
    moved["softcam"][0]["id"] = json!("renamed");
    moved["softcam"].as_array_mut().unwrap().reverse();
    let mut without = moved.clone();
    let issues = redact::restore_renamed(&mut without, &original, &[]);
    assert!(!issues.is_empty(), "the renamed entry gets nothing");
    assert_eq!(
        without["softcam"][0]["password"], "pw-of-b",
        "by id, as before"
    );
    assert_eq!(without["softcam"][1]["password"], REDACTED);
    let issues = redact::restore_renamed(&mut moved, &original, &[rename("cam1", "renamed")]);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(moved["softcam"][0]["password"], "pw-of-b");
    assert_eq!(moved["softcam"][1]["password"], "pw-of-a");
    assert_eq!(moved["softcam"][1]["id"], "renamed");
}

/// A new entry at the place of a deleted one, or one that copies the name of a stored entry,
/// never gets the stored secrets.
#[test]
fn placeholders_of_new_entries_are_refused() {
    let original = two_cams();
    // Delete cam1, add `evil` at its place.
    let mut swapped = redacted(&original);
    swapped["softcam"][0]["id"] = json!("evil");
    swapped["softcam"][0]["host"] = json!("evil.example");
    let issues = redact::restore_renamed(&mut swapped, &original, &[]);
    assert!(!issues.is_empty());
    assert_eq!(swapped["softcam"][0]["password"], REDACTED);
    // A wrong rename (nothing was `cam1` renamed to `evil`... but `evil` is claimed for `nope`).
    let mut bogus = redacted(&original);
    bogus["softcam"][0]["id"] = json!("evil");
    assert!(!redact::restore_renamed(&mut bogus, &original, &[rename("nope", "evil")]).is_empty());
    // An id that matches nothing does not fall through to the name.
    let mut named = original.clone();
    named["softcam"][0]["name"] = json!("Main");
    let mut shown = named.clone();
    redact::redact(&mut shown);
    shown["softcam"].as_array_mut().unwrap().truncate(1);
    shown["softcam"][0]["id"] = json!("x");
    shown["softcam"][0]["host"] = json!("evil.example");
    let issues = redact::restore_renamed(&mut shown, &named, &[]);
    assert!(!issues.is_empty());
    assert_eq!(shown["softcam"][0]["password"], REDACTED);
    // Users have a name and no id: delete alice, add mallory with a placeholder.
    let stored =
        json!({ "users": [{ "name": "alice", "role": "admin", "password_hash": "h-alice" }] });
    let mut incoming =
        json!({ "users": [{ "name": "mallory", "role": "admin", "password_hash": REDACTED }] });
    assert!(!redact::restore(&mut incoming, &stored, "").is_empty());
    assert_eq!(incoming["users"][0]["password_hash"], REDACTED);
}

/// The old id still in the config, next to the renamed entry: the stored secrets would go to
/// both, so the rename is refused, in either order and also for "rename a, add a new a".
#[test]
fn a_rename_while_the_old_id_is_still_used_is_refused() {
    let mut original = with_cam();
    let mut good = cam("good");
    good["password"] = json!("PW_A");
    original["softcam"] = json!([good]);
    original["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "cam", "cams": ["good"] });
    for reversed in [false, true] {
        let mut incoming = redacted(&original);
        let mut evil = incoming["softcam"][0].clone();
        evil["id"] = json!("x");
        evil["host"] = json!("evil.example");
        let list = incoming["softcam"].as_array_mut().unwrap();
        list.push(evil);
        if reversed {
            list.reverse();
        }
        let issues = redact::restore_renamed(&mut incoming, &original, &[rename("good", "x")]);
        assert!(issues.iter().any(|i| i.path == "renames"), "{issues:?}");
        let text = incoming.to_string();
        assert!(!text.contains("PW_A"), "no secret is restored: {text}");
    }
    // The same without evil intent: rename good to x and add a new entry called good.
    let mut incoming = redacted(&original);
    incoming["softcam"][0]["id"] = json!("x");
    let mut fresh = cam("good");
    fresh["password"] = json!(REDACTED);
    incoming["softcam"].as_array_mut().unwrap().push(fresh);
    let issues = redact::restore_renamed(&mut incoming, &original, &[rename("good", "x")]);
    assert!(
        issues
            .iter()
            .any(|i| i.path == "renames" && i.message.contains("still used")),
        "{issues:?}"
    );
    assert!(!incoming.to_string().contains("PW_A"));
    // The new id twice is refused as well.
    let mut twice = redacted(&original);
    twice["softcam"][0]["id"] = json!("x");
    let copy = twice["softcam"][0].clone();
    twice["softcam"].as_array_mut().unwrap().push(copy);
    let issues = redact::restore_renamed(&mut twice, &original, &[rename("good", "x")]);
    assert!(
        issues.iter().any(|i| i.message.contains("more than once")),
        "{issues:?}"
    );
    assert!(!twice.to_string().contains("PW_A"));
}

/// A stream and one of its inputs renamed in the same save.
#[test]
fn a_stream_and_its_input_can_be_renamed_together() {
    let mut original = with_cam();
    original["streams"][0]["inputs"][0] = json!({ "id": "i", "type": "udp", "address": "239.1.1.1",
        "port": 5000, "descramble": { "type": "biss", "key": KEY12 } });
    let sid = original["streams"][0]["id"].as_str().unwrap().to_owned();
    let mut incoming = redacted(&original);
    incoming["streams"][0]["id"] = json!("renamed-stream");
    incoming["streams"][0]["inputs"][0]["id"] = json!("renamed-input");
    let renames = [
        gammity_config::IdRename {
            kind: gammity_config::IdKind::Input(sid.clone()),
            old: "i".into(),
            new: "renamed-input".into(),
        },
        gammity_config::IdRename {
            kind: gammity_config::IdKind::Stream,
            old: sid,
            new: "renamed-stream".into(),
        },
    ];
    let issues = redact::restore_renamed(&mut incoming, &original, &renames);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        incoming["streams"][0]["inputs"][0]["descramble"]["key"],
        KEY12
    );
    assert_eq!(incoming["streams"][0]["id"], "renamed-stream");
    assert_eq!(incoming["streams"][0]["inputs"][0]["id"], "renamed-input");
}

/// Renames that cannot be checked are refused: a target that exists already, an unknown old
/// id, an id named twice.
#[test]
fn ambiguous_renames_are_refused() {
    let original = two_cams();
    for renames in [
        vec![rename("cam1", "cam2")],
        vec![rename("nope", "cam1")],
        vec![rename("cam1", "x"), rename("cam1", "y")],
        vec![rename("cam1", "cam1")],
    ] {
        let mut incoming = redacted(&original);
        incoming["softcam"][0]["id"] = json!("x");
        let issues = redact::restore_renamed(&mut incoming, &original, &renames);
        assert!(
            issues.iter().any(|i| i.path == "renames"),
            "{renames:?}: {issues:?}"
        );
    }
    // Two entries that swap ids are fine.
    let mut incoming = redacted(&original);
    incoming["softcam"][0]["id"] = json!("cam2");
    incoming["softcam"][1]["id"] = json!("cam1");
    let issues = redact::restore_renamed(
        &mut incoming,
        &original,
        &[rename("cam1", "cam2"), rename("cam2", "cam1")],
    );
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(incoming["softcam"][0]["password"], "pw-of-a");
    assert_eq!(incoming["softcam"][1]["password"], "pw-of-b");
}

/// `with_cam()` with a global softcam default and a plain udp input and a dvb input on `a1`.
fn with_global_cam() -> Value {
    let mut c = with_cam();
    c["descramble"] = json!({ "type": "cam", "cams": ["cam1"] });
    c["adapters"] = json!([{ "id": "a1",
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
    c["streams"][0]["inputs"] = json!([
        { "id": "udp", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "sat", "type": "dvb", "adapter": "a1", "pnr": 1 }
    ]);
    c
}

fn source_of(c: &Value, input: usize) -> Option<(String, String)> {
    let cfg = config(c);
    let e = cfg.effective_descramble(&cfg.streams[0].inputs[input])?;
    Some((e.descramble.kind().to_owned(), e.source.name().to_owned()))
}

/// The global default reaches only inputs that have a `descramble` setting and read a raw
/// source: not `stream` inputs (already descrambled), nor rtmp, image, transcode or gammity.
#[test]
fn the_global_default_skips_inputs_that_do_not_take_it() {
    let mut c = with_global_cam();
    c["streams"][0]["inputs"] = json!([
        { "id": "a", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "b", "type": "stream", "stream": "other" },
        { "id": "c", "type": "rtmp", "mode": "listener", "name": "live" },
        { "id": "d", "type": "file", "path": "/x.ts" },
        { "id": "e", "type": "srt", "mode": "caller", "host": "h.example", "port": 9000 }
    ]);
    let cfg = config(&c);
    let got: Vec<bool> = cfg.streams[0]
        .inputs
        .iter()
        .map(|i| cfg.effective_descramble(i).is_some())
        .collect();
    assert_eq!(got, [true, false, false, true, true]);
}

/// A softcam inherited without a `pnr` is warned about for every input type that can inherit,
/// at a path that exists on that input.
#[test]
fn an_inherited_softcam_without_pnr_is_warned_about_for_every_input_type() {
    let mut c = with_global_cam();
    c["streams"][0]["inputs"] = json!([
        { "id": "udp", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "sat", "type": "dvb", "adapter": "a1" }
    ]);
    let found = warnings(&c);
    for path in ["streams[0].inputs[0]", "streams[0].inputs[1]"] {
        assert!(
            found
                .iter()
                .any(|w| w.path == path && w.message.contains("pnr")),
            "{path}: {found:?}"
        );
    }
    assert!(
        found.iter().all(|w| !w.path.ends_with("inputs[0].adapter")),
        "{found:?}"
    );
}

/// A global `ci` default on a dvb input whose adapter has no ci section is warned about.
#[test]
fn a_global_ci_default_warns_for_an_adapter_without_ci() {
    let mut c = with_global_cam();
    c["descramble"] = json!({ "type": "ci" });
    let found = warnings(&c);
    assert!(
        found
            .iter()
            .any(|w| w.path == "streams[0].inputs[1].adapter"),
        "{found:?}"
    );
}

/// A changed global default restarts exactly the streams that inherit it.
#[test]
fn a_changed_global_default_restarts_exactly_the_inheriting_streams() {
    let mut before = with_global_cam();
    // Stream a: udp inherits. Stream b: own descramble. Stream c: explicit none.
    let mk = |id: &str, extra: Value| {
        let mut input = json!({ "id": "i", "type": "udp", "address": "239.1.1.9", "port": 5001 });
        for (k, v) in extra.as_object().unwrap() {
            input[k] = v.clone();
        }
        json!({ "id": id, "inputs": [input], "outputs": [{ "type": "http_ts", "id": "o" }] })
    };
    before["streams"] = json!([
        mk("a", json!({})),
        mk(
            "b",
            json!({ "descramble": { "type": "biss", "key": KEY12 } })
        ),
        mk("c", json!({ "descramble": { "type": "none" } })),
        mk("d", json!({ "address": "239.1.1.10" }))
    ]);
    before["streams"][3]["inputs"][0] = json!({ "id": "i", "type": "stream", "stream": "a" });
    let mut after = before.clone();
    after["descramble"] = json!({ "type": "cam", "cams": ["cam1"], "shift_ms": 100 });
    let d = diff(&config(&before), &config(&after));
    let restarted: Vec<&str> = d
        .streams
        .iter()
        .filter(|s| s.change == StreamChange::Restart)
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(restarted, ["a"], "{:?}", d.streams);
}

/// A softcam id in the global default follows a rename.
#[test]
fn a_global_default_follows_a_softcam_rename() {
    let mut c = with_global_cam();
    let places = gammity_config::rename_ids_json(&mut c, &[rename("cam1", "card")], true);
    assert_eq!(c["descramble"]["cams"], json!(["card"]));
    assert!(
        places.iter().any(|p| p == "descramble.cams[0]"),
        "{places:?}"
    );
    assert_valid(&c);
}

#[test]
fn the_global_default_reaches_inputs_without_their_own() {
    let c = with_global_cam();
    assert_valid(&c);
    assert_eq!(source_of(&c, 0), Some(("cam".into(), "global".into())));
    assert_eq!(source_of(&c, 1), Some(("cam".into(), "global".into())));
}

#[test]
fn the_chain_is_input_then_adapter_then_global() {
    let mut c = with_global_cam();
    c["adapters"][0]["descramble"] = json!({ "type": "biss", "key": KEY12 });
    assert_eq!(source_of(&c, 1), Some(("biss".into(), "adapter".into())));
    c["streams"][0]["inputs"][1]["descramble"] =
        json!({ "type": "biss_e", "esw": "0011223344556677", "id": "00112233445566" });
    assert_eq!(source_of(&c, 1), Some(("biss_e".into(), "input".into())));
    // The udp input has no adapter: it still takes the global default.
    assert_eq!(source_of(&c, 0), Some(("cam".into(), "global".into())));
}

#[test]
fn none_ends_the_chain() {
    let mut c = with_global_cam();
    c["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "none" });
    assert_valid(&c);
    assert_eq!(
        source_of(&c, 0),
        None,
        "an input opts out of the global default"
    );
    assert!(source_of(&c, 1).is_some());
    // An adapter opts its dvb inputs out; an input may still set its own.
    c["adapters"][0]["descramble"] = json!({ "type": "none" });
    assert_eq!(source_of(&c, 1), None);
    c["streams"][0]["inputs"][1]["descramble"] = json!({ "type": "biss", "key": KEY12 });
    assert_eq!(source_of(&c, 1), Some(("biss".into(), "input".into())));
}

#[test]
fn a_global_ci_default_only_reaches_dvb_inputs() {
    let mut c = with_global_cam();
    c["descramble"] = json!({ "type": "ci" });
    assert_valid(&c);
    assert_eq!(source_of(&c, 0), None, "ci makes no sense for a udp input");
    assert_eq!(source_of(&c, 1), Some(("ci".into(), "global".into())));
}

#[test]
fn the_global_default_is_validated() {
    let mut c = with_global_cam();
    c["descramble"] = json!({ "type": "cam", "cams": ["nope"] });
    assert!(
        errors(&c).iter().any(|i| i.path == "descramble.cams[0]"),
        "{:?}",
        errors(&c)
    );
    c["descramble"] = json!({ "type": "biss", "key": "12" });
    assert!(
        errors(&c).iter().any(|i| i.path == "descramble.key"),
        "{:?}",
        errors(&c)
    );
}

#[test]
fn a_changed_global_default_restarts_the_streams_that_take_it() {
    let before = with_global_cam();
    let mut after = before.clone();
    after["descramble"] = json!({ "type": "none" });
    let d = diff(&config(&before), &config(&after));
    assert!(
        d.streams.iter().any(|s| s.change == StreamChange::Restart),
        "{:?}",
        d.streams
    );
    // An input of its own does not care.
    let mut own = before;
    own["streams"][0]["inputs"] = json!([
        { "id": "udp", "type": "udp", "address": "239.1.1.1", "port": 5000,
          "descramble": { "type": "biss", "key": KEY12 } }
    ]);
    let mut own_after = own.clone();
    own_after["descramble"] = json!({ "type": "none" });
    let d = diff(&config(&own), &config(&own_after));
    assert!(
        d.streams.iter().all(|s| s.change != StreamChange::Restart),
        "{:?}",
        d.streams
    );
}

#[test]
fn an_input_own_descramble_wins_over_the_adapter_default() {
    let mut c = with_adapter_cam(Some(1));
    c["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "biss", "key": KEY12 });
    assert_valid(&c);
    let cfg = config(&c);
    let input = &cfg.streams[0].inputs[0];
    assert!(matches!(
        cfg.input_descramble(input),
        Some(gammity_config::model::Descramble::Biss(_))
    ));
}

#[test]
fn a_whole_transponder_input_with_an_adapter_softcam_default_is_warned_about() {
    let c = with_adapter_cam(None);
    assert_valid(&c);
    let found = warnings(&c);
    assert!(
        found
            .iter()
            .any(|w| w.path == "streams[0].inputs[0].adapter" && w.message.contains("pnr")),
        "{found:?}"
    );
}
