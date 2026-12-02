//! Lock-out protection for changes of the HTTP listeners made from the dashboard.
//!
//! Every listener's router knows the listener it belongs to ([`with_serving_listener`]); the
//! request that changes the config runs with it in a task-local. When a change through the
//! API removes or changes the listener the request itself came in on, the change is applied
//! with a confirm-or-rollback window ([`ListenerGuard`]): the answer carries a
//! `listener_change` with a token, the dashboard asks to reconnect on the new address, and
//! `POST /config/listeners/confirm` from one of the new listeners keeps the change. If no
//! confirmation arrives within the window (60 s), a server-side timer restores the previous
//! `http.listeners` (a config write of its own, audited, with a `listener_failed` alert). The
//! timer runs in the server, so it fires whether or not a browser is still around.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::Request;
use axum::middleware::{self, Next};
use gammity_config::model::{Config, Listener, ListenerRole};
use gammity_config::{MutationMeta, VersionSource};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::Serialize;
use serde_json::json;

use crate::ApiState;

/// Address used when the config has no listeners: all interfaces, so a fresh install can be
/// reached from the LAN.
pub const DEFAULT_BIND: &str = "0.0.0.0:8000";

/// How long a listener change waits for its confirmation.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(60);

tokio::task_local! {
    static SERVING: Arc<Listener>;
}

/// The listener a request came in on (a request extension, and a task-local while the request
/// runs).
#[derive(Debug, Clone)]
pub struct Serving(pub Arc<Listener>);

/// Makes every request of `router` know that it came in on `listener`.
pub fn with_serving_listener(router: Router, listener: Listener) -> Router {
    let listener = Arc::new(listener);
    router.layer(middleware::from_fn(move |mut req: Request, next: Next| {
        let listener = Arc::clone(&listener);
        async move {
            req.extensions_mut().insert(Serving(Arc::clone(&listener)));
            SERVING.scope(listener, next.run(req)).await
        }
    }))
}

/// The listener the current request came in on, if it runs on one.
#[must_use]
pub fn serving() -> Option<Arc<Listener>> {
    SERVING.try_with(Arc::clone).ok()
}

/// The listeners that run for `configured`: the default listener when there are none.
#[must_use]
pub fn effective_listeners(configured: &[Listener]) -> Vec<Listener> {
    if configured.is_empty() {
        let bind: SocketAddr = DEFAULT_BIND
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 8000)));
        vec![Listener {
            bind,
            roles: vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
            tls: None,
        }]
    } else {
        configured.to_vec()
    }
}

/// A listener as the dashboard shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListenerView {
    /// The bound address.
    pub bind: String,
    /// Whether it speaks TLS (https).
    pub tls: bool,
    /// Whether it serves the dashboard (the `ui` role).
    pub ui: bool,
    /// Whether it serves the API (the `api` role).
    pub api: bool,
}

impl ListenerView {
    fn of(l: &Listener) -> Self {
        Self {
            bind: l.bind.to_string(),
            tls: l.tls.is_some(),
            ui: l.roles.contains(&ListenerRole::Ui),
            api: l.roles.contains(&ListenerRole::Api),
        }
    }
}

/// What the answer of a change says about a listener change that needs confirmation, and
/// what `GET /config/listeners/pending` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListenerChange {
    /// The token `POST /config/listeners/confirm` needs.
    pub token: String,
    /// Milliseconds until the previous listeners are restored.
    pub expires_in_ms: u64,
    /// When that happens, Unix milliseconds.
    pub expires_at_ms: u64,
    /// The listeners of the change (where the dashboard should reconnect).
    pub listeners: Vec<ListenerView>,
    /// The listener the change came in on, which it removes or changes.
    pub from: String,
    /// Whether the request that asks came in on one of the new listeners (it can confirm).
    pub confirmable_here: bool,
}

#[derive(Debug, Clone)]
struct Pending {
    token: String,
    /// The `http.listeners` to restore (as written before the first unconfirmed change).
    restore: Vec<Listener>,
    /// The listeners of the change.
    next: Vec<Listener>,
    from: SocketAddr,
    expires_at_ms: u64,
}

#[derive(Debug)]
struct Inner {
    pending: Mutex<Option<Pending>>,
    window: Mutex<Duration>,
}

/// The listener change waiting for confirmation; cheap to clone.
#[derive(Debug, Clone)]
pub struct ListenerGuard {
    inner: Arc<Inner>,
}

impl Default for ListenerGuard {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                pending: Mutex::new(None),
                window: Mutex::new(CONFIRM_WINDOW),
            }),
        }
    }
}

