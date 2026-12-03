//! GeoIP: the country of a client address, for the session statistics only (viewers per
//! country). The country never takes part in an access decision.
//!
//! The database is a MaxMind-format file read into memory (no memory mapping) and parsed with
//! the pure-Rust `maxminddb` crate, always in `spawn_blocking`. Where it comes from
//! (`settings.geoip`, see `docs/geoip.md`):
//!
//! - by default the free DB-IP "IP to Country Lite" file, downloaded in the background into
//!   `<data_dir>/geoip/` and renewed every month;
//! - `url`: the same, from another address;
//! - `path`: a file of your own; nothing is downloaded, and the file is read again when it
//!   changes.
//!
//! Nothing here blocks the start or the data path: [`GeoIp::spawn`] does its work in a
//! background task, a lookup ([`GeoIp::lookup`]) is memory-only and happens once per session,
//! and every failure leaves the database that is loaded answering (the status shows the
//! error). A download is verified (it must open as a country or city database) before it
//! replaces the file, which is replaced atomically (temporary file, then rename).
//!
//! Private, loopback, link-local, multicast and unspecified addresses are never looked up:
//! they have no country, like an address the database does not list.

pub mod fetch;
#[cfg(test)]
pub(crate) mod testdb;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use arc_swap::ArcSwapOption;
use gammity_config::model::GeoIpSettings;
use gammity_config::{ConfigEvent, ConfigStore};
use maxminddb::{Reader, path};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::dto::{GeoIpSource, GeoIpState, GeoIpStatus};
use crate::session_stats::record::{rfc3339_ms, unix_ms};

/// How often the state is looked at: a changed file, a download that is due.
pub const CHECK_EVERY: Duration = Duration::from_secs(3600);
/// A downloaded database is renewed when it is this old (DB-IP publishes a file every month).
pub const RENEW_AFTER: Duration = Duration::from_secs(29 * 86_400);
/// A failed download is tried again after this long (at once when the setting changed).
pub const RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);
/// The attribution DB-IP's licence (CC BY 4.0) asks for wherever its data is shown.
pub const ATTRIBUTION: &str = "IP geolocation by DB-IP";

/// The directory under the data directory.
const SUBDIR: &str = "geoip";
/// The downloaded database.
const DB_FILE: &str = "country.mmdb";
/// What the downloaded database came from, so a changed `url` renews it at once.
const SOURCE_FILE: &str = "country.source";

/// Size and modification time of a file: what tells that it changed.
type Stamp = (u64, Option<SystemTime>);

/// A database in memory and what identifies the file it came from.
struct Loaded {
    reader: Reader<Vec<u8>>,
    path: PathBuf,
    source: GeoIpSource,
    /// Size and modification time of the file when it was read.
    stamp: Stamp,
    loaded_at: SystemTime,
}

/// What the status shows besides the loaded database.
#[derive(Default)]
struct Attempt {
    /// The file that was configured at the last attempt (`path`) or the source key of the
    /// download (see [`source_key`]).
    key: Option<String>,
    /// The stamp of the file of the last failed attempt (not tried again until it changes).
    failed_stamp: Option<Stamp>,
    /// When a failed download may be tried again.
    retry_at: Option<SystemTime>,
    error: Option<String>,
    /// A download is running.
    downloading: bool,
    /// When the stored database was fetched (the modification time of the file).
    downloaded_at: Option<SystemTime>,
}

struct Inner {
    config: ConfigStore,
    db: ArcSwapOption<Loaded>,
    /// Counts every swap of the database, so a cache of lookups knows when to look again.
    generation: AtomicU64,
    attempt: Mutex<Attempt>,
    /// Serialises refreshes.
    refresh: tokio::sync::Mutex<()>,
    /// Where DB-IP addresses are taken from (the clock, replaceable in tests).
    #[cfg(test)]
    dbip_override: Mutex<Option<Vec<String>>>,
}

/// The GeoIP service: a database that is kept up to date, and country lookups. Cheap to
/// clone; clones share the database.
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

