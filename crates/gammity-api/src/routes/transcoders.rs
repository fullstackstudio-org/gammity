//! Transcoding (task 13.1): `GET /transcoding/capabilities` shows what this node's ffmpeg and
//! GPUs can do (the cached result of the capability probe) and
//! `POST /transcoding/capabilities/refresh` runs the probe again. The probe starts ffmpeg and
//! `nvidia-smi`, so it runs on a blocking thread, never on a stream worker.
//!
//! The capabilities also carry `gpus`: the live table of the GPU manager (task 13.6) with the
//! limits, reserved sessions, measured use and degraded marks of every GPU.
//!
//! The running transcoders (task 13.4): `GET /transcoders` and `GET /transcoders/{id}` show
//! the state of every transcoder (its worker, renditions, progress, counters, the ffmpeg
//! command and its last messages); `POST /transcoders/{id}/restart` restarts the worker now,
//! also out of `backoff`, `failed` or `unavailable`. Nothing is written to the config.
//!
//! Overlays (task 13.7): `PUT /transcoders/{id}/burn/{name}` changes a burned-in text without
//! a restart and `GET /transcoders/{id}/burn` lists them; `GET /transcoding/overlays`,
//! `PUT` and `DELETE /transcoding/overlays/{name}` manage the logo files below
//! `<data_dir>/overlays/`.
//!
//! Profiles: `GET /transcoding/profiles` lists every `transcode_profiles[]` entry with what
//! uses it; `GET /transcoders/{id}/effective` and `GET /streams/{id}/transcode/effective` show
//! the settings in force of a transcoder or a stream's `transcode` (the profile applied, the
//! rendition overrides merged in) and which settings it overrides. Read-only.
//!
//! The converter between the two ways of transcoding (task 13.13b.8):
//! `POST /transcoders/{id}/convert/inline` and `POST /streams/{id}/transcode/convert/standalone`
//! answer the proposed config (as the body of the next plan or write), what changes, what blocks
//! the conversion and what to know. They write nothing; the operator reviews the result and
//! saves it through the normal config write, which audits it once.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::inline::{ConvertError, ConvertOptions, to_inline_with, to_standalone_with};
use gammity_transcode::{ProbeOptions, TranscoderManager};
use serde_json::json;

use crate::ApiState;
use crate::dto::{
    EffectiveTranscode, TranscodeProfileUsage, TranscodeProfileUser, TranscodeProfilesView,
    TranscoderView, TranscodingCapabilities,
};
use crate::inline_facade::{Facade, PartRef};
use crate::router::{fail, ok};
use gammity_config::model::{Config, Transcoder};
use gammity_transcode::TranscoderStatus;

fn manager(api: &ApiState) -> Option<&TranscoderManager> {
    api.hub().transcoders()
}

fn unavailable() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "transcoders_unavailable",
        "this server runs no transcoders",
        &[],
    )
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "transcoder_not_found",
        &format!("transcoder '{id}' does not exist"),
        &[],
    )
}

/// A transcoder status with its kind: `inline` (the transcoder of a stream with `transcode`,
/// whose `stream` the inline map names) or `standalone`.
fn view(facade: &Facade, mut status: TranscoderStatus) -> TranscoderView {
    let parent = facade
        .owner(&status.id)
        .filter(|(_, part)| *part == PartRef::Transcoder)
        .map(|(parent, _)| parent.to_owned());
    let kind = if parent.is_some() {
        "inline"
    } else {
        "standalone"
    };
    status.stream = parent;
    TranscoderView { status, kind }
}

/// `GET /transcoders`: the transcoders of both models: the entries of `transcoders[]`
/// (`kind: "standalone"`) and the transcoders of streams with `transcode` (`kind: "inline"`,
/// with `stream`). The workers of `capture` inputs (`capture:<stream>:<input>`, AD-74) are not
/// transcoders of the config and stay out of the list; `GET /transcoders/{id}` still shows
/// them.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    match manager(&api) {
        Some(m) => {
            let facade = Facade::of(&api);
            let list: Vec<_> = m
                .list()
                .into_iter()
                .filter(|t| !t.id.starts_with("capture:"))
                .map(|t| view(&facade, t))
                .collect();
            ok(&api, &list)
        }
        None => unavailable(),
    }
}

/// `GET /transcoders/{id}` (also `/transcoders/tv~transcode`, the transcoder of stream `tv`).
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    match m.status(&id) {
        Some(status) => ok(&api, &view(&Facade::of(&api), status)),
        None => not_found(&id),
    }
}

