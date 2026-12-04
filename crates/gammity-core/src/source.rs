//! The [`Source`] trait: one physical reception point producing aligned TS (AD-3).
//!
//! A source is created by a [`SourceFactory`] and run by the [`crate::SourceRegistry`], which
//! shares it between all inputs with the same [`SourceKey`] and restarts it with backoff.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::bus::SourceBusTx;
use crate::chunk::TsChunk;
use crate::stats::SourceStats;

/// Normalised identity of a source; inputs with an equal key share one source task.
///
/// The factory builds it from its configuration in a canonical form (for example
/// `udp://239.255.0.1:1234?iface=eth0`), so that spelling differences in the config do not
/// open the same socket twice.
///
/// The full key is only used for identity (equality, hashing, ordering, [`Self::as_str`]).
/// [`fmt::Display`] and [`fmt::Debug`] show a separate display form, which is what logs and
/// the API must use: a URL may carry credentials (`user:pass@host`, `?token=...`) that must
/// never end up in a log line, the log ring or a WebSocket message.
#[derive(Clone)]
pub struct SourceKey {
    identity: Arc<str>,
    display: Arc<str>,
}

impl SourceKey {
    /// Wraps an already normalised key. The display form drops any userinfo, query string
    /// and fragment, since those may hold credentials.
    pub fn new(key: impl AsRef<str>) -> Self {
        let key = key.as_ref();
        Self {
            identity: Arc::from(key),
            display: Arc::from(redact(key)),
        }
    }

    /// Wraps a normalised key that holds no secrets; it is shown unchanged. Factories use
    /// this for keys built only from addresses and harmless options (`?iface=`, `?mode=`).
    pub fn public(key: impl AsRef<str>) -> Self {
        let key: Arc<str> = Arc::from(key.as_ref());
        Self {
            identity: Arc::clone(&key),
            display: key,
        }
    }

    /// A key with an explicit display form (which must hold no secrets), for keys composed
    /// of other keys.
    pub fn with_display(key: impl AsRef<str>, display: impl AsRef<str>) -> Self {
        Self {
            identity: Arc::from(key.as_ref()),
            display: Arc::from(display.as_ref()),
        }
    }

    /// The full key, for identity only. Never log or expose it: use [`Self::display`].
    pub fn as_str(&self) -> &str {
        &self.identity
    }

    /// The form that is safe to show in logs and the API.
    pub fn display(&self) -> &str {
        &self.display
    }
}

impl PartialEq for SourceKey {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for SourceKey {}

impl std::hash::Hash for SourceKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.identity.hash(state);
    }
}

impl PartialOrd for SourceKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SourceKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.identity.cmp(&other.identity)
    }
}

impl fmt::Display for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display)
    }
}

impl fmt::Debug for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SourceKey").field(&&*self.display).finish()
    }
}

/// Removes what may hold credentials from a URL-like key: the userinfo of the authority
/// (`user:pass@`) and every query string or fragment (`?token=...`, `#...`) up to the next
/// space. Text after a space (such as the ` #<hash>` identity suffix of some keys) is kept.
fn redact(key: &str) -> String {
    let (prefix, rest) = match key.find("://") {
        Some(i) => key.split_at(i + 3),
        None => ("", key),
    };
    let authority_end = rest.find(['/', '?', '#', ' ']).unwrap_or(rest.len());
    let (authority, mut tail) = rest.split_at(authority_end);
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let mut out = String::with_capacity(key.len());
    out.push_str(prefix);
    out.push_str(authority);
    while let Some(start) = tail.find(['?', '#']) {
        // A '#' right after a space starts an identity suffix, not a fragment.
        if tail[..start].ends_with(' ') {
            break;
        }
        out.push_str(&tail[..start]);
        let end = tail[start..].find(' ').map_or(tail.len(), |e| start + e);
        tail = &tail[end..];
    }
    out.push_str(tail);
    out
}

/// Lifecycle state of a source, published on a `watch` channel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SourceStatus {
    /// Created, not started yet.
    #[default]
    Idle,
    /// Opening the socket/connection.
    Connecting,
    /// Receiving data.
    Running,
    /// The last attempt failed; the registry retries after a backoff.
    Failed {
        /// Human-readable reason of the last failure.
        reason: String,
    },
    /// Stopped for good (no subscribers left or shutdown).
    Stopped,
}

/// What the subscribers of a source need. `None` means "everything".
///
/// Plain network sources ignore it; a DVB source will use it to program hardware PID filters
/// and a CI module to build `ca_pmt`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Demand {
    /// Program numbers wanted, or `None` for all programs.
    pub programs: Option<BTreeSet<u16>>,
    /// PIDs wanted, or `None` for all PIDs.
    pub pids: Option<BTreeSet<u16>>,
    /// CA system ids whose EMM PIDs (from the CAT) are wanted as well, for a softcam that
    /// forwards EMMs. Empty: nothing extra. Sources that deliver everything ignore it.
    pub emm_caids: BTreeSet<u16>,
}

impl Demand {
    /// Demand for the whole transport stream.
    pub fn all() -> Self {
        Self::default()
    }

