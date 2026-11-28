//! The built-in stream access policy (`auth.play`, `streams[].play`, `outputs[].play`).
//!
//! Order of checks: the client address against `deny` (always wins) and `allow` (when not
//! empty), then `require`:
//!
//! - `none`: admitted.
//! - `token`: a signed token in the URL, `?token=<hex>&expires=<unix seconds>`, where
//!   `token = hex(HMAC-SHA256(token_secret, "<stream>|<expires>"))`, or with
//!   `token_bind_ip` `"<stream>|<expires>|<client ip>"`. The stream id (not the URL path) is
//!   signed, so one token covers every URL of the stream (HTTP-TS now, HLS/DASH playlists and
//!   segments later). Create tokens with `gammity token sign`.
//! - `user`: a logged-in dashboard user or an API token (session cookie or
//!   `Authorization: Bearer`), of any role.
//!
//! The most specific policy wins as a whole: output, then stream, then `auth.play`. SRT
//! listener outputs only apply `allow`/`deny` for now; `require` is enforced for HTTP
//! protocols only (task 3.4b adds backends that can decide about SRT callers).

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::{Config, Output, PlayPolicy, PlayRequire};
use gammity_core::access::{AccessDecider, AccessRequest, Decision};

use super::crypto::{ct_eq, hex, hmac_sha256};

/// The built-in policy, reading the current config on every decision (so a reload applies to
/// the next client).
#[derive(Debug, Clone)]
pub struct PolicyDecider {
    config: ConfigStore,
}

impl PolicyDecider {
    /// A decider over the config in `config`.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self { config }
    }
}

#[async_trait]
impl AccessDecider for PolicyDecider {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        let config = self.config.config();
        let policy = effective_policy(&config, request.stream.as_str(), request.output.as_str());
        decide_with(policy, request, now_unix())
    }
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
        // SRT: only the address lists apply until auth backends exist (task 3.4b).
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
    let token = request
        .token
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or("token required")?;
    let expires: u64 = request
        .query_param("expires")
        .and_then(|e| e.parse().ok())
        .ok_or("token expiry missing")?;
    if expires <= now {
        return Err("token expired");
    }
    let ip = if policy.token_bind_ip {
        Some(request.ip.ok_or("client address unknown")?)
    } else {
        None
    };
    let expected = sign_play_token(secret.as_bytes(), request.stream.as_str(), expires, ip);
    if ct_eq(expected.as_bytes(), token.to_ascii_lowercase().as_bytes()) {
        Ok(())
    } else {
        Err("invalid token")
    }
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
