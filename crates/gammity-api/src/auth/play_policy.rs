//! The built-in stream access policy (`auth.play`, `streams[].play`, `outputs[].play`).
//!
//! Order of checks: the client address against `deny` (always wins) and `allow` (when not
//! empty), then the country of the address against `countries` (and the country rules of the
//! stream's packages), then `require`:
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
//! `require` is enforced for HTTP protocols (HTTP-TS, HLS, DASH) and for RTMP players (protocol
//! `rtmp`: the token is the `?token=` of the stream name; `user` cannot be satisfied there, there
//! is no login); SRT callers and SRT and RTMP publishers are checked by the address lists and
//! the backend.
//!
//! Before all of that, a token listed in `auth.token_deny` (revoked) is refused by every
//! policy. After it, a refused HTTP client is redirected to the policy's `promo` when it has
//! one.
//!
//! Then, when the policy names a `backend` (an entry of `auth.backends`), that backend must
//! admit the client as well (see [`super::backend`]). Precedence, first refusal wins:
//!
//! 1. `deny` (always wins), then `allow`;
//! 2. the country rules (step "1b" in the docs, between the address lists and `require`): the
//!    `countries` of the policy (`deny` wins, then a non-empty `allow` must contain the
//!    country; an unknown country follows `unknown`), then, when at least one package of the
//!    stream defines rules, the rules of at least one of those packages. The country comes
//!    from the GeoIP database of `settings.geoip` (see [`crate::geoip`]); private, loopback
//!    and unlisted addresses, and every address without a database, have none. A refusal says
//!    `country_not_allowed` (403) and the `promo` still applies;
//! 3. `require` (HTTP protocols);
//! 4. the backend. Its answer supplies the session's user (else the user of step 3), the
//!    `max_duration` and, with `recheck_s`, periodic re-checks of the running session. A
//!    `subscribers` backend is decided by [`super::subscriber::SubscriberAccess`] (see there)
//!    and re-checks every `subscribers.recheck_s`.
//!
//! XMLTV exports (protocol `epg`, the stream is the fixed name `epg`, the output the export
//! id) use `auth.play` as it is: address lists, `require` and the backend. A signed token is
//! made for the stream name `epg` and so opens every export.
//!
//! The most specific policy wins as a whole: output, then stream, then `auth.play`. For the
//! archive (output id `dvr`) the output step is `streams[].dvr.play`. For SRT
//! and RTMP publishers (protocols `srt_publish` and `rtmp_publish`, where the request's output
//! is the input id) the policy is the input's `publish`, else `auth.publish`; the stream's
//! `play` never applies to publishers.

use std::borrow::Cow;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::{
    Config, CountryRules, Input, Output, PlayPolicy, PlayRequire, Promo, Stream,
};
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};

use super::backend::BackendSet;
use super::crypto::{ct_eq, hex, hmac_sha256};
use super::subscriber::{REASON_UNAVAILABLE, SubscriberAccess};
use super::token_format;
use crate::geoip::GeoIp;

/// The reason of a refusal by the country rules.
pub const REASON_COUNTRY: &str = "country_not_allowed";

/// The output id of the archive of a stream: catch-up and timeshift requests are decided for
/// it, with `streams[].dvr.play` as the most specific policy.
pub const DVR_OUTPUT: &str = "dvr";

/// The stream access policy, reading the current config on every decision (so a reload
/// applies to the next client and to the next re-check).
#[derive(Debug, Clone)]
pub struct PolicyDecider {
    config: ConfigStore,
    backends: Arc<BackendSet>,
    geoip: Option<GeoIp>,
    subscribers: Option<SubscriberAccess>,
}