/// The inline stream `id`, or `404 not_transcoded` / `stream_not_found`.
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum, once per request"
)]
fn inline_transcoder(api: &ApiState, id: &str) -> Result<String, Response> {
    let facade = Facade::of(api);
    if let Some(s) = facade.inline(id) {
        return Ok(s.transcoder.clone());
    }
    if facade.config().stream(id).is_none() {
        return Err(crate::router::stream_not_found(id));
    }
    Err(fail(
        StatusCode::NOT_FOUND,
        "not_transcoded",
        &format!("stream '{id}' is not transcoded inline (it has no `transcode` section)"),
        &[],
    ))
}

/// `GET /streams/{id}/transcode`: the transcoding of a stream that is transcoded inline: the
/// worker (as `GET /transcoders/{id}` shows it) and every rendition with its part.
pub(crate) async fn stream_get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    if let Err(r) = inline_transcoder(&api, &id) {
        return r;
    }
    match api.hub().transcode_status(&id) {
        Some(status) => ok(&api, &status),
        None => crate::router::stream_not_found(&id),
    }
}

/// `POST /streams/{id}/transcode/restart`: restarts the transcoder worker of the stream now.
pub(crate) async fn stream_restart(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    match inline_transcoder(&api, &id) {
        Ok(t) => restart(State(api), Path(t)).await,
        Err(r) => r,
    }
}

/// `GET /streams/{id}/transcode/burn`: the text burn-ins of the stream's transcoder.
pub(crate) async fn stream_burns(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match inline_transcoder(&api, &id) {
        Ok(t) => burns(State(api), Path(t)).await,
        Err(r) => r,
    }
}

/// `PUT /streams/{id}/transcode/burn/{name}`: changes a text burn-in of the stream's
/// transcoder, like `PUT /transcoders/{id}/burn/{name}`.
pub(crate) async fn stream_set_burn(
    State(api): State<ApiState>,
    Path((id, name)): Path<(String, String)>,
    body: Result<axum::Json<BurnText>, axum::extract::rejection::JsonRejection>,
) -> Response {
    match inline_transcoder(&api, &id) {
        Ok(t) => set_burn(State(api), Path((t, name)), body).await,
        Err(r) => r,
    }
}

/// `POST /transcoders/{id}/restart`: restarts the worker now. Writes nothing.
pub(crate) async fn restart(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    if m.restart(&id) {
        ok(&api, &json!({ "restarted": true }))
    } else {
        not_found(&id)
    }
}

/// The probe options for the running config (`settings.ffmpeg_path`).
fn options(api: &ApiState) -> ProbeOptions {
    let config = api.config().config();
    ProbeOptions::detect(config.settings.ffmpeg_path.as_deref())
}

/// The probe result with the GPU table of the manager (synced to this probe result).
fn with_gpus(api: &ApiState, caps: &gammity_transcode::Capabilities) -> TranscodingCapabilities {
    let gpus = match manager(api) {
        Some(m) => {
            m.gpus().sync(caps);
            m.gpus().snapshot()
        }
        None => Vec::new(),
    };
    let config = api.config().config();
    let setting = config.settings.transcoding.separate_streams;
    let offered = config.settings.transcoding.separate_streams_in_use(&config);
    TranscodingCapabilities {
        capabilities: caps.clone(),
        gpus,
        separate_streams: crate::dto::SeparateStreamsInfo {
            offered,
            setting,
            note: (offered && !setting).then(|| {
                "the config has transcoders[], so separate rendition streams stay available"
                    .to_owned()
            }),
        },
    }
}

/// `GET /transcoding/capabilities`.
pub(crate) async fn capabilities(State(api): State<ApiState>) -> Response {
    let caps = api.transcode_probe().get(options(&api)).await;
    ok(&api, &with_gpus(&api, &caps))
}

/// `POST /transcoding/capabilities/refresh`: also looks for `ffmpeg` again for the previews
/// and for the transcoders that waited for it, so installing it needs no restart.
pub(crate) async fn refresh(State(api): State<ApiState>) -> Response {
    if let Some(previews) = api.previews() {
        previews.runtime().redetect();
    }
    if let Some(m) = manager(&api) {
        m.redetect_ffmpeg();
    }
    let caps = api.transcode_probe().refresh(options(&api)).await;
    ok(&api, &with_gpus(&api, &caps))
}

