//! One test per mapping area of the Astra importer, on small inputs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use gammity_import::{ImportResult, Platform, ReportSeverity};
use serde_json::{Value, json};

fn import(source: &Value) -> ImportResult {
    let result =
        gammity_import::import(Platform::Astra, source.to_string().as_bytes()).expect("imports");
    let issues = gammity_config::validate(&result.config);
    assert!(
        !gammity_config::has_errors(&issues),
        "the import must validate: {issues:?}"
    );
    result
}

fn config(result: &ImportResult) -> Value {
    serde_json::to_value(&result.config).unwrap()
}

fn has(result: &ImportResult, severity: ReportSeverity, needle: &str) -> bool {
    result
        .report
        .iter()
        .any(|r| r.severity == severity && r.message.contains(needle))
}

fn stream(input: &[&str], output: &[&str]) -> Value {
    json!({ "make_stream": [ { "id": "s", "name": "S", "input": input, "output": output } ] })
}

#[test]
fn udp_input_options() {
    let r = import(&stream(
        &["udp://eth0@239.255.1.1:5000#src=192.0.2.1&renew=30&socket_size=1000&pnr=5&timeout=7"],
        &[],
    ));
    let input = &config(&r)["streams"][0]["inputs"][0];
    assert_eq!(input["type"], "udp");
    assert_eq!(input["address"], "239.255.1.1");
    assert_eq!(input["port"], 5000);
    assert_eq!(input["interface"], "eth0");
    assert_eq!(input["source"], "192.0.2.1");
    assert_eq!(input["igmp_renew_s"], 30);
    assert_eq!(input["socket_buffer_kb"], 1);
    assert_eq!(input["pnr"], 5);
    assert_eq!(input["timeout_s"], 7);
}

#[test]
fn http_hls_srt_rtsp_and_file_inputs() {
    let r = import(&stream(
        &[
            "https://cdn.example.com/live.ts#ua=Astra&referrer=https://example.com/",
            "http://cdn.example.com/live.m3u8#bandwidth=2000000",
            "srt://srt.example.com:9000#latency=300&passphrase=0123456789&streamid=x",
            "srt://eth1@:9001",
            "rtsp://camera.example.com/a#udp",
            "file:///srv/slate.ts",
        ],
        &[],
    ));
    let inputs = &config(&r)["streams"][0]["inputs"];
    assert_eq!(inputs[0]["type"], "http");
    assert_eq!(inputs[0]["user_agent"], "Astra");
    assert_eq!(inputs[0]["headers"]["Referer"], "https://example.com/");
    assert_eq!(inputs[1]["type"], "hls");
    assert_eq!(inputs[1]["variant"]["max_bandwidth"], 2_000_000);
    assert_eq!(inputs[2]["mode"], "caller");
    assert_eq!(inputs[2]["latency_ms"], 300);
    assert_eq!(inputs[2]["streamid"], "x");
    assert_eq!(inputs[3]["mode"], "listener");
    assert_eq!(inputs[3]["interface"], "eth1");
    assert_eq!(inputs[4]["transport"], "udp");
    assert_eq!(inputs[5]["path"], "/srv/slate.ts");
    let ids: Vec<&str> = inputs
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["main", "backup", "backup2", "backup3", "backup4", "backup5"]
    );
}

#[test]
fn unknown_input_options_are_reported_and_secrets_hidden() {
    let r = import(&stream(
        &["udp://239.255.1.1#weird=1&passphrase=secret"],
        &[],
    ));
    assert!(has(&r, ReportSeverity::Unsupported, "`weird=1`"));
    assert!(has(&r, ReportSeverity::Unsupported, "`passphrase=***`"));
    assert!(!r.report.iter().any(|i| i.message.contains("secret")));
}

#[test]
fn outputs() {
    let r = import(&stream(
        &["udp://239.255.1.1"],
        &[
            "udp://eth1@239.255.2.1:1234#ttl=8&sap&join&reload=0330&ts_size=204&cbr=6000",
            "rtp://239.255.2.2:5004",
            "srt://receiver.example.com:9000#latency=100",
            "http://0:8000/play/s",
            "http://0:8000/s/index.m3u8",
            "file:///rec/s.ts",
            "udp://239.255.2.3#biss=1234567890AB",
        ],
    ));
    let outputs = &config(&r)["streams"][0]["outputs"];
    assert_eq!(outputs.as_array().unwrap().len(), 5);
    let udp = &outputs[0];
    assert_eq!(udp["ttl"], 8);
    assert_eq!(udp["sap"], true);
    assert_eq!(udp["join"], true);
    assert_eq!(udp["reload"], "03:30");
    assert_eq!(udp["ts_size"], 204);
    assert_eq!(udp["cbr_kbps"], 6000);
    assert_eq!(outputs[1]["rtp"], true);
    assert_eq!(outputs[2]["mode"], "caller");
    assert_eq!(outputs[3]["type"], "http_ts");
    assert_eq!(outputs[3]["path"], "/play/s");
    assert_eq!(outputs[4]["type"], "hls");
    assert!(has(&r, ReportSeverity::Unsupported, "no DVR"));
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "rather than sent clear"
    ));
}

