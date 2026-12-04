//! Custom PSI/SI tables in the dashboard: `POST /custom-tables/preview` encodes one table and
//! decodes it again (sections, sizes, the decoded JSON), `POST /custom-tables/import/tsduck`
//! converts a TSDuck XML table file. Neither writes anything; the tables are saved with the
//! stream or multiplex they belong to.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::custom_table::{
    decode_sections, decode_table, default_interval_ms, default_pid, sections_of, table_name,
};
use gammity_config::model::CustomTable;

use crate::ApiState;
use crate::dto::{CustomTableImport, CustomTablePreview, ErrorDetail};
use crate::router::{fail, ok};

/// Largest body of either route (a table file).
const MAX_BODY: usize = gammity_import::tsduck::MAX_XML_BYTES;

fn too_large() -> Response {
    fail(
        StatusCode::PAYLOAD_TOO_LARGE,
        "body_too_large",
        "the request body is too large",
        &[],
    )
}

pub(crate) async fn preview(State(api): State<ApiState>, body: Bytes) -> Response {
    if body.len() > MAX_BODY {
        return too_large();
    }
    let table: CustomTable = match serde_json::from_slice(&body) {
        Ok(t) => t,
        Err(e) => {
            return fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_table",
                &format!("not a custom table: {e}"),
                &[],
            );
        }
    };
    let sections = match sections_of(&table) {
        Ok(s) => s,
        Err(e) => {
            return fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_table",
                &e.to_string(),
                &[ErrorDetail {
                    path: e.path,
                    message: e.message,
                }],
            );
        }
    };
    let first = sections.first().cloned().unwrap_or_default();
    let table_id = first.first().copied().unwrap_or(0xFF);
    let long = first.get(1).is_some_and(|b| b & 0x80 != 0);
    let interval_ms = table
        .interval_ms
        .unwrap_or_else(|| default_interval_ms(table_id))
        .max(1);
    let packets: u64 = sections
        .iter()
        .map(|s| (s.len() as u64 + 1).div_ceil(184))
        .sum();
    let live_time = matches!(
        &table.table,
        Some(gammity_config::model::TableDef::Tdt(d)) if d.utc_time.is_none()
    ) || matches!(
        &table.table,
        Some(gammity_config::model::TableDef::Tot(d)) if d.utc_time.is_none()
    );
    let preview = CustomTablePreview {
        table_id,
        table_name: table_name(table_id),
        extension: if long && first.len() >= 5 {
            Some(u16::from_be_bytes([first[3], first[4]]))
        } else {
            None
        },
        pid: table.pid.or_else(|| default_pid(table_id)),
        interval_ms,
        bitrate_bps: packets * 188 * 8 * 1000 / u64::from(interval_ms),
        live_time,
        decoded: decode_table(&sections).ok(),
        sections: decode_sections(&sections),
    };
    ok(&api, &preview)
}

pub(crate) async fn import_tsduck(State(api): State<ApiState>, body: Bytes) -> Response {
    if body.len() > MAX_BODY {
        return too_large();
    }
    let Ok(text) = std::str::from_utf8(&body) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "import_failed",
            "the file is not UTF-8 text",
            &[],
        );
    };
    match gammity_import::tsduck::import_tsduck_xml(text) {
        Ok(import) => ok(
            &api,
            &CustomTableImport {
                tables: import.tables,
                warnings: import.warnings,
            },
        ),
        Err(e) => fail(
            StatusCode::BAD_REQUEST,
            "import_failed",
            &format!("not a readable TSDuck table file: {e}"),
            &[],
        ),
    }
}