// ---- Overlays (task 13.7) ----------------------------------------------------------------

/// Body of `PUT /transcoders/{id}/burn/{name}`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BurnText {
    text: String,
}

/// `PUT /transcoders/{id}/burn/{name}` (operator): changes the text of a text burn-in while the
/// worker runs, without a restart. The text is shown within a tenth of a second and kept until
/// the configured text changes; nothing is written to the config.
pub(crate) async fn set_burn(
    State(api): State<ApiState>,
    Path((id, name)): Path<(String, String)>,
    body: Result<axum::Json<BurnText>, axum::extract::rejection::JsonRejection>,
) -> Response {
    use gammity_transcode::BurnTextError;
    use gammity_transcode::overlay::TextError;
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    let Ok(axum::Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected { \"text\": \"...\" }",
            &[],
        );
    };
    match m.set_burn_text(&id, &name, &body.text) {
        Ok(()) => ok(&api, &json!({ "name": name, "text": body.text })),
        Err(BurnTextError::NoTranscoder(_)) => not_found(&id),
        Err(BurnTextError::Text(TextError::Unknown(n))) => fail(
            StatusCode::NOT_FOUND,
            "burn_not_found",
            &format!("transcoder '{id}' has no text burn-in named '{n}'"),
            &[],
        ),
        Err(BurnTextError::Text(e)) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "burn_text_invalid",
            &e.to_string(),
            &[],
        ),
    }
}

/// `GET /transcoders/{id}/burn`: the text burn-ins with their current text.
pub(crate) async fn burns(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    match m.burn_texts(&id) {
        Some(rows) => {
            let rows: Vec<_> = rows
                .into_iter()
                .map(|(name, text, changed)| json!({ "name": name, "text": text, "changed": changed }))
                .collect();
            ok(&api, &rows)
        }
        None => not_found(&id),
    }
}

/// Largest logo file accepted.
const MAX_LOGO_BYTES: usize = 1024 * 1024;

/// A logo file name: letters, digits, `.`, `_` and `-`, ending in `.png`, no path.
fn logo_name_ok(name: &str) -> bool {
    name.len() <= 64
        && name.len() > 4
        && name.ends_with(".png")
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn overlays_dir(api: &ApiState) -> std::path::PathBuf {
    gammity_config::data_dir(&api.config().config(), api.config().path()).join("overlays")
}

/// `GET /transcoding/overlays`: the logo files in `<data_dir>/overlays/`.
pub(crate) async fn overlays(State(api): State<ApiState>) -> Response {
    let dir = overlays_dir(&api);
    let mut files = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !logo_name_ok(&name) {
                continue;
            }
            if let Ok(meta) = entry.metadata().await
                && meta.is_file()
            {
                files.push(json!({ "file": name, "bytes": meta.len() }));
            }
        }
    }
    files.sort_by_key(|f| f["file"].as_str().unwrap_or_default().to_owned());
    ok(&api, &files)
}

/// `PUT /transcoding/overlays/{name}` (admin): the body is a PNG (at most 1 MiB), stored as
/// `<data_dir>/overlays/<name>` for `logo.file` of transcoders. The file is replaced in one
/// step, so a worker that starts meanwhile never reads half a logo.
pub(crate) async fn put_overlay(
    State(api): State<ApiState>,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if !logo_name_ok(&name) {
        return fail(
            StatusCode::BAD_REQUEST,
            "overlay_name",
            "the file name must be 5 to 64 characters of letters, digits, '.', '_' and '-' and end in .png",
            &[],
        );
    }
    if body.len() > MAX_LOGO_BYTES {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "overlay_too_large",
            "the logo is larger than 1 MiB",
            &[],
        );
    }
    if !body.starts_with(b"\x89PNG\r\n\x1a\n") {
        return fail(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "overlay_type",
            "send a PNG file (with alpha) as the request body",
            &[],
        );
    }
    let dir = overlays_dir(&api);
    let target = dir.join(&name);
    let temp = dir.join(format!(".{name}.{}.upload", std::process::id()));
    let stored = async {
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(&temp, &body).await?;
        tokio::fs::rename(&temp, &target).await
    }
    .await;
    if let Err(e) = stored {
        let _ = tokio::fs::remove_file(&temp).await;
        tracing::error!(file = %name, "cannot store the logo: {e}");
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "overlay_write_failed",
            "the logo could not be stored in settings.data_dir",
            &[],
        );
    }
    ok(&api, &json!({ "file": name, "bytes": body.len() }))
}

