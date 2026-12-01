//! DVR configuration (`streams[].dvr`, `settings.dvr`): defaults, parsing, validation and the
//! stream ids that must fit an archive name.

#![allow(clippy::unwrap_used)]

mod support;

use gammity_config::load_str;
use gammity_config::model::{DvrOnFull, DvrSettings, StreamDvr};
use serde_json::json;
use support::{assert_error, assert_valid, assert_warning, base};

#[test]
fn defaults() {
    let loaded = load_str(r#"{ "version": 1 }"#).unwrap();
    assert_eq!(loaded.config.settings.dvr, DvrSettings::default());
    let d = DvrSettings::default();
    assert_eq!((d.min_free_gb, d.on_full), (5, DvrOnFull::DeleteOldest));
    assert!(d.dir.is_none() && d.io_threads.is_none() && d.max_size_gb.is_none());
    let s = StreamDvr::default();
    assert!(s.enabled);
    assert_eq!(s.segment_s, 6);
}

#[test]
fn fields_parse_and_defaults_stay_out_of_the_file() {
    let text = r#"{ "version": 1,
        "settings": { "dvr": { "dir": "/srv/dvr", "io_threads": 4, "min_free_gb": 10,
                               "max_size_gb": 500, "on_full": "pause" } },
        "streams": [{ "id": "a", "dvr": { "retention_h": 168, "segment_s": 4 },
                      "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }] }] }"#;
    let config = load_str(text).unwrap().config;
    let s = &config.settings.dvr;
    assert_eq!(s.dir.as_deref(), Some("/srv/dvr"));
    assert_eq!(
        (s.io_threads, s.min_free_gb, s.max_size_gb),
        (Some(4), 10, Some(500))
    );
    assert_eq!(s.on_full, DvrOnFull::Pause);
    let dvr = config.streams[0].dvr.as_ref().unwrap();
    assert!(dvr.enabled);
    assert_eq!((dvr.retention_h, dvr.segment_s), (Some(168), 4));
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["streams"][0]["dvr"],
        json!({ "retention_h": 168, "segment_s": 4 })
    );
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("dvr").is_none());
    assert!(
        load_str(r#"{ "version": 1, "settings": { "dvr": { "bogus": 1 } } }"#).is_err(),
        "unknown fields are refused"
    );
}

#[test]
fn an_enabled_archive_needs_a_limit() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({});
    assert_error(&c, "streams[0].dvr", "retention_h or max_size_gb");
    c["streams"][0]["dvr"] = json!({ "retention_h": 24 });
    assert_valid(&c);
    c["streams"][0]["dvr"] = json!({ "max_size_gb": 50 });
    assert_valid(&c);
    // A disabled archive needs none; neither does one under a global size limit.
    c["streams"][0]["dvr"] = json!({ "enabled": false });
    assert_valid(&c);
    c["streams"][0]["dvr"] = json!({});
    c["settings"] = json!({ "dvr": { "max_size_gb": 100 } });
    assert_valid(&c);
}

#[test]
fn numbers_are_range_checked() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({ "retention_h": 0 });
    assert_error(&c, "streams[0].dvr.retention_h", "at least 1");
    c["streams"][0]["dvr"] = json!({ "max_size_gb": 0 });
    assert_error(&c, "streams[0].dvr.max_size_gb", "at least 1");
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "segment_s": 0 });
    assert_error(&c, "streams[0].dvr.segment_s", "between 1 and 30");
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "segment_s": 31 });
    assert_error(&c, "streams[0].dvr.segment_s", "between 1 and 30");
    let mut c = base();
    c["settings"] = json!({ "dvr": { "io_threads": 0 } });
    assert_error(&c, "settings.dvr.io_threads", "between 1 and 64");
    c["settings"] = json!({ "dvr": { "max_size_gb": 0 } });
    assert_error(&c, "settings.dvr.max_size_gb", "at least 1");
}

#[test]
fn the_directory_stays_out_of_the_other_state_directories() {
    let mut c = base();
    c["settings"] = json!({ "dvr": { "dir": "data/sessions/dvr" } });
    assert_error(&c, "settings.dvr.dir", "sessions/");
    c["settings"] = json!({ "data_dir": "/var/lib/g", "dvr": { "dir": "/var/lib/g/audit" } });
    assert_error(&c, "settings.dvr.dir", "audit/");
    c["settings"] =
        json!({ "data_dir": "/var/lib/g", "dvr": { "dir": "/var/lib/g/config-history/x" } });
    assert_error(&c, "settings.dvr.dir", "config-history/");
    c["settings"] = json!({ "data_dir": "/var/lib/g", "dvr": { "dir": "/srv/dvr" } });
    assert_valid(&c);
    c["settings"] = json!({ "dvr": { "dir": "" } });
    assert_error(&c, "settings.dvr.dir", "path");
}

#[test]
fn the_output_id_dvr_is_reserved() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({ "retention_h": 1 });
    c["streams"][0]["outputs"][0]["id"] = json!("dvr");
    assert_error(&c, "streams[0].outputs[0].id", "reserved");
}

