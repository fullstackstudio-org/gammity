//! TLS certificates of the HTTP listeners (admins only):
//!
//! - `GET /tls`: what every listener serves ([`crate::tls_status::TlsOverview`]).
//! - `POST /tls/inspect`: what uploaded files hold, without storing anything.
//! - `POST /tls/upload`: stores the assembled pair in `<data_dir>/tls/<name>/` (mode 0600) and
//!   points the listener at it (a config change like any other: audited, validated, with the
//!   confirm-or-rollback window when it is the listener of this dashboard session).
//! - `POST /tls/letsencrypt`: prepares a Let's Encrypt certificate (DNS check, certbot, the
//!   challenge listener) and returns the command to run as root; see [`crate::acme`].
//! - `GET /config/listeners/pending`, `POST /config/listeners/confirm`: the listener change that
//!   waits for its confirmation ([`crate::listener_guard`]).
//!
//! Files travel as base64 in JSON: `{ "files": [{ "name": "site.pfx", "data": "<base64>" }],
//! "password": "...", "listener": "0.0.0.0:443" }`.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::SystemTime;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::{Listener, ListenerRole, Tls};
use gammity_config::{MutationError, VersionSource};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::mutate;
use crate::ApiState;
use crate::acme;
use crate::listener_guard::{self, ConfirmError, Serving};
use crate::router::{fail, ok};
use crate::tls_material::{self, Analysis, Expectation, InputFile};

/// Most files one request may carry.
const MAX_FILES: usize = 8;

#[derive(Debug, Deserialize)]
struct UploadFile {
    name: String,
    /// Base64 (standard alphabet, padding optional; a `data:` URL prefix is ignored).
    data: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadBody {
    files: Vec<UploadFile>,
    #[serde(default)]
    password: Option<String>,
    /// The listener (its `bind`), required for an upload.
    #[serde(default)]
    listener: Option<String>,
    /// Host names clients use (the dashboard sends the one in its address bar).
    #[serde(default)]
    hosts: Vec<String>,
    /// The directory name under `<data_dir>/tls/` (default: the certificate's first name).
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    revision: Option<String>,
}

/// The answer of `POST /tls/inspect` and `POST /tls/upload`.
#[derive(Debug, Serialize)]
struct UploadResult {
    analysis: Analysis,
    /// Where the files were stored (upload only).
    #[serde(skip_serializing_if = "Option::is_none")]
    cert: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    listener: Option<String>,
}

fn bad(code: &str, message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, code, message, &[])
}

fn decode(data: &str) -> Option<Vec<u8>> {
    let data = data.trim();
    let data = match data.split_once(";base64,") {
        Some((prefix, rest)) if prefix.starts_with("data:") => rest,
        _ => data,
    };
    let clean: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    data_encoding::BASE64
        .decode(clean.as_bytes())
        .or_else(|_| data_encoding::BASE64_NOPAD.decode(clean.trim_end_matches('=').as_bytes()))
        .ok()
}

fn parse_body(body: &Bytes) -> Result<UploadBody, Response> {
    let value = mutate::json_body(body)?;
    serde_json::from_value(value).map_err(|e| bad("bad_request", &format!("invalid body: {e}")))
}

fn files_of(body: &UploadBody) -> Result<Vec<InputFile>, Response> {
    if body.files.is_empty() {
        return Err(bad("no_files", "send at least one file"));
    }
    if body.files.len() > MAX_FILES {
        return Err(bad(
            "too_many_files",
            &format!("at most {MAX_FILES} files at once"),
        ));
    }
    body.files
        .iter()
        .map(|f| {
            let data = decode(&f.data).ok_or_else(|| {
                bad(
                    "bad_file",
                    &format!("{}: the content is not valid base64", f.name),
                )
            })?;
            Ok(InputFile {
                name: f.name.chars().take(200).collect(),
                data,
            })
        })
        .collect()
}

/// The listener `bind` names, among the effective listeners of the running config.
fn find_listener(api: &ApiState, bind: &str) -> Result<Listener, Response> {
    let addr: SocketAddr = bind
        .parse()
        .map_err(|_| bad("bad_listener", &format!("{bind}: not an address:port")))?;
    let config = api.config().config();
    listener_guard::effective_listeners(&config.http.listeners)
        .into_iter()
        .find(|l| l.bind == addr)
        .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                "listener_not_found",
                &format!("no HTTP listener on {bind}"),
                &[],
            )
        })
}