#[test]
fn processing_from_input_options_and_stream_keys() {
    let r = import(&json!({ "make_stream": [ {
        "id": "s",
        "input": [ "udp://239.255.1.1#set_pnr=10&set_tsid=20&map.video=100&map.audio.eng=101&map.pmt=4000&filter=300,301&no_eit&no_tdt&lang=eng" ],
        "service_name": "Name", "service_provider": "Provider"
    } ] }));
    let p = &config(&r)["streams"][0]["processing"];
    assert_eq!(p["set_pnr"], 10);
    assert_eq!(p["set_tsid"], 20);
    assert_eq!(
        p["pid_map"],
        json!([ { "from": "video", "to": 100 }, { "from": "audio:eng", "to": 101 }, { "from": "pmt", "to": 4000 } ])
    );
    assert_eq!(p["drop_pids"], json!([300, 301]));
    assert_eq!(p["psi"]["eit"], "drop");
    assert_eq!(p["psi"]["tdt"], "drop");
    assert_eq!(p["languages"]["audio"], json!(["eng"]));
    assert_eq!(p["service"]["name"], "Name");
    assert_eq!(p["service"]["provider"], "Provider");

    let r = import(
        &json!({ "make_stream": [ { "id": "k", "filter~": "2001,2011", "input": ["udp://239.255.1.1#filter=5"] } ] }),
    );
    let p = &config(&r)["streams"][0]["processing"];
    assert_eq!(p["keep_pids"], json!([2001, 2011]));
    assert!(p.get("drop_pids").is_none());
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "both `filter` and `filter~`"
    ));
}

#[test]
fn failover() {
    let r = import(&json!({ "make_stream": [
        { "id": "a", "backup_type": "passive", "backup_initial_delay": "10", "backup_start_delay": "5",
          "backup_return_delay": "30", "input": [ "udp://239.255.1.1", "udp://239.255.1.2" ] },
        { "id": "b", "backup_type": "disable", "input": [ "udp://239.255.1.3" ] },
        { "id": "c", "backup_type": "active_stop", "input": [ "udp://239.255.1.4#cc_limit=3" ] }
    ] }));
    let c = config(&r);
    assert_eq!(
        c["streams"][0]["backup"],
        json!({ "mode": "passive", "initial_delay_s": 10, "start_delay_s": 5, "return_after_s": 30 })
    );
    assert_eq!(c["streams"][1]["backup"]["mode"], "disabled");
    assert_eq!(c["streams"][2]["backup"]["on_all_failed"], "stop");
    assert_eq!(
        c["streams"][2]["backup"]["fail_on"],
        json!(["no_data", "no_psi", "cc_errors"])
    );
}

