//! Two-factor authentication of dashboard users (TOTP, see [`super::totp`]):
//!
//! - `POST /auth/2fa/setup`: starts a setup for the logged-in user and answers the secret
//!   (base32), the `otpauth://` URI and its QR code as SVG. Nothing is stored yet; the setup
//!   lives in memory for ten minutes.
//! - `POST /auth/2fa/confirm` `{ "code" }`: a code of the authenticator app proves the setup;
//!   the secret and the hashes of ten new recovery codes are written to the user's entry in
//!   the config (`users[].totp`) and the recovery codes are answered once.
//! - `POST /auth/2fa/disable` `{ "password", "code" }`: the user turns it off again with the
//!   password and a current code (or a recovery code); refused with `409 two_factor_required`
//!   while `auth.require_2fa` applies to them. Limited like logins, per user and address.
//! - `POST /users/{name}/2fa/reset` (admin): removes the second factor of another user, for
//!   example after a lost phone. Locally, `gammity user reset-2fa <name>` does the same.
//!
//! The own-account routes are for dashboard sessions only (API tokens have no second factor);
//! the revision is optional there, like for `POST /auth/password`. A change of the second
//! factor ends every other session of the user (see [`super::credential_fingerprint`]); the
//! session that made it stays logged in.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::model::UserTotp;
use gammity_config::{MutationError, Secret, base32};

use std::net::SocketAddr;

use axum::extract::ConnectInfo;

use super::handlers::{
    OwnSession, complete_own_change, finish_password_check, now_step, reserve_password_check,
};
use super::{ClientIp, Principal, Via, password, totp};
use crate::ApiState;
use crate::dto::{
    TwoFactorConfirmRequest, TwoFactorConfirmed, TwoFactorDisableRequest, TwoFactorSetupInfo,
    UserWrite,
};
use crate::router::{fail, ok};
use crate::routes::mutate;

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// The user name and principal of a dashboard session, or the ready refusal.
fn session_user(principal: Option<Extension<Principal>>) -> Result<(String, Principal), Response> {
    match principal {
        Some(Extension(
            p @ Principal {
                user: Some(_),
                via: Via::Session { .. },
                ..
            },
        )) => Ok((p.user.clone().unwrap_or_default(), p)),
        _ => Err(bad_request(
            "only a user logged in to the dashboard can manage their two-factor authentication",
        )),
    }
}

/// Parses the body into `T`; the revision is optional (the running one by default).
fn parse<T: serde::de::DeserializeOwned>(
    api: &ApiState,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(T, String), Response> {
    let mut value = mutate::json_body(body)?;
    let revision = mutate::revision_of(headers, Some(&mut value))
        .ok()
        .unwrap_or_else(|| api.config().revision().as_str().to_owned());
    let parsed = serde_json::from_value::<T>(value).map_err(|e| bad_request(&e.to_string()))?;
    Ok((parsed, revision))
}

fn not_found(name: &str) -> MutationError {
    MutationError::rejected(
        404,
        "user_not_found",
        format!("user '{name}' does not exist"),
    )
}

/// `POST /auth/2fa/setup`.
pub(crate) async fn setup(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let user = match session_user(principal) {
        Ok((u, _)) => u,
        Err(r) => return r,
    };
    if !api.config().is_writable() {
        return fail(
            StatusCode::FORBIDDEN,
            "config_read_only",
            "the configuration is read-only: two-factor authentication cannot be stored",
            &[],
        );
    }
    let enabled = api
        .config()
        .config()
        .users
        .iter()
        .any(|u| u.name == user && u.totp.is_some());
    if enabled {
        return fail(
            StatusCode::CONFLICT,
            "two_factor_enabled",
            "two-factor authentication is already set up; turn it off first",
            &[],
        );
    }
    let Some(secret) = totp::new_secret() else {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "no randomness available",
            &[],
        );
    };
    let encoded = base32::encode(&secret);
    let uri = totp::otpauth_uri(&user, &encoded);
    let qr_svg = totp::qr_svg(&uri);
    api.auth().start_enrolment(&user, secret);
    ok(
        &api,
        &TwoFactorSetupInfo {
            secret: encoded,
            otpauth_uri: uri,
            qr_svg,
            digits: totp::DIGITS,
            period_s: u32::try_from(totp::STEP_S).unwrap_or(30),
        },
    )
}

