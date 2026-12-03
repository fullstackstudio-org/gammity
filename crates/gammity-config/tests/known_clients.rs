//! `settings.known_clients`: parsing, the validation rules, the round trip and how a change
//! counts in a diff (metadata only: nothing restarts).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::{SectionAction, StreamChange, load_str};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, base};

fn with_clients(clients: Value) -> Value {
    let mut c = base();
    c["settings"] = json!({ "known_clients": clients });
    c
}

#[test]
fn the_documented_example_parses_and_round_trips() {
    let text = r#"{ "version": 1, "settings": { "known_clients": [
        { "name": "transcoder80", "match": ["172.30.8.20"] },
        { "name": "DVR server", "match": ["192.168.30.0/28", "2001:db8::/48"],
          "description": "records the evening news" }
    ] } }"#;
    let config = load_str(text).unwrap().config;
    let clients = &config.settings.known_clients;
    assert_eq!(clients.len(), 2);
    assert_eq!(clients[0].name, "transcoder80");
    assert_eq!(clients[1].r#match.len(), 2);
    assert_eq!(
        clients[1].description.as_deref(),
        Some("records the evening news")
    );
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["settings"]["known_clients"][0],
        json!({ "name": "transcoder80", "match": ["172.30.8.20"] })
    );
    // Nothing is written when there are none.
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("known_clients").is_none());
}

#[test]
fn an_invalid_address_or_unknown_key_does_not_parse() {
    for bad in ["10.0.0.0/33", "nope", "2001:db8::/129", "10.0.0.1-10.0.0.9"] {
        let text = format!(
            r#"{{ "version": 1, "settings": {{ "known_clients": [{{ "name": "x", "match": ["{bad}"] }}] }} }}"#
        );
        assert!(load_str(&text).is_err(), "{bad}");
    }
    let unknown = r#"{ "version": 1, "settings": { "known_clients": [
        { "name": "x", "match": ["10.0.0.1"], "ip": "10.0.0.1" }] } }"#;
    assert!(load_str(unknown).is_err());
    let bad_combine = r#"{ "version": 1, "settings": { "known_clients": [
        { "name": "x", "match": ["10.0.0.1"], "combine": "both" }] } }"#;
    assert!(load_str(bad_combine).is_err());
}

#[test]
fn user_agents_and_combine_parse_round_trip_and_default_to_any() {
    let text = r#"{ "version": 1, "settings": {
        "known_clients": [
            { "name": "Flussonic", "user_agents": ["Flussonic"] },
            { "name": "Box", "match": ["192.0.2.0/24"], "user_agents": ["Exo"], "combine": "all" }
        ],
        "known_players": [
            { "name": "Set-top", "user_agent": ["ExoPlayer"], "addresses": ["2001:db8::/32"], "combine": "all" },
            { "name": "Lab", "addresses": ["192.0.2.0/24"] }
        ] } }"#;
    let config = load_str(text).unwrap().config;
    let written = serde_json::to_value(&config).unwrap();
    // Defaults are not written: no empty `match`, no `combine: any`.
    assert_eq!(
        written["settings"]["known_clients"][0],
        json!({ "name": "Flussonic", "user_agents": ["Flussonic"] })
    );
    assert_eq!(written["settings"]["known_clients"][1]["combine"], "all");
    assert_eq!(
        written["settings"]["known_players"][1],
        json!({ "name": "Lab", "addresses": ["192.0.2.0/24"] })
    );
    assert_valid(&serde_json::from_str(text).unwrap());
}

#[test]
fn a_client_or_player_needs_an_address_or_a_user_agent() {
    assert_error(
        &with_clients(json!([{ "name": "a" }])),
        "settings.known_clients[0].match",
        "at least one",
    );
    assert_error(
        &with_clients(json!([{ "name": "a", "match": [], "user_agents": [] }])),
        "settings.known_clients[0].match",
        "at least one",
    );
    let mut c = base();
    c["settings"] = json!({ "known_players": [{ "name": "p" }] });
    assert_error(&c, "settings.known_players[0].user_agent", "at least one");
    c["settings"] = json!({ "known_players": [{ "name": "p", "addresses": ["192.0.2.1"] }] });
    assert_valid(&c);
}

