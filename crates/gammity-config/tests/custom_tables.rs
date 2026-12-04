//! Custom PSI/SI tables: parsing and validation on streams and multiplexes.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::parse_value;
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base};

fn stream_with(tables: Value, psi: Value) -> Value {
    let mut c = base();
    let mut psi = psi;
    psi["custom_tables"] = tables;
    c["streams"][0]["processing"] = json!({ "psi": psi });
    c
}

const BAT: &str = r#"{ "name": "Bouquet", "table": { "type": "bat", "bouquet_id": 5,
    "descriptors": [{ "type": "bouquet_name", "bouquet_name": "B" }] } }"#;

fn bat() -> Value {
    serde_json::from_str(BAT).unwrap()
}

#[test]
fn a_custom_table_parses_and_round_trips() {
    let c = stream_with(
        json!([bat(), { "pid": 256, "hex": ["80f00d0001c10000aabbccdd00000000"] }]),
        json!({}),
    );
    assert_valid(&c);
    let config = parse_value(&c).unwrap();
    let tables = &config.streams[0].processing.psi.custom_tables;
    assert_eq!(tables.len(), 2);
    let out = serde_json::to_value(&config).unwrap();
    let back = &out["streams"][0]["processing"]["psi"]["custom_tables"];
    assert_eq!(back[0]["table"]["type"], "bat");
    assert!(back[0].get("enabled").is_none(), "defaults are omitted");
    assert!(back[0].get("mode").is_none());
}

#[test]
fn encoding_problems_have_a_precise_path() {
    let c = stream_with(
        json!([{ "table": { "type": "sdt", "actual": false, "transport_stream_id": 1, "original_network_id": 1,
            "services": [{ "service_id": 1, "descriptors": [{ "type": "short_event", "language_code": "english" }] }] } }]),
        json!({}),
    );
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].table.services[0].descriptors[0].language_code",
        "three-letter",
    );
    let c = stream_with(json!([{ "pid": 300, "hex": ["80f0ff0001"] }]), json!({}));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].hex[0]",
        "section_length",
    );
    let c = stream_with(
        json!([{ "table": { "type": "pmt", "program_number": 9 } }]),
        json!({}),
    );
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].pid",
        "required",
    );
}

#[test]
fn generated_tables_are_only_replaced_on_request() {
    let sdt = json!({ "type": "sdt", "transport_stream_id": 1, "original_network_id": 1 });
    let c = stream_with(json!([{ "table": sdt }]), json!({}));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].mode",
        "replace",
    );
    let c = stream_with(json!([{ "table": sdt, "mode": "replace" }]), json!({}));
    assert_valid(&c);
    // A TDT is only generated with tdt = generate.
    let tdt = json!({ "type": "tdt" });
    let c = stream_with(
        json!([{ "table": tdt, "mode": "replace" }]),
        json!({ "tdt": "drop" }),
    );
    assert_warning(
        &c,
        "streams[0].processing.psi.custom_tables[0].mode",
        "replaces nothing",
    );
    let c = stream_with(json!([{ "table": tdt }]), json!({ "tdt": "generate" }));
    assert_error(&c, "streams[0].processing.psi.custom_tables[0].mode", "TDT");
}

#[test]
fn pid_rules() {
    // A table on PID 0 that is not a PAT.
    let c = stream_with(json!([{ "pid": 0, "table": { "type": "cat" } }]), json!({}));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].pid",
        "PID 0",
    );
    // The NIT of the input passes on PID 16.
    let nit = json!({ "type": "nit", "network_id": 1 });
    let c = stream_with(json!([{ "table": nit }]), json!({ "nit": "pass" }));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].pid",
        "psi.nit",
    );
    let c = stream_with(json!([{ "table": nit }]), json!({}));
    assert_valid(&c);
    // TDT pass is the default: PID 20 is taken.
    let c = stream_with(json!([{ "table": { "type": "tot" } }]), json!({}));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[0].pid",
        "psi.tdt",
    );
    // A standard table on another PID is allowed with a warning.
    let c = stream_with(json!([{ "pid": 300, "table": nit }]), json!({}));
    assert_warning(
        &c,
        "streams[0].processing.psi.custom_tables[0].pid",
        "normally sent on PID 16",
    );
}

#[test]
fn the_same_table_twice_is_refused() {
    let c = stream_with(json!([bat(), bat()]), json!({}));
    assert_error(
        &c,
        "streams[0].processing.psi.custom_tables[1]",
        "same table",
    );
    // A disabled copy does not count.
    let mut off = bat();
    off["enabled"] = json!(false);
    let c = stream_with(json!([bat(), off]), json!({}));
    assert_valid(&c);
}

#[test]
fn passthrough_streams_take_no_custom_tables() {
    let c = stream_with(json!([bat()]), json!({ "mode": "passthrough" }));
    assert_error(&c, "streams[0].processing.psi.custom_tables", "regenerate");
}

fn mux(tables: Value) -> Value {
    let mut c = base();
    c["multiplexes"] = json!([{
        "id": "m", "tsid": 1, "onid": 1, "network_id": 1, "network_name": "N", "bitrate_kbps": 10000,
        "services": [{ "stream": "a", "service_id": 1 }],
        "custom_tables": tables
    }]);
    c
}

#[test]
fn multiplex_rules() {
    assert_valid(&mux(json!([bat()])));
    // The NIT is generated by default.
    let nit = json!({ "type": "nit", "network_id": 1 });
    assert_error(
        &mux(json!([{ "table": nit }])),
        "multiplexes[0].custom_tables[0].mode",
        "NIT",
    );
    assert_valid(&mux(json!([{ "table": nit, "mode": "replace" }])));
    // The merged EIT owns PID 18.
    let eit = json!({ "type": "eit", "actual": false, "service_id": 9, "transport_stream_id": 9, "original_network_id": 9 });
    assert_error(
        &mux(json!([{ "table": eit }])),
        "multiplexes[0].custom_tables[0].pid",
        "merged EIT",
    );
    // PID blocks of the services (auto from 0x100, 16 PIDs each).
    let ait = json!({ "type": "ait", "application_type": 16 });
    assert_error(
        &mux(json!([{ "pid": 260, "table": ait }])),
        "multiplexes[0].custom_tables[0].pid",
        "PID block",
    );
    assert_valid(&mux(json!([{ "pid": 4000, "table": ait }])));
}
