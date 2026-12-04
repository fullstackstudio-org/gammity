//! Validation of `signed` access backends (signed viewer tokens).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base};

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const SEED: &str = "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A";
const PUBLIC: &str = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";

fn with(backend: Value) -> Value {
    let mut c = base();
    c["auth"] = json!({ "backends": [backend], "play": { "backend": "viewers" } });
    c
}

fn signed(extra: Value) -> Value {
    let mut b = json!({
        "type": "signed", "id": "viewers",
        "keys": [{ "kid": "k1", "secret": SECRET }]
    });
    for (k, v) in extra.as_object().unwrap() {
        b[k] = v.clone();
    }
    b
}

#[test]
fn a_minimal_signed_backend_is_valid() {
    assert_valid(&with(signed(json!({}))));
    assert_valid(&with(signed(json!({
        "keys": [
            { "kid": "old", "secret": SECRET, "retire_at": 1_800_000_000 },
            { "kid": "ed", "alg": "ed25519", "secret": SEED, "public_key": PUBLIC },
            { "kid": "verify-only", "alg": "ed25519", "public_key": PUBLIC }
        ],
        "revoked": ["t1"],
        "limits": { "max_streams": 2, "on_limit": "refuse" }
    }))));
}

#[test]
fn keys_are_required_and_unique() {
    assert_error(
        &with(signed(json!({ "keys": [] }))),
        "auth.backends[0].keys",
        "at least one key",
    );
    assert_error(
        &with(signed(json!({ "keys": [
            { "kid": "k1", "secret": SECRET }, { "kid": "k1", "secret": SECRET }
        ] }))),
        "auth.backends[0].keys[1].kid",
        "also appears",
    );
    assert_error(
        &with(signed(
            json!({ "keys": [{ "kid": "bad kid", "secret": SECRET }] }),
        )),
        "auth.backends[0].keys[0].kid",
        "letters, digits",
    );
}

#[test]
fn key_material_is_checked() {
    assert_error(
        &with(signed(
            json!({ "keys": [{ "kid": "k1", "secret": "short" }] }),
        )),
        "auth.backends[0].keys[0].secret",
        "at least 32",
    );
    assert_error(
        &with(signed(json!({ "keys": [{ "kid": "k1" }] }))),
        "auth.backends[0].keys[0].secret",
        "needs its secret",
    );
    assert_error(
        &with(signed(
            json!({ "keys": [{ "kid": "k1", "secret": SECRET, "public_key": PUBLIC }] }),
        )),
        "auth.backends[0].keys[0].public_key",
        "only ed25519",
    );
    assert_error(
        &with(signed(
            json!({ "keys": [{ "kid": "e", "alg": "ed25519", "secret": "nope" }] }),
        )),
        "auth.backends[0].keys[0].secret",
        "32-byte",
    );
    assert_error(
        &with(signed(
            json!({ "keys": [{ "kid": "e", "alg": "ed25519" }] }),
        )),
        "auth.backends[0].keys[0].public_key",
        "needs its public key",
    );
    // An environment reference is checked when it is resolved, not here.
    assert_valid(&with(signed(
        json!({ "keys": [{ "kid": "k1", "secret": "${env:GAMMITY_VIEWER_KEY}" }] }),
    )));
}

#[test]
fn the_notice_limit_needs_a_stream() {
    assert_error(
        &with(signed(
            json!({ "limits": { "max_streams": 1, "on_limit": "notice" } }),
        )),
        "auth.backends[0].limits.notice_stream",
        "notice stream",
    );
    assert_warning(
        &with(signed(
            json!({ "limits": { "on_limit": "notice", "notice_stream": "nowhere" } }),
        )),
        "auth.backends[0].limits.notice_stream",
        "nowhere",
    );
    assert_error(
        &with(signed(json!({ "limits": { "notice_s": 0 } }))),
        "auth.backends[0].limits.notice_s",
        "",
    );
}