#[test]
fn adapters_per_delivery_system() {
    let r = import(&json!({ "dvb_tune": [
        { "id": "s", "type": "S", "adapter": 0, "tp": "11727:V:27500", "fec": "34" },
        { "id": "s2", "type": "S2", "adapter": 1, "tp": "11766:H:27500", "lnb": "9750:10600:11700", "diseqc": 3,
          "modulation": "APSK16", "rolloff": "20", "pls_code": 8, "pls_mode": "gold", "tone": true },
        { "id": "s2b", "type": "S2", "adapter": 2, "frequency": 3840, "polarization": "R", "symbolrate": 30000,
          "lnb": "5150", "diseqc": 5, "diseqc_mode": "1.1" },
        { "id": "t", "type": "T", "adapter": 3, "frequency": 506000, "bandwidth": "7mhz", "modulation": "QAM64",
          "guardinterval": "1/8", "transmitmode": "8K", "hierarchy": "NONE" },
        { "id": "t2", "type": "T2", "adapter": 4, "frequency": 474, "plp_id": 2 },
        { "id": "c", "type": "C", "adapter": 5, "frequency": "362", "symbolrate": "6900", "modulation": "QAM64", "budget": true },
        { "id": "isdb", "type": "ISDBT", "adapter": 6, "frequency": 503 }
    ] }));
    let a = &config(&r)["adapters"];
    assert_eq!(a.as_array().unwrap().len(), 6);
    assert_eq!(
        a[0]["tune"],
        json!({ "system": "dvbs", "frequency_mhz": 11727.0, "polarization": "v", "symbol_rate": 27500, "fec": "3/4" })
    );
    assert_eq!(a[1]["tune"]["modulation"], "16apsk");
    assert_eq!(a[1]["tune"]["rolloff"], "20");
    assert_eq!(a[1]["tune"]["pls"], json!({ "mode": "gold", "code": 8 }));
    assert_eq!(a[1]["diseqc"]["committed"], 3);
    assert_eq!(a[1]["lnb"]["tone"], "on");
    assert_eq!(a[2]["lnb"], json!({ "type": "single", "lof1": 5150.0 }));
    assert_eq!(a[2]["diseqc"]["uncommitted"], 5);
    assert_eq!(a[3]["tune"]["frequency_mhz"], 506.0);
    assert_eq!(a[3]["tune"]["bandwidth_mhz"], 7.0);
    assert_eq!(a[3]["tune"]["transmission_mode"], "8k");
    assert_eq!(a[4]["tune"]["plp_id"], 2);
    assert_eq!(a[5]["tune"]["modulation"], "qam64");
    assert_eq!(a[5]["pid_filter"], "off");
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "`isdbt` is not supported"
    ));
}

#[test]
fn dvb_inputs_follow_renamed_adapters_and_ci() {
    let r = import(&json!({
        "dvb_tune": [ { "id": "Sat One", "type": "S2", "tp": "11766:H:27500" } ],
        "make_stream": [ { "id": "s", "input": [ "dvb://Sat One#pnr=7&cam", "dvb://missing#pnr=7" ] } ]
    }));
    let c = config(&r);
    assert_eq!(c["adapters"][0]["id"], "sat-one");
    assert!(
        c["adapters"][0].get("ci").is_some(),
        "the CI slot is enabled"
    );
    let inputs = c["streams"][0]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["adapter"], "sat-one");
    assert_eq!(inputs[0]["descramble"]["type"], "ci");
    assert!(has(
        &r,
        ReportSeverity::Info,
        "adapter id `Sat One` became `sat-one`"
    ));
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "`missing` is not defined"
    ));
}

#[test]
fn softcams_and_descrambling() {
    let r = import(&json!({
        "softcam": [
            { "id": "cam1", "type": "newcamd", "host": "198.51.100.1", "port": "15000", "user": "u", "pass": "p",
              "caid": "0b00", "disable_emm": true, "timeout": "6" },
            { "id": "cam2", "type": "newcamd", "host": "198.51.100.2", "port": 15001, "user": "u", "pass": "p",
              "key": "00112233445566778899AABBCCDD" },
            { "id": "bad", "type": "newcamd", "host": "", "port": 1, "user": "u", "pass": "p" }
        ],
        "make_stream": [ { "id": "s", "input": [
            "udp://239.255.1.1#cam=cam1&ecm_pid=1600&shift=200",
            "udp://239.255.1.2#cam=bad",
            "udp://239.255.1.3#biss=1234567890AB&no_checksum"
        ] } ]
    }));
    let c = config(&r);
    let cams = &c["softcam"];
    assert_eq!(cams.as_array().unwrap().len(), 2);
    // No key in the Astra config: none in gammity, so the standard newcamd key applies.
    assert!(cams[0].get("des_key").is_none());
    assert_eq!(cams[0]["caid"], "0B00");
    assert_eq!(cams[0]["timeout_s"], 6);
    assert!(cams[0].get("emm").is_none());
    assert_eq!(cams[1]["emm"], true);
    assert_eq!(cams[1]["des_key"], "00112233445566778899AABBCCDD");
    let inputs = &c["streams"][0]["inputs"];
    assert_eq!(
        inputs[0]["descramble"],
        json!({ "type": "cam", "cams": ["cam1"], "ecm_pid": 1600, "shift_ms": 200 })
    );
    assert!(inputs[1].get("descramble").is_none());
    assert_eq!(
        inputs[2]["descramble"],
        json!({ "type": "biss", "key": "1234567890AB", "checksum": "none" })
    );
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "softcam `bad` was not imported"
    ));
    assert!(has(&r, ReportSeverity::Info, "standard newcamd key"));
}

