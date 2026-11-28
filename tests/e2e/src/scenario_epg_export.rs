//! XMLTV export (task 4.5): an `eit` source (an MPTS file with EIT for three services, as
//! the input of a stream) and an XMLTV source exported together as one XMLTV document, as a
//! file on disk and as a URL on the HTTP listener. The document is validated against the
//! XMLTV DTD with `xmllint` (when installed), the channel ids come from a template and an
//! `id_map` (in `channel` and in `programme@channel`), and a change of the `id_map` in the
//! config file reaches the file and the URL while the stream keeps running.

use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::hls;
use crate::process::{Gammity, StartOptions, TempDir};
use crate::scenario_eit_source::{EVENT_S, ONID, SERVICES, TSID, api, fixture_with_eit, starts};
use crate::scenario_epg::{NOW_TITLE, xmltv};
use crate::tools;

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .expect("valid gzip");
    out
}

/// Checks `file` with xmllint: against the XMLTV DTD when `XMLTV_DTD` points to a copy of it
/// (the DTD is GPL-2.0 licensed and therefore not part of this repository), otherwise only for
/// well-formedness.
fn validate(dtd_path: Option<&std::path::Path>, file: &std::path::Path) {
    if !tools::have("xmllint") {
        return;
    }
    let Some(dtd_path) = dtd_path else {
        eprintln!("NOTE: XMLTV_DTD is not set; checking well-formedness only");
        let out = std::process::Command::new("xmllint")
            .arg("--noout")
            .arg(file)
            .output()
            .expect("run xmllint");
        assert!(
            out.status.success(),
            "xmllint rejected {}:\n{}",
            file.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let out = std::process::Command::new("xmllint")
        .arg("--noout")
        .arg("--dtdvalid")
        .arg(dtd_path)
        .arg(file)
        .output()
        .expect("run xmllint");
    assert!(
        out.status.success(),
        "xmllint rejected {}:\n{}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn get_ok(g: &Gammity, path: &str) -> hls::Reply {
    let reply = hls::get(g.http_port, path, "gammity-e2e")
        .await
        .unwrap_or_else(|e| panic!("GET {path}: {e}"));
    assert_eq!(
        reply.status,
        200,
        "GET {path}: {}",
        String::from_utf8_lossy(&reply.body)
    );
    reply
}

async fn export_status(g: &Gammity) -> Value {
    api(g, "/api/v1/epg/exports")
        .await
        .as_array()
        .and_then(|a| a.iter().find(|e| e["id"] == "mix"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Polls `f` for 40 seconds.
async fn eventually<T>(what: &str, g: &Gammity, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn epg_section(guide: &std::path::Path, out: &std::path::Path, id_map: &Value) -> Value {
    json!({
        "sources": [
            { "id": "sig", "type": "eit", "stream": "mpts" },
            { "id": "guide", "path": guide }
        ],
        "exports": [{
            "id": "mix", "http": true, "write_interval_s": 1, "file": out,
            "channel_id": "{service_name}.dvb",
            "id_map": id_map
        }]
    })
}

pub async fn export_eit_and_xmltv(fx: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let dir = TempDir::new("epg-export");
    let ts = dir.path().join("mpts_eit.ts");
    std::fs::write(&ts, fixture_with_eit(fx, now)).expect("write fixture");
    let guide = dir.path().join("guide.xml");
    std::fs::write(&guide, xmltv(now).0).expect("write guide");
    let out = dir.path().join("out").join("mix.xml");
    let dtd = std::env::var_os("XMLTV_DTD").map(std::path::PathBuf::from);

    let g = Gammity::start_with(
        json!([{
            "id": "mpts",
            "inputs": [{ "type": "file", "id": "in", "path": ts, "loop": true }]
        }]),
        StartOptions {
            extra: Some(json!({
                "epg": epg_section(&guide, &out, &json!({ "ch1": "kanaal-een.nl" }))
            })),
            ..StartOptions::default()
        },
    );

    // Wait until both sources are in the export: 3 EIT services and the XMLTV channel.
    let status = eventually("the export of both sources", &g, async || {
        let s = export_status(&g).await;
        (s["state"] == "ok" && s["channels"] == 4 && s["writes"].as_u64() >= Some(1)).then_some(s)
    })
    .await;
    assert_eq!(status["sources"], json!(["sig", "guide"]), "{status}");
    assert_eq!(status["url_xml"], "/epg/mix.xml");

    // Wait for the complete schedule of all three services, then for the export to have
    // caught up with it (the EIT source publishes as sections arrive).
    // The export window starts at the current hour; the fixture's events were laid out
    // around the start of the test.
    let expected = |at: i64| -> u64 {
        let hour = at - at.rem_euclid(3600);
        let eit = starts(now).iter().filter(|&&s| s + EVENT_S > hour).count() * SERVICES.len();
        (eit + 12) as u64
    };
    let status = eventually("the complete export", &g, async || {
        let s = export_status(&g).await;
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs() as i64;
        (s["state"] == "ok" && s["channels"] == 4 && s["programmes"].as_u64() == Some(expected(at)))
            .then_some(s)
    })
    .await;
    assert!(
        status["warnings"].as_array().unwrap().is_empty(),
        "{status}"
    );

    // The file validates, and the URL gives the same document.
    let on_disk = std::fs::read(&out).expect("export file");
    validate(dtd.as_deref(), &out);
    let xml = String::from_utf8(on_disk.clone()).expect("utf-8");
    let url = get_ok(&g, "/epg/mix.xml").await;
    assert_eq!(
        url.header("content-type"),
        Some("application/xml; charset=utf-8")
    );
    assert_eq!(url.body, on_disk, "file and URL differ");
    let gz = get_ok(&g, "/epg/mix.xml.gz").await;
    assert_eq!(gz.header("content-type"), Some("application/gzip"));
    assert_eq!(gunzip(&gz.body), on_disk);
    let etag = url.header("etag").expect("etag").to_owned();
    assert!(url.header("last-modified").is_some());

    // The EIT channels follow the template, the XMLTV channel the export's id_map; the same
    // ids are in `programme@channel`.
    for id in ["één.dvb", "twee.dvb", "drie.dvb", "kanaal-een.nl"] {
        assert!(
            xml.contains(&format!("<channel id=\"{id}\">")),
            "{id}\n{xml}"
        );
        assert!(xml.contains(&format!("channel=\"{id}\"")), "{id}");
    }
    assert!(!xml.contains("id=\"ch1\"") && !xml.contains("channel=\"ch1\""));
    assert!(!xml.contains(&format!("{}.{TSID}.{ONID}", SERVICES[0].0)));
    // Texts from both kinds of source (the SDT names carry no language).
    assert!(xml.contains("<display-name>Kanaal 1</display-name>"));
    assert!(xml.contains("<display-name>Twee ☕</display-name>"));
    assert!(xml.contains(&format!(
        "<title lang=\"nl\">{}</title>",
        NOW_TITLE.replace('&', "&amp;")
    )));
    assert!(xml.contains("<rating system=\"kijkwijzer\"><value>12</value></rating>"));
    assert!(xml.contains("<category lang=\"en\">News</category>"));

    // Hot reload: another id_map and another template reach the file and the URL while the
    // stream keeps running.
    let starts_before = api(&g, "/api/v1/streams/mpts/status").await["counters"]["starts"].clone();
    g.rewrite_section(
        "epg",
        json!({
            "sources": [
                { "id": "sig", "type": "eit", "stream": "mpts" },
                { "id": "guide", "path": guide }
            ],
            "exports": [{
                "id": "mix", "http": true, "write_interval_s": 1, "file": out,
                "channel_id": "{service_name}.dvb",
                "id_map": { "ch1": "kanaal-twee.nl", "één.dvb": "npo-een.nl" }
            }]
        }),
    );
    let changed = eventually("the new id_map in the file", &g, async || {
        let text = std::fs::read_to_string(&out).ok()?;
        text.contains("<channel id=\"npo-een.nl\">").then_some(text)
    })
    .await;
    assert!(changed.contains("<channel id=\"kanaal-twee.nl\">"));
    assert!(changed.contains("channel=\"npo-een.nl\""));
    assert!(!changed.contains("kanaal-een.nl") && !changed.contains("één.dvb"));
    validate(dtd.as_deref(), &out);
    let after = eventually("the URL to follow", &g, async || {
        let r = hls::get(g.http_port, "/epg/mix.xml", "gammity-e2e")
            .await
            .ok()?;
        (r.status == 200 && r.body == changed.as_bytes()).then_some(r)
    })
    .await;
    assert_ne!(after.header("etag"), Some(etag.as_str()));
    // A conditional request with the new ETag is answered with 304.
    let new_etag = after.header("etag").expect("etag").to_owned();
    let conditional = hls::get_with(
        g.http_port,
        "/epg/mix.xml",
        "gammity-e2e",
        &[("If-None-Match", &new_etag)],
    )
    .await
    .expect("conditional GET");
    assert_eq!(conditional.status, 304);
    assert!(conditional.body.is_empty());

    // The stream and its sources were not restarted by any of this.
    let stream = api(&g, "/api/v1/streams/mpts/status").await;
    assert_eq!(stream["counters"]["starts"], starts_before, "{stream}");
    assert_eq!(stream["counters"]["restarts"], 0, "{stream}");
}
