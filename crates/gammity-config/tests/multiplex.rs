//! Multiplex configuration: parsing, every validation rule (a good and a bad case), canonical
//! serialization and the diff table of the design addendum (MUX-AD-11).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use std::path::PathBuf;

use gammity_config::{
    Config, MuxChange, ServiceChange, diff, load_file, load_str, parse_value, validate,
};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
}

/// A valid config with stream `a` and one multiplex `m1` with one service.
fn mux_base() -> Value {
    let mut c = base();
    c["multiplexes"] = json!([mux(
        "m1",
        1001,
        38000,
        json!([{ "stream": "a", "service_id": 101 }])
    )]);
    c
}

fn mux(id: &str, tsid: u16, bitrate_kbps: u32, services: Value) -> Value {
    json!({
        "id": id,
        "tsid": tsid,
        "onid": 8720,
        "network_id": 8720,
        "network_name": "Example Net",
        "bitrate_kbps": bitrate_kbps,
        "services": services
    })
}

fn m(config: &mut Value, index: usize) -> &mut Value {
    &mut config["multiplexes"][index]
}

fn config(value: &Value) -> Config {
    parse_value(value).unwrap()
}

#[test]
fn base_multiplex_is_valid_without_warnings() {
    let c = mux_base();
    assert_valid(&c);
    let loaded = gammity_config::load_str(&c.to_string()).expect("valid");
    assert!(
        loaded
            .warnings
            .iter()
            .all(|w| !w.to_string().contains("not started yet")),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn unknown_fields_and_unknown_delivery_types_do_not_parse() {
    let mut c = mux_base();
    m(&mut c, 0)["surprise"] = json!(1);
    assert!(parse_value(&c).is_err());

    let mut c = mux_base();
    m(&mut c, 0)["nit"] = json!({ "delivery": { "type": "dvb_x", "frequency_khz": 1 } });
    assert!(parse_value(&c).is_err());

    let mut c = mux_base();
    m(&mut c, 0)["services"][0]["surprise"] = json!(true);
    assert!(parse_value(&c).is_err());
}

#[test]
fn required_fields_have_no_default() {
    for key in ["tsid", "onid", "bitrate_kbps", "services"] {
        let mut c = mux_base();
        m(&mut c, 0).as_object_mut().unwrap().remove(key);
        assert!(parse_value(&c).is_err(), "{key} must be required");
    }
}

#[test]
fn multiplex_id_rules() {
    let mut c = mux_base();
    m(&mut c, 0)["id"] = json!("Bad Id");
    assert_error(&c, "multiplexes[0].id", "invalid id");

    let mut c = mux_base();
    let second = mux(
        "m1",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 101 }]),
    );
    c["multiplexes"].as_array_mut().unwrap().push(second);
    assert_error(&c, "multiplexes[1].id", "also appears in multiplexes[0]");

    // The id namespace is shared with the streams.
    let mut c = mux_base();
    m(&mut c, 0)["id"] = json!("a");
    assert_error(&c, "multiplexes[0].id", "also a stream id");
}

#[test]
fn services_are_required_and_must_reference_streams() {
    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([]);
    assert_error(&c, "multiplexes[0].services", "at least one service");

    let mut c = mux_base();
    m(&mut c, 0)["services"][0]["stream"] = json!("nope");
    assert_error(&c, "multiplexes[0].services[0].stream", "is not a stream");

    let mut c = mux_base();
    c["streams"][0]["enabled"] = json!(false);
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].services[0].stream", "disabled");
}

#[test]
fn service_ids_and_programs_are_unique_within_a_multiplex() {
    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101 },
        { "stream": "a", "pnr": 2, "service_id": 101 }
    ]);
    assert_error(
        &c,
        "multiplexes[0].services[1].service_id",
        "also appears in multiplexes[0].services[0]",
    );

    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101 },
        { "stream": "a", "pnr": 1, "service_id": 102 }
    ]);
    assert_error(&c, "multiplexes[0].services[1].stream", "already used");

    // Another program of the same stream is fine, and so is the same stream in a second mux.
    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101 },
        { "stream": "a", "pnr": 2, "service_id": 102 }
    ]);
    let other = mux(
        "m2",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 101 }]),
    );
    c["multiplexes"].as_array_mut().unwrap().push(other);
    assert_valid(&c);

    let mut c = mux_base();
    m(&mut c, 0)["services"][0]["service_id"] = json!(0);
    assert_error(&c, "multiplexes[0].services[0].service_id", "at least 1");
}

