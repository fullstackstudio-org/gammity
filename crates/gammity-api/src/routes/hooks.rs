//! Hooks (`hooks.endpoints`): `GET /hooks` (the script switch and what each endpoint did since
//! it was built) and the test call behind `POST /hooks/test` (the handler is in
//! [`super::testing`], next to the other "Save & test" routes).
//!
//! Nothing here shows a URL, a header value, a secret or an answer body: the status has
//! counters and short cleaned messages (and the queue of a notify endpoint), a test says the
//! host of a resolved address and which fields an answer set, never a value. A test never
//! connects to a push destination and never writes to a spool.

use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{
    Config, ConfigChangeOrigin, DiscoverSource, EpgSourceType, HookEndpoint, Input,
    InputResolveHook, MetadataSource, Output, OutputResolveHook, PlayRedirectHook,
    ProvisioningSource, RtmpMode, RtmpOutputMode, SessionEventsHook, SrtMode, WebhookEvent,
};
use gammity_core::stream::backup::Health;
use gammity_core::{BackupStatus, InputBackupStatus};
use gammity_core::{
    OutputResolveKind, OutputResolveReason, OutputResolveRequest, ResolveKind, ResolveReason,
    ResolveRequest,
};
use gammity_epg::hook_source::{self, HookParseOptions, HookParsed};
use gammity_epg::{Demand, Limits, SourceIdMap};
use serde_json::{Value, json};

use crate::ApiState;
use crate::dto::{
    HookDropped, HookEndpointStatus, HookLastCall, HookLastError, HookQueue, HookScriptsStatus,
    HookSelectStream, HookState, HookTestResponse, HooksStatus, TestResponse,
};
use crate::hooks::call::clean_text;
use crate::hooks::exec::{SCRIPTS_OFF, Scripts};
use crate::hooks::notify::QueueSnapshot;
use crate::hooks::redirect::{RedirectCandidate, RedirectRequest, Steer};
use crate::hooks::validate;
use crate::hooks::{
    CallOpts, HookAnswer, HookCaller, HookFailure, enrich, output_resolve, redirect, resolve,
    scte35, select,
};
use crate::monitoring::{AlertEvent, rfc3339_utc};
use crate::provisioning::answer::{self, Parsed};
use crate::provisioning::metadata;
use crate::router::{fail, ok};

/// The API view of the hooks of the running config.
#[must_use]
pub fn status(api: &ApiState) -> HooksStatus {
    let config = api.config().config();
    let at = |ms: u64| rfc3339_utc(UNIX_EPOCH + Duration::from_millis(ms));
    let selects = api.hooks().select_states().snapshot();
    let endpoints = api
        .hooks()
        .snapshot(&config)
        .into_iter()
        .map(|h| HookEndpointStatus {
            bindings: bindings(&config, &h.id),
            select: selects
                .iter()
                .filter(|s| s.hook == h.id)
                .map(|s| select_status(s, at))
                .collect(),
            queue: api.hook_notify().snapshot(&h.id).map(queue_status),
            id: h.id,
            kind: h.kind.to_owned(),
            transport: h.transport.to_owned(),
            enabled: h.enabled,
            state: match h.state {
                crate::hooks::HookState::Idle => HookState::Idle,
                crate::hooks::HookState::Ok => HookState::Ok,
                crate::hooks::HookState::Failing => HookState::Failing,
                crate::hooks::HookState::Open => HookState::Open,
                crate::hooks::HookState::Broken => HookState::Broken,
            },
            error: h.error,
            calls: h.stats.calls,
            ok: h.stats.ok,
            refused: h.stats.refused,
            errors: h.stats.errors,
            timeouts: h.stats.timeouts,
            breaker_open: h.stats.breaker_open,
            cache_hits: h.stats.cache_hits,
            stale_served: h.stats.stale_served,
            in_flight: h.stats.in_flight,
            last_call: h.stats.last_call.map(|c| HookLastCall {
                at: at(c.at_ms),
                duration_ms: c.duration_ms,
                result: c.result.as_str().to_owned(),
            }),
            last_error: h.stats.last_error.map(|e| HookLastError {
                at: at(e.at_ms),
                message: e.message,
            }),
        })
        .collect();
    HooksStatus {
        scripts: scripts_status(api),
        endpoints,
    }
}

/// The script switch as this process runs it, and whether the file says something else.
fn scripts_status(api: &ApiState) -> HookScriptsStatus {
    let boot = &api.config().boot_settings().hook_scripts;
    let running = api.hooks().scripts();
    HookScriptsStatus {
        enabled: running.is_some(),
        dir: running.map_or_else(
            || boot.dir.clone(),
            |s| s.dir.to_string_lossy().into_owned(),
        ),
        user: running.map(|s| user_name(s)),
        restart_required: api
            .config()
            .restart_required()
            .iter()
            .any(|p| p.contains("hook_scripts")),
    }
}

/// The name of the user scripts run as, or the numeric id when `/etc/passwd` has no entry.
fn user_name(scripts: &Scripts) -> String {
    let uid = scripts.effective_uid();
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut f = line.split(':');
                let name = f.next()?;
                let id: u32 = f.nth(1)?.parse().ok()?;
                (id == uid).then(|| name.to_owned())
            })
        })
        .unwrap_or_else(|| uid.to_string())
}

/// What an `input_select` task of one stream did, as the API shows it.
fn select_status(s: &select::SelectState, at: impl Fn(u64) -> String) -> HookSelectStream {
    HookSelectStream {
        stream: s.stream.clone(),
        last_asked: s.last_asked_ms.map(&at),
        last_reason: s.last_reason.map(str::to_owned),
        outcome: s.outcome.map(|o| {
            match o {
                select::SelectOutcome::Advice => "advice",
                select::SelectOutcome::NoOpinion => "no_opinion",
                select::SelectOutcome::Failed => "failed",
            }
            .to_owned()
        }),
        error: s.error.clone(),
        prefer: s.prefer.clone(),
        avoid: s.avoid.clone(),
        until: s.until_ms.map(&at),
        asked: s.asked,
        failed: s.failed,
    }
}

/// The queue of a notify endpoint as the API shows it.
fn queue_status(q: QueueSnapshot) -> HookQueue {
    HookQueue {
        queued: q.queued,
        spooled_bytes: q.spooled_bytes,
        oldest_s: q.oldest_s,
        delivered: q.delivered,
        dropped: HookDropped {
            queue_full: q.dropped.queue_full,
            spool_full: q.dropped.spool_full,
            expired: q.dropped.expired,
            refused: q.dropped.refused,
            disk_error: q.dropped.disk_error,
        },
        last_seq: q.last_seq,
        degraded: q.degraded,
    }
}

