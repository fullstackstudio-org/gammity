//! One ACME (RFC 8555) order with the HTTP-01 challenge, through `instant-acme` over the
//! workspace's reqwest client (rustls with ring, the platform's roots).
//!
//! The account is created once per CA and kept in `<data_dir>/acme/account-<tag>.json`
//! (mode 0600: it holds the account key). The certificate key is a new ECDSA P-256 key for
//! every order; the CSR is made with rcgen. The challenge answers live in memory
//! ([`Challenges`]) and are served by every listener on port 80 and every listener with the
//! `acme` role. Keys never reach the log.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::BodyExt as _;
use instant_acme::{
    Account, AccountCredentials, BodyWrapper, BytesResponse, ChallengeType, HttpClient, Identifier,
    NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use serde::{Deserialize, Serialize};

use crate::tls_material;

/// The longest one HTTP request to the CA may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the CA may take to validate the challenges.
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the CA may take to issue after the CSR.
const ISSUE_TIMEOUT: Duration = Duration::from_secs(120);

/// The HTTP-01 answers of the orders in progress: token -> key authorization.
#[derive(Debug, Clone, Default)]
pub struct Challenges {
    inner: Arc<Mutex<HashMap<String, String>>>,
}

impl Challenges {
    /// The key authorization of `token`, while an order waits for it.
    #[must_use]
    pub fn get(&self, token: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
            .cloned()
    }

    fn insert(&self, token: String, answer: String) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token, answer);
    }

    fn remove(&self, token: &str) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token);
    }
}

/// Removes the answers of one order when it ends, however it ends.
struct Published<'a> {
    challenges: &'a Challenges,
    tokens: Vec<String>,
}

impl Drop for Published<'_> {
    fn drop(&mut self) {
        for t in &self.tokens {
            self.challenges.remove(t);
        }
    }
}

/// Where an order is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Looking up the DNS records of the domains.
    CheckingDns,
    /// Signing in to the CA and placing the order.
    Ordering,
    /// The CA fetches the challenge answers.
    Validating,
    /// The CA signs the certificate.
    Issuing,
    /// Writing the certificate for the listener.
    Installing,
}

/// Why an order failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueError {
    /// For people (never holds a key).
    pub message: String,
    /// The CA answered with a rate limit; wait at least this long.
    pub rate_limited: Option<Duration>,
}

impl IssueError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            rate_limited: None,
        }
    }
}

/// A certificate as the CA issued it.
pub struct Issued {
    /// The chain, PEM, leaf first.
    pub chain_pem: String,
    /// The private key, PEM (PKCS#8).
    pub key_pem: String,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("chain_pem", &self.chain_pem.len())
            .field("key_pem", &"<redacted>")
            .finish()
    }
}

/// The account file: the address it was made for, and the credentials (with the key).
#[derive(Serialize, Deserialize)]
struct AccountFile {
    email: String,
    credentials: AccountCredentials,
}

/// The HTTP client the ACME client uses: reqwest with rustls (ring), no redirects.
struct ReqwestHttp(reqwest::Client);

impl HttpClient for ReqwestHttp {
    fn request(
        &self,
        req: axum::http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            let body = body
                .collect()
                .await
                .map(http_body_util::Collected::to_bytes)
                .unwrap_or_default();
            let url = parts.uri.to_string();
            let mut builder = client.request(parts.method, &url).body(body);
            for (name, value) in &parts.headers {
                builder = builder.header(name, value);
            }
            let rsp = builder
                .send()
                .await
                .map_err(|e| instant_acme::Error::Other(Box::new(e.without_url())))?;
            let mut out = axum::http::Response::builder().status(rsp.status());
            for (name, value) in rsp.headers() {
                out = out.header(name, value);
            }
            let bytes = rsp
                .bytes()
                .await
                .map_err(|e| instant_acme::Error::Other(Box::new(e.without_url())))?;
            let (parts, ()) = out.body(())?.into_parts();
            Ok(BytesResponse {
                parts,
                body: Box::new(bytes),
            })
        })
    }
}

fn http_client() -> Result<Box<dyn HttpClient>, IssueError> {
    crate::auth::backend::install_crypto_provider();
    let client = reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| IssueError::new(format!("cannot build the HTTP client: {e}")))?;
    Ok(Box::new(ReqwestHttp(client)))
}

/// A message for people from an error of the ACME client; rate limits are recognised.
fn describe(context: &str, e: &instant_acme::Error) -> IssueError {
    match e {
        instant_acme::Error::Api(p) => {
            let kind = p
                .r#type
                .as_deref()
                .map(|t| t.trim_start_matches("urn:ietf:params:acme:error:"))
                .unwrap_or("error");
            let mut message = format!(
                "{context}: the CA answered {kind}: {}",
                p.detail.as_deref().unwrap_or("no detail")
            );
            for sub in &p.subproblems {
                if let Some(detail) = &sub.detail {
                    message.push_str("; ");
                    message.push_str(detail);
                }
            }
            IssueError {
                message,
                rate_limited: (kind == "rateLimited").then_some(super::schedule::RATE_LIMIT_WAIT),
            }
        }
        instant_acme::Error::Timeout(_) => {
            IssueError::new(format!("{context}: the CA did not answer in time"))
        }
        other => IssueError::new(format!("{context}: {other}")),
    }
}

