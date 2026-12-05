//! Signed viewer tokens (`/access/signed/...`, see `docs/viewer-tokens.md`): the keys of the
//! `signed` access backends, generated in the background, rotated without breaking issued
//! tokens, exported for middleware, and a signing helper.
//!
//! - `GET /access/signed`: the signed backends with their keys (no secrets).
//! - `POST /access/signed`: a new signed backend with a generated key (optionally the backend
//!   of `auth.play`).
//! - `POST /access/signed/{id}/keys`: rotation; a new key signs from now on, the keys in use
//!   keep checking tokens for `overlap_s` seconds.
//! - `DELETE /access/signed/{id}/keys/{kid}`: removes a key (not the last one).
//! - `POST /access/signed/{id}/keys/{kid}/secret`: the secret or private key of a key, for the
//!   middleware that signs (admin; audited as every admin `POST`). A key kept in the
//!   environment is shown as its `${env:NAME}` reference, never as the value.
//! - `GET /access/signed/{id}/jwks`: the Ed25519 public keys as a JWKS.
//! - `POST /access/signed/{id}/sign`: signs a token.
//! - `POST /access/signed/{id}/revoke`: refuses a token id from now on.
//!
//! Every change goes through the config like any other (`If-Match` or a `revision` field).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use gammity_config::model::{AuthBackend, Config, Input, Output, SignedAuthBackend, SigningAlg};
use gammity_config::{MutationError, Revision, SecretKind};

use super::mutate;
use crate::ApiState;
use crate::auth::viewer_token::{self, Key, Keyring, jwt_alg};
use crate::dto::{
    CreateSignedBackend, RevokeToken, RotateSigningKey, SignTokenRequest, SignedBackendInfo,
    SignedBackendWrite, SigningKeyInfo, SigningKeySecret, SigningKeyState,
};
use crate::pairing::cluster::no_store;
use crate::router::{fail, ok};

/// Default overlap of a rotation: a day.
const DEFAULT_OVERLAP_S: u64 = 86_400;
use crate::auth::signed::MAX_SECONDS;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "backend_not_found",
        &format!("there is no signed access backend '{id}'"),
        &[],
    )
}

fn parse<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(T, Result<String, Response>), Response> {
    let mut value = mutate::json_body(body)?;
    let revision = mutate::revision_of(headers, Some(&mut value));
    let parsed = serde_json::from_value::<T>(value).map_err(|e| bad_request(&e.to_string()))?;
    Ok((parsed, revision))
}

fn signed<'a>(config: &'a Config, id: &str) -> Option<&'a SignedAuthBackend> {
    config.auth.backends.iter().find_map(|b| match b {
        AuthBackend::Signed(s) if s.id == id => Some(s),
        _ => None,
    })
}

fn signed_mut<'a>(
    config: &'a mut Config,
    id: &str,
) -> Result<&'a mut SignedAuthBackend, MutationError> {
    config
        .auth
        .backends
        .iter_mut()
        .find_map(|b| match b {
            AuthBackend::Signed(s) if s.id == id => Some(s),
            _ => None,
        })
        .ok_or_else(|| {
            MutationError::rejected(
                404,
                "backend_not_found",
                format!("there is no signed access backend '{id}'"),
            )
        })
}

/// The policies that name backend `id`.
fn used_by(config: &Config, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let names = |p: Option<&gammity_config::model::PlayPolicy>| {
        p.and_then(|p| p.backend.as_deref()) == Some(id)
    };
    if names(Some(&config.auth.play)) {
        out.push("auth.play".to_owned());
    }
    if names(Some(&config.auth.publish)) {
        out.push("auth.publish".to_owned());
    }
    for s in &config.streams {
        if names(s.play.as_ref()) {
            out.push(format!("streams[{}].play", s.id));
        }
        if names(s.dvr.as_ref().and_then(|d| d.play.as_ref())) {
            out.push(format!("streams[{}].dvr.play", s.id));
        }
        for o in &s.outputs {
            let (oid, play) = match o {
                Output::HttpTs(h) => (&h.id, h.play.as_ref()),
                Output::Srt(r) => (&r.id, r.play.as_ref()),
                Output::Rtmp(r) => (&r.id, r.play.as_ref()),
                Output::Rtsp(r) => (&r.id, r.play.as_ref()),
                _ => continue,
            };
            if names(play) {
                out.push(format!("streams[{}].outputs[{oid}].play", s.id));
            }
        }
        for i in &s.inputs {
            let (iid, publish) = match i {
                Input::Srt(srt) => (&srt.id, srt.publish.as_ref()),
                Input::Rtmp(rtmp) => (&rtmp.id, rtmp.publish.as_ref()),
                _ => continue,
            };
            if names(publish) {
                out.push(format!("streams[{}].inputs[{iid}].publish", s.id));
            }
        }
    }
    out
}

