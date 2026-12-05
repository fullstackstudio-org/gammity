//! `processing.psi.mode` `auto`: a stream that takes a whole transponder from a `dvb` input
//! (no `pnr`) passes the PSI through, so the output carries every program.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::model::PsiMode;
use gammity_config::{Config, parse_value};
use serde_json::{Value, json};
use support::{assert_warning, base, warnings};

fn config(inputs: Value, processing: Value) -> Value {
    let mut c = base();
    c["adapters"] = json!([{
        "id": "a1",
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 }
    }]);
    c["streams"][0]["inputs"] = inputs;
    if !processing.is_null() {
        c["streams"][0]["processing"] = processing;
    }
    c
}

fn parsed(c: &Value) -> Config {
    parse_value(c).unwrap()
}

fn dvb(extra: Value) -> Value {
    let mut i = json!({ "id": "sat", "type": "dvb", "adapter": "a1" });
    if let (Some(o), Some(e)) = (i.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    i
}

#[test]
fn a_dvb_input_without_pnr_passes_the_psi_through_by_default() {
    let c = parsed(&config(json!([dvb(json!({}))]), Value::Null));
    assert_eq!(c.streams[0].processing.psi.mode, PsiMode::Auto);
    assert!(c.streams[0].auto_psi_passthrough());
    assert!(!c.streams[0].whole_transponder_rebuilt());
}

#[test]
fn drop_pids_do_not_stop_the_passthrough() {
    let c = parsed(&config(
        json!([dvb(json!({}))]),
        json!({ "drop_pids": [8000] }),
    ));
    assert!(c.streams[0].auto_psi_passthrough());
}

#[test]
fn a_pnr_or_another_input_kind_keeps_the_rebuilt_tables() {
    let with_pnr = parsed(&config(json!([dvb(json!({ "pnr": 101 }))]), Value::Null));
    assert!(!with_pnr.streams[0].auto_psi_passthrough());
    assert!(!with_pnr.streams[0].whole_transponder_rebuilt());

    let udp = json!({ "id": "u", "type": "udp", "address": "239.1.1.1", "port": 5000 });
    let mixed = parsed(&config(json!([dvb(json!({})), udp]), Value::Null));
    assert!(
        !mixed.streams[0].auto_psi_passthrough(),
        "mixed kinds: the safe rule"
    );
    assert!(mixed.streams[0].whole_transponder_rebuilt());

    // A disabled input of another kind does not count.
    let mut off = json!({ "id": "u", "type": "udp", "address": "239.1.1.1", "port": 5000 });
    off["enabled"] = json!(false);
    let c = parsed(&config(json!([dvb(json!({})), off]), Value::Null));
    assert!(c.streams[0].auto_psi_passthrough());
}

#[test]
fn an_explicit_mode_is_never_overridden() {
    let c = parsed(&config(
        json!([dvb(json!({}))]),
        json!({ "psi": { "mode": "regenerate" } }),
    ));
    assert!(!c.streams[0].auto_psi_passthrough());
    assert!(c.streams[0].whole_transponder_rebuilt());
}

#[test]
fn settings_that_need_rebuilt_tables_keep_them_and_warn() {
    for processing in [
        json!({ "pid_map": [{ "from": 256, "to": 512 }] }),
        json!({ "set_pnr": 7 }),
        json!({ "languages": { "audio": ["nld"] } }),
        json!({ "psi": { "tdt": "generate" } }),
    ] {
        let c = config(json!([dvb(json!({}))]), processing);
        assert!(!parsed(&c).streams[0].auto_psi_passthrough());
        assert_warning(
            &c,
            "streams[0].processing.psi.mode",
            "only the first program",
        );
    }
}

#[test]
fn the_plain_case_has_no_warning() {
    let c = config(json!([dvb(json!({}))]), Value::Null);
    assert!(
        warnings(&c)
            .iter()
            .all(|w| !w.message.contains("first program")),
        "{:?}",
        warnings(&c)
    );
}

#[test]
fn auto_is_the_default_and_is_not_written_back() {
    let c = parsed(&config(json!([dvb(json!({}))]), Value::Null));
    let out = serde_json::to_value(&c).unwrap();
    assert!(out["streams"][0].get("processing").is_none(), "{out}");
}
