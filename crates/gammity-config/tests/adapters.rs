//! DVB adapters: the config shape, one test per validation rule, the diff, the example.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use std::path::PathBuf;

use gammity_config::diff::adapter_change;
use gammity_config::model::{Fec, Input, Tune, parse_hex_command};
use gammity_config::{
    AdapterChange, Config, Section, SectionAction, diff, load_file, load_str, parse_value,
};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors};

/// The valid Astra-style satellite adapter of the plan.
fn sat() -> Value {
    json!({
        "id": "a1",
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 }
    })
}

/// `base()` with one adapter (the first of `adapters`) and no other changes.
fn with(adapter: Value) -> Value {
    let mut c = base();
    c["adapters"] = json!([adapter]);
    c
}

/// A satellite adapter with `f` applied to it.
fn sat_with(f: impl FnOnce(&mut Value)) -> Value {
    let mut a = sat();
    f(&mut a);
    with(a)
}

/// The parse error (path and message) of a config that must not parse.
fn parse_error(config: &Value) -> (String, String) {
    let issues = parse_value(config).unwrap_err().issues();
    (issues[0].path.clone(), issues[0].message.clone())
}

#[test]
fn the_plan_example_is_valid() {
    let mut c = with(json!({
        "id": "a1", "name": "Astra 19.2E 11778 V", "adapter": 0,
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 },
        "lnb": { "type": "universal" },
        "diseqc": { "committed": 1 }
    }));
    c["streams"][0]["inputs"] =
        json!([{ "id": "sat", "type": "dvb", "adapter": "a1", "pnr": 101 }]);
    assert_valid(&c);
}

#[test]
fn one_valid_adapter_per_system() {
    for tune in [
        json!({ "system": "dvbs", "frequency_mhz": 10744, "polarization": "h", "symbol_rate": 22000, "fec": "3/4" }),
        json!({ "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500,
                "modulation": "8psk", "rolloff": "35", "pilot": "on", "fec": "9/10",
                "stream_id": 3, "pls": { "mode": "root", "code": 1 } }),
        json!({ "system": "dvbt", "frequency_mhz": 474, "bandwidth_mhz": 8, "modulation": "qam64",
                "fec": "2/3", "transmission_mode": "8k", "guard_interval": "1/8", "hierarchy": "none" }),
        json!({ "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 1.7, "modulation": "qam256",
                "fec": "3/5", "transmission_mode": "32k", "guard_interval": "19/128", "plp_id": 1 }),
        json!({ "system": "dvbc", "frequency_mhz": 346, "symbol_rate": 6875, "modulation": "qam256",
                "fec": "none", "annex": "b" }),
    ] {
        let c = with(json!({ "id": "x", "tune": tune }));
        assert_valid(&c);
    }
}

#[test]
fn defaults_are_omitted_when_serializing() {
    let config = parse_value(&sat_with(|_| {})).unwrap();
    let text = config.to_canonical_json();
    for absent in [
        "pid_filter",
        "max_filters",
        "lock_timeout_s",
        "enabled",
        "fec",
        "rolloff",
    ] {
        assert!(
            !text.contains(absent),
            "{absent} should be omitted:\n{text}"
        );
    }
    let again: Config = serde_json::from_str(&text).unwrap();
    assert_eq!(again, config);
}

#[test]
fn adapter_ids_must_be_valid_and_unique() {
    for bad in ["", "Has Upper", "-lead", &"x".repeat(65)] {
        assert_error(
            &sat_with(|a| a["id"] = json!(bad)),
            "adapters[0].id",
            "invalid id",
        );
    }
    let mut c = with(sat());
    let mut second = sat();
    second["adapter"] = json!(1);
    c["adapters"].as_array_mut().unwrap().push(second);
    assert_error(&c, "adapters[1].id", "also appears in adapters[0]");
}

