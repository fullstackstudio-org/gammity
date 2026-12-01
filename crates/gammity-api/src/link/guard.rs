//! The middleware in front of `/link/v1/` (AD-72 point 2 and 3).
//!
//! [`guard`], in this order: without `link.peers` the protocol does not exist (404, no
//! signature work at all); then the shared peer transport ([`PeerEndpoint::guard_with`]) with
//! the keys of the enabled peers, where the peer's `allow` list is part of the admission: an
//! unknown peer, a disabled one, a bad signature and an address that is not allowed all get
//! the same `401` after the same work. The precise reason only goes to the local log (rate
//! limited, with the configured peer id or `unknown`, never the claimed text), to
//! `gammity_link_refusals_total{reason}` and to the `link_peer_refused` event (at most one per
//! peer and minute).
//!
//! [`limit`] runs behind it, for verified requests: a token bucket per peer on every route
//! except the TS (whose concurrency `max_streams` bounds), answered with a signed `429`.
//! Other cluster nodes are not limited (they hold the cluster secret, and a node pulls the
//! descriptors of every stream it relays at once).
//!
//! Nothing else is accepted here: no session cookie, no API token, no play token, no cluster
//! signature; and a link signature means nothing on any other route.
//!
//! **Cluster nodes** (task 15.4) sign with the link keys of the cluster secret and are
//! answered by the cluster endpoint of [`LinkPublisher`], on listeners with the `cluster`
//! role only: on a listener with only the `cluster` role every sender goes there (a
//! `link.peers` id is unknown to it), on one with both roles a node id goes there and every
//! other id to the link endpoint, and on a listener with only the `link` role a node id is
//! refused like an unknown peer. A node gets nothing extra on a public `link` listener.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use gammity_core::{StreamEvent, StreamEventKind, StreamId};

use super::{LinkListener, LinkPublisher, grants, not_found};
use crate::ApiState;
use crate::peer::auth::{NODE_HEADER, Refusal, now_ms};
use crate::peer::{PeerSender, refuse};

/// Tokens of a peer's bucket (requests in a burst) on the small routes.
const BUCKET: f64 = 40.0;
/// Tokens added per second.
const REFILL_PER_S: f64 = 20.0;
/// A refused peer is reported (log and event) at most this often.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// Most report keys remembered.
const REPORT_CAPACITY: usize = 1024;

/// What the admission decided about the claimed sender, for the local reason.
const ADMIT_OK: u8 = 0;
const ADMIT_UNKNOWN: u8 = 1;
const ADMIT_ADDRESS: u8 = 2;

/// A token bucket per verified peer.
#[derive(Debug, Default)]
pub(crate) struct RateLimiter {
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl RateLimiter {
    /// Takes a token of `peer`; false when its bucket is empty.
    pub(crate) fn take(&self, peer: &str, now: Instant) -> bool {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let (tokens, at) = buckets.entry(peer.to_owned()).or_insert((BUCKET, now));
        let elapsed = now.saturating_duration_since(*at).as_secs_f64();
        *tokens = (*tokens + elapsed * REFILL_PER_S).min(BUCKET);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Forgets the buckets of peers that are no longer configured.
    pub(crate) fn retain(&self, peers: &HashSet<&str>) {
        self.buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|p, _| peers.contains(p.as_str()));
    }
}

/// At most one report per key and [`REPORT_EVERY`], bounded in memory.
#[derive(Debug, Default)]
pub(crate) struct EventLimiter {
    seen: Mutex<HashMap<String, Instant>>,
}

impl EventLimiter {
    pub(crate) fn should_report(&self, key: &str, now: Instant) -> bool {
        let mut map = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = map.get_mut(key) {
            if now.saturating_duration_since(*t) < REPORT_EVERY {
                return false;
            }
            *t = now;
            return true;
        }
        if map.len() >= REPORT_CAPACITY {
            map.retain(|_, t| now.saturating_duration_since(*t) < REPORT_EVERY);
            if map.len() >= REPORT_CAPACITY {
                return false;
            }
        }
        map.insert(key.to_owned(), now);
        true
    }
}

/// The client address of `request` after `http.trusted_proxies`.
pub(crate) fn client_ip(
    request: &Request,
    trusted: &[gammity_config::model::Cidr],
) -> Option<IpAddr> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    crate::play::forwarded_client(peer, request.headers(), trusted).map(|a| a.ip().to_canonical())
}

/// The local name of a refusal.
fn reason_of(refusal: Refusal, admitted: u8) -> &'static str {
    match refusal {
        Refusal::Missing => "malformed",
        Refusal::Stale => "stale",
        Refusal::Replay => "replay",
        Refusal::Busy => "busy",
        Refusal::Unauthorized => match admitted {
            ADMIT_UNKNOWN => "unknown_peer",
            ADMIT_ADDRESS => "address",
            _ => "bad_signature",
        },
    }
}

impl LinkPublisher {
    /// Counts a refusal, and logs and publishes it (rate limited per peer). `claimed` is
    /// untrusted text: only a configured peer id is ever repeated.
    pub(crate) fn refused(&self, claimed: &str, reason: &'static str, ip: Option<IpAddr>) {
        self.count_refusal(reason);
        if reason == "busy" || reason == "rate_limited" || reason == "max_streams" {
            return;
        }
        let config = self.inner.store.config();
        let peer =
            grants::peer(&config, claimed).map_or_else(|| "unknown".to_owned(), |p| p.id.clone());
        if !self.inner.events.should_report(&peer, Instant::now()) {
            return;
        }
        let address = ip.map_or_else(|| "unknown".to_owned(), |a| a.to_string());
        tracing::warn!(peer = %peer, %address, reason, "refused a link request");
        self.inner.runtime.events().send(StreamEvent {
            stream: StreamId::new(""),
            kind: StreamEventKind::LinkPeerRefused,
            input: Some(peer),
            from: None,
            reason: format!("{reason} from {address}"),
            at_ms: now_ms(),
            switch: None,
        });
    }
}