/// What uses hook `id`: `<stream>/<input>` for an input and `<stream>/<output>` for an output
/// bound to it, `epg:<id>` for an EPG source that takes its guide from it,
/// `provisioning:<id>` for a provisioning source that takes its channel list or its metadata
/// from it, `select:<stream>` and `scte35:<stream>` for a stream that asks it which input to
/// prefer or what to do with an ad break, `balancer` for the balancer that asks it where to
/// send viewers and `exporter:<id>` for an alert exporter that asks it for more detail.
fn bindings(config: &Config, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stream in &config.streams {
        for input in &stream.inputs {
            if input.resolve().is_some_and(|r| r.hook == id) {
                out.push(format!("{}/{}", stream.id, input.id()));
            }
        }
        for output in &stream.outputs {
            if output.resolve().is_some_and(|r| r.hook == id) {
                out.push(format!("{}/{}", stream.id, output.id()));
            }
        }
    }
    for source in &config.epg.sources {
        if source.kind == EpgSourceType::Hook && source.hook.as_deref() == Some(id) {
            out.push(format!("epg:{}", source.id));
        }
    }
    for source in &config.provisioning.sources {
        if source.hook() == id {
            out.push(format!("provisioning:{}", source.id()));
        }
    }
    for stream in &config.streams {
        if stream.backup.select.as_ref().is_some_and(|b| b.hook == id) {
            out.push(format!("select:{}", stream.id));
        }
        if stream
            .processing
            .scte35
            .as_ref()
            .and_then(|s| s.decide.as_ref())
            .is_some_and(|d| d.hook == id)
        {
            out.push(format!("scte35:{}", stream.id));
        }
    }
    if config
        .cluster
        .as_ref()
        .and_then(|c| c.balancer.redirect.as_ref())
        .is_some_and(|r| r.hook == id)
    {
        out.push("balancer".to_owned());
    }
    for exporter in &config.monitoring.exporters {
        if exporter.enrich().is_some_and(|b| b.hook == id) {
            out.push(format!("exporter:{}", exporter.id()));
        }
    }
    out
}

/// `GET /hooks`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    ok(&api, &status(&api))
}

// ---- the test call ----------------------------------------------------------------------

/// Longest a test waits for the parse of a guide answer, on top of the call.
const PARSE_WAIT: Duration = Duration::from_secs(30);

/// The address and kind of an input that can be bound to a resolve hook.
fn resolve_target(input: &Input) -> Option<(ResolveKind, String)> {
    match input {
        Input::Http(i) => Some((ResolveKind::Http, i.url.clone())),
        Input::Hls(i) => Some((ResolveKind::Hls, i.url.clone())),
        Input::Rtsp(i) => Some((ResolveKind::Rtsp, i.url.clone())),
        Input::Rtmp(i) if i.mode == RtmpMode::Caller => {
            Some((ResolveKind::Rtmp, i.url.clone().unwrap_or_default()))
        }
        Input::Srt(i) if i.mode == SrtMode::Caller => {
            let host = i.host.as_deref().unwrap_or("");
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            Some((ResolveKind::Srt, format!("srt://{host}:{}", i.port)))
        }
        _ => None,
    }
}

/// A made-up binding for a test without an input to take it from. The address is reserved
/// for documentation (RFC 2606), so it can never be somebody's real stream.
fn sample_request(hook: &str) -> ResolveRequest {
    ResolveRequest {
        hook: hook.to_owned(),
        stream: "sample".to_owned(),
        input: "sample".to_owned(),
        kind: ResolveKind::Http,
        url: "https://example.net/live/sample.ts".to_owned(),
        params: std::collections::BTreeMap::new(),
        reason: ResolveReason::Probe,
        attempt: 0,
        status: None,
    }
}

fn unprocessable(message: &str) -> Response {
    fail(
        StatusCode::UNPROCESSABLE_ENTITY,
        "unknown_binding",
        message,
        &[],
    )
}

/// The request a test of resolve hook `hook` sends: the input the body names (`stream` and
/// `input`), else the first input bound to the hook, else a sample.
#[allow(clippy::result_large_err)]
fn resolve_request(config: &Config, hook: &str, body: &Value) -> Result<ResolveRequest, Response> {
    let wanted = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let (stream_id, input_id) = (wanted("stream"), wanted("input"));
    if input_id.is_some() && stream_id.is_none() {
        return Err(unprocessable("`input` needs the `stream` it belongs to"));
    }
    let found = config
        .streams
        .iter()
        .filter(|s| stream_id.is_none_or(|id| s.id == id))
        .flat_map(|s| s.inputs.iter().map(move |i| (s, i)))
        .filter(|(_, i)| input_id.is_none_or(|id| i.id() == id))
        .find(|(_, i)| i.resolve().is_some_and(|r| r.hook == hook));
    let Some((stream, input)) = found else {
        if stream_id.is_some() {
            return Err(unprocessable(
                "that input does not exist or is not bound to this hook",
            ));
        }
        return Ok(sample_request(hook));
    };
    let (Some((kind, url)), Some(binding)) = (resolve_target(input), input.resolve()) else {
        return Ok(sample_request(hook));
    };
    Ok(ResolveRequest {
        hook: hook.to_owned(),
        stream: stream.id.clone(),
        input: input.id().to_owned(),
        kind,
        url,
        params: binding.params.clone(),
        reason: ResolveReason::Probe,
        attempt: 0,
        status: None,
    })
}

/// One test, as the facts it will be answered with.
struct Run {
    started: Instant,
    transport: &'static str,
    point: &'static str,
    /// The HTTP status of what came back.
    status: Option<u16>,
    error: Option<String>,
}

impl Run {
    fn response(self, test: TestResponse) -> HookTestResponse {
        let test = test
            .with("Hook point", self.point)
            .with(
                "Transport",
                if self.transport == "script" {
                    "Local script"
                } else {
                    "HTTP"
                },
            )
            .took(self.started);
        HookTestResponse {
            duration_ms: test.latency_ms,
            test,
            error: self.error,
            status: self.status,
        }
    }

    fn passed(self, summary: impl Into<String>) -> HookTestResponse {
        self.response(TestResponse::pass(summary))
    }

    fn failed(mut self, summary: impl Into<String>) -> HookTestResponse {
        let summary = summary.into();
        self.error = Some(summary.clone());
        self.response(TestResponse::fail(summary))
    }
}

/// What an answer says about the HTTP status of the call (a script has none).
fn status_of(caller: &HookCaller, answer: &Result<HookAnswer, HookFailure>) -> Option<u16> {
    if caller.transport_name() == "script" {
        return None;
    }
    match answer {
        Ok(HookAnswer::Answer(_)) => Some(200),
        Ok(HookAnswer::Refused { status, .. }) => Some(*status),
        Err(HookFailure::Status(s)) => Some(*s),
        _ => None,
    }
}