#[test]
fn users_are_disabled_with_an_unusable_password() {
    let r = import(&json!({ "users": {
        "root": { "type": 1, "cipher": "x", "enable": true, "ip": "192.0.2.0/24" },
        "watch": { "type": 2 },
        "tv": { "type": 3, "conlimit": 2 },
        "odd": { "type": 9 }
    } }));
    let users = config(&r)["users"].as_array().unwrap().clone();
    assert_eq!(users.len(), 3);
    for u in &users {
        assert_eq!(u["enabled"], false);
        assert!(
            u["password_hash"]
                .as_str()
                .unwrap()
                .starts_with("$argon2id$")
        );
    }
    let roles: Vec<&str> = users.iter().map(|u| u["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["admin", "stream", "observer"]);
    assert_eq!(users[0]["allow"], json!(["192.0.2.0/24"]));
    assert!(has(&r, ReportSeverity::Unsupported, "unknown user type 9"));
    assert!(has(&r, ReportSeverity::Unsupported, "`conlimit`"));
}

#[test]
fn http_play_settings_and_access() {
    let r = import(&json!({
        "settings": { "http_play_stream": true, "http_play_hls": true, "http_play_playlist": true,
                      "trusted_proxies": "10.0.0.0/8", "auth": { "http_ip_allow": "192.0.2.0/24", "http_ip_deny": "192.0.2.9" } },
        "hls": { "duration": 3, "quantity": 6 },
        "categories": [ "Genre" ],
        "make_stream": [ { "id": "s", "groups": { "Genre": "Movies" }, "input": [ "udp://239.255.1.1" ] } ]
    }));
    let c = config(&r);
    let outputs = &c["streams"][0]["outputs"];
    assert_eq!(outputs[0], json!({ "type": "http_ts", "id": "play" }));
    assert_eq!(outputs[1]["type"], "hls");
    assert_eq!(outputs[1]["segment_s"], 3);
    assert_eq!(outputs[1]["window"], 6);
    assert_eq!(
        outputs[1]["on_demand"], true,
        "http_play_hls outputs run on demand"
    );
    assert_eq!(c["http"]["playlist"]["enabled"], true);
    assert_eq!(c["http"]["trusted_proxies"], json!(["10.0.0.0/8"]));
    assert_eq!(c["auth"]["play"]["allow"], json!(["192.0.2.0/24"]));
    // The IP deny list and the other removed access options are reported, not converted.
    assert!(c["auth"]["play"].get("deny").is_none());
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "IP deny list is not converted"
    ));
    assert_eq!(c["streams"][0]["category"], "Movies");
}

#[test]
fn epg_export_becomes_an_eit_source_and_an_xmltv_file() {
    let r = import(&json!({ "make_stream": [ {
        "id": "news", "input": [ "udp://239.255.1.1#pnr=12" ],
        "epg_export": "file:///var/www/html/news.xml", "xmltv_id": "news.example", "epg_export_codepage": "21"
    }, {
        "id": "other", "input": [ "udp://239.255.1.2" ], "epg_export": "http://epg.example.com/push"
    } ] }));
    let epg = &config(&r)["epg"];
    assert_eq!(
        epg["sources"][0],
        json!({ "id": "eit-news", "type": "eit", "stream": "news", "tables": "actual", "services": [12] })
    );
    assert_eq!(
        epg["exports"][0],
        json!({ "id": "news", "sources": ["eit-news"], "file": "/var/www/html/news.xml", "channel_id": "news.example" })
    );
    assert_eq!(epg["exports"].as_array().unwrap().len(), 1);
    assert!(has(&r, ReportSeverity::Unsupported, "only files are"));
}

#[test]
fn epg_export_without_xmltv_id_uses_the_astra_stream_id() {
    let r = import(&json!({ "make_stream": [ {
        "id": "News HD", "input": [ "udp://239.255.1.1#pnr=12" ],
        "epg_export": "file:///var/www/html/news.xml"
    }, {
        "id": "b", "input": [ "udp://239.255.1.2" ], "epg_export": "file:///var/www/html/b.xml"
    } ] }));
    let c = config(&r);
    let epg = &c["epg"];
    // Exactly as Astra writes it, not the sanitized gammity id.
    assert_eq!(epg["exports"][0]["channel_id"], "News HD");
    assert_eq!(epg["exports"][1]["channel_id"], "b");
    // The single-service export does not trip the "same id for every channel" warning.
    let issues = gammity_config::validate(&r.config);
    assert!(
        !issues.iter().any(|i| i.path == "epg.exports[0].channel_id"),
        "{issues:?}"
    );
}

