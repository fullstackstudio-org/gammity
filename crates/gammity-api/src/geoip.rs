//! GeoIP: the country of a client address, from a MaxMind-format database that the operator
//! supplies (`settings.geoip.database`). gammity ships no database and never downloads one.
//!
//! The file is read into memory (no memory mapping) and parsed with the pure-Rust
//! `maxminddb` crate, in `spawn_blocking`. It is read again when it changes: the size and the
//! modification time are checked every [`CHECK_EVERY`] and on every config reload, so a
//! cron job that replaces the file is picked up without a restart. A file that cannot be read
//! or parsed never replaces a working database: the previous one keeps answering and the
//! status shows the error.
//!
//! Lookups ([`GeoIp::lookup`]) are memory-only and happen once per access decision and once
//! per session that opens, never per packet. Private, loopback, link-local, multicast and
//! unspecified addresses are never looked up: they have no country, like an address the
//! database does not list.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use arc_swap::ArcSwapOption;
use gammity_config::{ConfigEvent, ConfigStore};
use maxminddb::{Reader, path};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::dto::{GeoIpState, GeoIpStatus};
use crate::session_stats::record::{rfc3339_ms, unix_ms};

/// How often the database file is checked for changes.
pub const CHECK_EVERY: Duration = Duration::from_secs(600);

/// A database in memory and what identifies the file it came from.
struct Loaded {
    reader: Reader<Vec<u8>>,
    path: PathBuf,
    /// Size and modification time of the file when it was read.
    stamp: (u64, Option<SystemTime>),
    loaded_at: SystemTime,
}

/// What the status shows about the last attempt.
#[derive(Default)]
struct Attempt {
    /// The configured path of the last attempt.
    path: Option<PathBuf>,
    /// The stamp of the file of the last failed attempt (not tried again until it changes).
    failed_stamp: Option<(u64, Option<SystemTime>)>,
    error: Option<String>,
}

struct Inner {
    config: ConfigStore,
    db: ArcSwapOptionLoaded,
    attempt: Mutex<Attempt>,
    /// Serialises refreshes.
    refresh: tokio::sync::Mutex<()>,
}

type ArcSwapOptionLoaded = ArcSwapOption<Loaded>;

/// The GeoIP service: a database that is reloaded when its file changes, and country
/// lookups. Cheap to clone; clones share the database.
#[derive(Clone)]
pub struct GeoIp {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for GeoIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeoIp")
            .field("loaded", &self.is_loaded())
            .finish_non_exhaustive()
    }
}

