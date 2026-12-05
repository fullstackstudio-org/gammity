//! `config.changed`: one event per config change, delivered through the notify class (R3-8).
//!
//! The store announces every change of the running config on [`ConfigStore::subscribe`]. This
//! task turns each change that changed something into one event for every enabled
//! `config_changed` endpoint whose `origins` allow it. The event carries no config content,
//! only who and what caused the change:
//!
//! ```json
//! { "event": "config.changed", "origin": "api", "actor": "ann", "revision": "3f2a9c01d4b87e65" }
//! ```
//!
//! `revision` is the short revision `GET /config` shows. The origin and the actor are those of
//! the version the store saved for the change ([`gammity_config::history`]), so they are the
//! ones the history page and the audit log show. Without history (`config_history.keep: 0`)
//! the origin falls back to what the store itself knows (`api` or `file`) and the actor is
//! `null`. Events are queued in the order the changes happened.

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{Config, ConfigChangeOrigin, HookEndpoint};
use gammity_config::{ChangeSource, ConfigEvent, VersionSource};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use super::notify::NotifyRegistry;
use crate::ApiState;

/// How long the delivery of an endpoint may take to come up before its `start` event is given
/// up on (the notify engine sweeps old spools first).
const START_WAIT: Duration = Duration::from_secs(30);

/// The origin of a saved version; `fallback` is what the store knows when the version says
/// nothing (`unknown`).
fn origin_of(source: VersionSource, fallback: ChangeSource) -> ConfigChangeOrigin {
    match source {
        VersionSource::Start => ConfigChangeOrigin::Start,
        VersionSource::Api => ConfigChangeOrigin::Api,
        VersionSource::File => ConfigChangeOrigin::File,
        VersionSource::Restore => ConfigChangeOrigin::Restore,
        VersionSource::Cluster => ConfigChangeOrigin::Cluster,
        VersionSource::Provision => ConfigChangeOrigin::Provision,
        VersionSource::Import => ConfigChangeOrigin::Import,
        VersionSource::Unknown => match fallback {
            ChangeSource::File => ConfigChangeOrigin::File,
            ChangeSource::Api => ConfigChangeOrigin::Api,
        },
    }
}

/// The event of a change: no config content.
pub(crate) fn change_event(
    origin: ConfigChangeOrigin,
    actor: Option<&str>,
    revision: &str,
) -> Value {
    json!({
        "event": "config.changed",
        "origin": origin.as_str(),
        "actor": actor,
        "revision": revision,
    })
}

/// Queues `event` for every enabled endpoint that wants `origin`; returns how many it reached.
fn deliver(
    registry: &NotifyRegistry,
    cfg: &Config,
    origin: ConfigChangeOrigin,
    event: &Value,
) -> usize {
    let mut queued = 0;
    for def in &cfg.hooks.endpoints {
        let HookEndpoint::ConfigChanged(e) = def else {
            continue;
        };
        if e.enabled
            && (e.origins.is_empty() || e.origins.contains(&origin))
            && registry.sender(&e.id).try_send(event.clone())
        {
            queued += 1;
        }
    }
    queued
}

/// Looks up who made the change that produced `revision` and queues the event.
async fn announce(
    state: &ApiState,
    registry: &NotifyRegistry,
    revision: &str,
    fallback: ChangeSource,
) {
    let history = state.config().history();
    let short = revision.to_owned();
    let version = tokio::task::spawn_blocking(move || history.find(&short))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    let (origin, actor) = match &version {
        Some(v) => (origin_of(v.source, fallback), v.actor.as_deref()),
        None => (origin_of(VersionSource::Unknown, fallback), None),
    };
    let event = change_event(origin, actor, revision);
    deliver(registry, &state.config().config(), origin, &event);
}

