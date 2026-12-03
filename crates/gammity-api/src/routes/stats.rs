//! Session statistics (`/stats/*`), read from the record files of [`crate::session_stats`].
//!
//! - `GET /stats/sessions`: the raw records, one page at a time. Operator and admin only: a
//!   record holds the client IP address and `User-Agent`.
//! - `GET /stats/summary`: sessions, unique users, watch time, bytes and peak concurrency per
//!   group. Every dashboard role: the numbers hold no address or `User-Agent`.
//! - `GET /stats/export.csv`: the same records as `/stats/sessions`, streamed as CSV.
//!   Operator and admin only, for the same reason.
//!
//! The role of each route is in [`crate::auth::roles`]. The filters are `from` and `to`
//! (RFC 3339, or a date: a date `from` is the start of that day, a date `to` includes that day),
//! `stream`, `user`, `protocol` and `client` (a known client name; each a comma separated list). A session belongs
//! to the range by the moment it **ended**.

use std::collections::HashMap;
use std::io;
use std::ops::ControlFlow;
use std::time::SystemTime;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::ApiState;
use crate::dto::SessionRecords;
use crate::router::{fail, ok};
use crate::session_stats::csv;
use crate::session_stats::query::{Dim, Filter, summarize};
use crate::session_stats::record::{parse_day, parse_rfc3339, unix_ms};
use crate::session_stats::store::{Cursor, Order, Select, scan};
use crate::session_stats::zone::StatsZone;

/// Default and largest page of `/stats/sessions`.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;
/// The range a request gets without `from`.
const DEFAULT_RANGE_MS: i64 = 7 * 86_400_000;
/// Bytes of CSV per chunk sent to the client.
const CSV_CHUNK: usize = 64 * 1024;

pub(super) type Params = HashMap<String, String>;

/// A refusal of the request, as the API answers it.
#[derive(Debug)]
pub(super) struct Bad(pub(super) String);

impl Bad {
    pub(super) fn into_response(self) -> Response {
        fail(StatusCode::BAD_REQUEST, "bad_request", &self.0, &[])
    }
}

fn now_ms() -> i64 {
    unix_ms(SystemTime::now())
}

/// A comma separated list; empty items are dropped.
pub(super) fn list(params: &Params, key: &str) -> Vec<String> {
    params
        .get(key)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A moment from `from` or `to`: an RFC 3339 time, or a date. `end_of_day` makes a date mean
/// the end of that day (the start of the next one).
pub(super) fn moment(text: &str, end_of_day: bool, key: &str) -> Result<i64, Bad> {
    moment_in(text, end_of_day, key, &StatsZone::utc())
}

/// Like [`moment`], with a date meaning a day of `zone` (a day of 23 or 25 hours included).
pub(super) fn moment_in(
    text: &str,
    end_of_day: bool,
    key: &str,
    zone: &StatsZone,
) -> Result<i64, Bad> {
    if let Some(days) = parse_day(text) {
        let (y, m, d) = crate::session_stats::record::civil_from_days(days);
        let at = if end_of_day {
            i16::try_from(y)
                .ok()
                .zip(i8::try_from(m).ok())
                .zip(i8::try_from(d).ok())
                .and_then(|((y, m), d)| zone.next_day_start_ms(y, m, d))
        } else {
            i16::try_from(y)
                .ok()
                .zip(i8::try_from(m).ok())
                .zip(i8::try_from(d).ok())
                .and_then(|((y, m), d)| zone.day_start_ms(y, m, d))
        };
        return at.ok_or_else(|| Bad(format!("'{key}' is not a date this server can use")));
    }
    parse_rfc3339(text).ok_or_else(|| {
        Bad(format!(
            "'{key}' must be an RFC 3339 time (2026-11-28T10:00:00Z) or a date (2026-11-28)"
        ))
    })
}

/// The zone of the request: `tz` (an IANA name) or the server's own.
fn zone_of(params: &Params) -> Result<StatsZone, Bad> {
    match params.get("tz").map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(StatsZone::system()),
        Some(name) => StatsZone::named(name).ok_or_else(|| {
            Bad(format!(
                "unknown time zone '{name}' (use an IANA name such as Europe/Amsterdam)"
            ))
        }),
    }
}