    /// Demand for the given program numbers only.
    pub fn programs(programs: impl IntoIterator<Item = u16>) -> Self {
        Self {
            programs: Some(programs.into_iter().collect()),
            pids: None,
            emm_caids: BTreeSet::new(),
        }
    }

    /// Union of two demands.
    pub fn union(&self, other: &Demand) -> Demand {
        fn merge(a: &Option<BTreeSet<u16>>, b: &Option<BTreeSet<u16>>) -> Option<BTreeSet<u16>> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.union(b).copied().collect()),
                _ => None,
            }
        }
        Demand {
            programs: merge(&self.programs, &other.programs),
            pids: merge(&self.pids, &other.pids),
            emm_caids: self.emm_caids.union(&other.emm_caids).copied().collect(),
        }
    }
}

/// Error from a source attempt. Any error makes the registry restart the source with backoff.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// I/O failure (socket, connection, file).
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

/// Whether anybody is actually using a shared source right now: a stream that has it on air, or
/// is switching to it. Sources read it to decide how loudly to log their own trouble: a backup
/// that nobody uses logs its reconnects at debug level only.
///
/// The registry keeps one per source; every [`crate::SourceSubscription`] can raise it
/// ([`crate::SourceSubscription::set_on_air`]), so a source shared by two streams is on air as
/// long as either of them uses it.
#[derive(Debug, Clone, Default)]
pub struct AirState(Arc<AtomicUsize>);

impl AirState {
    /// True while at least one subscriber uses the source.
    #[must_use]
    pub fn is_on_air(&self) -> bool {
        self.0.load(Ordering::Relaxed) > 0
    }

    pub(crate) fn raise(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn lower(&self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Everything a running source gets from the registry.
#[derive(Debug)]
pub struct SourceCtx {
    /// Key of this source.
    pub key: SourceKey,
    /// Publish aligned TS here; prefer [`SourceCtx::publish`] so stats are kept.
    pub bus: SourceBusTx,
    /// Status channel; prefer [`SourceCtx::set_status`].
    pub status: watch::Sender<SourceStatus>,
    /// Union of the subscribers' demand (for DVB and CI later).
    pub demand: watch::Receiver<Demand>,
    /// Cancelled when the source must stop; `run` must return promptly (well within 1 s).
    pub cancel: CancellationToken,
    /// Counters of this source (shared over restarts).
    pub stats: Arc<SourceStats>,
    /// Whether the source is in use (on air); see [`AirState`]. Prefer [`SourceCtx::on_air`].
    pub air: AirState,
}

impl SourceCtx {
    /// True while a stream has this source on air or is switching to it. A source that is not
    /// on air (a standby) must not log its own connection trouble above debug level.
    #[must_use]
    pub fn on_air(&self) -> bool {
        self.air.is_on_air()
    }

    /// Publishes a chunk on the source bus and counts it.
    #[inline]
    pub fn publish(&self, chunk: TsChunk) {
        self.stats.record_chunk(chunk.packet_count());
        if self.stats.tap.is_active() {
            self.stats.tap.ts(chunk.data());
        }
        self.bus.send(chunk);
    }

    /// Sets the status (only notifies watchers on change).
    pub fn set_status(&self, status: SourceStatus) {
        self.status.send_if_modified(|s| {
            if *s == status {
                false
            } else {
                *s = status;
                true
            }
        });
    }
}

/// A physical reception point producing aligned TS.
#[async_trait]
pub trait Source: Send + 'static {
    /// Runs until cancelled (return `Ok(())`) or a failure (return `Err`). Reconnect logic for
    /// transient errors may live inside; any return without cancellation counts as a failure
    /// and the registry restarts the source with exponential backoff.
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError>;
}

/// Creates [`Source`] instances for one source configuration. Called again on every restart.
pub trait SourceFactory: Send + Sync + fmt::Debug + 'static {
    /// Normalised key; equal keys share one running source.
    fn key(&self) -> SourceKey;

    /// Creates a fresh source instance.
    fn create(&self) -> Result<Box<dyn Source>, SourceError>;

    /// Where the sources of this factory publish the state of their T2-MI decapsulation, for
    /// factories with a `t2mi` setting; `None` for every other source.
    fn t2mi_slot(&self) -> Option<Arc<crate::t2mi::T2miSlot>> {
        None
    }

    /// The fetch figures (segments, retries, mirrors) of a network driver that keeps them.
    fn fetch_report(&self) -> Option<Arc<crate::stable::FetchReport>> {
        None
    }

    /// The `input.resolve` state of an input bound to a hook (`inputs[].resolve`).
    fn resolve_report(&self) -> Option<Arc<crate::resolve::ResolveReport>> {
        None
    }

    /// The figures of a stable source ([`crate::stable::StableFactory`]).
    fn stable_report(&self) -> Option<Arc<crate::stable::StableReport>> {
        None
    }

    /// The state and figures of a capture device input (AD-74); `None` for every other source.
    fn capture_report(&self) -> Option<crate::capture::CaptureReport> {
        None
    }

    /// The paths of a bonded input (SRT bonding); `None` for every other source.
    fn bond_report(&self) -> Option<Arc<crate::bond::BondReport>> {
        None
    }

    /// The local addresses the running source of this key listens on (an SRT listener
    /// input); empty when it does not listen or is not bound right now.
    fn listening(&self) -> Vec<std::net::SocketAddr> {
        Vec::new()
    }

    /// The link figures of a transport with retransmission (a RIST input); `None` for every
    /// other source.
    fn transport_stats(&self) -> Option<Arc<crate::stats::TransportStats>> {
        None
    }
}

/// What a provider of a stream is worth to a source right now (AD-72 point 6). The resolver
/// that ranks the providers knows the facts; the source decides what to do with them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProviderState {
    /// Reachable, knows the stream and has it on air (or can start it on demand): the source
    /// may pull from it.
    Ready,
    /// Reachable and knows the stream, but it is off air and does not start on demand: the
    /// source waits for it instead of pulling.
    Standby,
    /// Not known yet (connecting, or the stream was not fetched yet).
    Pending,
    /// Not reachable; the text is the last error.
    Down(String),
    /// The provider refused our credentials.
    Unauthorized,
    /// The provider speaks a protocol this server does not.
    Incompatible,
    /// The provider does not have the stream (any more).
    Missing,
    /// The stream already passed through this server (or went through too many servers):
    /// pulling it would close a loop.
    Loop,
}