fn expectation(api: &ApiState, body: &UploadBody, listener: Option<&Listener>) -> Expectation {
    let mut hosts: Vec<String> = body
        .hosts
        .iter()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty() && h != "localhost" && h != "127.0.0.1" && h != "::1")
        .take(8)
        .collect();
    if let Some(l) = listener {
        let ip = l.bind.ip().to_canonical();
        if !ip.is_unspecified() && !ip.is_loopback() && !hosts.contains(&ip.to_string()) {
            hosts.push(ip.to_string());
        }
    }
    Expectation {
        hosts,
        warn_days: api.config().config().monitoring.tls_expiry_days,
        now: SystemTime::now(),
    }
}

/// `GET /tls`.
pub(crate) async fn overview(State(api): State<ApiState>) -> Response {
    let store = api.config().clone();
    match tokio::task::spawn_blocking(move || {
        crate::tls_status::overview(&store.config(), store.path(), SystemTime::now())
    })
    .await
    {
        Ok(view) => ok(&api, &view),
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the certificates could not be read",
            &[],
        ),
    }
}

/// `POST /tls/inspect`.
pub(crate) async fn inspect(State(api): State<ApiState>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let files = match files_of(&body) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let listener = match body.listener.as_deref() {
        Some(b) => match find_listener(&api, b) {
            Ok(l) => Some(l),
            Err(r) => return r,
        },
        None => None,
    };
    let expect = expectation(&api, &body, listener.as_ref());
    let password = body.password.clone();
    let analysis = tokio::task::spawn_blocking(move || {
        tls_material::analyze(&files, password.as_deref(), &expect)
    })
    .await
    .unwrap_or_default();
    ok(
        &api,
        &UploadResult {
            analysis,
            cert: None,
            key: None,
            listener: listener.map(|l| l.bind.to_string()),
        },
    )
}

/// `POST /tls/upload`.
pub(crate) async fn upload(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(bind) = body.listener.clone() else {
        return bad(
            "listener_required",
            "say which listener gets the certificate",
        );
    };
    let listener = match find_listener(&api, &bind) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if listener.roles.contains(&ListenerRole::Cluster)
        && api
            .config()
            .config()
            .cluster
            .as_ref()
            .is_some_and(|c| c.tls.is_some())
    {
        return bad(
            "cluster_tls",
            "this listener uses the certificate of cluster.tls (mutual TLS); change that instead",
        );
    }
    let files = match files_of(&body) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let expect = expectation(&api, &body, Some(&listener));
    let password = body.password.clone();
    let analysis = tokio::task::spawn_blocking(move || {
        tls_material::analyze(&files, password.as_deref(), &expect)
    })
    .await
    .unwrap_or_default();
    let Some(material) = analysis.material().cloned() else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            axum::Json(json!({
                "ok": false,
                "error": {
                    "code": "unusable_certificate",
                    "message": format!("the files cannot be used: {}", analysis.error_text()),
                    "details": [],
                },
                "data": UploadResult { analysis, cert: None, key: None, listener: Some(bind) },
            })),
        )
            .into_response();
    };
    let config = api.config().config();
    let fallback = format!("listener-{}", listener.bind.port());
    let name = match body.name.as_deref() {
        Some(n) => tls_material::dir_name(None, n),
        None => tls_material::dir_name(analysis.leaf(), &fallback),
    };
    let dir = acme::tls_dir(&config, api.config().path(), &name);
    let stored = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || tls_material::store(&dir, &material)).await
    };
    let (cert, key): (PathBuf, PathBuf) = match stored {
        Ok(Ok(paths)) => paths,
        Ok(Err(e)) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_failed",
                &format!("cannot write {}: {e}", dir.display()),
                &[],
            );
        }
        Err(_) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the files could not be written",
                &[],
            );
        }
    };
    let leaf = analysis.leaf().cloned();
    if let Some(request) = crate::audit::context::current() {
        let mut hint = request.hint();
        hint.target = Some(bind.clone());
        hint.detail = Some(json!({
            "names": leaf.as_ref().map(|l| l.names.clone()),
            "fingerprint_sha256": leaf.as_ref().map(|l| l.fingerprint_sha256.clone()),
            "not_after": leaf.as_ref().map(|l| l.not_after.clone()),
            "dir": dir.display().to_string(),
        }));
        request.set_hint(hint);
    }
    let revision = match revision_or_running(&api, &headers, body.revision.clone()) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let tls = Tls {
        cert: cert.display().to_string(),
        key: key.display().to_string(),
    };
    let target = listener.clone();
    let result = UploadResult {
        analysis,
        cert: Some(tls.cert.clone()),
        key: Some(tls.key.clone()),
        listener: Some(bind),
    };
    mutate::run_as(
        &api,
        VersionSource::Api,
        revision,
        move |draft| {
            set_listener_tls(draft, &target, tls);
            Ok(())
        },
        move |_| result,
        None,
    )
    .await
}

