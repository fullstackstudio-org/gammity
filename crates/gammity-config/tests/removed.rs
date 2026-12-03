//! Configs that still use removed access features (packages, middleware backends, signed
//! tokens, countries, promo, revoked tokens, the IP deny list) are refused with a message that
//! names the replacement, not with serde's "unknown field". IP allow lists take ranges.

#![allow(clippy::unwrap_used)]

mod support;

use gammity_config::{ConfigError, load_value, parse_value};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, base};

fn refused(config: &Value) -> Vec<(String, String)> {
    let Err(error) = load_value(config) else {
        panic!("the config must be refused");
    };
    assert!(
        matches!(error, ConfigError::Invalid(_)),
        "must be a validation error, not a serde error: {error}"
    );
    error
        .issues()
        .into_iter()
        .map(|i| (i.path, i.message))
        .collect()
}

fn message_at(config: &Value, path: &str) -> String {
    refused(config)
        .into_iter()
        .find(|(p, _)| p == path)
        .unwrap_or_else(|| panic!("no refusal at {path}"))
        .1
}

#[test]
fn packages_on_a_stream_are_refused_with_the_replacement() {
    let mut c = base();
    c["streams"][0]["packages"] = json!(["gold"]);
    let m = message_at(&c, "streams[0].packages");
    assert!(m.contains("packages were removed"), "{m}");
    assert!(m.contains("`streams`") && m.contains("HTTP backend"), "{m}");
}

#[test]
fn packages_in_a_static_backend_are_refused() {
    let mut c = base();
    c["auth"] = json!({ "backends": [{
        "type": "static", "id": "l",
        "packages": { "basic": ["a"] },
        "tokens": [{ "token": "t", "packages": ["basic"] }],
        "users": [{ "name": "u", "password": "p", "packages": ["basic"] }]
    }] });
    assert!(message_at(&c, "auth.backends[0].packages").contains("list the stream ids"));
    assert!(message_at(&c, "auth.backends[0].tokens[0].packages").contains("`streams`"));
    assert!(message_at(&c, "auth.backends[0].users[0].packages").contains("`streams`"));
}

#[test]
fn top_level_packages_and_link_leftovers_are_refused() {
    let mut c = base();
    c["packages"] = json!([{ "id": "gold" }]);
    c["link"] = json!({ "peers": [{ "id": "p", "key": "k", "share": ["ts", "packages"],
        "streams": { "packages": ["gold"] } }] });
    assert!(message_at(&c, "packages").contains("removed"));
    assert!(message_at(&c, "link.peers[0].share").contains("share is gone"));
    assert!(message_at(&c, "link.peers[0].streams.packages").contains("removed"));
}

#[test]
fn middleware_backends_are_refused() {
    for kind in ["ministra", "smarty", "iptvportal"] {
        let mut c = base();
        c["auth"] =
            json!({ "backends": [{ "type": kind, "id": "m", "url": "https://x.example" }] });
        let m = message_at(&c, "auth.backends[0].type");
        assert!(m.contains(kind) && m.contains("`http` backend"), "{m}");
    }
}

#[test]
fn signed_tokens_countries_promo_and_deny_are_refused() {
    let mut c = base();
    c["settings"] = json!({ "geoip": { "database": "/x.mmdb" } });
    c["auth"] = json!({
        "token_deny": ["x"],
        "play": { "require": "token", "token_secret": "s", "token_ttl_s": 5, "token_bind_ip": true,
                  "token_format": "gammity", "promo": { "url": "/p" },
                  "countries": { "allow": ["NL"] }, "deny": ["10.0.0.0/8"] }
    });
    for path in [
        "settings.geoip.database",
        "auth.token_deny",
        "auth.play.require",
        "auth.play.token_secret",
        "auth.play.token_ttl_s",
        "auth.play.token_bind_ip",
        "auth.play.token_format",
        "auth.play.promo",
        "auth.play.countries",
        "auth.play.deny",
    ] {
        assert!(
            message_at(&c, path).contains("removed"),
            "{path} must say it was removed"
        );
    }
}

#[test]
fn the_file_loads_when_nothing_removed_is_left() {
    let mut c = base();
    c["auth"] = json!({
        "backends": [{ "type": "static", "id": "l",
            "tokens": [{ "token": "t", "streams": ["a"] }],
            "users": [{ "name": "u", "password": "p" }] }],
        "play": { "allow": ["10.0.0.0/24", "192.0.2.1", "2001:db8::/32", "10.1.0.1-10.1.0.9"],
                  "backend": "l" }
    });
    assert_valid(&c);
    let config = parse_value(&c).unwrap();
    assert_eq!(config.auth.play.allow.len(), 4);
}

#[test]
fn allow_ranges_are_validated_everywhere() {
    for bad in [
        "10.0.0.9-10.0.0.1",
        "10.0.0.1-::2",
        "10.0.0.1-x",
        "10.0.0.0/40",
    ] {
        let mut c = base();
        c["auth"] = json!({ "play": { "allow": [bad] } });
        assert!(parse_value(&c).is_err(), "{bad}");
        let mut c = base();
        c["users"] =
            json!([{ "name": "a", "password_hash": "x", "role": "admin", "allow": [bad] }]);
        assert!(parse_value(&c).is_err(), "{bad} in users[].allow");
    }
    // A bad entry names its path.
    let mut c = base();
    c["streams"][0]["play"] = json!({ "allow": ["10.0.0.9-10.0.0.1"] });
    let Err(ConfigError::Parse(issue)) = parse_value(&c) else {
        panic!("expected a parse error");
    };
    assert_eq!(issue.path, "streams[0].play.allow[0]");
    assert!(
        issue.message.contains("starts after it ends"),
        "{}",
        issue.message
    );
    assert_error(
        &{
            let mut c = base();
            c["auth"] = json!({ "play": { "backend": "nope" } });
            c
        },
        "auth.play.backend",
        "is not an access backend",
    );
}
