//! The balancer (task 15.9, AD-52): nodes with the `balancer` role answer any play path under
//! `/lb/` (`/lb/hls/ch1/index.m3u8?token=...`, `/lb/play/ch1`, `/lb/dvr/ch1/...`,
//! `/lb/live/u/p/1.ts`) with a `302` to the same path and query on the `play_url` of the
//! delivery node chosen for the viewer.
//!
//! **Stream**: [`extract`] reads the stream id from the path for every play path family
//! (HLS, DASH, HTTP-TS, radio, DVR, Xtream live and timeshift, WHEP, embed), with the default
//! path layouts. An Xtream stream id is a number the balancer cannot map to a stream, so those
//! requests are balanced over every delivery node.
//!
//! **Candidates** ([`ClusterService::balancer_candidates`]) are the nodes with the `deliver`
//! role that run the stream or can derive it (its catalogue lists it), are `up` and below
//! `cluster.balancer.max_load` of their scarcest resource. Two fallbacks keep a request
//! working when none is: nodes that are `up` but over the mark, then `draining` ones; a node
//! that is `down`, `suspect`, `unauthorized` or `incompatible` is never chosen. Only a node
//! with a `play_url` is a redirect target (this node itself is served locally).
//!
//! **Choice** ([`choose`], pure): among the candidates of the best tier, DVR requests keep the
//! nodes whose archive covers the requested time (the range tables, the hook of AD-54 is
//! [`ClusterService::dvr_holders`]), then the nodes of the zone of the client's network
//! (`cluster.balancer.zones`), then a weighted rendezvous hash decides: every node scores
//! `-ln(h) / weight` for a hash `h` of client address, stream and node id, and the lowest score
//! wins. The weight is the node's size (its declared or probed outgoing bandwidth, else its
//! viewer session capacity, else equal) times its headroom below the mark. A client that asks
//! again lands on the same node as long as the weights do not change much, and the shares of
//! the nodes follow their weights.
//!
//! Everything reads the in-memory cluster view: O(nodes) per request, no I/O. The target comes
//! only from a configured `play_url`; the rest of the location is the request's own path (which
//! must be a known play path) and query, so nothing of the request can name another host.

use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};

use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::{BalancerSettings, ClusterRole};
use serde::Serialize;

use super::{ClusterService, dvr_ranges, resolver};
use crate::ApiState;
use crate::dto::{
    ClusterBalancer, ClusterBalancerDecision, ClusterBalancerNode, ClusterBalancerSample, NodeState,
};

/// The path prefix of the balancer.
pub const PREFIX: &str = "/lb";

/// Decisions kept for `GET /cluster/balancer`.
const SAMPLE: usize = 32;

/// The lowest headroom a node is weighted with (so a node over the mark still has a weight in
/// the fallback tier).
const MIN_HEADROOM: f64 = 0.01;

/// Longest id of a stream.
const MAX_STREAM_ID: usize = 64;

/// The family of a play path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// `/hls/{id}/...`
    Hls,
    /// `/dash/{id}/...`
    Dash,
    /// `/play/{id}` (HTTP-TS).
    HttpTs,
    /// `/radio/{id}`.
    Radio,
    /// `/dvr/{stream}/<file>` and its Flussonic alias.
    Dvr,
    /// `/live/{user}/{pass}/{id}.ts`, `.m3u8` and the like, and `/{user}/{pass}/{id}`.
    XtreamLive,
    /// `/timeshift/{user}/{pass}/{minutes}/{time}/{id}.ts`.
    XtreamTimeshift,
    /// `{base}/{id}/whep`.
    Whep,
    /// `/embed/{id}` and `/{id}/embed.html`.
    Embed,
}

impl Family {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hls => "hls",
            Self::Dash => "dash",
            Self::HttpTs => "http_ts",
            Self::Radio => "radio",
            Self::Dvr => "dvr",
            Self::XtreamLive => "xtream_live",
            Self::XtreamTimeshift => "xtream_timeshift",
            Self::Whep => "whep",
            Self::Embed => "embed",
        }
    }
}

/// What a play path is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// The family of the path.
    pub family: Family,
    /// The stream, when the path names one the cluster knows by id (an Xtream number is not).
    pub stream: Option<String>,
    /// What the rendezvous hash is made of besides the client: the stream id, or the Xtream
    /// number.
    pub key: String,
    /// For archive requests, the time asked for in Unix milliseconds.
    pub window: Option<(i64, i64)>,
}

fn id_ok(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_lowercase() || b.is_ascii_digit())
        && id.len() <= MAX_STREAM_ID
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The stream id of a path segment that may carry an extension (`cam.ts`, `cam.m3u8`).
fn stem(segment: &str) -> &str {
    segment.split_once('.').map_or(segment, |(s, _)| s)
}

fn plain(family: Family, id: &str) -> Option<Extracted> {
    id_ok(id).then(|| Extracted {
        family,
        stream: Some(id.to_owned()),
        key: id.to_owned(),
        window: None,
    })
}

/// An Xtream stream token: a number is not a stream id the balancer can look up; a token that
/// is an id is.
fn xtream(family: Family, token: &str) -> Option<Extracted> {
    let token = stem(token);
    if !token.is_empty() && token.len() <= 20 && token.bytes().all(|b| b.is_ascii_digit()) {
        return Some(Extracted {
            family,
            stream: None,
            key: format!("xtream:{token}"),
            window: None,
        });
    }
    plain(family, token)
}