/// Points `target` at `tls` (the default listener is written down when the config has none).
fn set_listener_tls(draft: &mut gammity_config::Draft, target: &Listener, tls: Tls) {
    let config = &mut **draft;
    if config.http.listeners.is_empty() {
        config.http.listeners = listener_guard::effective_listeners(&[]);
    }
    if let Some(l) = config
        .http
        .listeners
        .iter_mut()
        .find(|l| l.bind == target.bind)
    {
        l.tls = Some(tls);
    }
}

fn revision_or_running(
    api: &ApiState,
    headers: &HeaderMap,
    body: Option<String>,
) -> Result<String, Response> {
    let from_header = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok(from_header
        .or(body)
        .unwrap_or_else(|| api.config().revision().as_str().to_owned()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LetsEncryptBody {
    /// One or more domains (a list, or comma separated).
    domains: Vec<String>,
    email: String,
    #[serde(default)]
    listener: Option<String>,
    #[serde(default)]
    staging: bool,
    /// Add a listener on port 80 that serves only the challenge when there is none.
    #[serde(default)]
    create_http_listener: bool,
    #[serde(default)]
    revision: Option<String>,
}

/// The answer of `POST /tls/letsencrypt`.
#[derive(Debug, Clone, Serialize)]
struct LetsEncryptPlan {
    domains: Vec<String>,
    dns: Vec<acme::DnsCheck>,
    /// Where certbot is, when this process can see it.
    certbot: Option<String>,
    /// How to install certbot when it is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    install_hint: Option<String>,
    challenge: acme::Challenge,
    /// Whether a challenge listener on port 80 was added by this request.
    created_listener: bool,
    /// The command to run as root on this host.
    command: String,
    /// Why the dashboard does not run certbot itself.
    why_root: String,
}

/// `POST /tls/letsencrypt`.
pub(crate) async fn letsencrypt(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let body: LetsEncryptBody = match serde_json::from_value(value) {
        Ok(b) => b,
        Err(e) => return bad("bad_request", &format!("invalid body: {e}")),
    };
    let domains = acme::parse_domains(&body.domains);
    if domains.is_empty() {
        return bad("domains_required", "name at least one domain");
    }
    if let Some(d) = domains.iter().find(|d| !acme::valid_domain(d)) {
        return bad(
            "bad_domain",
            &format!("{d}: not a domain name Let's Encrypt can certify"),
        );
    }
    if domains.iter().any(|d| d.starts_with("*.")) {
        return bad(
            "wildcard",
            "wildcard certificates need the DNS challenge, which this setup does not do",
        );
    }
    let email = body.email.trim().to_owned();
    if !email.contains('@') || email.contains(char::is_whitespace) {
        return bad("bad_email", "an e-mail address is required for the account");
    }
    let listener = match body.listener.as_deref() {
        Some(b) => match find_listener(&api, b) {
            Ok(l) => Some(l.bind),
            Err(r) => return r,
        },
        None => None,
    };
    let config = api.config().config();
    let webroot = acme::webroot(&config, api.config().path());
    // The webroot exists (the service can write its data directory; certbot runs as root).
    let challenge_dir = webroot.join(".well-known").join("acme-challenge");
    if let Err(e) = std::fs::create_dir_all(&challenge_dir) {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "webroot_failed",
            &format!("cannot create {}: {e}", challenge_dir.display()),
            &[],
        );
    }
    let has_challenge = acme::challenge_listener(&config).is_some();
    let create = !has_challenge && body.create_http_listener;
    let challenge = if has_challenge || create {
        acme::Challenge::Webroot {
            webroot: webroot.display().to_string(),
        }
    } else {
        acme::Challenge::Standalone
    };
    let dns_domains = domains.clone();
    let dns =
        tokio::task::spawn_blocking(move || acme::dns_check(&dns_domains, &acme::host_addresses()))
            .await
            .unwrap_or_default();
    let certbot =
        crate::tls_status::overview(&config, api.config().path(), SystemTime::now()).certbot;
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gammity"));
    let config_path = std::fs::canonicalize(api.config().path())
        .unwrap_or_else(|_| api.config().path().to_path_buf());
    let mut command =
        acme::root_command(&exe, &config_path, &domains, &email, listener, body.staging);
    if matches!(challenge, acme::Challenge::Standalone) {
        command.push_str(" --standalone");
    }
    let plan = LetsEncryptPlan {
        domains,
        dns,
        install_hint: certbot.is_none().then(|| acme::INSTALL_HINT.to_owned()),
        certbot,
        challenge,
        created_listener: create,
        command,
        why_root: "certbot needs root (it writes /etc/letsencrypt and its account); the gammity \
                   service runs as its own user without privileges, so run this command on the \
                   server as root. It runs certbot, installs a deploy hook that copies every \
                   renewal into gammity's data directory, and points the listener at it."
            .to_owned(),
    };
    if let Some(request) = crate::audit::context::current() {
        let mut hint = request.hint();
        hint.target = Some(plan.domains.join(","));
        hint.detail = Some(json!({ "created_listener": create, "staging": body.staging }));
        request.set_hint(hint);
    }
    if !create {
        return ok(&api, &plan);
    }
    let revision = match revision_or_running(&api, &headers, body.revision) {
        Ok(r) => r,
        Err(r) => return r,
    };
    mutate::run_as(
        &api,
        VersionSource::Api,
        revision,
        |draft| {
            let config = &mut **draft;
            if config.http.listeners.is_empty() {
                config.http.listeners = listener_guard::effective_listeners(&[]);
            }
            let bind: SocketAddr = "0.0.0.0:80"
                .parse()
                .map_err(|_| MutationError::Io("bad address".to_owned()))?;
            config.http.listeners.push(Listener {
                bind,
                roles: vec![ListenerRole::Acme],
                tls: None,
            });
            Ok(())
        },
        move |_| plan,
        None,
    )
    .await
}

#[derive(Debug, Deserialize)]
struct ConfirmBody {
    token: String,
}

/// `GET /config/listeners/pending`.
pub(crate) async fn pending(
    State(api): State<ApiState>,
    serving: Option<Extension<Serving>>,
) -> Response {
    let serving = serving.map(|Extension(Serving(l))| l);
    let change = api.listener_guard().pending(serving.as_deref());
    ok(&api, &json!({ "pending": change }))
}

/// `POST /config/listeners/confirm`.
pub(crate) async fn confirm(
    State(api): State<ApiState>,
    serving: Option<Extension<Serving>>,
    body: Bytes,
) -> Response {
    let value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let body: ConfirmBody = match serde_json::from_value(value) {
        Ok(b) => b,
        Err(e) => return bad("bad_request", &format!("invalid body: {e}")),
    };
    let serving = serving.map(|Extension(Serving(l))| l);
    match api
        .listener_guard()
        .confirm(&body.token, serving.as_deref())
    {
        Ok(()) => {
            let via = serving.map(|l| l.bind.to_string());
            tracing::info!(via = ?via, "listener change confirmed");
            if let Some(request) = crate::audit::context::current() {
                let mut hint = request.hint();
                hint.target = via.clone();
                request.set_hint(hint);
            }
            ok(&api, &json!({ "confirmed": true, "via": via }))
        }
        Err(ConfirmError::NotPending) => fail(
            StatusCode::NOT_FOUND,
            "not_pending",
            "no listener change waits for confirmation with this token (it was confirmed, or rolled back)",
            &[],
        ),
        Err(ConfirmError::WrongListener(via)) => fail(
            StatusCode::CONFLICT,
            "wrong_listener",
            &format!(
                "confirm from the new address: this request came in on {via}, which is not one of the new listeners"
            ),
            &[],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn base64_with_and_without_data_url_and_padding() {
        assert_eq!(decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(
            decode("data:application/x-pkcs12;base64,aGVs\nbG8=").unwrap(),
            b"hello"
        );
        assert!(decode("***").is_none());
    }
}