#[test]
fn lcn_is_unique_within_the_network_and_fits_the_flavour() {
    let mut c = mux_base();
    m(&mut c, 0)["services"][0]["lcn"] = json!(5);
    let mut other = mux(
        "m2",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 201, "lcn": 5 }]),
    );
    other["network_id"] = json!(8720);
    c["multiplexes"].as_array_mut().unwrap().push(other);
    assert_error(
        &c,
        "multiplexes[1].services[0].lcn",
        "already used by multiplexes[0].services[0]",
    );

    // A different network may reuse the number.
    m(&mut c, 1)["network_id"] = json!(9000);
    assert_valid(&c);

    // Within one multiplex.
    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101, "lcn": 7 },
        { "stream": "a", "pnr": 2, "service_id": 102, "lcn": 7 }
    ]);
    assert_error(&c, "multiplexes[0].services[1].lcn", "already used");

    // A disabled multiplex does not take numbers.
    let mut c = mux_base();
    m(&mut c, 0)["services"][0]["lcn"] = json!(5);
    let mut other = mux(
        "m2",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 201, "lcn": 5 }]),
    );
    other["enabled"] = json!(false);
    c["multiplexes"].as_array_mut().unwrap().push(other);
    assert_valid(&c);

    // Ranges per flavour.
    for (flavour, lcn, ok) in [
        ("eacem", 1023, true),
        ("eacem", 1024, false),
        ("nordig_v1", 1024, true),
        ("nordig_v1", 16383, true),
        ("nordig_v1", 16384, false),
        ("nordig_v2", 1023, true),
        ("nordig_v2", 1024, false),
        ("eacem", 0, false),
    ] {
        let mut c = mux_base();
        m(&mut c, 0)["nit"] = json!({ "lcn": flavour });
        m(&mut c, 0)["services"][0]["lcn"] = json!(lcn);
        if ok {
            assert_valid(&c);
        } else {
            assert_error(&c, "multiplexes[0].services[0].lcn", "must be");
        }
    }
}

#[test]
fn lcn_that_is_not_broadcast_is_a_warning() {
    let mut c = mux_base();
    m(&mut c, 0)["nit"] = json!({ "lcn": "none" });
    m(&mut c, 0)["services"][0]["lcn"] = json!(3);
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].services[0].lcn", "not broadcast");

    let mut c = mux_base();
    m(&mut c, 0)["nit"] = json!({ "mode": "off" });
    m(&mut c, 0)["services"][0]["lcn"] = json!(3);
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].services[0].lcn", "not broadcast");
}

#[test]
fn network_identity_rules() {
    // The same network_id must have the same name.
    let mut c = mux_base();
    let mut other = mux(
        "m2",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 101 }]),
    );
    other["network_name"] = json!("Other Name");
    c["multiplexes"].as_array_mut().unwrap().push(other);
    assert_error(&c, "multiplexes[1].network_name", "has one name");

    // (onid, tsid) is unique, also against a disabled multiplex.
    let mut c = mux_base();
    let mut other = mux(
        "m2",
        1001,
        38000,
        json!([{ "stream": "a", "service_id": 101 }]),
    );
    other["enabled"] = json!(false);
    c["multiplexes"].as_array_mut().unwrap().push(other);
    assert_error(&c, "multiplexes[1].tsid", "already used by multiplexes[0]");

    // network_id and network_name are required for a generated NIT, not without one.
    let mut c = mux_base();
    m(&mut c, 0).as_object_mut().unwrap().remove("network_id");
    m(&mut c, 0).as_object_mut().unwrap().remove("network_name");
    assert_error(&c, "multiplexes[0].network_id", "required");
    assert_error(&c, "multiplexes[0].network_name", "required");
    m(&mut c, 0)["nit"] = json!({ "mode": "off" });
    assert_valid(&c);

    for key in ["tsid", "onid"] {
        let mut c = mux_base();
        m(&mut c, 0)[key] = json!(0);
        assert_error(&c, &format!("multiplexes[0].{key}"), "at least 1");
    }
}

#[test]
fn bitrate_and_delay_ranges() {
    for (bitrate, ok) in [
        (999, false),
        (1000, false),
        (38000, true),
        (1_000_001, false),
    ] {
        let mut c = mux_base();
        m(&mut c, 0)["bitrate_kbps"] = json!(bitrate);
        let found = errors(&c);
        // 1000 kbit/s is in range but cannot carry the default EIT budget.
        let range_error = found
            .iter()
            .any(|i| i.path == "multiplexes[0].bitrate_kbps" && i.message.contains("between"));
        assert_eq!(
            !range_error,
            (1000..=1_000_000).contains(&bitrate),
            "{bitrate}"
        );
        if ok {
            assert_valid(&c);
        }
    }
    for (delay, ok) in [(99, false), (100, true), (2000, true), (2001, false)] {
        let mut c = mux_base();
        m(&mut c, 0)["delay_ms"] = json!(delay);
        if ok {
            assert_valid(&c);
        } else {
            assert_error(&c, "multiplexes[0].delay_ms", "between 100 and 2000");
        }
    }
}

#[test]
fn si_intervals_and_eit_budget() {
    let mut c = mux_base();
    m(&mut c, 0)["si"] = json!({ "pat_interval_ms": 9 });
    assert_error(
        &c,
        "multiplexes[0].si.pat_interval_ms",
        "between 10 and 10000",
    );
    let mut c = mux_base();
    m(&mut c, 0)["si"] = json!({ "nit_interval_ms": 10001 });
    assert_error(
        &c,
        "multiplexes[0].si.nit_interval_ms",
        "between 10 and 10000",
    );
    let mut c = mux_base();
    m(&mut c, 0)["si"] = json!({ "nit_interval_ms": 2000, "sdt_interval_ms": 500 });
    assert_valid(&c);
    let mut c = mux_base();
    m(&mut c, 0)["eit"] = json!({ "max_kbps": 0 });
    assert_error(&c, "multiplexes[0].eit.max_kbps", "at least 1");
}