/// The stream and family of the play path `path` (the part after `/lb`, starting with `/`).
/// `flussonic` is `settings.dvr.flussonic_urls`; `now_ms` is the Unix time for the relative
/// archive forms. `None` when the path is no play path.
#[must_use]
pub fn extract(path: &str, flussonic: bool, now_ms: i64) -> Option<Extracted> {
    let rest = path.strip_prefix('/')?;
    let segments: Vec<&str> = rest.split('/').collect();
    match segments.as_slice() {
        ["hls", id, ..] => return plain(Family::Hls, id),
        ["dash", id, ..] => return plain(Family::Dash, id),
        ["play", id] => return plain(Family::HttpTs, stem(id)),
        ["radio", id] => return plain(Family::Radio, stem(id)),
        ["embed", id] => return plain(Family::Embed, id),
        ["dvr", ..] => return dvr(path, false, now_ms),
        ["live", _user, _pass, token, ..] => return xtream(Family::XtreamLive, token),
        ["timeshift", _user, _pass, _minutes, _time, token] => {
            return xtream(Family::XtreamTimeshift, token);
        }
        _ => {}
    }
    match segments.as_slice() {
        [.., id, "whep"] => return plain(Family::Whep, id),
        [id, "embed.html"] => return plain(Family::Embed, id),
        [_user, _pass, token] if token.bytes().all(|b| b.is_ascii_digit()) => {
            return xtream(Family::XtreamLive, token);
        }
        _ => {}
    }
    if flussonic {
        dvr(path, true, now_ms)
    } else {
        None
    }
}

fn dvr(path: &str, flussonic: bool, now_ms: i64) -> Option<Extracted> {
    let (stream, window) = crate::play::dvr::locate(path, flussonic, now_ms)?;
    Some(Extracted {
        family: Family::Dvr,
        stream: Some(stream.to_owned()),
        key: stream.to_owned(),
        window,
    })
}

/// What the balancer knows of one node of the cluster for one request.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// Node id.
    pub id: String,
    /// `play_url`, the base of the redirect.
    pub play_url: Option<String>,
    /// `zone`.
    pub zone: Option<String>,
    /// Whether the node has the `deliver` role.
    pub deliver: bool,
    /// The node's state (this node is `up`, or `draining` while it drains).
    pub state: NodeState,
    /// Used share of its scarcest resource.
    pub load: f64,
    /// Declared or probed outgoing bandwidth, Mbit/s.
    pub mbps_out: Option<f64>,
    /// Declared or probed viewer session capacity.
    pub sessions: Option<f64>,
    /// This node itself (answered locally, needs no `play_url`).
    pub is_self: bool,
    /// Whether the node runs the stream or can derive it; `None` when the request names no
    /// stream the balancer can look up.
    pub has_stream: Option<bool>,
    /// Whether the node's archive covers the requested time; `None` for a request without one.
    pub holds_range: Option<bool>,
}

/// Why a node is not a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    /// It does not have the `deliver` role.
    NotDeliver,
    /// It is `down`, `suspect`, `unauthorized` or `incompatible`.
    Unavailable,
    /// Its catalogue does not list the stream (or lists it in error).
    NoStream,
    /// It has no `play_url` and is not this node.
    NoPlayUrl,
}

impl Exclusion {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotDeliver => "not_deliver",
            Self::Unavailable => "unavailable",
            Self::NoStream => "no_stream",
            Self::NoPlayUrl => "no_play_url",
        }
    }
}

impl Candidate {
    /// Why the node can never be chosen for this request, when so.
    #[must_use]
    pub fn exclusion(&self) -> Option<Exclusion> {
        if !self.deliver {
            Some(Exclusion::NotDeliver)
        } else if !matches!(self.state, NodeState::Up | NodeState::Draining) {
            Some(Exclusion::Unavailable)
        } else if self.has_stream == Some(false) {
            Some(Exclusion::NoStream)
        } else if !self.is_self && self.play_url.is_none() {
            Some(Exclusion::NoPlayUrl)
        } else {
            None
        }
    }

    /// The tier of an eligible node: 0 `up` below the mark, 1 `up` over it, 2 `draining`.
    fn tier(&self, max_load: f64) -> u8 {
        match (self.state, self.load < max_load) {
            (NodeState::Draining, _) => 2,
            (_, true) => 0,
            (_, false) => 1,
        }
    }
}

/// Why a node was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The weighted choice among the nodes with room.
    Weighted,
    /// Narrowed to the zone of the client's network.
    Zone,
    /// Narrowed to the nodes whose archive covers the requested time.
    DvrRange,
    /// Every node was over the mark; this one was `up`.
    Overloaded,
    /// Every other node was over the mark or gone; this one was draining.
    Draining,
    /// No node could be chosen.
    NoCandidate,
}

impl Reason {
    /// The name in the API and in the metric label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Weighted => "weighted",
            Self::Zone => "zone",
            Self::DvrRange => "dvr_range",
            Self::Overloaded => "overloaded",
            Self::Draining => "draining",
            Self::NoCandidate => "no_candidate",
        }
    }
}

/// The choice for one request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    /// The index of the chosen node in the candidates.
    pub index: usize,
    /// Why.
    pub reason: Reason,
}

/// The zone of the client's network: the first `cluster.balancer.zones` entry that holds it.
#[must_use]
pub fn client_zone(settings: &BalancerSettings, client: Option<IpAddr>) -> Option<&str> {
    let ip = client?.to_canonical();
    settings
        .zones
        .iter()
        .find(|z| z.cidr.contains(ip))
        .map(|z| z.zone.as_str())
}

