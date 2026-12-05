//! The audit context of one request.
//!
//! The access guard knows who calls and which route matched; the code that changes the
//! config knows what changed. The guard puts what it knows in a task-local for the duration of
//! a mutating request, [`AuditLog::config_change`](super::AuditLog::config_change) (called by
//! the one function every config mutation goes through) reads it, and whatever the request did
//! not record itself is recorded by the guard afterwards ([`catch_all`]), so a mutating route
//! cannot be added without an audit record.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::http::Method;
use serde_json::Value;

use super::record::Who;

tokio::task_local! {
    static CURRENT: Arc<RequestAudit>;
}

/// What a handler may say about its request: it overrides what the route table derives.
#[derive(Debug, Clone, Default)]
pub struct Hint {
    /// The action, when the route's own name is not specific enough (a bulk action).
    pub action: Option<String>,
    /// The target (the ids of a bulk action).
    pub target: Option<String>,
    /// More about the request.
    pub detail: Option<Value>,
}

/// The audit facts of one request.
#[derive(Debug)]
pub struct RequestAudit {
    /// Who calls.
    pub who: Who,
    /// The HTTP method.
    pub method: Method,
    /// The matched route, relative to `/api/v1` (`/streams/{id}`).
    pub template: String,
    /// The values of the route's parameters, in order.
    pub params: Vec<(String, String)>,
    handled: AtomicBool,
    hint: Mutex<Hint>,
}

impl RequestAudit {
    /// The audit facts of a request.
    #[must_use]
    pub fn new(who: Who, method: Method, template: &str, path: &str) -> Self {
        Self {
            who,
            method,
            template: template.to_owned(),
            params: params_of(template, path),
            handled: AtomicBool::new(false),
            hint: Mutex::new(Hint::default()),
        }
    }

    /// Says that the request recorded itself (or needs no record), so the guard adds none.
    pub fn mark_handled(&self) {
        self.handled.store(true, Ordering::Relaxed);
    }

    /// Whether the request recorded itself.
    #[must_use]
    pub fn handled(&self) -> bool {
        self.handled.load(Ordering::Relaxed)
    }

    /// Overrides parts of what the route table says about this request.
    pub fn set_hint(&self, hint: Hint) {
        *self.hint.lock().unwrap_or_else(PoisonError::into_inner) = hint;
    }

