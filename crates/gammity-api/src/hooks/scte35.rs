//! `scte35.decide`: what a stream does with an ad break, asked once per break (R3-4).
//!
//! Serves `streams[].processing.scte35.decide`. The [`Scte35Hub`](crate::scte35::Scte35Hub)
//! hands every new cue of the outgoing TS to one task ([`start`]); for the first cue of a break
//! of a bound stream (a `splice_insert` out, or a `time_signal` that starts a break) it starts
//! a break task:
//!
//! 1. The splice point is the cue's splice PTS measured against the stream clock when the cue
//!    arrived ([`gammity_core::scte35::Scte35Record::clock`]): `starts_in_ms`. An immediate cue
//!    splices as soon as the answer is there.
//! 2. The hook is asked once, and waits at most `timeout_ms` or the time left before the
//!    splice point minus [`MARGIN`], whichever is shorter. No time left, no answer in time, a
//!    failure, a refusal, `{}` or an answer that names no usable input: `pass`.
//! 3. `slate` or `replace` become a timed override of the failover controller
//!    ([`gammity_core::BackupHandle::set_override`]): the stream switches at the splice point
//!    and back at the end of the break: the cue's duration, `duration_s`, the matching return
//!    cue, or `max_break_s`, whichever comes first. The controller ends it early when the
//!    input is unhealthy at the splice point or fails during the break.
//!
//! Repeats of a cue (same event id) never ask again. Each break is a log line with the action
//! and the hook, and the stream events `ad_break_start` and `ad_break_end`. Nothing here runs
//! on the data path: the cues are read from the analyzers' logs, the hook is awaited only in
//! the break task, and the stream task picks the override up from the handle by itself.

use std::collections::HashMap;
use std::time::Duration;

use gammity_config::model::{Config, HookEndpoint, Scte35Decide, Stream};
use gammity_core::scte35::Scte35Record;
use gammity_core::{AnalyzerHandle, BackupHandle, StreamId, TimedOverride};
use gammity_ts::scte35::{Cue, PTS_MASK, SpliceCommand};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{CallOpts, HookAnswer, now_ms};
use crate::ApiState;
use crate::dto::{Scte35CueInfo, StreamEventInfo};
use crate::scte35::SeenCue;

/// The answer must be there this long before the splice point.
pub const MARGIN: Duration = Duration::from_millis(500);
/// A break-start cue with the event id of a break decided less than this long ago (or still
/// running) is a repeat.
pub const REPEAT_WINDOW: Duration = Duration::from_secs(10);
/// How often a running break looks for its return cue and at the controller.
const POLL: Duration = Duration::from_millis(100);
/// A break whose override the stream has not ended this long after its end is ended here (the
/// stream stopped, for example).
const END_GRACE: Duration = Duration::from_secs(2);
/// A splice point further ahead than this is taken for a broken clock.
const MAX_AHEAD_MS: i64 = 3_600_000;
/// Longest `duration_s` accepted in an answer.
const MAX_ANSWER_DURATION_S: f64 = 86_400.0;

/// What the hook decided for a break.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Nothing: the stream stays on its input.
    Pass,
    /// Switch to the binding's `slate` input.
    Slate {
        /// The slate input id.
        input: String,
        /// The answer's `duration_s`, if any.
        duration: Option<Duration>,
    },
    /// Switch to another input of the stream.
    Replace {
        /// The input id.
        input: String,
        /// The answer's `duration_s`, if any.
        duration: Option<Duration>,
    },
}

impl Action {
    /// `pass`, `slate` or `replace`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Slate { .. } => "slate",
            Self::Replace { .. } => "replace",
        }
    }

    fn input(&self) -> Option<&str> {
        match self {
            Self::Pass => None,
            Self::Slate { input, .. } | Self::Replace { input, .. } => Some(input),
        }
    }

    fn duration(&self) -> Option<Duration> {
        match self {
            Self::Pass => None,
            Self::Slate { duration, .. } | Self::Replace { duration, .. } => *duration,
        }
    }
}