/// The sizes of the candidates: outgoing bandwidth when every eligible node has one, else
/// viewer session capacity when every one has it, else every node counts the same (mixing the
/// two units would let a node that reports bandwidth outweigh one that reports sessions).
fn sizes(cands: &[Candidate], eligible: &[usize]) -> Vec<f64> {
    let all = |f: fn(&Candidate) -> Option<f64>| {
        eligible
            .iter()
            .all(|&i| f(&cands[i]).is_some_and(|v| v > 0.0))
    };
    let pick: Option<fn(&Candidate) -> Option<f64>> = if all(|c| c.mbps_out) {
        Some(|c| c.mbps_out)
    } else if all(|c| c.sessions) {
        Some(|c| c.sessions)
    } else {
        None
    };
    cands
        .iter()
        .map(|c| pick.and_then(|f| f(c)).unwrap_or(1.0))
        .collect()
}

/// The weight of candidate `i`: its size times its headroom below the mark.
fn weight(c: &Candidate, size: f64, max_load: f64) -> f64 {
    size * (max_load - c.load).max(MIN_HEADROOM)
}

/// The weights of all candidates for display (0 for a node that is excluded), in the order of
/// `cands`.
#[must_use]
pub fn weights(cands: &[Candidate], settings: &BalancerSettings) -> Vec<f64> {
    let eligible: Vec<usize> = (0..cands.len())
        .filter(|&i| cands[i].exclusion().is_none())
        .collect();
    let size = sizes(cands, &eligible);
    cands
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if eligible.contains(&i) {
                weight(c, size[i], settings.max_load)
            } else {
                0.0
            }
        })
        .collect()
}

/// FNV-1a over `parts` followed by the finaliser of splitmix64: stable across builds and
/// platforms (stickiness must not depend on the compiler), and well mixed in every bit.
fn hash64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        // A separator no id contains, so ("ab", "c") and ("a", "bc") differ.
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// The score of a node for a client and key: lowest wins, and the chance of winning is
/// proportional to `weight`.
fn score(client: &[u8], key: &str, node: &str, weight: f64) -> f64 {
    let h = hash64(&[client, key.as_bytes(), node.as_bytes()]);
    // (0, 1]: never 0, so the logarithm is finite.
    #[allow(clippy::cast_precision_loss)]
    let u = ((h >> 11) as f64 + 1.0) / 9_007_199_254_740_992.0;
    -u.ln() / weight
}

