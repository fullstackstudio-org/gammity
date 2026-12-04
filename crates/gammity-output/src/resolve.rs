//! What every push driver with `resolve` (`output.resolve`, docs/hooks.md) shares: the
//! binding of an output to its hook, asking the gate raced against cancellation and the send
//! gate, the report, the reason of the next request, the `expiring` refresh that runs beside
//! a worker, and the address checks of a resolved target.
//!
//! A resolved destination, key or credential is a secret: it never enters a fingerprint, a
//! log line or a status. The fingerprint of an output already covers its whole configuration
//! (so the hook id and its params), never what the hook answered.
//!
//! The RTMP push and the SRT caller (task R2-5) use [`PushBinding`], [`CallerResolving`] and
//! [`allowed_addrs`]; the HTTP push family also uses [`Refresh`].

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::OutputResolve;
use gammity_core::gate::SendGate;
use gammity_core::{
    AddressGuard, OutputResolveGate, OutputResolveKind, OutputResolveOutcome, OutputResolveReason,
    OutputResolveRequest, ResolveReport,
};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Shortest and longest lead of the `expiring` refresh before an answer expires.
const MIN_LEAD: Duration = Duration::from_secs(5);
const MAX_LEAD: Duration = Duration::from_secs(60);
/// First and longest wait before the hook is asked again after it gave no fresh answer.
const MIN_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);
/// How much of a refusal body is searched for an S3 error code.
pub(crate) const REJECT_BODY_LIMIT: usize = 4 * 1024;

/// A push output bound to an `output_resolve` hook.
pub(crate) struct PushBinding {
    gate: OutputResolveGate,
    hook: String,
    stream: String,
    output: String,
    kind: OutputResolveKind,
    /// The configured address (secret; the resolver redacts it before it sends it).
    url: String,
    params: BTreeMap<String, String>,
    report: Arc<ResolveReport>,
}

impl std::fmt::Debug for PushBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The configured address can hold a secret: an RTMP URL without `key` ends in the
        // stream name, an upload URL can carry a token in its path. Only the host shows, and
        // that a path follows.
        let host = gammity_core::resolve::host_label(&self.url);
        let has_path = self.url.split_once("://").is_some_and(|(_, rest)| {
            rest.split(['?', '#'])
                .next()
                .is_some_and(|r| r.contains('/'))
        });
        f.debug_struct("PushBinding")
            .field("hook", &self.hook)
            .field("stream", &self.stream)
            .field("output", &self.output)
            .field("kind", &self.kind)
            .field(
                "url",
                &format_args!("{host}{}", if has_path { "/***" } else { "" }),
            )
            .field("params", &self.params.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What the gate said, or why it was not asked to the end.
#[derive(Debug)]
pub(crate) enum Asked {
    Outcome(OutputResolveOutcome),
    /// The output is cancelled.
    Cancelled,
    /// The send gate is closed (or closed while waiting): nothing was or will be used.
    Gated,
}

impl PushBinding {
    pub(crate) fn new(
        gate: &OutputResolveGate,
        stream: &str,
        output: &str,
        resolve: &OutputResolve,
        kind: OutputResolveKind,
        url: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate: gate.clone(),
            hook: resolve.hook.clone(),
            stream: stream.to_owned(),
            output: output.to_owned(),
            kind,
            url: url.to_owned(),
            params: resolve.params.clone(),
            report: ResolveReport::new(&resolve.hook),
        })
    }

    /// What the status shows.
    pub(crate) fn report(&self) -> Arc<ResolveReport> {
        Arc::clone(&self.report)
    }

    /// Asks the gate. Never while the send gate is closed (a passive standby node or a node
    /// outside the stage never asks a vault); a gate that closes while the hook works makes
    /// the answer unused.
    pub(crate) async fn ask(
        &self,
        cancel: &CancellationToken,
        send_gate: &SendGate,
        reason: OutputResolveReason,
        attempt: u32,
        status: Option<u16>,
    ) -> Asked {
        if cancel.is_cancelled() {
            return Asked::Cancelled;
        }
        if !send_gate.is_open() {
            return Asked::Gated;
        }
        let request = OutputResolveRequest {
            hook: self.hook.clone(),
            stream: self.stream.clone(),
            output: self.output.clone(),
            kind: self.kind,
            url: self.url.clone(),
            params: self.params.clone(),
            reason,
            attempt,
            status,
        };
        self.report.resolving();
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return Asked::Cancelled,
            () = send_gate.closed_for(Duration::ZERO) => return Asked::Gated,
            o = self.gate.resolve(request) => o,
        };
        self.report.output_outcome(&outcome, &self.url);
        Asked::Outcome(outcome)
    }
}