/// One provider as ranked by a [`ProviderResolver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderChoice {
    /// The provider's id (an upstream id; a cluster node id with a cluster resolver).
    pub provider: String,
    /// What it is worth right now.
    pub state: ProviderState,
}

/// Ranks the providers of a stream for a source with several of them, and tells when the
/// ranking may have changed (AD-72 point 6).
///
/// The standalone resolver ranks the upstreams of a `gammity` input in their configured
/// order; the cluster resolver ranks nodes by who runs the stage and how loaded they are. The
/// source asks again after every notification and stays with a provider that works.
pub trait ProviderResolver: Send + Sync + fmt::Debug + 'static {
    /// Every provider of `from` for `stream`, best first: the ones the source may pull from
    /// ([`ProviderState::Ready`]) before the rest, each group in its own preference order.
    fn rank(&self, stream: &str, from: &[String]) -> Vec<ProviderChoice>;

    /// A counter that moves whenever a ranking may have changed.
    fn changes(&self) -> watch::Receiver<u64>;

    /// Whether the source should leave `current`, a provider that works, for a better one:
    /// the cluster resolver says so once after the scheduler moved its assignments and
    /// `current` is no longer the best choice. Default: never (a working provider is kept).
    fn should_move(&self, _stream: &str, _from: &[String], _current: &str) -> bool {
        false
    }

    /// The source receives data from `provider` (the cluster resolver prefers it from now
    /// on). Default: nothing.
    fn pulled(&self, _stream: &str, _provider: &str) {}

    /// How a pull from `provider` should travel, when the resolver has a say in it (the
    /// cluster resolver applies `cluster.transport` and its rules to the hop between this
    /// node and `provider`). It is read when a pull starts and again while it runs: a pull
    /// whose hint changed is restarted. Default: no say (the input's and the upstream's own
    /// settings decide).
    fn pull_hint(&self, _provider: &str) -> Option<PullHint> {
        None
    }
}

/// What a [`ProviderResolver`] says about the transport of a pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullHint {
    /// Pull over SRT (else over HTTP-TS).
    pub srt: bool,
    /// The SRT latency asked for, milliseconds (none: what the provider offers).
    pub latency_ms: Option<u32>,
    /// What decided, for status (a config path such as `cluster.transport_rules[1]`).
    pub origin: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_form_hides_credentials() {
        let key = SourceKey::new("http://user:pass@example.test:8080/a.ts?token=s3cret #00ff");
        assert_eq!(key.display(), "http://example.test:8080/a.ts #00ff");
        for shown in [key.to_string(), format!("{key:?}"), format!("{key:#?}")] {
            assert!(!shown.contains("pass"), "{shown}");
            assert!(!shown.contains("user"), "{shown}");
            assert!(!shown.contains("s3cret"), "{shown}");
        }
        // Identity still uses the full key.
        assert_eq!(
            key.as_str(),
            "http://user:pass@example.test:8080/a.ts?token=s3cret #00ff"
        );
        assert_ne!(key, SourceKey::new("http://example.test:8080/a.ts #00ff"));
        assert_eq!(redact("https://h/p#frag?x=1 rest?y"), "https://h/p rest");
        assert_eq!(redact("mock://shared"), "mock://shared");
        assert_eq!(redact("u:p@host/x"), "host/x");
        let public = SourceKey::public("udp://239.255.0.1:1234?iface=lo");
        assert_eq!(public.to_string(), "udp://239.255.0.1:1234?iface=lo");
        assert_eq!(public, SourceKey::new("udp://239.255.0.1:1234?iface=lo"));
    }

    #[test]
    fn demand_union() {
        let a = Demand::programs([1, 2]);
        let b = Demand::programs([2, 3]);
        assert_eq!(a.union(&b), Demand::programs([1, 2, 3]));
        assert_eq!(a.union(&Demand::all()), Demand::all());
    }
}
