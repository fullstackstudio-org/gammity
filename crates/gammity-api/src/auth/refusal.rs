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
//! Whatever the clients do, at most [`MAX_PER_SECOND`] refusal lines are logged per second in
//! total (a scan from many addresses cannot flood the log either); the next line that gets
//! through says how many were left out in `capped`.
//!
//! A query parameter name that looks like a secret (longer than [`MAX_NAME`] characters, or
//! a long mix of letters and digits: `?0f3a9c...` with no value) is logged as `<redacted>`.
//!
//! Identical lines (same source, backend, stream, output, client address, status, reason and
//! cached or fresh)
//! are logged once per [`WINDOW`]; the next line after the window says how many were
//! suppressed in `suppressed`, so a client that retries every second cannot flood the log.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::access::{AccessRequest, Decision};

use super::backend::Detail;

/// Identical refusals are logged once per this long.
pub const WINDOW: Duration = Duration::from_secs(30);
/// Most refusal lines logged per second, over all clients.
pub const MAX_PER_SECOND: u32 = 20;
/// Longest query parameter name that is logged as it is.
pub const MAX_NAME: usize = 24;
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
    /// The start of the current second and the lines logged in it.
    second: Mutex<Option<(Instant, u32)>>,
    /// Lines left out by the global cap since the last line that got through.
    capped: AtomicU64,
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
        {
            let mut second = self.second.lock().unwrap_or_else(PoisonError::into_inner);
            let current = match *second {
                Some((at, n)) if now.duration_since(at) < Duration::from_secs(1) => (at, n),
                _ => (now, 0),
            };
            if current.1 >= MAX_PER_SECOND {
                *second = Some(current);
                self.capped.fetch_add(1 + suppressed, Ordering::Relaxed);
                return;
            }
            *second = Some((current.0, current.1 + 1));
        }
        let capped = self.capped.swap(0, Ordering::Relaxed);
        let detail = source.detail.as_ref();
        let mut names: Vec<&str> = Vec::new();
        for (k, _) in &request.query {
            let shown = if looks_secret(k) {
                "<redacted>"
            } else {
                k.as_str()
            };
            if !names.contains(&shown) {
                names.push(shown);
            }
        }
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
            capped,
            "access refused"
        );
    }
}

/// Whether a query parameter name is probably a secret that was sent as a bare key: very long,
/// or a long run of letters and digits (a hex or base64 token).
fn looks_secret(name: &str) -> bool {
    if name.chars().count() > MAX_NAME {
        return true;
    }
    name.chars().count() >= 16
        && name.chars().all(|c| c.is_ascii_alphanumeric())
        && name.chars().any(|c| c.is_ascii_digit())
        && name.chars().any(|c| c.is_ascii_alphabetic())
}

/// Printable and bounded, so a client cannot forge log lines.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(MAX_UA).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_look_like_secrets_are_hidden() {
        for secret in [
            "0f3a9c1d27b4e5f68a90b1c2d3e4f506",
            "f3a9c1d27b4e5f68a90b",
            "a-very-long-parameter-name-that-is-not-ok",
            "",
        ] {
            assert!(
                secret.is_empty() || looks_secret(secret),
                "{secret} must be hidden"
            );
        }
        for name in [
            "token",
            "box",
            "q_token",
            "password",
            "session_ident",
            "abcdefghijklmnop",
        ] {
            assert!(!looks_secret(name), "{name} is a normal name");
        }
    }
}