#[test]
fn fixed_si_overhead_stays_under_a_fifth_of_the_bitrate() {
    // 2 Mbit/s with the default 500 kbit/s EIT budget is 25% overhead.
    let mut c = mux_base();
    m(&mut c, 0)["bitrate_kbps"] = json!(2000);
    assert_error(&c, "multiplexes[0].bitrate_kbps", "exceeds 20%");

    // A smaller EIT budget makes it fit.
    m(&mut c, 0)["eit"] = json!({ "max_kbps": 100 });
    assert_valid(&c);

    // A shorter PMT interval grows the overhead: 60 services at 10 ms.
    let mut c = mux_base();
    let services: Vec<Value> = (1..=60)
        .map(|i| json!({ "stream": "a", "pnr": i, "service_id": 100 + i }))
        .collect();
    m(&mut c, 0)["services"] = json!(services);
    m(&mut c, 0)["bitrate_kbps"] = json!(400_000);
    assert_valid(&c);
    m(&mut c, 0)["si"] = json!({ "pmt_interval_ms": 10 });
    m(&mut c, 0)["bitrate_kbps"] = json!(40_000);
    assert_error(&c, "multiplexes[0].bitrate_kbps", "exceeds 20%");
}

#[test]
fn low_bitrate_per_service_is_a_warning() {
    let mut c = mux_base();
    m(&mut c, 0)["bitrate_kbps"] = json!(10_000);
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101 },
        { "stream": "a", "pnr": 2, "service_id": 102 },
        { "stream": "a", "pnr": 3, "service_id": 103 },
        { "stream": "a", "pnr": 4, "service_id": 104 },
        { "stream": "a", "pnr": 5, "service_id": 105 },
        { "stream": "a", "pnr": 6, "service_id": 106 }
    ]);
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].bitrate_kbps", "per service");
}

#[test]
fn passthrough_stream_without_pnr_is_a_warning() {
    let mut c = mux_base();
    c["streams"][0]["processing"] = json!({ "psi": { "mode": "passthrough" } });
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].services[0].pnr", "set pnr");
    m(&mut c, 0)["services"][0]["pnr"] = json!(1);
    assert!(
        !warnings(&c)
            .iter()
            .any(|i| i.path == "multiplexes[0].services[0].pnr")
    );
}

#[test]
fn pid_settings_and_blocks() {
    for (key, value, ok) in [
        ("start", 31, false),
        ("start", 32, true),
        ("start", 0x1EF0, true),
        ("start", 0x1F00, false),
        ("block", 16, true),
        ("block", 32, true),
        ("block", 64, true),
        ("block", 8, false),
        ("block", 128, false),
    ] {
        let mut c = mux_base();
        m(&mut c, 0)["pids"] = json!({ key: value });
        if ok {
            assert_valid(&c);
        } else {
            assert_error(&c, &format!("multiplexes[0].pids.{key}"), "must be");
        }
    }

    // pid_base bounds.
    for (base_pid, ok) in [
        (31, false),
        (32, true),
        (0x1EF0, true),
        (0x1EF1, false),
        (0x1F00, false),
    ] {
        let mut c = mux_base();
        m(&mut c, 0)["services"][0]["pid_base"] = json!(base_pid);
        if ok {
            assert_valid(&c);
        } else {
            assert_error(&c, "multiplexes[0].services[0].pid_base", "");
        }
    }

    // Explicit blocks must not overlap each other.
    let mut c = mux_base();
    m(&mut c, 0)["services"] = json!([
        { "stream": "a", "pnr": 1, "service_id": 101, "pid_base": 512 },
        { "stream": "a", "pnr": 2, "service_id": 102, "pid_base": 520 }
    ]);
    assert_error(&c, "multiplexes[0].services[1].pid_base", "overlaps");
    m(&mut c, 0)["services"][1]["pid_base"] = json!(528);
    assert_valid(&c);

    // Preserve mode ignores pid_base (warning), and has no blocks to run out of.
    let mut c = mux_base();
    m(&mut c, 0)["pids"] = json!({ "mode": "preserve" });
    m(&mut c, 0)["services"][0]["pid_base"] = json!(512);
    assert_valid(&c);
    assert_warning(&c, "multiplexes[0].services[0].pid_base", "ignored");
}

#[test]
fn services_must_fit_in_the_pid_range() {
    // 0x1E00..0x1F00 holds four blocks of 64.
    let services = |n: u16| -> Value {
        json!(
            (1..=n)
                .map(|i| json!({ "stream": "a", "pnr": i, "service_id": 100 + i }))
                .collect::<Vec<_>>()
        )
    };
    let mut c = mux_base();
    m(&mut c, 0)["pids"] = json!({ "start": 0x1E00, "block": 64 });
    m(&mut c, 0)["services"] = services(4);
    assert_valid(&c);
    m(&mut c, 0)["services"] = services(5);
    assert_error(&c, "multiplexes[0].services", "only 4 blocks of 64");

    // An explicit block inside the range takes a slot away.
    m(&mut c, 0)["services"] = services(4);
    m(&mut c, 0)["services"][0]["pid_base"] = json!(0x1E00);
    assert_valid(&c);
    m(&mut c, 0)["services"][0]["pid_base"] = json!(0x1E00 + 16);
    assert_error(&c, "multiplexes[0].services", "only 2 blocks");
}

