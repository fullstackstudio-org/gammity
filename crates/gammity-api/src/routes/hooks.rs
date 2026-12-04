//! Hooks (`hooks.endpoints`): `GET /hooks` (the script switch and what each endpoint did since
//! it was built) and the test call behind `POST /hooks/test` (the handler is in
//! [`super::testing`], next to the other "Save & test" routes).
//!
//! Nothing here shows a URL, a header value, a secret or an answer body: the status has
//! counters and short cleaned messages, a test says the host of a resolved address, never the
//! address.

use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{
    Config, EpgSourceType, HookEndpoint, Input, InputResolveHook, RtmpMode, SrtMode,
};
use gammity_core::{ResolveKind, ResolveReason, ResolveRequest};
use gammity_epg::hook_source::{self, HookParseOptions, HookParsed};
use gammity_epg::{Demand, Limits, SourceIdMap};
use serde_json::Value;

use crate::ApiState;
use crate::dto::{
    HookEndpointStatus, HookLastCall, HookLastError, HookScriptsStatus, HookState,
    HookTestResponse, HooksStatus, TestResponse,
};
use crate::hooks::call::clean_text;
use crate::hooks::exec::{SCRIPTS_OFF, Scripts};
use crate::hooks::validate;
use crate::hooks::{CallOpts, HookAnswer, HookCaller, HookFailure, resolve};
use crate::monitoring::rfc3339_utc;
use crate::router::{fail, ok};

/// The API view of the hooks of the running config.
#[must_use]
pub fn status(api: &ApiState) -> HooksStatus {
    let config = api.config().config();
    let at = |ms: u64| rfc3339_utc(UNIX_EPOCH + Duration::from_millis(ms));
    let endpoints = api
        .hooks()
        .snapshot(&config)
        .into_iter()
        .map(|h| HookEndpointStatus {
            bindings: bindings(&config, &h.id),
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

/// What uses hook `id`: `<stream>/<input>` for an input bound to it, `epg:<id>` for an EPG
/// source that takes its guide from it.
fn bindings(config: &Config, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stream in &config.streams {
        for input in &stream.inputs {
            if input.resolve().is_some_and(|r| r.hook == id) {
                out.push(format!("{}/{}", stream.id, input.id()));
            }
        }
    }
    for source in &config.epg.sources {
        if source.kind == EpgSourceType::Hook && source.hook.as_deref() == Some(id) {
            out.push(format!("epg:{}", source.id));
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
    if matches!(def, HookEndpoint::EpgFetch(_)) {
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
            // The engines of these hook points follow in later tasks (round 2).
            HookEndpoint::OutputResolve(_)
            | HookEndpoint::SessionEvents(_)
            | HookEndpoint::SourceDiscover(_) => {
                run.failed("Testing this hook type is not available yet.")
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