    /// The hint of the handler.
    #[must_use]
    pub fn hint(&self) -> Hint {
        self.hint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The audit facts of the request this code runs in, if it runs in a guarded request.
#[must_use]
pub fn current() -> Option<Arc<RequestAudit>> {
    CURRENT.try_with(Arc::clone).ok()
}

/// Runs `future` with `request` as its audit context.
pub async fn scope<F: std::future::Future>(request: Arc<RequestAudit>, future: F) -> F::Output {
    CURRENT.scope(request, future).await
}

/// The values of the `{...}` segments of `template` in `path`.
fn params_of(template: &str, path: &str) -> Vec<(String, String)> {
    template
        .split('/')
        .zip(path.split('/'))
        .filter_map(|(t, p)| {
            let name = t.strip_prefix('{')?.strip_suffix('}')?;
            Some((name.to_owned(), p.to_owned()))
        })
        .collect()
}

/// What a mutating route is called in the log: `(method, route, action)`. Routes that change
/// the config are found through the same table.
const ACTIONS: &[(&str, &str, &str)] = &[
    ("PUT", "/config", "config.put"),
    ("POST", "/tls/upload", "tls.upload"),
    ("POST", "/tls/letsencrypt", "tls.letsencrypt"),
    ("POST", "/tls/acme", "tls.acme"),
    ("POST", "/tls/acme/renew", "tls.acme"),
    (
        "POST",
        "/config/listeners/confirm",
        "config.listener_confirm",
    ),
    ("POST", "/config/reload", "config.reload"),
    ("POST", "/config/history/{rev}/restore", "config.restore"),
    ("POST", "/streams", "stream.create"),
    ("PUT", "/streams/{id}", "stream.update"),
    ("PATCH", "/streams/{id}", "stream.update"),
    ("DELETE", "/streams/{id}", "stream.delete"),
    ("POST", "/streams/{id}/rename", "stream.rename"),
    ("POST", "/streams/{id}/enable", "stream.enable"),
    ("POST", "/streams/{id}/disable", "stream.disable"),
    ("POST", "/streams/{id}/restart", "stream.restart"),
    // The handler names the stream action itself (`stream.enable`, ...); this is the fallback.
    (
        "POST",
        "/cluster/nodes/{id}/streams/{stream}/{action}",
        "cluster.stream_action",
    ),
    ("POST", "/streams/{id}/input", "stream.input"),
    ("POST", "/streams/{id}/scte35", "stream.scte35"),
    ("POST", "/streams/{id}/align/retarget", "align.retarget"),
    ("POST", "/cluster/align/retarget", "align.retarget"),
    ("POST", "/streams/{id}/image", "stream.image_set"),
    ("DELETE", "/streams/{id}/image", "stream.image_delete"),
    ("POST", "/media", "media.upload"),
    ("PATCH", "/media/{id}", "media.rename"),
    ("DELETE", "/media/{id}", "media.delete"),
    ("POST", "/media/{id}/variants", "media.variant"),
    ("PUT", "/media/{id}/file", "media.replace"),
    ("POST", "/multiplexes", "multiplex.create"),
    ("PUT", "/multiplexes/{id}", "multiplex.update"),
    ("PATCH", "/multiplexes/{id}", "multiplex.update"),
    ("DELETE", "/multiplexes/{id}", "multiplex.delete"),
    ("POST", "/multiplexes/{id}/enable", "multiplex.enable"),
    ("POST", "/multiplexes/{id}/disable", "multiplex.disable"),
    ("POST", "/multiplexes/{id}/restart", "multiplex.restart"),
    ("POST", "/adapters", "adapter.create"),
    ("PUT", "/adapters/{id}", "adapter.update"),
    ("DELETE", "/adapters/{id}", "adapter.delete"),
    ("POST", "/adapters/{id}/restart", "adapter.restart"),
    ("POST", "/adapters/{id}/scan", "adapter.scan"),
    ("DELETE", "/adapters/{id}/scan", "adapter.scan_cancel"),
    (
        "POST",
        "/adapters/{id}/scan/streams",
        "adapter.scan_streams",
    ),
    ("DELETE", "/scans/{id}", "scan.delete"),
    ("POST", "/captures", "capture.start"),
    ("POST", "/captures/{id}/stop", "capture.stop"),
    ("DELETE", "/captures/{id}", "capture.delete"),
    ("GET", "/captures/{id}/download", "capture.download"),
    ("POST", "/users", "user.create"),
    ("PUT", "/users/{name}", "user.update"),
    ("DELETE", "/users/{name}", "user.delete"),
    ("POST", "/users/{name}/password", "user.password"),
    ("POST", "/auth/password", "user.password"),
    ("POST", "/auth/2fa/confirm", "user.2fa_enable"),
    ("POST", "/auth/2fa/disable", "user.2fa_disable"),
    ("POST", "/users/{name}/2fa/reset", "user.2fa_reset"),
    ("DELETE", "/sessions/{id}", "session.close"),
    ("DELETE", "/rtmp/publishers/{id}", "rtmp.disconnect"),
    ("DELETE", "/streams/{id}/dvr", "dvr.delete"),
    ("POST", "/softcams/{id}/reconnect", "softcam.reconnect"),
    ("POST", "/epg/sources/{id}/refresh", "epg.refresh"),
    ("POST", "/provisioning/{id}/run", "provisioning.run"),
    ("POST", "/provisioning/{id}/apply", "provisioning.apply"),
    ("POST", "/system/update", "system.update"),
    ("POST", "/auth/logout", "auth.logout"),
    ("POST", "/tokens", "token.create"),
    ("POST", "/cluster/join-codes", "pairing.code_create"),
    ("POST", "/link/join-codes", "pairing.code_create"),
    ("DELETE", "/pairing/codes/{id}", "pairing.code_revoke"),
    ("POST", "/cluster/join", "cluster.join"),
    ("POST", "/link/join", "link.join"),
    ("POST", "/cluster/secret/rotate", "cluster.secret_rotate"),
    ("POST", "/nodes/convert", "nodes.converted"),
    ("POST", "/nodes/codes", "pairing.code_create"),
    ("POST", "/nodes/join", "nodes.join"),
    ("POST", "/nodes/cluster", "cluster.start"),
    ("POST", "/nodes/{id}/rotate", "nodes.rotate"),
    ("POST", "/link/peers/{id}/rotate", "link.peer_rotate"),
    (
        "POST",
        "/link/upstreams/{id}/rotate",
        "link.upstream_rotate",
    ),
];

/// Mutating routes that change nothing, so there is nothing to record: dry runs, validation,
/// conversion. Login records itself.
fn is_exempt(template: &str) -> bool {
    template.ends_with("/plan")
        || matches!(
            template,
            "/config/validate"
                | "/tls/inspect"
                | "/import/{platform}"
                | "/auth/login"
                | "/auth/2fa/setup"
                | "/secrets/generate"
        )
}

/// Whether a request is a mutation the audit log covers.
#[must_use]
pub fn is_audited(method: &Method, template: &str) -> bool {
    // A download of stream content is recorded like a change.
    if *method == Method::GET && template == "/captures/{id}/download" {
        return true;
    }
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && !is_exempt(template)
}

/// The action name of a route: from the table, else `method:route` so that a route nobody
/// named is still recorded.
#[must_use]
pub fn action_of(method: &Method, template: &str) -> String {
    ACTIONS
        .iter()
        .find(|(m, t, _)| *m == method.as_str() && *t == template)
        .map_or_else(
            || format!("{}:{template}", method.as_str().to_ascii_lowercase()),
            |(_, _, a)| (*a).to_owned(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_parameters_are_read_from_the_path() {
        assert_eq!(
            params_of("/streams/{id}/rename", "/streams/news/rename"),
            [("id".to_owned(), "news".to_owned())]
        );
        assert!(params_of("/streams", "/streams").is_empty());
    }

    #[test]
    fn actions_come_from_the_table() {
        assert_eq!(action_of(&Method::PATCH, "/streams/{id}"), "stream.update");
        assert_eq!(
            action_of(&Method::DELETE, "/sessions/{id}"),
            "session.close"
        );
        assert_eq!(action_of(&Method::POST, "/new/{x}"), "post:/new/{x}");
    }

    #[test]
    fn a_retarget_request_is_audited_under_one_name() {
        for template in ["/streams/{id}/align/retarget", "/cluster/align/retarget"] {
            assert!(is_audited(&Method::POST, template), "{template}");
            assert_eq!(action_of(&Method::POST, template), "align.retarget");
        }
        assert!(!is_audited(&Method::GET, "/streams/{id}/align"));
        assert!(!is_audited(&Method::GET, "/cluster/align"));
    }

    #[test]
    fn dry_runs_and_reads_are_not_audited() {
        assert!(!is_audited(&Method::GET, "/streams"));
        assert!(!is_audited(&Method::POST, "/streams/{id}/plan"));
        assert!(!is_audited(&Method::POST, "/config/validate"));
        assert!(is_audited(&Method::POST, "/streams"));
    }
}