#[test]
fn delivery_ranges() {
    let delivery = |d: Value| -> Value {
        let mut c = mux_base();
        m(&mut c, 0)["nit"] = json!({ "delivery": d });
        c
    };
    let path = "multiplexes[0].nit.delivery";

    let cable = json!({ "type": "dvb_c", "frequency_khz": 378_000, "symbol_rate_kbd": 6900,
        "modulation": "qam256", "fec_inner": "auto" });
    assert_valid(&delivery(cable.clone()));
    for (key, value) in [
        ("frequency_khz", 0),
        ("frequency_khz", 10_000_000),
        ("symbol_rate_kbd", 0),
        ("symbol_rate_kbd", 1_000_000),
    ] {
        let mut d = cable.clone();
        d[key] = json!(value);
        assert_error(&delivery(d), &format!("{path}.{key}"), "between");
    }

    let sat = json!({ "type": "dvb_s2", "frequency_khz": 11_727_250, "orbital_position": 19.2,
        "west_east": "east", "polarization": "horizontal", "symbol_rate_kbd": 27_500,
        "modulation": "8psk", "roll_off": "0.25", "fec_inner": "3/4" });
    assert_valid(&delivery(sat.clone()));
    for (key, value, needle) in [
        ("frequency_khz", json!(11_727_255), "multiple of 10"),
        ("frequency_khz", json!(0), "between"),
        ("orbital_position", json!(180.5), "between 0 and 180"),
        ("orbital_position", json!(19.25), "steps of 0.1"),
        ("orbital_position", json!(-1.0), "between 0 and 180"),
        ("symbol_rate_kbd", json!(0), "between"),
        ("modulation", json!("16qam"), "DVB-S2"),
    ] {
        let mut d = sat.clone();
        d[key] = value;
        assert_error(&delivery(d), &format!("{path}.{key}"), needle);
    }
    // DVB-S: QPSK and 0.35 only.
    let mut d = sat.clone();
    d["type"] = json!("dvb_s");
    let c = delivery(d);
    assert_error(&c, &format!("{path}.modulation"), "DVB-S supports only");
    assert_error(&c, &format!("{path}.roll_off"), "always uses 0.35");
    let mut d = sat;
    d["type"] = json!("dvb_s");
    d["modulation"] = json!("qpsk");
    d["roll_off"] = json!("0.35");
    assert_valid(&delivery(d));

    let terrestrial = json!({ "type": "dvb_t", "frequency_khz": 474_000, "bandwidth_mhz": 8,
        "constellation": "64qam", "code_rate": "2/3", "guard_interval": "1/8",
        "transmission_mode": "8k" });
    assert_valid(&delivery(terrestrial.clone()));
    for bandwidth in [4, 9] {
        let mut d = terrestrial.clone();
        d["bandwidth_mhz"] = json!(bandwidth);
        assert_error(
            &delivery(d),
            &format!("{path}.bandwidth_mhz"),
            "5, 6, 7 or 8",
        );
    }
    let mut d = terrestrial;
    d["frequency_khz"] = json!(0);
    assert_error(&delivery(d), &format!("{path}.frequency_khz"), "between");

    // A delivery descriptor is useless without a NIT.
    let mut c = delivery(cable);
    m(&mut c, 0)["nit"]["mode"] = json!("off");
    assert_valid(&c);
    assert_warning(&c, path, "ignored");
}

#[test]
fn raw_nit_descriptors_are_checked() {
    for (text, ok) in [
        ("5F0400000028", true),
        ("5f 04 00 00 00 28", true),
        ("", false),
        ("5F04", false),
        ("5F0400000028FF", false),
        ("zz", false),
        ("5F0", false),
        ("5F", false),
    ] {
        let mut c = mux_base();
        m(&mut c, 0)["nit"] = json!({ "descriptors": [text] });
        if ok {
            assert_valid(&c);
        } else {
            let found = errors(&c);
            assert!(
                found
                    .iter()
                    .any(|i| i.path == "multiplexes[0].nit.descriptors[0]"),
                "{text:?}: {found:?}"
            );
        }
    }
}

#[test]
fn time_offset_rules() {
    let tot = |value: Value| {
        let mut c = mux_base();
        m(&mut c, 0)["time"] = json!({ "tot": value });
        c
    };
    assert_valid(&tot(
        json!({ "country": "NLD", "timezone": "Europe/Amsterdam" }),
    ));
    assert_valid(&tot(
        json!({ "country": "BRA", "timezone": "America/Sao_Paulo", "region_id": 2 }),
    ));
    assert_error(
        &tot(json!({ "country": "NL", "timezone": "Europe/Amsterdam" })),
        "multiplexes[0].time.tot.country",
        "3 uppercase letters",
    );
    assert_error(
        &tot(json!({ "country": "nld", "timezone": "Europe/Amsterdam" })),
        "multiplexes[0].time.tot.country",
        "3 uppercase letters",
    );
    assert_error(
        &tot(json!({ "country": "NLD", "timezone": "Mars/Olympus" })),
        "multiplexes[0].time.tot.timezone",
        "unknown time zone",
    );
    assert_error(
        &tot(json!({ "country": "NLD", "timezone": "Europe/Amsterdam", "region_id": 64 })),
        "multiplexes[0].time.tot.region_id",
        "between 0 and 63",
    );
}

