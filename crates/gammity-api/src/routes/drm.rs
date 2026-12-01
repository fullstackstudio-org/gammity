//! DRM key providers (AD-67): `GET /drm/providers` (status, last error, counters) and
//! `POST /drm/providers/{id}/test` (one key request; the key never leaves the server; the rate
//! limit of the test endpoints applies). The
//! providers are configured through `PUT /config` (`drm.providers`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_output::drm::status::ProviderState;

use crate::ApiState;
use crate::dto::{DrmProviderInfo, DrmProviderTestRequest, DrmProviderTestResult, DrmProviders};
use crate::router::{fail, ok};

/// The API view of the registry's providers.
#[must_use]
pub fn providers(registry: &gammity_output::drm::DrmRegistry) -> DrmProviders {
    DrmProviders {
        providers: registry
            .providers()
            .into_iter()
            .map(|p| {
                let (state, error, error_ms) = match &p.config_error {
                    Some(e) => ("invalid".to_owned(), Some(e.clone()), None),
                    None => (
                        p.status.state.as_str().to_owned(),
                        p.status
                            .last_error
                            .clone()
                            .filter(|_| p.status.state == ProviderState::Error),
                        p.status
                            .last_error_ms
                            .filter(|_| p.status.state == ProviderState::Error),
                    ),
                };
                DrmProviderInfo {
                    id: p.id,
                    kind: p.type_name.to_owned(),
                    state,
                    error,
                    error_ms,
                    last_success_ms: p.status.last_success_ms,
                    requests: p.status.requests,
                    failures: p.status.failures,
                    keys: p.status.keys,
                    stale_uses: p.status.stale_uses,
                    sources: p.sources as u64,
                }
            })
            .collect(),
    }
}

/// `GET /drm/providers`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let out = api.hub().drm().map_or(
        DrmProviders {
            providers: Vec::new(),
        },
        providers,
    );
    ok(&api, &out)
}

/// `POST /drm/providers/{id}/test`.
pub(crate) async fn test(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    // The shared rate limit and concurrency cap of the test and probe endpoints.
    let _permit = match api.probes().admit() {
        Ok(p) => p,
        Err(r) => return r,
    };
    let req: DrmProviderTestRequest = if body.iter().all(u8::is_ascii_whitespace) {
        DrmProviderTestRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    &format!("the body is not a provider test request: {e}"),
                    &[],
                );
            }
        }
    };
    let Some(registry) = api.hub().drm().cloned() else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no DRM key provider {id:?}"),
            &[],
        );
    };
    match registry.test(&id, &req.systems).await {
        Ok(t) => {
            tracing::info!(provider = %id, ok = t.ok, "DRM key provider tested by an operator");
            ok(
                &api,
                &DrmProviderTestResult {
                    ok: t.ok,
                    message: t.message,
                    duration_ms: t.elapsed_ms,
                    key_id: t.key_id,
                    systems: t.systems,
                },
            )
        }
        Err(message) => fail(StatusCode::NOT_FOUND, "not_found", &message, &[]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_output::drm::{DrmRegistry, ProviderSpec};

    #[test]
    fn the_overview_shows_states_and_never_keys() {
        let reg = DrmRegistry::default();
        reg.set_specs(
            vec![
                (
                    "keys".into(),
                    ProviderSpec::Static(Ok(gammity_output::drm::ProviderKeys {
                        keys: vec![gammity_segment::cmaf::encrypt::ContentKey::new(
                            [1; 16], [0x42; 16],
                        )],
                        pssh: Vec::new(),
                    })),
                ),
                (
                    "kms".into(),
                    ProviderSpec::Remote(Err("token: environment variable X is not set".into())),
                ),
            ],
            None,
        );
        let out = providers(&reg);
        assert_eq!(out.providers.len(), 2);
        assert_eq!(out.providers[0].kind, "static");
        assert_eq!(out.providers[0].state, "idle");
        assert_eq!(out.providers[1].state, "invalid");
        assert!(
            out.providers[1]
                .error
                .as_deref()
                .unwrap()
                .contains("not set")
        );
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("66, 66") && !json.contains("4242"), "{json}");
    }
}