/// Reads an answer of the hook. `slate` is the binding's slate input, `inputs` the ids of the
/// stream's inputs.
///
/// # Errors
///
/// Why the answer cannot be used (the break then passes).
pub fn parse_answer(
    bytes: &[u8],
    slate: Option<&str>,
    inputs: &[String],
) -> Result<Action, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not a JSON object".to_owned())?;
    let Some(obj) = value.as_object() else {
        return Err("the answer is not a JSON object".to_owned());
    };
    let duration = match obj.get("duration_s") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_f64() {
            Some(d) if d.is_finite() && d > 0.0 && d <= MAX_ANSWER_DURATION_S => {
                Some(Duration::from_secs_f64(d))
            }
            _ => return Err("duration_s must be a number of seconds above 0".to_owned()),
        },
    };
    match obj.get("action").and_then(Value::as_str) {
        None | Some("pass") => Ok(Action::Pass),
        Some("slate") => {
            let Some(input) = slate else {
                return Err("slate: the binding names no slate input".to_owned());
            };
            if !inputs.iter().any(|i| i == input) {
                return Err(format!("slate: the stream has no input `{input}`"));
            }
            Ok(Action::Slate {
                input: input.to_owned(),
                duration,
            })
        }
        Some("replace") => {
            let Some(input) = obj.get("input").and_then(Value::as_str) else {
                return Err("replace: the answer names no input".to_owned());
            };
            if !inputs.iter().any(|i| i == input) {
                return Err(format!(
                    "replace: `{}` is not an input of the stream",
                    crate::hooks::call::clean_text(input)
                ));
            }
            Ok(Action::Replace {
                input: input.to_owned(),
                duration,
            })
        }
        Some(other) => Err(format!(
            "unknown action `{}`",
            crate::hooks::call::clean_text(other)
        )),
    }
}

/// How far `pts` lies ahead of `clock` on the 33-bit 90 kHz clock, in milliseconds (negative:
/// behind).
#[must_use]
pub fn ahead_ms(pts: u64, clock: u64) -> i64 {
    let d = pts.wrapping_sub(clock) & PTS_MASK;
    // Half the range ahead, half behind.
    let signed = if d > PTS_MASK / 2 {
        d.cast_signed() - (PTS_MASK + 1).cast_signed()
    } else {
        d.cast_signed()
    };
    signed / 90
}

/// When a cue takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpliceAt {
    /// At once.
    Immediate,
    /// At this Unix time, milliseconds.
    Wall(u64),
    /// Not known: the stream clock was not known, or does not fit the cue.
    Unknown,
}

/// When `record` takes effect.
#[must_use]
pub fn splice_at(record: &Scte35Record) -> SpliceAt {
    let Some(pts) = record.section.splice_pts() else {
        return SpliceAt::Immediate;
    };
    let Some(clock) = record.clock else {
        return SpliceAt::Unknown;
    };
    let ahead = ahead_ms(pts, clock);
    if ahead > MAX_AHEAD_MS {
        return SpliceAt::Unknown;
    }
    SpliceAt::Wall(record.at_ms.saturating_add_signed(ahead))
}

/// How long the hook may take for a splice point `left_ms` away (`None`: immediate), with
/// `timeout` the endpoint's `timeout_ms`. `None`: no time to ask.
#[must_use]
pub fn wait_for(timeout: Duration, left_ms: Option<i64>) -> Option<Duration> {
    let Some(left) = left_ms else {
        return Some(timeout);
    };
    let margin = i64::try_from(MARGIN.as_millis()).unwrap_or(i64::MAX);
    let room = left.saturating_sub(margin);
    if room <= 0 {
        return None;
    }
    Some(timeout.min(Duration::from_millis(room.unsigned_abs())))
}

/// The length of a break: the cue's planned duration, the answer's `duration_s` and
/// `max_break_s`, whichever is shortest.
#[must_use]
pub fn break_len(cue: Option<Duration>, answer: Option<Duration>, max_break_s: u32) -> Duration {
    let mut len = Duration::from_secs(u64::from(max_break_s.max(1)));
    for d in [cue, answer].into_iter().flatten() {
        len = len.min(d);
    }
    len
}