#[test]
fn srt_interface_is_kept_with_a_warning_about_ambiguity() {
    let r = import(&stream(&["srt://eth1@:9001"], &["srt://eth0@:9002"]));
    let c = config(&r);
    assert_eq!(c["streams"][0]["inputs"][0]["interface"], "eth1");
    assert_eq!(c["streams"][0]["outputs"][0]["interface"], "eth0");
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "first IPv4 address of `eth0`"
    ));
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "first IPv4 address of `eth1`"
    ));
}

#[test]
fn ids_are_sanitized_unique_and_reported() {
    let r = import(&json!({ "make_stream": [
        { "id": "News HD", "input": [ "udp://239.255.1.1" ] },
        { "id": "news-hd", "input": [ "udp://239.255.1.2" ] },
        { "name": "Без имени", "input": [ "udp://239.255.1.3" ] }
    ] }));
    let ids: Vec<String> = config(&r)["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["news-hd", "news-hd-2", "stream"]);
    assert!(has(
        &r,
        ReportSeverity::Info,
        "`news-hd` became `news-hd-2`"
    ));
}

#[test]
fn disabled_streams_stay_disabled_and_multi_service_mpts_is_unsupported() {
    let r = import(&json!({ "make_stream": [
        { "id": "a", "enable": false, "input": [ "udp://239.255.1.1" ] },
        { "id": "m", "type": "mpts", "input": [ "udp://239.255.1.2" ],
          "sdt": [ { "name": "A", "pnr": 1 }, { "name": "B", "pnr": 2 } ] },
        { "id": "n", "type": "mpts", "input": [ "udp://239.255.1.3" ] }
    ] }));
    let c = config(&r);
    assert_eq!(c["streams"].as_array().unwrap().len(), 1);
    assert_eq!(c["streams"][0]["enabled"], false);
    assert!(has(&r, ReportSeverity::Unsupported, "MPTS with 2 services"));
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "without an `sdt` service"
    ));
}

#[test]
fn single_service_mpts_becomes_a_stream() {
    let r = import(&json!({ "make_stream": [ {
        "type": "mpts", "id": 3663, "name": "RTL", "enable": false,
        "tsid": 3663, "onid": 3000, "country": "NLD", "offset": "60", "nit_other": [],
        "sdt": [ { "type": 1, "name": "RTL", "pnr": 3663, "provider": "Example" } ],
        "input": [ "srt://192.0.2.10:3663#ua=headend&latency=3000", "udp://lo@239.255.9.1:3663" ],
        "output": [ "udp://multicast@239.255.0.30:1234" ]
    } ] }));
    let c = config(&r);
    let s = &c["streams"][0];
    assert_eq!(s["id"], "3663");
    assert_eq!(s["enabled"], false);
    assert_eq!(s["inputs"].as_array().unwrap().len(), 1);
    assert_eq!(s["inputs"][0]["type"], "srt");
    assert_eq!(s["inputs"][0]["host"], "192.0.2.10");
    assert_eq!(s["inputs"][0]["latency_ms"], 3000);
    let p = &s["processing"];
    assert_eq!(p["set_pnr"], 3663);
    assert_eq!(p["set_tsid"], 3663);
    assert_eq!(p["set_onid"], 3000);
    assert_eq!(p["service"]["name"], "RTL");
    assert_eq!(p["service"]["provider"], "Example");
    assert_eq!(p["service"]["type"], 1);
    assert_eq!(p["psi"]["tdt"], "generate");
    assert_eq!(s["outputs"][0]["interface"], "multicast");
    assert_eq!(s["outputs"][0]["address"], "239.255.0.30");
    assert!(has(&r, ReportSeverity::Info, "EIT feed not converted"));
    assert!(has(&r, ReportSeverity::Unsupported, "`ua=headend`"));
    assert_eq!(
        p["psi"]["tot"],
        json!({ "country": "NLD", "offset": "+01:00" })
    );
    assert!(has(&r, ReportSeverity::Info, "TOT offsets"));
}