#[test]
fn two_enabled_adapters_cannot_share_a_frontend() {
    let mut c = with(sat());
    c["adapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "a2", "tune": sat()["tune"] }));
    assert_error(&c, "adapters[1].frontend", "already used by adapters[0]");

    // A different frontend of the same card is fine.
    c["adapters"][1]["frontend"] = json!(1);
    assert_valid(&c);

    // A disabled adapter does not conflict.
    c["adapters"][1]["frontend"] = json!(0);
    c["adapters"][1]["enabled"] = json!(false);
    assert_valid(&c);
}

#[test]
fn two_enabled_adapters_cannot_share_a_device_path() {
    let mut c = with(sat());
    c["adapters"][0]["device_path"] = json!("/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2");
    c["adapters"].as_array_mut().unwrap().push(json!({
        "id": "a2", "device_path": "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2", "tune": sat()["tune"]
    }));
    assert_error(&c, "adapters[1].device_path", "already used by adapters[0]");

    // Two cards found by device_path may both carry the default adapter number.
    c["adapters"][1]["device_path"] = json!("/sys/devices/pci0000:00/0000:00:14.0/usb1/1-3");
    assert_valid(&c);
}

#[test]
fn adapters_of_one_multi_tuner_card_share_its_device_path() {
    let card = "/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0";
    let mut c = with(sat());
    c["adapters"][0]["device_path"] = json!(card);
    c["adapters"][0]["device_index"] = json!(0);
    c["adapters"].as_array_mut().unwrap().push(json!({
        "id": "a2", "device_path": card, "device_index": 1, "tune": sat()["tune"]
    }));
    assert_valid(&c);

    // The same index twice is the same tuner.
    c["adapters"][1]["device_index"] = json!(0);
    assert_error(
        &c,
        "adapters[1].device_index",
        "already used by adapters[0]",
    );

    // Without an index the adapter number picks the card's adapter (older configs).
    for a in c["adapters"].as_array_mut().unwrap() {
        a.as_object_mut().unwrap().remove("device_index");
    }
    c["adapters"][0]["adapter"] = json!(24);
    c["adapters"][1]["adapter"] = json!(26);
    assert_valid(&c);
    c["adapters"][1]["adapter"] = json!(24);
    assert_error(&c, "adapters[1].device_path", "set device_index");
}

#[test]
fn device_index_needs_a_device_path() {
    assert_error(
        &sat_with(|a| a["device_index"] = json!(2)),
        "adapters[0].device_index",
        "requires device_path",
    );
    assert_error(
        &sat_with(|a| {
            a["device_path"] = json!("/sys/devices/x");
            a["device_index"] = json!(64);
        }),
        "adapters[0].device_index",
        "",
    );
}

#[test]
fn device_path_must_be_an_absolute_path() {
    for bad in ["", "sys/devices/x", "/sys/dev\nices"] {
        assert_error(
            &sat_with(|a| a["device_path"] = json!(bad)),
            "adapters[0].device_path",
            "absolute",
        );
    }
}

#[test]
fn device_numbers_and_limits_are_checked() {
    assert_error(
        &sat_with(|a| a["adapter"] = json!(64)),
        "adapters[0].adapter",
        "between 0 and 63",
    );
    assert_error(
        &sat_with(|a| a["frontend"] = json!(64)),
        "adapters[0].frontend",
        "between 0 and 63",
    );
    assert_error(
        &sat_with(|a| a["max_filters"] = json!(0)),
        "adapters[0].max_filters",
        "between 1 and 256",
    );
    assert_error(
        &sat_with(|a| a["dvr_buffer_kb"] = json!(8)),
        "adapters[0].dvr_buffer_kb",
        "between 64",
    );
    assert_error(
        &sat_with(|a| a["lock_timeout_s"] = json!(0)),
        "adapters[0].lock_timeout_s",
        "between 1",
    );
    assert_error(
        &sat_with(|a| a["relock_grace_s"] = json!(601)),
        "adapters[0].relock_grace_s",
        "between 0",
    );
    assert_error(
        &sat_with(|a| a["no_data_restart_s"] = json!(0)),
        "adapters[0].no_data_restart_s",
        "between 1",
    );
    assert_error(
        &sat_with(|a| a["name"] = json!("")),
        "adapters[0].name",
        "must not be empty",
    );
}

#[test]
fn satellite_intermediate_frequency_is_checked() {
    // 10744 H: low band (below 11700), IF = 10744 - 9750 = 994 MHz: fine.
    let ok = sat_with(|a| {
        a["tune"] = json!({ "system": "dvbs", "frequency_mhz": 10744, "polarization": "h", "symbol_rate": 22000 });
    });
    assert_valid(&ok);

    // 11700 sits exactly on the switch frequency: high band, IF = 1100 MHz.
    assert_valid(&sat_with(|a| a["tune"]["frequency_mhz"] = json!(11700)));

    // 12700 with a universal LNB: IF = 2100: fine; 12800: 2200 MHz, too high.
    assert_valid(&sat_with(|a| a["tune"]["frequency_mhz"] = json!(12700)));
    let c = sat_with(|a| a["tune"]["frequency_mhz"] = json!(12800));
    assert_error(
        &c,
        "adapters[0].tune.frequency_mhz",
        "intermediate frequency 2200 MHz",
    );

    // 10600 low band: IF = 850 MHz, too low; the message names the computed IF.
    let c = sat_with(|a| a["tune"]["frequency_mhz"] = json!(10600));
    assert_error(
        &c,
        "adapters[0].tune.frequency_mhz",
        "intermediate frequency 850 MHz is outside 950-2150",
    );

    // A fractional frequency is reported with decimals.
    let c = sat_with(|a| a["tune"]["frequency_mhz"] = json!(10600.5));
    assert_error(&c, "adapters[0].tune.frequency_mhz", "850.5 MHz");

    // C-band: 3840 MHz with LOF 5150 gives an inverted IF of 1310 MHz.
    let c = sat_with(|a| {
        a["tune"]["frequency_mhz"] = json!(3840);
        a["lnb"] = json!({ "type": "c_band" });
    });
    assert_valid(&c);
    // 4400 MHz lies outside the C-band window: IF = 750 MHz.
    let c = sat_with(|a| {
        a["tune"]["frequency_mhz"] = json!(4400);
        a["lnb"] = json!({ "type": "c_band" });
    });
    assert_error(
        &c,
        "adapters[0].tune.frequency_mhz",
        "intermediate frequency 750 MHz",
    );

    // A single LNB with its own LOF.
    let c = sat_with(|a| {
        a["tune"]["frequency_mhz"] = json!(10950);
        a["lnb"] = json!({ "type": "single", "lof1": 9750 });
    });
    assert_valid(&c);
}

#[test]
fn symbol_rate_ranges() {
    assert_error(
        &sat_with(|a| a["tune"]["symbol_rate"] = json!(999)),
        "adapters[0].tune.symbol_rate",
        "between 1000 and 72000",
    );
    assert_error(
        &sat_with(|a| a["tune"]["symbol_rate"] = json!(72001)),
        "adapters[0].tune.symbol_rate",
        "between 1000 and 72000",
    );
    assert_valid(&sat_with(|a| a["tune"]["symbol_rate"] = json!(1000)));
    assert_valid(&sat_with(|a| a["tune"]["symbol_rate"] = json!(72000)));

    let cable = |rate: u32| {
        with(
            json!({ "id": "c", "tune": { "system": "dvbc", "frequency_mhz": 346, "symbol_rate": rate } }),
        )
    };
    assert_error(
        &cable(869),
        "adapters[0].tune.symbol_rate",
        "between 870 and 7200",
    );
    assert_error(
        &cable(7201),
        "adapters[0].tune.symbol_rate",
        "between 870 and 7200",
    );
    assert_valid(&cable(870));
    assert_valid(&cable(7200));
}

#[test]
fn terrestrial_and_cable_frequency_ranges() {
    let terr = |system: &str, f: f64| {
        with(json!({ "id": "t", "tune": { "system": system, "frequency_mhz": f } }))
    };
    for system in ["dvbt", "dvbt2"] {
        assert_error(
            &terr(system, 41.9),
            "adapters[0].tune.frequency_mhz",
            "between 42 and 870",
        );
        assert_error(
            &terr(system, 870.5),
            "adapters[0].tune.frequency_mhz",
            "between 42 and 870",
        );
        assert_valid(&terr(system, 42.0));
        assert_valid(&terr(system, 870.0));
    }
    let cable = |f: f64| {
        with(
            json!({ "id": "c", "tune": { "system": "dvbc", "frequency_mhz": f, "symbol_rate": 6875 } }),
        )
    };
    assert_error(
        &cable(41.0),
        "adapters[0].tune.frequency_mhz",
        "between 42 and 1002",
    );
    assert_error(
        &cable(1003.0),
        "adapters[0].tune.frequency_mhz",
        "between 42 and 1002",
    );
    assert_valid(&cable(1002.0));
}

#[test]
fn bandwidth_depends_on_the_system() {
    let t = |system: &str, bw: f64| {
        with(
            json!({ "id": "t", "tune": { "system": system, "frequency_mhz": 500, "bandwidth_mhz": bw } }),
        )
    };
    for bw in [5.0, 6.0, 7.0, 8.0] {
        assert_valid(&t("dvbt", bw));
        assert_valid(&t("dvbt2", bw));
    }
    assert_error(
        &t("dvbt", 1.7),
        "adapters[0].tune.bandwidth_mhz",
        "must be one of 5, 6, 7, 8 for dvbt",
    );
    assert_error(
        &t("dvbt", 10.0),
        "adapters[0].tune.bandwidth_mhz",
        "for dvbt",
    );
    assert_valid(&t("dvbt2", 1.7));
    assert_valid(&t("dvbt2", 10.0));
    assert_error(
        &t("dvbt2", 9.0),
        "adapters[0].tune.bandwidth_mhz",
        "1.7, 5, 6, 7, 8, 10 for dvbt2",
    );
}

#[test]
fn modes_and_code_rates_depend_on_the_system() {
    let t = |system: &str, key: &str, value: &str| {
        let mut tune = json!({ "system": system, "frequency_mhz": 500 });
        tune[key] = json!(value);
        with(json!({ "id": "t", "tune": tune }))
    };
    assert_error(
        &t("dvbt", "modulation", "qam256"),
        "adapters[0].tune.modulation",
        "only available with dvbt2",
    );
    assert_valid(&t("dvbt2", "modulation", "qam256"));
    assert_error(
        &t("dvbt", "transmission_mode", "32k"),
        "adapters[0].tune.transmission_mode",
        "not available with dvbt",
    );
    assert_error(
        &t("dvbt", "transmission_mode", "1k"),
        "adapters[0].tune.transmission_mode",
        "dvbt",
    );
    assert_valid(&t("dvbt", "transmission_mode", "4k"));
    assert_error(
        &t("dvbt2", "transmission_mode", "4k"),
        "adapters[0].tune.transmission_mode",
        "dvbt2",
    );
    assert_valid(&t("dvbt2", "transmission_mode", "16k"));
    assert_error(
        &t("dvbt", "guard_interval", "19/128"),
        "adapters[0].tune.guard_interval",
        "dvbt",
    );
    assert_valid(&t("dvbt2", "guard_interval", "19/256"));
    assert_error(
        &t("dvbt", "fec", "3/5"),
        "adapters[0].tune.fec",
        "\"3/5\" is not available with dvbt",
    );
    assert_valid(&t("dvbt2", "fec", "3/5"));

    // Satellite code rates.
    let s = |system: &str, fec: &str| {
        with(
            json!({ "id": "s", "tune": { "system": system, "frequency_mhz": 11778,
            "polarization": "v", "symbol_rate": 27500, "fec": fec } }),
        )
    };
    assert_error(
        &s("dvbs", "9/10"),
        "adapters[0].tune.fec",
        "not available with dvbs",
    );
    assert_valid(&s("dvbs2", "9/10"));
    assert_error(
        &s("dvbs2", "none"),
        "adapters[0].tune.fec",
        "not available with dvbs2",
    );

    // Cable takes only auto or none.
    let c = with(
        json!({ "id": "c", "tune": { "system": "dvbc", "frequency_mhz": 346,
        "symbol_rate": 6875, "fec": "3/4" } }),
    );
    assert_error(&c, "adapters[0].tune.fec", "not available with dvbc");
}

#[test]
fn lnb_and_diseqc_are_only_for_satellite_systems() {
    for tune in [
        json!({ "system": "dvbt", "frequency_mhz": 500 }),
        json!({ "system": "dvbt2", "frequency_mhz": 500 }),
        json!({ "system": "dvbc", "frequency_mhz": 346, "symbol_rate": 6875 }),
    ] {
        let mut a = json!({ "id": "x", "tune": tune, "lnb": { "type": "universal" } });
        assert_error(
            &with(a.clone()),
            "adapters[0].lnb",
            "only allowed with dvbs and dvbs2",
        );
        a.as_object_mut().unwrap().remove("lnb");
        a["diseqc"] = json!({ "committed": 1 });
        assert_error(
            &with(a),
            "adapters[0].diseqc",
            "only allowed with dvbs and dvbs2",
        );
    }
}

#[test]
fn pls_only_exists_on_dvbs2_and_plp_id_only_on_dvbt2() {
    let c = sat_with(|a| {
        a["tune"]["system"] = json!("dvbs");
        a["tune"]["pls"] = json!({ "mode": "gold", "code": 5 });
    });
    let (path, message) = parse_error(&c);
    assert_eq!(path, "adapters[0].tune.pls");
    assert!(message.contains("pls"), "{message}");

    let c =
        with(json!({ "id": "t", "tune": { "system": "dvbt", "frequency_mhz": 500, "plp_id": 1 } }));
    let (path, _) = parse_error(&c);
    assert_eq!(path, "adapters[0].tune.plp_id");
    assert_valid(&with(
        json!({ "id": "t", "tune": { "system": "dvbt2", "frequency_mhz": 500, "plp_id": 1 } }),
    ));

    // lnb and diseqc keys do not belong in `tune`.
    let c = sat_with(|a| a["tune"]["lnb"] = json!({}));
    assert_eq!(parse_error(&c).0, "adapters[0].tune.lnb");
}

#[test]
fn pls_code_range() {
    let c = sat_with(|a| a["tune"]["pls"] = json!({ "mode": "root", "code": 262_144 }));
    assert_error(&c, "adapters[0].tune.pls.code", "between 0 and 262143");
    assert_valid(&sat_with(|a| {
        a["tune"]["pls"] = json!({ "mode": "gold", "code": 262_143 })
    }));
    // Root 0 is not a state of the scrambler; gold 0 is fine.
    let c = sat_with(|a| a["tune"]["pls"] = json!({ "mode": "root", "code": 0 }));
    assert_error(
        &c,
        "adapters[0].tune.pls.code",
        "root code 0 does not exist",
    );
    assert_valid(&sat_with(|a| {
        a["tune"]["pls"] = json!({ "mode": "gold", "code": 0 })
    }));
}

#[test]
fn the_schema_tags_the_tuning_by_system() {
    let schema = gammity_config::json_schema();
    let tune = &schema["$defs"]["Tune"]["oneOf"];
    let systems: Vec<&str> = tune
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["properties"]["system"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(systems, ["dvbs", "dvbs2", "dvbt", "dvbt2", "dvbc"]);
    // `pls` exists on dvbs2 only, `plp_id` on dvbt2 only.
    let has = |i: usize, key: &str| tune[i]["properties"].get(key).is_some();
    assert!(has(1, "pls") && !has(0, "pls") && !has(2, "pls"));
    assert!(has(3, "plp_id") && !has(2, "plp_id"));
    // No other keys are allowed in any of them.
    for variant in tune.as_array().unwrap() {
        assert_eq!(variant["additionalProperties"], false);
    }
    // The reserved `adapters` section is typed now.
    assert_eq!(
        schema["properties"]["adapters"]["items"]["$ref"],
        "#/$defs/Adapter"
    );
}

#[test]
fn wrong_types_report_the_exact_path() {
    let c = sat_with(|a| a["tune"]["symbol_rate"] = json!("fast"));
    assert_eq!(parse_error(&c).0, "adapters[0].tune.symbol_rate");
    let c = sat_with(|a| a["tune"]["system"] = json!("atsc"));
    assert_eq!(parse_error(&c).0, "adapters[0].tune.system");
    let c = sat_with(|a| {
        a["tune"]
            .as_object_mut()
            .unwrap()
            .remove("polarization")
            .map(drop)
            .unwrap()
    });
    let (path, message) = parse_error(&c);
    assert_eq!(path, "adapters[0].tune");
    assert!(message.contains("polarization"), "{message}");
}

#[test]
fn lnb_rules() {
    // Single needs lof1.
    let c = sat_with(|a| a["lnb"] = json!({ "type": "single" }));
    assert_error(&c, "adapters[0].lnb.lof1", "required for a single LNB");

    // A high band needs a universal LNB.
    let c = sat_with(|a| a["lnb"] = json!({ "type": "single", "lof1": 9750, "lof2": 10600 }));
    assert_error(&c, "adapters[0].lnb.lof2", "universal");
    let c = sat_with(|a| a["lnb"] = json!({ "type": "c_band", "slof": 4000 }));
    assert_error(&c, "adapters[0].lnb.slof", "universal");

    // Explicit LOFs override the universal defaults.
    assert_valid(&sat_with(|a| {
        a["lnb"] = json!({ "lof1": 9750, "lof2": 10600, "slof": 11700, "tone": "on", "voltage": "18", "high_voltage": true });
    }));
    assert_error(
        &sat_with(|a| a["lnb"] = json!({ "lof1": -1 })),
        "adapters[0].lnb.lof1",
        "positive",
    );
}

#[test]
fn diseqc_rules() {
    assert_error(
        &sat_with(|a| a["diseqc"] = json!({ "committed": 5 })),
        "adapters[0].diseqc.committed",
        "between 1 and 4",
    );
    assert_error(
        &sat_with(|a| a["diseqc"] = json!({ "committed": 0 })),
        "adapters[0].diseqc.committed",
        "between 1 and 4",
    );
    assert_error(
        &sat_with(|a| a["diseqc"] = json!({ "uncommitted": 17 })),
        "adapters[0].diseqc.uncommitted",
        "between 1 and 16",
    );
    assert_error(
        &sat_with(|a| a["diseqc"] = json!({ "repeats": 4 })),
        "adapters[0].diseqc.repeats",
        "between 0 and 3",
    );
    assert_valid(&sat_with(|a| {
        a["diseqc"] = json!({
            "committed": 4, "uncommitted": 16, "tone_burst": "b", "repeats": 3, "order": "committed_first"
        })
    }));

    // Raw commands: valid hex of 3 to 6 bytes.
    for bad in [
        "",
        "E0",
        "E0 10",
        "E0 10 38 F0 00 00 00",
        "E0 10 3",
        "E0 10 3G",
    ] {
        let c = sat_with(|a| a["diseqc"] = json!({ "raw": [bad] }));
        assert_error(&c, "adapters[0].diseqc.raw[0]", "");
    }
    assert_valid(&sat_with(|a| {
        a["diseqc"] = json!({ "raw": ["E0 10 38 F0", "e01039f0", "E0 10 6B 00 00 00"] })
    }));

    // Raw replaces the computed commands.
    let c = sat_with(|a| a["diseqc"] = json!({ "raw": ["E0 10 38 F0"], "committed": 1 }));
    assert_error(
        &c,
        "adapters[0].diseqc.committed",
        "cannot be combined with raw",
    );
    let c = sat_with(|a| a["diseqc"] = json!({ "raw": ["E0 10 38 F0"], "uncommitted": 2 }));
    assert_error(
        &c,
        "adapters[0].diseqc.uncommitted",
        "cannot be combined with raw",
    );
    let c = sat_with(|a| a["diseqc"] = json!({ "raw": ["E0 10 38 F0"], "repeats": 1 }));
    assert_warning(&c, "adapters[0].diseqc.repeats", "ignored with raw");

    // DiSEqC needs voltage.
    let c = sat_with(|a| {
        a["lnb"] = json!({ "voltage": "off", "tone": "off" });
        a["diseqc"] = json!({ "committed": 1 });
    });
    assert_error(&c, "adapters[0].diseqc", "lnb.voltage");
    assert_valid(&sat_with(|a| {
        a["lnb"] = json!({ "voltage": "off", "tone": "off" })
    }));
}

#[test]
fn raw_command_parsing() {
    assert_eq!(
        parse_hex_command("E0 10 38 F0").unwrap(),
        [0xE0, 0x10, 0x38, 0xF0]
    );
    assert_eq!(
        parse_hex_command("e01038f1").unwrap(),
        [0xE0, 0x10, 0x38, 0xF1]
    );
    assert_eq!(
        parse_hex_command("  E0\t10 39 F5 ").unwrap(),
        [0xE0, 0x10, 0x39, 0xF5]
    );
    assert!(
        parse_hex_command("E0 10")
            .unwrap_err()
            .contains("3 to 6 bytes")
    );
    assert!(parse_hex_command("E0 10 3").unwrap_err().contains("even"));
    assert!(parse_hex_command("zz").unwrap_err().contains("hex digit"));
}

#[test]
fn pid_filter_values() {
    for value in ["auto", "on", "off"] {
        assert_valid(&sat_with(|a| a["pid_filter"] = json!(value)));
    }
    let c = sat_with(|a| a["pid_filter"] = json!("sometimes"));
    assert_eq!(parse_error(&c).0, "adapters[0].pid_filter");
    let c = sat_with(|a| {
        a["pid_filter"] = json!("off");
        a["max_filters"] = json!(10);
    });
    assert_warning(&c, "adapters[0].max_filters", "pid_filter");
}

// -- the dvb input ----------------------------------------------------------------------------

fn with_dvb_input(mut c: Value, adapter: &str) -> Value {
    c["streams"][0]["inputs"] =
        json!([{ "id": "d", "type": "dvb", "adapter": adapter, "pnr": 101 }]);
    c
}

#[test]
fn a_dvb_input_must_refer_to_an_existing_adapter() {
    assert_valid(&with_dvb_input(with(sat()), "a1"));

    let c = with_dvb_input(with(sat()), "nope");
    assert_error(
        &c,
        "streams[0].inputs[0].adapter",
        "\"nope\" is not a DVB adapter",
    );

    // With no adapters at all.
    let c = with_dvb_input(base(), "a1");
    assert_error(&c, "streams[0].inputs[0].adapter", "none is defined yet");
}

#[test]
fn a_dvb_input_on_a_disabled_adapter_is_a_warning() {
    let mut a = sat();
    a["enabled"] = json!(false);
    let c = with_dvb_input(with(a), "a1");
    assert_valid(&c);
    assert_warning(&c, "streams[0].inputs[0].adapter", "disabled");
}

#[test]
fn the_dvb_input_adapter_is_a_string() {
    let mut c = with(sat());
    c["streams"][0]["inputs"] = json!([{ "id": "d", "type": "dvb", "adapter": 0 }]);
    assert_eq!(parse_error(&c).0, "streams[0].inputs[0].adapter");
}

#[test]
fn a_dvb_input_without_pnr_takes_the_whole_transponder() {
    let mut c = with(sat());
    c["streams"][0]["inputs"] = json!([{ "id": "d", "type": "dvb", "adapter": "a1" }]);
    assert_valid(&c);
    let config = parse_value(&c).unwrap();
    assert!(matches!(&config.streams[0].inputs[0], Input::Dvb(i) if i.pnr.is_none()));
}

#[test]
fn adapters_roundtrip() {
    let config = parse_value(&sat_with(|a| {
        a["diseqc"] = json!({ "committed": 2, "tone_burst": "a", "raw": [] });
        a["tune"]["fec"] = json!("2/3");
    }))
    .unwrap();
    assert!(matches!(&config.adapters[0].tune, Some(Tune::Dvbs2(t)) if t.fec == Fec::R2_3));
    let text = config.to_canonical_json();
    assert!(text.contains("\"2/3\""));
    assert_eq!(serde_json::from_str::<Config>(&text).unwrap(), config);
}

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
}

#[test]
fn the_dvb_example_validates() {
    let loaded = load_file(example("dvb.json")).unwrap();
    assert_eq!(loaded.config.adapters.len(), 3);
    assert_eq!(loaded.config.streams.len(), 2);
    // The disabled cable adapter has no stream; the others are referenced.
    assert!(loaded.warnings.iter().all(|w| !w.is_error()));
    let text = loaded.config.to_canonical_json();
    assert_eq!(load_str(&text).unwrap().config, loaded.config);
}

// -- diff -------------------------------------------------------------------------------------

fn parse_config(adapters: Value) -> Config {
    let mut c = base();
    c["adapters"] = adapters;
    parse_value(&c).unwrap()
}

fn adapter_json(f: impl FnOnce(&mut Value)) -> Value {
    let mut a = json!({
        "id": "a1",
        "name": "one",
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 },
        "diseqc": { "committed": 1 }
    });
    f(&mut a);
    a
}

