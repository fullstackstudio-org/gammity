//! EPG routes: source status, channel list and now/next.
//!
//! - `GET /epg/sources`: every source with its status.
//! - `POST /epg/sources/{id}/refresh`: refresh a source now.
//! - `GET /epg/channels?source=&q=&limit=`: the channels of one source or of all sources.
//! - `GET /epg/channels/{id}/now?source=`: the programme on air and the next one.
//! - `GET /epg/exports`: every XMLTV export with its status.
//! - `GET /epg/exports/{id}.xml` (and `.xml.gz`): the document of an export, for logged-in
//!   users, whether or not the export is also served publicly (`http`).
//!
//! All times in responses are RFC 3339 in UTC.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use gammity_config::model::EpgSourceType;
use gammity_epg::{
    ChannelSnapshot, ExportState, ExportStatus, LangText, Programme, SourceState, SourceStatus,
    SystemValue, format_rfc3339,
};
use serde::Deserialize;
use serde_json::json;

use crate::ApiState;
use crate::dto::{
    EpgBrief, EpgChannelInfo, EpgEitStatus, EpgExportState, EpgExportStatus, EpgNowNext,
    EpgProgramme, EpgSourceKind, EpgSourceState, EpgSourceStatus, EpgSystemValue, EpgText,
};
use crate::epg_http;
use crate::router::{fail, ok};

/// Default and maximum number of channels returned by `GET /epg/channels`.
const CHANNEL_DEFAULT: usize = 5000;
const CHANNEL_MAX: usize = 50_000;

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn texts(list: &[LangText]) -> Vec<EpgText> {
    list.iter()
        .map(|t| EpgText {
            lang: t.lang.as_deref().map(str::to_owned),
            text: t.text.to_string(),
        })
        .collect()
}

fn system_value(v: &SystemValue) -> EpgSystemValue {
    EpgSystemValue {
        system: v.system.as_deref().map(str::to_owned),
        value: v.value.to_string(),
    }
}

fn programme(p: &Programme) -> EpgProgramme {
    EpgProgramme {
        start: format_rfc3339(p.start),
        stop: format_rfc3339(p.stop),
        titles: texts(&p.titles),
        sub_titles: texts(&p.sub_titles),
        descs: texts(&p.descs),
        categories: texts(&p.categories),
        rating: p.rating.as_ref().map(system_value),
        episode_nums: p.episode_nums.iter().map(system_value).collect(),
    }
}

fn brief(p: &Programme) -> EpgBrief {
    EpgBrief {
        title: p.primary_title().unwrap_or_default().to_owned(),
        start: format_rfc3339(p.start),
        stop: format_rfc3339(p.stop),
    }
}

fn channel_info(source: &str, snapshot: &ChannelSnapshot, at: i64) -> EpgChannelInfo {
    let now_next = snapshot.now_next(at);
    EpgChannelInfo {
        source: source.to_owned(),
        id: snapshot.channel.id.to_string(),
        names: texts(&snapshot.channel.display_names),
        icon: snapshot.channel.icon.as_deref().map(str::to_owned),
        events: count(snapshot.programmes.len()),
        now: now_next.now.as_ref().map(brief),
        next: now_next.next.as_ref().map(brief),
    }
}

fn source_status(s: &SourceStatus) -> EpgSourceStatus {
    let time = |t: Option<i64>| t.map(format_rfc3339);
    EpgSourceStatus {
        id: s.info.id.clone(),
        kind: match s.info.kind {
            EpgSourceType::Xmltv => EpgSourceKind::Xmltv,
            EpgSourceType::Eit => EpgSourceKind::Eit,
            EpgSourceType::Hook => EpgSourceKind::Hook,
        },
        location: s.info.location.clone(),
        state: match s.state {
            SourceState::Pending => EpgSourceState::Pending,
            SourceState::Ok => EpgSourceState::Ok,
            SourceState::Error => EpgSourceState::Error,
        },
        refreshing: s.refreshing,
        refresh_s: s.info.refresh_s,
        last_attempt: time(s.last_attempt),
        last_success: time(s.last_success),
        last_error: s.last_error.clone(),
        last_error_at: time(s.last_error_at),
        next_refresh: time(s.next_refresh),
        channels: count(s.channels),
        events: count(s.events),
        loads: s.loads,
        warnings: s.warnings.clone(),
        hook: None,
        eit: s.eit.as_ref().map(|e| EpgEitStatus {
            input: e.input.clone(),
            services: count(e.services),
            services_with_schedule: count(e.services_with_schedule),
            schedule_complete: count(e.schedule_complete),
            stored_events: count(e.stored_events),
            sections: e.sections,
            invalid_sections: e.invalid_sections,
            dropped_sections: e.dropped_sections,
            last_section: time(e.last_section),
        }),
    }
}

fn source_not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "epg_source_not_found",
        &format!("EPG source '{id}' does not exist"),
        &[],
    )
}

pub(crate) async fn list_sources(State(api): State<ApiState>) -> Response {
    // An `eit` source of a stream that is transcoded inline reads the stream's source part;
    // it is shown as the stream (AD-75).
    let facade = crate::inline_facade::Facade::of(&api);
    // The hook a `hook` source names, from the running config.
    let hooks: std::collections::HashMap<String, String> = api
        .config()
        .effective()
        .epg
        .sources
        .iter()
        .filter_map(|s| Some((s.id.clone(), s.hook.clone()?)))
        .collect();
    let sources: Vec<EpgSourceStatus> = api
        .epg()
        .map(|epg| {
            epg.store()
                .sources()
                .iter()
                .map(source_status)
                .map(|mut s| {
                    s.location = facade.display(&s.location);
                    s.hook = hooks.get(&s.id).cloned();
                    s
                })
                .collect()
        })
        .unwrap_or_default();
    ok(&api, &sources)
}