/// What the API shows of a backend at `now`.
#[must_use]
pub fn backend_info(config: &Config, b: &SignedAuthBackend, now: u64) -> SignedBackendInfo {
    let built = Keyring::from_config(b);
    let signing = built
        .as_ref()
        .ok()
        .and_then(|k| k.signing_key(now))
        .map(|k| k.kid().to_owned());
    let keys = b
        .keys
        .iter()
        .map(|k| {
            let key = Key::from_config(k).ok();
            let retired = k.retire_at.is_some_and(|t| t <= now);
            let state = if retired {
                SigningKeyState::Retired
            } else if signing.as_deref() == Some(&k.kid) {
                SigningKeyState::Signing
            } else if k.retire_at.is_some() {
                SigningKeyState::Retiring
            } else {
                SigningKeyState::Active
            };
            SigningKeyInfo {
                kid: k.kid.clone(),
                alg: k.alg,
                jwt_alg: jwt_alg(k.alg).to_owned(),
                state,
                can_sign: key.as_ref().is_some_and(Key::can_sign),
                public_key: key.as_ref().and_then(Key::public_key),
                created: k.created,
                retire_at: k.retire_at,
            }
        })
        .collect();
    SignedBackendInfo {
        id: b.id.clone(),
        keys,
        revoked: b.revoked.len(),
        problem: built.err(),
        used_by: used_by(config, &b.id),
    }
}

/// `GET /access/signed`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let now = now();
    let list: Vec<SignedBackendInfo> = config
        .auth
        .backends
        .iter()
        .filter_map(|b| match b {
            AuthBackend::Signed(s) => Some(backend_info(&config, s, now)),
            _ => None,
        })
        .collect();
    ok(&api, &list)
}

fn write_answer(api: &ApiState, id: String) -> impl FnOnce(&Revision) -> SignedBackendWrite {
    let api = api.clone();
    move |revision| {
        let config = api.config().config();
        let backend = signed(&config, &id).map_or_else(
            || SignedBackendInfo {
                id: id.clone(),
                keys: Vec::new(),
                revoked: 0,
                problem: None,
                used_by: Vec::new(),
            },
            |b| backend_info(&config, b, now()),
        );
        SignedBackendWrite {
            backend,
            revision: revision.short().to_owned(),
        }
    }
}

/// `POST /access/signed`.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse::<CreateSignedBackend>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match revision {
        Ok(r) => r,
        Err(r) => return r,
    };
    let id = match req.id.clone() {
        Some(id) => id,
        None => {
            let config = api.config().config();
            gammity_config::ids::id_from_name(
                Some("viewers"),
                "viewers",
                config.auth.backends.iter().map(AuthBackend::id),
            )
        }
    };
    let alg = req.alg.unwrap_or_default();
    let created = id.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            if config.auth.backends.iter().any(|b| b.id() == id) {
                return Err(MutationError::rejected(
                    409,
                    "backend_exists",
                    format!("an access backend '{id}' already exists"),
                ));
            }
            let key = crate::auth::signed::new_key(alg, &[], now())
                .map_err(|e| MutationError::rejected(500, "internal", e))?;
            config
                .auth
                .backends
                .push(AuthBackend::Signed(SignedAuthBackend::new(
                    id.clone(),
                    vec![key],
                )));
            if req.use_for_play {
                config.auth.play.backend = Some(id);
            }
            Ok(())
        },
        write_answer(&api, created),
    )
    .await
}

/// `POST /access/signed/{id}/keys`.
pub(crate) async fn rotate(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse::<RotateSigningKey>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match revision {
        Ok(r) => r,
        Err(r) => return r,
    };
    let overlap = req.overlap_s.unwrap_or(DEFAULT_OVERLAP_S);
    if overlap > MAX_SECONDS {
        return bad_request("overlap_s must be at most 31536000 (a year)");
    }
    let target = id.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let b = signed_mut(config, &target)?;
            crate::auth::signed::rotate(b, req.alg, overlap, now())
                .map_err(|e| MutationError::rejected(500, "internal", e))?;
            Ok(())
        },
        write_answer(&api, id),
    )
    .await
}

