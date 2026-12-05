//! Shared pieces of the robust HTTP fetching of the HLS and HTTP-TS inputs: mirrors with
//! health scoring, a DNS resolver that uses every address of a host, and the HTTP client
//! settings (keep-alive, connection reuse).
//!
//! # Mirrors
//!
//! An input's `url` and its `mirrors` are the same content on other hosts (CDN edges). Every
//! request goes to the best mirror that is up: the highest score, the configured order among
//! equals (so the main URL is preferred while it works). A success raises the score, a failure
//! halves it; two failures in a row put a mirror down for a while (2 s, doubling up to 60 s),
//! after which it is tried again. A request that fails moves to the next mirror at once, so
//! one bad edge costs one attempt, not an input failover.
//!
//! A URL found in a playlist of one mirror is never sent to another: the HLS input asks another
//! mirror by that mirror's own playlists (with its own query, after its own redirects), so a
//! token of one host does not leak to another. Custom request headers do go to every mirror.
//!
//! # Addresses
//!
//! [`RotatingResolver`] resolves every A and AAAA record of a host and rotates their order on
//! each lookup. The HTTP connector tries the addresses in order when a connect fails, and new
//! connections start at a different address, so one dead address of a round-robin name does
//! not stall the input.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gammity_core::stable::{FetchReport, MirrorState};
use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::time::Instant;

/// Score of a mirror without recent failures.
const FULL_SCORE: u32 = 100;
/// Score gained per success.
const SCORE_UP: u32 = 10;
/// Failures in a row that put a mirror down.
const DOWN_AFTER: u32 = 2;
/// First penalty of a mirror that went down; doubles with every further failure.
const FIRST_PENALTY: Duration = Duration::from_secs(2);
/// Longest penalty.
const MAX_PENALTY: Duration = Duration::from_secs(60);
/// How long idle connections are kept for reuse.
pub(crate) const POOL_IDLE: Duration = Duration::from_secs(90);
/// TCP keep-alive of the connections.
pub(crate) const TCP_KEEPALIVE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
struct Mirror {
    url: Url,
    label: String,
    score: u32,
    failures_in_row: u32,
    down_until: Option<Instant>,
    successes: u64,
    failures: u64,
}

/// The URL of an input and its mirrors, scored; see the module documentation.
#[derive(Debug)]
pub(crate) struct Mirrors {
    list: Vec<Mirror>,
    active: usize,
    report: Arc<FetchReport>,
}

/// Host and port of a URL: what may be shown of a mirror (no path or query, they may hold
/// tokens; no user info).
pub(crate) fn label_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or("?");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

impl Mirrors {
    /// The main URL followed by its mirrors.
    pub(crate) fn new(main: Url, mirrors: Vec<Url>, report: Arc<FetchReport>) -> Self {
        let list = std::iter::once(main)
            .chain(mirrors)
            .map(|url| Mirror {
                label: label_of(&url),
                url,
                score: FULL_SCORE,
                failures_in_row: 0,
                down_until: None,
                successes: 0,
                failures: 0,
            })
            .collect();
        let m = Self {
            list,
            active: 0,
            report,
        };
        m.publish();
        m
    }

    /// Switches to another target (`input.resolve`): `main` and `mirrors` replace the list;
    /// a URL that was in the list before keeps its score and state.
    pub(crate) fn retarget(&mut self, main: Url, mirrors: Vec<Url>) {
        let old = std::mem::take(&mut self.list);
        self.list = std::iter::once(main)
            .chain(mirrors)
            .map(|url| {
                old.iter()
                    .find(|m| m.url == url)
                    .cloned()
                    .unwrap_or_else(|| Mirror {
                        label: label_of(&url),
                        url,
                        score: FULL_SCORE,
                        failures_in_row: 0,
                        down_until: None,
                        successes: 0,
                        failures: 0,
                    })
            })
            .collect();
        self.active = 0;
        self.publish();
    }

