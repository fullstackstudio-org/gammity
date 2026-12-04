//! The built-in stream access policy (`auth.play`, `streams[].play`, `outputs[].play`).
//!
//! Access is the IP allow list, a `static` backend and an `http` backend. The checks run in
//! this order and the first refusal wins:
//!
//! 1. `allow`: when the list is not empty the client address must match one of its entries
//!    (an address, a network or a range). Without an address the client is refused;
//! 2. `require` (HTTP protocols, RTMP and RTSP players): `none` admits, `user` needs a
//!    logged-in dashboard user or an API token (session cookie or `Authorization: Bearer`) of
//!    any role. It is not enforced for SRT callers and SRT and RTMP publishers (no login
//!    there), and an RTMP or RTSP player can never satisfy `user`;
//! 3. the `backend` (an entry of `auth.backends`, see [`super::backend`]) must admit the
//!    client as well. Its answer supplies the session's user (else the user of step 2), the
//!    `max_duration` and, with `recheck_s`, periodic re-checks of the running session.
//!
//! XMLTV exports (protocol `epg`, the stream is the fixed name `epg`, the output the export
//! id) use `auth.play` as it is.
//!
//! The most specific policy wins as a whole: output, then stream, then `auth.play`. For the
//! archive (output id `dvr`) the output step is `streams[].dvr.play`. For SRT, RIST and RTMP
//! publishers (protocols `srt_publish`, `rist_publish` and `rtmp_publish`, where the request's
//! output is the input id) the policy is the input's `publish`, else `auth.publish`; the
//! stream's `play` never applies to publishers.
//!
//! Every refusal is logged ([`super::refusal`]).

use std::sync::Arc;

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::{Config, Input, Output, PlayPolicy, PlayRequire};
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::{SessionRegistry, WeakSessionRegistry};

use super::backend::{BackendSet, Detail};
use super::refusal::{RefusalLog, Source};

/// The output id of the archive of a stream: catch-up and timeshift requests are decided for
/// it, with `streams[].dvr.play` as the most specific policy.
pub const DVR_OUTPUT: &str = "dvr";

/// The stream access policy, reading the current config on every decision (so a reload
/// applies to the next client and to the next re-check).
#[derive(Debug, Clone)]
pub struct PolicyDecider {
    config: ConfigStore,
    backends: Arc<BackendSet>,
    refusals: Arc<RefusalLog>,
    /// The live sessions (a `signed` backend counts a viewer's sessions in them). Weak: the
    /// registry holds this decider through its gate.
    sessions: WeakSessionRegistry,
}

impl PolicyDecider {
    /// A decider over the config in `config`.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self {
            config,
            backends: Arc::new(BackendSet::default()),
            refusals: Arc::new(RefusalLog::default()),
            sessions: WeakSessionRegistry::default(),
        }
    }

    /// The decider with the live sessions of `sessions`: the per-viewer limit of `signed`
    /// backends (`on_limit: "refuse"`) and HLS/DASH clients continuing their session need
    /// them.
    #[must_use]
    pub fn with_sessions(mut self, sessions: &SessionRegistry) -> Self {
        self.sessions = sessions.downgrade();
        self
    }

    /// The access backends of the current config (for tests and diagnostics).
    #[must_use]
    pub fn backend(&self, id: &str) -> Option<Arc<super::backend::Backend>> {
        self.backends.get(&self.config.config(), id)
    }
}

#[async_trait]
impl AccessDecider for PolicyDecider {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        let config = self.config.effective();
        // The policy is that of the lowered entity: a part of an inline stream carries a copy
        // of its parent's policy and the outputs that are routed to it.
        let policy = request_policy(&config, request);
        // Everything else sees the parent stream (AD-75: "access checks, tokens and session
        // limits are those of the parent output"): a static backend's stream list, the
        // `stream` field sent to an HTTP backend (and its cache key) and the refusal log
        // name the stream the operator configured, never `<parent>~<part>`.
        let parent_request = parent_request(request);
        let request = parent_request.as_ref().unwrap_or(request);
        let (answer, source) = self.decide_inner(&config, policy, request).await;
        if !answer.allow && !request.listing {
            self.refusals.log(request, &answer, &source);
        }
        answer
    }
}