/// The reason of the next request of a driver that resolves before every connection attempt.
pub(crate) fn next_reason(
    first: bool,
    rejected: Option<u16>,
) -> (OutputResolveReason, Option<u16>) {
    match (first, rejected) {
        // `0`: refused by a protocol without a status (an RTMP `connect`, an SRT handshake).
        (_, Some(status)) => (
            OutputResolveReason::Rejected,
            Some(status).filter(|s| *s != 0),
        ),
        (true, None) => (OutputResolveReason::Start, None),
        (false, None) => (OutputResolveReason::Reconnect, None),
    }
}

/// The resolve state of a driver that asks before every connection attempt (`http_push`,
/// RTMP push, SRT caller): `start`, then `reconnect`, `rejected` after a refusal.
#[derive(Debug)]
pub(crate) struct CallerResolving {
    pub(crate) binding: Arc<PushBinding>,
    first: bool,
    rejected: Option<u16>,
    failures: u32,
}

impl CallerResolving {
    pub(crate) fn new(binding: Arc<PushBinding>) -> Self {
        Self {
            binding,
            first: true,
            rejected: None,
            failures: 0,
        }
    }

    /// What the hook says for the next connection attempt.
    pub(crate) async fn next(&mut self, cancel: &CancellationToken, send_gate: &SendGate) -> Asked {
        let (reason, status) = next_reason(self.first, self.rejected);
        let asked = self
            .binding
            .ask(cancel, send_gate, reason, self.failures, status)
            .await;
        if matches!(asked, Asked::Outcome(_)) {
            self.first = false;
            self.rejected = None;
        }
        asked
    }

    /// Whether the next request is a `rejected` one.
    pub(crate) fn rejected_pending(&self) -> bool {
        self.rejected.is_some()
    }

    /// An attempt ended: `carried` tells whether it worked for a while, `rejected` is the
    /// status (or `0` for a refusal without one) that refused the credentials.
    pub(crate) fn ended(&mut self, carried: bool, rejected: Option<u16>) {
        self.rejected = rejected;
        self.failures = if carried {
            0
        } else {
            self.failures.saturating_add(1)
        };
    }
}

/// Whether an HTTP upload refusal means "these credentials are refused": `401`, `403`, or
/// `400` with the S3 error code `ExpiredToken` or `TokenRefreshRequired` in `body`.
pub(crate) fn push_rejects(status: u16, body: &[u8]) -> bool {
    let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    match status {
        401 | 403 => true,
        400 => has(b"ExpiredToken") || has(b"TokenRefreshRequired"),
        _ => false,
    }
}

/// When the `expiring` refresh of an answer obtained at `got` and valid until `until` runs:
/// shortly before it expires (10 % of its lifetime, at least 5 s, at most 60 s), never before
/// half of its lifetime has passed.
pub(crate) fn refresh_at(got: Instant, until: Instant) -> Instant {
    let life = until.saturating_duration_since(got);
    let lead = (life / 10).clamp(MIN_LEAD, MAX_LEAD);
    until.checked_sub(lead).unwrap_or(got).max(got + life / 2)
}

/// The `expiring` refresh of an answer, beside a worker: a task that waits until it is time
/// (and for the send gate), asks the hook and leaves the outcome for the worker, which swaps
/// it in between two jobs (or at the next reconnect). Dropping it stops the task.
#[derive(Debug, Default)]
pub(crate) struct Refresh {
    slot: Arc<Mutex<Option<OutputResolveOutcome>>>,
    task: Option<JoinHandle<()>>,
    /// Wait before asking again after an answer that was not fresh (stale, or already
    /// expired); doubles while that lasts.
    retry: Option<Duration>,
}

