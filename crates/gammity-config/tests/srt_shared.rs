//! The shared SRT port (`srt`, `shared: true` on `srt` outputs): defaults, validation and that
//! configs with ports of their own are unchanged.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::model::{Output, SrtSharedConfig};
use gammity_config::parse_value;
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors};

fn with_outputs(outputs: Value) -> Value {
    let mut c = base();
    c["streams"][0]["outputs"] = outputs;
    c
}

fn shared(id: &str) -> Value {
    json!({ "id": id, "type": "srt", "mode": "listener", "shared": true })
}

#[test]
fn the_default_port_is_8891_and_not_written_out() {
    let cfg = SrtSharedConfig::default();
    assert_eq!(cfg.port, 8891);
    let parsed = parse_value(&base()).unwrap();
    assert_eq!(parsed.srt, cfg);
    let written = serde_json::to_value(&parsed).unwrap();
    assert!(written.get("srt").is_none(), "{written}");
    assert!(!parsed.shared_srt_in_use());
}

#[test]
fn an_output_on_the_shared_port_needs_no_port() {
    let c = with_outputs(json!([shared("srt")]));
    assert_valid(&c);
    let parsed = parse_value(&c).unwrap();
    assert!(parsed.shared_srt_in_use());
    let Output::Srt(o) = &parsed.streams[0].outputs[0] else {
        panic!()
    };
    assert!(o.on_shared_port());
    assert_eq!(o.port, 0);
    // Written back as it was: no port, `shared` kept.
    let back = serde_json::to_value(o).unwrap();
    assert_eq!(back["shared"], true);
    assert!(back.get("port").is_none(), "{back}");
}

#[test]
fn outputs_with_a_port_of_their_own_are_unchanged() {
    let own = json!({ "id": "srt", "type": "srt", "mode": "listener", "port": 9101 });
    let c = with_outputs(json!([own]));
    assert_valid(&c);
    let parsed = parse_value(&c).unwrap();
    assert!(!parsed.shared_srt_in_use());
    let back = serde_json::to_value(&parsed.streams[0].outputs[0]).unwrap();
    assert_eq!(back, own);
    // An own listener still needs its port.
    let c = with_outputs(json!([{ "id": "srt", "type": "srt", "mode": "listener" }]));
    assert_error(&c, "streams[0].outputs[0].port", "port 0");
}

#[test]
fn shared_outputs_have_no_port_address_or_filter_of_their_own() {
    let mut o = shared("srt");
    o["port"] = json!(9101);
    o["host"] = json!("127.0.0.1");
    o["interface"] = json!("eth0");
    o["packetfilter"] = json!("fec,cols:10,rows:5");
    let c = with_outputs(json!([o]));
    for field in ["port", "host", "interface", "packetfilter"] {
        assert_error(
            &c,
            &format!("streams[0].outputs[0].{field}"),
            "shared SRT port",
        );
    }
    let caller = json!({ "id": "srt", "type": "srt", "mode": "caller", "host": "example.net",
                         "port": 9000, "shared": true });
    assert_error(
        &with_outputs(json!([caller])),
        "streams[0].outputs[0].shared",
        "listener",
    );
}

#[test]
fn names_on_the_shared_port_are_unique() {
    let mut c = with_outputs(json!([shared("one"), shared("two")]));
    assert_error(
        &c,
        "streams[0].outputs[1].streamid",
        "already used by streams[0].outputs[0]",
    );
    // Another name resolves it, and a second stream has its own id.
    c["streams"][0]["outputs"][1]["streamid"] = json!("a-backup");
    assert_valid(&c);
    let mut b = c["streams"][0].clone();
    b["id"] = json!("b");
    b["outputs"] = json!([shared("srt")]);
    c["streams"].as_array_mut().unwrap().push(b);
    assert_valid(&c);
    // A name that would not fit in a stream id.
    c["streams"][1]["outputs"][0]["streamid"] = json!("r=b,x");
    assert_error(&c, "streams[1].outputs[0].streamid", "no spaces");
}

#[test]
fn the_shared_port_collides_with_other_srt_listeners_and_the_link() {
    let own = json!({ "id": "own", "type": "srt", "mode": "listener", "port": 8891 });
    let c = with_outputs(json!([shared("srt"), own]));
    assert!(
        errors(&c).iter().any(|i| i
            .message
            .contains("SRT port 8891 is already used by srt.port")),
        "{:?}",
        errors(&c)
    );
    // An srt input in listener mode on the same port.
    let mut c = with_outputs(json!([shared("srt")]));
    c["srt"] = json!({ "port": 5000 });
    c["streams"][0]["inputs"] =
        json!([{ "id": "i", "type": "srt", "mode": "listener", "port": 5000 }]);
    assert_error(&c, "streams[0].inputs[0].port", "shared SRT port");
    // The link's SRT port.
    let mut c = with_outputs(json!([shared("srt")]));
    c["link"] = json!({ "id": "origin", "srt_port": 8891,
                        "peers": [{ "id": "edge", "key": "0123456789abcdef0123456789abcdef" }] });
    assert_error(&c, "srt.port", "link.srt_port");
    // Without a shared output nothing listens there.
    let mut c =
        with_outputs(json!([{ "id": "own", "type": "srt", "mode": "listener", "port": 8891 }]));
    c["srt"] = json!({});
    assert_valid(&c);
}

#[test]
fn shared_port_settings_are_checked() {
    let mut c = with_outputs(json!([shared("srt")]));
    c["srt"] = json!({ "port": 0 });
    assert_error(&c, "srt.port", "port 0");
    c["srt"] = json!({ "default_stream": "nope" });
    assert_warning(&c, "srt.default_stream", "nope");
    c["srt"] = json!({ "default_stream": "a", "interface": "lo" });
    assert_valid(&c);
}