fn change_of(f: impl FnOnce(&mut Value)) -> Option<AdapterChange> {
    let old = parse_config(json!([adapter_json(|_| {})]));
    let new = parse_config(json!([adapter_json(f)]));
    diff(&old, &new).adapter("a1")
}

#[test]
fn identical_adapters_do_not_change() {
    let a = parse_config(json!([adapter_json(|_| {})]));
    let d = diff(&a, &a.clone());
    assert!(d.adapters.is_empty());
    assert!(d.is_empty());
    assert!(!d.sections.iter().any(|s| s.section == Section::Adapters));
}

#[test]
fn a_new_adapter_is_added_and_a_gone_one_is_removed() {
    let none = parse_config(json!([]));
    let one = parse_config(json!([adapter_json(|_| {})]));
    let added = diff(&none, &one);
    assert_eq!(added.adapter("a1"), Some(AdapterChange::Added));
    assert!(!added.is_empty());
    let section = added
        .sections
        .iter()
        .find(|s| s.section == Section::Adapters)
        .unwrap();
    assert_eq!(section.action, SectionAction::ReconcileAdapters);
    assert_eq!(section.fields, ["adapters[a1]"]);
    assert!(added.needs(SectionAction::ReconcileAdapters));

    assert_eq!(
        diff(&one, &none).adapter("a1"),
        Some(AdapterChange::Removed)
    );
}

