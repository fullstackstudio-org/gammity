//! The `signed` access backend: signed, expiring viewer tokens checked offline
//! ([`super::viewer_token`]), with the per-viewer concurrent stream limit.
//!
//! The token arrives where every other token does ([`AccessRequest::token`]: `?token=` on
//! HTTP, RTMP and RTSP, the `s` field of an SRT stream id). Checks, in order: signature and
//! key (`kid`, not retired), expiry, revocation (`jti`), the viewer id when required, the
//! stream scope and the address binding. The admission carries a
//! [`gammity_core::ViewerGrant`]: the session records the viewer, and the core enforces the
//! limit when the session opens (see [`gammity_core::access::supervise`]).
//!
//! `exp` limits when a session may *start*. A request-based client (HLS, DASH) continues its
//! session with the same token, so its playlist and segment requests are not refused when the
//! token expires mid-play; with `close_at_expiry` every session ends at `exp` instead.

use std::time::Duration;

use gammity_config::model::{IpRule, OnViewerLimit, SignedAuthBackend, SigningAlg, SigningKey};
use gammity_core::access::{
    AccessProtocol, AccessRequest, Decision, DenyKind, NoticeTarget, OnLimit, SessionBind,
    ViewerGrant, ViewerLimit,
};
use gammity_core::{SessionRegistry, StreamId, TokenClient};

use super::backend::percent_decode;
use super::crypto::random_hex;
use super::viewer_token::{self, Claims, Keyring, TokenError, fingerprint};
use crate::dto::{SignTokenRequest, SignedToken};

/// A built signed backend.
#[derive(Debug)]
pub struct SignedBackend {
    keyring: Keyring,
    cfg: SignedAuthBackend,
}

impl SignedBackend {
    /// Builds the backend; an unusable key makes the whole backend unusable.
    ///
    /// # Errors
    ///
    /// The problem, without secrets.
    pub fn new(cfg: &SignedAuthBackend) -> Result<Self, String> {
        Ok(Self {
            keyring: Keyring::from_config(cfg)?,
            cfg: cfg.clone(),
        })
    }

    /// The keys.
    #[must_use]
    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    /// Decides about `r` at `now` (Unix seconds). `sessions` lets a request-based client
    /// continue its session and counts the viewer's sessions for `on_limit: "refuse"`.
    #[must_use]
    pub fn decide(
        &self,
        r: &AccessRequest,
        now: u64,
        sessions: Option<&SessionRegistry>,
    ) -> Decision {
        let Some(token) = r.token.as_deref().filter(|t| !t.is_empty()).map(|t| {
            if r.protocol.has_query() {
                percent_decode(t)
            } else {
                t.to_owned()
            }
        }) else {
            return Decision::unauthorized("token required");
        };
        let fp = fingerprint(&token);
        // A request-based client continuing the session its token opened.
        let continuing = matches!(r.protocol, AccessProtocol::Hls | AccessProtocol::Dash)
            && sessions.is_some_and(|s| s.has_token_session(&r.stream, &r.output, &fp));
        let check_expiry = self.cfg.close_at_expiry || !(r.recheck || continuing);
        let claims =
            match self
                .keyring
                .verify(&token, now, u64::from(self.cfg.leeway_s), check_expiry)
            {
                Ok(c) => c,
                Err(e) => return refusal(e),
            };
        if claims
            .jti
            .as_ref()
            .is_some_and(|jti| self.cfg.revoked.iter().any(|r| r == jti))
        {
            return Decision::unauthorized("token revoked");
        }
        if self.cfg.require_viewer && claims.sub.is_none() {
            return Decision::unauthorized("token has no viewer id");
        }
        if !stream_allowed(claims.streams.as_deref(), r.stream.as_str()) {
            return Decision::forbidden("stream not allowed");
        }
        let bind = match claims.bind.as_deref() {
            None => None,
            Some(viewer_token::BIND_SESSION) => Some(SessionBind {
                until: std::time::UNIX_EPOCH + Duration::from_secs(claims.exp),
            }),
            Some(_) => return Decision::unauthorized("invalid token"),
        };
        // A token bound to one session refuses every other client up front (the session
        // registry decides races when the session opens).
        if bind.is_some()
            && !r.recheck
            && sessions.is_some_and(|s| !s.token_client_allowed(&fp, &TokenClient::of_request(r)))
        {
            return Decision::forbidden("token bound to another session");
        }
        if let Some(bound) = &claims.ip {
            let Ok(rule) = bound.parse::<IpRule>() else {
                return Decision::unauthorized("invalid token");
            };
            if !r.ip.is_some_and(|ip| rule.contains(ip.to_canonical())) {
                return Decision::forbidden("address not allowed for this token");
            }
        }
        let limit = self.limit(&claims);
        if let (Some(limit), Some(viewer), Some(sessions)) = (&limit, &claims.sub, sessions)
            && limit.on_limit == OnLimit::Refuse
            && !(r.recheck || r.probe || r.listing || continuing)
            && sessions.viewer_sessions(viewer).len() >= limit.max_streams as usize
        {
            return Decision::refused(
                DenyKind::TooManyRequests,
                "too many streams for this viewer",
            );
        }
        let mut d = Decision::allow(claims.sub.clone().or_else(|| r.user.clone()));
        if self.cfg.close_at_expiry {
            d.max_duration = Some(Duration::from_secs(claims.exp.saturating_sub(now).max(1)));
        }
        d.grant = Some(ViewerGrant {
            viewer: claims.sub.clone(),
            token_fp: fp,
            limit: claims.sub.as_ref().and(limit),
            bind,
        });
        d
    }

