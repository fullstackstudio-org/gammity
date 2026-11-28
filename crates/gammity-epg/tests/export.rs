//! XMLTV exports against real files: an XMLTV source and an EIT-like source (published into
//! the store by the test, as the EIT extractor does) exported together, written to disk and
//! served from memory, validated against the XMLTV DTD with `xmllint`, with id replacement
//! and a hot reload of the export's settings.
//!
//! `xmllint` is skipped with a message when it is missing; `E2E_REQUIRE=all` (or `xmllint`)
//! makes that a failure, as for the other external tools.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::EpgSourceType;
use gammity_epg::{
    Channel, ChannelSnapshot, DvbService, EpgManager, EpgStore, ExportState, LangText, Programme,
    SourceData, SourceInfo,
};
use serde_json::{Value, json};
use support::{TempDir, config_json, now, small_guide, wait_for};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

fn text(t: &str) -> LangText {
    LangText {
        lang: Some(Arc::from("nl")),
        text: t.into(),
    }
}

/// An EIT-like source with two services, published straight into the store.
fn publish_eit(store: &EpgStore) {
    store.register(SourceInfo {
        id: "sat".into(),
        kind: EpgSourceType::Eit,
        location: "stream mux".into(),
        refresh_s: 10,
    });
    let n = now() - now() % 3600;
    let services = [(101_u16, "Één HD"), (102, "Twee & Co")];
    let snapshots = services
        .iter()
        .map(|(sid, name)| {
            let id: Arc<str> = Arc::from(format!("{sid}.1105.8192"));
            ChannelSnapshot {
                channel: Channel {
                    id: Arc::clone(&id),
                    display_names: Box::new([text(name)]),
                    icon: None,
                    service: Some(Arc::new(DvbService {
                        onid: 8192,
                        tsid: 1105,
                        service_id: *sid,
                        name: Some((*name).into()),
                        provider: Some("Provider".into()),
                    })),
                },
                programmes: (0..4)
                    .map(|i| Programme {
                        channel: Arc::clone(&id),
                        start: n + i * 1800,
                        stop: n + (i + 1) * 1800,
                        titles: Box::new([text(&format!("Ünïcode {sid} nr {i} <&>"))]),
                        sub_titles: Box::default(),
                        descs: Box::new([text("Een beschrijving")]),
                        categories: Box::new([LangText {
                            lang: Some(Arc::from("en")),
                            text: "News/Current affairs".into(),
                        }]),
                        rating: None,
                        episode_nums: Box::default(),
                    })
                    .collect::<Vec<_>>()
                    .into(),
            }
        })
        .collect();
    store.publish("sat", SourceData::from_snapshots(snapshots), vec![], now());
}

fn have_xmllint() -> bool {
    if Command::new("xmllint").arg("--version").output().is_ok() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "xmllint"),
        "required tool xmllint is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: xmllint is not available on this machine");
    false
}

/// The XMLTV DTD, when `XMLTV_DTD` points to a copy of it. The DTD is GPL-2.0 licensed and
/// therefore not part of this repository; without it only well-formedness is checked.
fn dtd() -> Option<std::path::PathBuf> {
    std::env::var_os("XMLTV_DTD").map(std::path::PathBuf::from)
}

fn validate(file: &Path) {
    if !have_xmllint() {
        return;
    }
    let mut cmd = Command::new("xmllint");
    cmd.arg("--noout");
    match dtd() {
        Some(dtd) => {
            cmd.arg("--dtdvalid").arg(dtd);
        }
        None => eprintln!("NOTE: XMLTV_DTD is not set; checking well-formedness only"),
    }
    let out = cmd.arg(file).output().unwrap();
    assert!(
        out.status.success(),
        "xmllint rejected {}:\n{}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn gunzip(bytes: &[u8]) -> String {
    let mut s = String::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_string(&mut s)
        .unwrap();
    s
}

fn manager() -> (EpgManager, EpgStore, CancellationToken) {
    let store = EpgStore::new();
    let cancel = CancellationToken::new();
    let manager = EpgManager::new(store.clone(), TaskTracker::new(), cancel.clone());
    (manager, store, cancel)
}

async fn wait_export(
    manager: &EpgManager,
    id: &str,
    what: &str,
    pred: impl Fn(&gammity_epg::ExportStatus) -> bool,
) -> gammity_epg::ExportStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(s) = manager.exports().status_of(id)
            && pred(&s)
        {
            return s;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; status: {:?}",
            manager.exports().status_of(id)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn base_config(dir: &TempDir, export: Value) -> gammity_config::Config {
    config_json(&json!({
        "version": 1,
        "epg": {
            "sources": [
                { "id": "g", "path": dir.file("g.xml").to_str().unwrap() },
                // An `eit` source the manager cannot run (no engine): the test publishes
                // its data itself.
                { "id": "sat", "type": "eit", "stream": "mux" }
            ],
            "exports": [export]
        },
        "streams": [{
            "id": "mux",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }]
        }]
    }))
}

