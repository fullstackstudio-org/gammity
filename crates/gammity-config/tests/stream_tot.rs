//! `processing.psi.tot`: parsing, validation and canonical serialization.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::parse_value;
use serde_json::{Value, json};
use support::{assert_error, assert_valid, base, errors};

fn with_psi(psi: Value) -> Value {
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "psi": psi });
    c
}

#[test]
fn auto_with_a_zone_and_fixed_offsets_are_valid() {
    assert_valid(&with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" }
    })));
    assert_valid(&with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "NLD", "region_id": 2, "offset": "auto", "timezone": "Europe/Amsterdam" }
    })));
    assert_valid(&with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "IND", "offset": "+05:30" }
    })));
    assert_valid(&with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "BRA", "offset": "-03:00" }
    })));
}

#[test]
fn a_tot_needs_a_generated_tdt() {
    for tdt in [json!("pass"), json!("drop")] {
        let c = with_psi(json!({
            "tdt": tdt,
            "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" }
        }));
        assert_error(&c, "streams[0].processing.psi.tot", "psi.tdt");
    }
    let mut c = base();
    c["streams"][0]["processing"] = json!({ "psi": {
        "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" }
    } });
    assert_error(&c, "streams[0].processing.psi.tot", "generate");
}

#[test]
fn country_zone_region_and_offset_are_checked() {
    let tot = |t: Value| with_psi(json!({ "tdt": "generate", "tot": t }));
    let base_path = "streams[0].processing.psi.tot";
    assert_error(
        &tot(json!({ "country": "nl", "timezone": "Europe/Amsterdam" })),
        &format!("{base_path}.country"),
        "3 uppercase",
    );
    assert_error(
        &tot(json!({ "country": "NLD" })),
        &format!("{base_path}.timezone"),
        "needs an IANA time zone",
    );
    assert_error(
        &tot(json!({ "country": "NLD", "timezone": "Mars/Olympus" })),
        &format!("{base_path}.timezone"),
        "unknown time zone",
    );
    assert_error(
        &tot(json!({ "country": "NLD", "timezone": "Europe/Amsterdam", "region_id": 64 })),
        &format!("{base_path}.region_id"),
        "64",
    );
    for bad in ["+1:00", "01:00", "+01:60", "+14:30", "UTC", ""] {
        assert_error(
            &tot(json!({ "country": "NLD", "offset": bad })),
            &format!("{base_path}.offset"),
            "is not",
        );
    }
    assert_error(
        &tot(json!({ "country": "NLD", "offset": "+01:00", "timezone": "Europe/Amsterdam" })),
        &format!("{base_path}.timezone"),
        "fixed offset",
    );
}

#[test]
fn defaults_are_not_written_and_the_config_roundtrips() {
    let c = with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" }
    }));
    assert!(errors(&c).is_empty());
    let parsed = parse_value(&c).unwrap();
    let tot = parsed.streams[0].processing.psi.tot.as_ref().unwrap();
    assert!(tot.is_auto());
    assert_eq!(tot.region_id, 0);
    let back = serde_json::to_value(&parsed.streams[0].processing.psi).unwrap();
    assert_eq!(
        back["tot"],
        json!({ "country": "NLD", "timezone": "Europe/Amsterdam" })
    );
    let fixed = with_psi(json!({
        "tdt": "generate",
        "tot": { "country": "IND", "offset": "+05:30" }
    }));
    let parsed = parse_value(&fixed).unwrap();
    let tot = parsed.streams[0].processing.psi.tot.as_ref().unwrap();
    assert_eq!(tot.fixed_minutes(), Some(330));
}