/// `DELETE /transcoding/overlays/{name}` (admin): removes a logo file.
pub(crate) async fn delete_overlay(
    State(api): State<ApiState>,
    Path(name): Path<String>,
) -> Response {
    if !logo_name_ok(&name) {
        return fail(
            StatusCode::BAD_REQUEST,
            "overlay_name",
            "not a logo file name",
            &[],
        );
    }
    match tokio::fs::remove_file(overlays_dir(&api).join(&name)).await {
        Ok(()) => ok(&api, &json!({ "deleted": name })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fail(
            StatusCode::NOT_FOUND,
            "overlay_not_found",
            &format!("there is no logo file '{name}'"),
            &[],
        ),
        Err(e) => {
            tracing::error!(file = %name, "cannot remove the logo: {e}");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "overlay_write_failed",
                "the logo could not be removed",
                &[],
            )
        }
    }
}

// ---- The converter (task 13.13b.8) -------------------------------------------------------

/// What a conversion starts from.
pub(crate) enum ConvertFrom {
    /// A standalone transcoder: `POST /transcoders/{id}/convert/inline`.
    Transcoder(String),
    /// An inline stream: `POST /streams/{id}/transcode/convert/standalone`.
    Stream(String),
}

/// `POST /transcoders/{id}/convert/inline` (admin): transcoding of the transcoder's source
/// stream itself instead of separate rendition streams. Writes nothing; see [`run_conversion`].
pub(crate) async fn convert_inline(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    // The transcoder of a stream with `transcode` is that stream's; it converts from there.
    if let Some(r) = Facade::of(&api).managed_conflict(&id) {
        return r;
    }
    run_conversion(&api, &body, ConvertFrom::Transcoder(id)).await
}

/// The options of a conversion body: an empty body confirms nothing.
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum, once per request"
)]
fn convert_options(body: &Bytes) -> Result<ConvertOptions, Response> {
    if body.iter().all(u8::is_ascii_whitespace) || body.trim_ascii() == b"null" {
        return Ok(ConvertOptions::default());
    }
    serde_json::from_slice(body).map_err(|e| {
        fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            &format!("expected {{ \"confirm\": [...] }} or an empty body: {e}"),
            &[],
        )
    })
}

/// Runs a conversion on the running config and answers with
///
/// ```json
/// { "kind": "inline" | "standalone", "stream": "tv1", "transcoder": "t",
///   "applicable": true, "config": { ... }, "changes": [], "blockers": [], "notes": [] }
/// ```
///
/// `config` is the running config document with the conversion applied (secrets redacted, the
/// rest of the file as the operator wrote it): the body for `POST /config/plan` and
/// `PUT /config`. `applicable` is false while `blockers` is not empty; a blocker with
/// `confirmable` goes away when its code is sent in `confirm`. Nothing is written.
pub(crate) async fn run_conversion(api: &ApiState, body: &Bytes, from: ConvertFrom) -> Response {
    let options = match convert_options(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let snapshot = api.config().snapshot();
    let config = std::sync::Arc::clone(&snapshot.config);
    let (kind, id) = match &from {
        ConvertFrom::Transcoder(id) => ("inline", id.clone()),
        ConvertFrom::Stream(id) => ("standalone", id.clone()),
    };
    let job_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        if kind == "inline" {
            to_inline_with(&config, &job_id, &options)
        } else {
            to_standalone_with(&config, &job_id, &options)
        }
    })
    .await;
    let conversion = match result {
        Ok(Ok(c)) => c,
        Ok(Err(ConvertError::UnknownTranscoder(id))) => return not_found(&id),
        Ok(Err(ConvertError::UnknownStream(id))) => {
            return fail(
                StatusCode::NOT_FOUND,
                "stream_not_found",
                &format!("stream '{id}' does not exist"),
                &[],
            );
        }
        Ok(Err(e @ ConvertError::Internal(_))) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "convert_failed",
                &e.to_string(),
                &[],
            );
        }
        Err(_) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the conversion could not be made",
                &[],
            );
        }
    };
    // The proposal as a change of the document the operator wrote: what the conversion leaves
    // alone keeps its raw form.
    let mut document = (*snapshot.document).clone();
    gammity_config::document::rebase(
        &mut document,
        &gammity_config::document::canonical(&snapshot.config),
        &gammity_config::document::canonical(&conversion.config),
    );
    let _ = gammity_config::url_options::expand(&mut document);
    gammity_config::redact::redact(&mut document);
    let stream = if kind == "inline" {
        snapshot
            .config
            .transcoder(&id)
            .map(|t| t.source.clone())
            .unwrap_or_default()
    } else {
        id.clone()
    };
    ok(
        api,
        &json!({
            "kind": kind,
            "stream": stream,
            "transcoder": id,
            "applicable": conversion.applicable(),
            "config": document,
            "changes": conversion.changes,
            "blockers": conversion.blockers,
            "notes": conversion.notes,
        }),
    )
}