impl GeoIp {
    /// A service that follows `settings.geoip` of `config`. Nothing is read until
    /// [`GeoIp::refresh`] or [`GeoIp::spawn`] runs.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                db: ArcSwapOption::empty(),
                attempt: Mutex::new(Attempt::default()),
                refresh: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// Whether a database is loaded.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.inner.db.load().is_some()
    }

    /// The configured database path, resolved against the directory of the config file.
    fn configured_path(&self) -> Option<PathBuf> {
        let config = self.inner.config.config();
        let raw = config.settings.geoip.database.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        let path = Path::new(raw);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        let base = self.inner.config.path().parent().unwrap_or(Path::new("."));
        Some(base.join(path))
    }

    /// The ISO 3166-1 alpha-2 country (upper case) of `ip`, or `None` when the address is
    /// private, not listed, or no database is loaded.
    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> Option<String> {
        let ip = ip.to_canonical();
        if !is_public(ip) {
            return None;
        }
        let guard = self.inner.db.load();
        let loaded = guard.as_ref()?;
        // An IPv6 address in an IPv4-only database is an error: treated as not listed.
        let result = loaded.reader.lookup(ip).ok()?;
        let code: String = result
            .decode_path(&path!["country", "iso_code"])
            .ok()
            .flatten()?;
        valid_code(&code).then_some(code)
    }

    /// Checks the configured file and (re)loads it when it is new or changed. Does nothing
    /// when nothing changed. Safe to call from several tasks at once.
    pub async fn refresh(&self) {
        let _one_at_a_time = self.inner.refresh.lock().await;
        let Some(path) = self.configured_path() else {
            self.inner.db.store(None);
            *self.attempt() = Attempt::default();
            return;
        };
        let stat_path = path.clone();
        let stat = tokio::task::spawn_blocking(move || {
            std::fs::metadata(&stat_path).map(|m| (m.len(), m.modified().ok()))
        })
        .await;
        let stamp = match stat {
            Ok(Ok(stamp)) => stamp,
            Ok(Err(e)) => {
                self.failed(&path, None, format!("cannot read {}: {e}", path.display()));
                return;
            }
            Err(e) => {
                self.failed(&path, None, format!("the reader stopped: {e}"));
                return;
            }
        };
        {
            let current = self.inner.db.load();
            if current
                .as_ref()
                .is_some_and(|l| l.path == path && l.stamp == stamp)
            {
                // Unchanged; a previous reload error of an older file no longer applies.
                return;
            }
            let attempt = self.attempt();
            if attempt.path.as_ref() == Some(&path) && attempt.failed_stamp == Some(stamp) {
                // This file failed before and has not changed since.
                return;
            }
        }
        let read_from = path.clone();
        let loaded = tokio::task::spawn_blocking(move || load(&read_from)).await;
        match loaded {
            Ok(Ok(reader)) => {
                tracing::info!(
                    database = %path.display(),
                    kind = %reader.metadata().database_type,
                    "GeoIP database loaded"
                );
                self.inner.db.store(Some(Arc::new(Loaded {
                    reader,
                    path: path.clone(),
                    stamp,
                    loaded_at: SystemTime::now(),
                })));
                *self.attempt() = Attempt {
                    path: Some(path),
                    ..Attempt::default()
                };
            }
            Ok(Err(message)) => self.failed(&path, Some(stamp), message),
            Err(e) => self.failed(&path, Some(stamp), format!("the reader stopped: {e}")),
        }
    }

    fn attempt(&self) -> std::sync::MutexGuard<'_, Attempt> {
        self.inner
            .attempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a failed load. A database loaded from another path is dropped (it is no longer
    /// the configured one); one loaded from the same path keeps answering.
    fn failed(&self, path: &Path, stamp: Option<(u64, Option<SystemTime>)>, message: String) {
        let same_path = self
            .inner
            .db
            .load()
            .as_ref()
            .is_some_and(|l| l.path == path);
        if !same_path {
            self.inner.db.store(None);
        }
        let mut attempt = self.attempt();
        if attempt.error.as_deref() != Some(message.as_str()) {
            tracing::warn!(database = %path.display(), "GeoIP database not loaded: {message}");
        }
        *attempt = Attempt {
            path: Some(path.to_path_buf()),
            failed_stamp: stamp,
            error: Some(message),
        };
    }

    /// What `GET /geoip` reports.
    #[must_use]
    pub fn status(&self) -> GeoIpStatus {
        let configured = self.configured_path();
        let attempt = self.attempt();
        let current = self.inner.db.load();
        let mut status = GeoIpStatus {
            state: GeoIpState::NotConfigured,
            database: configured.as_ref().map(|p| p.display().to_string()),
            database_type: None,
            build_date: None,
            loaded_at: None,
            error: attempt.error.clone(),
        };
        if let Some(loaded) = current.as_ref() {
            let meta = loaded.reader.metadata();
            status.state = GeoIpState::Loaded;
            status.database = Some(loaded.path.display().to_string());
            status.database_type = Some(meta.database_type.clone());
            status.build_date = Some(rfc3339_ms(
                i64::try_from(meta.build_epoch)
                    .unwrap_or(i64::MAX / 1000)
                    .saturating_mul(1000),
            ));
            status.loaded_at = Some(rfc3339_ms(unix_ms(loaded.loaded_at)));
        } else if configured.is_some() {
            status.state = GeoIpState::Failed;
            if status.error.is_none() {
                status.error = Some("the database has not been read yet".to_owned());
            }
        }
        status
    }

    /// Follows the config: loads the database now, again on every config change and every
    /// [`CHECK_EVERY`], until `cancel` fires.
    pub fn spawn(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        let geoip = self.clone();
        let mut events = self.inner.config.subscribe();
        tokio::spawn(async move {
            geoip.refresh().await;
            let mut tick = tokio::time::interval(CHECK_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => geoip.refresh().await,
                    event = events.recv() => match event {
                        Ok(ConfigEvent::Changed { .. }) | Err(RecvError::Lagged(_)) => {
                            geoip.refresh().await;
                        }
                        Ok(_) => {}
                        Err(RecvError::Closed) => break,
                    },
                }
            }
        })
    }
}

