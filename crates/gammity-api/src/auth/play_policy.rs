//! The built-in stream access policy (`auth.play`, `streams[].play`, `outputs[].play`).
//!
//! Order of checks: the client address against `deny` (always wins) and `allow` (when not
//! empty), then `require`:
//!
//! - `none`: admitted.
//! - `token`: a signed token in the URL, in the `token_format` of the policy (see
//!   [`super::token_format`]). The default, `gammity`, is `?token=<hex>&expires=<unix
//!   seconds>` where `token = hex(HMAC-SHA256(token_secret, "<stream>|<expires>"))`, or with
//!   `token_bind_ip` `"<stream>|<expires>|<client ip>"`. The stream id (not the URL path) is
//!   signed, so one token covers every URL of the stream. Create tokens with
//!   `gammity token sign`.
//! - `user`: a logged-in dashboard user or an API token (session cookie or
//!   `Authorization: Bearer`), of any role.
//!
//! `require` is enforced for HTTP protocols (HTTP-TS, HLS, DASH) only; SRT callers and SRT and
//! RTMP publishers are checked by the address lists and the backend.
//!
//! Before all of that, a token listed in `auth.token_deny` (revoked) is refused by every
//! policy. After it, a refused HTTP client is redirected to the policy's `promo` when it has
//! one.
//!
//! Then, when the policy names a `backend` (an entry of `auth.backends`), that backend must
//! admit the client as well (see [`super::backend`]). Precedence, first refusal wins:
//!
//! 1. `deny` (always wins), then `allow`;
//! 2. `require` (HTTP protocols);
//! 3. the backend. Its answer supplies the session's user (else the user of step 2), the
//!    `max_duration` and, with `recheck_s`, periodic re-checks of the running session.
//!
//! XMLTV exports (protocol `epg`, the stream is the fixed name `epg`, the output the export
//! id) use `auth.play` as it is: address lists, `require` and the backend. A signed token is
//! made for the stream name `epg` and so opens every export.
//!
//! The most specific policy wins as a whole: output, then stream, then `auth.play`. For SRT
//! and RTMP publishers (protocols `srt_publish` and `rtmp_publish`, where the request's output
//! is the input id) the policy is the input's `publish`, else `auth.publish`; the stream's
//! `play` never applies to publishers.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::{Config, Input, Output, PlayPolicy, PlayRequire, Promo, Stream};
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};

use super::backend::BackendSet;
use super::crypto::{ct_eq, hex, hmac_sha256};
use super::token_format;

/// The stream access policy, reading the current config on every decision (so a reload
/// applies to the next client and to the next re-check).
#[derive(Debug, Clone)]
pub struct PolicyDecider {
    config: ConfigStore,
    backends: Arc<BackendSet>,
}

impl PolicyDecider {
    /// A decider over the config in `config`.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self {
            config,
            backends: Arc::new(BackendSet::default()),
        }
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
        let config = self.config.config();
        let policy = request_policy(&config, request);
        let mut answer = self.decide_inner(&config, policy, request).await;
        if !answer.allow {
            answer.redirect = promo_location(&config, policy, request);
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
    ) -> Decision {
        if token_revoked(config, policy, request) {
            tracing::debug!(stream = %request.stream, client = ?request.ip, "revoked token refused");
            return Decision::forbidden("token revoked");
        }
        let decision = decide_with(policy, request, now_unix());
        let Some(id) = policy.backend.as_deref() else {
            return decision;
        };
        if !decision.allow {
            return decision;
        }
        let Some(backend) = self.backends.get(config, id) else {
            // Validation refuses unknown ids; fail closed if one slips through.
            tracing::warn!(stream = %request.stream, backend = id, "access backend not defined; refusing the client");
            return Decision::forbidden("access backend not available");
        };
        let packages: &[String] = config
            .stream(request.stream.as_str())
            .map_or(&[], |s: &Stream| s.packages.as_slice());
        let mut answer = backend.decide(request, packages).await;
        if answer.allow {
            answer.user = answer.user.or(decision.user);
            answer.recheck = backend.recheck();
        }
        answer
    }
}

