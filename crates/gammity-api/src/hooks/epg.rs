//! `epg.fetch`: the guide of an EPG source of type `hook` (docs/hooks.md). Implements the
//! [`EpgHooks`] provider of `gammity-epg` over the hook engine: the hook of the running config
//! with that id, called with a 32 MiB answer cap and the endpoint's `timeout_ms`. The answer
//! goes back as bytes; `gammity-epg` parses it on the blocking pool.

use std::sync::Arc;

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::HookEndpoint;
use gammity_epg::{EpgHook, EpgHookAnswer, EpgHookRequest, EpgHooks};
use serde_json::{Value, json};

use super::HookSet;
use super::call::{CallOpts, HookAnswer, HookCaller};

/// The hooks of the running config that deliver guides.
#[derive(Debug, Clone)]
pub struct EpgHookProvider {
    hooks: Arc<HookSet>,
    config: ConfigStore,
}

/// The provider of `api`, for [`gammity_epg::EpgManager::set_hooks`].
#[must_use]
pub fn provider(api: &crate::ApiState) -> Arc<dyn EpgHooks> {
    Arc::new(EpgHookProvider {
        hooks: Arc::clone(&api.inner.hooks),
        config: api.config().clone(),
    })
}

impl EpgHooks for EpgHookProvider {
    fn hook(&self, id: &str) -> Result<Arc<dyn EpgHook>, String> {
        let config = self.config.config();
        let Some(def) = config.hooks.endpoints.iter().find(|e| e.id() == id) else {
            return Err(format!("there is no hook {id:?}"));
        };
        if !matches!(def, HookEndpoint::EpgFetch(_)) {
            return Err(format!("hook {id:?} does not deliver guides"));
        }
        if !def.enabled() {
            return Err(format!("hook {id:?} is disabled"));
        }
        let caller = self
            .hooks
            .get(&config, id)
            .ok_or_else(|| format!("there is no hook {id:?}"))?;
        Ok(Arc::new(GuideHook { caller }))
    }
}

/// One `epg_fetch` hook.
#[derive(Debug)]
struct GuideHook {
    caller: Arc<HookCaller>,
}

#[async_trait]
impl EpgHook for GuideHook {
    async fn fetch(&self, request: EpgHookRequest) -> Result<EpgHookAnswer, String> {
        guide_call(&self.caller, &request, CallOpts::epg()).await
    }
}

/// The request fields of `epg.fetch` (the common fields are added by the caller).
#[must_use]
pub fn fields(request: &EpgHookRequest) -> Value {
    json!({
        "source": request.source,
        "params": request.params,
        "channels": request.channels,
        "from": gammity_epg::format_rfc3339(request.from),
        "to": gammity_epg::format_rfc3339(request.to),
        "etag": request.etag,
    })
}

/// Asks `caller` for the guide of `request`.
///
/// # Errors
///
/// A message for people: the hook refused or failed.
pub async fn guide_call(
    caller: &HookCaller,
    request: &EpgHookRequest,
    opts: CallOpts,
) -> Result<EpgHookAnswer, String> {
    match caller.call(&fields(request), opts).await {
        Ok(HookAnswer::NoOpinion) => Ok(EpgHookAnswer::Unchanged),
        Ok(HookAnswer::Answer(bytes)) => Ok(EpgHookAnswer::Document(bytes.into())),
        Ok(HookAnswer::Refused { status, reason }) => Err(match reason {
            Some(reason) => format!("the hook refused (HTTP {status}): {reason}"),
            None => format!("the hook refused (HTTP {status})"),
        }),
        Err(failure) => Err(format!("hook {}: {failure}", caller.id())),
    }
}