fn refusal(status: u16, reason: Option<&str>) -> String {
    match reason {
        Some(r) => format!("The hook refused (HTTP {status}): {r}"),
        None => format!("The hook refused (HTTP {status})"),
    }
}

/// How long a test of `def` may take at most: its call, and for a guide the parse.
fn limit_of(def: &HookEndpoint) -> Duration {
    let call = Duration::from_millis(u64::from(def.timeout_ms())) + Duration::from_secs(5);
    if matches!(
        def,
        HookEndpoint::EpgFetch(_)
            | HookEndpoint::SourceDiscover(_)
            | HookEndpoint::StreamMetadata(_)
    ) {
        call + PARSE_WAIT
    } else {
        call
    }
}

/// Sends one call with `test: true` to the candidate `endpoint` and says what came back. A
/// single attempt that neither asks nor tells the breaker and counts nothing. A script
/// endpoint runs only while the script switch is on; otherwise the answer says it will not.
///
/// # Errors
///
/// A ready response when the body names an input that does not exist.
#[allow(clippy::result_large_err)]
pub(crate) async fn test_endpoint(
    api: &ApiState,
    endpoint: HookEndpoint,
    body: &Value,
) -> Result<HookTestResponse, Response> {
    let config = api.config().config();
    let request = match &endpoint {
        HookEndpoint::InputResolve(_) => Some(resolve_request(&config, endpoint.id(), body)?),
        _ => None,
    };
    let output_request = match &endpoint {
        HookEndpoint::OutputResolve(_) => Some(output_request(&config, endpoint.id(), body)?),
        _ => None,
    };
    let select_test = match &endpoint {
        HookEndpoint::InputSelect(_) => Some(select_test(&config, endpoint.id(), body)?),
        _ => None,
    };
    let scte35_test = match &endpoint {
        HookEndpoint::Scte35Decide(_) => Some(scte35_test(&config, endpoint.id(), body)?),
        _ => None,
    };
    let caller = HookCaller::build(
        &endpoint,
        crate::hooks::AlertSlot::default(),
        api.hooks().scripts(),
    );
    let run = Run {
        started: Instant::now(),
        transport: caller.transport_name(),
        point: endpoint.kind(),
        status: None,
        error: None,
    };
    if let Some(why) = caller.broken() {
        return Ok(if why == SCRIPTS_OFF {
            run.failed(
                "Will not run: scripts are off on this server. Turn them on with \
                 settings.hook_scripts.enabled in the config file and restart.",
            )
        } else {
            run.failed(format!("The hook cannot be used: {why}"))
        });
    }
    let limit = limit_of(&endpoint);
    let test = async {
        match &endpoint {
            HookEndpoint::InputResolve(def) => {
                let request = request.unwrap_or_else(|| sample_request(endpoint.id()));
                test_resolve(run, &caller, def, &request).await
            }
            HookEndpoint::ConfigValidate(_) => test_validate(run, api, &caller, &config).await,
            HookEndpoint::EpgFetch(_) => test_epg(run, &caller, &config, endpoint.id()).await,
            HookEndpoint::OutputResolve(def) => {
                let request =
                    output_request.unwrap_or_else(|| sample_output_request(endpoint.id()));
                test_output_resolve(run, &caller, def, &request).await
            }
            HookEndpoint::SessionEvents(def) => test_session_events(run, &caller, def).await,
            HookEndpoint::SourceDiscover(_) => {
                test_discover(run, &caller, &config, &endpoint).await
            }
            HookEndpoint::InputSelect(_) => match select_test {
                Some(t) => test_select(run, &caller, &t).await,
                None => run.failed("The sample request could not be built"),
            },
            HookEndpoint::PlayRedirect(def) => test_redirect(run, &caller, def, &config).await,
            HookEndpoint::StreamMetadata(_) => {
                test_metadata(run, &caller, &config, &endpoint).await
            }
            HookEndpoint::Scte35Decide(_) => match scte35_test {
                Some(t) => test_scte35(run, &caller, &t).await,
                None => run.failed("The sample request could not be built"),
            },
            HookEndpoint::AlertEnrich(_) => test_enrich(run, &caller, &config, &endpoint).await,
            HookEndpoint::RecordDone(def) => {
                test_notify(run, &caller, def.batch_max, vec![sample_record_event()]).await
            }
            HookEndpoint::ConfigChanged(def) => {
                test_notify(run, &caller, def.batch_max, vec![sample_changed_event()]).await
            }
        }
    };
    Ok(tokio::time::timeout(limit, test)
        .await
        .unwrap_or_else(|_| HookTestResponse {
            test: TestResponse::fail(format!("No answer within {} s", limit.as_secs())),
            error: Some("no answer in time".to_owned()),
            duration_ms: u64::try_from(limit.as_millis()).unwrap_or(u64::MAX),
            status: None,
        }))
}

