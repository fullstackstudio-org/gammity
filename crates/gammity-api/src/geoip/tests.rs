#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::fetch::tests::{gzip, tar};
use super::testdb::{Net, build, build_typed, nets_a};
use super::*;
use crate::session_stats::testutil::temp_dir;

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

/// A config in `dir` whose data directory is `dir/data` and whose `settings.geoip` is
/// `geoip` with `"enabled": true` added (GeoIP is off by default); `store_raw` leaves it out.
fn store(dir: &Path, geoip: &str) -> ConfigStore {
    let inner = geoip
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    let geoip = if inner.is_empty() {
        r#"{ "enabled": true }"#.to_owned()
    } else {
        format!(r#"{{ "enabled": true, {inner} }}"#)
    };
    store_raw(dir, &geoip)
}

fn store_raw(dir: &Path, geoip: &str) -> ConfigStore {
    let path = dir.join("gammity.json");
    let data = dir.join("data");
    std::fs::write(
        &path,
        format!(r#"{{ "version": 1, "settings": {{ "data_dir": {data:?}, "geoip": {geoip} }} }}"#),
    )
    .unwrap();
    ConfigStore::open(&path).unwrap()
}

fn db(epoch: u64) -> Vec<u8> {
    build(&nets_a(), 6, epoch)
}

/// A one-address-at-a-time HTTP server: `routes` maps a path to a status and a body. Counts
/// the requests per path.
struct Server {
    base: String,
    hits: Arc<Mutex<HashMap<String, u32>>>,
}

impl Server {
    async fn start(routes: Vec<(&'static str, u16, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits: Arc<Mutex<HashMap<String, u32>>> = Arc::default();
        let seen = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                let seen = Arc::clone(&seen);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    *seen.lock().unwrap().entry(path.clone()).or_default() += 1;
                    let (status, body) = routes
                        .iter()
                        .find(|(p, _, _)| *p == path)
                        .map_or((404, b"not found".to_vec()), |(_, s, b)| (*s, b.clone()));
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { base, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn hits(&self, path: &str) -> u32 {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

fn stored_file(dir: &Path) -> PathBuf {
    dir.join("data").join(SUBDIR).join(DB_FILE)
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("data").join(SUBDIR))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".tmp"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn only_public_addresses_have_a_country() {
    for private in [
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "127.0.0.1",
        "169.254.1.1",
        "100.64.0.1",
        "224.0.0.1",
        "0.0.0.0",
        "::1",
        "fe80::1",
        "fd00::1",
        "ff02::1",
    ] {
        assert!(!is_public(ip(private)), "{private}");
    }
    for public in ["203.0.113.5", "8.8.8.8", "100.128.0.1", "2001:db8::1"] {
        assert!(is_public(ip(public)), "{public}");
    }
}

#[tokio::test]
async fn a_database_file_answers_for_public_addresses_only() {
    let dir = temp_dir("geoip-file");
    std::fs::write(dir.join("c.mmdb"), db(1_700_000_000)).unwrap();
    let geo = GeoIp::new(store(&dir, r#"{ "path": "c.mmdb" }"#));
    assert!(geo.lookup(ip("203.0.113.5")).is_none(), "nothing read yet");
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
    assert_eq!(geo.lookup(ip("198.51.100.1")).as_deref(), Some("BE"));
    assert_eq!(geo.lookup(ip("2001:db8::1")).as_deref(), Some("DE"));
    // An IPv4 address in its IPv6-mapped form.
    assert_eq!(geo.lookup(ip("::ffff:203.0.113.5")).as_deref(), Some("NL"));
    // Not listed, and addresses that never get a lookup.
    assert!(geo.lookup(ip("8.8.8.8")).is_none());
    assert!(geo.lookup(ip("10.0.0.1")).is_none());
    assert!(geo.lookup(ip("127.0.0.1")).is_none());
    let status = geo.status();
    assert_eq!(status.state, GeoIpState::Loaded);
    assert_eq!(status.source, Some(GeoIpSource::File));
    assert_eq!(status.database_type.as_deref(), Some("Test-Country"));
    assert!(status.build_date.unwrap().starts_with("2023-11-14"));
    assert!(status.downloaded_at.is_none());
    // A database that is not DB-IP's carries no attribution line.
    assert!(status.attribution.is_none());
}

#[tokio::test]
async fn a_bad_replacement_keeps_the_database_that_answers() {
    let dir = temp_dir("geoip-keep");
    let file = dir.join("c.mmdb");
    std::fs::write(&file, db(1)).unwrap();
    let geo = GeoIp::new(store(&dir, r#"{ "path": "c.mmdb" }"#));
    geo.refresh().await;
    let before = geo.generation();
    std::fs::write(&file, b"this is not a database at all").unwrap();
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
    assert_eq!(geo.generation(), before, "nothing was swapped");
    let status = geo.status();
    assert_eq!(status.state, GeoIpState::Loaded);
    assert!(status.error.unwrap().contains("not a MaxMind database"));
    // A good file again clears the error and swaps.
    std::fs::write(
        &file,
        build(
            &[Net {
                ip: "203.0.113.0",
                prefix: 24,
                country: "FR",
            }],
            4,
            2,
        ),
    )
    .unwrap();
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("FR"));
    assert!(geo.status().error.is_none());
    assert!(geo.generation() > before);
}

#[tokio::test]
async fn a_missing_file_is_a_failure_and_off_drops_the_database() {
    let dir = temp_dir("geoip-missing");
    let geo = GeoIp::new(store(&dir, r#"{ "path": "nope.mmdb" }"#));
    assert_eq!(geo.status().state, GeoIpState::Loading);
    geo.refresh().await;
    let status = geo.status();
    assert_eq!(status.state, GeoIpState::Failed);
    assert!(status.error.unwrap().contains("nope.mmdb"));

    let dir = temp_dir("geoip-off");
    std::fs::write(dir.join("c.mmdb"), db(1)).unwrap();
    let config = store(&dir, r#"{ "path": "c.mmdb" }"#);
    let geo = GeoIp::new(config.clone());
    geo.refresh().await;
    assert!(geo.is_loaded());
    std::fs::write(
        config.path(),
        r#"{ "version": 1, "settings": { "geoip": { "enabled": false } } }"#,
    )
    .unwrap();
    let _ = config.reload();
    geo.refresh().await;
    assert!(!geo.is_loaded());
    assert!(geo.lookup(ip("203.0.113.5")).is_none());
    assert_eq!(geo.status().state, GeoIpState::Disabled);
}

#[tokio::test]
async fn off_by_default_nothing_is_downloaded_and_the_status_says_disabled() {
    let dir = temp_dir("geoip-default-off");
    let server = Server::start(vec![("/c.mmdb.gz", 200, gzip(&db(1_700_000_000)))]).await;
    // No `enabled`: a `url` alone does not turn the lookup on.
    let geo = GeoIp::new(store_raw(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, server.url("/c.mmdb.gz")),
    ));
    geo.refresh().await;
    assert_eq!(server.hits("/c.mmdb.gz"), 0);
    assert!(!geo.is_loaded());
    assert_eq!(geo.status().state, GeoIpState::Disabled);
    assert!(!stored_file(&dir).exists());
    // Nor does an empty section.
    let geo = GeoIp::new(store_raw(&dir, "{}"));
    geo.refresh().await;
    assert_eq!(geo.status().state, GeoIpState::Disabled);
}

#[tokio::test]
async fn the_database_is_downloaded_stored_and_swapped_in() {
    let dir = temp_dir("geoip-download");
    let server = Server::start(vec![("/c.mmdb.gz", 200, gzip(&db(1_700_000_000)))]).await;
    let geo = GeoIp::new(store(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, server.url("/c.mmdb.gz")),
    ));
    assert!(geo.lookup(ip("203.0.113.5")).is_none());
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
    let status = geo.status();
    assert_eq!(status.state, GeoIpState::Loaded);
    assert_eq!(status.source, Some(GeoIpSource::Download));
    assert!(status.downloaded_at.is_some());
    assert!(!status.downloading);
    assert!(stored_file(&dir).is_file());
    assert!(leftovers(&dir).is_empty(), "no temporary file is left");
    assert_eq!(server.hits("/c.mmdb.gz"), 1);

    // Fresh and from the same address: looking again downloads nothing.
    geo.refresh().await;
    assert_eq!(server.hits("/c.mmdb.gz"), 1);

    // After a restart the stored file answers at once, without a download.
    let again = GeoIp::new(store(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, server.url("/c.mmdb.gz")),
    ));
    again.refresh().await;
    assert_eq!(again.lookup(ip("198.51.100.1")).as_deref(), Some("BE"));
    assert_eq!(server.hits("/c.mmdb.gz"), 1);
}

#[tokio::test]
async fn a_tar_archive_from_a_provider_is_unpacked() {
    let dir = temp_dir("geoip-tar");
    let archive = gzip(&tar(
        "GeoLite2-Country_20261201/GeoLite2-Country.mmdb",
        &db(1),
    ));
    let server = Server::start(vec![("/download", 200, archive)]).await;
    let geo = GeoIp::new(store(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, server.url("/download")),
    ));
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
}

#[tokio::test]
async fn a_failed_download_keeps_the_old_database_and_is_not_retried_at_once() {
    let dir = temp_dir("geoip-fail");
    let good = Server::start(vec![("/c.mmdb.gz", 200, gzip(&db(1)))]).await;
    let first = GeoIp::new(store(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, good.url("/c.mmdb.gz")),
    ));
    first.refresh().await;
    let before = std::fs::read(stored_file(&dir)).unwrap();

    // The address changes to one that serves rubbish: the stored file is from another source
    // so a download is due, it fails the check, and nothing is replaced.
    let bad = Server::start(vec![
        ("/c.mmdb.gz", 200, gzip(b"definitely not a database")),
        (
            "/asn.mmdb",
            200,
            build_typed(&nets_a(), 6, 1, "GeoLite2-ASN"),
        ),
        ("/gone", 500, b"oops".to_vec()),
    ])
    .await;
    for (path, expect) in [
        ("/c.mmdb.gz", "unusable"),
        ("/asn.mmdb", "country or city"),
        ("/gone", "500"),
    ] {
        let geo = GeoIp::new(store(&dir, &format!(r#"{{ "url": "{}" }}"#, bad.url(path))));
        geo.refresh().await;
        assert_eq!(
            geo.lookup(ip("203.0.113.5")).as_deref(),
            Some("NL"),
            "{path}: the old database keeps answering"
        );
        let status = geo.status();
        assert_eq!(status.state, GeoIpState::Loaded, "{path}");
        let error = status.error.unwrap();
        assert!(error.contains(expect), "{path}: {error}");
        assert!(
            !error.contains(path),
            "the address path stays out of the status: {error}"
        );
        assert_eq!(std::fs::read(stored_file(&dir)).unwrap(), before, "{path}");
        assert!(leftovers(&dir).is_empty());
        // A failed download waits before it tries again.
        let hits = bad.hits(path);
        geo.refresh().await;
        assert_eq!(bad.hits(path), hits, "{path}: no hammering");
    }
}

#[tokio::test]
async fn an_old_download_is_renewed() {
    let dir = temp_dir("geoip-renew");
    let server = Server::start(vec![("/c.mmdb", 200, db(1))]).await;
    let url = format!(r#"{{ "url": "{}" }}"#, server.url("/c.mmdb"));
    let geo = GeoIp::new(store(&dir, &url));
    geo.refresh().await;
    assert_eq!(server.hits("/c.mmdb"), 1);
    // The file is a month old.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(stored_file(&dir))
        .unwrap();
    file.set_modified(SystemTime::now() - RENEW_AFTER - Duration::from_secs(60))
        .unwrap();
    drop(file);
    geo.refresh().await;
    assert_eq!(server.hits("/c.mmdb"), 2);
    // The new file is young again.
    geo.refresh().await;
    assert_eq!(server.hits("/c.mmdb"), 2);
}

#[tokio::test]
async fn the_previous_month_is_used_when_this_months_file_is_not_out_yet() {
    let dir = temp_dir("geoip-dbip");
    let server = Server::start(vec![("/old.mmdb.gz", 200, gzip(&db(1)))]).await;
    let geo = GeoIp::new(store(&dir, "{}"));
    *geo.inner.dbip_override.lock().unwrap() =
        Some(vec![server.url("/new.mmdb.gz"), server.url("/old.mmdb.gz")]);
    geo.refresh().await;
    assert_eq!(server.hits("/new.mmdb.gz"), 1);
    assert_eq!(server.hits("/old.mmdb.gz"), 1);
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
}

#[tokio::test]
async fn an_error_other_than_not_found_does_not_try_the_next_address() {
    let dir = temp_dir("geoip-dbip-err");
    let server = Server::start(vec![
        ("/new.mmdb.gz", 503, Vec::new()),
        ("/old.mmdb.gz", 200, gzip(&db(1))),
    ])
    .await;
    let geo = GeoIp::new(store(&dir, "{}"));
    *geo.inner.dbip_override.lock().unwrap() =
        Some(vec![server.url("/new.mmdb.gz"), server.url("/old.mmdb.gz")]);
    geo.refresh().await;
    assert_eq!(server.hits("/old.mmdb.gz"), 0);
    assert_eq!(geo.status().state, GeoIpState::Failed);
}

#[tokio::test]
async fn the_dbip_database_carries_the_attribution() {
    let dir = temp_dir("geoip-attr");
    let server = Server::start(vec![(
        "/c.mmdb",
        200,
        build_typed(&nets_a(), 6, 1, "DBIP-Country-Lite"),
    )])
    .await;
    let geo = GeoIp::new(store(
        &dir,
        &format!(r#"{{ "url": "{}" }}"#, server.url("/c.mmdb")),
    ));
    geo.refresh().await;
    assert_eq!(geo.status().attribution.as_deref(), Some(ATTRIBUTION));
}

#[tokio::test]
async fn the_ip_version_of_the_database_does_not_matter() {
    // An IPv4-only database answers for IPv4 and says "not listed" for IPv6.
    let dir = temp_dir("geoip-v4");
    std::fs::write(
        dir.join("c.mmdb"),
        build(
            &[Net {
                ip: "203.0.113.0",
                prefix: 24,
                country: "NL",
            }],
            4,
            1,
        ),
    )
    .unwrap();
    let geo = GeoIp::new(store(&dir, r#"{ "path": "c.mmdb" }"#));
    geo.refresh().await;
    assert_eq!(geo.lookup(ip("203.0.113.5")).as_deref(), Some("NL"));
    assert!(geo.lookup(ip("2001:db8::1")).is_none());
}

#[tokio::test]
async fn live_sessions_get_their_country_once_and_again_when_the_database_changes() {
    use gammity_core::{
        NewSession, OutputId, RuntimeRegistry, SessionProtocol, SessionRegistry, SourceRegistry,
        StreamId, Supervisor, SupervisorConfig, TaskTracker,
    };
    use tokio_util::sync::CancellationToken;

    let dir = temp_dir("geoip-hub");
    let file = dir.join("c.mmdb");
    let config = store(&dir, r#"{ "path": "c.mmdb" }"#);
    let sessions = SessionRegistry::new();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let hub = crate::StatsHub::new(RuntimeRegistry::new(sup.view(), sessions.clone()), config);
    let root = CancellationToken::new();
    let _guard = sessions
        .open(
            NewSession {
                stream: StreamId::new("news"),
                output: OutputId::new("ts"),
                remote: Some("203.0.113.5:4000".parse().unwrap()),
                user_agent: None,
                protocol: SessionProtocol::HttpTs,
                peer_info: None,
                user: None,
                query: Vec::new(),
                parent_cancel: root.clone(),
            },
            None,
        )
        .unwrap();
    let country = |hub: &crate::StatsHub| {
        hub.collect_now();
        hub.sessions_snapshot().sessions[0].country.clone()
    };

    // The database is not there yet: no country.
    assert_eq!(country(&hub), None);
    // It loads: the open session gets its country at the next tick.
    std::fs::write(&file, db(1)).unwrap();
    hub.geoip().refresh().await;
    assert_eq!(country(&hub).as_deref(), Some("NL"));
    // The on-demand list names it too.
    let snapshots = hub.runtime().session_registry().snapshots();
    assert_eq!(
        hub.session_infos(&snapshots)[0].country.as_deref(),
        Some("NL")
    );
    // A new database that puts the address elsewhere relabels the session once.
    std::fs::write(
        &file,
        build(
            &[Net {
                ip: "203.0.113.0",
                prefix: 24,
                country: "FR",
            }],
            4,
            2,
        ),
    )
    .unwrap();
    hub.geoip().refresh().await;
    assert_eq!(country(&hub).as_deref(), Some("FR"));
}