impl Refresh {
    /// Plans the refresh of an answer obtained at `got` that is valid until `until` (none
    /// without an expiry). Replaces the one planned before.
    pub(crate) fn plan(
        &mut self,
        binding: &Arc<PushBinding>,
        cancel: &CancellationToken,
        send_gate: &SendGate,
        got: Instant,
        until: Option<Instant>,
    ) {
        self.stop();
        let Some(until) = until else {
            self.retry = None;
            return;
        };
        let at = if until <= got + MIN_LEAD {
            // A stale answer (or one about to expire): ask again soon, a little later each
            // time while the hook gives no fresh one.
            let wait = self.retry.map_or(MIN_RETRY, |r| (r * 2).min(MAX_RETRY));
            self.retry = Some(wait);
            got + wait
        } else {
            self.retry = None;
            refresh_at(got, until)
        };
        let slot = Arc::clone(&self.slot);
        let binding = Arc::clone(binding);
        let cancel = cancel.clone();
        let send_gate = send_gate.clone();
        self.task = Some(tokio::spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = tokio::time::sleep_until(at.into()) => {}
            }
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    () = send_gate.opened() => {}
                }
                match binding
                    .ask(&cancel, &send_gate, OutputResolveReason::Expiring, 0, None)
                    .await
                {
                    Asked::Outcome(o) => {
                        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(o);
                        return;
                    }
                    Asked::Cancelled => return,
                    Asked::Gated => {}
                }
            }
        }));
    }

    /// The outcome of a refresh that finished since the last call.
    pub(crate) fn take(&self) -> Option<OutputResolveOutcome> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Stops a planned refresh and forgets its outcome.
    pub(crate) fn stop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.take();
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// The addresses of `host:port` a caller with a resolved target may connect to.
///
/// # Errors
///
/// A lookup failure, or "address not allowed" when the guard refuses every address.
pub(crate) async fn allowed_addrs(
    host: &str,
    port: u16,
    guard: AddressGuard,
) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("cannot resolve the host: {e}"))?
        .filter(|a| guard.allows(a.ip()))
        .collect();
    if addrs.is_empty() {
        return Err("address not allowed".to_owned());
    }
    Ok(addrs)
}

/// Whether the host of `url` is an address literal the guard refuses (names are checked by
/// [`GuardedResolver`]).
pub(crate) fn literal_refused(url: &reqwest::Url, guard: AddressGuard) -> bool {
    url.host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|h| h.parse::<IpAddr>().ok())
        .is_some_and(|ip| !guard.allows(ip))
}