/// Reads and parses the database at `path`.
fn load(path: &Path) -> Result<Reader<Vec<u8>>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let reader = Reader::from_source(bytes)
        .map_err(|e| format!("{} is not a MaxMind database: {e}", path.display()))?;
    // A database without country data would never answer: say so now.
    let kind = reader.metadata().database_type.to_ascii_lowercase();
    if !(kind.contains("country") || kind.contains("city") || kind.contains("geolite")) {
        tracing::warn!(
            kind = %reader.metadata().database_type,
            "the GeoIP database may hold no country data; use a country or city database"
        );
    }
    Ok(reader)
}

fn valid_code(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase())
}

/// Whether `ip` can belong to a country: not loopback, private, link-local, multicast or
/// unspecified.
#[must_use]
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        // 100.64.0.0/10: shared address space (carrier-grade NAT).
        || (a == 100 && (64..128).contains(&b))
        // 240.0.0.0/4: reserved.
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        // fc00::/7 unique local, fe80::/10 link-local.
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod testdb {
    //! A tiny MaxMind database built by hand for the tests (no GeoLite2 data in the repo): a
    //! binary search tree with 24-bit records and a data section of `{ country: { iso_code } }`
    //! maps.

    use std::net::IpAddr;

    /// One network of the test database.
    pub(crate) struct Net {
        pub(crate) ip: &'static str,
        pub(crate) prefix: u8,
        pub(crate) country: &'static str,
    }

    const EMPTY: u32 = u32::MAX;

    fn string(out: &mut Vec<u8>, text: &str) {
        assert!(text.len() < 29);
        out.push(0x40 | u8::try_from(text.len()).unwrap());
        out.extend_from_slice(text.as_bytes());
    }

    /// A map header with `n` entries.
    fn map(out: &mut Vec<u8>, n: u8) {
        out.push(0xE0 | n);
    }

    /// An unsigned integer of type `kind` (5 = u16, 6 = u32, 9 = u64, extended).
    fn uint(out: &mut Vec<u8>, kind: u8, value: u64) {
        let bytes: Vec<u8> = value
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        let len = u8::try_from(bytes.len()).unwrap();
        if kind <= 7 {
            out.push((kind << 5) | len);
        } else {
            out.push(len);
            out.push(kind - 7);
        }
        out.extend_from_slice(&bytes);
    }

    fn bits(ip: IpAddr, prefix: u8, v6_tree: bool) -> Vec<bool> {
        let mut bits = Vec::new();
        match ip {
            IpAddr::V4(v4) => {
                if v6_tree {
                    bits.extend([false; 96]);
                }
                for byte in v4.octets() {
                    for i in (0..8).rev() {
                        bits.push(byte >> i & 1 == 1);
                    }
                }
                let keep = usize::from(prefix) + if v6_tree { 96 } else { 0 };
                bits.truncate(keep);
            }
            IpAddr::V6(v6) => {
                for byte in v6.octets() {
                    for i in (0..8).rev() {
                        bits.push(byte >> i & 1 == 1);
                    }
                }
                bits.truncate(usize::from(prefix));
            }
        }
        bits
    }

    /// The bytes of a database with the given networks. `ip_version` is 4 or 6; a version 6
    /// database holds IPv4 networks under `::/96`.
    pub(crate) fn build(nets: &[Net], ip_version: u16, build_epoch: u64) -> Vec<u8> {
        // Data section: one map per distinct country.
        let mut data = Vec::new();
        let mut offsets: Vec<(&str, usize)> = Vec::new();
        for n in nets {
            if offsets.iter().any(|(c, _)| *c == n.country) {
                continue;
            }
            offsets.push((n.country, data.len()));
            map(&mut data, 1);
            string(&mut data, "country");
            map(&mut data, 1);
            string(&mut data, "iso_code");
            string(&mut data, n.country);
        }
        // Search tree. Records are either EMPTY, a node index (as a child) or a data index
        // tagged with the high bit.
        const DATA: u32 = 1 << 31;
        let mut nodes: Vec<[u32; 2]> = vec![[EMPTY, EMPTY]];
        for n in nets {
            let ip: IpAddr = n.ip.parse().unwrap();
            let path = bits(ip, n.prefix, ip_version == 6);
            let offset = offsets.iter().find(|(c, _)| *c == n.country).unwrap().1;
            let mut node = 0usize;
            for (depth, bit) in path.iter().enumerate() {
                let side = usize::from(*bit);
                if depth + 1 == path.len() {
                    nodes[node][side] = DATA | u32::try_from(offset).unwrap();
                } else {
                    if nodes[node][side] == EMPTY || nodes[node][side] & DATA != 0 {
                        nodes.push([EMPTY, EMPTY]);
                        nodes[node][side] = u32::try_from(nodes.len() - 1).unwrap();
                    }
                    node = nodes[node][side] as usize;
                }
            }
        }
        let node_count = u32::try_from(nodes.len()).unwrap();
        let resolve = |r: u32| -> u32 {
            if r == EMPTY {
                node_count
            } else if r & DATA != 0 {
                node_count + 16 + (r & !DATA)
            } else {
                r
            }
        };
        let mut out = Vec::new();
        for [l, r] in &nodes {
            for rec in [resolve(*l), resolve(*r)] {
                out.extend_from_slice(&rec.to_be_bytes()[1..]);
            }
        }
        out.extend_from_slice(&[0; 16]);
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\xAB\xCD\xEFMaxMind.com");
        // Metadata.
        map(&mut out, 9);
        string(&mut out, "binary_format_major_version");
        uint(&mut out, 5, 2);
        string(&mut out, "binary_format_minor_version");
        uint(&mut out, 5, 0);
        string(&mut out, "build_epoch");
        uint(&mut out, 9, build_epoch);
        string(&mut out, "database_type");
        string(&mut out, "Test-Country");
        string(&mut out, "description");
        map(&mut out, 0);
        string(&mut out, "ip_version");
        uint(&mut out, 5, u64::from(ip_version));
        string(&mut out, "languages");
        // An empty array: extended type 11 (array), size 0.
        out.push(0x00);
        out.push(11 - 7);
        string(&mut out, "node_count");
        uint(&mut out, 6, u64::from(node_count));
        string(&mut out, "record_size");
        uint(&mut out, 5, 24);
        out
    }

    /// The networks the tests use: documentation ranges, never real ones.
    pub(crate) fn nets_a() -> Vec<Net> {
        vec![
            Net {
                ip: "203.0.113.0",
                prefix: 24,
                country: "NL",
            },
            Net {
                ip: "198.51.100.0",
                prefix: 24,
                country: "BE",
            },
            Net {
                ip: "2001:db8::",
                prefix: 32,
                country: "DE",
            },
        ]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::testdb::{Net, build, nets_a};
    use super::*;
    use crate::session_stats::testutil::temp_dir;

    fn store(dir: &Path, geoip: &str) -> ConfigStore {
        let path = dir.join("gammity.json");
        std::fs::write(
            &path,
            format!(r#"{{ "version": 1, "settings": {{ "geoip": {{ {geoip} }} }} }}"#),
        )
        .unwrap();
        ConfigStore::open(&path).unwrap()
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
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
    async fn looks_up_a_database_and_ignores_the_rest() {
        let dir = temp_dir("geoip-lookup");
        std::fs::write(dir.join("c.mmdb"), build(&nets_a(), 6, 1_700_000_000)).unwrap();
        let geo = GeoIp::new(store(&dir, r#""database": "c.mmdb""#));
        assert_eq!(geo.lookup(ip("203.0.113.9")), None, "not loaded yet");
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("NL"));
        assert_eq!(geo.lookup(ip("198.51.100.200")).as_deref(), Some("BE"));
        assert_eq!(geo.lookup(ip("2001:db8::77")).as_deref(), Some("DE"));
        // An IPv4-mapped IPv6 address is the IPv4 address.
        assert_eq!(geo.lookup(ip("::ffff:203.0.113.9")).as_deref(), Some("NL"));
        // Not listed, and private.
        assert_eq!(geo.lookup(ip("192.0.2.1")), None);
        assert_eq!(geo.lookup(ip("10.0.0.1")), None);
        assert_eq!(geo.lookup(ip("127.0.0.1")), None);

        let status = geo.status();
        assert_eq!(status.state, GeoIpState::Loaded);
        assert_eq!(status.database_type.as_deref(), Some("Test-Country"));
        assert_eq!(
            status.build_date.as_deref(),
            Some("2023-11-14T22:13:20.000Z")
        );
        assert!(status.error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_ipv4_database_answers_ipv4_only() {
        let dir = temp_dir("geoip-v4");
        std::fs::write(dir.join("c.mmdb"), build(&nets_a()[..2], 4, 1)).unwrap();
        let geo = GeoIp::new(store(&dir, r#""database": "c.mmdb""#));
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("NL"));
        assert_eq!(geo.lookup(ip("2001:db8::77")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_replaced_file_gives_new_answers_and_a_broken_one_changes_nothing() {
        let dir = temp_dir("geoip-reload");
        let file = dir.join("c.mmdb");
        std::fs::write(&file, build(&nets_a(), 6, 1)).unwrap();
        let geo = GeoIp::new(store(&dir, r#""database": "c.mmdb""#));
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("NL"));
        assert_eq!(geo.lookup(ip("192.0.2.9")), None);

        // Unchanged: nothing is read again.
        let before = geo.status().loaded_at;
        geo.refresh().await;
        assert_eq!(geo.status().loaded_at, before);

        // Replaced: other answers (the new file has another size).
        let replaced = [
            Net {
                ip: "203.0.113.0",
                prefix: 24,
                country: "FR",
            },
            Net {
                ip: "192.0.2.0",
                prefix: 24,
                country: "ES",
            },
            Net {
                ip: "198.51.100.0",
                prefix: 24,
                country: "BE",
            },
            Net {
                ip: "2001:db8::",
                prefix: 32,
                country: "DE",
            },
        ];
        std::fs::write(&file, build(&replaced, 6, 2)).unwrap();
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("FR"));
        assert_eq!(geo.lookup(ip("192.0.2.9")).as_deref(), Some("ES"));
        assert_eq!(geo.status().state, GeoIpState::Loaded);

        // A broken file: the old database keeps answering, the status shows the error.
        std::fs::write(&file, b"this is not a database at all, sorry").unwrap();
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("FR"));
        let status = geo.status();
        assert_eq!(status.state, GeoIpState::Loaded);
        assert!(status.error.unwrap().contains("not a MaxMind database"));

        // A fixed file clears the error.
        std::fs::write(&file, build(&nets_a(), 6, 3)).unwrap();
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")).as_deref(), Some("NL"));
        assert!(geo.status().error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_a_usable_database_every_address_is_unknown() {
        let dir = temp_dir("geoip-none");
        let geo = GeoIp::new(store(&dir, ""));
        geo.refresh().await;
        assert_eq!(geo.lookup(ip("203.0.113.9")), None);
        assert_eq!(geo.status().state, GeoIpState::NotConfigured);

        let missing = GeoIp::new(store(&dir, r#""database": "nope.mmdb""#));
        missing.refresh().await;
        assert_eq!(missing.lookup(ip("203.0.113.9")), None);
        let status = missing.status();
        assert_eq!(status.state, GeoIpState::Failed);
        assert!(status.error.unwrap().contains("cannot read"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