/// Chooses the node for a request (pure, O(nodes)). `key` is what identifies the stream in the
/// hash (see [`Extracted::key`]). `None` when no node can serve.
#[must_use]
pub fn choose(
    cands: &[Candidate],
    settings: &BalancerSettings,
    client: Option<IpAddr>,
    key: &str,
) -> Option<Choice> {
    let eligible: Vec<usize> = (0..cands.len())
        .filter(|&i| cands[i].exclusion().is_none())
        .collect();
    let tier = eligible
        .iter()
        .map(|&i| cands[i].tier(settings.max_load))
        .min()?;
    let mut pool: Vec<usize> = eligible
        .iter()
        .copied()
        .filter(|&i| cands[i].tier(settings.max_load) == tier)
        .collect();
    let mut reason = match tier {
        0 => Reason::Weighted,
        1 => Reason::Overloaded,
        _ => Reason::Draining,
    };
    // A node whose archive covers the time answers without sending the viewer on again.
    if pool.iter().any(|&i| cands[i].holds_range == Some(true))
        && pool.iter().any(|&i| cands[i].holds_range != Some(true))
    {
        pool.retain(|&i| cands[i].holds_range == Some(true));
        if tier == 0 {
            reason = Reason::DvrRange;
        }
    }
    if let Some(zone) = client_zone(settings, client) {
        let in_zone = |i: usize| cands[i].zone.as_deref() == Some(zone);
        if pool.iter().any(|&i| in_zone(i)) && pool.iter().any(|&i| !in_zone(i)) {
            pool.retain(|&i| in_zone(i));
            if reason == Reason::Weighted {
                reason = Reason::Zone;
            }
        }
    }
    let size = sizes(cands, &eligible);
    let octets = match client.map(|ip| ip.to_canonical()) {
        Some(IpAddr::V4(v4)) => v4.octets().to_vec(),
        Some(IpAddr::V6(v6)) => v6.octets().to_vec(),
        None => Vec::new(),
    };
    pool.iter()
        .map(|&i| {
            let w = weight(&cands[i], size[i], settings.max_load);
            (i, score(&octets, key, &cands[i].id, w))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
        .map(|(index, _)| Choice { index, reason })
}

/// One decision, as kept for the API.
#[derive(Debug, Clone)]
struct Decision {
    at_ms: u64,
    family: Family,
    stream: Option<String>,
    zone: Option<String>,
    node: Option<String>,
    reason: Reason,
}

/// What the balancer counted and the last decisions. Memory is bounded: the sample is a ring,
/// the counters are per node of the config and reason.
#[derive(Debug, Default)]
pub struct Stats {
    inner: Mutex<StatsInner>,
}

#[derive(Debug, Default)]
struct StatsInner {
    counts: BTreeMap<(String, &'static str), u64>,
    sample: VecDeque<Decision>,
}

/// The node label of a request that went nowhere.
pub const NO_NODE: &str = "none";

impl Stats {
    fn record(&self, decision: Decision) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        *inner
            .counts
            .entry((
                decision.node.clone().unwrap_or_else(|| NO_NODE.to_owned()),
                decision.reason.as_str(),
            ))
            .or_default() += 1;
        if inner.sample.len() == SAMPLE {
            inner.sample.pop_front();
        }
        inner.sample.push_back(decision);
    }

    /// The redirects counted per target node and reason.
    #[must_use]
    pub fn counters(&self) -> Vec<(String, &'static str, u64)> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .counts
            .iter()
            .map(|((n, r), c)| (n.clone(), *r, *c))
            .collect()
    }

    fn sample(&self) -> Vec<ClusterBalancerDecision> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sample
            .iter()
            .rev()
            .map(|d| ClusterBalancerDecision {
                at_ms: d.at_ms,
                family: d.family.as_str().to_owned(),
                stream: d.stream.clone(),
                client_zone: d.zone.clone(),
                node: d.node.clone(),
                reason: d.reason.as_str().to_owned(),
            })
            .collect()
    }
}

impl ClusterService {
    /// The facts of every node of the cluster for a request about `stream` (when it names one)
    /// and the time `window` of an archive request, from the view: no I/O, O(nodes).
    #[must_use]
    pub fn balancer_candidates(
        &self,
        stream: Option<&str>,
        window: Option<(i64, i64)>,
        now_ms: i64,
    ) -> Vec<Candidate> {
        let cluster = self.current();
        // The other nodes whose archive covers the time (the hook of AD-54), and this one.
        let wants_range = stream.zip(window);
        let others: Vec<String> = wants_range
            .map(|(s, w)| {
                self.dvr_holders(s, w, now_ms)
                    .into_iter()
                    .map(|h| h.id)
                    .collect()
            })
            .unwrap_or_default();
        let (own_status, own_entry, own_covers) = {
            let local = self
                .inner
                .local
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            let entry =
                stream.map(|s| local.catalogue.entry(s).is_some_and(|e| e.state != "error"));
            let covers = wants_range.map(|(s, (a, b))| {
                let from = u64::try_from(a).unwrap_or(0);
                let to = u64::try_from(b).unwrap_or(0).max(from.saturating_add(1));
                !dvr_ranges::nodes_covering_at(
                    [(self.inner.own_id.as_str(), NodeState::Up, &*local.dvr)],
                    s,
                    from,
                    to,
                    u64::try_from(now_ms).unwrap_or(0),
                )
                .is_empty()
            });
            (std::sync::Arc::clone(&local.status), entry, covers)
        };
        let draining = self.inner.placement.draining();
        self.with_view(|view| {
            cluster
                .nodes
                .iter()
                .map(|n| {
                    let is_self = n.id == self.inner.own_id;
                    let (state, status, has_stream) = if is_self {
                        let state = if draining {
                            NodeState::Draining
                        } else {
                            NodeState::Up
                        };
                        (state, Some(&*own_status), own_entry)
                    } else {
                        let peer = view.peer(&n.id);
                        (
                            peer.map_or(NodeState::Down, |p| p.state),
                            peer.and_then(|p| p.status.as_deref()),
                            stream.map(|s| {
                                peer.and_then(|p| p.catalogue_entry(s))
                                    .is_some_and(|e| e.state != "error")
                            }),
                        )
                    };
                    Candidate {
                        id: n.id.clone(),
                        play_url: n.play_url.clone(),
                        zone: n.zone.clone(),
                        deliver: n.has_role(ClusterRole::Deliver),
                        state,
                        load: status.map_or(0.0, resolver::node_load),
                        mbps_out: status.and_then(|s| s.capacity.mbps_out),
                        sessions: status.and_then(|s| s.capacity.sessions.map(f64::from)),
                        is_self,
                        has_stream,
                        holds_range: if is_self {
                            own_covers
                        } else {
                            wants_range.map(|_| others.contains(&n.id))
                        },
                    }
                })
                .collect()
        })
    }

    /// The balancer's counters and last decisions.
    #[must_use]
    pub fn balancer_stats(&self) -> &Stats {
        &self.inner.balancer
    }

    /// `GET /api/v1/cluster/balancer`: the weights every node would have now (for a request
    /// that names no stream), the settings in effect and the last decisions.
    #[must_use]
    pub fn balancer_overview(&self) -> ClusterBalancer {
        let cluster = self.current();
        let cands = self.balancer_candidates(None, None, 0);
        let w = weights(&cands, &cluster.balancer);
        let eligible: Vec<usize> = (0..cands.len())
            .filter(|&i| cands[i].exclusion().is_none())
            .collect();
        let best = eligible
            .iter()
            .map(|&i| cands[i].tier(cluster.balancer.max_load))
            .min();
        let total: f64 = eligible
            .iter()
            .filter(|&&i| Some(cands[i].tier(cluster.balancer.max_load)) == best)
            .map(|&i| w[i])
            .sum();
        let nodes = cands
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let exclusion = c.exclusion();
                let tier = exclusion
                    .is_none()
                    .then(|| c.tier(cluster.balancer.max_load));
                ClusterBalancerNode {
                    id: c.id.clone(),
                    is_self: c.is_self,
                    zone: c.zone.clone(),
                    state: c.state,
                    load: c.load,
                    weight: w[i],
                    share: if tier == best && total > 0.0 && tier.is_some() {
                        w[i] / total
                    } else {
                        0.0
                    },
                    status: match (exclusion, tier) {
                        (Some(e), _) => e.as_str().to_owned(),
                        (None, Some(0)) => "available".to_owned(),
                        (None, Some(1)) => "overloaded".to_owned(),
                        (None, _) => "draining".to_owned(),
                    },
                }
            })
            .collect();
        let stats = self.balancer_stats();
        ClusterBalancer {
            enabled: cluster
                .own()
                .is_some_and(|n| n.has_role(ClusterRole::Balancer)),
            max_load: cluster.balancer.max_load,
            nodes,
            counters: stats
                .counters()
                .into_iter()
                .map(|(node, reason, count)| ClusterBalancerSample {
                    node,
                    reason: reason.to_owned(),
                    count,
                })
                .collect(),
            decisions: stats.sample(),
        }
    }
}