/// Whether the token the client presented is on `auth.token_deny`.
fn token_revoked(config: &Config, policy: &PlayPolicy, request: &AccessRequest) -> bool {
    if config.auth.token_deny.is_empty() {
        return false;
    }
    let decode = |t: &str| {
        if request.protocol.has_query() {
            super::backend::percent_decode(t)
        } else {
            t.to_owned()
        }
    };
    // The token of the policy's format, plus the plain `token` parameter (or SRT `s=`),
    // which is what static and middleware backends look at.
    let candidates = [
        token_format::presented(policy.token_format, request).map(decode),
        request
            .token
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(decode),
    ];
    config.auth.token_deny.iter().any(|denied| {
        let Ok(denied) = denied.resolve() else {
            return false;
        };
        candidates
            .iter()
            .flatten()
            .any(|t| ct_eq(denied.as_bytes(), t.as_bytes()))
    })
}

/// Where a refused client goes instead of getting a 401/403: the `promo` of the policy for
/// HTTP-TS, HLS and DASH clients, never for the promo stream itself (no redirect loop).
fn promo_location(config: &Config, policy: &PlayPolicy, request: &AccessRequest) -> Option<String> {
    if !matches!(
        request.protocol,
        AccessProtocol::HttpTs | AccessProtocol::Hls | AccessProtocol::Dash
    ) || request.recheck
    {
        return None;
    }
    let Promo { stream, url } = policy.promo.as_ref()?;
    if let Some(url) = url {
        return Some(url.clone());
    }
    let target = config.stream(stream.as_deref()?)?;
    if target.id == request.stream.as_str() {
        return None;
    }
    target.outputs.iter().find_map(|o| match o {
        Output::HttpTs(h) if h.enabled => Some(
            h.path
                .clone()
                .unwrap_or_else(|| format!("/play/{}", target.id)),
        ),
        _ => None,
    })
}

/// The policy that applies to `request`: [`effective_policy`] for play clients,
/// [`publish_policy`] for SRT and RTMP publishers.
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
    let from_output = s.outputs.iter().find_map(|o| match o {
        Output::HttpTs(h) if h.id == output => h.play.as_ref(),
        Output::Srt(r) if r.id == output => r.play.as_ref(),
        _ => None,
    });
    from_output.or(s.play.as_ref()).unwrap_or(&config.auth.play)
}

/// The decision of `policy` for `request` at `now` (Unix seconds).
#[must_use]
pub fn decide_with(policy: &PlayPolicy, request: &AccessRequest, now: u64) -> Decision {
    if !policy.allow.is_empty() || !policy.deny.is_empty() {
        let Some(ip) = request.ip.map(|ip| ip.to_canonical()) else {
            return Decision::forbidden("client address unknown");
        };
        if policy.deny.iter().any(|c| c.contains(ip)) {
            return Decision::forbidden("address not allowed");
        }
        if !policy.allow.is_empty() && !policy.allow.iter().any(|c| c.contains(ip)) {
            return Decision::forbidden("address not allowed");
        }
    }
    if !request.protocol.is_http() {
        // SRT and RTMP publishers: `require` does not apply (no cookie, no signed URL); the
        // backend may decide.
        return Decision::allow(None);
    }
    match policy.require {
        PlayRequire::None => Decision::allow(request.user.clone()),
        PlayRequire::User => match &request.user {
            Some(user) => Decision::allow(Some(user.clone())),
            None => Decision::unauthorized("login required"),
        },
        PlayRequire::Token => match check_token(policy, request, now) {
            Ok(()) => Decision::allow(request.user.clone()),
            Err(reason) => Decision::unauthorized(reason),
        },
    }
}

fn check_token(policy: &PlayPolicy, request: &AccessRequest, now: u64) -> Result<(), &'static str> {
    let Some(secret) = policy.token_secret.as_ref() else {
        return Err("token check not configured");
    };
    let Ok(secret) = secret.resolve() else {
        tracing::warn!(stream = %request.stream, "play token secret cannot be resolved; refusing clients");
        return Err("token check not configured");
    };
    token_format::check(
        policy.token_format,
        secret.as_bytes(),
        policy.token_bind_ip,
        request,
        now,
    )
}