#[test]
fn mpts_keeps_a_real_backup_input() {
    let r = import(&json!({ "make_stream": [ {
        "type": "mpts", "id": "m", "sdt": [ { "name": "A", "pnr": 1 } ],
        "input": [ "udp://239.255.1.1:1234", "udp://127.0.0.1:5000", "udp://239.255.1.2:1234" ]
    } ] }));
    let c = config(&r);
    assert_eq!(c["streams"][0]["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(c["streams"][0]["inputs"][1]["address"], "239.255.1.2");
}

#[test]
fn lua_scripts_use_variable_names_for_references() {
    let src = r#"
cam = newcamd({ host = "198.51.100.5", port = 15000, user = "u", pass = "p" })
sat = dvb_tune { type = "S2", adapter = 0, tp = "11766:H:27500" }
make_channel({ name = "One", input = { "dvb://sat#pnr=1&cam=cam" }, output = { "udp://239.255.9.1:1234" } })
"#;
    let r = gammity_import::import(Platform::Astra, src.as_bytes()).unwrap();
    let c = config(&r);
    assert_eq!(c["adapters"][0]["id"], "sat");
    assert_eq!(c["softcam"][0]["id"], "cam");
    assert_eq!(c["streams"][0]["id"], "one");
    assert_eq!(c["streams"][0]["inputs"][0]["adapter"], "sat");
    assert_eq!(
        c["streams"][0]["inputs"][0]["descramble"]["cams"],
        json!(["cam"])
    );
}

#[test]
fn t2mi_options_become_the_t2mi_setting_of_network_and_file_inputs() {
    let r = import(&stream(
        &[
            "udp://239.255.1.1:5000#t2mi_pid=4096&plp=2",
            "http://cdn.example.com/feed.ts#t2mi_pid=100",
            "file:///srv/feed.ts#t2mi=4096",
        ],
        &[],
    ));
    let inputs = &config(&r)["streams"][0]["inputs"];
    assert_eq!(inputs[0]["t2mi"], json!({ "pid": 4096, "plp": 2 }));
    assert_eq!(inputs[1]["t2mi"], json!({ "pid": 100 }));
    assert_eq!(inputs[2]["t2mi"], json!({ "pid": 4096 }));
    assert!(has(&r, ReportSeverity::Warning, "synthetic streams"));
    // Nothing of the options is left over as "not converted".
    assert!(!has(&r, ReportSeverity::Unsupported, "input option"));
}

#[test]
fn t2mi_without_a_pid_or_on_a_dvb_input_is_not_imported() {
    let r = import(&stream(
        &["udp://239.255.1.1:5000#t2mi", "udp://239.255.1.2:5000"],
        &[],
    ));
    let inputs = &config(&r)["streams"][0]["inputs"];
    assert_eq!(inputs.as_array().unwrap().len(), 1, "{inputs}");
    assert!(has(&r, ReportSeverity::Unsupported, "needs the PID"));

    let source = json!({
        "dvb_tune": [ { "id": "sat", "type": "S2", "tp": "11778:v:27500", "lof1": 9750 } ],
        "make_stream": [ { "id": "s", "name": "S",
            "input": ["dvb://sat#t2mi_pid=4096", "udp://239.255.1.2:5000"] } ],
    });
    let r = import(&source);
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "only converted on udp, http, srt and file"
    ));
}

#[test]
fn unreadable_input_is_an_error() {
    assert!(gammity_import::import(Platform::Astra, b"").is_err());
    let err = gammity_import::import(Platform::Astra, b"{ \"make_stream\": [ }").unwrap_err();
    assert_eq!(err.line, Some(1));
    assert!(gammity_import::import(Platform::Astra, b"print('hello')").is_err());
    assert!(gammity_import::import(Platform::Astra, &[0xff, 0xfe, 0x00]).is_err());
}

#[test]
fn mpts_tot_offset_becomes_a_fixed_tot() {
    let mpts = |id: &str, extra: Value| {
        let mut e = json!({
            "type": "mpts", "id": id, "sdt": [ { "name": "A", "pnr": 1 } ],
            "input": [ "udp://239.255.1.2:1234" ],
        });
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        e
    };
    let r = import(&json!({ "make_stream": [
        mpts("a", json!({ "country": "NLD", "offset": "60" })),
        mpts("b", json!({ "country": "BRA", "offset": -180 })),
        mpts("c", json!({ "country": "NLD", "offset": "60", "no_tdt": true })),
        mpts("d", json!({ "country": "nl", "offset": "60" })),
    ] }));
    let c = config(&r);
    let psi = |i: usize| &c["streams"][i]["processing"]["psi"];
    assert_eq!(
        psi(0)["tot"],
        json!({ "country": "NLD", "offset": "+01:00" })
    );
    assert_eq!(
        psi(1)["tot"],
        json!({ "country": "BRA", "offset": "-03:00" })
    );
    assert_eq!(psi(2)["tdt"], "drop");
    assert!(psi(2).get("tot").is_none());
    assert!(psi(3).get("tot").is_none());
    // The daylight saving hint appears once; only the invalid country is reported.
    let infos = r
        .report
        .iter()
        .filter(|i| i.severity == ReportSeverity::Info && i.message.contains("TOT offsets"))
        .count();
    assert_eq!(infos, 1);
    assert!(has(&r, ReportSeverity::Unsupported, "country `nl`"));
}

