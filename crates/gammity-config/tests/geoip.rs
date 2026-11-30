//! GeoIP and country rules: `settings.geoip`, `countries` of a policy, `packages[]`.

#![allow(clippy::unwrap_used)]

mod support;

use gammity_config::load_str;
use gammity_config::model::{CountryRules, UnknownCountry};
use serde_json::json;
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

#[test]
fn countries_parse_and_defaults_stay_out_of_the_file() {
    let text = r#"{ "version": 1,
        "settings": { "geoip": { "database": "/var/lib/gammity/GeoLite2-Country.mmdb" } },
        "auth": { "play": { "countries": { "allow": ["NL", "BE"], "deny": ["RU"], "unknown": "deny" } } },
        "packages": [ { "id": "gold", "name": "Gold", "countries": { "allow": ["NL"] } } ] }"#;
    let config = load_str(text).unwrap().config;
    let rules = &config.auth.play.countries;
    assert_eq!(rules.allow, ["NL", "BE"]);
    assert_eq!(rules.deny, ["RU"]);
    assert_eq!(rules.unknown, UnknownCountry::Deny);
    assert_eq!(config.packages[0].name.as_deref(), Some("Gold"));
    assert_eq!(config.package("gold").unwrap().countries.allow, ["NL"]);
    assert_eq!(
        config.settings.geoip.database.as_deref(),
        Some("/var/lib/gammity/GeoLite2-Country.mmdb")
    );

    // Written back as it was read; with defaults only, none of it is written.
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["auth"]["play"]["countries"],
        json!({ "allow": ["NL", "BE"], "deny": ["RU"], "unknown": "deny" })
    );
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("geoip").is_none());
    assert!(plain.get("packages").is_none());
    assert!(plain["auth"].get("play").is_none());
    let again = load_str(&serde_json::to_string(&written).unwrap())
        .unwrap()
        .config;
    assert_eq!(again, config);

    // Unknown keys are refused like everywhere else.
    assert!(load_str(r#"{ "version": 1, "settings": { "geoip": { "url": "x" } } }"#).is_err());
    assert!(
        load_str(r#"{ "version": 1, "auth": { "play": { "countries": { "block": [] } } } }"#)
            .is_err()
    );
    assert!(load_str(r#"{ "version": 1, "packages": [{ "id": "a", "price": 1 }] }"#).is_err());
}

#[test]
fn rules_decide_by_allow_deny_and_unknown() {
    let rules = |allow: &[&str], deny: &[&str], unknown| CountryRules {
        allow: allow.iter().map(|c| (*c).to_owned()).collect(),
        deny: deny.iter().map(|c| (*c).to_owned()).collect(),
        unknown,
    };
    let open = CountryRules::default();
    assert!(open.is_empty());
    assert!(open.permits(Some("NL")) && open.permits(None));
    let nl_only = rules(&["NL"], &[], UnknownCountry::Allow);
    assert!(!nl_only.is_empty());
    assert!(nl_only.permits(Some("NL")) && !nl_only.permits(Some("DE")));
    assert!(nl_only.permits(None));
    let strict = rules(&["NL"], &["NL"], UnknownCountry::Deny);
    assert!(!strict.permits(Some("NL")), "deny wins");
    assert!(!strict.permits(None));
}

#[test]
fn country_codes_are_checked() {
    for bad in ["nl", "NLD", "N", "", "N1"] {
        let mut c = base();
        c["auth"] = json!({ "play": { "countries": { "allow": [bad] } } });
        assert_error(&c, "auth.play.countries.allow[0]", "not a country code");
    }
    let mut c = base();
    c["auth"] = json!({ "play": { "countries": { "deny": ["RU", "RU"] } } });
    assert_error(&c, "auth.play.countries.deny[1]", "listed twice");

    // The same codes on a stream policy and on a package.
    let mut c = base();
    c["streams"][0]["play"] = json!({ "countries": { "allow": ["xx"] } });
    assert_error(
        &c,
        "streams[0].play.countries.allow[0]",
        "not a country code",
    );
    let mut c = base();
    c["streams"][0]["packages"] = json!(["gold"]);
    c["packages"] = json!([{ "id": "gold", "countries": { "deny": ["Nl"] } }]);
    assert_error(&c, "packages[0].countries.deny[0]", "not a country code");
}

#[test]
fn rules_without_a_database_are_a_warning_not_an_error() {
    let mut c = base();
    c["auth"] = json!({ "play": { "countries": { "allow": ["NL"] } } });
    assert_valid(&c);
    assert_warning(&c, "auth.play.countries", "settings.geoip.database");
    // With a database, no warning.
    c["settings"] = json!({ "geoip": { "database": "/x/c.mmdb" } });
    assert_valid(&c);
    assert!(
        !warnings(&c).iter().any(|w| w.path == "auth.play.countries"),
        "{:?}",
        warnings(&c)
    );
    // No rules, no warning either way.
    let mut none = base();
    none["auth"] = json!({ "play": { "require": "none" } });
    assert!(warnings(&none).is_empty());
}

#[test]
fn an_overlap_of_allow_and_deny_is_a_warning() {
    let mut c = base();
    c["settings"] = json!({ "geoip": { "database": "/x/c.mmdb" } });
    c["auth"] = json!({ "play": { "countries": { "allow": ["NL", "BE"], "deny": ["BE"] } } });
    assert_valid(&c);
    assert_warning(&c, "auth.play.countries.allow[1]", "also in deny");
}

#[test]
fn the_database_path_must_not_be_empty() {
    let mut c = base();
    c["settings"] = json!({ "geoip": { "database": "  " } });
    assert_error(&c, "settings.geoip.database", "must not be empty");
}

#[test]
fn packages_have_unique_ids_and_unused_ones_warn() {
    let mut c = base();
    c["streams"][0]["packages"] = json!(["gold"]);
    c["packages"] = json!([{ "id": "gold", "name": "Gold" }]);
    assert_valid(&c);
    assert!(warnings(&c).is_empty(), "{:?}", warnings(&c));

    c["packages"] = json!([{ "id": "gold" }, { "id": "gold" }]);
    assert_error(&c, "packages[1].id", "listed twice");

    c["packages"] = json!([{ "id": "gold" }, { "id": "silver" }]);
    assert_valid(&c);
    assert_warning(&c, "packages[1].id", "no stream is in package \"silver\"");
    assert!(
        !warnings(&c).iter().any(|w| w.path == "packages[0].id"),
        "a package a stream uses does not warn"
    );

    c["packages"] = json!([{ "id": "has space" }]);
    assert_error(&c, "packages[0].id", "without spaces");
    c["packages"] = json!([{ "id": "gold", "name": "" }]);
    assert_error(&c, "packages[0].name", "1 to 128 characters");
    // A package name still works without an entry.
    c["packages"] = json!([]);
    assert!(errors(&c).is_empty());
}

#[test]
fn geoip_and_packages_apply_live() {
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(
        r#"{ "version": 1,
              "settings": { "geoip": { "database": "/x/c.mmdb" } },
              "packages": [{ "id": "gold" }] }"#,
    )
    .unwrap()
    .config;
    let diff = gammity_config::diff(&a, &b);
    assert!(!diff.is_empty());
    assert!(gammity_config::diff::restart_required(&a.settings, &b.settings).is_empty());
    let sections: Vec<_> = diff.sections.iter().map(|s| s.section.as_str()).collect();
    assert!(sections.contains(&"settings") && sections.contains(&"packages"));
    assert!(
        diff.sections
            .iter()
            .all(|s| s.action == gammity_config::diff::SectionAction::Live)
    );
}