/// The overrides of a profile user, counted.
fn override_count(t: &Transcoder) -> u32 {
    u32::try_from(gammity_config::profile::overrides(t).len()).unwrap_or(u32::MAX)
}

/// `GET /transcoding/profiles`: every profile of the config file with its users.
pub(crate) async fn profiles(State(api): State<ApiState>) -> Response {
    let file = api.config().effective_state().file.clone();
    let profiles = file
        .transcode_profiles
        .iter()
        .map(|p| TranscodeProfileUsage {
            id: p.id.clone(),
            description: p.description.clone(),
            renditions: p.renditions.iter().map(|r| r.id.clone()).collect(),
            users: gammity_config::profile::users(&file, &p.id)
                .into_iter()
                .map(|u| {
                    let overrides = match u.kind {
                        "transcoder" => file
                            .transcoders
                            .iter()
                            .find(|t| t.id == u.id)
                            .map_or(0, override_count),
                        "stream" => file
                            .stream(&u.id)
                            .and_then(|s| s.transcode.as_ref())
                            .map_or(0, |t| {
                                override_count(&gammity_config::profile::transcoder_of(
                                    &u.id, &u.id, true, t,
                                ))
                            }),
                        _ => 0,
                    };
                    TranscodeProfileUser {
                        kind: u.kind.to_owned(),
                        id: u.id,
                        input: u.input,
                        overrides,
                    }
                })
                .collect(),
        })
        .collect();
    ok(&api, &TranscodeProfilesView { profiles })
}

/// The effective settings of `t` in `config`.
fn effective_of(config: &Config, t: &Transcoder) -> EffectiveTranscode {
    let overrides = gammity_config::profile::overrides(t);
    match gammity_config::profile::effective(config, t) {
        Ok(e) => {
            let mut settings = serde_json::to_value(&e).unwrap_or_default();
            if let Some(m) = settings.as_object_mut() {
                for key in ["id", "enabled", "source", "profile", "placement"] {
                    m.remove(key);
                }
            }
            EffectiveTranscode {
                profile: t.profile.clone(),
                overrides,
                settings: Some(settings),
                error: None,
            }
        }
        Err(e) => EffectiveTranscode {
            profile: t.profile.clone(),
            overrides,
            settings: None,
            error: Some(e.to_string()),
        },
    }
}

/// The file config with the transcoding policy of this node applied (AD-N13): the profiles
/// as this node runs them. The file itself outside a cluster or without a policy.
fn on_this_node(file: Arc<Config>) -> Arc<Config> {
    match file.cluster.as_ref().map(|c| c.id.clone()) {
        Some(own) => gammity_config::nodes::policy::apply_transcoding_policy(&file, &own),
        None => file,
    }
}

/// `GET /transcoders/{id}/effective`: the settings in force on this node of an entry of
/// `transcoders[]` (its profile with this node's changes, then its own settings).
pub(crate) async fn effective(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let file = on_this_node(api.config().effective_state().file.clone());
    match file.transcoders.iter().find(|t| t.id == id) {
        Some(t) => ok(&api, &effective_of(&file, t)),
        None => not_found(&id),
    }
}

/// `GET /streams/{id}/transcode/effective`: the settings in force on this node of a stream's
/// `transcode`.
pub(crate) async fn stream_effective(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    let file = on_this_node(api.config().effective_state().file.clone());
    let Some(stream) = file.stream(&id) else {
        return crate::router::stream_not_found(&id);
    };
    let Some(t) = &stream.transcode else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_transcoded",
            &format!("stream '{id}' is not transcoded inline (it has no `transcode` section)"),
            &[],
        );
    };
    let t = gammity_config::profile::transcoder_of(&id, &id, stream.enabled, t);
    ok(&api, &effective_of(&file, &t))
}