#[test]
fn unicable_options_become_lnb_unicable() {
    let r = import(&json!({ "dvb_tune": [
        { "id": "u1", "type": "S2", "adapter": 0, "tp": "11954:H:27500",
          "unicable": 1, "uni_scr": 3, "uni_frequency": 1400, "uni_pos": "b", "uni_pin": 7,
          "diseqc": 1, "tone": true },
        { "id": "u2", "type": "S2", "adapter": 1, "tp": "11954:H:27500",
          "unicable": "EN50607", "uni_scr": 12, "uni_frequency": "1516", "uni_pos": 9 },
        { "id": "u3", "type": "S2", "adapter": 2, "tp": "11954:H:27500", "unicable": "2:1210" },
        { "id": "u4", "type": "S2", "adapter": 3, "tp": "11954:H:27500", "unicable": 1 },
        { "id": "off", "type": "S2", "adapter": 4, "tp": "11954:H:27500", "unicable": false }
    ] }));
    let a = &config(&r)["adapters"];
    assert_eq!(
        a[0]["lnb"],
        json!({ "unicable": { "version": 1, "scr": 3, "frequency_mhz": 1400.0, "position": "b", "pin": 7 } })
    );
    assert!(
        a[0].get("diseqc").is_none(),
        "diseqc does not apply with Unicable"
    );
    assert_eq!(
        a[1]["lnb"]["unicable"],
        json!({ "version": 2, "scr": 12, "frequency_mhz": 1516.0, "position": 9 })
    );
    // The `scr:frequency` shorthand; the version stays 1 unless asked.
    assert_eq!(a[2]["lnb"]["unicable"]["scr"], 2);
    assert_eq!(a[2]["lnb"]["unicable"]["frequency_mhz"], 1210.0);
    // Without scr and frequency nothing can be converted: reported, adapter kept.
    assert!(a[3].get("lnb").is_none());
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "without `uni_scr` and `uni_frequency`"
    ));
    assert!(a[4].get("lnb").is_none());
    assert!(has(&r, ReportSeverity::Warning, "Unicable converted"));
    assert!(has(&r, ReportSeverity::Warning, "diseqc does not apply"));
}

fn packages_input() -> Value {
    json!({
        "make_stream": [
            { "id": "movies", "packages": ["Gold", "Sports"], "input": [ "udp://239.255.1.1" ] },
            { "id": "sport", "packages": ["Sports"], "input": [ "udp://239.255.1.2" ] },
            { "id": "news", "input": [ "udp://239.255.1.3" ] }
        ],
        "users": {
            "gold": { "type": 3, "token": "gold-token", "packages": ["Gold", "Sports"] },
            "sports": { "type": 3, "packages": ["Sports"] },
            "ghost": { "type": 3, "token": "ghost-token", "packages": ["Nothing"] },
            "plain": { "type": 3 }
        }
    })
}

#[test]
fn users_with_packages_become_static_backend_entries_with_expanded_streams() {
    let r = import(&packages_input());
    let c = config(&r);
    let backends = c["auth"]["backends"].as_array().unwrap();
    assert_eq!(backends.len(), 1);
    let b = &backends[0];
    assert_eq!(b["type"], "static");
    assert_eq!(b["id"], "astra-users");
    // A user with a token becomes a token entry; the packages are expanded to stream ids,
    // without duplicates.
    assert_eq!(
        b["tokens"],
        json!([{ "token": "gold-token", "user": "gold", "streams": ["movies", "sport"] }])
    );
    // Without a token it becomes a user entry (no password: only a gammity user matches).
    assert_eq!(
        b["users"],
        json!([{ "name": "sports", "streams": ["movies", "sport"] }])
    );
    // No `packages` anywhere in the output.
    assert!(!serde_json::to_string(&c).unwrap().contains("packages"));
    assert!(has(
        &r,
        ReportSeverity::Info,
        "became an entry of the static access backend"
    ));
}

