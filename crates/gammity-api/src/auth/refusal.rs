//! The log line of a refused client.
//!
//! Every refusal (the allow list, `require`, a `static` or `http` backend, `on_error`) is one
//! `warn` line with the same fields, so an operator can see why a client was blocked:
//!
//! `source` (`allow_list`, `require_user`, `static`, `http`, `broken`), `backend` (the backend
//! id, empty for the built-in checks), `stream`, `output`, `protocol`, `ip`, `ua`, `status`
//! (what the backend answered: the HTTP status, `timeout` or `error`; empty for the built-in
//! checks and static backends), `client_status` (what the client gets), `reason`, `cached`
//! (the answer came from the backend cache), `on_error` (the backend could not be asked and
//! `on_error` decided), `recheck` and `query` (the NAMES of the query parameters).
//!
//! Never logged: the token, passwords, query values, the SRT stream id, the backend URL and
//! the values of the backend's headers. The user agent is logged (it is not a credential); it
//! is cleaned of control characters and cut at [`MAX_UA`].
//!
//! Identical lines (same source, backend, stream, output, client address, status, reason and
//! cached or fresh)
//! are logged once per [`WINDOW`]; the next line after the window says how many were
//! suppressed in `suppressed`, so a client that retries every second cannot flood the log.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::access::{AccessRequest, Decision};

use super::backend::Detail;

/// Identical refusals are logged once per this long.
pub const WINDOW: Duration = Duration::from_secs(30);
/// Most distinct refusals tracked for rate limiting.
const MAX_TRACKED: usize = 4096;
/// Longest user agent and parameter-name list logged.
const MAX_UA: usize = 200;

/// Where a refusal came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// `allow_list`, `require_user`, `static`, `http` or `broken`.
    pub kind: &'static str,
    /// The backend, when one decided.
    pub detail: Option<Detail>,
}

impl Source {
    /// A built-in check of the policy.
    #[must_use]
    pub fn policy(kind: &'static str) -> Self {
        Self { kind, detail: None }
    }

    /// A backend.
    #[must_use]
    pub fn backend(detail: Detail) -> Self {
        Self {
            kind: detail.kind,
            detail: Some(detail),
        }
    }
}

/// Logs refusals, at most one identical line per [`WINDOW`].
#[derive(Debug, Default)]
pub struct RefusalLog {
    seen: Mutex<HashMap<String, (Instant, u64)>>,
}

impl RefusalLog {
    /// Logs the refusal `decision` of `request` at `warn` (unless an identical one was logged
    /// within the window).
    pub fn log(&self, request: &AccessRequest, decision: &Decision, source: &Source) {
        self.log_at(Instant::now(), request, decision, source);
    }

    fn log_at(&self, now: Instant, request: &AccessRequest, decision: &Decision, source: &Source) {
        let backend = source.detail.as_ref().map_or("", |d| d.backend.as_str());
        let status = source
            .detail
            .as_ref()
            .and_then(|d| d.status.as_deref())
            .unwrap_or("");
        let reason = decision.reason.as_deref().unwrap_or("");
        let ip = request.ip.map(|ip| ip.to_string()).unwrap_or_default();
        let cached = source.detail.as_ref().is_some_and(|d| d.cached);
        let key = format!(
            "{}|{backend}|{}|{}|{ip}|{status}|{reason}|{cached}",
            source.kind, request.stream, request.output
        );
        let suppressed = {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            if seen.len() >= MAX_TRACKED && !seen.contains_key(&key) {
                seen.retain(|_, (at, _)| now.duration_since(*at) < WINDOW);
                if seen.len() >= MAX_TRACKED {
                    seen.clear();
                }
            }
            match seen.get_mut(&key) {
                Some((at, count)) if now.duration_since(*at) < WINDOW => {
                    *count += 1;
                    return;
                }
                Some((at, count)) => {
                    let n = std::mem::take(count);
                    *at = now;
                    n
                }
                None => {
                    seen.insert(key, (now, 0));
                    0
                }
            }
        };
        let detail = source.detail.as_ref();
        let names: Vec<&str> = request.query.iter().map(|(k, _)| k.as_str()).collect();
        tracing::warn!(
            source = source.kind,
            backend,
            stream = %request.stream,
            output = %request.output,
            protocol = %request.protocol,
            ip,
            ua = %clean(request.user_agent.as_deref().unwrap_or("")),
            status,
            client_status = decision.deny.http_status(),
            reason = %clean(reason),
            cached = detail.is_some_and(|d| d.cached),
            on_error = detail.is_some_and(|d| d.on_error),
            recheck = request.recheck,
            query = %clean(&names.join(",")),
            suppressed,
            "access refused"
        );
    }
}

/// Printable and bounded, so a client cannot forge log lines.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(MAX_UA).collect()
}