impl PolicyDecider {
    async fn decide_inner(
        &self,
        config: &Arc<Config>,
        policy: &PlayPolicy,
        request: &AccessRequest,
    ) -> (Decision, Source) {
        let (decision, step) = decide_policy(policy, request);
        let policy_source = || Source::policy(step);
        let Some(id) = policy.backend.as_deref() else {
            return (decision, policy_source());
        };
        if !decision.allow {
            return (decision, policy_source());
        }
        let Some(backend) = self.backends.get(config, id) else {
            // Validation refuses unknown ids; fail closed if one slips through.
            tracing::warn!(stream = %request.stream, backend = id, "access backend not defined; refusing the client");
            let mut detail = Detail::new("broken", id);
            detail.status = Some("error".to_owned());
            return (
                Decision::forbidden("access backend not available"),
                Source::backend(detail),
            );
        };
        let sessions = self.sessions.upgrade();
        let (mut answer, detail) = backend.decide_with(request, sessions.as_ref()).await;
        if answer.allow {
            answer.user = answer.user.or(decision.user);
            answer.recheck = backend.recheck();
        }
        (answer, Source::backend(detail))
    }
}

/// `request` for the parent stream when it names an internal part of an inline stream
/// (`npo1~sd` -> `npo1`), else `None`. Internal ids are exact without the inline map
/// ([`gammity_config::inline::split_part`]).
#[must_use]
pub fn parent_request(request: &AccessRequest) -> Option<AccessRequest> {
    let (parent, _) = gammity_config::inline::split_part(request.stream.as_str())?;
    let mut mapped = request.clone();
    mapped.stream = gammity_core::StreamId::new(parent);
    Some(mapped)
}

/// The policy that applies to `request`: [`effective_policy`] for play clients,
/// [`publish_policy`] for SRT, RIST and RTMP publishers.
#[must_use]
pub fn request_policy<'a>(config: &'a Config, request: &AccessRequest) -> &'a PlayPolicy {
    if request.protocol.is_publish() {
        publish_policy(config, request.stream.as_str(), request.output.as_str())
    } else if request.protocol == AccessProtocol::Epg {
        // An export is not a stream: the global play policy applies.
        &config.auth.play
    } else {
        effective_policy(config, request.stream.as_str(), request.output.as_str())
    }
}

/// The policy for senders publishing to input `input` of `stream`.
#[must_use]
pub fn publish_policy<'a>(config: &'a Config, stream: &str, input: &str) -> &'a PlayPolicy {
    config
        .stream(stream)
        .and_then(|s| {
            s.inputs.iter().find_map(|i| match i {
                Input::Srt(srt) if srt.id == input => srt.publish.as_ref(),
                Input::Rist(rist) if rist.id == input => rist.publish.as_ref(),
                Input::Rtmp(rtmp) if rtmp.id == input => rtmp.publish.as_ref(),
                _ => None,
            })
        })
        .unwrap_or(&config.auth.publish)
}

/// The policy that applies to `output` of `stream`.
#[must_use]
pub fn effective_policy<'a>(config: &'a Config, stream: &str, output: &str) -> &'a PlayPolicy {
    let Some(s) = config.stream(stream) else {
        return &config.auth.play;
    };
    // The archive (output id `dvr`, AD-19): `streams[].dvr.play`, else the normal precedence.
    if output == DVR_OUTPUT
        && let Some(play) = s.dvr.as_ref().and_then(|d| d.play.as_ref())
    {
        return play;
    }
    let from_output = s.outputs.iter().find_map(|o| match o {
        Output::HttpTs(h) if h.id == output => h.play.as_ref(),
        Output::Srt(r) if r.id == output => r.play.as_ref(),
        Output::Rtmp(r) if r.id == output => r.play.as_ref(),
        Output::Rtsp(r) if r.id == output => r.play.as_ref(),
        Output::WebRtc(r) if r.id == output => r.play.as_ref(),
        _ => None,
    });
    from_output.or(s.play.as_ref()).unwrap_or(&config.auth.play)
}

/// The decision of the policy itself (the allow list and `require`) for `request`, without
/// the backend.
#[must_use]
pub fn decide_with(policy: &PlayPolicy, request: &AccessRequest) -> Decision {
    decide_policy(policy, request).0
}