#[test]
fn enabling_and_disabling_count_as_add_and_remove() {
    let on = parse_config(json!([adapter_json(|_| {})]));
    let off = parse_config(json!([adapter_json(|a| a["enabled"] = json!(false))]));
    assert_eq!(diff(&on, &off).adapter("a1"), Some(AdapterChange::Removed));
    assert_eq!(diff(&off, &on).adapter("a1"), Some(AdapterChange::Added));
    assert!(diff(&off, &off.clone()).adapters.is_empty());
}

#[test]
fn a_new_name_is_live() {
    assert_eq!(
        change_of(|a| a["name"] = json!("two")),
        Some(AdapterChange::Live)
    );
    assert_eq!(
        change_of(|a| a["max_filters"] = json!(32)),
        Some(AdapterChange::Live)
    );
}

#[test]
fn tuning_changes_retune_in_place() {
    for f in [
        (|a: &mut Value| a["tune"]["frequency_mhz"] = json!(11817)) as fn(&mut Value),
        |a| a["tune"]["symbol_rate"] = json!(30000),
        |a| a["tune"]["polarization"] = json!("h"),
        |a| a["lnb"] = json!({ "type": "universal", "tone": "off" }),
        |a| a["diseqc"] = json!({ "committed": 2 }),
        |a| a["diseqc"] = json!({ "committed": 1, "repeats": 1 }),
        |a| a["lock_timeout_s"] = json!(20),
        |a| a["relock_grace_s"] = json!(2),
        |a| a["no_data_restart_s"] = json!(30),
    ] {
        assert_eq!(change_of(f), Some(AdapterChange::Retune));
    }
}