/// `input.resolve`: the answer goes through the checks of the resolver; the summary says the
/// host of the address, never the address.
async fn test_resolve(
    mut run: Run,
    caller: &HookCaller,
    def: &InputResolveHook,
    request: &ResolveRequest,
) -> HookTestResponse {
    let fields = resolve::request_fields(request);
    let answer = caller.call(&fields, CallOpts::resolve().as_test()).await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => match resolve::check_answer(&bytes, def, request) {
            Ok((target, ttl)) => run
                .response(TestResponse::pass(format!(
                    "The hook gave an address on {}",
                    target.host_label()
                )))
                .with_details(&[
                    ("Input type", request.kind.as_str().to_owned()),
                    ("Mirrors", target.mirrors.len().to_string()),
                    ("Headers", target.headers.len().to_string()),
                    ("Valid for", format!("{} s", ttl.as_secs())),
                ]),
            Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
        },
        Ok(HookAnswer::NoOpinion) => {
            run.passed("The hook has no opinion: the configured address is used")
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

/// `config.validate`: the running config (redacted) with `dry_run: true` and no change.
async fn test_validate(
    mut run: Run,
    api: &ApiState,
    caller: &HookCaller,
    config: &std::sync::Arc<Config>,
) -> HookTestResponse {
    let request = validate::Request {
        origin: "api",
        actor: None,
        dry_run: true,
        revision: api.config().revision().short().to_owned(),
    };
    let fields = validate::fields(&request, config, config);
    let answer = caller.call(&fields, CallOpts::validate().as_test()).await;
    run.status = status_of(caller, &answer);
    if let Err(f) = &answer {
        return run.failed(clean_text(&f.to_string()));
    }
    let verdict = validate::verdict_of(caller.def(), answer);
    let warnings = verdict.warnings.len();
    let test = if verdict.allowed() {
        TestResponse::pass("The validator answered and would allow this config")
    } else {
        TestResponse::pass(format!(
            "The validator answered and would refuse this config ({} problem{})",
            verdict.problems.len(),
            if verdict.problems.len() == 1 { "" } else { "s" }
        ))
    };
    let first = verdict.problems.first().map(|p| p.message.clone());
    run.response(test)
        .with_details(&[("Warnings", warnings.to_string())])
        .with_first_detail("First problem", first)
}

/// `epg.fetch`: a request for the source that names the hook (else a sample), whose answer is
/// parsed and thrown away.
async fn test_epg(
    mut run: Run,
    caller: &HookCaller,
    config: &Config,
    id: &str,
) -> HookTestResponse {
    let source = config
        .epg
        .sources
        .iter()
        .find(|s| s.kind == EpgSourceType::Hook && s.hook.as_deref() == Some(id));
    let params = source.map(|s| s.params.clone()).unwrap_or_default();
    let id_map = SourceIdMap {
        source: source.map(|s| s.id_map.clone()).unwrap_or_default(),
        global: config.epg.id_map.clone(),
    };
    let demand = Demand {
        all_days: Some(7),
        ..Demand::default()
    };
    let now = unix_now();
    let request = hook_source::request(
        source.map_or("sample", |s| s.id.as_str()),
        &params,
        &id_map,
        &demand,
        None,
        now,
    );
    let answer = caller
        .call(
            &crate::hooks::epg::fields(&request),
            CallOpts::epg().as_test(),
        )
        .await;
    run.status = status_of(caller, &answer);
    let bytes = match answer {
        Ok(HookAnswer::Answer(bytes)) => bytes,
        Ok(HookAnswer::NoOpinion) => {
            return run.passed("The hook has no new guide to give (unchanged)");
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            return run.failed(refusal(status, reason.as_deref()));
        }
        Err(f) => return run.failed(clean_text(&f.to_string())),
    };
    let size = bytes.len();
    let parsed = tokio::task::spawn_blocking(move || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let limits = Limits::default();
        let opts = HookParseOptions {
            now,
            id_map: &id_map,
            demand: &demand,
            limits: &limits,
            cancel: &cancel,
        };
        hook_source::parse(&bytes, &opts)
    })
    .await;
    let parsed = match parsed {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return run.failed(format!("The hook gave an unusable guide: {e}")),
        Err(_) => return run.failed("The answer could not be read"),
    };
    match parsed {
        HookParsed::Unchanged => run.passed("The hook answered \"unchanged\""),
        HookParsed::Data { parsed, .. } => {
            let kept: usize = parsed.programmes.values().map(Vec::len).sum();
            let first = parsed.programmes.values().flatten().map(|p| p.start).min();
            let last = parsed.programmes.values().flatten().map(|p| p.stop).max();
            let skipped = parsed
                .programmes_seen
                .saturating_sub(u64::try_from(kept).unwrap_or(u64::MAX));
            let window = first.zip(last).map(|(a, b)| {
                format!(
                    "{} to {}",
                    gammity_epg::format_rfc3339(a),
                    gammity_epg::format_rfc3339(b)
                )
            });
            let first_reason = parsed.warnings.first().map(|w| clean_text(w));
            run.response(TestResponse::pass(format!(
                "Read {} channels with {kept} programmes",
                parsed.channels.len()
            )))
            .with_details(&[
                ("Answer", format!("{size} bytes")),
                ("Skipped programmes", skipped.to_string()),
            ])
            .with_first_detail("Time span", window)
            .with_first_detail("First problem", first_reason)
        }
    }
}

// ---- output.resolve ------------------------------------------------------------------------

/// The kind and the configured address of an output that can be bound to an `output_resolve`
/// hook (the same address its driver passes to the hook).
fn output_target(output: &Output) -> Option<(OutputResolveKind, String)> {
    match output {
        Output::Rtmp(o) if o.mode == RtmpOutputMode::Push => {
            Some((OutputResolveKind::Rtmp, o.url.clone()))
        }
        Output::Srt(o) if o.mode == SrtMode::Caller => {
            let host = o.host.as_deref().unwrap_or("");
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            Some((OutputResolveKind::Srt, format!("srt://{host}:{}", o.port)))
        }
        Output::HttpPush(o) => Some((OutputResolveKind::HttpPush, o.url.clone())),
        Output::Hls(o) => o
            .push
            .as_ref()
            .map(|p| (OutputResolveKind::Hls, p.url.clone())),
        Output::Dash(o) => o
            .push
            .as_ref()
            .map(|p| (OutputResolveKind::Dash, p.url.clone())),
        _ => None,
    }
}

/// A made-up binding for a test without an output to take it from (an address reserved for
/// documentation, RFC 2606).
fn sample_output_request(hook: &str) -> OutputResolveRequest {
    OutputResolveRequest {
        hook: hook.to_owned(),
        stream: "sample".to_owned(),
        output: "sample".to_owned(),
        kind: OutputResolveKind::HttpPush,
        url: "https://example.net/ingest/sample".to_owned(),
        params: std::collections::BTreeMap::new(),
        reason: OutputResolveReason::Test,
        attempt: 0,
        status: None,
    }
}

/// The request a test of output hook `hook` sends: the output the body names (`stream` and
/// `output`), else the first output bound to the hook, else a sample.
#[allow(clippy::result_large_err)]
fn output_request(
    config: &Config,
    hook: &str,
    body: &Value,
) -> Result<OutputResolveRequest, Response> {
    let wanted = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let (stream_id, output_id) = (wanted("stream"), wanted("output"));
    if output_id.is_some() && stream_id.is_none() {
        return Err(unprocessable("`output` needs the `stream` it belongs to"));
    }
    let found = config
        .streams
        .iter()
        .filter(|s| stream_id.is_none_or(|id| s.id == id))
        .flat_map(|s| s.outputs.iter().map(move |o| (s, o)))
        .filter(|(_, o)| output_id.is_none_or(|id| o.id() == id))
        .find(|(_, o)| o.resolve().is_some_and(|r| r.hook == hook));
    let Some((stream, output)) = found else {
        if stream_id.is_some() {
            return Err(unprocessable(
                "that output does not exist or is not bound to this hook",
            ));
        }
        return Ok(sample_output_request(hook));
    };
    let (Some((kind, url)), Some(binding)) = (output_target(output), output.resolve()) else {
        return Ok(sample_output_request(hook));
    };
    Ok(OutputResolveRequest {
        hook: hook.to_owned(),
        stream: stream.id.clone(),
        output: output.id().to_owned(),
        kind,
        url,
        params: binding.params.clone(),
        reason: OutputResolveReason::Test,
        attempt: 0,
        status: None,
    })
}

/// `output.resolve`: the answer goes through the checks of the resolver; the summary names the
/// host, the fields the answer set and its lifetime, never a value. Nothing connects to the
/// destination.
async fn test_output_resolve(
    mut run: Run,
    caller: &HookCaller,
    def: &OutputResolveHook,
    request: &OutputResolveRequest,
) -> HookTestResponse {
    let fields = output_resolve::request_fields(request);
    let answer = caller
        .call(&fields, CallOpts::output_resolve().as_test())
        .await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => match output_resolve::check_answer(&bytes, def, request) {
            Ok(Some((target, ttl))) => {
                let mut set = Vec::new();
                if target.url.is_some() {
                    set.push("url");
                }
                if target.key.is_some() {
                    set.push("key");
                }
                if target.streamid.is_some() {
                    set.push("streamid");
                }
                if target.passphrase.is_some() {
                    set.push("passphrase");
                }
                if !target.headers.is_empty() {
                    set.push("headers");
                }
                if target.auth.is_some() {
                    set.push("auth");
                }
                let valid = if ttl.is_zero() {
                    "asked again at every connect".to_owned()
                } else {
                    format!("{} s", ttl.as_secs())
                };
                run.response(TestResponse::pass(format!(
                    "The hook answered for {}: destination on {}",
                    request.kind.as_str(),
                    target.host_label(&request.url)
                )))
                .with_details(&[
                    ("Output type", request.kind.as_str().to_owned()),
                    ("Fields set", set.join(", ")),
                    ("Valid for", valid),
                ])
            }
            Ok(None) => run
                .passed("The hook has no opinion: the configured address and credentials are used"),
            Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
        },
        Ok(HookAnswer::NoOpinion) => {
            run.passed("The hook has no opinion: the configured address and credentials are used")
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- session.events ------------------------------------------------------------------------

/// A made-up viewer session (documentation addresses only) for the two sample events.
fn sample_session_events() -> Vec<Value> {
    let start = crate::session_stats::SessionStart {
        id: "1700000000000-1".to_owned(),
        stream: "sample".to_owned(),
        rendition: None,
        output: "sample".to_owned(),
        protocol: "hls".to_owned(),
        user: None,
        ip: Some("192.0.2.10".to_owned()),
        client: None,
        client_claimed: None,
        client_app: None,
        started_at: "2023-11-14T22:13:20.000Z".to_owned(),
        started_at_ms: 1_700_000_000_000,
    };
    let end = crate::dto::SessionRecord {
        id: start.id.clone(),
        stream: start.stream.clone(),
        rendition: None,
        stream_name: Some("Sample".to_owned()),
        output: start.output.clone(),
        protocol: start.protocol.clone(),
        user: None,
        ip: start.ip.clone(),
        user_agent: None,
        started_at: start.started_at.clone(),
        ended_at: "2023-11-14T22:14:20.000Z".to_owned(),
        duration_s: 60,
        bytes: 1_048_576,
        end_reason: "client_closed".to_owned(),
        viewer: None,
        client: None,
        client_claimed: None,
        client_app: None,
        country: None,
    };
    // `seq` 0 is never assigned to a real event (they count from 1), so a receiver that
    // dedupes by (`epoch`, `seq`) never skips a real event for a test.
    [
        ("session.start", serde_json::to_value(&start)),
        ("session.end", serde_json::to_value(&end)),
    ]
    .into_iter()
    .map(|(name, session)| {
        json!({
            "event": name,
            "session": session.unwrap_or(Value::Null),
            "seq": 0,
            "test": true,
        })
    })
    .collect()
}

/// `session.events`: one batch with a sample `session.start` and `session.end`, both marked
/// `test: true` with `seq` 0, in the epoch `test`. It goes straight to the receiver: it is not
/// spooled and counts nothing.
async fn test_session_events(
    run: Run,
    caller: &HookCaller,
    def: &SessionEventsHook,
) -> HookTestResponse {
    test_notify(run, caller, def.batch_max, sample_session_events()).await
}

/// A notify endpoint: one batch of sample events (all marked `test: true`, `seq` 0) in the epoch
/// `test`. It goes straight to the receiver: it is not spooled and counts nothing.
async fn test_notify(
    mut run: Run,
    caller: &HookCaller,
    batch_max: u32,
    events: Vec<Value>,
) -> HookTestResponse {
    let count = events.len();
    let body = json!({ "epoch": "test", "events": events });
    let answer = caller.call(&body, CallOpts::notify().as_test()).await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(_) | HookAnswer::NoOpinion) => run
            .response(TestResponse::pass(
                "The receiver acknowledged a batch of sample events",
            ))
            .with_details(&[
                ("Events", count.to_string()),
                ("Batch limit", format!("{batch_max} events")),
            ]),
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- input.select --------------------------------------------------------------------------

/// What a test of an `input_select` endpoint asks: a stream and its inputs, as the failover of
/// that stream would show them to the hook.
struct SelectTest {
    stream: String,
    params: std::collections::BTreeMap<String, String>,
    status: BackupStatus,
}

/// The failover state a stream with inputs `ids` would show a hook: the first input on air and
/// healthy, the others waiting. Built from the config, so a test never reads or touches the
/// running stream.
fn sample_backup(ids: &[String]) -> BackupStatus {
    let inputs = ids
        .iter()
        .enumerate()
        .map(|(i, id)| InputBackupStatus {
            id: id.clone(),
            priority: u32::try_from(i + 1).unwrap_or(u32::MAX),
            running: i == 0,
            health: if i == 0 {
                Health::Healthy
            } else {
                Health::Stopped
            },
            since_ms: None,
            avoided: false,
        })
        .collect();
    BackupStatus {
        active: ids.first().cloned(),
        on_air: ids.first().cloned(),
        inputs,
        ..BackupStatus::default()
    }
}

/// The stream a test of `input_select` hook `hook` is about: the one the body names, else the
/// first that asks the hook, else a sample with two inputs.
#[allow(clippy::result_large_err)]
fn select_test(config: &Config, hook: &str, body: &Value) -> Result<SelectTest, Response> {
    let wanted = body
        .get("stream")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let found = config
        .streams
        .iter()
        .filter(|s| wanted.is_none_or(|id| s.id == id))
        .find_map(|s| {
            let binding = s.backup.select.as_ref().filter(|b| b.hook == hook)?;
            Some((s, binding))
        });
    let Some((stream, binding)) = found else {
        if wanted.is_some() {
            return Err(unprocessable(
                "that stream does not exist or does not ask this hook",
            ));
        }
        let ids = ["main".to_owned(), "backup".to_owned()];
        return Ok(SelectTest {
            stream: "sample".to_owned(),
            params: std::collections::BTreeMap::new(),
            status: sample_backup(&ids),
        });
    };
    let ids: Vec<String> = stream.inputs.iter().map(|i| i.id().to_owned()).collect();
    Ok(SelectTest {
        stream: stream.id.clone(),
        params: binding.params.clone(),
        status: sample_backup(&ids),
    })
}

/// `input.select`: the answer is read as the advice task reads it (every input it names must
/// be an input of the stream); nothing is handed to a failover controller.
async fn test_select(mut run: Run, caller: &HookCaller, test: &SelectTest) -> HookTestResponse {
    let fields = select::request_fields(&test.stream, &test.params, "start", &test.status);
    let answer = caller.call(&fields, CallOpts::validate().as_test()).await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => {
            let known: Vec<&str> = test.status.inputs.iter().map(|i| i.id.as_str()).collect();
            match select::parse(&bytes, &known) {
                Ok(advice) if advice.is_empty() => {
                    run.passed("The hook has no opinion: the automatic failover rules apply")
                }
                Ok(advice) => {
                    let summary = match (&advice.prefer, advice.avoid.len()) {
                        (Some(p), 0) => format!("The hook prefers input {p}"),
                        (Some(p), n) => format!(
                            "The hook prefers input {p} and avoids {n} input{}",
                            if n == 1 { "" } else { "s" }
                        ),
                        (None, n) => {
                            format!("The hook avoids {n} input{}", if n == 1 { "" } else { "s" })
                        }
                    };
                    run.response(TestResponse::pass(summary)).with_details(&[
                        ("Stream", test.stream.clone()),
                        ("Avoids", advice.avoid.join(", ")),
                        (
                            "Valid for",
                            advice.ttl_s.map_or_else(
                                || "three times the refresh time".to_owned(),
                                |t| format!("{t} s"),
                            ),
                        ),
                    ])
                }
                Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
            }
        }
        Ok(HookAnswer::NoOpinion) => {
            run.passed("The hook has no opinion: the automatic failover rules apply")
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- scte35.decide -------------------------------------------------------------------------

/// What a test of a `scte35_decide` endpoint asks: a sample ad break on a stream.
struct Scte35Test {
    stream: String,
    params: std::collections::BTreeMap<String, String>,
    slate: Option<String>,
    inputs: Vec<String>,
}

/// The stream a test of `scte35_decide` hook `hook` is about: the one the body names, else the
/// first that asks the hook, else a sample with a `main` and a `slate` input.
#[allow(clippy::result_large_err)]
fn scte35_test(config: &Config, hook: &str, body: &Value) -> Result<Scte35Test, Response> {
    let wanted = body
        .get("stream")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let found = config
        .streams
        .iter()
        .filter(|s| wanted.is_none_or(|id| s.id == id))
        .find_map(|s| {
            let decide = s
                .processing
                .scte35
                .as_ref()?
                .decide
                .as_ref()
                .filter(|d| d.hook == hook)?;
            Some((s, decide))
        });
    let Some((stream, decide)) = found else {
        if wanted.is_some() {
            return Err(unprocessable(
                "that stream does not exist or does not ask this hook",
            ));
        }
        return Ok(Scte35Test {
            stream: "sample".to_owned(),
            params: std::collections::BTreeMap::new(),
            slate: Some("slate".to_owned()),
            inputs: vec!["main".to_owned(), "slate".to_owned()],
        });
    };
    Ok(Scte35Test {
        stream: stream.id.clone(),
        params: decide.params.clone(),
        slate: decide.slate.clone(),
        inputs: stream.inputs.iter().map(|i| i.id().to_owned()).collect(),
    })
}

/// A made-up ad break: a `splice_insert` going out of the network for 30 seconds.
fn sample_cue() -> Option<crate::dto::Scte35CueInfo> {
    use gammity_core::scte35::{CueAt, CueCommand, CueRequest, CueType, Scte35Log, encode_cue};
    let request = CueRequest {
        kind: CueType::Out,
        duration_90k: Some(30 * 90_000),
        event_id: Some(4242),
        at: CueAt::Pts(900_000),
        command: CueCommand::SpliceInsert,
    };
    let (section, _) = encode_cue(&request, 4242, None).ok()?;
    let raw = section.to_bytes().ok()?;
    let record = Scte35Log::default().push(500, &raw, crate::hooks::now_ms())?;
    Some(crate::scte35::cue_info(
        &record,
        crate::dto::Scte35CueSource::Input,
    ))
}

/// `scte35.decide`: the answer goes through the checks of the break task; nothing is switched.
async fn test_scte35(mut run: Run, caller: &HookCaller, test: &Scte35Test) -> HookTestResponse {
    let Some(cue) = sample_cue() else {
        return run.failed("The sample cue could not be built");
    };
    let fields = scte35::request_fields(&test.stream, &test.params, &cue, 5_000, &test.inputs);
    let answer = caller.call(&fields, CallOpts::validate().as_test()).await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => {
            match scte35::parse_answer(&bytes, test.slate.as_deref(), &test.inputs) {
                Ok(scte35::Action::Pass) => run.passed("The hook lets the break pass"),
                Ok(action) => {
                    let (verb, input, duration) = match &action {
                        scte35::Action::Slate { input, duration } => {
                            ("switches to the slate", input, duration)
                        }
                        scte35::Action::Replace { input, duration } => {
                            ("switches to another input", input, duration)
                        }
                        scte35::Action::Pass => return run.passed("The hook lets the break pass"),
                    };
                    run.response(TestResponse::pass(format!(
                        "For a 30 s break the hook {verb}"
                    )))
                    .with_details(&[
                        ("Input", input.clone()),
                        ("Action", action.name().to_owned()),
                        (
                            "Break length",
                            duration.map_or_else(
                                || "the length of the cue".to_owned(),
                                |d| format!("{} s", d.as_secs()),
                            ),
                        ),
                    ])
                }
                Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
            }
        }
        Ok(HookAnswer::NoOpinion) => run.passed("The hook has no opinion: the break passes"),
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- play.redirect -------------------------------------------------------------------------

/// A made-up viewer request (documentation address) with the nodes of the cluster as
/// candidates, else two sample nodes.
fn sample_redirect(config: &Config) -> RedirectRequest {
    let candidates: Vec<RedirectCandidate> = config
        .cluster
        .as_ref()
        .map(|c| {
            c.nodes
                .iter()
                .map(|n| RedirectCandidate {
                    node: n.id.clone(),
                    group: c
                        .groups
                        .iter()
                        .find(|g| g.nodes.contains(&n.id))
                        .map(|g| g.id.clone()),
                    zone: n.zone.clone(),
                    load: 0.2,
                    play_url: n.play_url.clone(),
                })
                .collect()
        })
        .filter(|v: &Vec<_>| !v.is_empty())
        .unwrap_or_else(|| {
            ["node-a", "node-b"]
                .into_iter()
                .map(|id| RedirectCandidate {
                    node: id.to_owned(),
                    group: None,
                    zone: None,
                    load: 0.2,
                    play_url: Some(format!("https://{id}.example.net")),
                })
                .collect()
        });
    RedirectRequest {
        stream: Some("sample".to_owned()),
        key: "sample".to_owned(),
        family: "hls",
        ip: "192.0.2.10".parse().ok(),
        country: Some("NL".to_owned()),
        user_agent: Some("gammity-test".to_owned()),
        default: candidates.first().map(|c| c.node.clone()),
        candidates,
    }
}

/// `play.redirect`: the answer goes through the checks of the balancer (a `node` must be a
/// candidate, a `url` must match `allowed_hosts`); the summary names a node or the host of a
/// base URL, never the URL. No viewer is redirected.
async fn test_redirect(
    mut run: Run,
    caller: &HookCaller,
    def: &PlayRedirectHook,
    config: &Config,
) -> HookTestResponse {
    let request = sample_redirect(config);
    let answer = caller
        .call(
            &redirect::request_fields(&request),
            CallOpts::validate().as_test(),
        )
        .await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => match redirect::check_answer(&bytes, def, &request) {
            Ok(checked) => {
                let valid = checked.ttl.map_or_else(
                    || {
                        if def.cache_s == 0 {
                            "not kept".to_owned()
                        } else {
                            format!("{} s (the cache time of the endpoint)", def.cache_s)
                        }
                    },
                    |t| format!("{} s", t.as_secs()),
                );
                let summary = match &checked.steer {
                    Some(Steer::Node(node)) => format!("The hook sends the viewer to node {node}"),
                    Some(Steer::Url(url)) => {
                        let host = reqwest::Url::parse(url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_owned))
                            .unwrap_or_default();
                        format!("The hook sends the viewer to a base URL on {host}")
                    }
                    None => "The hook has no opinion: the balancer chooses".to_owned(),
                };
                run.response(TestResponse::pass(summary))
                    .with_details(&[("Valid for", valid)])
            }
            Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
        },
        Ok(HookAnswer::NoOpinion) => run.passed("The hook has no opinion: the balancer chooses"),
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- stream.metadata -----------------------------------------------------------------------

/// `stream.metadata`: a request for the source that names the hook (else a sample source),
/// whose answer is parsed and summarised and thrown away: nothing is stored, nothing proposed.
async fn test_metadata(
    mut run: Run,
    caller: &HookCaller,
    config: &Arc<Config>,
    endpoint: &HookEndpoint,
) -> HookTestResponse {
    let id = endpoint.id();
    let source = config.provisioning.sources.iter().find_map(|s| match s {
        ProvisioningSource::Metadata(m) => (m.hook == id).then(|| m.clone()),
        ProvisioningSource::Discover(_) => None,
    });
    let source: MetadataSource = match source {
        Some(s) => s,
        None => match serde_json::from_value(json!({ "id": "sample", "hook": id })) {
            Ok(s) => s,
            Err(_) => return run.failed("The sample source could not be built"),
        },
    };
    let fields = metadata::request_fields(config, &source, None);
    let answer = caller.call(&fields, CallOpts::discover().as_test()).await;
    run.status = status_of(caller, &answer);
    let bytes = match answer {
        Ok(HookAnswer::Answer(bytes)) => bytes,
        Ok(HookAnswer::NoOpinion) => {
            return run.passed("The hook keeps its last answer (unchanged)");
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            return run.failed(refusal(status, reason.as_deref()));
        }
        Err(f) => return run.failed(clean_text(&f.to_string())),
    };
    let size = bytes.len();
    let parsed = tokio::task::spawn_blocking(move || metadata::parse(&bytes)).await;
    let parsed = match parsed {
        Ok(Ok(p)) => p,
        Ok(Err(why)) => return run.failed(format!("The hook gave an unusable answer: {why}")),
        Err(_) => return run.failed("The answer could not be read"),
    };
    let Parsed::Answer(list) = parsed else {
        return run.passed("The hook answered \"unchanged\"");
    };
    let known = list
        .channels
        .iter()
        .filter(|c| config.stream(&c.key).is_some())
        .count();
    let mut fields: Vec<&str> = Vec::new();
    for (name, set) in [
        ("name", list.channels.iter().any(|c| c.name.is_some())),
        (
            "description",
            list.channels.iter().any(|c| c.description.is_some()),
        ),
        (
            "category",
            list.channels.iter().any(|c| c.category.is_some()),
        ),
        ("logo", list.channels.iter().any(|c| c.logo.is_some())),
        ("tvg_id", list.channels.iter().any(|c| c.tvg_id.is_some())),
        (
            "service_name",
            list.channels.iter().any(|c| c.service_name.is_some()),
        ),
        (
            "provider",
            list.channels.iter().any(|c| c.provider.is_some()),
        ),
    ] {
        if set {
            fields.push(name);
        }
    }
    let first = list.skipped.first_reason.as_deref().map(clean_text);
    run.response(TestResponse::pass(format!(
        "Read {} streams, {} skipped",
        list.channels.len(),
        list.skipped.count
    )))
    .with_details(&[
        ("Answer", format!("{size} bytes")),
        ("Streams in this config", known.to_string()),
        ("Fields set", fields.join(", ")),
    ])
    .with_first_detail("First skipped", first)
}

// ---- alert.enrich --------------------------------------------------------------------------

/// `alert.enrich`: one sample alert (an input switch of the stream `sample`; the call carries `test: true`) goes
/// to the hook; the answer is checked as an exporter checks it. The summary names the fields
/// the hook set, never a value, and says whether a `suppress` would be honoured. Nothing is
/// sent to any chat or mail.
async fn test_enrich(
    mut run: Run,
    caller: &HookCaller,
    config: &Config,
    endpoint: &HookEndpoint,
) -> HookTestResponse {
    let id = endpoint.id();
    let bound = config
        .monitoring
        .exporters
        .iter()
        .find_map(|e| e.enrich().filter(|b| b.hook == id).map(|b| (e.id(), b)));
    let (exporter, may_suppress) = bound.map_or(("sample", false), |(e, b)| (e, b.may_suppress));
    let mut event = AlertEvent::new(WebhookEvent::InputSwitch, "sample");
    event.input = Some("backup".to_owned());
    event.from = Some("main".to_owned());
    event.reason = Some("A sample alert for a test of the hook".to_owned());
    let request = json!({ "exporter": exporter, "event": event.to_json(None) });
    let answer = caller.call(&request, CallOpts::validate().as_test()).await;
    run.status = status_of(caller, &answer);
    match answer {
        Ok(HookAnswer::Answer(bytes)) => match enrich::parse_answer(&bytes) {
            Ok(e) => {
                let names: Vec<&str> = e.extra.keys().map(String::as_str).collect();
                let suppress = match (e.suppress, may_suppress) {
                    (false, _) => "no",
                    (true, true) => "yes, the alert would be dropped",
                    (true, false) => "asked, ignored because may_suppress is off",
                };
                run.response(TestResponse::pass(format!(
                    "The hook added {} field{}",
                    names.len(),
                    if names.len() == 1 { "" } else { "s" }
                )))
                .with_details(&[
                    ("Fields set", names.join(", ")),
                    ("Suppress", suppress.to_owned()),
                ])
            }
            Err(rule) => run.failed(format!("The hook gave an unusable answer: {rule}")),
        },
        Ok(HookAnswer::NoOpinion) => {
            run.passed("The hook has no opinion: the alert goes out as it is")
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            run.failed(refusal(status, reason.as_deref()))
        }
        Err(f) => run.failed(clean_text(&f.to_string())),
    }
}

// ---- record.done and config.changed ----------------------------------------------------------

/// Marks a sample event as a test, with the `seq` no real event takes.
fn marked(mut event: Value) -> Value {
    if let Value::Object(map) = &mut event {
        map.insert("seq".to_owned(), json!(0));
        map.insert("test".to_owned(), json!(true));
    }
    event
}

/// A made-up finished extent (a path that does not exist, a checksum of nothing).
fn sample_record_event() -> Value {
    marked(crate::hooks::record::extent_event(
        &gammity_dvr::SealedExtent {
            archive: "sample".to_owned(),
            path: "sample/2023-11-14/221320.ts".to_owned(),
            from_ms: 1_700_000_000_000,
            to_ms: 1_700_000_600_000,
            bytes: 1_048_576,
            sha256: "0".repeat(64),
        },
    ))
}

/// A made-up config change: an API change by nobody, at a revision that never existed.
fn sample_changed_event() -> Value {
    marked(crate::hooks::changed::change_event(
        ConfigChangeOrigin::Api,
        None,
        "0000000000000000",
    ))
}

// ---- source.discover -----------------------------------------------------------------------

/// `source.discover`: a request for the source that names the hook (else a sample source), whose
/// answer is parsed and summarised and thrown away: nothing is stored, nothing is proposed.
async fn test_discover(
    mut run: Run,
    caller: &HookCaller,
    config: &Arc<Config>,
    endpoint: &HookEndpoint,
) -> HookTestResponse {
    let id = endpoint.id();
    let source = config.provisioning.sources.iter().find_map(|s| match s {
        ProvisioningSource::Discover(d) => (d.hook == id).then(|| d.clone()),
        ProvisioningSource::Metadata(_) => None,
    });
    let source: DiscoverSource = match source {
        Some(s) => s,
        None => match serde_json::from_value(
            json!({ "id": "sample", "hook": id, "template": "sample" }),
        ) {
            Ok(s) => s,
            Err(_) => return run.failed("The sample source could not be built"),
        },
    };
    // The answer is checked against the candidate's `allowed_hosts`, not the running one's.
    let mut patched = (**config).clone();
    patched.hooks.endpoints.retain(|e| e.id() != id);
    patched.hooks.endpoints.push(endpoint.clone());
    let patched = Arc::new(patched);
    let fields = crate::provisioning::run::request_fields(&patched, &source, None);
    let allowed_hosts = endpoint.allowed_hosts().to_vec();
    let answer = caller.call(&fields, CallOpts::discover().as_test()).await;
    run.status = status_of(caller, &answer);
    let bytes = match answer {
        Ok(HookAnswer::Answer(bytes)) => bytes,
        Ok(HookAnswer::NoOpinion) => {
            return run.passed("The hook keeps its last list (unchanged)");
        }
        Ok(HookAnswer::Refused { status, reason }) => {
            return run.failed(refusal(status, reason.as_deref()));
        }
        Err(f) => return run.failed(clean_text(&f.to_string())),
    };
    let size = bytes.len();
    let parsed =
        tokio::task::spawn_blocking(move || answer::parse(&bytes, &patched, &source)).await;
    let parsed = match parsed {
        Ok(Ok(p)) => p,
        Ok(Err(why)) => return run.failed(format!("The hook gave an unusable answer: {why}")),
        Err(_) => return run.failed("The answer could not be read"),
    };
    let Parsed::Answer(mut list) = parsed else {
        return run.passed("The hook answered \"unchanged\"");
    };
    // The same host screening as a real run: names that allowed_hosts does not list exactly
    // and that resolve to an internal address, or not at all, skip their channel.
    let refused = crate::provisioning::run::screen_report(&mut list, &allowed_hosts).await;
    let mut by_type: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for input in list
        .channels
        .iter()
        .filter_map(|c| c.inputs.as_ref())
        .flatten()
    {
        *by_type.entry(input.kind()).or_default() += 1;
    }
    let inputs = if by_type.is_empty() {
        "none".to_owned()
    } else {
        by_type
            .iter()
            .map(|(kind, n)| format!("{kind} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let first = list.skipped.first_reason.as_deref().map(clean_text);
    let hosts_skipped = (!refused.is_empty()).then(|| hosts_skipped_text(&refused));
    run.response(TestResponse::pass(format!(
        "Read {} channels, {} skipped",
        list.channels.len(),
        list.skipped.count
    )))
    .with_details(&[
        ("Answer", format!("{size} bytes")),
        ("Inputs", inputs),
        (
            "Complete list",
            if list.complete { "yes" } else { "no" }.to_owned(),
        ),
    ])
    .with_first_detail("First skipped", first)
    .with_first_detail("Hosts skipped", hosts_skipped)
}

/// At most this many refused hosts are named in the test summary.
const HOSTS_SKIPPED_SHOWN: usize = 5;

/// `a.example (could not be resolved), b.example (resolves to ...)`, the first
/// [`HOSTS_SKIPPED_SHOWN`] and how many more.
fn hosts_skipped_text(refused: &[(String, crate::provisioning::answer::NameRefusal)]) -> String {
    let mut text = refused
        .iter()
        .take(HOSTS_SKIPPED_SHOWN)
        .map(|(name, why)| format!("{} ({})", clean_text(name), why.text()))
        .collect::<Vec<_>>()
        .join(", ");
    if refused.len() > HOSTS_SKIPPED_SHOWN {
        text.push_str(&format!(
            " and {} more",
            refused.len() - HOSTS_SKIPPED_SHOWN
        ));
    }
    text
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

impl HookTestResponse {
    fn with_details(mut self, facts: &[(&str, String)]) -> Self {
        for (label, value) in facts {
            self.test = self.test.with(label, value.clone());
        }
        self
    }

    fn with_first_detail(mut self, label: &str, value: Option<String>) -> Self {
        self.test = self.test.with_opt(label, value);
        self
    }
}