#[test]
fn a_package_without_streams_never_becomes_an_open_entry() {
    let r = import(&packages_input());
    // `ghost` has a package no stream lists: an empty `streams` list would admit every
    // stream, so no entry is made.
    let c = config(&r);
    let text = serde_json::to_string(&c["auth"]).unwrap();
    assert!(!text.contains("ghost"), "{text}");
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "no stream lists package `Nothing`"
    ));
    assert!(has(
        &r,
        ReportSeverity::Warning,
        "no play access was created"
    ));
}

#[test]
fn removed_access_options_are_reported_as_warnings() {
    let r = import(&json!({
        "settings": { "auth": { "securetoken": "x", "http_token_deny": "abc" } },
        "make_stream": [ { "id": "s", "input": [ "udp://239.255.1.1" ] } ]
    }));
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "securetoken is not converted"
    ));
    assert!(has(
        &r,
        ReportSeverity::Unsupported,
        "token deny list is not converted"
    ));
    let c = config(&r);
    assert!(c.get("auth").is_none_or(|a| a.get("play").is_none()));
}

fn access_backend(r: &ImportResult) -> Option<Value> {
    config(r)["auth"]["backends"].get(0).cloned()
}

#[test]
fn disabled_and_unknown_type_users_get_no_play_access() {
    let r = import(&json!({
        "make_stream": [ { "id": "s", "packages": ["P"], "input": [ "udp://239.255.1.1" ] } ],
        "users": {
            "off": { "type": 3, "enable": false, "token": "t-off", "packages": ["P"] },
            "odd": { "type": 9, "token": "t-odd", "packages": ["P"] },
            "on": { "type": 3, "token": "t-on", "packages": ["P"] }
        }
    }));
    let b = access_backend(&r).expect("one backend");
    assert_eq!(
        b["tokens"],
        json!([{ "token": "t-on", "user": "on", "streams": ["s"] }])
    );
    let text = serde_json::to_string(&config(&r)["auth"]).unwrap();
    assert!(!text.contains("t-off") && !text.contains("t-odd"), "{text}");
    assert!(has(&r, ReportSeverity::Info, "disabled in Astra"));
    assert!(has(&r, ReportSeverity::Unsupported, "unknown user type 9"));
}

#[test]
fn expire_becomes_expires_or_the_entry_is_skipped_with_a_warning() {
    let r = import(&json!({
        "make_stream": [ { "id": "s", "packages": ["P"], "input": [ "udp://239.255.1.1" ] } ],
        "users": {
            "secs": { "type": 3, "token": "t-secs", "packages": ["P"], "expire": 1893456000 },
            "millis": { "type": 3, "token": "t-ms", "packages": ["P"], "expire": "1893456000000" },
            "days": { "type": 3, "token": "t-days", "packages": ["P"], "expire": 30 },
            "text": { "type": 3, "token": "t-text", "packages": ["P"], "expire": "soon" }
        }
    }));
    let b = access_backend(&r).unwrap();
    assert_eq!(
        b["tokens"],
        json!([
            { "token": "t-ms", "user": "millis", "streams": ["s"], "expires": 1893456000 },
            { "token": "t-secs", "user": "secs", "streams": ["s"], "expires": 1893456000 }
        ])
    );
    let text = serde_json::to_string(&config(&r)["auth"]).unwrap();
    assert!(
        !text.contains("t-days") && !text.contains("t-text"),
        "{text}"
    );
    assert!(has(&r, ReportSeverity::Warning, "not a Unix time"));
    assert!(has(&r, ReportSeverity::Warning, "not a number"));
}

#[test]
fn a_packages_key_that_yields_no_stream_never_gives_an_open_entry() {
    for packages in [
        json!("Gold"),
        json!([1, null, {}]),
        json!([]),
        json!(["Unknown"]),
        json!({ "Gold": true }),
    ] {
        let r = import(&json!({
            "make_stream": [ { "id": "s", "packages": ["Gold"], "input": [ "udp://239.255.1.1" ] } ],
            "users": { "u": { "type": 3, "token": "t-u", "packages": packages } }
        }));
        let text = serde_json::to_string(&config(&r)["auth"]).unwrap_or_default();
        assert!(!text.contains("t-u"), "{packages}: {text}");
        assert!(
            has(&r, ReportSeverity::Warning, "no play access was created"),
            "{packages}"
        );
    }
    // Without a `packages` key a token is valid everywhere, as in Astra.
    let r = import(&json!({
        "make_stream": [ { "id": "s", "input": [ "udp://239.255.1.1" ] } ],
        "users": { "u": { "type": 3, "token": "t-u" } }
    }));
    assert_eq!(
        access_backend(&r).unwrap()["tokens"],
        json!([{ "token": "t-u", "user": "u" }])
    );
}