#[tokio::test]
async fn eit_and_xmltv_export_validates_and_file_equals_url() {
    let dir = TempDir::new("export");
    std::fs::write(dir.file("g.xml"), small_guide()).unwrap();
    let (manager, store, cancel) = manager();
    let export = json!({
        "id": "all", "http": true, "write_interval_s": 1,
        "file": dir.file("out/all.xml").to_str().unwrap(),
        "channel_id": "{service_name}.sat",
        "id_map": { "a": "channel-a.nl" }
    });
    let cfg = base_config(&dir, export);
    manager.apply(&cfg);
    publish_eit(&store);
    wait_for(&store, "g", "the XMLTV source", |s| s.loads == 1).await;

    let status = wait_export(&manager, "all", "a built export", |s| {
        s.state == ExportState::Ok && s.channels == 4 && s.writes >= 1
    })
    .await;
    assert_eq!(status.sources, vec!["g", "sat"]);
    assert!(status.programmes >= 8, "{status:?}");

    // File and URL give the same document.
    let (content, public) = manager.exports().content("all").unwrap();
    assert!(public);
    let on_disk = std::fs::read_to_string(dir.file("out/all.xml")).unwrap();
    assert_eq!(on_disk, gunzip(&content.gz));
    assert_eq!(content.plain_len, on_disk.len() as u64);
    validate(&dir.file("out/all.xml"));

    // The template, the id_map and the DVB names: in `channel` and in `programme@channel`.
    assert!(on_disk.contains("<channel id=\"één-hd.sat\">"), "{on_disk}");
    assert!(on_disk.contains("<channel id=\"twee-co.sat\">"));
    assert!(on_disk.contains("<channel id=\"channel-a.nl\">"));
    assert!(on_disk.contains("<channel id=\"b\">"));
    assert!(on_disk.contains("channel=\"channel-a.nl\""));
    assert!(on_disk.contains("channel=\"één-hd.sat\""));
    assert!(!on_disk.contains("id=\"a\""));
    assert!(!on_disk.contains("channel=\"a\""));
    // Escaping and non-ASCII text survive.
    assert!(on_disk.contains("Ünïcode 101 nr 0 &lt;&amp;&gt;"));
    assert!(on_disk.contains("<display-name lang=\"nl\">Twee &amp; Co</display-name>"));
    assert!(on_disk.contains("<category lang=\"en\">News/Current affairs</category>"));
    cancel.cancel();
}

#[tokio::test]
async fn a_gzip_file_holds_the_same_document() {
    let dir = TempDir::new("gzip");
    std::fs::write(dir.file("g.xml"), small_guide()).unwrap();
    let (manager, store, cancel) = manager();
    let cfg = base_config(
        &dir,
        json!({
            "id": "z", "gzip": true, "write_interval_s": 1,
            "file": dir.file("z.xml.gz").to_str().unwrap()
        }),
    );
    manager.apply(&cfg);
    publish_eit(&store);
    wait_export(&manager, "z", "the file", |s| {
        s.state == ExportState::Ok && s.channels == 4 && s.writes >= 1
    })
    .await;
    let (content, public) = manager.exports().content("z").unwrap();
    assert!(!public);
    assert_eq!(
        std::fs::read(dir.file("z.xml.gz")).unwrap(),
        content.gz.to_vec()
    );
    cancel.cancel();
}