/// Loads the account for `directory` from `path`, or creates one (and stores it, 0600).
async fn account(path: &Path, directory: &str, email: &str) -> Result<Account, IssueError> {
    let stored: Option<AccountFile> = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    if let Some(file) = stored {
        let account = Account::builder_with_http(http_client()?)
            .from_credentials(file.credentials)
            .await
            .map_err(|e| describe("cannot reach the ACME server", &e))?;
        if file.email != email {
            let contact = format!("mailto:{email}");
            account
                .update_contacts(&[contact.as_str()])
                .await
                .map_err(|e| describe("cannot change the account address", &e))?;
            if let Ok(text) = std::fs::read(path) {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&text).unwrap_or_default();
                value["email"] = serde_json::Value::String(email.to_owned());
                if let Ok(bytes) = serde_json::to_vec_pretty(&value) {
                    let _ = tls_material::write_private(path, &bytes);
                }
            }
        }
        return Ok(account);
    }
    let contact = format!("mailto:{email}");
    let (account, credentials) = Account::builder_with_http(http_client()?)
        .create(
            &NewAccount {
                contact: &[contact.as_str()],
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            directory.to_owned(),
            None,
        )
        .await
        .map_err(|e| describe("cannot create the ACME account", &e))?;
    if let Some(dir) = path.parent() {
        tls_material::create_private_dir(dir)
            .map_err(|e| IssueError::new(format!("cannot create {}: {e}", dir.display())))?;
    }
    let bytes = serde_json::to_vec_pretty(&AccountFile {
        email: email.to_owned(),
        credentials,
    })
    .map_err(|e| IssueError::new(format!("cannot store the account: {e}")))?;
    tls_material::write_private(path, &bytes)
        .map_err(|e| IssueError::new(format!("cannot write {}: {e}", path.display())))?;
    tracing::info!(directory, "ACME account created");
    Ok(account)
}

/// Orders a certificate for `domains` from the CA at `directory` and answers its HTTP-01
/// challenges through `challenges`. `phase` hears where the order is.
///
/// # Errors
///
/// What went wrong, for people; a rate limit says how long to wait.
pub async fn issue(
    directory: &str,
    email: &str,
    domains: &[String],
    account_file: &Path,
    challenges: &Challenges,
    phase: &(dyn Fn(Phase) + Send + Sync),
) -> Result<Issued, IssueError> {
    phase(Phase::Ordering);
    let account = account(account_file, directory, email).await?;
    let identifiers: Vec<Identifier> = domains.iter().map(|d| Identifier::Dns(d.clone())).collect();
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(|e| describe("the order was refused", &e))?;
    let mut published = Published {
        challenges,
        tokens: Vec::new(),
    };
    {
        let mut authorizations = order.authorizations();
        while let Some(next) = authorizations.next().await {
            let mut authz = next.map_err(|e| describe("cannot read an authorization", &e))?;
            match authz.status {
                instant_acme::AuthorizationStatus::Valid => continue,
                instant_acme::AuthorizationStatus::Pending => {}
                other => {
                    return Err(IssueError::new(format!(
                        "an authorization of the order is {other:?}"
                    )));
                }
            }
            let name = authz.identifier().to_string();
            let mut challenge = authz.challenge(ChallengeType::Http01).ok_or_else(|| {
                IssueError::new(format!("the CA offers no HTTP-01 challenge for {name}"))
            })?;
            let answer = challenge.key_authorization().as_str().to_owned();
            let token = challenge.token.clone();
            challenges.insert(token.clone(), answer);
            published.tokens.push(token);
            challenge
                .set_ready()
                .await
                .map_err(|e| describe("the challenge was refused", &e))?;
        }
    }
    phase(Phase::Validating);
    let retry = RetryPolicy::new()
        .initial_delay(Duration::from_millis(250))
        .backoff(1.6)
        .timeout(VALIDATION_TIMEOUT);
    let status = order
        .poll_ready(&retry)
        .await
        .map_err(|e| describe("the domains were not validated", &e))?;
    if status != OrderStatus::Ready {
        let mut why = Vec::new();
        let mut authorizations = order.authorizations();
        while let Some(Ok(mut authz)) = authorizations.next().await {
            if let Ok(state) = authz.refresh().await {
                let name = state.identifier().to_string();
                why.extend(state.challenges.iter().filter_map(|c| {
                    c.error
                        .as_ref()
                        .map(|p| format!("{name}: {}", p.detail.as_deref().unwrap_or("invalid")))
                }));
            }
        }
        let detail = if why.is_empty() {
            format!("the order is {status:?}")
        } else {
            why.join("; ")
        };
        return Err(IssueError::new(format!(
            "the domains were not validated ({detail}): the CA must reach \
             http://<domain>/.well-known/acme-challenge/ on port 80 of this host"
        )));
    }
    drop(published);
    phase(Phase::Issuing);
    let key = rcgen::KeyPair::generate()
        .map_err(|e| IssueError::new(format!("cannot make a key: {e}")))?;
    let params = rcgen::CertificateParams::new(domains.to_vec())
        .map_err(|e| IssueError::new(format!("cannot make the request: {e}")))?;
    let csr = params
        .serialize_request(&key)
        .map_err(|e| IssueError::new(format!("cannot make the request: {e}")))?;
    order
        .finalize_csr(csr.der())
        .await
        .map_err(|e| describe("the CA refused the certificate request", &e))?;
    let retry = RetryPolicy::new()
        .initial_delay(Duration::from_millis(250))
        .backoff(1.6)
        .timeout(ISSUE_TIMEOUT);
    let chain_pem = order
        .poll_certificate(&retry)
        .await
        .map_err(|e| describe("the certificate was not issued", &e))?;
    Ok(Issued {
        chain_pem,
        key_pem: key.serialize_pem(),
    })
}
