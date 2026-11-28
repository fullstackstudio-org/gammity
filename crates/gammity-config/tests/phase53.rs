//! Validation of the phase 5.3 additions: on-demand streams, playlist fields, monitoring
//! exporters, syslog and the new `http` keys.

#![allow(clippy::unwrap_used)]

mod support;

use gammity_config::{load_str, model::Config};
use serde_json::json;
use support::{assert_error, assert_valid, assert_warning, base};

#[test]
fn on_demand_cannot_be_combined_with_outputs_that_push() {
    let mut c = base();
    c["streams"][0]["on_demand"] = json!({ "idle_timeout_s": 30 });
    assert_valid(&c);

    for (output, what) in [
        (
            json!({ "id": "u", "type": "udp", "address": "239.1.1.2", "port": 5000 }),
            "udp",
        ),
        (
            json!({ "id": "s", "type": "srt", "mode": "caller", "host": "example.net", "port": 9000 }),
            "srt caller",
        ),
    ] {
        let mut c = base();
        c["streams"][0]["on_demand"] = json!({});
        c["streams"][0]["outputs"]
            .as_array_mut()
            .unwrap()
            .push(output);
        assert_error(&c, "streams[0].outputs[1]", what);
    }

    // Outputs that wait for clients, and disabled pushing outputs, are fine.
    let mut c = base();
    c["streams"][0]["on_demand"] = json!({});
    let outputs = c["streams"][0]["outputs"].as_array_mut().unwrap();
    outputs.push(json!({ "id": "l", "type": "srt", "mode": "listener", "port": 9000 }));
    outputs.push(json!({ "id": "h", "type": "hls" }));
    outputs.push(
        json!({ "id": "u", "type": "udp", "address": "239.1.1.2", "port": 5000, "enabled": false }),
    );
    assert_valid(&c);

    let mut c = base();
    c["streams"][0]["on_demand"] = json!({ "idle_timeout_s": 0 });
    assert_error(&c, "streams[0].on_demand.idle_timeout_s", "at least 1");
}

#[test]
fn playlist_fields_are_checked() {
    let mut c = base();
    c["streams"][0]["category"] = json!("News");
    c["streams"][0]["logo"] = json!("https://img.example.net/a.png");
    c["streams"][0]["tvg_id"] = json!("a.nl");
    assert_valid(&c);

    for (field, bad) in [
        ("category", "has \"quotes\""),
        ("category", ""),
        ("tvg_id", "line\nbreak"),
    ] {
        let mut c = base();
        c["streams"][0][field] = json!(bad);
        assert_error(&c, &format!("streams[0].{field}"), "single-line text");
    }
    let mut c = base();
    c["streams"][0]["logo"] = json!("ftp://example.net/a.png");
    assert_error(&c, "streams[0].logo", "http");
}

#[test]
fn http_playlist_and_metrics_keys_round_trip() {
    let mut c = base();
    c["http"]["metrics_public"] = json!(true);
    c["http"]["playlist"] =
        json!({ "enabled": true, "default_output": "ts", "include_disabled": true });
    assert_valid(&c);
    let text = serde_json::to_string(&c).unwrap();
    let loaded: Config = load_str(&text).unwrap().config;
    assert!(loaded.http.metrics_public);
    assert!(loaded.http.playlist.enabled);
    // Defaults are not written back.
    let canonical = Config::to_canonical_json(
        &load_str(&serde_json::to_string(&base()).unwrap())
            .unwrap()
            .config,
    );
    assert!(!canonical.contains("playlist"), "{canonical}");
    assert!(!canonical.contains("metrics_public"), "{canonical}");
    assert!(!canonical.contains("monitoring"), "{canonical}");
}

#[test]
fn syslog_addresses_are_checked() {
    for good in [
        "udp://127.0.0.1:514",
        "logs.example.net:514",
        "unix:///dev/log",
        "/dev/log",
        "udp://[::1]:514",
    ] {
        let mut c = base();
        c["logging"] = json!({ "syslog": { "address": good, "facility": "local3" } });
        assert_valid(&c);
    }
    for bad in [
        "",
        "nonsense",
        "udp://host",
        "udp://host:0",
        "unix://relative",
        "tcp://h:1",
    ] {
        let mut c = base();
        c["logging"] = json!({ "syslog": { "address": bad } });
        assert_error(&c, "logging.syslog.address", "");
    }
    let mut c = base();
    c["logging"] = json!({ "syslog": { "address": "/dev/log", "app_name": "has space" } });
    assert_error(&c, "logging.syslog.app_name", "printable");
    // The old "not supported yet" is gone: file logging and JSON are accepted.
    let mut c = base();
    c["logging"] = json!({ "format": "json", "file": { "path": "/var/log/g.log" } });
    assert_valid(&c);
}

#[test]
fn monitoring_exporters_are_checked() {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [
        { "type": "influxdb", "id": "i", "url": "http://influx:8086", "org": "o", "bucket": "b",
          "token": "${env:INFLUX_TOKEN_FOR_TEST}" },
        { "type": "webhook", "id": "w", "url": "https://hooks.example.net/x",
          "events": ["input_switch", "stream_offair"], "errors_threshold": 50 },
        { "type": "zabbix", "id": "z", "address": "zbx.example.net", "host": "gammity-1" }
    ] });
    assert_valid(&c);
    assert_warning(
        &c,
        "monitoring.exporters[0].token",
        "INFLUX_TOKEN_FOR_TEST is not set",
    );

    let mut c = base();
    c["monitoring"] = json!({ "exporters": [
        { "type": "influxdb", "id": "x", "url": "influx:8086", "org": "o", "bucket": "b" },
        { "type": "influxdb", "id": "x", "url": "http://i", "bucket": "b" },
        { "type": "influxdb", "id": "v1", "api": "v1", "url": "http://i" },
        { "type": "influxdb", "id": "v1b", "api": "v1", "url": "http://i", "database": "d",
          "password": "pw" },
        { "type": "webhook", "id": "w", "url": "http://h", "events": ["input_up", "input_up"],
          "errors_threshold": 0 },
        { "type": "zabbix", "id": "z", "address": "", "host": "" },
    ] });
    assert_error(&c, "monitoring.exporters[0].url", "http");
    assert_error(&c, "monitoring.exporters[1].id", "also appears");
    assert_error(&c, "monitoring.exporters[1].org", "required");
    assert_error(&c, "monitoring.exporters[2].database", "required");
    assert_error(&c, "monitoring.exporters[3].username", "required");
    assert_error(&c, "monitoring.exporters[4].events[1]", "duplicate");
    assert_error(&c, "monitoring.exporters[4].errors_threshold", "at least 1");
    assert_error(&c, "monitoring.exporters[5].address", "host");
    assert_error(&c, "monitoring.exporters[5].host", "empty");
}

#[test]
fn exporter_secrets_are_redacted_in_the_served_config() {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [
        { "type": "influxdb", "id": "i", "url": "http://influx:8086", "org": "o", "bucket": "b",
          "token": "super-secret" },
        { "type": "webhook", "id": "w", "url": "http://h", "headers": { "Authorization": "Bearer x" } }
    ] });
    let config = load_str(&serde_json::to_string(&c).unwrap())
        .unwrap()
        .config;
    let mut value = serde_json::to_value(&config).unwrap();
    gammity_config::redact::redact(&mut value);
    let text = value.to_string();
    assert!(!text.contains("super-secret"), "{text}");
    assert!(!text.contains("Bearer x"), "{text}");
}