#[test]
fn device_changes_restart_the_adapter() {
    for f in [
        (|a: &mut Value| a["adapter"] = json!(1)) as fn(&mut Value),
        |a| a["frontend"] = json!(1),
        |a| a["device_path"] = json!("/sys/devices/x"),
        |a| a["pid_filter"] = json!("off"),
        |a| a["dvr_buffer_kb"] = json!(8192),
    ] {
        assert_eq!(change_of(f), Some(AdapterChange::Restart));
    }
}

#[test]
fn restart_wins_over_retune_and_live() {
    let change = change_of(|a| {
        a["name"] = json!("two");
        a["tune"]["frequency_mhz"] = json!(11817);
        a["adapter"] = json!(2);
    });
    assert_eq!(change, Some(AdapterChange::Restart));
    let change = change_of(|a| {
        a["name"] = json!("two");
        a["tune"]["frequency_mhz"] = json!(11817);
    });
    assert_eq!(change, Some(AdapterChange::Retune));
}

#[test]
fn removals_come_first_and_new_adapters_keep_the_config_order() {
    let mk = |id: &str, adapter: u32| {
        json!({ "id": id, "adapter": adapter,
            "tune": { "system": "dvbt", "frequency_mhz": 500 } })
    };
    let old = parse_config(json!([mk("old", 0), mk("keep", 1)]));
    let new = parse_config(json!([mk("keep", 1), mk("n1", 2), mk("n2", 3)]));
    let d = diff(&old, &new);
    let order: Vec<_> = d
        .adapters
        .iter()
        .map(|a| (a.id.as_str(), a.change))
        .collect();
    assert_eq!(
        order,
        [
            ("old", AdapterChange::Removed),
            ("n1", AdapterChange::Added),
            ("n2", AdapterChange::Added)
        ]
    );
}