impl PolicyDecider {
    /// A decider over the config in `config`.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self {
            config,
            backends: Arc::new(BackendSet::default()),
            geoip: None,
            subscribers: None,
        }
    }

    /// The same decider with the subscriber store behind `subscribers` backends. Without it
    /// a policy naming such a backend refuses every client.
    #[must_use]
    pub fn with_subscribers(mut self, subscribers: SubscriberAccess) -> Self {
        self.subscribers = Some(subscribers);
        self
    }

    /// The same decider with country lookups from `geoip`. Without it every client has an
    /// unknown country.
    #[must_use]
    pub fn with_geoip(mut self, geoip: GeoIp) -> Self {
        self.geoip = Some(geoip);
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
        let config = self.config.config();
        let policy = request_policy(&config, request);
        // The country is looked up once per decision and travels in the request: the country
        // rules and the backends see the same answer.
        let country = request
            .ip
            .and_then(|ip| self.geoip.as_ref().and_then(|g| g.lookup(ip)));
        let request: Cow<'_, AccessRequest> = match country {
            Some(country) => {
                let mut with = request.clone();
                with.country = Some(country);
                Cow::Owned(with)
            }
            None => Cow::Borrowed(request),
        };
        let request: &AccessRequest = &request;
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
        let package_rules = package_country_rules(config, request);
        let decision = decide_with_packages(policy, &package_rules, request, now_unix());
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
        if backend.is_subscribers() {
            let Some(subscribers) = &self.subscribers else {
                return Decision::forbidden(REASON_UNAVAILABLE);
            };
            let mut answer = subscribers.decide(request, packages, config);
            if answer.allow {
                answer.recheck = Some(std::time::Duration::from_secs(u64::from(
                    config.subscribers.recheck_s.max(1),
                )));
            }
            return answer;
        }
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
        _ => None,
    });
    from_output.or(s.play.as_ref()).unwrap_or(&config.auth.play)
}

/// The country rules of the packages of the requested stream that define any (play clients
/// only: publishers and XMLTV exports have no packages).
fn package_country_rules<'a>(config: &'a Config, request: &AccessRequest) -> Vec<&'a CountryRules> {
    if request.protocol.is_publish() || request.protocol == AccessProtocol::Epg {
        return Vec::new();
    }
    let Some(stream) = config.stream(request.stream.as_str()) else {
        return Vec::new();
    };
    stream
        .packages
        .iter()
        .filter_map(|id| config.package(id))
        .map(|p| &p.countries)
        .filter(|rules| !rules.is_empty())
        .collect()
}

/// The decision of `policy` for `request` at `now` (Unix seconds), without package rules.
#[must_use]
pub fn decide_with(policy: &PlayPolicy, request: &AccessRequest, now: u64) -> Decision {
    decide_with_packages(policy, &[], request, now)
}