#[test]
fn resolve_on_a_multiplex_output_is_an_error() {
    // Only srt (caller) of the multiplex output types has `resolve`.
    let mut c = mux_base();
    c["hooks"] = json!({ "endpoints": [
        { "type": "output_resolve", "id": "vault", "url": "http://127.0.0.1:9/" }
    ] });
    m(&mut c, 0)["outputs"] = json!([
        { "id": "s", "type": "srt", "mode": "caller", "host": "push.example.net",
          "port": 9000, "resolve": { "hook": "vault" } }
    ]);
    assert_error(
        &c,
        "multiplexes[0].outputs[0].resolve",
        "is not supported in a multiplex",
    );
}

#[test]
fn outputs_are_limited_and_checked() {
    let mut c = mux_base();
    m(&mut c, 0)["outputs"] = json!([
        { "id": "u", "type": "udp", "address": "239.10.0.1", "port": 1234 },
        { "id": "h", "type": "http_ts" },
        { "id": "s", "type": "srt", "mode": "listener", "port": 9000 }
    ]);
    assert_valid(&c);

    for kind in ["hls", "dash", "icecast", "preview"] {
        let mut c = mux_base();
        m(&mut c, 0)["outputs"] = json!([{ "id": "x", "type": kind }]);
        assert_error(
            &c,
            "multiplexes[0].outputs[0].type",
            "not supported in a multiplex",
        );
    }

    let mut c = mux_base();
    m(&mut c, 0)["outputs"] = json!([
        { "id": "u", "type": "udp", "address": "239.10.0.1", "port": 1234, "cbr_kbps": 38000 }
    ]);
    assert_error(&c, "multiplexes[0].outputs[0].cbr_kbps", "sets the pace");

    let mut c = mux_base();
    m(&mut c, 0)["outputs"] = json!([
        { "id": "x", "type": "http_ts" },
        { "id": "x", "type": "udp", "address": "239.10.0.1", "port": 1234 }
    ]);
    assert_error(&c, "multiplexes[0].outputs[1].id", "also appears");

    // The existing per-output rules apply.
    let mut c = mux_base();
    m(&mut c, 0)["outputs"] =
        json!([{ "id": "u", "type": "udp", "address": "239.10.0.1", "port": 0 }]);
    assert_error(&c, "multiplexes[0].outputs[0].port", "port 0");
}

#[test]
fn output_targets_and_paths_are_unique_across_streams_and_multiplexes() {
    // UDP destination shared with a stream.
    let mut c = mux_base();
    c["streams"][0]["outputs"] = json!([
        { "id": "u", "type": "udp", "address": "239.10.0.1", "port": 1234 }
    ]);
    m(&mut c, 0)["outputs"] = json!([
        { "id": "u", "type": "udp", "address": "239.10.0.1", "port": 1234 }
    ]);
    assert_error(
        &c,
        "multiplexes[0].outputs[0].port",
        "already used by streams[0].outputs[0]",
    );

    // The default play path of the multiplex collides with a custom stream path.
    let mut c = mux_base();
    c["streams"][0]["outputs"] = json!([{ "id": "h", "type": "http_ts", "path": "/play/m1" }]);
    m(&mut c, 0)["outputs"] = json!([{ "id": "h", "type": "http_ts" }]);
    assert_error(
        &c,
        "multiplexes[0].outputs[0].path",
        "already used by streams[0]",
    );

    // Two multiplexes sharing an SRT listener port.
    let mut c = mux_base();
    let other = mux(
        "m2",
        1002,
        38000,
        json!([{ "stream": "a", "service_id": 101 }]),
    );
    c["multiplexes"].as_array_mut().unwrap().push(other);
    for i in 0..2 {
        m(&mut c, i)["outputs"] =
            json!([{ "id": "s", "type": "srt", "mode": "listener", "port": 9000 }]);
    }
    assert_error(&c, "multiplexes[1].outputs[0].port", "SRT port 9000");

    // A disabled multiplex does not take the destination.
    m(&mut c, 1)["enabled"] = json!(false);
    assert_valid(&c);
}

#[test]
fn full_example_loads_and_serialization_is_canonical() {
    let loaded = load_file(example("multiplex.json")).unwrap();
    assert_eq!(loaded.config.multiplexes.len(), 2);
    assert!(loaded.warnings.iter().all(|w| !w.is_error()));
    let first = loaded.config.to_canonical_json();
    let reloaded = load_str(&first).unwrap().config;
    assert_eq!(reloaded, loaded.config);
    assert_eq!(reloaded.to_canonical_json(), first);
    // Defaults are not written.
    for default_key in [
        "\"delay_ms\"",
        "\"tdt\"",
        "\"visible\"",
        "\"enabled\"",
        "\"charset\"",
    ] {
        assert!(!first.contains(default_key), "{default_key} in:\n{first}");
    }
}