/// The middleware of `/link/v1/` (see the module documentation).
pub(crate) async fn guard(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let link = api.link().clone();
    let listener = request
        .extensions()
        .get::<LinkListener>()
        .copied()
        .unwrap_or(LinkListener::LINK);
    let claimed = request
        .headers()
        .get(NODE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    // The other nodes of the cluster, on a listener with the `cluster` role.
    if listener.cluster
        && let Some(cluster) = link.cluster_link()
        && (!listener.link || cluster.ring.is_node(&claimed))
    {
        let trusted = api.config().config().http.trusted_proxies.clone();
        let ip = client_ip(&request, &trusted);
        let admitted = AtomicU8::new(ADMIT_OK);
        let admit = |sender: &str| {
            let ok = cluster.ring.is_node(sender);
            if !ok {
                admitted.store(ADMIT_UNKNOWN, Ordering::Relaxed);
            }
            ok
        };
        let on_refusal = |_claimed: &str, refusal: Refusal| {
            link.refused(
                &claimed,
                reason_of(refusal, admitted.load(Ordering::Relaxed)),
                ip,
            );
        };
        return cluster
            .endpoint
            .guard_with(request, next, &admit, &on_refusal)
            .await;
    }
    if !listener.link {
        // A `cluster` listener of a server outside a cluster: nothing to answer.
        return not_found();
    }
    let Some((config, endpoint)) = link.endpoint() else {
        return not_found();
    };
    let ip = client_ip(&request, &config.http.trusted_proxies);
    let admitted = AtomicU8::new(ADMIT_OK);
    let admit = |sender: &str| {
        // A cluster node is never a peer of a `link` listener (validation keeps the ids
        // apart; this holds whatever the config says).
        if config
            .cluster
            .as_ref()
            .is_some_and(|c| crate::cluster::link_keys::is_other_node(c, sender))
        {
            admitted.store(ADMIT_UNKNOWN, Ordering::Relaxed);
            return false;
        }
        let Some(peer) = config.link.peer(sender).filter(|p| p.enabled) else {
            admitted.store(ADMIT_UNKNOWN, Ordering::Relaxed);
            return false;
        };
        if !link.inner.ring.state.load().keys.contains_key(sender) {
            admitted.store(ADMIT_UNKNOWN, Ordering::Relaxed);
            return false;
        }
        let allowed =
            peer.allow.is_empty() || ip.is_some_and(|ip| peer.allow.iter().any(|c| c.contains(ip)));
        if !allowed {
            admitted.store(ADMIT_ADDRESS, Ordering::Relaxed);
        }
        allowed
    };
    let on_refusal = |_claimed: &str, refusal: Refusal| {
        link.refused(
            &claimed,
            reason_of(refusal, admitted.load(Ordering::Relaxed)),
            ip,
        );
    };
    endpoint
        .guard_with(request, next, &admit, &on_refusal)
        .await
}

/// The rate limit of verified requests (every route except the TS and catch-up).
pub(crate) async fn limit(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let is_ts = path.ends_with("/ts") || (path.contains("/streams/") && path.contains("/dvr/"));
    if !is_ts && let Some(PeerSender(peer)) = request.extensions().get::<PeerSender>().cloned() {
        let link = api.link();
        let node = request
            .extensions()
            .get::<LinkListener>()
            .is_some_and(|l| l.cluster)
            && link.cluster_link().is_some_and(|c| c.ring.is_node(&peer));
        if !node && !link.inner.limiter.take(&peer, Instant::now()) {
            link.refused(&peer, "rate_limited", None);
            let mut r = refuse(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "too many requests, slow down",
            );
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            return r;
        }
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_allows_a_burst_then_refills() {
        let limiter = RateLimiter::default();
        let t0 = Instant::now();
        let mut allowed = 0;
        for _ in 0..100 {
            if limiter.take("edge", t0) {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 40);
        assert!(!limiter.take("edge", t0));
        assert!(limiter.take("other", t0), "per peer");
        assert!(
            limiter.take("edge", t0 + Duration::from_millis(100)),
            "refilled"
        );
        limiter.retain(&HashSet::from(["other"]));
        assert!(limiter.take("edge", t0), "a forgotten peer starts full");
    }

    #[test]
    fn reports_are_rate_limited_and_bounded() {
        let events = EventLimiter::default();
        let t0 = Instant::now();
        assert!(events.should_report("edge", t0));
        assert!(!events.should_report("edge", t0 + Duration::from_secs(59)));
        assert!(events.should_report("edge", t0 + Duration::from_secs(61)));
        for i in 0..5000 {
            events.should_report(&format!("k{i}"), t0);
        }
        assert!(events.seen.lock().unwrap().len() <= REPORT_CAPACITY);
    }

    #[test]
    fn refusals_get_their_local_names() {
        assert_eq!(
            reason_of(Refusal::Unauthorized, ADMIT_UNKNOWN),
            "unknown_peer"
        );
        assert_eq!(reason_of(Refusal::Unauthorized, ADMIT_ADDRESS), "address");
        assert_eq!(reason_of(Refusal::Unauthorized, ADMIT_OK), "bad_signature");
        assert_eq!(reason_of(Refusal::Replay, ADMIT_OK), "replay");
        assert_eq!(reason_of(Refusal::Stale, ADMIT_OK), "stale");
        assert_eq!(reason_of(Refusal::Missing, ADMIT_OK), "malformed");
    }
}