/// [`decide_with`] and the step that decided: `allow_list`, `require_user` or `policy` (the
/// client passed, or `require` did not apply).
fn decide_policy(policy: &PlayPolicy, request: &AccessRequest) -> (Decision, &'static str) {
    if !policy.allow.is_empty() {
        let Some(ip) = request.ip.map(|ip| ip.to_canonical()) else {
            return (Decision::forbidden("client address unknown"), "allow_list");
        };
        if !policy.allow.iter().any(|rule| rule.contains(ip)) {
            return (Decision::forbidden("address not allowed"), "allow_list");
        }
    }
    if !request.protocol.is_http()
        && !matches!(
            request.protocol,
            AccessProtocol::Rtmp | AccessProtocol::Rtsp
        )
    {
        // SRT callers and SRT and RTMP publishers: `require` does not apply (no cookie); the
        // backend may decide.
        return (Decision::allow(None), "policy");
    }
    match policy.require {
        PlayRequire::None => (Decision::allow(request.user.clone()), "policy"),
        PlayRequire::User => match &request.user {
            Some(user) => (Decision::allow(Some(user.clone())), "policy"),
            None => (Decision::unauthorized("login required"), "require_user"),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use gammity_core::access::{AccessProtocol, DenyKind};
    use gammity_core::{OutputId, StreamId};

    use super::*;

    fn policy(json: &str) -> PlayPolicy {
        serde_json::from_str(json).unwrap()
    }

    fn request(ip: &str, protocol: AccessProtocol) -> AccessRequest {
        let mut r = AccessRequest::new(StreamId::new("s1"), OutputId::new("http"), protocol);
        r.ip = Some(ip.parse().unwrap());
        r
    }

    #[test]
    fn the_allow_list_takes_addresses_networks_and_ranges() {
        let p = policy(
            r#"{ "allow": ["10.0.0.0/8", "192.0.2.7", "198.51.100.10-198.51.100.20",
                           "2001:db8::/32", "2001:db9::1-2001:db9::ff"] }"#,
        );
        let allowed = |ip: &str| decide_with(&p, &request(ip, AccessProtocol::HttpTs)).allow;
        for ip in [
            "10.1.2.3",
            "192.0.2.7",
            "198.51.100.10",
            "198.51.100.15",
            "198.51.100.20",
            "2001:db8:1::1",
            "2001:db9::80",
            // IPv4-mapped addresses match IPv4 entries.
            "::ffff:10.1.2.3",
            "::ffff:198.51.100.12",
        ] {
            assert!(allowed(ip), "{ip} must pass");
        }
        for ip in [
            "192.0.2.8",
            "198.51.100.9",
            "198.51.100.21",
            "2001:dba::1",
            "2001:db9::100",
            "203.0.113.1",
        ] {
            assert!(!allowed(ip), "{ip} must be refused");
        }
        let d = decide_with(&p, &request("203.0.113.1", AccessProtocol::HttpTs));
        assert_eq!(d.deny, DenyKind::Forbidden);
        assert_eq!(d.reason.as_deref(), Some("address not allowed"));
        // The list applies to SRT as well, and a client without an address is refused.
        assert!(!decide_with(&p, &request("203.0.113.1", AccessProtocol::Srt)).allow);
        assert!(decide_with(&p, &request("10.1.2.3", AccessProtocol::Srt)).allow);
        let mut nameless = request("10.1.2.3", AccessProtocol::HttpTs);
        nameless.ip = None;
        assert!(!decide_with(&p, &nameless).allow);
        // An empty list admits everybody.
        assert!(decide_with(&PlayPolicy::default(), &nameless).allow);
    }

    #[test]
    fn require_user() {
        let p = policy(r#"{ "require": "user" }"#);
        let d = decide_with(&p, &request("192.0.2.1", AccessProtocol::HttpTs));
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Unauthorized);
        let mut r = request("192.0.2.1", AccessProtocol::HttpTs);
        r.user = Some("ann".into());
        let d = decide_with(&p, &r);
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        // SRT: `require` is not enforced (the allow list and the backend decide).
        assert!(decide_with(&p, &request("192.0.2.1", AccessProtocol::Srt)).allow);
        // There is no login over RTMP or RTSP.
        assert!(!decide_with(&p, &request("192.0.2.1", AccessProtocol::Rtmp)).allow);
        assert!(!decide_with(&p, &request("192.0.2.1", AccessProtocol::Rtsp)).allow);
    }

    #[test]
    fn rtsp_players_use_the_policy_of_the_output() {
        let config: Config = gammity_config::parse_str(
            r#"{ "version": 1,
                "rtsp": { "listeners": [{ "bind": "127.0.0.1:18554" }] },
                "streams": [
                  { "id": "s1", "inputs": [], "outputs": [
                      { "type": "rtsp", "id": "r", "play": { "allow": ["10.0.0.0/8"] } } ] } ] }"#,
        )
        .unwrap();
        let mut inside = request("10.1.1.1", AccessProtocol::Rtsp);
        inside.output = OutputId::new("r");
        let mut outside = request("192.0.2.1", AccessProtocol::Rtsp);
        outside.output = OutputId::new("r");
        assert_eq!(request_policy(&config, &inside).allow.len(), 1);
        assert!(decide_with(request_policy(&config, &inside), &inside).allow);
        assert!(!decide_with(request_policy(&config, &outside), &outside).allow);
    }

    #[test]
    fn rtmp_players_use_the_policy_of_the_output() {
        let config: Config = gammity_config::parse_str(
            r#"{ "version": 1,
                "rtmp": { "listeners": [{ "bind": "127.0.0.1:19350" }] },
                "streams": [
                  { "id": "s1", "inputs": [], "outputs": [
                      { "type": "rtmp", "id": "http", "mode": "listener",
                        "play": { "allow": ["10.0.0.0/8"] } } ] } ] }"#,
        )
        .unwrap();
        let inside = request("10.1.1.1", AccessProtocol::Rtmp);
        let outside = request("192.0.2.1", AccessProtocol::Rtmp);
        // The policy of the output, not the global one, applies.
        assert_eq!(request_policy(&config, &inside).allow.len(), 1);
        assert!(decide_with(request_policy(&config, &inside), &inside).allow);
        assert!(!decide_with(request_policy(&config, &outside), &outside).allow);
    }

    #[test]
    fn rtmp_publishers_use_the_input_policy_and_the_allow_list() {
        let config: Config = gammity_config::parse_str(
            r#"{ "version": 1,
                "auth": { "publish": { "allow": ["10.0.0.0/8"] }, "play": { "require": "user" } },
                "rtmp": { "listeners": [{ "bind": "127.0.0.1:19350" }] },
                "streams": [
                  { "id": "a", "inputs": [
                      { "type": "rtmp", "id": "own", "mode": "listener",
                        "publish": { "allow": ["192.0.2.0/24"] } },
                      { "type": "rtmp", "id": "dflt", "mode": "listener", "name": "b" } ] } ] }"#,
        )
        .unwrap();
        let mut r = AccessRequest::new(
            StreamId::new("a"),
            OutputId::new("own"),
            AccessProtocol::RtmpPublish,
        );
        assert_eq!(request_policy(&config, &r).allow.len(), 1);
        assert_eq!(
            request_policy(&config, &r).allow[0].to_string(),
            "192.0.2.0/24"
        );
        r.output = OutputId::new("dflt");
        assert_eq!(
            request_policy(&config, &r).allow[0].to_string(),
            "10.0.0.0/8"
        );
        // `require` of a play policy never applies to publishers.
        r.ip = Some("10.1.1.1".parse().unwrap());
        let user = policy(r#"{ "require": "user" }"#);
        assert!(decide_with(&user, &r).allow);
        r.ip = Some("192.0.2.9".parse().unwrap());
        assert!(!decide_with(request_policy(&config, &r), &r).allow);
    }

    #[test]
    fn most_specific_policy_wins() {
        let config: Config = gammity_config::parse_str(
            r#"{ "version": 1,
                "auth": { "play": { "require": "user" } },
                "streams": [
                  { "id": "a", "inputs": [{ "type": "udp", "id": "i", "address": "239.0.0.1", "port": 1234 }],
                    "play": { "allow": ["10.0.0.0/8"] },
                    "outputs": [
                      { "type": "http_ts", "id": "open", "play": { "require": "none" } },
                      { "type": "http_ts", "id": "plain", "path": "/x" } ] } ] }"#,
        )
        .unwrap();
        assert_eq!(
            effective_policy(&config, "a", "open").require,
            PlayRequire::None
        );
        assert!(effective_policy(&config, "a", "open").allow.is_empty());
        assert_eq!(effective_policy(&config, "a", "plain").allow.len(), 1);
        assert_eq!(
            effective_policy(&config, "zz", "x").require,
            PlayRequire::User
        );
    }
}