/// Starts the delivery of `config.changed` events to the `config_changed` endpoints of the
/// running config.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let state = state.clone();
    let registry = Arc::clone(state.hook_notify());
    // Subscribe before the task runs so that no change slips through between the two.
    let events = state.config().subscribe();
    runtime.spawn(run(state, registry, events, cancel));
}

async fn run(
    state: ApiState,
    registry: Arc<NotifyRegistry>,
    mut events: tokio::sync::broadcast::Receiver<ConfigEvent>,
    cancel: CancellationToken,
) {
    tokio::spawn(announce_start(
        state.clone(),
        Arc::clone(&registry),
        cancel.clone(),
    ));
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = events.recv() => e,
        };
        match event {
            Ok(ConfigEvent::Changed {
                revision,
                diff,
                source,
            }) => {
                // A reload that found the running file again, or a write that only
                // normalised the file, changed nothing.
                if diff.is_empty() {
                    continue;
                }
                announce(&state, &registry, revision.short(), source).await;
            }
            Ok(ConfigEvent::Invalid { .. }) => {}
            Err(RecvError::Lagged(missed)) => {
                // Some changes were not seen one by one: say that the config is at its
                // current revision, so a receiver that follows revisions catches up.
                tracing::warn!(missed, "config.changed hook missed config events");
                let revision = state.config().revision();
                announce(&state, &registry, revision.short(), ChangeSource::File).await;
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Queues the `start` event, once, for the endpoints that name `start` in `origins` (it is not
/// part of "every origin": a restart would otherwise repeat the running revision for every
/// receiver). Waits for the delivery of each endpoint to come up.
async fn announce_start(state: ApiState, registry: Arc<NotifyRegistry>, cancel: CancellationToken) {
    let cfg = state.config().config();
    let snapshot_revision = state.config().revision();
    let history = state.config().history();
    let short = snapshot_revision.short().to_owned();
    let actor = tokio::task::spawn_blocking(move || history.find(&short))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .and_then(|v| v.actor);
    let event = change_event(
        ConfigChangeOrigin::Start,
        actor.as_deref(),
        snapshot_revision.short(),
    );
    let deadline = tokio::time::Instant::now() + START_WAIT;
    for def in &cfg.hooks.endpoints {
        let HookEndpoint::ConfigChanged(e) = def else {
            continue;
        };
        if !e.enabled || !e.origins.contains(&ConfigChangeOrigin::Start) {
            continue;
        }
        loop {
            let sender = registry.sender(&e.id);
            if sender.is_active() {
                sender.try_send(event.clone());
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_names_the_origin_the_actor_and_the_revision_only() {
        let e = change_event(ConfigChangeOrigin::Restore, Some("ann"), "3f2a9c01d4b87e65");
        assert_eq!(
            e,
            json!({
                "event": "config.changed", "origin": "restore",
                "actor": "ann", "revision": "3f2a9c01d4b87e65"
            })
        );
        let e = change_event(ConfigChangeOrigin::File, None, "3f2a9c01d4b87e65");
        assert_eq!(e["actor"], Value::Null);
    }

    #[test]
    fn a_version_without_a_known_cause_takes_the_origin_the_store_knows() {
        assert_eq!(
            origin_of(VersionSource::Unknown, ChangeSource::File),
            ConfigChangeOrigin::File
        );
        assert_eq!(
            origin_of(VersionSource::Unknown, ChangeSource::Api),
            ConfigChangeOrigin::Api
        );
        assert_eq!(
            origin_of(VersionSource::Restore, ChangeSource::Api),
            ConfigChangeOrigin::Restore
        );
    }

    #[test]
    fn an_imported_version_carries_the_import_origin() {
        assert_eq!(
            origin_of(VersionSource::Import, ChangeSource::Api),
            ConfigChangeOrigin::Import
        );
        assert_eq!(VersionSource::Import.as_str(), "import");
        assert_eq!(
            crate::hooks::validate::Request::origin_of(VersionSource::Import),
            "import"
        );
    }
}