    /// The limit for a token with `claims`: its own `max_streams`, else the backend's.
    fn limit(&self, claims: &Claims) -> Option<ViewerLimit> {
        let l = &self.cfg.limits;
        let max = claims.max_streams.unwrap_or(l.max_streams);
        if max == 0 {
            return None;
        }
        let on_limit = match l.on_limit {
            OnViewerLimit::KillOldest => OnLimit::KillOldest,
            OnViewerLimit::Refuse => OnLimit::Refuse,
            OnViewerLimit::Notice => OnLimit::Notice,
        };
        Some(ViewerLimit {
            max_streams: max,
            on_limit,
            notice: l.notice_stream.as_ref().map(|s| NoticeTarget {
                stream: StreamId::new(s),
                duration: Duration::from_secs(u64::from(l.notice_s.max(1))),
            }),
        })
    }
}

/// Default token lifetime of the signing helpers.
pub const DEFAULT_TTL_S: u64 = 3600;
/// Longest token lifetime and rotation overlap: a year.
pub const MAX_SECONDS: u64 = 31_536_000;

/// A new key of `alg` with a key id that is not among `taken`.
///
/// # Errors
///
/// When no randomness is available.
pub fn new_key(alg: SigningAlg, taken: &[SigningKey], now: u64) -> Result<SigningKey, String> {
    let taken: Vec<&str> = taken.iter().map(|k| k.kid.as_str()).collect();
    let kid = viewer_token::new_kid(now, &taken);
    viewer_token::generate(&kid, alg, now)
        .ok_or_else(|| "no random bytes available for a new key".to_owned())
}

/// Rotates the keys of `b` at `now`: a new key (of `alg`, else of the current signing key)
/// signs from now on, and every key in use keeps checking tokens for `overlap_s` more
/// seconds (a key that retires earlier keeps its time). Returns the new key id.
///
/// # Errors
///
/// When no randomness is available.
pub fn rotate(
    b: &mut SignedAuthBackend,
    alg: Option<SigningAlg>,
    overlap_s: u64,
    now: u64,
) -> Result<String, String> {
    let current = Keyring::from_config(b)
        .ok()
        .and_then(|k| k.signing_key(now).map(viewer_token::Key::alg));
    let alg = alg
        .or(current)
        .or_else(|| b.keys.last().map(|k| k.alg))
        .unwrap_or_default();
    let key = new_key(alg, &b.keys, now)?;
    let retire = now.saturating_add(overlap_s);
    for k in &mut b.keys {
        if k.retire_at.is_none_or(|t| t > retire) {
            k.retire_at = Some(retire);
        }
    }
    let kid = key.kid.clone();
    b.keys.push(key);
    Ok(kid)
}

/// The PKCS#8 (RFC 8410) PEM of an Ed25519 seed.
pub fn ed25519_pem(seed: &[u8; 32]) -> String {
    const PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let mut der = PREFIX.to_vec();
    der.extend_from_slice(seed);
    let b64 = data_encoding::BASE64.encode(&der);
    format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n")
}