/// The event a cue belongs to, for repeats and the return cue: its event id, else its splice
/// PTS, else its sequence number.
fn event_key(record: &Scte35Record) -> String {
    match (record.section.event_id(), record.section.splice_pts()) {
        (Some(id), _) => format!("e{id}"),
        (None, Some(pts)) => format!("p{pts}"),
        (None, None) => format!("s{}", record.seq),
    }
}

/// What a cue means for a running break of event `event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndCue {
    /// The return cue: the break ends at this splice point.
    Return(SpliceAt),
    /// The break was cancelled.
    Cancel,
}

fn end_cue(record: &Scte35Record, event: Option<u32>) -> Option<EndCue> {
    let s = &record.section;
    let same = |id: u32| event.is_none_or(|e| e == id);
    match s.command() {
        Some(SpliceCommand::Insert(i)) if i.cancel => same(i.event_id).then_some(EndCue::Cancel),
        Some(SpliceCommand::TimeSignal(_))
            if s.segmentations().any(|d| d.cancel && same(d.event_id)) =>
        {
            Some(EndCue::Cancel)
        }
        _ => match s.cue() {
            Some(Cue::In) if s.event_id().is_none_or(same) => {
                Some(EndCue::Return(splice_at(record)))
            }
            _ => None,
        },
    }
}

/// The configured stream that a cue seen on the runtime stream `id` belongs to, in the file
/// config: `id` itself for a plain stream. A stream transcoded inline runs as parts
/// ([`gammity_config::inline`]): its inputs, its switching and the analyzer that sees the cues
/// of the input are those of `<stream>~source`, so a cue there belongs to the stream; a cue on
/// a rendition (when the encoder passes cues through) belongs to no one, so a break is asked
/// about once, with the id the operator configured.
fn owner_of<'a>(config: &Config, id: &'a str) -> Option<&'a str> {
    let inline = |owner: &str| {
        config
            .stream(owner)
            .and_then(|s| s.transcode.as_ref())
            .is_some_and(|t| t.enabled)
    };
    match gammity_config::inline::split_part(id) {
        Some((owner, gammity_config::inline::SOURCE)) => inline(owner).then_some(owner),
        Some(_) => None,
        None => (!inline(id)).then_some(id),
    }
}

/// The binding of `stream` in `config`, with the stream.
fn binding<'a>(config: &'a Config, stream: &str) -> Option<(&'a Stream, &'a Scte35Decide)> {
    let s = config.stream(stream)?;
    let decide = s.processing.scte35.as_ref()?.decide.as_ref()?;
    Some((s, decide))
}

fn instant_at(wall_ms: u64) -> Instant {
    let now = now_ms();
    Instant::now() + Duration::from_millis(wall_ms.saturating_sub(now))
}

