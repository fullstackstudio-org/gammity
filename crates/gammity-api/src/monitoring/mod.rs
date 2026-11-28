//! Monitoring export: `monitoring.exporters[]` push metrics (InfluxDB, Zabbix) and events
//! (webhooks) to other systems.
//!
//! Every exporter is a task of its own that reads a [`crate::snapshot::Snapshot`] (a few
//! atomics and `/proc` files) or the event bus, so it never touches the datapath. Their
//! queues are bounded (a slow receiver costs events, not memory) and every network call has
//! a timeout. The [`MonitoringManager`] follows the config: an exporter whose definition did
//! not change keeps running across reloads; changed, removed and disabled ones stop, new and
//! changed ones start.

mod influx;
mod webhook;
mod zabbix;

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::Exporter;
use tokio_util::sync::CancellationToken;

use crate::ApiState;

pub use influx::line_protocol;
pub use webhook::{Event, Queue};
pub use zabbix::{items as zabbix_items, packet as zabbix_packet};

/// `2026-11-28T12:34:56.789Z` for a moment in time.
#[must_use]
pub fn rfc3339_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

/// Percent-encodes a query value.
fn pct(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An HTTP client for exporters: a timeout, no redirects (they could carry credentials to
/// another host).
fn http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    crate::auth::backend::install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))
}

/// Logs a failure once when an exporter starts failing and a recovery once when it works
/// again, so an unreachable server does not fill the log every interval.
#[derive(Debug, Default)]
struct FailureLog {
    failing: bool,
}

impl FailureLog {
    fn failed(&mut self, id: &str, what: &str, error: &str) {
        if !self.failing {
            tracing::warn!(exporter = id, "{what} failed: {error}");
        } else {
            tracing::debug!(exporter = id, "{what} failed: {error}");
        }
        self.failing = true;
    }

    fn succeeded(&mut self, id: &str, what: &str) {
        if self.failing {
            tracing::info!(exporter = id, "{what} works again");
        }
        self.failing = false;
    }
}

struct Running {
    config: Exporter,
    cancel: CancellationToken,
}

/// Starts, stops and replaces the exporters to match the config.
pub struct MonitoringManager {
    api: ApiState,
    cancel: CancellationToken,
    running: HashMap<String, Running>,
}

impl std::fmt::Debug for MonitoringManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitoringManager")
            .field("exporters", &self.running.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl MonitoringManager {
    /// A manager whose exporters end when `cancel` fires.
    #[must_use]
    pub fn new(api: ApiState, cancel: CancellationToken) -> Self {
        Self {
            api,
            cancel,
            running: HashMap::new(),
        }
    }

    /// Ids of the running exporters.
    #[must_use]
    pub fn running(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.running.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Brings the running exporters in line with `exporters`. Needs a tokio runtime.
    pub fn apply(&mut self, exporters: &[Exporter]) {
        let wanted: HashMap<&str, &Exporter> = exporters
            .iter()
            .filter(|e| e.enabled())
            .map(|e| (e.id(), e))
            .collect();
        self.running.retain(|id, r| {
            let keep = wanted.get(id.as_str()).is_some_and(|w| **w == r.config);
            if !keep {
                tracing::info!(exporter = %id, "stopping exporter");
                r.cancel.cancel();
            }
            keep
        });
        for e in exporters.iter().filter(|e| e.enabled()) {
            if self.running.contains_key(e.id()) {
                continue;
            }
            let cancel = self.cancel.child_token();
            tracing::info!(exporter = e.id(), kind = e.kind(), "starting exporter");
            let api = self.api.clone();
            let token = cancel.clone();
            match e.clone() {
                Exporter::Influxdb(cfg) => {
                    tokio::spawn(influx::run(cfg, api, token));
                }
                Exporter::Webhook(cfg) => {
                    tokio::spawn(webhook::run(cfg, api, token));
                }
                Exporter::Zabbix(cfg) => {
                    tokio::spawn(zabbix::run(cfg, api, token));
                }
            }
            self.running.insert(
                e.id().to_owned(),
                Running {
                    config: e.clone(),
                    cancel,
                },
            );
        }
    }

    /// Stops every exporter.
    pub fn shutdown(&mut self) {
        for (_, r) in self.running.drain() {
            r.cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_rfc3339() {
        assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_795_865_696_789);
        assert_eq!(rfc3339_utc(t), "2026-11-28T11:34:56.789Z");
        let t = UNIX_EPOCH + Duration::from_secs(1_709_164_800);
        assert_eq!(rfc3339_utc(t), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(pct("my org/ü"), "my%20org%2F%C3%BC");
        assert_eq!(pct("a-b_c.d~"), "a-b_c.d~");
    }
}
