//! RIST inputs and outputs (`type: "rist"`): parsing, defaults, validation, port conflicts
//! and that the passphrase is redacted like every other secret.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::model::{Input, Output, RistMode, RistProfile};
use gammity_config::parse_value;
use serde_json::{Value, json};
use support::{assert_error, assert_valid, base};

fn with(inputs: Option<Value>, outputs: Value) -> Value {
    let mut c = base();
    if let Some(inputs) = inputs {
        c["streams"][0]["inputs"] = inputs;
    }
    c["streams"][0]["outputs"] = outputs;
    c
}

fn rist_input(extra: Value) -> Value {
    let mut v = json!({ "type": "rist", "id": "r", "mode": "listener", "port": 6000 });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

fn rist_output(extra: Value) -> Value {
    let mut v =
        json!({ "type": "rist", "id": "o", "mode": "caller", "host": "192.0.2.10", "port": 7000 });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

#[test]
fn a_minimal_input_and_output_parse_with_defaults() {
    let c = with(
        Some(json!([rist_input(json!({}))])),
        json!([rist_output(json!({}))]),
    );
    assert_valid(&c);
    let parsed = parse_value(&c).unwrap();
    let Input::Rist(i) = &parsed.streams[0].inputs[0] else {
        panic!()
    };
    assert_eq!(i.profile, RistProfile::Main);
    assert_eq!(i.mode, RistMode::Listener);
    assert_eq!(i.buffer_ms, 1000);
    assert_eq!(parsed.streams[0].inputs[0].kind(), "rist");
    let Output::Rist(o) = &parsed.streams[0].outputs[0] else {
        panic!()
    };
    assert!(o.is_push());
    assert!(parsed.streams[0].outputs[0].is_push());
    // Written back without the defaults.
    let back = serde_json::to_value(&parsed.streams[0].outputs[0]).unwrap();
    assert_eq!(back, rist_output(json!({})));
}

#[test]
fn bonding_paths_and_encryption_are_accepted() {
    let o = rist_output(json!({
        "profile": "advanced", "secret": "a pre-shared passphrase", "aes": "256",
        "weight": 2, "buffer_ms": 2000, "bandwidth_kbps": 30000, "cname": "site-a",
        "peers": [
            { "host": "198.51.100.10", "port": 7000, "weight": 1, "interface": "eth1" },
            { "mode": "listener", "port": 7002 }
        ]
    }));
    assert_valid(&with(None, json!([o])));
}

#[test]
fn invalid_transport_settings_are_errors() {
    let cases = [
        (json!({ "profile": "simple", "port": 6001 }), "even"),
        (
            json!({ "profile": "simple", "secret": "abc" }),
            "no encryption",
        ),
        (json!({ "secret": "a&b" }), "`&`"),
        (json!({ "buffer_ms": 20 }), "buffer_ms"),
        (json!({ "mode": "caller" }), "needs `host`"),
        (json!({ "peers": [{ "port": 6000 }] }), "port 6000"),
    ];
    for (extra, needle) in cases {
        let c = with(Some(json!([rist_input(extra)])), json!([]));
        assert_error(&c, "streams[0].inputs[0]", needle);
    }
    let c = with(
        Some(json!([rist_input(json!({ "aes": "192" }))])),
        json!([]),
    );
    assert!(parse_value(&c).is_err(), "192-bit keys are not offered");
}

#[test]
fn listening_outputs_cannot_share_a_udp_port() {
    let a = json!({ "type": "rist", "id": "a", "mode": "listener", "port": 7000 });
    let b = json!({ "type": "rist", "id": "b", "mode": "listener", "port": 7000 });
    assert_error(
        &with(None, json!([a, b])),
        "streams[0].outputs[1].port",
        "UDP port 7000",
    );
    // The simple profile also takes the next port (RTCP).
    let a =
        json!({ "type": "rist", "id": "a", "mode": "listener", "port": 7000, "profile": "simple" });
    let b = json!({ "type": "srt", "id": "b", "mode": "listener", "port": 7001 });
    assert_error(
        &with(None, json!([a, b])),
        "streams[0].outputs[1].port",
        "7001",
    );
}

#[test]
fn the_secret_is_redacted() {
    let c = with(
        Some(json!([rist_input(json!({ "secret": "very-secret-psk" }))])),
        json!([rist_output(json!({ "secret": "other-secret-psk" }))]),
    );
    let mut v = c;
    gammity_config::redact::redact(&mut v);
    let text = v.to_string();
    assert!(!text.contains("very-secret-psk"), "{text}");
    assert!(!text.contains("other-secret-psk"), "{text}");
    assert_eq!(v["streams"][0]["inputs"][0]["secret"], "***");
}

#[test]
fn srp_credentials_are_validated() {
    // A caller with credentials and a listener with an account list are fine.
    let c = with(
        Some(json!([rist_input(json!({
            "users": [
                { "username": "a", "password": "pw-a" },
                { "username": "b", "password": "pw-b" }
            ],
            "publish": { "allow": ["192.0.2.0/24"] }
        }))])),
        json!([rist_output(json!({ "username": "a", "password": "pw-a" }))]),
    );
    assert_valid(&c);
    let cases = [
        (json!({ "username": "a" }), "go together"),
        (json!({ "password": "pw" }), "go together"),
        (
            json!({ "profile": "simple", "port": 6000, "username": "a", "password": "pw" }),
            "no authentication",
        ),
        (
            json!({ "username": "a", "password": "pw", "users": [{ "username": "b", "password": "pw" }] }),
            "either `users`",
        ),
        (
            json!({ "users": [{ "username": "b", "password": "x" }, { "username": "b", "password": "y" }] }),
            "used twice",
        ),
        (
            json!({ "users": [{ "username": "", "password": "x" }] }),
            "users[0].username",
        ),
    ];
    for (extra, needle) in cases {
        let c = with(Some(json!([rist_input(extra)])), json!([]));
        assert_error(&c, "streams[0].inputs[0]", needle);
    }
    // The legacy SRP format needs SRP.
    let c = with(
        Some(json!([rist_input(json!({ "srp_compat": true }))])),
        json!([]),
    );
    assert_error(&c, "streams[0].inputs[0]", "srp_compat");
    let c = with(
        Some(json!([rist_input(json!({
            "srp_compat": true, "users": [{ "username": "a", "password": "pw" }]
        }))])),
        json!([]),
    );
    assert_valid(&c);
    // A caller has no accounts to check.
    let c = with(
        None,
        json!([rist_output(
            json!({ "users": [{ "username": "b", "password": "x" }] })
        )]),
    );
    assert_error(&c, "streams[0].outputs[0]", "listener");
}

#[test]
fn srp_passwords_and_users_are_redacted() {
    let c = with(
        Some(json!([rist_input(json!({
            "users": [{ "username": "studio1", "password": "listener-pass-1" }]
        }))])),
        json!([rist_output(
            json!({ "username": "studio1", "password": "caller-pass-1" })
        )]),
    );
    let mut v = c;
    gammity_config::redact::redact(&mut v);
    let text = v.to_string();
    assert!(!text.contains("listener-pass-1"), "{text}");
    assert!(!text.contains("caller-pass-1"), "{text}");
    assert_eq!(v["streams"][0]["inputs"][0]["users"][0]["password"], "***");
    assert_eq!(v["streams"][0]["outputs"][0]["password"], "***");
    // The user names stay visible: they are not secret and identify the accounts.
    assert_eq!(v["streams"][0]["outputs"][0]["username"], "studio1");
}