#[test]
fn an_on_demand_stream_gets_a_warning() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({ "retention_h": 1 });
    c["streams"][0]["on_demand"] = json!({});
    assert_warning(&c, "streams[0].dvr", "only runs while");
}

/// The archive engine names an archive after the stream id: every valid id must be a valid
/// archive name (1-128 of `[A-Za-z0-9._-]`, no leading dot), so no mapping is needed.
#[test]
fn every_valid_stream_id_is_a_valid_archive_name() {
    let longest = format!("a{}", "-".repeat(63));
    for id in ["0", "a", "npo1_hd-2", "9-lives", "a_b-c", longest.as_str()] {
        let mut c = base();
        c["streams"][0]["id"] = json!(id);
        assert_valid(&c);
        assert!(
            (1..=128).contains(&id.len())
                && !id.starts_with('.')
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "{id}"
        );
    }
    // The rules of the id itself rule everything else out.
    for bad in ["", ".hidden", "A", "a b", "a/b", "ä", &"x".repeat(65)] {
        let mut c = base();
        c["streams"][0]["id"] = json!(bad);
        assert!(!support::errors(&c).is_empty(), "{bad:?} must be refused");
    }
}

#[test]
fn the_example_config_loads() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/dvr.json");
    let loaded = gammity_config::load_file(path).unwrap();
    let dvr = loaded.config.streams[0].dvr.as_ref().unwrap();
    assert_eq!((dvr.retention_h, dvr.max_size_gb), (Some(168), Some(200)));
    assert_eq!(loaded.config.settings.dvr.min_free_gb, 20);
    assert!(loaded.warnings.iter().all(|w| !w.is_error()));
}

#[test]
fn catch_up_settings_parse_with_defaults() {
    let s = StreamDvr::default();
    assert_eq!((s.max_clip_h, s.max_event_h), (6, 6));
    assert!(s.play.is_none() && s.encryption.is_none());
    assert!(DvrSettings::default().flussonic_urls);
    let text = r#"{ "version": 1,
        "settings": { "dvr": { "flussonic_urls": false } },
        "streams": [{ "id": "a", "dvr": { "retention_h": 24, "max_clip_h": 2, "max_event_h": 12,
                        "play": { "require": "user" },
                        "encryption": { "method": "aes-128", "rotate_s": 600 } },
                      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }] }] }"#;
    let config = load_str(text).unwrap().config;
    assert!(!config.settings.dvr.flussonic_urls);
    let dvr = config.streams[0].dvr.as_ref().unwrap();
    assert_eq!((dvr.max_clip_h, dvr.max_event_h), (2, 12));
    assert!(dvr.play.is_some());
    assert_eq!(dvr.encryption.as_ref().unwrap().rotate_s, 600);
    // Defaults stay out of the file.
    let plain = serde_json::to_value(StreamDvr::default()).unwrap();
    assert!(plain.get("max_clip_h").is_none() && plain.get("max_event_h").is_none());
}

#[test]
fn catch_up_settings_are_validated() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "max_clip_h": 0 });
    assert_error(&c, "streams[0].dvr.max_clip_h", "between 1 and 168");
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "max_event_h": 169 });
    assert_error(&c, "streams[0].dvr.max_event_h", "between 1 and 168");
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "play": { "backend": "nope" } });
    assert_error(&c, "streams[0].dvr.play.backend", "nope");
    c["streams"][0]["dvr"] = json!({ "retention_h": 1, "encryption": { "method": "aes-128" } });
    assert_warning(&c, "streams[0].dvr.encryption", "HTTPS");
}