/// The selection of the request; dates mean days of `zone`.
fn select(params: &Params, zone: &StatsZone) -> Result<Select, Bad> {
    let to_ms = match params.get("to").filter(|v| !v.is_empty()) {
        Some(v) => moment_in(v, true, "to", zone)?,
        // Everything up to now (records end at most now).
        None => now_ms() + 1000,
    };
    let from_ms = match params.get("from").filter(|v| !v.is_empty()) {
        Some(v) => moment_in(v, false, "from", zone)?,
        None => to_ms - DEFAULT_RANGE_MS,
    };
    if from_ms >= to_ms {
        return Err(Bad("'from' must be before 'to'".to_owned()));
    }
    Ok(Select {
        from_ms,
        to_ms,
        filter: Filter {
            streams: list(params, "stream"),
            users: list(params, "user"),
            protocols: list(params, "protocol"),
            clients: list(params, "client"),
        },
    })
}

fn order_of(params: &Params, default: Order) -> Result<Order, Bad> {
    match params.get("order").map(String::as_str) {
        None | Some("") => Ok(default),
        Some("asc") => Ok(Order::Asc),
        Some("desc") => Ok(Order::Desc),
        Some(_) => Err(Bad("'order' must be 'asc' or 'desc'".to_owned())),
    }
}

fn io_failure(e: &io::Error) -> Response {
    tracing::warn!("cannot read the session records: {e}");
    fail(
        StatusCode::INTERNAL_SERVER_ERROR,
        "stats_unavailable",
        "the session records cannot be read",
        &[],
    )
}

/// `GET /stats/sessions`.
pub(crate) async fn sessions(
    State(api): State<ApiState>,
    Query(params): Query<Params>,
) -> Response {
    let zone = match zone_of(&params) {
        Ok(z) => z,
        Err(bad) => return bad.into_response(),
    };
    let select = match select(&params, &zone) {
        Ok(s) => s,
        Err(bad) => return bad.into_response(),
    };
    let order = match order_of(&params, Order::Desc) {
        Ok(o) => o,
        Err(bad) => return bad.into_response(),
    };
    let limit = match params.get("limit").filter(|v| !v.is_empty()) {
        None => DEFAULT_LIMIT,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=MAX_LIMIT).contains(&n) => n,
            _ => {
                return Bad(format!("'limit' must be a number from 1 to {MAX_LIMIT}"))
                    .into_response();
            }
        },
    };
    let after = match params.get("cursor").filter(|v| !v.is_empty()) {
        None => None,
        Some(v) => match Cursor::decode(v) {
            Some(c) => Some(c),
            None => return Bad("'cursor' is not a cursor of this API".to_owned()).into_response(),
        },
    };
    let dir = api.session_stats().dir();
    let page = tokio::task::spawn_blocking(move || {
        let mut records = Vec::new();
        let mut last = None;
        let mut more = false;
        scan(&dir, &select, order, after, &mut |l| {
            if records.len() == limit {
                more = true;
                return ControlFlow::Break(());
            }
            last = Some(l.cursor);
            records.push(l.record);
            ControlFlow::Continue(())
        })?;
        Ok::<_, io::Error>(SessionRecords {
            records,
            next_cursor: if more { last.map(Cursor::encode) } else { None },
        })
    })
    .await;
    match page {
        Ok(Ok(page)) => ok(&api, &page),
        Ok(Err(e)) => io_failure(&e),
        Err(_) => io_failure(&io::Error::other("the reader stopped")),
    }
}

/// `GET /stats/summary`.
pub(crate) async fn summary(State(api): State<ApiState>, Query(params): Query<Params>) -> Response {
    let zone = match zone_of(&params) {
        Ok(z) => z,
        Err(bad) => return bad.into_response(),
    };
    let select = match select(&params, &zone) {
        Ok(s) => s,
        Err(bad) => return bad.into_response(),
    };
    let mut dims = Vec::new();
    for name in list(&params, "group_by") {
        match Dim::parse(&name) {
            Some(d) if !dims.contains(&d) => dims.push(d),
            Some(_) => {}
            None => {
                return Bad(format!(
                    "unknown 'group_by' value '{name}' (day, hour, stream, user, protocol, client or country)"
                ))
                .into_response();
            }
        }
    }
    let dir = api.session_stats().dir();
    let result = tokio::task::spawn_blocking(move || summarize(&dir, &select, &dims, &zone)).await;
    match result {
        Ok(Ok((summary, corrupt))) => {
            if corrupt > 0 {
                tracing::debug!(corrupt, "skipped damaged lines in the session records");
            }
            ok(&api, &summary)
        }
        Ok(Err(e)) => io_failure(&e),
        Err(_) => io_failure(&io::Error::other("the reader stopped")),
    }
}

