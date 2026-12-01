//! Two-factor authentication of dashboard users (TOTP, see [`super::totp`]):
//!
//! - `POST /auth/2fa/setup`: starts a setup for the logged-in user and answers the secret
//!   (base32), the `otpauth://` URI and its QR code as SVG. Nothing is stored yet; the setup
//!   lives in memory for ten minutes.
//! - `POST /auth/2fa/confirm` `{ "code" }`: a code of the authenticator app proves the setup;
//!   the secret and the hashes of ten new recovery codes are written to the user's entry in
//!   the config (`users[].totp`) and the recovery codes are answered once.
//! - `POST /auth/2fa/disable` `{ "password" }`: the user turns it off again (refused with
//!   `409 two_factor_required` while `auth.require_2fa` applies to them).
//! - `POST /users/{name}/2fa/reset` (admin): removes the second factor of another user, for
//!   example after a lost phone. Locally, `gammity user reset-2fa <name>` does the same.
//!
//! The own-account routes are for dashboard sessions only (API tokens have no second factor);
//! the revision is optional there, like for `POST /auth/password`.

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

use super::handlers::now_step;
use super::{Principal, Via, password, totp};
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

/// The user name of a dashboard session, or the ready refusal.
fn session_user(principal: Option<Extension<Principal>>) -> Result<String, Response> {
    match principal {
        Some(Extension(Principal {
            user: Some(user),
            via: Via::Session { .. },
            ..
        })) => Ok(user),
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
        Ok(u) => u,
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
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let user = match session_user(principal) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let (req, revision) = match parse::<TwoFactorConfirmRequest>(&api, &headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let secret = match api.auth().confirm_enrolment(&user, &req.code, now_step()) {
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
    mutate::run(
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
            Ok(())
        },
        move |revision| TwoFactorConfirmed {
            name,
            revision: revision.short().to_owned(),
            recovery_codes: codes,
        },
    )
    .await
}

/// `POST /auth/2fa/disable`.
pub(crate) async fn disable(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let user = match session_user(principal) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let (req, revision) = match parse::<TwoFactorDisableRequest>(&api, &headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (stored, required) = {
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
        )
    };
    if required {
        return fail(
            StatusCode::CONFLICT,
            "two_factor_required",
            "auth.require_2fa requires two-factor authentication for this account",
            &[],
        );
    }
    if req.password.len() > 1024 || !password::verify(req.password, Some(stored)).await {
        return fail(
            StatusCode::FORBIDDEN,
            "wrong_password",
            "the password is not correct",
            &[],
        );
    }
    let name = user.clone();
    let forget = user.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            config
                .users
                .iter_mut()
                .find(|u| u.name == user)
                .ok_or_else(|| not_found(&user))?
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