#[test]
fn canonical_json_of_a_fully_specified_multiplex_is_byte_identical() {
    let input = json!({
        "id": "full",
        "name": "Full",
        "description": "d",
        "tags": ["a"],
        "enabled": false,
        "tsid": 7,
        "onid": 8,
        "network_id": 9,
        "network_name": "N",
        "provider": "P",
        "charset": "iso6937",
        "bitrate_kbps": 20000,
        "delay_ms": 300,
        "pids": { "mode": "preserve", "start": 512, "block": 32 },
        "si": { "pat_interval_ms": 50, "pmt_interval_ms": 60, "sdt_interval_ms": 700, "nit_interval_ms": 3000 },
        "nit": {
            "scope": "self", "lcn": "nordig_v2",
            "delivery": { "type": "dvb_s2", "frequency_khz": 11_727_250, "orbital_position": 19.2,
                "west_east": "west", "polarization": "vertical", "symbol_rate_kbd": 27_500,
                "modulation": "8psk", "roll_off": "0.20", "fec_inner": "9/10" },
            "descriptors": ["5F0400000029"]
        },
        "eit": { "max_kbps": 250 },
        "time": { "tdt": false, "tot": { "country": "NLD", "timezone": "Europe/Amsterdam", "region_id": 3 } },
        "services": [{
            "stream": "a", "pnr": 4, "service_id": 12, "lcn": 5, "visible": false, "name": "S",
            "provider": "Q", "type": 25, "pid_base": 600, "eit": "pass"
        }],
        "outputs": [{ "id": "h", "type": "http_ts" }]
    });
    let mut value = base();
    value["multiplexes"] = json!([input]);
    let parsed = parse_value(&value).unwrap();
    let back = serde_json::to_value(&parsed.multiplexes[0]).unwrap();
    assert_eq!(back, input);

    // Every delivery type survives a roundtrip.
    for delivery in [
        json!({ "type": "dvb_c", "frequency_khz": 378_000, "symbol_rate_kbd": 6900,
            "modulation": "qam64", "fec_inner": "7/8" }),
        json!({ "type": "dvb_s", "frequency_khz": 12_000_000, "orbital_position": 0.8,
            "west_east": "west", "polarization": "left", "symbol_rate_kbd": 30_000,
            "modulation": "auto", "fec_inner": "none" }),
        json!({ "type": "dvb_t", "frequency_khz": 474_000, "bandwidth_mhz": 7,
            "constellation": "16qam", "code_rate": "5/6", "guard_interval": "1/32",
            "transmission_mode": "4k" }),
    ] {
        let mut v = base();
        v["multiplexes"] = json!([{
            "id": "m", "tsid": 1, "onid": 2, "bitrate_kbps": 38000,
            "nit": { "mode": "off", "delivery": delivery },
            "services": [{ "stream": "a", "service_id": 1 }]
        }]);
        let parsed = parse_value(&v).unwrap();
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["multiplexes"],
            v["multiplexes"]
        );
    }
}

// ---- diff ----

/// Two multiplexes of one network plus an unrelated one, to see who is affected by a change.
fn diff_base() -> Value {
    let mut c = base();
    c["multiplexes"] = json!([
        {
            "id": "m1", "tsid": 1, "onid": 10, "network_id": 5, "network_name": "N",
            "bitrate_kbps": 38000,
            "services": [
                { "stream": "a", "pnr": 1, "service_id": 101, "lcn": 1 },
                { "stream": "a", "pnr": 2, "service_id": 102, "lcn": 2 }
            ],
            "outputs": [{ "id": "h", "type": "http_ts" }]
        },
        {
            "id": "m2", "tsid": 2, "onid": 10, "network_id": 5, "network_name": "N",
            "bitrate_kbps": 38000,
            "services": [{ "stream": "a", "pnr": 1, "service_id": 201, "lcn": 3 }]
        },
        {
            "id": "m3", "tsid": 3, "onid": 10, "network_id": 6, "network_name": "Other",
            "bitrate_kbps": 38000,
            "services": [{ "stream": "a", "pnr": 1, "service_id": 301, "lcn": 4 }]
        }
    ]);
    c
}

fn change_of(
    id: &str,
    edit: impl FnOnce(&mut Value),
) -> (MuxChange, bool, Vec<(u16, ServiceChange)>) {
    let old = diff_base();
    let mut new = old.clone();
    edit(&mut new);
    let (old, new) = (config(&old), config(&new));
    assert!(
        validate(&new).iter().all(|i| !i.is_error()),
        "{:?}",
        validate(&new)
    );
    let d = diff(&old, &new);
    let md = d.multiplex(id).unwrap().clone();
    (
        md.change,
        md.outputs_changed,
        md.services
            .iter()
            .map(|s| (s.service_id, s.change))
            .collect(),
    )
}

#[test]
fn identical_configs_have_no_multiplex_changes() {
    let c = config(&diff_base());
    let d = diff(&c, &c.clone());
    assert!(d.is_empty());
    assert_eq!(d.multiplexes.len(), 3);
    assert!(
        d.multiplexes
            .iter()
            .all(|m| m.change == MuxChange::Unchanged)
    );
    assert_eq!(d.changed_multiplexes().count(), 0);
}