    /// Whether the list is `main` followed by `mirrors`.
    pub(crate) fn is_target(&self, main: &Url, mirrors: &[Url]) -> bool {
        self.list.len() == mirrors.len() + 1
            && self.list[0].url == *main
            && self.list[1..].iter().zip(mirrors).all(|(m, u)| m.url == *u)
    }

    /// Number of URLs (main plus mirrors).
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// The configured URL of mirror `i`.
    pub(crate) fn url(&self, i: usize) -> &Url {
        &self.list[i.min(self.list.len() - 1)].url
    }

    fn is_up(&self, i: usize, now: Instant) -> bool {
        self.list[i].down_until.is_none_or(|t| now >= t)
    }

    /// The best mirror that is up (the best one that is down when all are).
    pub(crate) fn best(&self, now: Instant) -> usize {
        self.best_except(now, None)
    }

    /// The best mirror other than `except` when there is one that is up; else the best.
    pub(crate) fn best_except(&self, now: Instant, except: Option<usize>) -> usize {
        let rank = |i: usize| (self.is_up(i, now), self.list[i].score);
        let candidates = (0..self.list.len()).filter(|&i| Some(i) != except);
        let best = candidates.fold(None::<usize>, |best, i| match best {
            Some(b) if rank(b) >= rank(i) => Some(b),
            _ => Some(i),
        });
        match (best, except) {
            (Some(b), Some(e)) if !self.is_up(b, now) && self.is_up(e, now) => e,
            (Some(b), _) => b,
            (None, _) => 0,
        }
    }

    /// A request to mirror `i` succeeded.
    pub(crate) fn success(&mut self, i: usize) {
        let m = &mut self.list[i];
        m.score = (m.score + SCORE_UP).min(FULL_SCORE);
        m.failures_in_row = 0;
        m.down_until = None;
        m.successes += 1;
        self.active = i;
        self.publish();
    }

    /// A request to mirror `i` failed at `now`.
    pub(crate) fn failure(&mut self, i: usize, now: Instant) {
        let was_up = self.is_up(i, now);
        let m = &mut self.list[i];
        m.score /= 2;
        m.failures_in_row += 1;
        m.failures += 1;
        self.active = i;
        if m.failures_in_row >= DOWN_AFTER {
            let extra = m.failures_in_row - DOWN_AFTER;
            let penalty = FIRST_PENALTY
                .saturating_mul(1 << extra.min(6))
                .min(MAX_PENALTY);
            m.down_until = Some(now + penalty);
            if was_up && self.list.len() > 1 {
                self.report.mirror_down_events.inc();
                tracing::debug!(mirror = %self.list[i].label, "mirror down for {penalty:?}");
            }
        }
        self.publish();
    }

    fn publish(&self) {
        let now = Instant::now();
        self.report.set_mirrors(
            self.list
                .iter()
                .enumerate()
                .map(|(i, m)| MirrorState {
                    label: m.label.clone(),
                    up: self.is_up(i, now),
                    score: m.score,
                    successes: m.successes,
                    failures: m.failures,
                    active: i == self.active,
                })
                .collect(),
        );
    }
}

/// Resolves every address of a host and rotates their order per lookup; see the module
/// documentation.
#[derive(Debug, Default)]
pub(crate) struct RotatingResolver {
    turns: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    /// The address guard of an input bound to a hook or with a `guard`: addresses it refuses
    /// are left out.
    guard: Option<Arc<crate::resolve::GuardSlot>>,
}

impl RotatingResolver {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A resolver that leaves out the addresses `guard` refuses (`input.resolve`: a name of a
    /// resolved target must not lead to a loopback or metadata address).
    pub(crate) fn guarded(guard: Arc<crate::resolve::GuardSlot>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::default(),
            guard: Some(guard),
        })
    }

    fn turn(&self, host: &str) -> usize {
        let counter = self
            .turns
            .lock()
            .map(|mut t| Arc::clone(t.entry(host.to_owned()).or_default()))
            .unwrap_or_default();
        counter.fetch_add(1, Ordering::Relaxed)
    }
}