/// [`decide_with`] with the country rules of the stream's packages (those that define any):
/// when there are some, the client's country must pass at least one of them.
#[must_use]
pub fn decide_with_packages(
    policy: &PlayPolicy,
    package_rules: &[&CountryRules],
    request: &AccessRequest,
    now: u64,
) -> Decision {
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
    let country = request.country.as_deref();
    if !policy.countries.permits(country)
        || (!package_rules.is_empty() && !package_rules.iter().any(|r| r.permits(country)))
    {
        return Decision::forbidden(REASON_COUNTRY);
    }
    if !request.protocol.is_http() && request.protocol != AccessProtocol::Rtmp {
        // SRT callers and SRT and RTMP publishers: `require` does not apply (no cookie, no
        // signed URL); the backend may decide.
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
    use gammity_config::{ConfigStore, Secret};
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
    fn rtmp_players_need_the_token_of_the_policy_and_use_the_output_policy() {
        let config: Config = gammity_config::parse_str(
            r#"{ "version": 1,
                "rtmp": { "listeners": [{ "bind": "127.0.0.1:19350" }] },
                "streams": [
                  { "id": "s1", "inputs": [], "outputs": [
                      { "type": "rtmp", "id": "http", "mode": "listener",
                        "play": { "require": "token", "token_secret": "s3cret-value" } } ] } ] }"#,
        )
        .unwrap();
        let now = 1_000_000;
        let mut r = request("192.0.2.1", AccessProtocol::Rtmp);
        // The policy of the output, not the global one, applies.
        let p = request_policy(&config, &r);
        assert_eq!(p.require, PlayRequire::Token);
        assert!(!decide_with(p, &r, now).allow, "no token");
        let good = sign_play_token(b"s3cret-value", "s1", now + 60, None);
        r = with_token(r, &good, now + 60);
        assert!(decide_with(p, &r, now).allow);
        let d = decide_with(p, &r, now + 61);
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Unauthorized);
        assert_eq!(d.reason.as_deref(), Some("token expired"));
        // There is no login over RTMP.
        let user = policy(r#"{ "require": "user" }"#);
        assert!(!decide_with(&user, &r, now).allow);
        // The address lists apply as for every protocol.
        let lists = policy(r#"{ "allow": ["10.0.0.0/8"] }"#);
        assert!(!decide_with(&lists, &r, now).allow);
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

    // ---- country rules (GeoIP)

    fn with_country(mut r: AccessRequest, country: Option<&str>) -> AccessRequest {
        r.country = country.map(str::to_owned);
        r
    }

    fn country_decision(p: &PlayPolicy, country: Option<&str>) -> Decision {
        let r = with_country(request("192.0.2.1", AccessProtocol::HttpTs), country);
        decide_with(p, &r, 0)
    }

    #[test]
    fn country_allow_list() {
        let p = policy(r#"{ "countries": { "allow": ["NL", "BE"] } }"#);
        assert!(country_decision(&p, Some("NL")).allow);
        assert!(country_decision(&p, Some("BE")).allow);
        let d = country_decision(&p, Some("DE"));
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Forbidden);
        assert_eq!(d.reason.as_deref(), Some("country_not_allowed"));
        // An unknown country is admitted by default, whatever the allow list says.
        assert!(country_decision(&p, None).allow);
        // The list applies to SRT callers too.
        let srt = with_country(request("192.0.2.1", AccessProtocol::Srt), Some("DE"));
        assert!(!decide_with(&p, &srt, 0).allow);
    }

    #[test]
    fn country_deny_list_wins_over_allow() {
        let p = policy(r#"{ "countries": { "deny": ["RU"] } }"#);
        assert!(country_decision(&p, Some("NL")).allow);
        assert!(!country_decision(&p, Some("RU")).allow);
        let both = policy(r#"{ "countries": { "allow": ["NL", "RU"], "deny": ["RU"] } }"#);
        assert!(country_decision(&both, Some("NL")).allow);
        assert!(!country_decision(&both, Some("RU")).allow);
    }

    #[test]
    fn unknown_countries_follow_the_unknown_setting() {
        let allow = policy(r#"{ "countries": { "allow": ["NL"], "unknown": "allow" } }"#);
        assert!(country_decision(&allow, None).allow);
        let deny = policy(r#"{ "countries": { "allow": ["NL"], "unknown": "deny" } }"#);
        assert!(country_decision(&deny, Some("NL")).allow);
        let d = country_decision(&deny, None);
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("country_not_allowed"));
        // `unknown: deny` alone is a rule too.
        let only = policy(r#"{ "countries": { "unknown": "deny" } }"#);
        assert!(country_decision(&only, Some("NL")).allow);
        assert!(!country_decision(&only, None).allow);
        // No rules, no effect.
        assert!(country_decision(&PlayPolicy::default(), None).allow);
    }

    #[test]
    fn country_rules_come_before_require_and_after_the_address_lists() {
        let p = policy(
            r#"{ "deny": ["198.51.100.0/24"], "countries": { "allow": ["NL"] },
                  "require": "user" }"#,
        );
        // Wrong country, no login: the country says no first (403, not 401).
        let r = with_country(request("192.0.2.1", AccessProtocol::HttpTs), Some("DE"));
        let d = decide_with(&p, &r, 0);
        assert_eq!(d.reason.as_deref(), Some("country_not_allowed"));
        assert_eq!(d.deny, DenyKind::Forbidden);
        // Right country: `require` follows.
        let r = with_country(request("192.0.2.1", AccessProtocol::HttpTs), Some("NL"));
        assert_eq!(decide_with(&p, &r, 0).deny, DenyKind::Unauthorized);
        // A denied network wins whatever the country is.
        let r = with_country(request("198.51.100.4", AccessProtocol::HttpTs), Some("NL"));
        let d = decide_with(&p, &r, 0);
        assert_eq!(d.reason.as_deref(), Some("address not allowed"));
    }

    #[test]
    fn a_stream_with_two_packages_passes_when_one_of_them_does() {
        let gold = policy(r#"{ "countries": { "allow": ["NL"] } }"#).countries;
        let silver = policy(r#"{ "countries": { "allow": ["BE"] } }"#).countries;
        let none = PlayPolicy::default();
        let rules = [&gold, &silver];
        let decide = |country: Option<&str>| {
            let r = with_country(request("192.0.2.1", AccessProtocol::HttpTs), country);
            decide_with_packages(&none, &rules, &r, 0)
        };
        assert!(decide(Some("NL")).allow);
        assert!(decide(Some("BE")).allow);
        let d = decide(Some("DE"));
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("country_not_allowed"));
        assert!(
            decide(None).allow,
            "unknown follows each package's `unknown`"
        );
        // Only one package with rules: that one decides.
        let r = with_country(request("192.0.2.1", AccessProtocol::HttpTs), Some("BE"));
        assert!(!decide_with_packages(&none, &[&gold], &r, 0).allow);
        // The policy's own rules apply on top of the packages.
        let strict = policy(r#"{ "countries": { "deny": ["BE"] } }"#);
        assert!(!decide_with_packages(&strict, &rules, &r, 0).allow);
    }

    // ---- the decider with a real GeoIP database

    use crate::geoip::GeoIp;
    use crate::geoip::testdb::{build, nets_a};
    use crate::session_stats::testutil::temp_dir;

    async fn decider(config: &str) -> (PolicyDecider, std::path::PathBuf) {
        let dir = temp_dir("policy-geo");
        std::fs::write(dir.join("c.mmdb"), build(&nets_a(), 6, 1)).unwrap();
        std::fs::write(dir.join("gammity.json"), config).unwrap();
        let store = ConfigStore::open(dir.join("gammity.json")).unwrap();
        let geo = GeoIp::new(store.clone());
        geo.refresh().await;
        (PolicyDecider::new(store).with_geoip(geo), dir)
    }

    fn play(ip: &str) -> AccessRequest {
        let mut r = AccessRequest::new(
            StreamId::new("s1"),
            OutputId::new("http"),
            AccessProtocol::HttpTs,
        );
        r.ip = Some(ip.parse().unwrap());
        r
    }

    const STREAM: &str = r#"{ "id": "s1", "packages": ["gold", "silver"],
        "inputs": [{ "type": "udp", "id": "i", "address": "239.0.0.1", "port": 1234 }] }"#;

    #[tokio::test]
    async fn the_decider_looks_the_country_up_and_private_addresses_are_unknown() {
        let (d, dir) = decider(&format!(
            r#"{{ "version": 1, "settings": {{ "geoip": {{ "database": "c.mmdb" }} }},
                "auth": {{ "play": {{ "countries": {{ "allow": ["NL"], "unknown": "deny" }} }} }},
                "streams": [{STREAM}] }}"#
        ))
        .await;
        // 203.0.113.0/24 is NL in the test database, 198.51.100.0/24 is BE.
        assert!(d.decide(&play("203.0.113.7")).await.allow);
        let refused = d.decide(&play("198.51.100.7")).await;
        assert!(!refused.allow);
        assert_eq!(refused.reason.as_deref(), Some("country_not_allowed"));
        // Private, loopback and unlisted addresses have no country: `unknown: deny` refuses.
        for ip in ["10.0.0.5", "127.0.0.1", "192.168.1.9", "192.0.2.77", "::1"] {
            assert!(!d.decide(&play(ip)).await.allow, "{ip}");
        }
        // A client without an address is unknown too.
        let mut no_ip = play("203.0.113.7");
        no_ip.ip = None;
        assert!(!d.decide(&no_ip).await.allow);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_a_database_clients_are_unknown_and_unknown_is_allowed_by_default() {
        let dir = temp_dir("policy-nogeo");
        let config = |unknown: &str| {
            format!(
                r#"{{ "version": 1,
                    "auth": {{ "play": {{ "countries": {{ "allow": ["NL"], "unknown": "{unknown}" }} }} }},
                    "streams": [{STREAM}] }}"#
            )
        };
        std::fs::write(dir.join("gammity.json"), config("allow")).unwrap();
        let store = ConfigStore::open(dir.join("gammity.json")).unwrap();
        // The config is valid, with a warning that the rules cannot work.
        let issues = gammity_config::validate(&store.config());
        assert!(
            issues
                .iter()
                .any(|i| i.path == "auth.play.countries" && !i.is_error()),
            "{issues:?}"
        );
        let d = PolicyDecider::new(store.clone()).with_geoip(GeoIp::new(store));
        assert!(d.decide(&play("203.0.113.7")).await.allow);
        // `unknown: deny` without a database refuses everybody.
        std::fs::write(dir.join("gammity.json"), config("deny")).unwrap();
        let store = ConfigStore::open(dir.join("gammity.json")).unwrap();
        let d = PolicyDecider::new(store.clone()).with_geoip(GeoIp::new(store));
        assert!(!d.decide(&play("203.0.113.7")).await.allow);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn package_country_rules_with_two_packages() {
        let (d, dir) = decider(&format!(
            r#"{{ "version": 1, "settings": {{ "geoip": {{ "database": "c.mmdb" }} }},
                "packages": [
                  {{ "id": "gold", "name": "Gold", "countries": {{ "allow": ["NL"] }} }},
                  {{ "id": "silver", "countries": {{ "allow": ["BE"] }} }},
                  {{ "id": "open" }} ],
                "streams": [{STREAM},
                  {{ "id": "gold-only", "packages": ["gold"],
                     "inputs": [{{ "type": "udp", "id": "i", "address": "239.0.0.2", "port": 1234 }}] }},
                  {{ "id": "free", "packages": ["open", "gold"],
                     "inputs": [{{ "type": "udp", "id": "i", "address": "239.0.0.3", "port": 1234 }}] }},
                  {{ "id": "plain", "packages": ["unlisted"],
                     "inputs": [{{ "type": "udp", "id": "i", "address": "239.0.0.4", "port": 1234 }}] }}
                ] }}"#
        ))
        .await;
        let ask = |stream: &str, ip: &str| {
            let mut r = play(ip);
            r.stream = StreamId::new(stream);
            r
        };
        let (nl, be, de) = ("203.0.113.7", "198.51.100.7", "2001:db8::5");
        // Two packages with rules: passing one of them is enough.
        assert!(d.decide(&ask("s1", nl)).await.allow);
        assert!(d.decide(&ask("s1", be)).await.allow);
        let refused = d.decide(&ask("s1", de)).await;
        assert!(!refused.allow);
        assert_eq!(refused.reason.as_deref(), Some("country_not_allowed"));
        // One package with rules.
        assert!(d.decide(&ask("gold-only", nl)).await.allow);
        assert!(!d.decide(&ask("gold-only", be)).await.allow);
        // A package without rules does not lift the rules of the other one.
        assert!(!d.decide(&ask("free", be)).await.allow);
        // A package nobody declared has no rules.
        assert!(d.decide(&ask("plain", de)).await.allow);
        // Unknown country: each package's `unknown` (allow by default) applies.
        assert!(d.decide(&ask("gold-only", "10.1.1.1")).await.allow);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn address_lists_win_and_the_backend_runs_after_the_country_rules() {
        let (d, dir) = decider(&format!(
            r#"{{ "version": 1, "settings": {{ "geoip": {{ "database": "c.mmdb" }} }},
                "auth": {{
                  "backends": [{{ "type": "static", "id": "list",
                                  "tokens": [{{ "token": "good", "user": "box1" }}] }}],
                  "play": {{ "deny": ["203.0.113.66/32"], "backend": "list",
                             "countries": {{ "allow": ["NL"] }},
                             "promo": {{ "url": "/promo" }} }} }},
                "streams": [{STREAM}] }}"#
        ))
        .await;
        let with_token = |ip: &str, token: &str| {
            let mut r = play(ip);
            r.token = Some(token.to_owned());
            r.query = vec![("token".into(), token.to_owned())];
            r
        };
        // Right country and token: the backend admits and names the user.
        let ok = d.decide(&with_token("203.0.113.7", "good")).await;
        assert!(ok.allow);
        assert_eq!(ok.user.as_deref(), Some("box1"));
        // Right country, wrong token: the backend refuses (so it did run).
        let bad = d.decide(&with_token("203.0.113.7", "nope")).await;
        assert!(!bad.allow);
        assert_ne!(bad.reason.as_deref(), Some("country_not_allowed"));
        // Wrong country with a good token: refused before the backend, and the promo applies.
        let abroad = d.decide(&with_token("198.51.100.7", "good")).await;
        assert!(!abroad.allow);
        assert_eq!(abroad.reason.as_deref(), Some("country_not_allowed"));
        assert_eq!(abroad.redirect.as_deref(), Some("/promo"));
        // A denied address inside the allowed country: the address list answers.
        let denied = d.decide(&with_token("203.0.113.66", "good")).await;
        assert_eq!(denied.reason.as_deref(), Some("address not allowed"));
        let _ = std::fs::remove_dir_all(&dir);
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