#[test]
fn meta_changes_only_update_meta() {
    for edit in [
        |c: &mut Value| c["multiplexes"][0]["name"] = json!("New"),
        |c: &mut Value| c["multiplexes"][0]["description"] = json!("d"),
        |c: &mut Value| c["multiplexes"][0]["tags"] = json!(["x"]),
        |c: &mut Value| c["multiplexes"][0]["play"] = json!({ "require": "none" }),
    ] {
        let (change, outputs, services) = change_of("m1", edit);
        assert_eq!(change, MuxChange::UpdateMeta);
        assert!(!outputs);
        assert!(services.is_empty());
    }
    // And it does not touch the rest of the network.
    let (change, _, _) = change_of("m2", |c| c["multiplexes"][0]["name"] = json!("New"));
    assert_eq!(change, MuxChange::Unchanged);
}

#[test]
fn outputs_reconcile() {
    let (change, outputs, _) = change_of("m1", |c| {
        c["multiplexes"][0]["outputs"] = json!([
            { "id": "h", "type": "http_ts" },
            { "id": "u", "type": "udp", "address": "239.10.0.1", "port": 1234 }
        ]);
    });
    assert_eq!(change, MuxChange::ReconcileOutputs);
    assert!(outputs);
    // The network does not care about outputs.
    let (change, _, _) = change_of("m2", |c| {
        c["multiplexes"][0]["outputs"] = json!([]);
    });
    assert_eq!(change, MuxChange::Unchanged);
}

#[test]
fn clock_and_pid_changes_restart_only_that_multiplex() {
    for edit in [
        |c: &mut Value| c["multiplexes"][0]["bitrate_kbps"] = json!(40000),
        |c: &mut Value| c["multiplexes"][0]["delay_ms"] = json!(500),
        |c: &mut Value| c["multiplexes"][0]["pids"] = json!({ "start": 1024 }),
        |c: &mut Value| c["multiplexes"][0]["pids"] = json!({ "block": 32 }),
        |c: &mut Value| c["multiplexes"][0]["pids"] = json!({ "mode": "preserve" }),
    ] {
        let (change, _, _) = change_of("m1", edit);
        assert_eq!(change, MuxChange::Restart);
        // Neither the bitrate nor the PIDs are in the NIT: the network stays as it is.
        let (peer, _, _) = change_of("m2", edit);
        assert_eq!(peer, MuxChange::Unchanged);
    }
}

#[test]
fn table_fields_update_live() {
    for edit in [
        |c: &mut Value| c["multiplexes"][0]["tsid"] = json!(11),
        |c: &mut Value| c["multiplexes"][0]["onid"] = json!(11),
        |c: &mut Value| c["multiplexes"][0]["provider"] = json!("P"),
        |c: &mut Value| c["multiplexes"][0]["charset"] = json!("iso6937"),
        |c: &mut Value| c["multiplexes"][0]["si"] = json!({ "sdt_interval_ms": 300 }),
        |c: &mut Value| c["multiplexes"][0]["nit"] = json!({ "lcn": "nordig_v1" }),
        |c: &mut Value| c["multiplexes"][0]["nit"] = json!({ "scope": "self" }),
        |c: &mut Value| c["multiplexes"][0]["eit"] = json!({ "max_kbps": 200 }),
        |c: &mut Value| c["multiplexes"][0]["time"] = json!({ "tdt": false }),
    ] {
        let (change, _, services) = change_of("m1", edit);
        assert_eq!(change, MuxChange::UpdateLive);
        assert!(services.is_empty());
    }
}

#[test]
fn network_changes_update_every_multiplex_that_lists_the_network() {
    // m1 renames the network: m2 (same network_id, scope network) rebuilds its NIT; m3 does not.
    // (The names of one network must agree, so both are renamed.)
    let rename = |c: &mut Value| {
        c["multiplexes"][0]["network_name"] = json!("Renamed");
        c["multiplexes"][1]["network_name"] = json!("Renamed");
    };
    assert_eq!(change_of("m1", rename).0, MuxChange::UpdateLive);
    assert_eq!(change_of("m2", rename).0, MuxChange::UpdateLive);
    assert_eq!(change_of("m3", rename).0, MuxChange::Unchanged);

    // A new LCN in m1 reaches m2 only.
    let lcn = |c: &mut Value| c["multiplexes"][0]["services"][0]["lcn"] = json!(9);
    assert_eq!(change_of("m1", lcn).0, MuxChange::UpdateLive);
    assert_eq!(change_of("m2", lcn).0, MuxChange::UpdateLive);
    assert_eq!(change_of("m3", lcn).0, MuxChange::Unchanged);

    // A peer with scope "self" does not list the network.
    let own = |c: &mut Value| {
        c["multiplexes"][1]["nit"] = json!({ "scope": "self" });
        c["multiplexes"][0]["services"][0]["lcn"] = json!(9);
    };
    assert_eq!(change_of("m2", own).0, MuxChange::UpdateLive); // its own scope changed
    let old = config(&{
        let mut c = diff_base();
        c["multiplexes"][1]["nit"] = json!({ "scope": "self" });
        c
    });
    let mut new_value = diff_base();
    new_value["multiplexes"][1]["nit"] = json!({ "scope": "self" });
    new_value["multiplexes"][0]["services"][0]["lcn"] = json!(9);
    let d = diff(&old, &config(&new_value));
    assert_eq!(d.multiplex("m2").unwrap().change, MuxChange::Unchanged);

    // A restart keeps the outputs-changed flag of a multiplex that is also refreshed.
    let (change, outputs, _) = change_of("m2", |c| {
        c["multiplexes"][0]["services"][0]["lcn"] = json!(9);
        c["multiplexes"][1]["outputs"] = json!([{ "id": "h", "type": "http_ts" }]);
    });
    assert_eq!(change, MuxChange::UpdateLive);
    assert!(outputs);
}