/// The token for `stream` valid until `expires` (Unix seconds), optionally bound to `ip`.
#[must_use]
pub fn sign_play_token(secret: &[u8], stream: &str, expires: u64, ip: Option<IpAddr>) -> String {
    let message = match ip {
        Some(ip) => format!("{stream}|{expires}|{}", ip.to_canonical()),
        None => format!("{stream}|{expires}"),
    };
    hex(&hmac_sha256(secret, message.as_bytes()))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use gammity_config::Secret;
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

    fn with_token(mut r: AccessRequest, token: &str, expires: u64) -> AccessRequest {
        r.token = Some(token.to_owned());
        r.query = vec![
            ("token".into(), token.to_owned()),
            ("expires".into(), expires.to_string()),
        ];
        r
    }

    #[test]
    fn cidr_allow_and_deny() {
        let p = policy(r#"{ "allow": ["10.0.0.0/8"], "deny": ["10.6.0.0/16"] }"#);
        assert!(decide_with(&p, &request("10.1.2.3", AccessProtocol::HttpTs), 0).allow);
        assert!(!decide_with(&p, &request("10.6.2.3", AccessProtocol::HttpTs), 0).allow);
        assert!(!decide_with(&p, &request("192.0.2.1", AccessProtocol::HttpTs), 0).allow);
        // IPv4-mapped addresses match IPv4 networks.
        assert!(decide_with(&p, &request("::ffff:10.1.2.3", AccessProtocol::HttpTs), 0).allow);
        // The address lists apply to SRT as well.
        assert!(!decide_with(&p, &request("192.0.2.1", AccessProtocol::Srt), 0).allow);
        assert!(decide_with(&p, &request("10.1.2.3", AccessProtocol::Srt), 0).allow);
    }

    #[test]
    fn require_user() {
        let p = policy(r#"{ "require": "user" }"#);
        let d = decide_with(&p, &request("192.0.2.1", AccessProtocol::HttpTs), 0);
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Unauthorized);
        let mut r = request("192.0.2.1", AccessProtocol::HttpTs);
        r.user = Some("ann".into());
        let d = decide_with(&p, &r, 0);
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        // SRT: `require` is not enforced (address lists only).
        assert!(decide_with(&p, &request("192.0.2.1", AccessProtocol::Srt), 0).allow);
    }

    #[test]
    fn tokens_expire_and_bind_to_the_address() {
        let mut p = policy(r#"{ "require": "token" }"#);
        p.token_secret = Some(Secret::new("s3cret-value"));
        let now = 1_000_000;
        let good = sign_play_token(b"s3cret-value", "s1", now + 60, None);
        let r = with_token(
            request("192.0.2.1", AccessProtocol::HttpTs),
            &good,
            now + 60,
        );
        assert!(decide_with(&p, &r, now).allow);
        // Expired.
        let d = decide_with(&p, &r, now + 60);
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("token expired"));
        // Another stream, a changed expiry or no token at all.
        let mut other = r;
        other.stream = StreamId::new("s2");
        assert!(!decide_with(&p, &other, now).allow);
        let tampered = with_token(
            request("192.0.2.1", AccessProtocol::HttpTs),
            &good,
            now + 999,
        );
        assert!(!decide_with(&p, &tampered, now).allow);
        assert!(!decide_with(&p, &request("192.0.2.1", AccessProtocol::HttpTs), now).allow);

        // Bound to an address: valid from that address only.
        p.token_bind_ip = true;
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let bound = sign_play_token(b"s3cret-value", "s1", now + 60, Some(ip));
        let r = with_token(
            request("192.0.2.1", AccessProtocol::HttpTs),
            &bound,
            now + 60,
        );
        assert!(decide_with(&p, &r, now).allow);
        let elsewhere = with_token(
            request("192.0.2.99", AccessProtocol::HttpTs),
            &bound,
            now + 60,
        );
        let d = decide_with(&p, &elsewhere, now);
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("invalid token"));
    }

    #[test]
    fn rtmp_publishers_use_the_input_policy_and_address_lists() {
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
        assert!(decide_with(&user, &r, 0).allow);
        r.ip = Some("192.0.2.9".parse().unwrap());
        assert!(!decide_with(request_policy(&config, &r), &r, 0).allow);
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
