//! `GET /streams/{id}/tr101290` and `POST /streams/{id}/tr101290/reset`: the ETSI TR 101 290
//! report of the outgoing stream or of an input (`?input=<id>`), and clearing its counters.

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use crate::ApiState;
use crate::dto::{Tr101290Report, Tr101290Response};
use crate::router::{lookup_analyzer, ok};

/// `?input=<id>&part=<part>&format=json|csv`.
#[derive(Debug, Deserialize)]
pub(crate) struct Tr101290Query {
    input: Option<String>,
    part: Option<String>,
    format: Option<String>,
}

/// The file name of an export: `tr101290-<stream>[-<input>].<ext>`.
fn file_name(stream: &str, input: Option<&str>, ext: &str) -> String {
    let safe = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    match input {
        Some(i) => format!("tr101290-{}-{}.{ext}", safe(stream), safe(i)),
        None => format!("tr101290-{}.{ext}", safe(stream)),
    }
}

/// `GET /streams/{id}/tr101290[?input=<id>][&format=csv|json]`. Without `format` the report
/// comes in the usual envelope; `csv` and `json` answer a file to download.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<Tr101290Query>,
) -> Response {
    let handle = match lookup_analyzer(&api, &id, q.input.as_deref(), q.part.as_deref()) {
        Ok(h) => h,
        Err(response) => return *response,
    };
    let report = handle
        .as_ref()
        .and_then(gammity_core::AnalyzerHandle::tr101290)
        .map(|r| Tr101290Report::of(&r));
    let body = Tr101290Response {
        stream: id,
        input: q.input,
        report,
    };
    match q.format.as_deref() {
        Some("csv") => {
            let csv = body.report.as_ref().map_or_else(String::new, |r| {
                r.to_csv(&body.stream, body.input.as_deref())
            });
            download(
                "text/csv; charset=utf-8",
                &file_name(&body.stream, body.input.as_deref(), "csv"),
                csv,
            )
        }
        Some("json") => {
            let text = serde_json::to_string_pretty(&body).unwrap_or_default();
            download(
                "application/json",
                &file_name(&body.stream, body.input.as_deref(), "json"),
                text,
            )
        }
        _ => ok(&api, &body),
    }
}

fn download(content_type: &'static str, name: &str, body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response()
}

/// `POST /streams/{id}/tr101290/reset[?input=<id>]`: the analyzer clears its TR 101 290
/// counters when its current second closes (the next report shows them at zero).
pub(crate) async fn reset(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<Tr101290Query>,
) -> Response {
    let handle = match lookup_analyzer(&api, &id, q.input.as_deref(), q.part.as_deref()) {
        Ok(h) => h,
        Err(response) => return *response,
    };
    let running = handle.is_some();
    if let Some(h) = handle {
        h.reset_tr101290();
    }
    ok(
        &api,
        &json!({ "stream": id, "input": q.input, "reset": running }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_are_safe() {
        assert_eq!(file_name("news", None, "csv"), "tr101290-news.csv");
        assert_eq!(
            file_name("a/b", Some("main \"x\""), "json"),
            "tr101290-a_b-main__x_.json"
        );
    }
}