pub(crate) async fn refresh_source(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    match api.epg() {
        Some(epg) if epg.store().source(&id).is_none() => source_not_found(&id),
        Some(epg) if epg.refresh(&id) => ok(&api, &json!({ "refreshing": true })),
        Some(_) => fail(
            StatusCode::CONFLICT,
            "epg_source_not_refreshable",
            "this source cannot be refreshed (it is not running)",
            &[],
        ),
        None => source_not_found(&id),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChannelsQuery {
    source: Option<String>,
    /// Case-insensitive text to find in the channel id or a display name.
    q: Option<String>,
    limit: Option<usize>,
}

pub(crate) async fn list_channels(
    State(api): State<ApiState>,
    Query(query): Query<ChannelsQuery>,
) -> Response {
    let source = query.source.as_deref().filter(|s| !s.is_empty());
    let Some(epg) = api.epg() else {
        return match source {
            Some(id) => source_not_found(id),
            None => ok(&api, &Vec::<EpgChannelInfo>::new()),
        };
    };
    let Some(entries) = epg.store().channels(source) else {
        return source_not_found(source.unwrap_or_default());
    };
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let limit = query.limit.unwrap_or(CHANNEL_DEFAULT).clamp(1, CHANNEL_MAX);
    let at = unix_now();
    let channels: Vec<EpgChannelInfo> = entries
        .iter()
        .filter(|e| {
            needle.as_ref().is_none_or(|n| {
                e.snapshot.channel.id.to_lowercase().contains(n.as_str())
                    || e.snapshot
                        .channel
                        .display_names
                        .iter()
                        .any(|name| name.text.to_lowercase().contains(n.as_str()))
            })
        })
        .take(limit)
        .map(|e| channel_info(&e.source, &e.snapshot, at))
        .collect();
    ok(&api, &channels)
}

#[derive(Debug, Deserialize)]
pub(crate) struct NowQuery {
    source: Option<String>,
}

pub(crate) async fn channel_now(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<NowQuery>,
) -> Response {
    let source = query.source.as_deref().filter(|s| !s.is_empty());
    let found = api.epg().and_then(|epg| match source {
        Some(source) => epg
            .store()
            .channel(source, &id)
            .map(|snapshot| (source.to_owned(), snapshot)),
        None => epg.store().find_channel(&id),
    });
    let Some((source, snapshot)) = found else {
        if let (Some(epg), Some(source)) = (api.epg(), source)
            && epg.store().source(source).is_none()
        {
            return source_not_found(source);
        }
        return fail(
            StatusCode::NOT_FOUND,
            "epg_channel_not_found",
            &format!("EPG channel '{id}' does not exist"),
            &[],
        );
    };
    let at = unix_now();
    let now_next = snapshot.now_next(at);
    ok(
        &api,
        &EpgNowNext {
            source,
            channel: id,
            at: format_rfc3339(at),
            now: now_next.now.as_ref().map(programme),
            next: now_next.next.as_ref().map(programme),
        },
    )
}

fn export_status(e: &ExportStatus) -> EpgExportStatus {
    let time = |t: Option<i64>| t.map(format_rfc3339);
    EpgExportStatus {
        id: e.id.clone(),
        state: match e.state {
            ExportState::Pending => EpgExportState::Pending,
            ExportState::Ok => EpgExportState::Ok,
            ExportState::Error => EpgExportState::Error,
        },
        sources: e.sources.clone(),
        days: e.days,
        file: e.file.clone(),
        gzip: e.gzip,
        http: e.http,
        url_xml: e.http.then(|| format!("/epg/{}.xml", e.id)),
        url_gz: e.http.then(|| format!("/epg/{}.xml.gz", e.id)),
        api_xml: format!("/api/v1/epg/exports/{}.xml", e.id),
        last_build: time(e.last_build),
        last_change: time(e.last_change),
        last_write: time(e.last_write),
        last_error: e.last_error.clone(),
        last_error_at: time(e.last_error_at),
        channels: count(e.channels),
        programmes: count(e.programmes),
        bytes: e.bytes,
        gz_bytes: e.gz_bytes,
        etag: e.etag.clone(),
        builds: e.builds,
        writes: e.writes,
        warnings: e.warnings.clone(),
    }
}

pub(crate) async fn list_exports(State(api): State<ApiState>) -> Response {
    let exports: Vec<EpgExportStatus> = api
        .epg()
        .map(|epg| epg.exports().status().iter().map(export_status).collect())
        .unwrap_or_default();
    ok(&api, &exports)
}

/// `GET /epg/exports/{id}.xml` and `{id}.xml.gz`.
pub(crate) async fn export_document(
    State(api): State<ApiState>,
    Path(file): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let not_found = |id: &str| {
        fail(
            StatusCode::NOT_FOUND,
            "epg_export_not_found",
            &format!("EPG export '{id}' does not exist"),
            &[],
        )
    };
    let Some((id, form)) = epg_http::parse_file(&file) else {
        return not_found(&file);
    };
    let Some(epg) = api.epg() else {
        return not_found(id);
    };
    if epg.exports().status_of(id).is_none() {
        return not_found(id);
    }
    let Some((doc, _)) = epg.exports().content(id) else {
        let mut r = fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "epg_export_pending",
            "the export has not been built yet",
            &[],
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, header::HeaderValue::from_static("5"));
        return r;
    };
    epg_http::response(&doc, form, &headers, method == Method::HEAD)
}