/// The error with its causes (reqwest's top-level message hides the interesting part), without
/// the address: it may hold a licence key.
pub(crate) fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut text = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Identifies where a download comes from, without keeping the address (it may hold a key).
fn source_key(url: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(url.unwrap_or("dbip").as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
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
                generation: AtomicU64::new(0),
                attempt: Mutex::new(Attempt::default()),
                refresh: tokio::sync::Mutex::new(()),
                #[cfg(test)]
                dbip_override: Mutex::new(None),
            }),
        }
    }

    /// Whether a database is loaded.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.inner.db.load().is_some()
    }

    /// Changes whenever the database is replaced or dropped. A holder of earlier lookups
    /// looks again when it differs.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Relaxed)
    }

    fn settings(&self) -> GeoIpSettings {
        self.inner.config.config().settings.geoip.clone()
    }

    /// `settings.geoip.path`, resolved against the directory of the config file.
    fn configured_path(settings: &GeoIpSettings, config_path: &Path) -> Option<PathBuf> {
        let raw = settings.path.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        let path = Path::new(raw);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        Some(config_path.parent().unwrap_or(Path::new(".")).join(path))
    }

    /// The directory of the downloaded database.
    fn dir(&self) -> PathBuf {
        let cfg = self.inner.config.config();
        gammity_config::data_dir(&cfg, self.inner.config.path()).join(SUBDIR)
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

    fn attempt(&self) -> std::sync::MutexGuard<'_, Attempt> {
        self.inner
            .attempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn swap(&self, loaded: Option<Loaded>) {
        self.inner.db.store(loaded.map(Arc::new));
        self.inner.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Looks at the settings and the files and does what is needed: loads the file, or
    /// downloads a new one when it is due. Does nothing when nothing changed. Safe to call
    /// from several tasks at once.
    pub async fn refresh(&self) {
        let _one_at_a_time = self.inner.refresh.lock().await;
        let settings = self.settings();
        if !settings.enabled {
            if self.inner.db.load().is_some() {
                self.swap(None);
            }
            *self.attempt() = Attempt::default();
            return;
        }
        match GeoIp::configured_path(&settings, self.inner.config.path()) {
            Some(path) => self.refresh_file(path).await,
            None => self.refresh_download(settings.url.as_deref()).await,
        }
    }

    /// `settings.geoip.path`: (re)loads the file when it is new or changed.
    async fn refresh_file(&self, path: PathBuf) {
        let key = format!("file:{}", path.display());
        let stamp = match stat(&path).await {
            Ok(stamp) => stamp,
            Err(message) => {
                self.failed(&key, &path, None, message);
                return;
            }
        };
        {
            let current = self.inner.db.load();
            if current.as_ref().is_some_and(|l| {
                l.path == path && l.stamp == stamp && l.source == GeoIpSource::File
            }) {
                // Unchanged; a failed reload of an older file no longer applies.
                self.attempt().error = None;
                return;
            }
            let attempt = self.attempt();
            if attempt.key.as_deref() == Some(key.as_str()) && attempt.failed_stamp == Some(stamp) {
                // This file failed before and has not changed since.
                return;
            }
        }
        match read_database(&path, false).await {
            Ok(reader) => {
                tracing::info!(
                    database = %path.display(),
                    kind = %reader.metadata().database_type,
                    "GeoIP database loaded"
                );
                self.swap(Some(Loaded {
                    reader,
                    path,
                    source: GeoIpSource::File,
                    stamp,
                    loaded_at: SystemTime::now(),
                }));
                *self.attempt() = Attempt {
                    key: Some(key),
                    ..Attempt::default()
                };
            }
            Err(message) => self.failed(&key, &path, Some(stamp), message),
        }
    }

    /// The downloaded database: loads the stored file, and downloads a new one when it is
    /// missing, old or from another source.
    async fn refresh_download(&self, url: Option<&str>) {
        let dir = self.dir();
        let file = dir.join(DB_FILE);
        let key = source_key(url);
        // A database of the `path` setting that was removed no longer answers.
        if self
            .inner
            .db
            .load()
            .as_ref()
            .is_some_and(|l| l.source == GeoIpSource::File)
        {
            self.swap(None);
        }
        // 1. The stored file answers from the start, also while a new one is fetched.
        let stored = self.load_stored(&file).await;
        let (age, same_source) = match &stored {
            Some(info) => (
                SystemTime::now()
                    .duration_since(info.modified)
                    .unwrap_or_default(),
                tokio::fs::read_to_string(dir.join(SOURCE_FILE))
                    .await
                    .is_ok_and(|s| s.trim() == key),
            ),
            None => (Duration::MAX, false),
        };
        self.attempt().downloaded_at = stored.as_ref().map(|s| s.modified);
        let due = stored.is_none() || !same_source || age >= RENEW_AFTER;
        if !due {
            self.attempt().error = None;
            return;
        }
        {
            let attempt = self.attempt();
            let same_attempt = attempt.key.as_deref() == Some(key.as_str());
            if same_attempt && attempt.retry_at.is_some_and(|t| SystemTime::now() < t) {
                return;
            }
        }
        self.download(&dir, url, &key).await;
    }

    /// Loads the stored file when it is not the one in memory. `None` when there is none or
    /// it cannot be read (the error is in the status then).
    async fn load_stored(&self, file: &Path) -> Option<Stored> {
        let stamp = stat(file).await.ok()?;
        let modified = stamp.1.unwrap_or_else(SystemTime::now);
        {
            let current = self.inner.db.load();
            if current
                .as_ref()
                .is_some_and(|l| l.path == file && l.stamp == stamp)
            {
                return Some(Stored { modified });
            }
        }
        match read_database(file, true).await {
            Ok(reader) => {
                tracing::info!(
                    database = %file.display(),
                    kind = %reader.metadata().database_type,
                    "GeoIP database loaded"
                );
                self.swap(Some(Loaded {
                    reader,
                    path: file.to_path_buf(),
                    source: GeoIpSource::Download,
                    stamp,
                    loaded_at: SystemTime::now(),
                }));
                Some(Stored { modified })
            }
            Err(message) => {
                tracing::warn!(database = %file.display(), "GeoIP database not loaded: {message}");
                // A file that cannot be read is replaced by the next download.
                self.attempt().error = Some(message);
                None
            }
        }
    }

    /// Fetches, checks and stores a new database, and swaps it in. Any failure keeps the old
    /// one and is remembered for [`RETRY_AFTER`].
    async fn download(&self, dir: &Path, url: Option<&str>, key: &str) {
        self.attempt().downloading = true;
        let outcome = self.fetch_database(url).await;
        let result = match outcome {
            Ok(bytes) => {
                let dir = dir.to_path_buf();
                let key = key.to_owned();
                tokio::task::spawn_blocking(move || store_database(&dir, &bytes, &key))
                    .await
                    .unwrap_or_else(|e| Err(format!("the writer stopped: {e}")))
            }
            Err(message) => Err(message),
        };
        match result {
            Ok((reader, stamp)) => {
                tracing::info!(
                    kind = %reader.metadata().database_type,
                    "GeoIP database downloaded"
                );
                self.swap(Some(Loaded {
                    reader,
                    path: dir.join(DB_FILE),
                    source: GeoIpSource::Download,
                    stamp,
                    loaded_at: SystemTime::now(),
                }));
                *self.attempt() = Attempt {
                    key: Some(key.to_owned()),
                    downloaded_at: Some(stamp.1.unwrap_or_else(SystemTime::now)),
                    ..Attempt::default()
                };
            }
            Err(message) => {
                let mut attempt = self.attempt();
                attempt.downloading = false;
                if attempt.error.as_deref() != Some(message.as_str()) {
                    tracing::warn!(
                        "GeoIP database not downloaded, keeping the current one: {message}"
                    );
                }
                attempt.error = Some(message);
                attempt.key = Some(key.to_owned());
                attempt.retry_at = Some(SystemTime::now() + RETRY_AFTER);
            }
        }
    }

    /// The bytes of a database from the custom address, or from DB-IP (this month's file,
    /// else last month's).
    async fn fetch_database(&self, url: Option<&str>) -> Result<Vec<u8>, String> {
        let candidates = match url {
            Some(url) => vec![url.to_owned()],
            None => self.dbip_candidates(),
        };
        let mut last = String::from("nothing to download");
        for candidate in candidates {
            match fetch::download(&candidate).await {
                Ok(bytes) => {
                    return tokio::task::spawn_blocking(move || fetch::unpack(bytes))
                        .await
                        .unwrap_or_else(|e| Err(format!("the unpacker stopped: {e}")));
                }
                Err(e) => {
                    let missing = e.not_found;
                    last = e.message;
                    // Only a file that is not there yet is worth another address.
                    if !missing {
                        break;
                    }
                }
            }
        }
        Err(last)
    }

    fn dbip_candidates(&self) -> Vec<String> {
        #[cfg(test)]
        if let Some(urls) = self
            .inner
            .dbip_override
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return urls;
        }
        fetch::dbip_candidates(unix_ms(SystemTime::now()))
    }

    /// Records a failed load of the configured file. A database from another source is no
    /// longer the configured one and goes; one from the same file keeps answering.
    fn failed(&self, key: &str, path: &Path, stamp: Option<Stamp>, message: String) {
        let same = self
            .inner
            .db
            .load()
            .as_ref()
            .is_some_and(|l| l.path == path && l.source == GeoIpSource::File);
        if !same && self.inner.db.load().is_some() {
            self.swap(None);
        }
        let mut attempt = self.attempt();
        if attempt.error.as_deref() != Some(message.as_str()) {
            tracing::warn!(database = %path.display(), "GeoIP database not loaded: {message}");
        }
        *attempt = Attempt {
            key: Some(key.to_owned()),
            failed_stamp: stamp,
            error: Some(message),
            ..Attempt::default()
        };
    }

    /// What `GET /geoip` reports.
    #[must_use]
    pub fn status(&self) -> GeoIpStatus {
        let settings = self.settings();
        let attempt = self.attempt();
        let current = self.inner.db.load();
        let mut status = GeoIpStatus {
            state: GeoIpState::Disabled,
            source: None,
            database: None,
            database_type: None,
            build_date: None,
            loaded_at: None,
            downloaded_at: None,
            downloading: false,
            error: None,
            attribution: None,
        };
        if !settings.enabled {
            return status;
        }
        status.error.clone_from(&attempt.error);
        status.downloading = attempt.downloading;
        if let Some(loaded) = current.as_ref() {
            let meta = loaded.reader.metadata();
            status.state = GeoIpState::Loaded;
            status.source = Some(loaded.source);
            status.database = Some(loaded.path.display().to_string());
            status.database_type = Some(meta.database_type.clone());
            status.build_date = Some(rfc3339_ms(
                i64::try_from(meta.build_epoch)
                    .unwrap_or(i64::MAX / 1000)
                    .saturating_mul(1000),
            ));
            status.loaded_at = Some(rfc3339_ms(unix_ms(loaded.loaded_at)));
            if loaded.source == GeoIpSource::Download {
                status.downloaded_at = attempt.downloaded_at.map(|t| rfc3339_ms(unix_ms(t)));
            }
            // DB-IP's licence asks for this line wherever its data is shown.
            if meta.database_type.to_ascii_lowercase().contains("dbip") {
                status.attribution = Some(ATTRIBUTION.to_owned());
            }
        } else if attempt.error.is_some() {
            status.state = GeoIpState::Failed;
        } else {
            status.state = GeoIpState::Loading;
        }
        status
    }

    /// Follows the settings: reads the database now (and downloads one when needed), again
    /// on every config change and every [`CHECK_EVERY`], until `cancel` fires.
    pub fn spawn(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        let geoip = self.clone();
        let mut events = self.inner.config.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(CHECK_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    // The first tick is immediate: the database is read right at the start.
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

/// The file in the data directory, as far as the refresh needs to know.
struct Stored {
    modified: SystemTime,
}

async fn stat(path: &Path) -> Result<Stamp, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        std::fs::metadata(&path)
            .map(|m| (m.len(), m.modified().ok()))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    })
    .await
    .unwrap_or_else(|e| Err(format!("the reader stopped: {e}")))
}