#[test]
fn adapter_change_is_none_for_equal_adapters() {
    let a = parse_config(json!([adapter_json(|_| {})]));
    assert_eq!(adapter_change(&a.adapters[0], &a.adapters[0].clone()), None);
}

#[test]
fn adapters_do_not_restart_streams() {
    let mut old = with(sat());
    old["streams"][0]["inputs"] =
        json!([{ "id": "d", "type": "dvb", "adapter": "a1", "pnr": 101 }]);
    let mut new = old.clone();
    new["adapters"][0]["tune"]["frequency_mhz"] = json!(11817);
    let d = diff(&parse_value(&old).unwrap(), &parse_value(&new).unwrap());
    assert_eq!(d.adapter("a1"), Some(AdapterChange::Retune));
    assert_eq!(d.stream("a"), Some(gammity_config::StreamChange::Unchanged));
}

#[test]
fn validation_errors_in_bulk_do_not_hide_each_other() {
    let mut c = with(sat());
    c["adapters"][0]["id"] = json!("BAD");
    c["adapters"][0]["tune"]["symbol_rate"] = json!(10);
    c["adapters"][0]["lnb"] = json!({ "type": "single" });
    let found = errors(&c);
    assert!(found.len() >= 3, "{found:?}");
}

fn ci_config() -> serde_json::Value {
    let mut c = support::base();
    c["multiplexes"] = serde_json::json!([{
        "id": "m1", "tsid": 1, "onid": 1, "bitrate_kbps": 38000, "network_id": 1, "network_name": "Test",
        "services": [{ "stream": "a", "service_id": 101 }]
    }]);
    c["adapters"] = serde_json::json!([{
        "id": "ci1", "type": "ci", "adapter": 2, "multiplex": "m1", "bitrate_mbps": 72,
        "ci": { "device": 0, "max_services": 3, "ca_delay_s": 1, "ts_node": "sec" }
    }]);
    c
}

#[test]
fn t2mi_on_an_adapter_and_on_network_inputs() {
    // Valid on a linux adapter; the plp defaults to 0 and is left out when written back.
    let c = sat_with(|a| a["t2mi"] = json!({ "pid": 4096 }));
    assert_valid(&c);
    let config = parse_value(&c).unwrap();
    let t = config.adapters[0].t2mi.unwrap();
    assert_eq!((t.pid, t.plp), (4096, 0));
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["adapters"][0]["t2mi"], json!({ "pid": 4096 }));

    // The PID range: 32 to 8190.
    for pid in [0, 31, 8191, 9000] {
        let c = sat_with(|a| a["t2mi"] = json!({ "pid": pid, "plp": 1 }));
        assert_error(&c, "adapters[0].t2mi.pid", "between 32 and 8190");
    }
    for pid in [32, 8190] {
        assert_valid(&sat_with(|a| a["t2mi"] = json!({ "pid": pid })));
    }
    // The plp is a byte and unknown keys are refused.
    let (path, _) = parse_error(&sat_with(|a| a["t2mi"] = json!({ "pid": 100, "plp": 256 })));
    assert!(path.contains("t2mi"), "{path}");
    let (path, _) = parse_error(&sat_with(|a| {
        a["t2mi"] = json!({ "pid": 100, "mode": "x" })
    }));
    assert!(path.contains("t2mi"), "{path}");

    // Network and file inputs take it as well; the others do not know the key.
    for input in [
        json!({ "id": "n", "type": "udp", "address": "239.255.1.1", "port": 5000 }),
        json!({ "id": "n", "type": "http", "url": "http://example.test/feed.ts" }),
        json!({ "id": "n", "type": "srt", "mode": "caller", "host": "198.51.100.7", "port": 9000 }),
        json!({ "id": "n", "type": "file", "path": "/srv/feed.ts" }),
    ] {
        let mut ok = base();
        let mut with_t2mi = input;
        with_t2mi["t2mi"] = json!({ "pid": 4096, "plp": 3 });
        ok["streams"][0]["inputs"] = json!([with_t2mi.clone()]);
        assert_valid(&ok);
        let config = parse_value(&ok).unwrap();
        let t = config.streams[0].inputs[0].t2mi().unwrap();
        assert_eq!((t.pid, t.plp), (4096, 3));

        with_t2mi["t2mi"]["pid"] = json!(5);
        let mut bad = base();
        bad["streams"][0]["inputs"] = json!([with_t2mi]);
        assert_error(&bad, "streams[0].inputs[0].t2mi.pid", "between 32 and 8190");
    }
    let mut hls = base();
    hls["streams"][0]["inputs"] = json!([{ "id": "h", "type": "hls", "url": "http://example.test/a.m3u8", "t2mi": { "pid": 100 } }]);
    assert!(parse_value(&hls).is_err(), "hls has no t2mi");
}

#[test]
fn t2mi_is_not_allowed_on_a_ci_adapter() {
    let mut c = ci_config();
    c["adapters"][0]["t2mi"] = json!({ "pid": 4096 });
    assert_error(&c, "adapters[0].t2mi", "not allowed on a ci adapter");
}

#[test]
fn a_changed_t2mi_setting_retunes_the_adapter() {
    let with_t2mi = |a: &mut Value| a["t2mi"] = json!({ "pid": 4096, "plp": 0 });
    assert_eq!(change_of(with_t2mi), Some(AdapterChange::Retune));
    let old = parse_config(json!([adapter_json(with_t2mi)]));
    let new = parse_config(json!([adapter_json(
        |a| a["t2mi"] = json!({ "pid": 4096, "plp": 1 })
    )]));
    assert_eq!(diff(&old, &new).adapter("a1"), Some(AdapterChange::Retune));
    assert_eq!(diff(&old, &old.clone()).adapter("a1"), None);
}