/// Why a confirmation was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmError {
    /// No change waits, or another token.
    NotPending,
    /// The request did not come in on one of the new listeners.
    WrongListener(String),
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Uniqueness is all the token needs beyond the admin session that confirms it.
        bytes[..8].copy_from_slice(&now_ms().to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl ListenerGuard {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Pending>> {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the confirmation window (tests).
    pub fn set_window(&self, window: Duration) {
        *self
            .inner
            .window
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = window;
    }

    fn window(&self) -> Duration {
        *self
            .inner
            .window
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The change that waits, as seen by a request on `serving`.
    #[must_use]
    pub fn pending(&self, serving: Option<&Listener>) -> Option<ListenerChange> {
        self.lock().as_ref().map(|p| view(p, serving))
    }

    /// Keeps the waiting change when `token` is its token and the request came in on one of
    /// its listeners.
    pub fn confirm(&self, token: &str, serving: Option<&Listener>) -> Result<(), ConfirmError> {
        let mut pending = self.lock();
        let Some(p) = pending.as_ref() else {
            return Err(ConfirmError::NotPending);
        };
        if p.token != token {
            return Err(ConfirmError::NotPending);
        }
        if !serving.is_some_and(|s| p.next.contains(s)) {
            let via =
                serving.map_or_else(|| "an unknown listener".to_owned(), |s| s.bind.to_string());
            return Err(ConfirmError::WrongListener(via));
        }
        *pending = None;
        Ok(())
    }

    /// Takes the waiting change when its token is `token` (the timer fired).
    fn expire(&self, token: &str) -> Option<Pending> {
        let mut pending = self.lock();
        if pending.as_ref().is_some_and(|p| p.token == token) {
            pending.take()
        } else {
            None
        }
    }
}

fn view(p: &Pending, serving: Option<&Listener>) -> ListenerChange {
    let now = now_ms();
    ListenerChange {
        token: p.token.clone(),
        expires_in_ms: p.expires_at_ms.saturating_sub(now),
        expires_at_ms: p.expires_at_ms,
        listeners: p.next.iter().map(ListenerView::of).collect(),
        from: p.from.to_string(),
        confirmable_here: serving.is_some_and(|s| p.next.contains(s)),
    }
}

/// Called after every successful config change through the API: when the change removes or
/// changes the listener the current request came in on, arms the confirm-or-rollback window
/// and returns what the answer should say. A later unconfirmed change keeps the listeners of
/// the first one as what is restored.
pub(crate) fn after_change(
    api: &ApiState,
    before: &Config,
    after: &Config,
) -> Option<ListenerChange> {
    let serving = serving()?;
    let old = effective_listeners(&before.http.listeners);
    let new = effective_listeners(&after.http.listeners);
    if old == new || !old.contains(&serving) || new.contains(&serving) {
        return None;
    }
    let guard = api.listener_guard();
    let window = guard.window();
    let expires_at_ms = now_ms() + u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
    let token = token();
    let pending = {
        let mut slot = guard.lock();
        let restore = slot
            .as_ref()
            .map_or_else(|| before.http.listeners.clone(), |p| p.restore.clone());
        let p = Pending {
            token: token.clone(),
            restore,
            next: new,
            from: serving.bind,
            expires_at_ms,
        };
        *slot = Some(p.clone());
        p
    };
    tracing::warn!(
        from = %serving.bind,
        window_s = window.as_secs(),
        "the listener of this dashboard session changed: confirm from the new address within {} s or the previous listeners are restored",
        window.as_secs()
    );
    api.audit().event(
        "config.listener_change",
        Some(&serving.bind.to_string()),
        json!({ "window_s": window.as_secs() }),
        false,
        None,
    );
    let timer_api = api.clone();
    let timer_token = token;
    let cancel = api.cancel().clone();
    tokio::spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(window) => rollback(&timer_api, &timer_token).await,
        }
    });
    Some(view(&pending, Some(&serving)))
}

/// Restores the listeners of the change with `token` if it is still unconfirmed.
async fn rollback(api: &ApiState, token: &str) {
    let Some(p) = api.listener_guard().expire(token) else {
        return;
    };
    let store = api.config().clone();
    let restore = p.restore.clone();
    let result = tokio::task::spawn_blocking(move || {
        let meta = MutationMeta {
            actor: Some("system".to_owned()),
            source: VersionSource::Api,
            shared: gammity_config::SharedTag::default(),
        };
        let revision = store.revision().as_str().to_owned();
        store.apply_mutation_as(&meta, &revision, move |c| {
            c.http.listeners = restore;
            Ok(())
        })
    })
    .await;
    let reason = format!(
        "the change of listener {} was not confirmed within the window; the previous listeners were restored",
        p.from
    );
    match result {
        Ok(Ok(applied)) => {
            tracing::warn!(from = %p.from, "{reason}");
            api.audit().system_change(
                "listener-guard",
                "config.listener_rollback",
                json!({ "from": p.from.to_string() }),
                applied.before,
                applied.after,
                applied.base.short(),
                applied.revision.short(),
            );
            notify(api, &p.from.to_string(), reason);
        }
        Ok(Err(e)) => {
            let reason = format!(
                "the change of listener {} was not confirmed, but restoring the previous listeners failed: {e}",
                p.from
            );
            tracing::error!("{reason}");
            notify(api, &p.from.to_string(), reason);
        }
        Err(_) => {}
    }
}

/// Raises `listener_failed` for `listener` (an address) with `reason`.
pub fn notify(api: &ApiState, listener: &str, reason: String) {
    api.runtime().events().send(StreamEvent {
        stream: StreamId::new(""),
        kind: StreamEventKind::ListenerFailed,
        input: Some(listener.to_owned()),
        from: None,
        reason,
        at_ms: now_ms(),
        switch: None,
    });
}