/// Signs a token for the claims of `req` with the signing key of `b` at `now`.
///
/// # Errors
///
/// A message when the backend has no key that can sign, or the request is not valid.
pub fn sign_for(
    b: &SignedAuthBackend,
    req: &SignTokenRequest,
    now: u64,
) -> Result<SignedToken, String> {
    let keyring = Keyring::from_config(b)?;
    let key = keyring
        .signing_key(now)
        .ok_or("the backend has no key that can sign (rotate to create one)")?;
    let ttl = req.ttl_s.unwrap_or(DEFAULT_TTL_S);
    if ttl == 0 || ttl > MAX_SECONDS {
        return Err("ttl_s must be 1 to 31536000".to_owned());
    }
    if let Some(ip) = &req.ip
        && ip.parse::<gammity_config::model::IpRule>().is_err()
    {
        return Err(format!("ip: not an address, network or range: {ip}"));
    }
    if req
        .viewer
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > viewer_token::MAX_VIEWER)
    {
        return Err("viewer must have 1 to 128 characters".to_owned());
    }
    let jti = match &req.jti {
        Some(j) if !j.is_empty() => j.clone(),
        Some(_) => return Err("jti must not be empty".to_owned()),
        None => random_hex(8).ok_or("no random bytes available")?,
    };
    let claims = Claims {
        exp: now.saturating_add(ttl),
        iat: Some(now),
        sub: req.viewer.clone(),
        jti: Some(jti.clone()),
        streams: req.streams.clone(),
        ip: req.ip.clone(),
        max_streams: req.max_streams,
        bind: req
            .bind_session
            .unwrap_or(false)
            .then(|| viewer_token::BIND_SESSION.to_owned()),
        ..Claims::default()
    };
    let token = key.sign(&claims)?;
    Ok(SignedToken {
        token,
        kid: key.kid().to_owned(),
        expires: claims.exp,
        jti,
    })
}

/// Whether the `streams` claim opens `stream`: absent opens all; an entry is a stream id,
/// `*` (all) or a prefix ending in `*` (`sport-*`).
#[must_use]
pub fn stream_allowed(scope: Option<&[String]>, stream: &str) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    scope.iter().any(|s| match s.strip_suffix('*') {
        Some(prefix) => stream.starts_with(prefix),
        None => s == stream,
    })
}