/// The DNS resolver of the HTTP client of a resolved target: the addresses the target's
/// guard refuses are left out (a name an answer gave must not lead to a loopback or
/// metadata address).
#[derive(Debug)]
pub(crate) struct GuardedResolver(pub(crate) AddressGuard);

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let guard = self.0;
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| guard.allows(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err("address not allowed".into());
            }
            let addrs: Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_follow_the_attempts() {
        assert_eq!(next_reason(true, None), (OutputResolveReason::Start, None));
        assert_eq!(
            next_reason(false, None),
            (OutputResolveReason::Reconnect, None)
        );
        assert_eq!(
            next_reason(false, Some(403)),
            (OutputResolveReason::Rejected, Some(403))
        );
        assert_eq!(
            next_reason(true, Some(0)),
            (OutputResolveReason::Rejected, None)
        );
    }

    #[test]
    fn refusals_that_mean_new_credentials() {
        assert!(push_rejects(401, b""));
        assert!(push_rejects(403, b""));
        assert!(push_rejects(
            400,
            b"<Error><Code>ExpiredToken</Code><Message>x</Message></Error>"
        ));
        assert!(push_rejects(400, b"<Code>TokenRefreshRequired</Code>"));
        assert!(!push_rejects(400, b"<Code>InvalidArgument</Code>"));
        assert!(!push_rejects(404, b""));
        assert!(!push_rejects(500, b"ExpiredToken"));
    }

    #[test]
    fn the_refresh_runs_shortly_before_expiry() {
        let got = Instant::now();
        // 1 h: 10 % is 6 min, at most 60 s.
        let until = got + Duration::from_secs(3600);
        assert_eq!(refresh_at(got, until), until - Duration::from_secs(60));
        // 5 min: 30 s.
        let until = got + Duration::from_secs(300);
        assert_eq!(refresh_at(got, until), until - Duration::from_secs(30));
        // 20 s: at least 5 s before.
        let until = got + Duration::from_secs(20);
        assert_eq!(refresh_at(got, until), until - Duration::from_secs(5));
        // 6 s: never before half of the lifetime.
        let until = got + Duration::from_secs(6);
        assert_eq!(refresh_at(got, until), got + Duration::from_secs(3));
    }

    #[test]
    fn literals_follow_the_guard() {
        let url = |s: &str| reqwest::Url::parse(s).unwrap();
        let strict = AddressGuard::strict();
        assert!(literal_refused(&url("http://127.0.0.1/x"), strict));
        assert!(literal_refused(&url("http://[::1]:8080/x"), strict));
        assert!(literal_refused(&url("http://169.254.169.254/x"), strict));
        assert!(!literal_refused(&url("http://10.0.0.1/x"), strict));
        assert!(!literal_refused(&url("http://push.example.net/x"), strict));
        assert!(!literal_refused(
            &url("http://127.0.0.1/x"),
            AddressGuard::any()
        ));
    }

    #[test]
    fn the_debug_output_of_a_binding_hides_the_path_and_the_query() {
        let binding = PushBinding::new(
            &OutputResolveGate::default(),
            "s",
            "o",
            &OutputResolve {
                hook: "vault".into(),
                params: BTreeMap::new(),
            },
            OutputResolveKind::Rtmp,
            "rtmp://user:pw@live.example.net:1935/app/stream-key-4711?token=abc",
        );
        let shown = format!("{binding:?}");
        assert!(shown.contains("live.example.net:1935/***"), "{shown}");
        for secret in ["stream-key-4711", "token", "pw", "app"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        let bare = PushBinding::new(
            &OutputResolveGate::default(),
            "s",
            "o",
            &OutputResolve {
                hook: "vault".into(),
                params: BTreeMap::new(),
            },
            OutputResolveKind::Srt,
            "srt://203.0.113.9:9000",
        );
        assert!(format!("{bare:?}").contains("203.0.113.9:9000"));
    }

    #[tokio::test]
    async fn the_gate_is_not_asked_while_the_send_gate_is_closed() {
        use gammity_core::gate::{CLOSED, GateCell};
        let gate = OutputResolveGate::default();
        let binding = PushBinding::new(
            &gate,
            "s",
            "o",
            &OutputResolve {
                hook: "vault".into(),
                params: BTreeMap::new(),
            },
            OutputResolveKind::HttpPush,
            "http://a.example.net/x",
        );
        let cell = Arc::new(GateCell::new(|| 0, CLOSED));
        let closed = SendGate::on(cell);
        let cancel = CancellationToken::new();
        assert!(matches!(
            binding
                .ask(&cancel, &closed, OutputResolveReason::Start, 0, None)
                .await,
            Asked::Gated
        ));
        assert!(binding.report().snapshot().is_none());
        assert!(matches!(
            binding
                .ask(
                    &cancel,
                    &SendGate::open(),
                    OutputResolveReason::Start,
                    0,
                    None
                )
                .await,
            Asked::Outcome(OutputResolveOutcome::Configured)
        ));
    }

    // ------------------------------------------------------------------------------------
    // The HTTP push worker with a hook (fake origin, scripted resolver)

    use std::collections::VecDeque;

    use bytes::Bytes;
    use gammity_config::model::HttpPush;
    use gammity_core::mock::wait_until;
    use gammity_core::{
        OutputResolver, ResolveState, ResolvedPushAuth, ResolvedPushTarget, TargetOrigin,
    };

    use crate::push::fake_origin::{FakeOrigin, Reply};
    use crate::push::{PushConfig, PushFile, PushRegistry, PushSource, PushStats, Pusher};

    /// Answers from a list (the last one again when it runs out) and records the reasons.
    #[derive(Default)]
    struct Script {
        answers: Mutex<VecDeque<OutputResolveOutcome>>,
        reasons: Mutex<Vec<OutputResolveReason>>,
    }

    #[async_trait::async_trait]
    impl OutputResolver for Script {
        async fn resolve(&self, request: OutputResolveRequest) -> OutputResolveOutcome {
            self.reasons.lock().unwrap().push(request.reason);
            let mut answers = self.answers.lock().unwrap();
            if answers.len() > 1 {
                answers.pop_front().unwrap()
            } else {
                answers
                    .front()
                    .cloned()
                    .unwrap_or(OutputResolveOutcome::Configured)
            }
        }
    }

    impl Script {
        fn new(answers: Vec<OutputResolveOutcome>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                reasons: Mutex::default(),
            })
        }

        fn reasons(&self) -> Vec<&'static str> {
            self.reasons
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.as_str())
                .collect()
        }
    }

    fn bearer(token: &str, valid: Option<Duration>) -> OutputResolveOutcome {
        target(None, token, valid, true, AddressGuard::any())
    }

    fn target(
        url: Option<String>,
        token: &str,
        valid: Option<Duration>,
        same_host: bool,
        guard: AddressGuard,
    ) -> OutputResolveOutcome {
        OutputResolveOutcome::Resolved(Arc::new(ResolvedPushTarget {
            url,
            key: None,
            streamid: None,
            passphrase: None,
            headers: Vec::new(),
            auth: Some(ResolvedPushAuth::Bearer {
                token: token.to_owned(),
            }),
            valid_until: valid.map(|v| Instant::now() + v),
            origin: TargetOrigin::Fresh,
            guard,
            same_host,
        }))
    }

    #[derive(Debug, Default)]
    struct Files(Mutex<(u64, Vec<PushFile>)>);

    impl Files {
        fn add(&self, name: &str) {
            let mut s = self.0.lock().unwrap();
            s.0 += 1;
            s.1.push(PushFile {
                path: name.to_owned(),
                content_type: "video/mp2t",
                parts: vec![Bytes::from_static(b"data")],
                playlist: false,
            });
        }
    }

    impl PushSource for Files {
        fn push_fingerprint(&self) -> u64 {
            self.0.lock().unwrap().0
        }
        fn push_files(&self) -> Vec<PushFile> {
            self.0.lock().unwrap().1.clone()
        }
    }

    struct Rig {
        pusher: Pusher,
        stats: Arc<PushStats>,
        files: Files,
        _cancel: CancellationToken,
    }

    impl Rig {
        fn start(origin: &FakeOrigin, script: &Arc<Script>) -> Self {
            let p: HttpPush = serde_json::from_value(serde_json::json!({
                "url": format!("{}/live", origin.url()),
                "headers": { "x-configured": "c0nf1gured" },
                "auth": { "type": "bearer", "token": "configured-token" },
                "retries": 0,
                "resolve": { "hook": "vault", "params": { "bucket": "b1" } }
            }))
            .unwrap();
            let mut cfg = PushConfig::from_push(&p).unwrap();
            let stats: Arc<PushStats> = Arc::default();
            let gate = OutputResolveGate::new(Arc::clone(script) as Arc<dyn OutputResolver>);
            cfg.bind(&gate, "s1", "o1", OutputResolveKind::Hls, &stats);
            let cancel = CancellationToken::new();
            let pusher = Pusher::start(
                &cfg,
                &PushRegistry::default(),
                "s1",
                "o1",
                Arc::clone(&stats),
                cancel.clone(),
                SendGate::open(),
            )
            .unwrap();
            Self {
                pusher,
                stats,
                files: Files::default(),
                _cancel: cancel,
            }
        }

        fn add(&mut self, name: &str) {
            self.files.add(name);
            self.pusher.sync(&self.files);
        }
    }

    fn auths(origin: &FakeOrigin) -> Vec<String> {
        origin
            .seen()
            .iter()
            .map(|s| s.header("authorization").unwrap_or("-").to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_refused_upload_asks_once_and_is_tried_again_with_the_new_answer() {
        let origin = FakeOrigin::with_script(|seen, _| {
            Reply::status(if seen.header("authorization") == Some("Bearer t2") {
                200
            } else {
                403
            })
        })
        .await;
        let script = Script::new(vec![bearer("t1", None), bearer("t2", None)]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(
            wait_until(Duration::from_secs(5), || rig.stats.snapshot().uploaded
                == 1)
            .await
        );
        assert_eq!(script.reasons(), ["start", "rejected"]);
        assert_eq!(auths(&origin), ["Bearer t1", "Bearer t2"]);
        // The configured header goes along to the configured host.
        assert!(
            origin
                .seen()
                .iter()
                .all(|s| s.header("x-configured").is_some())
        );
        let status = rig.stats.snapshot();
        assert_eq!(status.failed, 0);
        assert_eq!(status.resolve.unwrap().state, ResolveState::Fresh);
        // The next upload needs no hook.
        rig.add("2.ts");
        assert!(
            wait_until(Duration::from_secs(5), || rig.stats.snapshot().uploaded
                == 2)
            .await
        );
        assert_eq!(script.reasons().len(), 2);
    }

    #[tokio::test]
    async fn a_plain_400_is_no_refusal() {
        let origin = FakeOrigin::with_script(|seen, _| {
            if seen.header("authorization") == Some("Bearer t2") {
                Reply::status(200)
            } else {
                Reply::status(400)
            }
        })
        .await;
        // The fake origin answers without a body: a plain 400 is no refusal.
        let script = Script::new(vec![bearer("t1", None), bearer("t2", None)]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(wait_until(Duration::from_secs(5), || rig.stats.snapshot().failed == 1).await);
        assert_eq!(script.reasons(), ["start"]);
        assert!(push_rejects(400, b"<Code>ExpiredToken</Code>"));
    }

    #[tokio::test]
    async fn the_expiring_refresh_is_swapped_in_between_two_uploads() {
        let origin = FakeOrigin::start().await;
        let script = Script::new(vec![
            bearer("t1", Some(Duration::from_secs(12))),
            bearer("t2", Some(Duration::from_secs(3600))),
        ]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(
            wait_until(Duration::from_secs(5), || rig.stats.snapshot().uploaded
                == 1)
            .await
        );
        // 12 s of life: the refresh runs 5 s before the end.
        assert!(
            wait_until(Duration::from_secs(10), || script.reasons().len() == 2).await,
            "{:?}",
            script.reasons()
        );
        assert_eq!(script.reasons(), ["start", "expiring"]);
        rig.add("2.ts");
        assert!(
            wait_until(Duration::from_secs(5), || rig.stats.snapshot().uploaded
                == 2)
            .await
        );
        assert_eq!(auths(&origin), ["Bearer t1", "Bearer t2"]);
        assert_eq!(rig.stats.snapshot().failed, 0);
    }

    #[tokio::test]
    async fn another_host_gets_no_configured_credentials() {
        let origin = FakeOrigin::start().await;
        // Listed in `allowed_hosts` (the resolver decided): the answer's own token only.
        let url = format!("{}/elsewhere", origin.url());
        let script = Script::new(vec![target(
            Some(url),
            "own",
            None,
            false,
            AddressGuard::any(),
        )]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(
            wait_until(Duration::from_secs(5), || rig.stats.snapshot().uploaded
                == 1)
            .await
        );
        let seen = origin.seen();
        assert_eq!(seen[0].path(), "/elsewhere/1.ts");
        assert_eq!(seen[0].header("authorization"), Some("Bearer own"));
        assert_eq!(seen[0].header("x-configured"), None);
    }

    #[tokio::test]
    async fn a_refused_address_gets_no_request() {
        let origin = FakeOrigin::start().await;
        let url = format!("{}/x", origin.url());
        let script = Script::new(vec![target(
            Some(url),
            "own",
            None,
            false,
            AddressGuard::strict(),
        )]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(wait_until(Duration::from_secs(5), || rig.stats.snapshot().failed == 1).await);
        assert!(origin.seen().is_empty());
        let status = rig.stats.snapshot();
        assert!(
            status
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("not allowed")),
            "{status:?}"
        );
    }

    #[tokio::test]
    async fn no_destination_fails_the_upload_and_shows_in_the_status() {
        let origin = FakeOrigin::start().await;
        let script = Script::new(vec![OutputResolveOutcome::Unavailable {
            reason: "hook `vault` refused (404)".into(),
        }]);
        let mut rig = Rig::start(&origin, &script);
        rig.add("1.ts");
        assert!(wait_until(Duration::from_secs(5), || rig.stats.snapshot().failed == 1).await);
        // Within the pause the hook is not asked again.
        rig.add("2.ts");
        assert!(wait_until(Duration::from_secs(5), || rig.stats.snapshot().failed == 2).await);
        assert_eq!(script.reasons(), ["start"]);
        assert!(origin.seen().is_empty());
        let status = rig.stats.snapshot();
        let resolve = status.resolve.unwrap();
        assert_eq!(resolve.state, ResolveState::Failed);
        assert_eq!(resolve.hook, "vault");
        assert!(status.last_error.unwrap().contains("refused (404)"));
    }
}