#[tokio::test]
async fn id_map_reloads_without_restarting_sources_and_unchanged_content_is_not_rewritten() {
    let dir = TempDir::new("hot");
    std::fs::write(dir.file("g.xml"), small_guide()).unwrap();
    let (manager, store, cancel) = manager();
    let file = dir.file("hot.xml");
    let export = |id_map: Value| {
        json!({
            "id": "hot", "http": true, "write_interval_s": 1,
            "file": file.to_str().unwrap(), "sources": ["g"], "id_map": id_map
        })
    };
    manager.apply(&base_config(&dir, export(json!({ "a": "first.nl" }))));
    publish_eit(&store);
    let first = wait_export(&manager, "hot", "the first build", |s| {
        s.state == ExportState::Ok && s.writes == 1
    })
    .await;
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("id=\"first.nl\"")
    );
    let loads = store.source("g").unwrap().loads;

    // Same settings again and a periodic rebuild: nothing is rewritten.
    manager.apply(&base_config(&dir, export(json!({ "a": "first.nl" }))));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(manager.exports().status_of("hot").unwrap().writes, 1);

    // A new id_map takes effect at once; the source keeps running (no reload of its data).
    manager.apply(&base_config(
        &dir,
        export(json!({ "a": "second.nl", "b": "bee.nl" })),
    ));
    let second = wait_export(&manager, "hot", "the new id_map", |s| s.writes == 2).await;
    let xml = std::fs::read_to_string(&file).unwrap();
    assert!(xml.contains("<channel id=\"second.nl\">") && xml.contains("<channel id=\"bee.nl\">"));
    assert!(xml.contains("channel=\"second.nl\"") && !xml.contains("first.nl"));
    assert_ne!(first.etag, second.etag);
    assert!(second.last_change >= first.last_change);
    assert_eq!(store.source("g").unwrap().loads, loads);

    // An export that disappears from the config is gone, and so is its content.
    manager.apply(&config_json(&json!({ "version": 1 })));
    assert!(manager.exports().status_of("hot").is_none());
    assert!(manager.exports().content("hot").is_none());
    cancel.cancel();
}

#[tokio::test]
async fn conflicting_ids_are_reported_with_both_sources() {
    let dir = TempDir::new("conflict");
    std::fs::write(dir.file("g.xml"), small_guide()).unwrap();
    let (manager, store, cancel) = manager();
    // Channel `b` of the guide and the first EIT service get the same id.
    let cfg = base_config(
        &dir,
        json!({
            "id": "c", "write_interval_s": 1, "channel_id": "{service_id}",
            "id_map": { "b": "101" }
        }),
    );
    manager.apply(&cfg);
    publish_eit(&store);
    let status = wait_export(&manager, "c", "a built export", |s| {
        s.state == ExportState::Ok && !s.warnings.is_empty() && s.channels == 3
    })
    .await;
    let w = &status.warnings[0];
    assert!(
        w.contains("source 'g'") && w.contains("source 'sat'"),
        "{w}"
    );
    // The first (the XMLTV source) wins.
    let (content, _) = manager.exports().content("c").unwrap();
    let xml = gunzip(&content.gz);
    assert!(xml.contains("<channel id=\"101\">") && xml.contains("Channel B"));
    assert!(!xml.contains("Één HD"));
    cancel.cancel();
}

#[tokio::test]
async fn a_file_that_cannot_be_written_is_reported_and_the_document_still_served() {
    let dir = TempDir::new("badfile");
    std::fs::write(dir.file("g.xml"), small_guide()).unwrap();
    // A regular file where the export wants a directory.
    std::fs::write(dir.file("blocker"), "x").unwrap();
    let (manager, store, cancel) = manager();
    let cfg = base_config(
        &dir,
        json!({
            "id": "bad", "http": true, "write_interval_s": 1,
            "file": dir.file("blocker/out.xml").to_str().unwrap()
        }),
    );
    manager.apply(&cfg);
    publish_eit(&store);
    let status = wait_export(&manager, "bad", "the error", |s| {
        s.state == ExportState::Error && s.last_error.is_some()
    })
    .await;
    assert!(status.last_error.unwrap().contains("blocker"));
    assert!(manager.exports().content("bad").is_some());
    cancel.cancel();
}