/// `DELETE /access/signed/{id}/keys/{kid}`.
pub(crate) async fn remove_key(
    State(api): State<ApiState>,
    Path((id, kid)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let revision = match mutate::revision_of(&headers, None) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let target = id.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let b = signed_mut(config, &target)?;
            let Some(i) = b.keys.iter().position(|k| k.kid == kid) else {
                return Err(MutationError::rejected(
                    404,
                    "key_not_found",
                    format!("backend '{target}' has no key '{kid}'"),
                ));
            };
            if b.keys.len() == 1 {
                return Err(MutationError::rejected(
                    409,
                    "last_key",
                    "the last key of a backend cannot be removed; rotate first",
                ));
            }
            b.keys.remove(i);
            Ok(())
        },
        write_answer(&api, id),
    )
    .await
}

/// `POST /access/signed/{id}/keys/{kid}/secret`.
pub(crate) async fn reveal(
    State(api): State<ApiState>,
    Path((id, kid)): Path<(String, String)>,
) -> Response {
    let config = api.config().config();
    let Some(b) = signed(&config, &id) else {
        return not_found(&id);
    };
    let Some(k) = b.keys.iter().find(|k| k.kid == kid) else {
        return fail(
            StatusCode::NOT_FOUND,
            "key_not_found",
            &format!("backend '{id}' has no key '{kid}'"),
            &[],
        );
    };
    let Some(secret) = k.secret.as_ref() else {
        return fail(
            StatusCode::CONFLICT,
            "no_secret",
            "gammity only holds the public key of this key",
            &[],
        );
    };
    // A key kept in the environment is shown as its `${env:NAME}` reference, never as the
    // value: the reference names where the key lives, while resolving it here would let
    // anyone who may edit the config read any variable of the process environment.
    if let SecretKind::Env(_) = secret.kind() {
        tracing::info!(backend = %id, kid = %kid, "reference of a viewer token key shown");
        return no_store(ok(
            &api,
            &SigningKeySecret {
                kid: k.kid.clone(),
                alg: k.alg,
                secret: secret.raw().to_owned(),
                private_key_pem: None,
            },
        ));
    }
    let secret = match secret.resolve() {
        Ok(s) => s.into_owned(),
        Err(e) => {
            return fail(
                StatusCode::CONFLICT,
                "secret_unresolvable",
                &e.to_string(),
                &[],
            );
        }
    };
    let private_key_pem = match k.alg {
        SigningAlg::Hs256 => None,
        SigningAlg::Ed25519 => gammity_config::validate::key_bytes(&secret)
            .map(|s| crate::auth::signed::ed25519_pem(&s)),
    };
    tracing::info!(backend = %id, kid = %kid, "secret of a viewer token key shown");
    no_store(ok(
        &api,
        &SigningKeySecret {
            kid: k.kid.clone(),
            alg: k.alg,
            secret,
            private_key_pem,
        },
    ))
}

/// `GET /access/signed/{id}/jwks`.
pub(crate) async fn jwks(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(b) = signed(&config, &id) else {
        return not_found(&id);
    };
    match Keyring::from_config(b) {
        Ok(keyring) => {
            let body = viewer_token::jwks(&keyring, now());
            (
                [(axum::http::header::CONTENT_TYPE, "application/jwk-set+json")],
                body.to_string(),
            )
                .into_response()
        }
        Err(e) => fail(StatusCode::CONFLICT, "backend_unusable", &e, &[]),
    }
}

/// `POST /access/signed/{id}/sign`.
pub(crate) async fn sign(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, _) = match parse::<SignTokenRequest>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let config = api.config().config();
    let Some(b) = signed(&config, &id) else {
        return not_found(&id);
    };
    match crate::auth::signed::sign_for(b, &req, now()) {
        Ok(t) => no_store(ok(&api, &t)),
        Err(e) => bad_request(&e),
    }
}

/// `POST /access/signed/{id}/revoke`.
pub(crate) async fn revoke(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse::<RevokeToken>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match revision {
        Ok(r) => r,
        Err(r) => return r,
    };
    if req.jti.is_empty() {
        return bad_request("jti must not be empty");
    }
    let target = id.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let b = signed_mut(config, &target)?;
            if !b.revoked.contains(&req.jti) {
                b.revoked.push(req.jti);
            }
            Ok(())
        },
        write_answer(&api, id),
    )
    .await
}