fn refusal(e: TokenError) -> Decision {
    Decision::unauthorized(e.reason())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_config::model::{SigningAlg, SigningKey, ViewerLimits};
    use gammity_config::secret::Secret;
    use gammity_core::OutputId;

    const NOW: u64 = 1_800_000_000;

    fn backend(limits: ViewerLimits) -> SignedBackend {
        let mut cfg = SignedAuthBackend::new(
            "viewers",
            vec![SigningKey {
                kid: "k1".into(),
                alg: SigningAlg::Hs256,
                secret: Some(Secret::new("0123456789abcdef0123456789abcdef")),
                public_key: None,
                created: None,
                retire_at: None,
            }],
        );
        cfg.limits = limits;
        cfg.revoked = vec!["gone".into()];
        SignedBackend::new(&cfg).unwrap()
    }

    fn token(b: &SignedBackend, claims: &Claims) -> String {
        b.keyring().signing_key(NOW).unwrap().sign(claims).unwrap()
    }

    fn request(stream: &str, protocol: AccessProtocol, token: &str) -> AccessRequest {
        let mut r = AccessRequest::new(StreamId::new(stream), OutputId::new("o"), protocol);
        r.token = Some(token.to_owned());
        r.ip = Some("192.0.2.7".parse().unwrap());
        r
    }

    #[test]
    fn scope_binding_revocation_and_grant() {
        let b = backend(ViewerLimits::default());
        let c = Claims {
            exp: NOW + 60,
            sub: Some("ann".into()),
            streams: Some(vec!["news".into(), "sport-*".into()]),
            ip: Some("192.0.2.0/24".into()),
            max_streams: Some(2),
            ..Claims::default()
        };
        let t = token(&b, &c);
        let d = b.decide(&request("news", AccessProtocol::HttpTs, &t), NOW, None);
        assert!(d.allow, "{d:?}");
        assert_eq!(d.user.as_deref(), Some("ann"));
        let grant = d.grant.unwrap();
        assert_eq!(grant.viewer.as_deref(), Some("ann"));
        assert_eq!(grant.limit.unwrap().max_streams, 2);
        assert!(
            b.decide(&request("sport-1", AccessProtocol::Srt, &t), NOW, None)
                .allow
        );
        let d = b.decide(&request("movies", AccessProtocol::HttpTs, &t), NOW, None);
        assert_eq!((d.allow, d.deny), (false, DenyKind::Forbidden));
        let mut elsewhere = request("news", AccessProtocol::HttpTs, &t);
        elsewhere.ip = Some("198.51.100.1".parse().unwrap());
        assert!(!b.decide(&elsewhere, NOW, None).allow);
        // Revoked token id.
        let revoked = token(
            &b,
            &Claims {
                jti: Some("gone".into()),
                ..c
            },
        );
        let d = b.decide(
            &request("news", AccessProtocol::HttpTs, &revoked),
            NOW,
            None,
        );
        assert_eq!(d.reason.as_deref(), Some("token revoked"));
        // No token, expired token.
        let mut bare = request("news", AccessProtocol::HttpTs, "");
        bare.token = None;
        assert_eq!(b.decide(&bare, NOW, None).deny, DenyKind::Unauthorized);
        let d = b.decide(
            &request("news", AccessProtocol::HttpTs, &t),
            NOW + 3600,
            None,
        );
        assert_eq!(d.reason.as_deref(), Some("token expired"));
        // Percent-encoding of HTTP query values is undone.
        let encoded = t.replace('.', "%2E");
        assert!(
            b.decide(
                &request("news", AccessProtocol::HttpTs, &encoded),
                NOW,
                None
            )
            .allow
        );
    }

    #[test]
    fn the_backend_limit_applies_without_a_claim_and_only_with_a_viewer() {
        let b = backend(ViewerLimits {
            max_streams: 3,
            ..ViewerLimits::default()
        });
        let with_viewer = token(
            &b,
            &Claims {
                exp: NOW + 60,
                sub: Some("ann".into()),
                ..Claims::default()
            },
        );
        let d = b.decide(
            &request("news", AccessProtocol::HttpTs, &with_viewer),
            NOW,
            None,
        );
        assert_eq!(d.grant.unwrap().limit.unwrap().max_streams, 3);
        let anonymous = token(
            &b,
            &Claims {
                exp: NOW + 60,
                ..Claims::default()
            },
        );
        let d = b.decide(
            &request("news", AccessProtocol::HttpTs, &anonymous),
            NOW,
            None,
        );
        assert!(d.allow);
        assert!(d.grant.unwrap().limit.is_none());
    }

    #[test]
    fn refuse_counts_the_viewers_sessions() {
        let b = backend(ViewerLimits {
            max_streams: 1,
            on_limit: OnViewerLimit::Refuse,
            ..ViewerLimits::default()
        });
        let sessions = SessionRegistry::new();
        let t = token(
            &b,
            &Claims {
                exp: NOW + 60,
                sub: Some("ann".into()),
                ..Claims::default()
            },
        );
        let r = request("news", AccessProtocol::HttpTs, &t);
        let d = b.decide(&r, NOW, Some(&sessions));
        assert!(d.allow);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.block_on(async {
            let guard = sessions
                .open(
                    gammity_core::NewSession {
                        stream: StreamId::new("news"),
                        output: OutputId::new("o"),
                        remote: None,
                        user_agent: None,
                        protocol: gammity_core::SessionProtocol::HttpTs,
                        peer_info: None,
                        user: None,
                        query: Vec::new(),
                        parent_cancel: tokio_util::sync::CancellationToken::new(),
                    },
                    None,
                )
                .unwrap();
            gammity_core::access::supervise(sessions.access(), &r, &d, guard.session());
            guard
        });
        let again = b.decide(&r, NOW, Some(&sessions));
        assert_eq!(
            (again.allow, again.deny),
            (false, DenyKind::TooManyRequests)
        );
        // The HLS client of that same token continues its session, also after `exp`.
        let mut hls = request("news", AccessProtocol::Hls, &t);
        hls.output = OutputId::new("o");
        assert!(b.decide(&hls, NOW + 3600, Some(&sessions)).allow);
    }

    #[test]
    fn a_session_bound_token_cannot_be_shared_through_a_textual_variant() {
        let b = backend(ViewerLimits::default());
        let sessions = SessionRegistry::new();
        let t = token(
            &b,
            &Claims {
                exp: NOW + 60,
                sub: Some("ann".into()),
                bind: Some(viewer_token::BIND_SESSION.to_owned()),
                ..Claims::default()
            },
        );
        // The first client (192.0.2.7) opens a session: the token is bound to it.
        let first = request("news", AccessProtocol::HttpTs, &t);
        let d = b.decide(&first, NOW, Some(&sessions));
        assert!(d.allow, "{d:?}");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.block_on(async {
            let guard = sessions
                .open(
                    gammity_core::NewSession {
                        stream: StreamId::new("news"),
                        output: OutputId::new("o"),
                        remote: Some("192.0.2.7:4000".parse().unwrap()),
                        user_agent: None,
                        protocol: gammity_core::SessionProtocol::HttpTs,
                        peer_info: None,
                        user: None,
                        query: Vec::new(),
                        parent_cancel: tokio_util::sync::CancellationToken::new(),
                    },
                    None,
                )
                .unwrap();
            gammity_core::access::supervise(sessions.access(), &first, &d, guard.session());
            guard
        });
        let other = |protocol: AccessProtocol, token: &str| {
            let mut r = request("news", protocol, token);
            r.ip = Some("198.51.100.1".parse().unwrap());
            b.decide(&r, NOW, Some(&sessions))
        };
        // The same token from a second client is refused (unchanged behaviour).
        let d = other(AccessProtocol::HttpTs, &t);
        assert_eq!((d.allow, d.deny), (false, DenyKind::Forbidden), "{d:?}");
        assert_eq!(d.reason.as_deref(), Some("token bound to another session"));
        // Padded copies are not new tokens: they are refused, on HTTP (also percent-encoded)
        // and on SRT.
        let (head, sig) = t.rsplit_once('.').unwrap();
        let (h, c) = head.split_once('.').unwrap();
        let variants = [
            format!("{t}="),
            format!("{t}=="),
            format!("{h}=.{c}.{sig}"),
            format!("{h}.{c}=.{sig}"),
            format!("{t}%3D"),
            format!("{t}%3d%3D"),
        ];
        for v in &variants {
            for protocol in [
                AccessProtocol::HttpTs,
                AccessProtocol::Hls,
                AccessProtocol::Srt,
            ] {
                let d = other(protocol, v);
                assert!(!d.allow, "{protocol:?} {v}: {d:?}");
            }
        }
        // The bound client itself also gets no extra copies.
        let d = b.decide(
            &request("news", AccessProtocol::Srt, &format!("{t}=")),
            NOW,
            Some(&sessions),
        );
        assert_eq!(d.deny, DenyKind::Unauthorized, "{d:?}");
    }

    #[test]
    fn the_pem_of_the_rfc8032_seed() {
        let seed =
            gammity_config::validate::key_bytes("nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A")
                .unwrap();
        // `openssl pkey -inform DER` prints this for the same key.
        assert_eq!(
            ed25519_pem(&seed),
            "-----BEGIN PRIVATE KEY-----\n\
             MC4CAQAwBQYDK2VwBCIEIJ1hsZ3v/VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g\n\
             -----END PRIVATE KEY-----\n"
        );
    }

    #[test]
    fn rotation_retires_the_old_keys_after_the_overlap() {
        let mut cfg =
            SignedAuthBackend::new("v", vec![new_key(SigningAlg::Ed25519, &[], NOW).unwrap()]);
        let first = cfg.keys[0].kid.clone();
        let kid = rotate(&mut cfg, None, 600, NOW).unwrap();
        assert_ne!(kid, first);
        assert_eq!(cfg.keys[0].retire_at, Some(NOW + 600));
        assert_eq!(cfg.keys[1].alg, SigningAlg::Ed25519);
        assert_eq!(cfg.keys[1].retire_at, None);
        // A second rotation does not extend the first key's time.
        rotate(&mut cfg, Some(SigningAlg::Hs256), 3600, NOW).unwrap();
        assert_eq!(cfg.keys[0].retire_at, Some(NOW + 600));
        assert_eq!(cfg.keys[1].retire_at, Some(NOW + 3600));
        let keyring = Keyring::from_config(&cfg).unwrap();
        assert_eq!(keyring.signing_key(NOW).unwrap().kid(), cfg.keys[2].kid);
        let t = sign_for(
            &cfg,
            &SignTokenRequest {
                viewer: Some("ann".into()),
                ttl_s: Some(60),
                ..SignTokenRequest::default()
            },
            NOW,
        )
        .unwrap();
        assert_eq!(t.kid, cfg.keys[2].kid);
        assert_eq!(t.expires, NOW + 60);
        let c = keyring.verify(&t.token, NOW, 0, true).unwrap();
        assert_eq!(c.sub.as_deref(), Some("ann"));
        assert_eq!(c.jti.as_deref(), Some(t.jti.as_str()));
        assert!(
            sign_for(
                &cfg,
                &SignTokenRequest {
                    ip: Some("nope".into()),
                    ..SignTokenRequest::default()
                },
                NOW
            )
            .is_err()
        );
    }

    #[test]
    fn stream_scopes() {
        assert!(stream_allowed(None, "x"));
        let scope = vec!["a".to_owned(), "sp-*".to_owned()];
        assert!(stream_allowed(Some(&scope), "a"));
        assert!(stream_allowed(Some(&scope), "sp-1"));
        assert!(!stream_allowed(Some(&scope), "b"));
        assert!(stream_allowed(Some(&["*".to_owned()]), "anything"));
        assert!(!stream_allowed(Some(&[]), "a"));
    }
}