/// A break task and what the repeat rule needs of it.
struct Running {
    key: String,
    decided: Instant,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

/// Starts the cue task (until `cancel`).
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let api = state.clone();
    let mut cues = api.scte35().subscribe_cues();
    tokio::spawn(async move {
        // Per stream: the latest break (running or recently decided).
        let mut breaks: HashMap<String, Running> = HashMap::new();
        let mut logged = SeenKeys::default();
        loop {
            let seen = tokio::select! {
                () = cancel.cancelled() => break,
                cue = cues.recv() => match cue {
                    Ok(seen) => seen,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(target: "gammity_api::hooks", missed = n, "scte35.decide: cues were missed; their breaks pass");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            on_cue(&api, &cancel, &mut breaks, &mut logged, seen);
        }
        for (_, b) in breaks {
            b.cancel.cancel();
        }
    });
}

fn on_cue(
    api: &ApiState,
    cancel: &CancellationToken,
    breaks: &mut HashMap<String, Running>,
    logged: &mut SeenKeys,
    seen: SeenCue,
) {
    if !matches!(seen.record.section.cue(), Some(Cue::Out { .. })) {
        return;
    }
    // Forget breaks that ended and can no longer be repeated (streams come and go).
    breaks.retain(|_, b| !b.task.is_finished() || b.decided.elapsed() < REPEAT_WINDOW);
    let config = api.config().config();
    // The runtime stream the cue was seen on, and the configured stream it belongs to.
    let part = seen.stream.clone();
    let Some(stream) = owner_of(&config, &part).map(str::to_owned) else {
        return;
    };
    if binding(&config, &stream).is_none() {
        return;
    }
    let key = event_key(&seen.record);
    if let Some(prev) = breaks.get(&stream)
        && prev.key == key
        && (!prev.task.is_finished() || prev.decided.elapsed() < REPEAT_WINDOW)
    {
        return;
    }
    let Some(rt) = api.runtime().get(&StreamId::new(&part)) else {
        return;
    };
    if let Some(prev) = breaks.remove(&stream) {
        // A new break replaces the one before (normally ended already).
        prev.cancel.cancel();
    }
    let first = logged.first_time(&stream, &key);
    let token = cancel.child_token();
    let ctx = BreakCtx {
        api: api.clone(),
        stream,
        part,
        backup: rt.backup.clone(),
        seen,
        first,
        cancel: token.clone(),
    };
    breaks.insert(
        ctx.stream.clone(),
        Running {
            key,
            decided: Instant::now(),
            cancel: token,
            task: tokio::spawn(run_break(ctx)),
        },
    );
}

struct BreakCtx {
    api: ApiState,
    /// The configured stream: the binding, the request, the logs and the events.
    stream: String,
    /// The runtime stream that carries the inputs and saw the cue: `stream`, or
    /// `<stream>~source` for a stream transcoded inline.
    part: String,
    backup: BackupHandle,
    seen: SeenCue,
    /// Whether this cue (stream and event) was not handled before: only a first sighting is
    /// logged at INFO, a repeat of the same cue (cues repeat in the stream) at DEBUG.
    first: bool,
    cancel: CancellationToken,
}

/// Logs at INFO for a first sighting of a cue and at DEBUG for a repeat of it.
macro_rules! log_cue {
    ($first:expr, $($arg:tt)+) => {
        if $first {
            tracing::info!($($arg)+);
        } else {
            tracing::debug!($($arg)+);
        }
    };
}

/// How many (stream, cue) pairs are remembered for the log level; the oldest are forgotten.
const SEEN_KEYS_CAP: usize = 512;

/// Bounded memory of the cues handled, so a cue that repeats is logged once at INFO.
#[derive(Default)]
struct SeenKeys {
    set: std::collections::HashSet<String>,
    order: std::collections::VecDeque<String>,
}

impl SeenKeys {
    /// True the first time `key` of `stream` is offered (while it is remembered).
    fn first_time(&mut self, stream: &str, key: &str) -> bool {
        let k = format!("{stream}\u{1f}{key}");
        if self.set.contains(&k) {
            return false;
        }
        if self.order.len() >= SEEN_KEYS_CAP
            && let Some(old) = self.order.pop_front()
        {
            self.set.remove(&old);
        }
        self.set.insert(k.clone());
        self.order.push_back(k);
        true
    }
}

/// What the hook was asked and said.
struct Decision {
    hook: String,
    action: Action,
    /// Why the break passes, when the hook did not say so itself.
    why: Option<String>,
}

/// The request body of `scte35.decide` (the common fields are added by the caller).
#[must_use]
pub fn request_fields(
    stream: &str,
    params: &std::collections::BTreeMap<String, String>,
    cue: &Scte35CueInfo,
    starts_in_ms: u64,
    inputs: &[String],
) -> Value {
    let mut map = Map::new();
    map.insert("stream".into(), json!(stream));
    map.insert("params".into(), json!(params));
    map.insert(
        "cue".into(),
        serde_json::to_value(cue).unwrap_or(Value::Null),
    );
    map.insert("starts_in_ms".into(), json!(starts_in_ms));
    map.insert("inputs".into(), json!(inputs));
    Value::Object(map)
}

/// Asks the hook of the binding of `ctx.stream` (once), within `wait`.
async fn decide(ctx: &BreakCtx, splice: SpliceAt) -> Decision {
    let config = ctx.api.config().config();
    let Some((stream, bind)) = binding(&config, &ctx.stream) else {
        return Decision {
            hook: String::new(),
            action: Action::Pass,
            why: Some("the binding was removed".into()),
        };
    };
    let hook = bind.hook.clone();
    let pass = |why: String| Decision {
        hook: hook.clone(),
        action: Action::Pass,
        why: Some(why),
    };
    let Some(caller) = ctx.api.hooks().get(&config, &hook) else {
        return pass(format!("hook `{hook}` is not defined"));
    };
    let HookEndpoint::Scte35Decide(def) = caller.def() else {
        return pass(format!("hook `{hook}` is not a scte35_decide hook"));
    };
    if !def.enabled {
        return pass("the hook is disabled".into());
    }
    let left_ms = match splice {
        SpliceAt::Immediate => None,
        SpliceAt::Wall(at) => {
            Some(i64::try_from(at).unwrap_or(i64::MAX) - i64::try_from(now_ms()).unwrap_or(0))
        }
        SpliceAt::Unknown => return pass("the splice point is unknown (no stream clock)".into()),
    };
    let timeout = Duration::from_millis(u64::from(def.timeout_ms.max(1)));
    let Some(wait) = wait_for(timeout, left_ms) else {
        return pass("too late: the splice point is too close".into());
    };
    let inputs: Vec<String> = stream.inputs.iter().map(|i| i.id().to_owned()).collect();
    let fields = request_fields(
        &ctx.stream,
        &bind.params,
        &ctx.seen.info,
        left_ms.map_or(0, |l| l.max(0).unsigned_abs()),
        &inputs,
    );
    let answer = tokio::select! {
        () = ctx.cancel.cancelled() => return pass("replaced by a later break".into()),
        a = tokio::time::timeout(wait, caller.call(&fields, CallOpts::validate())) => a,
    };
    let action = match answer {
        Err(_) => return pass("no answer before the splice point".into()),
        Ok(Err(f)) => return pass(format!("the hook failed: {f}")),
        Ok(Ok(HookAnswer::NoOpinion)) => Action::Pass,
        Ok(Ok(HookAnswer::Refused { status, .. })) => {
            return pass(format!("the hook refused ({status})"));
        }
        Ok(Ok(HookAnswer::Answer(bytes))) => {
            match parse_answer(&bytes, bind.slate.as_deref(), &inputs) {
                Ok(a) => a,
                Err(rule) => {
                    tracing::warn!(target: "gammity_api::hooks", hook = %hook, stream = %ctx.stream, "hook answer refused: {rule}");
                    return pass(format!("unusable answer: {rule}"));
                }
            }
        }
    };
    if let Some(l) = left_ms
        && let SpliceAt::Wall(at) = splice
        && l > 0
        && now_ms() > at
    {
        return pass("the answer came after the splice point".into());
    }
    Decision {
        hook,
        action,
        why: None,
    }
}

fn cue_duration(record: &Scte35Record) -> Option<Duration> {
    match record.section.cue() {
        Some(Cue::Out { duration: Some(d) }) => Some(Duration::from_millis(d / 90)),
        _ => None,
    }
}

/// Reads the cues an analyzer recorded after `seq` (all of them when the analyzer was
/// rebuilt) and returns what ends the break of `event`.
fn scan(analyzer: &AnalyzerHandle, seq: &mut u64, event: Option<u32>) -> Option<EndCue> {
    let last = analyzer.scte35_last_seq();
    if last == *seq {
        return None;
    }
    let from = if last < *seq { 0 } else { *seq };
    *seq = last;
    analyzer
        .scte35_after(from)
        .iter()
        .find_map(|r| end_cue(r, event))
}

/// One break: decide, apply, follow to the end. Ends early (without events) on shutdown.
async fn run_break(ctx: BreakCtx) {
    let record = &ctx.seen.record;
    let splice = splice_at(record);
    let event = record.section.event_id();
    let net_input = ctx.backup.status().on_air.clone();
    // Where the return cue can come from: the outgoing TS (while the stream passes) and the
    // input that was on air (while the override is).
    let mut out_seq = record.seq;
    let mut in_seq = input_analyzer(&ctx, net_input.as_deref()).map_or(0, |a| a.scte35_last_seq());

    let decision = decide(&ctx, splice).await;
    let max_break_s =
        binding(&ctx.api.config().config(), &ctx.stream).map_or(600, |(_, b)| b.max_break_s);
    let starts = match splice {
        SpliceAt::Wall(at) => instant_at(at),
        _ => Instant::now(),
    };
    let len = break_len(
        cue_duration(record),
        decision.action.duration(),
        max_break_s,
    );
    let mut until = starts + len;
    let source = format!("ad break (hook {})", decision.hook);
    let summary = &ctx.seen.info.summary;
    match (&decision.action, &decision.why) {
        (Action::Pass, Some(why)) => {
            log_cue!(ctx.first, target: "gammity_api::hooks", stream = %ctx.stream, hook = %decision.hook, action = "pass", "ad break passes ({why}): {summary}");
        }
        (action, _) => {
            log_cue!(
                ctx.first,
                target: "gammity_api::hooks",
                stream = %ctx.stream,
                hook = %decision.hook,
                action = action.name(),
                input = action.input().unwrap_or(""),
                starts_in_ms = u64::try_from(starts.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(u64::MAX),
                length_s = len.as_secs_f64(),
                "ad break: {}: {summary}",
                action.name()
            );
        }
    }
    if ctx.cancel.is_cancelled() {
        return;
    }
    let mut ours = decision.action.input().map(|input| TimedOverride {
        source: source.clone(),
        input: input.to_owned(),
        from: starts,
        until,
    });
    if let Some(o) = &ours {
        ctx.backup.set_override(o.clone());
    }
    let reason_of = |what: &str| match decision.action.input() {
        Some(input) => format!(
            "{} to {input} (hook {}): {what}",
            decision.action.name(),
            decision.hook
        ),
        None => format!("pass (hook {}): {what}", decision.hook),
    };
    let mut started = false;
    let end_reason: String = loop {
        tokio::select! {
            () = ctx.cancel.cancelled() => {
                if let Some(o) = &ours && ctx.backup.timed_override().as_ref() == Some(o) {
                    ctx.backup.clear_override();
                }
                if ctx.api.config().config().stream(&ctx.stream).is_none() || !started {
                    return;
                }
                break "replaced by a later break".into();
            }
            () = tokio::time::sleep(POLL) => {}
        }
        let now = Instant::now();
        // The return cue, or a cancellation.
        let mut found = ctx
            .api
            .runtime()
            .get(&StreamId::new(&ctx.part))
            .and_then(|rt| scan(&rt.output_analyzer, &mut out_seq, event));
        if found.is_none()
            && let Some(a) = input_analyzer(&ctx, net_input.as_deref())
        {
            found = scan(&a, &mut in_seq, event);
        }
        let mut ended_by_cue = None;
        match found {
            Some(EndCue::Cancel) => ended_by_cue = Some("cancelled by the cue"),
            Some(EndCue::Return(at)) => {
                let back = match at {
                    SpliceAt::Wall(w) => instant_at(w),
                    _ => now,
                };
                if back <= now.max(starts) {
                    ended_by_cue = Some("return cue");
                } else if back < until {
                    until = back;
                    if let Some(o) = &mut ours
                        && ctx.backup.timed_override().as_ref() == Some(o)
                    {
                        o.until = back;
                        ctx.backup.set_override(o.clone());
                    }
                }
            }
            None => {}
        }
        if let Some(why) = ended_by_cue {
            if let Some(o) = &ours
                && ctx.backup.timed_override().as_ref() == Some(o)
            {
                ctx.backup.clear_override();
            }
            if !started {
                log_cue!(ctx.first, target: "gammity_api::hooks", stream = %ctx.stream, hook = %decision.hook, "ad break ended before it started ({why})");
                return;
            }
            break why.into();
        }
        if !started && now >= starts {
            started = true;
            publish(
                &ctx,
                "ad_break_start",
                decision.action.input(),
                net_input.as_deref(),
                reason_of(summary),
            );
        }
        if let Some(o) = &ours {
            if ctx.backup.timed_override().as_ref() != Some(o) {
                // The stream ended it (on time, or its input failed) or something replaced it.
                if !started {
                    publish(
                        &ctx,
                        "ad_break_start",
                        decision.action.input(),
                        net_input.as_deref(),
                        reason_of(summary),
                    );
                }
                break if now + POLL >= until {
                    "end of the break".into()
                } else {
                    "ended early: the input is unavailable or the override was replaced".into()
                };
            }
            if now >= until + END_GRACE {
                ctx.backup.clear_override();
                break "end of the break".into();
            }
        } else if now >= until {
            break "end of the break".into();
        }
    };
    log_cue!(ctx.first, target: "gammity_api::hooks", stream = %ctx.stream, hook = %decision.hook, action = decision.action.name(), "ad break ended: {end_reason}");
    publish(
        &ctx,
        "ad_break_end",
        net_input.as_deref(),
        decision.action.input(),
        reason_of(&end_reason),
    );
}

fn input_analyzer(ctx: &BreakCtx, input: Option<&str>) -> Option<AnalyzerHandle> {
    let input = input?;
    let rt = ctx.api.runtime().get(&StreamId::new(&ctx.part))?;
    rt.inputs.iter().find(|i| i.id == input)?.analyzer.clone()
}

fn publish(ctx: &BreakCtx, kind: &str, input: Option<&str>, from: Option<&str>, reason: String) {
    ctx.api.scte35().publish(StreamEventInfo {
        stream: ctx.stream.clone(),
        part: (ctx.part != ctx.stream).then(|| gammity_config::inline::SOURCE.to_owned()),
        kind: kind.to_owned(),
        input: input.map(str::to_owned),
        from: from.map(str::to_owned),
        reason,
        at_ms: now_ms(),
        scte35: Some(Box::new((*ctx.seen.info).clone())),
        switch: None,
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_cue_of_an_inline_transcoded_stream_belongs_to_the_stream() {
        let config: Config = serde_json::from_value(json!({
            "version": 1,
            "streams": [
                { "id": "plain", "inputs": [], "outputs": [] },
                { "id": "tv", "inputs": [], "outputs": [],
                  "transcode": { "profile": "ladder" } },
                { "id": "off", "inputs": [], "outputs": [],
                  "transcode": { "enabled": false, "profile": "ladder" } }
            ]
        }))
        .unwrap();
        assert_eq!(owner_of(&config, "plain"), Some("plain"));
        // The part in front of the transcoder carries the inputs: its cues are the stream's.
        assert_eq!(owner_of(&config, "tv~source"), Some("tv"));
        // The renditions are not asked about: the same break comes through `tv~source`.
        assert_eq!(owner_of(&config, "tv"), None);
        assert_eq!(owner_of(&config, "tv~sd"), None);
        // A disabled transcode section is a plain stream.
        assert_eq!(owner_of(&config, "off"), Some("off"));
        assert_eq!(owner_of(&config, "off~source"), None);
    }

    fn inputs() -> Vec<String> {
        vec!["main".into(), "slate".into(), "ads-1".into()]
    }

    #[test]
    fn answers_are_read_strictly() {
        let i = inputs();
        assert_eq!(
            parse_answer(br#"{"action":"pass"}"#, None, &i),
            Ok(Action::Pass)
        );
        assert_eq!(
            parse_answer(br#"{"action":"slate"}"#, Some("slate"), &i),
            Ok(Action::Slate {
                input: "slate".into(),
                duration: None
            })
        );
        assert_eq!(
            parse_answer(
                br#"{"action":"replace","input":"ads-1","duration_s":30}"#,
                None,
                &i
            ),
            Ok(Action::Replace {
                input: "ads-1".into(),
                duration: Some(Duration::from_secs(30))
            })
        );
        for bad in [
            &br#"{"action":"slate"}"#[..],
            br#"{"action":"replace"}"#,
            br#"{"action":"replace","input":"other"}"#,
            br#"{"action":"replace","input":"ads-1","duration_s":-1}"#,
            br#"{"action":"replace","input":"ads-1","duration_s":"30"}"#,
            br#"{"action":"skip"}"#,
            br#"[1]"#,
        ] {
            assert!(
                parse_answer(bad, None, &i).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        // A slate that is not an input of the stream (config changed under the break).
        assert!(parse_answer(br#"{"action":"slate"}"#, Some("gone"), &i).is_err());
    }

    #[test]
    fn a_repeated_cue_is_new_only_once_and_the_memory_is_bounded() {
        let mut seen = SeenKeys::default();
        assert!(seen.first_time("a", "e7"));
        assert!(!seen.first_time("a", "e7"));
        // The same event of another stream is another cue.
        assert!(seen.first_time("b", "e7"));
        for n in 0..(SEEN_KEYS_CAP * 2) {
            seen.first_time("a", &format!("p{n}"));
        }
        assert!(seen.set.len() <= SEEN_KEYS_CAP);
        assert_eq!(seen.set.len(), seen.order.len());
    }

    #[test]
    fn the_clock_wraps_at_33_bits() {
        assert_eq!(ahead_ms(180_000, 90_000), 1000);
        assert_eq!(ahead_ms(90_000, 180_000), -1000);
        assert_eq!(ahead_ms(45_000, PTS_MASK - 44_999), 1000);
        assert_eq!(ahead_ms(PTS_MASK - 44_999, 45_000), -1000);
    }

    #[test]
    fn the_wait_ends_half_a_second_before_the_splice_point() {
        let t = Duration::from_millis(1000);
        assert_eq!(wait_for(t, None), Some(t));
        assert_eq!(wait_for(t, Some(5000)), Some(t));
        assert_eq!(wait_for(t, Some(1200)), Some(Duration::from_millis(700)));
        assert_eq!(wait_for(t, Some(500)), None);
        assert_eq!(wait_for(t, Some(-100)), None);
    }

    #[test]
    fn a_break_takes_the_shortest_length() {
        let s = Duration::from_secs;
        assert_eq!(break_len(None, None, 600), s(600));
        assert_eq!(break_len(Some(s(30)), None, 600), s(30));
        assert_eq!(break_len(Some(s(30)), Some(s(20)), 600), s(20));
        assert_eq!(break_len(Some(s(30)), Some(s(40)), 10), s(10));
    }

    fn record(raw_section: Vec<u8>, at_ms: u64, clock: Option<u64>) -> Scte35Record {
        let section = gammity_ts::scte35::SpliceInfoSection::parse(&raw_section).unwrap();
        Scte35Record {
            seq: 1,
            at_ms,
            pid: 500,
            section,
            raw: raw_section,
            clock,
        }
    }

    fn encode(kind: gammity_core::scte35::CueType, at: Option<u64>, event_id: u32) -> Vec<u8> {
        let req = gammity_core::scte35::CueRequest {
            kind,
            duration_90k: (kind == gammity_core::scte35::CueType::Out).then_some(30 * 90_000),
            event_id: Some(event_id),
            at: gammity_core::scte35::CueAt::Now,
            command: gammity_core::scte35::CueCommand::SpliceInsert,
        };
        gammity_core::scte35::encode_cue(&req, event_id, at)
            .unwrap()
            .0
            .to_bytes()
            .unwrap()
    }

    #[test]
    fn splice_points_are_measured_against_the_stream_clock() {
        use gammity_core::scte35::CueType;
        let out = record(
            encode(CueType::Out, Some(900_000), 7),
            10_000,
            Some(630_000),
        );
        assert_eq!(splice_at(&out), SpliceAt::Wall(13_000));
        assert_eq!(cue_duration(&out), Some(Duration::from_secs(30)));
        let unknown = record(encode(CueType::Out, Some(900_000), 7), 10_000, None);
        assert_eq!(splice_at(&unknown), SpliceAt::Unknown);
        let now = record(encode(CueType::Out, None, 7), 10_000, Some(1));
        assert_eq!(splice_at(&now), SpliceAt::Immediate);
        let back = record(encode(CueType::In, Some(990_000), 7), 10_000, Some(900_000));
        assert_eq!(
            end_cue(&back, Some(7)),
            Some(EndCue::Return(SpliceAt::Wall(11_000)))
        );
        assert_eq!(end_cue(&back, Some(8)), None);
        assert_eq!(end_cue(&out, Some(7)), None);
        assert_eq!(event_key(&out), "e7");
    }
}