#[test]
fn adding_removing_and_disabling_a_multiplex_refreshes_the_network() {
    let old = config(&diff_base());

    let mut removed = diff_base();
    removed["multiplexes"].as_array_mut().unwrap().remove(0);
    let d = diff(&old, &config(&removed));
    assert_eq!(d.multiplex("m1").unwrap().change, MuxChange::Removed);
    assert_eq!(d.multiplex("m2").unwrap().change, MuxChange::UpdateLive);
    assert_eq!(d.multiplex("m3").unwrap().change, MuxChange::Unchanged);
    // Removals come first.
    assert_eq!(d.multiplexes[0].id, "m1");

    let mut disabled = diff_base();
    disabled["multiplexes"][0]["enabled"] = json!(false);
    let d = diff(&old, &config(&disabled));
    assert_eq!(d.multiplex("m1").unwrap().change, MuxChange::Removed);
    assert_eq!(d.multiplex("m2").unwrap().change, MuxChange::UpdateLive);

    // And back: enabling is an addition.
    let d = diff(&config(&disabled), &old);
    assert_eq!(d.multiplex("m1").unwrap().change, MuxChange::Added);
    assert!(d.multiplex("m1").unwrap().outputs_changed);
    assert_eq!(d.multiplex("m2").unwrap().change, MuxChange::UpdateLive);
    assert_eq!(d.multiplex("m3").unwrap().change, MuxChange::Unchanged);
    assert!(!d.is_empty());

    // A multiplex that is disabled in both configs is not listed.
    let both = diff(&config(&disabled), &config(&disabled));
    assert!(both.multiplex("m1").is_none());
    assert!(both.is_empty());
}

#[test]
fn service_changes_are_reported_per_service() {
    // Added and removed.
    let (change, _, services) = change_of("m1", |c| {
        let list = c["multiplexes"][0]["services"].as_array_mut().unwrap();
        list.remove(1);
        list.push(json!({ "stream": "a", "pnr": 3, "service_id": 103, "lcn": 8 }));
    });
    assert_eq!(change, MuxChange::UpdateLive);
    assert_eq!(
        services,
        [(102, ServiceChange::Removed), (103, ServiceChange::Added)]
    );

    // SI-only fields.
    for edit in [
        |c: &mut Value| c["multiplexes"][0]["services"][0]["name"] = json!("N"),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["provider"] = json!("P"),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["type"] = json!(2),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["lcn"] = json!(20),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["visible"] = json!(false),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["eit"] = json!("off"),
    ] {
        let (change, _, services) = change_of("m1", edit);
        assert_eq!(change, MuxChange::UpdateLive);
        assert_eq!(services, [(101, ServiceChange::UpdatedSi)]);
    }

    // Fields that rebuild the service.
    for edit in [
        |c: &mut Value| c["multiplexes"][0]["services"][0]["pnr"] = json!(9),
        |c: &mut Value| c["multiplexes"][0]["services"][0]["pid_base"] = json!(1024),
    ] {
        let (change, _, services) = change_of("m1", edit);
        assert_eq!(change, MuxChange::UpdateLive);
        assert_eq!(services, [(101, ServiceChange::Replaced)]);
    }

    // A new service_id is a removal plus an addition.
    let (_, _, services) = change_of("m1", |c| {
        c["multiplexes"][0]["services"][0]["service_id"] = json!(111);
    });
    assert_eq!(
        services,
        [(101, ServiceChange::Removed), (111, ServiceChange::Added)]
    );

    // Reordering alone rebuilds the tables but changes no service.
    let (change, _, services) = change_of("m1", |c| {
        c["multiplexes"][0]["services"]
            .as_array_mut()
            .unwrap()
            .reverse();
    });
    assert_eq!(change, MuxChange::UpdateLive);
    assert!(services.is_empty());
}

#[test]
fn the_strongest_change_wins() {
    let (change, outputs, services) = change_of("m1", |c| {
        c["multiplexes"][0]["name"] = json!("x");
        c["multiplexes"][0]["outputs"] = json!([]);
        c["multiplexes"][0]["services"][0]["name"] = json!("y");
        c["multiplexes"][0]["bitrate_kbps"] = json!(40000);
    });
    assert_eq!(change, MuxChange::Restart);
    assert!(outputs);
    assert_eq!(services, [(101, ServiceChange::UpdatedSi)]);
}

#[test]
fn streams_are_unaffected_by_multiplex_changes() {
    let old = config(&diff_base());
    let mut value = diff_base();
    value["multiplexes"][0]["bitrate_kbps"] = json!(40000);
    let d = diff(&old, &config(&value));
    assert!(d.changed_streams().next().is_none());
    assert!(d.sections.is_empty());
    assert!(!d.is_empty());
}