#[test]
fn a_ci_adapter_reads_a_multiplex_and_needs_no_tuning() {
    let c = ci_config();
    support::assert_valid(&c);
    let config = parse_value(&c).unwrap();
    let a = &config.adapters[0];
    assert_eq!(a.kind, gammity_config::model::AdapterType::Ci);
    assert!(a.tune.is_none());
    // Its dvb inputs descramble with CI unless they say otherwise.
    assert!(matches!(
        a.default_descramble(),
        Some(gammity_config::model::Descramble::Ci(_))
    ));
}

#[test]
fn ci_adapter_errors() {
    type Edit = fn(&mut serde_json::Value);
    let rows: &[(&str, Edit, &str, &str)] = &[
        (
            "mux too fast",
            |c| c["adapters"][0]["bitrate_mbps"] = serde_json::json!(30),
            "adapters[0].bitrate_mbps",
            "above the 30 Mbit/s",
        ),
        (
            "no multiplex",
            |c| {
                c["adapters"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("multiplex");
            },
            "adapters[0].multiplex",
            "is required",
        ),
        (
            "unknown multiplex",
            |c| c["adapters"][0]["multiplex"] = serde_json::json!("nope"),
            "adapters[0].multiplex",
            "is not a multiplex",
        ),
        (
            "tune on a ci adapter",
            |c| {
                c["adapters"][0]["tune"] = serde_json::json!({ "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 });
            },
            "adapters[0].tune",
            "not allowed on a ci adapter",
        ),
        (
            "linux without tune",
            |c| {
                c["adapters"] = serde_json::json!([{ "id": "a1" }]);
            },
            "adapters[0].tune",
            "is required",
        ),
        (
            "multiplex on a linux adapter",
            |c| {
                c["adapters"] = serde_json::json!([{ "id": "a1", "multiplex": "m1",
                    "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
            },
            "adapters[0].multiplex",
            "only allowed on a ci adapter",
        ),
        (
            "ts_node on a linux adapter",
            |c| {
                c["adapters"] = serde_json::json!([{ "id": "a1", "ci": { "ts_node": "ci" },
                    "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 } }]);
            },
            "adapters[0].ci.ts_node",
            "only allowed on a ci adapter",
        ),
        (
            "max_services range",
            |c| c["adapters"][0]["ci"]["max_services"] = serde_json::json!(0),
            "adapters[0].ci.max_services",
            "between 1 and 64",
        ),
        (
            "two ci adapters on one card",
            |c| {
                let mut other = c["adapters"][0].clone();
                other["id"] = serde_json::json!("ci2");
                c["adapters"].as_array_mut().unwrap().push(other);
            },
            "adapters[1].ci.device",
            "already used",
        ),
    ];
    for (name, edit, path, needle) in rows {
        let mut c = ci_config();
        edit(&mut c);
        let found = support::errors(&c);
        assert!(
            found
                .iter()
                .any(|i| i.path == *path && i.message.contains(needle)),
            "{name}: expected {path}: {needle}, got {}",
            support::render(&found)
        );
    }
    // No bitrate limit: a warning.
    let mut c = ci_config();
    c["adapters"][0]
        .as_object_mut()
        .unwrap()
        .remove("bitrate_mbps");
    support::assert_warning(&c, "adapters[0].bitrate_mbps", "is not set");
}

// -- Unicable ---------------------------------------------------------------------------------

fn unicable(u: Value) -> Value {
    sat_with(|a| a["lnb"] = json!({ "unicable": u }))
}

#[test]
fn unicable_valid_forms() {
    assert_valid(&unicable(
        json!({ "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" }),
    ));
    assert_valid(&unicable(
        json!({ "version": 1, "scr": 8, "frequency_mhz": 2040, "position": 2, "pin": 0 }),
    ));
    assert_valid(&unicable(
        json!({ "version": 2, "scr": 32, "frequency_mhz": 1210, "position": 64, "pin": 255 }),
    ));
    assert_valid(&unicable(
        json!({ "version": 2, "scr": 1, "frequency_mhz": 1210, "position": "b" }),
    ));
}

#[test]
fn unicable_ranges_per_version() {
    let base = json!({ "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" });
    let with = |k: &str, v: Value| {
        let mut u = base.clone();
        u[k] = v;
        unicable(u)
    };
    assert_error(
        &with("version", json!(3)),
        "adapters[0].lnb.unicable.version",
        "between 1 and 2",
    );
    assert_error(
        &with("scr", json!(0)),
        "adapters[0].lnb.unicable.scr",
        "between 1 and 8",
    );
    assert_error(
        &with("scr", json!(9)),
        "adapters[0].lnb.unicable.scr",
        "between 1 and 8",
    );
    assert_error(
        &with("position", json!(3)),
        "adapters[0].lnb.unicable.position",
        "between 1 and 2",
    );
    assert_error(
        &with("frequency_mhz", json!(500)),
        "adapters[0].lnb.unicable.frequency_mhz",
        "user band",
    );
    // Version 2 allows more.
    let mut v2 = base.clone();
    v2["version"] = json!(2);
    v2["scr"] = json!(33);
    assert_error(
        &unicable(v2.clone()),
        "adapters[0].lnb.unicable.scr",
        "between 1 and 32",
    );
    v2["scr"] = json!(1);
    v2["position"] = json!(65);
    assert_error(
        &unicable(v2),
        "adapters[0].lnb.unicable.position",
        "between 1 and 64",
    );
    // An unknown position text does not parse.
    let c = with("position", json!("c"));
    assert!(parse_value(&c).is_err());
}

#[test]
fn unicable_is_exclusive_with_diseqc_voltage_and_tone() {
    let u = json!({ "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" });
    let c = sat_with(|a| {
        a["lnb"] = json!({ "unicable": u });
        a["diseqc"] = json!({ "committed": 1 });
    });
    assert_error(
        &c,
        "adapters[0].lnb.unicable",
        "cannot be combined with diseqc",
    );
    let c = sat_with(|a| a["lnb"] = json!({ "unicable": u, "voltage": "13" }));
    assert_error(
        &c,
        "adapters[0].lnb.voltage",
        "cannot be combined with unicable",
    );
    let c = sat_with(|a| a["lnb"] = json!({ "unicable": u, "tone": "off" }));
    assert_error(
        &c,
        "adapters[0].lnb.tone",
        "cannot be combined with unicable",
    );
}

#[test]
fn unicable_tuning_word_must_fit() {
    // Version 2: IF above 2147 MHz does not fit (11 bits). 12747 - 10600 = 2147: fine;
    // 12748 -> 2148: error.
    let v2 = json!({ "version": 2, "scr": 1, "frequency_mhz": 1210, "position": 1 });
    let c = |f: u32| {
        sat_with(|a| {
            a["tune"]["frequency_mhz"] = json!(f);
            a["lnb"] = json!({ "unicable": v2 });
        })
    };
    assert_valid(&c(12747));
    assert_error(
        &c(12748),
        "adapters[0].tune.frequency_mhz",
        "Unicable tuning word",
    );
}

#[test]
fn unicable_roundtrips_through_the_schema_types() {
    let cfg = unicable(
        json!({ "version": 2, "scr": 4, "frequency_mhz": 1400.5, "position": "a", "pin": 9 }),
    );
    let parsed = parse_value(&cfg).unwrap();
    let again = serde_json::to_value(&parsed).unwrap();
    assert_eq!(again["adapters"][0]["lnb"]["unicable"]["position"], "a");
    assert_eq!(again["adapters"][0]["lnb"]["unicable"]["pin"], 9);
}

// -- satip ---------------------------------------------------------------------------------

/// A valid SAT>IP adapter.
fn satip() -> Value {
    json!({
        "id": "s1", "type": "satip",
        "satip": { "host": "satip.example.net" },
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 }
    })
}

fn satip_with(f: impl FnOnce(&mut Value)) -> Value {
    let mut a = satip();
    f(&mut a);
    with(a)
}

#[test]
fn a_satip_adapter_needs_a_server_and_a_tuning_and_no_device() {
    assert_valid(&with(satip()));
    let config = parse_value(&with(satip())).unwrap();
    let a = &config.adapters[0];
    assert_eq!(a.kind, gammity_config::model::AdapterType::Satip);
    let s = a.satip.as_ref().unwrap();
    assert_eq!((s.port, s.source, s.timeout_s), (554, 1, 5));
    assert_eq!(s.transport, gammity_config::model::SatipTransport::Udp);
    // The defaults stay out of a saved config.
    let text = serde_json::to_value(&config).unwrap();
    assert_eq!(
        text["adapters"][0]["satip"],
        json!({ "host": "satip.example.net" })
    );

    assert_error(
        &satip_with(|a| {
            a.as_object_mut().unwrap().remove("satip");
        }),
        "adapters[0].satip",
        "is required",
    );
    assert_error(
        &satip_with(|a| {
            a.as_object_mut().unwrap().remove("tune");
        }),
        "adapters[0].tune",
        "is required",
    );
    assert_error(
        &satip_with(|a| a["satip"]["host"] = json!("bad host/x")),
        "adapters[0].satip.host",
        "host name or an IP address",
    );
    assert_error(
        &satip_with(|a| a["satip"]["host"] = json!("")),
        "adapters[0].satip.host",
        "host name",
    );
    assert_error(
        &satip_with(|a| a["satip"]["password"] = json!("x")),
        "adapters[0].satip.username",
        "required when a password is set",
    );
    assert_error(
        &satip_with(|a| a["satip"]["fe"] = json!(9)),
        "adapters[0].satip.fe",
        "between 1 and 8",
    );
}

#[test]
fn the_satip_section_belongs_to_satip_adapters_only() {
    assert_error(
        &sat_with(|a| a["satip"] = json!({ "host": "h" })),
        "adapters[0].satip",
        "only allowed on a satip adapter",
    );
}

#[test]
fn what_the_server_does_is_ignored_with_a_warning() {
    assert_warning(
        &satip_with(|a| a["lnb"] = json!({ "type": "universal" })),
        "adapters[0].lnb",
        "ignored on a satip adapter",
    );
    // Unicable lives in the LNB section and is the server's business too: no Unicable
    // validation runs, and the section is ignored with the same warning.
    assert_warning(
        &satip_with(|a| {
            a["lnb"] = json!({ "unicable": { "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" } });
        }),
        "adapters[0].lnb",
        "Unicable",
    );
    assert_warning(
        &satip_with(|a| a["diseqc"] = json!({ "committed": 1 })),
        "adapters[0].diseqc",
        "ignored on a satip adapter",
    );
    assert_warning(
        &satip_with(|a| a["device_path"] = json!("/sys/devices/x")),
        "adapters[0].device_path",
        "ignored on a satip adapter",
    );
    assert_error(
        &satip_with(|a| a["ci"] = json!({})),
        "adapters[0].ci",
        "not allowed on a satip adapter",
    );
    assert_warning(
        &satip_with(|a| {
            a["tune"] = json!({ "system": "dvbt", "frequency_mhz": 474 });
            a["satip"]["source"] = json!(2);
        }),
        "adapters[0].satip.source",
        "only satellite tunings",
    );
}

#[test]
fn a_satip_server_change_restarts_the_adapter_and_a_tuning_change_retunes() {
    let old = parse_value(&with(satip())).unwrap();
    let mut moved = satip();
    moved["satip"]["host"] = json!("other.example.net");
    let new = parse_value(&with(moved)).unwrap();
    assert_eq!(
        adapter_change(&old.adapters[0], &new.adapters[0]),
        Some(AdapterChange::Restart)
    );
    let mut retuned = satip();
    retuned["tune"]["frequency_mhz"] = json!(12188);
    let new = parse_value(&with(retuned)).unwrap();
    assert_eq!(
        adapter_change(&old.adapters[0], &new.adapters[0]),
        Some(AdapterChange::Retune)
    );
}

#[test]
fn the_satip_password_is_redacted() {
    let mut v = serde_json::to_value(
        parse_value(&satip_with(|a| {
            a["satip"]["username"] = json!("tv");
            a["satip"]["password"] = json!("s3cret");
        }))
        .unwrap(),
    )
    .unwrap();
    gammity_config::redact::redact(&mut v);
    assert_eq!(v["adapters"][0]["satip"]["password"], "***");
    assert_eq!(v["adapters"][0]["satip"]["username"], "tv");
}

#[test]
fn a_satip_adapter_takes_any_satellite_frequency_and_t2mi() {
    // C band is outside a universal LNB: the server's business, not validated here.
    assert_valid(&satip_with(|a| {
        a["tune"] = json!({ "system": "dvbs", "frequency_mhz": 3800, "polarization": "h", "symbol_rate": 27500 });
    }));
    assert_valid(&satip_with(|a| {
        a["tune"] = json!({ "system": "dvbt2", "frequency_mhz": 474 });
        a["t2mi"] = json!({ "pid": 4096, "plp": 0 });
    }));
}