#[test]
fn flussonic_urls_change_live() {
    use gammity_config::diff::restart_required;
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(r#"{ "version": 1, "settings": { "dvr": { "flussonic_urls": false } } }"#)
        .unwrap()
        .config;
    assert!(restart_required(&a.settings, &b.settings).is_empty());
    let c = load_str(r#"{ "version": 1, "settings": { "dvr": { "min_free_gb": 9 } } }"#)
        .unwrap()
        .config;
    assert_eq!(
        restart_required(&a.settings, &c.settings),
        vec!["settings.dvr"]
    );
}

#[test]
fn max_exports_is_validated_and_changes_live() {
    use gammity_config::diff::restart_required;
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    assert_eq!(a.settings.dvr.max_exports, 4);
    let b = load_str(r#"{ "version": 1, "settings": { "dvr": { "max_exports": 9 } } }"#)
        .unwrap()
        .config;
    assert_eq!(b.settings.dvr.max_exports, 9);
    assert!(restart_required(&a.settings, &b.settings).is_empty());
    // The default stays out of the file.
    let plain = serde_json::to_value(&a.settings.dvr).unwrap();
    assert!(plain.get("max_exports").is_none());
    let mut c = base();
    c["settings"] = json!({ "dvr": { "max_exports": 0 } });
    assert_error(&c, "settings.dvr.max_exports", "between 1 and 64");
}

fn pulled() -> serde_json::Value {
    let mut c = base();
    c["link"] = json!({ "upstreams": [
        { "id": "hq", "url": "https://hq.example.net", "peer": "edge",
          "key": "0123456789abcdef0123456789abcdef" } ] });
    c["streams"][0]["inputs"] = json!([{ "id": "g", "type": "gammity", "from": ["hq"] }]);
    c
}

#[test]
fn sync_parses_with_defaults_that_stay_out_of_the_file() {
    let mut c = pulled();
    c["streams"][0]["dvr"] = json!({ "enabled": false, "sync": { "mode": "proxy" } });
    assert_valid(&c);
    let config = load_str(&c.to_string()).unwrap().config;
    let dvr = config.streams[0].dvr.as_ref().unwrap();
    assert!(dvr.proxies() && dvr.serves() && !dvr.enabled);
    assert!(dvr.sync.as_ref().unwrap().from.is_input());
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["streams"][0]["dvr"],
        json!({ "enabled": false, "sync": { "mode": "proxy" } })
    );
    c["streams"][0]["dvr"]["sync"]["from"] = json!(["hq"]);
    assert_valid(&c);
    let config = load_str(&c.to_string()).unwrap().config;
    assert_eq!(
        config.streams[0]
            .dvr
            .as_ref()
            .unwrap()
            .sync
            .as_ref()
            .unwrap()
            .from,
        gammity_config::model::DvrSyncFrom::Upstreams(vec!["hq".to_owned()])
    );
}

#[test]
fn a_repair_records_and_may_encrypt() {
    let mut c = pulled();
    c["streams"][0]["dvr"] = json!({ "retention_h": 24, "sync": { "mode": "repair" },
        "encryption": { "method": "aes-128" } });
    let config = load_str(&c.to_string()).unwrap().config;
    let dvr = config.streams[0].dvr.as_ref().unwrap();
    assert!(dvr.repairs() && dvr.records() && dvr.falls_back());
    assert!(!dvr.mirrors() && !dvr.proxies());
    // A repair fills the holes of a recorded archive: it must record.
    c["streams"][0]["dvr"] = json!({ "enabled": false, "retention_h": 24,
        "sync": { "mode": "repair" } });
    assert_error(&c, "streams[0].dvr.enabled", "enabled to true");
    // Like a recorded archive it needs a limit.
    c["streams"][0]["dvr"] = json!({ "sync": { "mode": "repair" } });
    assert_error(&c, "streams[0].dvr", "retention_h");
}

#[test]
fn a_mirror_keeps_an_archive_and_may_encrypt_it() {
    let mut c = pulled();
    c["streams"][0]["dvr"] = json!({ "retention_h": 24, "sync": { "mode": "mirror" },
        "encryption": { "method": "aes-128" } });
    let config = load_str(&c.to_string()).unwrap().config;
    let dvr = config.streams[0].dvr.as_ref().unwrap();
    assert!(dvr.mirrors() && !dvr.records() && !dvr.proxies());
    // Without an archive there is nothing to mirror into.
    c["streams"][0]["dvr"] = json!({ "enabled": false, "retention_h": 24,
        "sync": { "mode": "mirror" } });
    assert_error(&c, "streams[0].dvr.enabled", "enabled to true");
    // Like a recorded archive it needs a limit.
    c["streams"][0]["dvr"] = json!({ "sync": { "mode": "mirror" } });
    assert_error(&c, "streams[0].dvr", "retention_h");
}

#[test]
fn the_sync_bandwidth_cap_is_bounded() {
    let mut c = pulled();
    c["settings"] = json!({ "dvr": { "sync_mbps": 0 } });
    assert_error(&c, "settings.dvr.sync_mbps", "");
    c["settings"] = json!({ "dvr": { "sync_mbps": 200 } });
    let config = load_str(&c.to_string()).unwrap().config;
    assert_eq!(config.settings.dvr.sync_mbps, Some(200));
}

#[test]
fn proxied_catch_up_cannot_be_encrypted() {
    let mut c = pulled();
    c["streams"][0]["dvr"] = json!({ "enabled": false, "sync": { "mode": "proxy" },
        "encryption": { "method": "aes-128" } });
    assert_error(&c, "streams[0].dvr.encryption", "mirror");
}

#[test]
fn sync_needs_an_upstream_to_relay_from() {
    let mut c = base();
    c["streams"][0]["dvr"] = json!({ "enabled": false, "sync": { "mode": "proxy" } });
    assert_error(&c, "streams[0].dvr.sync.from", "no enabled one");
    let mut c = pulled();
    c["streams"][0]["dvr"] =
        json!({ "enabled": false, "sync": { "mode": "proxy", "from": ["hq", "nope", "hq"] } });
    assert_error(&c, "streams[0].dvr.sync.from[1]", "no upstream \"nope\"");
    assert_error(&c, "streams[0].dvr.sync.from[2]", "named twice");
    c["streams"][0]["dvr"]["sync"]["from"] = json!([]);
    assert_error(&c, "streams[0].dvr.sync.from", "at least one");
    c["streams"][0]["dvr"]["sync"]["from"] = json!("everything");
    assert!(load_str(&c.to_string()).is_err(), "only the keyword input");
}