/// What the router does with a `/lb/` request.
#[derive(Debug)]
pub enum Answer {
    /// Answer with this.
    Respond(Response),
    /// Serve the play path on this node: the request with `/lb` removed. With `fallback` the
    /// node was chosen only because no other could serve, and a path it cannot serve is a
    /// `503`.
    Local {
        /// The rewritten request target.
        uri: Uri,
        /// Whether a `404` of the local play router is a `503`.
        fallback: bool,
    },
}

fn text(status: StatusCode, message: &'static str) -> Response {
    let mut r = (status, format!("{message}\n")).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The `503` of a request that nothing can serve.
#[must_use]
pub fn unavailable() -> Response {
    let mut r = text(
        StatusCode::SERVICE_UNAVAILABLE,
        "no delivery node can serve this stream right now",
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

/// The location of a redirect: `play_url` (a configured base), the path after `/lb` and the
/// query. `None` when the result is not a valid header value.
#[must_use]
pub fn location(play_url: &str, rest: &str, query: Option<&str>) -> Option<HeaderValue> {
    let mut out = String::from(play_url.trim_end_matches('/'));
    out.push_str(rest);
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        out.push('?');
        out.push_str(q);
    }
    HeaderValue::from_str(&out).ok()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Answers a request for `/lb/...`: a redirect to the chosen delivery node, a request to serve
/// here, or an error. `client` is the viewer's address (behind trusted proxies). No I/O.
#[must_use]
pub fn answer(api: &ApiState, method: &Method, uri: &Uri, client: Option<IpAddr>) -> Answer {
    let Some(cluster) = api.cluster() else {
        return Answer::Respond(text(StatusCode::NOT_FOUND, "this node is no balancer"));
    };
    let config = api.config().config();
    let current = cluster.current();
    if !current
        .own()
        .is_some_and(|n| n.has_role(ClusterRole::Balancer))
    {
        return Answer::Respond(text(StatusCode::NOT_FOUND, "this node is no balancer"));
    }
    // WHEP is a POST: a 307 keeps the method and the body, a 302 would turn it into a GET.
    let status = match *method {
        Method::GET | Method::HEAD => StatusCode::FOUND,
        Method::POST => StatusCode::TEMPORARY_REDIRECT,
        _ => return Answer::Respond(text(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")),
    };
    let Some(rest) = uri
        .path()
        .strip_prefix(PREFIX)
        .filter(|r| r.starts_with('/'))
    else {
        return Answer::Respond(text(StatusCode::NOT_FOUND, "no such play path"));
    };
    let now = now_ms();
    let Some(found) = extract(rest, config.settings.dvr.flussonic_urls, now) else {
        return Answer::Respond(text(StatusCode::NOT_FOUND, "no such play path"));
    };
    let cands = cluster.balancer_candidates(found.stream.as_deref(), found.window, now);
    let choice = choose(&cands, &current.balancer, client, &found.key);
    let zone = client_zone(&current.balancer, client).map(str::to_owned);
    let stats = cluster.balancer_stats();
    let record = |node: Option<&Candidate>, reason: Reason| {
        stats.record(Decision {
            at_ms: u64::try_from(now).unwrap_or(0),
            family: found.family,
            stream: found.stream.clone(),
            zone: zone.clone(),
            node: node.map(|c| c.id.clone()),
            reason,
        });
    };
    let local = |fallback: bool| {
        let target = match uri.query() {
            Some(q) if !q.is_empty() => format!("{rest}?{q}"),
            _ => rest.to_owned(),
        };
        match target.parse::<Uri>() {
            Ok(uri) => Answer::Local { uri, fallback },
            Err(_) => Answer::Respond(text(StatusCode::BAD_REQUEST, "bad request target")),
        }
    };
    let Some(choice) = choice else {
        record(None, Reason::NoCandidate);
        return local(true);
    };
    let node = &cands[choice.index];
    record(Some(node), choice.reason);
    if node.is_self {
        return local(false);
    }
    let Some(target) = node
        .play_url
        .as_deref()
        .and_then(|u| location(u, rest, uri.query()))
    else {
        // A play_url that cannot be a header value: the validation refuses these, so this is
        // only a config that changed under us.
        return local(true);
    };
    let mut r = status.into_response();
    let h = r.headers_mut();
    h.insert(header::LOCATION, target);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Answer::Respond(r)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_config::model::{BalancerZone, Cidr};

    const NOW: i64 = 1_796_040_600_000;

    type Seen = (Family, Option<String>, Option<(i64, i64)>);

    fn ex(path: &str) -> Option<Seen> {
        extract(path, true, NOW).map(|e| (e.family, e.stream, e.window))
    }

    #[test]
    fn every_play_path_family_names_its_stream() {
        let s = |f: Family, id: &str| Some((f, Some(id.to_owned()), None));
        assert_eq!(ex("/hls/ch1/index.m3u8"), s(Family::Hls, "ch1"));
        assert_eq!(ex("/hls/ch1/17.ts"), s(Family::Hls, "ch1"));
        assert_eq!(ex("/hls/ch1"), s(Family::Hls, "ch1"));
        assert_eq!(ex("/dash/ch1/manifest.mpd"), s(Family::Dash, "ch1"));
        assert_eq!(ex("/play/ch1"), s(Family::HttpTs, "ch1"));
        assert_eq!(ex("/play/ch1.ts"), s(Family::HttpTs, "ch1"));
        assert_eq!(ex("/radio/fm-1"), s(Family::Radio, "fm-1"));
        assert_eq!(ex("/embed/ch1"), s(Family::Embed, "ch1"));
        assert_eq!(ex("/ch1/embed.html"), s(Family::Embed, "ch1"));
        assert_eq!(ex("/webrtc/ch1/whep"), s(Family::Whep, "ch1"));
        assert_eq!(ex("/ch1/whep"), s(Family::Whep, "ch1"));
        // Xtream with a stream name: that stream; with a number: no stream to look up.
        assert_eq!(ex("/live/user/pw/ch1.m3u8"), s(Family::XtreamLive, "ch1"));
        assert_eq!(
            ex("/live/user/pw/7.ts"),
            Some((Family::XtreamLive, None, None))
        );
        assert_eq!(
            ex("/live/user/pw/7/seg1.ts"),
            Some((Family::XtreamLive, None, None))
        );
        assert_eq!(ex("/user/pw/7"), Some((Family::XtreamLive, None, None)));
        assert_eq!(
            ex("/timeshift/user/pw/60/2026-11-30:20-00/7.ts"),
            Some((Family::XtreamTimeshift, None, None))
        );
        assert_eq!(
            extract("/live/user/pw/7.ts", true, NOW).unwrap().key,
            "xtream:7"
        );
    }

    #[test]
    fn archive_paths_carry_the_time_they_ask_for() {
        let e = extract("/dvr/ch1/index-1796040000-60.m3u8", true, NOW).unwrap();
        assert_eq!(e.family, Family::Dvr);
        assert_eq!(e.stream.as_deref(), Some("ch1"));
        assert_eq!(e.window, Some((1_796_040_000_000, 1_796_040_060_000)));
        let rel = extract("/dvr/ch1/timeshift_rel-300.m3u8", true, NOW).unwrap();
        assert_eq!(rel.window, Some((NOW - 300_000, NOW - 299_999)));
        // A file that names no time prefers nothing.
        let status = extract("/dvr/ch1/recording_status.json", true, NOW).unwrap();
        assert_eq!(status.window, None);
        // The Flussonic layout, only when it is on.
        let alias = extract("/ch1/index-1796040000-60.m3u8", true, NOW).unwrap();
        assert_eq!(
            (alias.family, alias.stream.as_deref()),
            (Family::Dvr, Some("ch1"))
        );
        assert!(extract("/ch1/index-1796040000-60.m3u8", false, NOW).is_none());
    }

    #[test]
    fn what_is_no_play_path_is_refused() {
        for bad in [
            "",
            "/",
            "/hls",
            "/hls/",
            "/hls/Ch1/x",
            "/hls/../x",
            "/play/ch1/extra",
            "//evil.example/x",
            "/dvr/ch1/nonsense",
            "/dvr/ch1",
            "/api/v1/config",
            "/random/thing",
            "/a/b/c",
        ] {
            assert!(extract(bad, true, NOW).is_none(), "{bad}");
        }
    }

    fn node(id: &str, load: f64) -> Candidate {
        Candidate {
            id: id.to_owned(),
            play_url: Some(format!("https://{id}.example")),
            zone: None,
            deliver: true,
            state: NodeState::Up,
            load,
            mbps_out: Some(1000.0),
            sessions: None,
            is_self: false,
            has_stream: Some(true),
            holds_range: None,
        }
    }

    fn client(i: u32) -> IpAddr {
        IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + i))
    }

    fn chosen(cands: &[Candidate], settings: &BalancerSettings, i: u32) -> Option<String> {
        choose(cands, settings, Some(client(i)), "ch1").map(|c| cands[c.index].id.clone())
    }

    #[test]
    fn a_hundred_thousand_clients_spread_by_the_weights() {
        let settings = BalancerSettings::default();
        // Weights follow size x headroom: 1000 x 0.75, 2000 x 0.55, 1000 x 0.35.
        let mut cands = vec![node("a", 0.1), node("b", 0.3), node("c", 0.5)];
        cands[1].mbps_out = Some(2000.0);
        let w = weights(&cands, &settings);
        let total: f64 = w.iter().sum();
        let mut counts = BTreeMap::<String, f64>::new();
        for i in 0..100_000 {
            *counts
                .entry(chosen(&cands, &settings, i).unwrap())
                .or_default() += 1.0;
        }
        for (i, c) in cands.iter().enumerate() {
            let expected = w[i] / total;
            let got = counts[&c.id] / 100_000.0;
            assert!(
                (got - expected).abs() / expected < 0.10,
                "{}: {got:.4} against {expected:.4}",
                c.id
            );
        }
    }

    #[test]
    fn a_client_lands_on_the_same_node_again_and_only_moves_when_its_node_goes() {
        let settings = BalancerSettings::default();
        let cands = vec![
            node("a", 0.2),
            node("b", 0.2),
            node("c", 0.2),
            node("d", 0.2),
        ];
        let first: Vec<_> = (0..2000).map(|i| chosen(&cands, &settings, i)).collect();
        let again: Vec<_> = (0..2000).map(|i| chosen(&cands, &settings, i)).collect();
        assert_eq!(first, again, "the same client and stream, the same node");
        // Another stream may land elsewhere: the hash includes it.
        let other: Vec<_> = (0..2000)
            .map(|i| {
                choose(&cands, &settings, Some(client(i)), "ch2").map(|c| cands[c.index].id.clone())
            })
            .collect();
        assert_ne!(first, other);
        // A node that goes away moves only its own clients.
        let mut less = cands.clone();
        less[2].state = NodeState::Down;
        for (i, before) in first.iter().enumerate() {
            let now = chosen(&less, &settings, u32::try_from(i).unwrap());
            if before.as_deref() != Some("c") {
                assert_eq!(&now, before, "client {i} moved without cause");
            } else {
                assert_ne!(now.as_deref(), Some("c"));
            }
        }
        // Small changes of load keep nearly everybody where they are.
        let mut busier = cands;
        busier[0].load = 0.25;
        let moved = (0..2000)
            .filter(|&i| chosen(&busier, &settings, i) != first[i as usize])
            .count();
        assert!(moved < 200, "{moved} of 2000 moved");
    }

    #[test]
    fn a_node_that_is_down_draining_or_over_the_mark_is_left_alone_while_another_exists() {
        let settings = BalancerSettings::default();
        let mut cands = vec![
            node("a", 0.2),
            node("b", 0.2),
            node("c", 0.2),
            node("d", 0.2),
        ];
        cands[0].state = NodeState::Down;
        cands[1].state = NodeState::Draining;
        cands[2].load = 0.9;
        for i in 0..2000 {
            let c = choose(&cands, &settings, Some(client(i)), "ch1").unwrap();
            assert_eq!(cands[c.index].id, "d");
            assert_eq!(c.reason, Reason::Weighted);
        }
        // Only an overloaded node left among the up ones: it still serves (reason says so),
        // before a draining one.
        cands[3].state = NodeState::Suspect;
        let c = choose(&cands, &settings, Some(client(1)), "ch1").unwrap();
        assert_eq!(
            (cands[c.index].id.as_str(), c.reason),
            ("c", Reason::Overloaded)
        );
        // Then the draining one; nothing at all is no choice.
        cands[2].state = NodeState::Unauthorized;
        let c = choose(&cands, &settings, Some(client(1)), "ch1").unwrap();
        assert_eq!(
            (cands[c.index].id.as_str(), c.reason),
            ("b", Reason::Draining)
        );
        cands[1].state = NodeState::Incompatible;
        assert!(choose(&cands, &settings, Some(client(1)), "ch1").is_none());
    }

    #[test]
    fn a_node_without_the_stream_the_role_or_a_play_url_is_never_chosen() {
        let settings = BalancerSettings::default();
        let mut cands = vec![
            node("a", 0.1),
            node("b", 0.1),
            node("c", 0.1),
            node("d", 0.1),
        ];
        cands[0].has_stream = Some(false);
        cands[1].deliver = false;
        cands[2].play_url = None;
        for i in 0..500 {
            assert_eq!(chosen(&cands, &settings, i).as_deref(), Some("d"));
        }
        assert_eq!(cands[0].exclusion(), Some(Exclusion::NoStream));
        assert_eq!(cands[1].exclusion(), Some(Exclusion::NotDeliver));
        assert_eq!(cands[2].exclusion(), Some(Exclusion::NoPlayUrl));
        // This node needs no play_url: it answers itself.
        cands[2].is_self = true;
        assert_eq!(cands[2].exclusion(), None);
        // A request that names no stream (an Xtream number) looks at every delivery node.
        cands[0].has_stream = None;
        assert_eq!(cands[0].exclusion(), None);
    }

    #[test]
    fn clients_prefer_the_zone_of_their_network_while_a_node_there_has_room() {
        let settings = BalancerSettings {
            zones: vec![
                BalancerZone {
                    cidr: "10.0.0.0/16".parse::<Cidr>().unwrap(),
                    zone: "west".to_owned(),
                },
                BalancerZone {
                    cidr: "10.1.0.0/16".parse::<Cidr>().unwrap(),
                    zone: "east".to_owned(),
                },
            ],
            ..BalancerSettings::default()
        };
        let mut cands = vec![node("w1", 0.2), node("w2", 0.2), node("e1", 0.2)];
        cands[0].zone = Some("west".to_owned());
        cands[1].zone = Some("west".to_owned());
        cands[2].zone = Some("east".to_owned());
        let west: IpAddr = "10.0.4.4".parse().unwrap();
        let east: IpAddr = "10.1.9.9".parse().unwrap();
        let elsewhere: IpAddr = "192.0.2.1".parse().unwrap();
        let mut spread = std::collections::BTreeSet::new();
        for i in 0..400u32 {
            let w = IpAddr::from(std::net::Ipv4Addr::from(
                u32::from(std::net::Ipv4Addr::new(10, 0, 0, 0)) + i,
            ));
            let c = choose(&cands, &settings, Some(w), "ch1").unwrap();
            assert!(cands[c.index].zone.as_deref() == Some("west"));
            assert_eq!(c.reason, Reason::Zone);
            spread.insert(cands[c.index].id.clone());
        }
        assert_eq!(spread.len(), 2, "both west nodes share the west clients");
        let c = choose(&cands, &settings, Some(east), "ch1").unwrap();
        assert_eq!(cands[c.index].id, "e1");
        assert!(client_zone(&settings, Some(west)) == Some("west"));
        assert_eq!(client_zone(&settings, Some(elsewhere)), None);
        assert_eq!(client_zone(&settings, None), None);
        // The zone has no node with room: the other zone serves.
        cands[2].load = 0.95;
        let c = choose(&cands, &settings, Some(east), "ch1").unwrap();
        assert_ne!(cands[c.index].id, "e1");
        cands[2].load = 0.2;
        cands[2].state = NodeState::Down;
        let c = choose(&cands, &settings, Some(east), "ch1").unwrap();
        assert_eq!(cands[c.index].zone.as_deref(), Some("west"));
    }

    #[test]
    fn an_archive_request_prefers_the_nodes_whose_ranges_cover_it() {
        let settings = BalancerSettings::default();
        let mut cands = vec![node("a", 0.1), node("b", 0.1), node("c", 0.1)];
        cands[1].holds_range = Some(true);
        cands[0].holds_range = Some(false);
        cands[2].holds_range = Some(false);
        for i in 0..500 {
            let c = choose(&cands, &settings, Some(client(i)), "ch1").unwrap();
            assert_eq!(cands[c.index].id, "b");
            assert_eq!(c.reason, Reason::DvrRange);
        }
        // Two holders share the viewers; nobody holding it changes nothing.
        cands[2].holds_range = Some(true);
        let seen: std::collections::BTreeSet<_> = (0..500)
            .filter_map(|i| chosen(&cands, &settings, i))
            .collect();
        assert_eq!(seen.len(), 2);
        assert!(!seen.contains("a"));
        for c in &mut cands {
            c.holds_range = Some(false);
        }
        let seen: std::collections::BTreeSet<_> = (0..500)
            .filter_map(|i| chosen(&cands, &settings, i))
            .collect();
        assert_eq!(seen.len(), 3);
        // A holder over the mark loses to a node with room: that one sends the viewer on.
        cands[0].holds_range = Some(true);
        cands[0].load = 0.95;
        assert_ne!(chosen(&cands, &settings, 1).as_deref(), Some("a"));
    }

    #[test]
    fn sizes_use_one_unit_for_all_nodes() {
        let settings = BalancerSettings::default();
        let mut cands = vec![node("a", 0.0), node("b", 0.0)];
        cands[0].mbps_out = Some(10_000.0);
        cands[1].mbps_out = None;
        cands[1].sessions = Some(5.0);
        // Mixed units: every node counts the same.
        let w = weights(&cands, &settings);
        assert!((w[0] - w[1]).abs() < 1e-9, "{w:?}");
        cands[1].mbps_out = Some(5000.0);
        let w = weights(&cands, &settings);
        assert!((w[0] / w[1] - 2.0).abs() < 1e-9, "{w:?}");
    }

    #[test]
    fn the_location_is_the_play_url_and_the_request_and_nothing_else() {
        let h = |u: &str, r: &str, q: Option<&str>| {
            location(u, r, q).map(|v| v.to_str().unwrap().to_owned())
        };
        assert_eq!(
            h(
                "https://e1.example/",
                "/hls/ch1/index.m3u8",
                Some("token=ab&x=1")
            )
            .as_deref(),
            Some("https://e1.example/hls/ch1/index.m3u8?token=ab&x=1")
        );
        assert_eq!(
            h("http://10.0.0.5:8000/tv", "/play/ch1", None).as_deref(),
            Some("http://10.0.0.5:8000/tv/play/ch1")
        );
        assert_eq!(
            h("https://e1.example", "/play/ch1", Some("")).as_deref(),
            Some("https://e1.example/play/ch1")
        );
        // A path cannot name another host: it is appended to the configured base, and the
        // path must be a play path anyway.
        assert_eq!(
            h("https://e1.example", "//evil.example/x", None).as_deref(),
            Some("https://e1.example//evil.example/x")
        );
        assert!(extract("//evil.example/x", true, NOW).is_none());
        assert!(location("https://e1.example", "/play/a\nb", None).is_none());
    }

    #[test]
    fn the_sample_is_a_ring_and_the_counters_count_per_node_and_reason() {
        let stats = Stats::default();
        for i in 0..(SAMPLE + 8) {
            stats.record(Decision {
                at_ms: u64::try_from(i).unwrap(),
                family: Family::Hls,
                stream: Some("ch1".to_owned()),
                zone: None,
                node: Some(if i % 2 == 0 { "a" } else { "b" }.to_owned()),
                reason: Reason::Weighted,
            });
        }
        stats.record(Decision {
            at_ms: 99,
            family: Family::Dvr,
            stream: None,
            zone: None,
            node: None,
            reason: Reason::NoCandidate,
        });
        let sample = stats.sample();
        assert_eq!(sample.len(), SAMPLE);
        assert_eq!(sample[0].at_ms, 99, "newest first");
        let counters = stats.counters();
        assert!(counters.contains(&("a".to_owned(), "weighted", 20)));
        assert!(counters.contains(&("b".to_owned(), "weighted", 20)));
        assert!(counters.contains(&(NO_NODE.to_owned(), "no_candidate", 1)));
    }
}
