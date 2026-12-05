//! Monitoring exporters (AD-43): `GET /monitoring` (what each exporter delivered) and
//! `POST /monitoring/exporters/{id}/test` (a clearly marked test message through one exporter,
//! answered with the delivery result). Exporters are configured through `PUT /config`.

use std::time::{Duration, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;

use crate::ApiState;
use crate::dto::{
    ExporterDelivery, ExporterError, ExporterStatus, ExporterTestResult, MonitoringStatus,
    RuleFiring, RuleStatus,
};
use crate::monitoring::{self, TestError, rfc3339_utc};
use crate::router::{fail, ok};

/// The API view of the exporters of the running config.
#[must_use]
pub fn status(api: &ApiState) -> MonitoringStatus {
    let config = api.config().config();
    let at = |ms: u64| rfc3339_utc(UNIX_EPOCH + Duration::from_millis(ms));
    let exporters = config
        .monitoring
        .exporters
        .iter()
        .map(|e| {
            let entry = api.monitoring().get(e.id());
            let running = entry.as_ref().is_some_and(|b| b.error.is_none());
            let delivery = entry.as_ref().and_then(|b| b.stats.as_ref()).map(|stats| {
                let s = stats.snapshot();
                ExporterDelivery {
                    queued: s.queued,
                    sent: s.sent,
                    failed: s.failed,
                    dropped: s.dropped,
                    suppressed: s.suppressed,
                    enriched: s.enriched,
                    enrich_suppressed: s.enrich_suppressed,
                    enrich_failed: s.enrich_failed,
                    last_success: s.last_ok_ms.map(at),
                    last_error: s.last_error.map(|(ms, message)| ExporterError {
                        at: at(ms),
                        message,
                    }),
                }
            });
            ExporterStatus {
                id: e.id().to_owned(),
                kind: e.kind().to_owned(),
                enabled: e.enabled(),
                running: e.enabled() && running,
                error: entry.and_then(|b| b.error),
                delivery,
            }
        })
        .collect();
    let raised = api.monitoring().raised();
    let rules = config
        .monitoring
        .rules
        .iter()
        .map(|r| RuleStatus {
            id: r.id.clone(),
            enabled: r.enabled,
            firing: raised
                .iter()
                .filter(|x| x.rule == r.id)
                .map(|x| RuleFiring {
                    subject: x.subject.clone(),
                    since_ms: x.since_ms,
                    reason: x.reason.clone(),
                })
                .collect(),
        })
        .collect();
    MonitoringStatus { exporters, rules }
}

/// `GET /monitoring`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    ok(&api, &status(&api))
}

/// `POST /monitoring/exporters/{id}/test`.
pub(crate) async fn test(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match monitoring::test_exporter(&api, &id).await {
        Ok(outcome) => ok(
            &api,
            &ExporterTestResult {
                ok: outcome.ok,
                error: outcome.error,
                duration_ms: outcome.duration_ms,
            },
        ),
        Err(TestError::Unknown) => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no exporter {id:?} in the running config"),
            &[],
        ),
        Err(TestError::NotAnAlert(kind)) => fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            &format!("a {kind} exporter pushes metrics; there is no message to test it with"),
            &[],
        ),
        Err(TestError::Setup(message)) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "exporter_not_ready",
            &format!("the exporter cannot be set up: {message}"),
            &[],
        ),
    }
}