/// Reads and parses the database at `path`. `strict`: a database that is not a country or
/// city database is an error (else it only warns).
async fn read_database(path: &Path, strict: bool) -> Result<Reader<Vec<u8>>, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        open(bytes, strict).map_err(|e| format!("{}: {e}", path.display()))
    })
    .await
    .unwrap_or_else(|e| Err(format!("the reader stopped: {e}")))
}

/// Parses `bytes` as a MaxMind database and checks that it can hold countries.
fn open(bytes: Vec<u8>, strict: bool) -> Result<Reader<Vec<u8>>, String> {
    let reader = Reader::from_source(bytes).map_err(|e| format!("not a MaxMind database ({e})"))?;
    let kind = reader.metadata().database_type.to_ascii_lowercase();
    if !(kind.contains("country") || kind.contains("city")) {
        let message = format!(
            "the database is a {:?} database; use a country or city database",
            reader.metadata().database_type
        );
        if strict {
            return Err(message);
        }
        tracing::warn!("GeoIP: {message}");
    }
    Ok(reader)
}

/// Verifies `bytes` and replaces the stored database with them: the data goes to a temporary
/// file in the same directory first, which is synced and renamed over the old file.
fn store_database(dir: &Path, bytes: &[u8], key: &str) -> Result<(Reader<Vec<u8>>, Stamp), String> {
    use std::io::Write;
    let reader =
        open(bytes.to_vec(), true).map_err(|e| format!("the download is unusable: {e}"))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let target = dir.join(DB_FILE);
    let temp = dir.join(format!("{DB_FILE}.{}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&temp, &target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "cannot store the database in {}: {e}",
            dir.display()
        ));
    }
    // Best effort: without it the next check just downloads again.
    let _ = std::fs::write(dir.join(SOURCE_FILE), key);
    let meta =
        std::fs::metadata(&target).map_err(|e| format!("cannot read {}: {e}", target.display()))?;
    Ok((reader, (meta.len(), meta.modified().ok())))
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
mod tests;