/// `GET /stats/export.csv`: streams the records, so a year of sessions does not sit in memory.
pub(crate) async fn export_csv(
    State(api): State<ApiState>,
    Query(params): Query<Params>,
) -> Response {
    let zone = match zone_of(&params) {
        Ok(z) => z,
        Err(bad) => return bad.into_response(),
    };
    let select = match select(&params, &zone) {
        Ok(s) => s,
        Err(bad) => return bad.into_response(),
    };
    let order = match order_of(&params, Order::Asc) {
        Ok(o) => o,
        Err(bad) => return bad.into_response(),
    };
    let name = format!(
        "gammity-sessions-{}-{}.csv",
        zone.day_name(select.from_ms).replace('-', ""),
        zone.day_name(select.to_ms - 1).replace('-', ""),
    );
    let dir = api.session_stats().dir();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let mut chunk = csv::header();
        let result = scan(&dir, &select, order, None, &mut |l| {
            chunk.push_str(&csv::row(&l.record));
            if chunk.len() >= CSV_CHUNK {
                let out = Bytes::from(std::mem::take(&mut chunk));
                if tx.blocking_send(Ok(out)).is_err() {
                    // The client went away.
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        });
        match result {
            Ok(_) => {
                let _ = tx.blocking_send(Ok(Bytes::from(chunk)));
            }
            Err(e) => {
                tracing::warn!("the session export stopped: {e}");
                let _ = tx.blocking_send(Err(e));
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Params {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn dates_and_times_make_the_range() {
        let s = select(
            &params(&[("from", "2026-11-01"), ("to", "2026-11-03")]),
            &StatsZone::utc(),
        )
        .unwrap();
        assert_eq!(s.from_ms, parse_rfc3339("2026-11-01T00:00:00Z").unwrap());
        // A date `to` covers that whole day.
        assert_eq!(s.to_ms, parse_rfc3339("2026-11-04T00:00:00Z").unwrap());
        let t = select(
            &params(&[
                ("from", "2026-11-01T10:00:00Z"),
                ("to", "2026-11-01T12:00:00Z"),
                ("stream", "a, b,,"),
                ("protocol", "hls"),
            ]),
            &StatsZone::utc(),
        )
        .unwrap();
        assert_eq!(t.to_ms - t.from_ms, 7_200_000);
        assert_eq!(t.filter.streams, ["a", "b"]);
        assert_eq!(t.filter.protocols, ["hls"]);
        assert!(select(&params(&[("from", "yesterday")]), &StatsZone::utc()).is_err());
        assert!(
            select(
                &params(&[("from", "2026-11-03"), ("to", "2026-11-01")]),
                &StatsZone::utc()
            )
            .is_err()
        );
        // Without parameters: the last seven days up to now.
        let d = select(&params(&[]), &StatsZone::utc()).unwrap();
        assert_eq!(d.to_ms - d.from_ms, DEFAULT_RANGE_MS);
        assert!((d.to_ms - unix_ms(SystemTime::now())).abs() < 5000);
    }

    #[test]
    fn dates_are_days_of_the_zone_also_around_a_dst_change() {
        let ams = StatsZone::named("Europe/Amsterdam").unwrap();
        // 25 October 2026 is 25 hours long in Amsterdam (clocks go back).
        let s = select(
            &params(&[("from", "2026-10-25"), ("to", "2026-10-25")]),
            &ams,
        )
        .unwrap();
        assert_eq!(s.from_ms, parse_rfc3339("2026-10-24T22:00:00Z").unwrap());
        assert_eq!(s.to_ms, parse_rfc3339("2026-10-25T23:00:00Z").unwrap());
        assert_eq!(s.to_ms - s.from_ms, 25 * 3_600_000);
        // A time with an offset is not moved by the zone.
        let t = select(
            &params(&[
                ("from", "2026-10-25T00:00:00Z"),
                ("to", "2026-10-26T00:00:00Z"),
            ]),
            &ams,
        )
        .unwrap();
        assert_eq!(t.to_ms - t.from_ms, 24 * 3_600_000);
    }

    #[test]
    fn the_tz_parameter_names_a_zone_or_is_refused() {
        assert_eq!(
            zone_of(&params(&[("tz", "Europe/Amsterdam")]))
                .unwrap()
                .name(),
            "Europe/Amsterdam"
        );
        assert!(zone_of(&params(&[("tz", "Nowhere/Land")])).is_err());
        assert!(!zone_of(&params(&[])).unwrap().name().is_empty());
    }
}