/// `POST /auth/2fa/confirm`.
pub(crate) async fn confirm(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (user, caller) = match session_user(principal) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(own) = OwnSession::of(
        &api,
        &caller,
        tls.is_some(),
        connect.map(|c| c.0.0),
        &headers,
    ) else {
        return bad_request("only a dashboard session can set up two-factor authentication");
    };
    let (req, revision) = match parse::<TwoFactorConfirmRequest>(&api, &headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // The setup stays open until the secret is stored, so a failed write can be retried.
    let (secret, step) = match api.auth().check_enrolment(&user, &req.code, now_step()) {
        Ok(s) => s,
        Err(true) => {
            return fail(
                StatusCode::CONFLICT,
                "no_setup",
                "no two-factor setup is waiting (it expires after ten minutes); start again",
                &[],
            );
        }
        Err(false) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "invalid_code",
                "the code is not correct; check the time of the phone and try the next code",
                &[],
            );
        }
    };
    let Some((codes, hashes)) = totp::new_recovery_codes() else {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "no randomness available",
            &[],
        );
    };
    let encoded = base32::encode(&secret);
    let name = user.clone();
    let finished = user.clone();
    let auth = api.auth().clone();
    let token = own.token.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            let entry = config
                .users
                .iter_mut()
                .find(|u| u.name == user)
                .ok_or_else(|| not_found(&user))?;
            if entry.totp.is_some() {
                return Err(MutationError::rejected(
                    409,
                    "two_factor_enabled",
                    "two-factor authentication is already set up",
                ));
            }
            entry.totp = Some(UserTotp {
                secret: Secret::new(encoded),
                recovery_codes: hashes,
            });
            // This session stays logged in with the new credentials (every other one ends).
            auth.expect_own_change(&token, entry);
            Ok(())
        },
        move |revision| TwoFactorConfirmed {
            name,
            revision: revision.short().to_owned(),
            recovery_codes: codes,
        },
    )
    .await;
    if response.status().is_success() {
        api.auth().finish_enrolment(&finished, step);
    }
    complete_own_change(&api, &own.token, own.secure, response)
}

/// `POST /auth/2fa/disable`.
pub(crate) async fn disable(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (user, caller) = match session_user(principal) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(own) = OwnSession::of(
        &api,
        &caller,
        tls.is_some(),
        connect.map(|c| c.0.0),
        &headers,
    ) else {
        return bad_request("only a dashboard session can turn off two-factor authentication");
    };
    let (req, revision) = match parse::<TwoFactorDisableRequest>(&api, &headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (stored, required, totp_stored) = {
        let config = api.config().config();
        let Some(entry) = config.users.iter().find(|u| u.name == user && u.enabled) else {
            return fail(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "login required",
                &[],
            );
        };
        (
            entry.password_hash.clone(),
            config.auth.require_2fa.applies_to(entry.role),
            entry.totp.clone(),
        )
    };
    let Some(totp_stored) = totp_stored else {
        return fail(
            StatusCode::CONFLICT,
            "two_factor_disabled",
            "two-factor authentication is not set up",
            &[],
        );
    };
    if required {
        return fail(
            StatusCode::CONFLICT,
            "two_factor_required",
            "auth.require_2fa requires two-factor authentication for this account",
            &[],
        );
    }
    let (key, reserved) = match reserve_password_check(&api, &user, ip) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if req.password.len() > 1024 || !password::verify(req.password, Some(stored)).await {
        finish_password_check(&api, key, reserved, false);
        return fail(
            StatusCode::FORBIDDEN,
            "wrong_password",
            "the password is not correct",
            &[],
        );
    }
    // A current code (or a recovery code) proves the second factor too.
    let code = req.code.trim();
    // While the codes of the account are locked every code counts as wrong.
    let locked = api.auth().codes_locked(&user).is_some();
    let code_ok = !locked
        && if totp::looks_like_code(code) {
            totp_stored
                .secret
                .resolve()
                .ok()
                .and_then(|s| base32::decode(&s))
                .is_some_and(|k| api.auth().accept_totp(&user, &k, code, now_step()))
        } else {
            code.len() <= 64
                && totp::find_recovery_code(&totp_stored.recovery_codes, code).is_some()
        };
    finish_password_check(&api, key, reserved, code_ok);
    if code_ok {
        api.auth().code_passed(&user);
    } else if !locked && api.auth().code_failed(&user) {
        tracing::warn!(
            user = %user,
            client = ?ip,
            "too many wrong second-factor codes: the codes of the account are refused for a while"
        );
        api.audit().two_factor_locked(&user, ip);
    }
    if !code_ok {
        return fail(
            StatusCode::FORBIDDEN,
            "invalid_code",
            "the code is not correct or was used already",
            &[],
        );
    }
    let name = user.clone();
    let forget = user.clone();
    let auth = api.auth().clone();
    let token = own.token.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            let entry = config
                .users
                .iter_mut()
                .find(|u| u.name == user)
                .ok_or_else(|| not_found(&user))?;
            entry.totp = None;
            auth.expect_own_change(&token, entry);
            Ok(())
        },
        move |revision| UserWrite {
            name,
            revision: revision.short().to_owned(),
        },
    )
    .await;
    if response.status().is_success() {
        api.auth().forget_two_factor(&forget);
    }
    complete_own_change(&api, &own.token, own.secure, response)
}

/// `POST /users/{name}/2fa/reset`: an admin removes the second factor of a user.
pub(crate) async fn reset(
    State(api): State<ApiState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match mutate::revision_of(&headers, Some(&mut value)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let target = name.clone();
    let forget = name.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            config
                .users
                .iter_mut()
                .find(|u| u.name == target)
                .ok_or_else(|| not_found(&target))?
                .totp = None;
            Ok(())
        },
        move |revision| UserWrite {
            name,
            revision: revision.short().to_owned(),
        },
    )
    .await;
    if response.status().is_success() {
        api.auth().forget_two_factor(&forget);
    }
    response
}