impl Resolve for RotatingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let turn = self.turn(&host);
        let guard = self.guard.clone();
        Box::pin(async move {
            let mut addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            addrs.dedup();
            if let Some(guard) = guard {
                addrs.retain(|a| guard.allows(&host, a.ip()));
                if addrs.is_empty() {
                    return Err("address not allowed".into());
                }
            }
            if !addrs.is_empty() {
                let n = turn % addrs.len();
                addrs.rotate_left(n);
            }
            let addrs: Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// Classifies a failed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The server refused access (401, 403, 410): the URL (token) expired.
    Denied(String),
    /// Anything else (network, timeout, other status, size).
    Other(String),
}

impl Failure {
    pub(crate) fn status(status: reqwest::StatusCode) -> Self {
        let text = format!("HTTP status {status}");
        match status.as_u16() {
            401 | 403 | 410 => Self::Denied(text),
            _ => Self::Other(text),
        }
    }

    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Denied(r) | Self::Other(r) => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn labels_show_only_host_and_port() {
        assert_eq!(
            label_of(&u("http://user:pw@b.test:8080/x?tok=1")),
            "b.test:8080"
        );
        assert_eq!(label_of(&u("https://c.test/x")), "c.test");
    }

    #[tokio::test(start_paused = true)]
    async fn mirrors_are_scored_and_go_down_after_failures() {
        let report = FetchReport::new();
        let mut m = Mirrors::new(
            u("http://a.test/x.m3u8"),
            vec![u("http://b.test/x.m3u8"), u("http://c.test/x.m3u8")],
            Arc::clone(&report),
        );
        let now = Instant::now();
        assert_eq!(m.best(now), 0);
        m.failure(0, now);
        // Lower score: another mirror is preferred, but 0 is still up.
        assert_eq!(m.best(now), 1);
        assert_eq!(m.best_except(now, Some(1)), 2);
        m.failure(0, now);
        assert_eq!(report.mirror_down_events.get(), 1);
        assert!(!report.mirrors()[0].up);
        // Down mirrors are skipped even with `except`.
        assert_eq!(m.best_except(now, Some(1)), 2);
        tokio::time::advance(Duration::from_secs(3)).await;
        let later = Instant::now();
        assert!(report.mirrors()[0].up || m.is_up(0, later));
        for _ in 0..10 {
            m.success(0);
        }
        assert_eq!(m.best(later), 0);
        assert_eq!(report.mirrors()[0].score, FULL_SCORE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_target_keeps_the_state_of_urls_that_stay() {
        let report = FetchReport::new();
        let mut m = Mirrors::new(
            u("http://a.test/x?t=1"),
            vec![u("http://b.test/x?t=1")],
            Arc::clone(&report),
        );
        let now = Instant::now();
        m.failure(1, now);
        m.failure(1, now);
        assert!(m.is_target(&u("http://a.test/x?t=1"), &[u("http://b.test/x?t=1")]));
        m.retarget(u("http://c.test/x?t=2"), vec![u("http://b.test/x?t=1")]);
        assert!(m.is_target(&u("http://c.test/x?t=2"), &[u("http://b.test/x?t=1")]));
        assert_eq!(m.len(), 2);
        // b keeps its failures; c starts fresh.
        assert!(!m.is_up(1, now));
        assert_eq!(m.best(now), 0);
        assert_eq!(report.mirrors()[0].label, "c.test");
    }

    #[test]
    fn denied_statuses_are_told_apart() {
        assert!(matches!(
            Failure::status(reqwest::StatusCode::FORBIDDEN),
            Failure::Denied(_)
        ));
        assert!(matches!(
            Failure::status(reqwest::StatusCode::GONE),
            Failure::Denied(_)
        ));
        assert!(matches!(
            Failure::status(reqwest::StatusCode::NOT_FOUND),
            Failure::Other(_)
        ));
    }
}