#[test]
fn user_agent_texts_are_capped_and_plain() {
    assert_error(
        &with_clients(json!([{ "name": "a", "user_agents": [""] }])),
        "settings.known_clients[0].user_agents[0]",
        "1 to 128",
    );
    assert_error(
        &with_clients(json!([{ "name": "a", "user_agents": ["x".repeat(129)] }])),
        "settings.known_clients[0].user_agents[0]",
        "1 to 128",
    );
    assert_error(
        &with_clients(json!([{ "name": "a", "user_agents": ["two\nlines"] }])),
        "settings.known_clients[0].user_agents[0]",
        "single-line",
    );
    let many: Vec<String> = (0..33).map(|n| format!("agent{n}")).collect();
    assert_error(
        &with_clients(json!([{ "name": "a", "user_agents": many }])),
        "settings.known_clients[0].user_agents",
        "at most 32",
    );
    let addrs: Vec<String> = (0..65).map(|n| format!("10.0.0.{n}")).collect();
    let mut c = base();
    c["settings"] = json!({ "known_players": [{ "name": "p", "addresses": addrs }] });
    assert_error(&c, "settings.known_players[0].addresses", "at most 64");
}

#[test]
fn a_valid_list_passes_and_overlapping_ranges_are_allowed() {
    assert_valid(&with_clients(json!([
        { "name": "transcoder80", "match": ["172.30.8.20"] },
        { "name": "lab", "match": ["172.30.0.0/16"] },
        { "name": "everything", "match": ["0.0.0.0/0", "::/0"] },
    ])));
}

#[test]
fn names_must_be_plain_and_unique() {
    let mk = |names: &[&str]| {
        with_clients(Value::Array(
            names
                .iter()
                .map(|n| json!({ "name": n, "match": ["10.0.0.1"] }))
                .collect(),
        ))
    };
    assert_error(
        &mk(&["a", "a"]),
        "settings.known_clients[1].name",
        "also appears in settings.known_clients[0]",
    );
    assert_error(&mk(&[""]), "settings.known_clients[0].name", "1 to 64");
    assert_error(&mk(&["   "]), "settings.known_clients[0].name", "1 to 64");
    assert_error(
        &mk(&["two\nlines"]),
        "settings.known_clients[0].name",
        "single-line",
    );
    assert_error(
        &mk(&[&"x".repeat(65)]),
        "settings.known_clients[0].name",
        "1 to 64",
    );
    assert_error(
        &mk(&[" padded"]),
        "settings.known_clients[0].name",
        "must not start or end with a space",
    );
}

#[test]
fn the_client_lists_are_capped() {
    let many: Vec<String> = (0..65).map(|n| format!("10.0.0.{n}")).collect();
    assert_error(
        &with_clients(json!([{ "name": "a", "match": many }])),
        "settings.known_clients[0].match",
        "at most 64",
    );
    let clients: Vec<Value> = (0..257)
        .map(|n| json!({ "name": format!("c{n}"), "match": ["10.0.0.1"] }))
        .collect();
    assert_error(
        &with_clients(Value::Array(clients)),
        "settings.known_clients",
        "at most 256",
    );
    assert_error(
        &with_clients(
            json!([{ "name": "a", "match": ["10.0.0.1"], "description": "x".repeat(300) }]),
        ),
        "settings.known_clients[0].description",
        "at most 256",
    );
}

#[test]
fn a_change_is_live_and_restarts_no_stream() {
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(
        r#"{ "version": 1, "settings": { "known_clients": [{ "name": "a", "match": ["10.0.0.1"] }] } }"#,
    )
    .unwrap()
    .config;
    let diff = gammity_config::diff(&a, &b);
    assert!(!diff.is_empty());
    assert!(gammity_config::diff::restart_required(&a.settings, &b.settings).is_empty());
    assert_eq!(diff.sections.len(), 1);
    assert_eq!(diff.sections[0].action, SectionAction::Live);
    assert_eq!(diff.sections[0].fields, vec!["settings.known_clients"]);
    assert!(
        diff.streams
            .iter()
            .all(|s| s.change == StreamChange::Unchanged)
    );
    assert!(!diff.needs(SectionAction::RestartStreams));
}
