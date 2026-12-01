//! Stage derivation (AD-48, task 15.7): every node turns the shared config and its
//! assignment table into the streams it runs itself.
//!
//! ```text
//! stage = derive(file config, assignment table, own id, fenced in)      pure, no I/O
//! effective config = merge(file config, overlay with stage)            gammity_config::effective
//! ```
//!
//! For every placed stream (a stream with `placement`, AD-48):
//!
//! - **ingest** on the node the table gives `ingest:<id>` (and on the old node of a
//!   make-before-break move until the new one is on air): the stream as configured (inputs,
//!   processing, scrambling) with its `ingest` outputs (push outputs by default, see
//!   `outputs[].stage`), and with its `deliver` outputs too when the node is also in a
//!   deliver group: the chain collapses to one local stream without a link hop.
//! - **dvr** on the nodes of the `dvr:<id>#<n>` jobs: the recording (the stream's `dvr`
//!   section). With two or more replicas and no `dvr.sync` of its own each replica repairs
//!   its archive from the others (`sync: { from: [<dvr group>], mode: "repair" }`). Without
//!   `placement.dvr` the stream records where it is ingested.
//! - **deliver** on every member of the deliver groups: the stream's `deliver` outputs.
//! - A node that delivers or records but does not ingest pulls the stream with one `gammity`
//!   input from the ingest group (`stage: "ingest"`). The cluster resolver (task 15.4) finds
//!   the node that runs the stage and follows the assignment generation, so a move of the
//!   ingest job changes nothing in the derived config of the consumers: they switch provider
//!   without a restart.
//! - **transcoders** with `placement` run on the node of `transcode:<id>`, with their
//!   rendition streams (streams without placement with a `transcode` input of them); the
//!   source stream is pulled there when that node does not ingest it. Other members of the
//!   source's deliver groups pull the rendition streams from the transcode group.
//!
//! A placed stream that none of this applies to does not run here (the merge disables
//! every placed stream that is not staged). Streams without `placement` are untouched.
//!
//! **Exclusive jobs** (AD-49) obey the node's fence. Their push outputs are gated
//! ([`GateRule::Job`]): the gate of the output follows the fence and the table at every
//! flush, so the stream itself keeps running while the fence is lapsed (its viewer outputs
//! too) and only what must not be sent twice stops. An exclusive job whose exclusivity is
//! not only in push outputs (a tuner, Simulcrypt) is not derived at all while the node is
//! not fenced in: the stream stops.

use std::collections::{BTreeMap, BTreeSet};

use gammity_config::effective::{is_placed, rendition_of};
use gammity_config::model::{
    Config, DvrSync, DvrSyncFrom, DvrSyncMode, GammityInput, Input, LinkPull, OutputStage, Stream,
    StreamQuality,
};
use gammity_config::{Origin, Stage, StagedStream};

use super::table::{PendingCode, Table};

/// The id of the one input of a stream pulled from another node.
pub const PULL_INPUT: &str = "cluster";

/// How long a pulled stream waits for data before it tries another provider, seconds.
pub const PULL_TIMEOUT_S: u32 = 3;

/// Whether an output may send, as the cluster decides it (task 15.7): the rule behind the
/// [`gammity_core::gate::GateCell`] of a push output of a placed stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateRule {
    /// Always open (a push output moved to the `deliver` stage).
    Open,
    /// Open while this node runs this job by its table and is fenced in.
    Job(String),
    /// Open while this node is fenced in (a multiplex pinned to this node).
    Fenced,
}

/// The input of [`derive`].
#[derive(Debug, Clone, Copy)]
pub struct StageInput<'a> {
    /// The file config (the shared config of the cluster).
    pub file: &'a Config,
    /// This node's id.
    pub own: &'a str,
    /// The newest assignment table this node has.
    pub table: &'a Table,
    /// Whether this node may run its exclusive jobs now (its fence).
    pub fenced_in: bool,
}

/// The result of [`derive`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StageOutput {
    /// What runs here.
    pub stage: Stage,
    /// The gate of every push output of every placed stream, by gate key
    /// (`<stream>/<output>`).
    pub gate_rules: BTreeMap<String, GateRule>,
}

/// Whether the job runs on `own` by the table: its node, or the old node of a
/// make-before-break move.
fn runs_here(table: &Table, job: &str, own: &str) -> bool {
    table
        .entries
        .get(job)
        .is_some_and(|e| e.node == own || e.handover_from.as_deref() == Some(own))
}

/// Whether the exclusivity of `stream`'s ingest goes beyond its push outputs (a tuner,
/// Simulcrypt): such a stream stops while its node is not fenced in.
#[must_use]
pub fn stops_when_fenced(stream: &Stream) -> bool {
    stream.scramble.is_some()
        || stream
            .inputs
            .iter()
            .any(|i| i.enabled() && matches!(i, Input::Dvb(_)))
}

/// Whether the job is exclusive, by the table (else by the config, through `fallback`).
fn exclusive(table: &Table, job: &str, fallback: bool) -> bool {
    table.entries.get(job).map_or(fallback, |e| e.exclusive)
}

/// The members of `groups` in `file`, sorted.
fn members<'c>(file: &'c Config, groups: &[String]) -> BTreeSet<&'c str> {
    file.cluster
        .iter()
        .flat_map(|c| &c.groups)
        .filter(|g| groups.contains(&g.id))
        .flat_map(|g| g.nodes.iter().map(String::as_str))
        .collect()
}

/// The stage of this node (pure).
#[must_use]
pub fn derive(input: StageInput<'_>) -> StageOutput {
    let StageInput {
        file,
        own,
        table,
        fenced_in,
    } = input;
    let mut out = StageOutput::default();
    if file.cluster.is_none() {
        return out;
    }
    // Placed transcoders that run here, and the source streams they need here.
    let mut transcoders_here: BTreeSet<&str> = BTreeSet::new();
    for tc in file.transcoders.iter().filter(|t| t.enabled) {
        if tc.placement.is_none() {
            continue;
        }
        let job = format!("transcode:{}", tc.id);
        let mut here = runs_here(table, &job, own);
        if here && !fenced_in {
            let renditions_stop = file
                .streams
                .iter()
                .filter(|s| s.enabled && rendition_of(file, s) == Some(tc.id.as_str()))
                .any(stops_when_fenced);
            if exclusive(table, &job, false) && renditions_stop {
                here = false;
            }
        }
        if here {
            transcoders_here.insert(&tc.id);
        }
    }
    let sources_here: BTreeSet<&str> = file
        .transcoders
        .iter()
        .filter(|t| transcoders_here.contains(t.id.as_str()))
        .map(|t| t.source.as_str())
        .collect();

    for stream in file.streams.iter().filter(|s| s.enabled) {
        if !is_placed(file, stream) {
            continue;
        }
        for output in stream.outputs.iter().filter(|o| o.enabled() && o.is_push()) {
            let rule = match (output.stage(), rendition_of(file, stream)) {
                (OutputStage::Deliver, _) => GateRule::Open,
                (OutputStage::Ingest, Some(tc)) => GateRule::Job(format!("transcode:{tc}")),
                (OutputStage::Ingest, None) => GateRule::Job(format!("ingest:{}", stream.id)),
            };
            out.gate_rules.insert(
                gammity_core::gate::Gates::key(&stream.id, output.id()),
                rule,
            );
        }
        let staged = match rendition_of(file, stream) {
            Some(tc) => rendition(file, stream, tc, own, transcoders_here.contains(tc)),
            None => placed_stream(
                file,
                stream,
                own,
                table,
                fenced_in,
                sources_here.contains(stream.id.as_str()),
            ),
        };
        if let Some(s) = staged {
            out.stage.streams.push(s);
        }
    }
    out.stage.transcoders = transcoders_here.into_iter().map(str::to_owned).collect();
    // Multiplexes are not placed: one pinned to this node (`cluster.nodes`) sends its push
    // outputs like an exclusive job, only while the node is fenced in.
    for m in file.multiplexes.iter().filter(|m| m.enabled) {
        if !gammity_config::effective::is_pinned_mux(file, m)
            || !m
                .cluster
                .as_ref()
                .is_some_and(|c| c.nodes.iter().any(|n| n == own))
        {
            continue;
        }
        for output in m.outputs.iter().filter(|o| o.enabled() && o.is_push()) {
            out.gate_rules.insert(
                gammity_core::gate::Gates::key(&m.id, output.id()),
                GateRule::Fenced,
            );
        }
    }
    out
}

/// The stream `stream` with `placement` as it runs on `own`, if it runs here.
fn placed_stream(
    file: &Config,
    stream: &Stream,
    own: &str,
    table: &Table,
    fenced_in: bool,
    source_here: bool,
) -> Option<StagedStream> {
    let p = stream.placement.as_ref()?;
    let ingest_job = format!("ingest:{}", stream.id);
    let assigned = runs_here(table, &ingest_job, own);
    let mut ingest_here = assigned;
    if ingest_here && !fenced_in && stops_when_fenced(stream) && exclusive(table, &ingest_job, true)
    {
        ingest_here = false;
    }
    // An exclusive job that waits to come (back) here (`fencing` after a controller change,
    // `stopping` during a drain or a move): a stream whose exclusivity is only in its gated
    // push outputs keeps (or starts) running with its gates closed, so it does not restart
    // when the job is given here and its viewers do not notice the controller change.
    if !ingest_here
        && !stops_when_fenced(stream)
        && table.pending.get(&ingest_job).is_some_and(|p| {
            matches!(p.code, PendingCode::Fencing | PendingCode::Stopping)
                && p.target.as_deref() == Some(own)
        })
    {
        ingest_here = true;
    }
    let dvr_jobs: Vec<String> = table
        .entries
        .keys()
        .filter(|j| {
            j.strip_prefix("dvr:")
                .and_then(|r| r.split_once('#'))
                .is_some_and(|(s, _)| s == stream.id)
        })
        .filter(|j| runs_here(table, j, own))
        .cloned()
        .collect();
    let deliver_here = members(file, &p.deliver).contains(own);
    // Without placement.dvr the stream records where it is ingested.
    let record_here = if p.dvr.is_some() {
        !dvr_jobs.is_empty()
    } else {
        ingest_here
    };
    let mut jobs: Vec<String> = Vec::new();
    let mut s = stream.clone();
    let stage = if ingest_here {
        if assigned {
            jobs.push(ingest_job);
        }
        s.outputs
            .retain(|o| o.stage() == OutputStage::Ingest || deliver_here);
        "ingest"
    } else if deliver_here || !dvr_jobs.is_empty() || source_here {
        pull(&mut s, &p.ingest, "ingest");
        s.outputs
            .retain(|o| deliver_here && o.stage() == OutputStage::Deliver);
        // Recording and transcoding need the stream all the time. Decided from the groups,
        // not the table, so a DVR replica or transcoder that moves to or from this node
        // does not restart the stream.
        let may_record = p
            .dvr
            .as_ref()
            .is_some_and(|d| members(file, std::slice::from_ref(&d.group)).contains(own));
        let may_transcode = file.transcoders.iter().any(|t| {
            t.enabled
                && t.source == stream.id
                && t.placement
                    .as_ref()
                    .is_some_and(|tp| members(file, std::slice::from_ref(&tp.group)).contains(own))
        });
        if may_record || may_transcode || !dvr_jobs.is_empty() || source_here {
            s.on_demand = None;
        }
        if dvr_jobs.is_empty() {
            "deliver"
        } else {
            "dvr"
        }
    } else {
        return None;
    };
    if !record_here {
        s.dvr = None;
    } else if let (Some(d), Some(dvr)) = (&p.dvr, s.dvr.as_mut())
        && d.replicas >= 2
        && dvr.sync.is_none()
    {
        // The replicas keep each other complete: each fills its holes from the archives of
        // the other members of the DVR group (AD-48, the repair sync of task 15.10).
        dvr.sync = Some(DvrSync {
            from: DvrSyncFrom::Upstreams(vec![d.group.clone()]),
            mode: DvrSyncMode::Repair,
        });
    }
    jobs.extend(dvr_jobs);
    jobs.sort();
    let roles: Vec<&str> = [
        (stage == "ingest", "ingest"),
        (record_here, "dvr"),
        (deliver_here, "deliver"),
        (source_here, "transcoder source"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    let providers = if stage == "ingest" {
        Vec::new()
    } else {
        vec![p.ingest.clone()]
    };
    Some(StagedStream {
        stream: s,
        stage: stage.to_owned(),
        jobs,
        origin: Origin::cluster(format!("placement: {}", roles.join(", ")), providers),
    })
}

/// A rendition stream of the placed transcoder `tc` as it runs on `own`, if it runs here.
fn rendition(
    file: &Config,
    stream: &Stream,
    tc: &str,
    own: &str,
    tc_here: bool,
) -> Option<StagedStream> {
    let job = format!("transcode:{tc}");
    if tc_here {
        return Some(StagedStream {
            stream: stream.clone(),
            stage: "transcode".to_owned(),
            jobs: vec![job],
            origin: Origin::cluster(format!("rendition of transcoder \"{tc}\""), Vec::new()),
        });
    }
    let transcoder = file.transcoders.iter().find(|t| t.id == tc)?;
    let group = transcoder.placement.as_ref()?.group.clone();
    let source = file.streams.iter().find(|s| s.id == transcoder.source)?;
    let deliver = source.placement.as_ref().map(|p| &p.deliver)?;
    if !members(file, deliver).contains(own) {
        return None;
    }
    let mut s = stream.clone();
    pull(&mut s, &group, "transcode");
    s.outputs.retain(|o| o.stage() == OutputStage::Deliver);
    Some(StagedStream {
        stream: s,
        stage: "deliver".to_owned(),
        jobs: Vec::new(),
        origin: Origin::cluster(
            format!("rendition of transcoder \"{tc}\": deliver"),
            vec![group],
        ),
    })
}

/// Makes `s` a stream pulled from the nodes of `group` that run it as `stage`: one `gammity`
/// input, no processing of its own (the ingest node did it), no scrambling, no backup, no
/// guide of its own (the link derivation mirrors the upstream's guide), no quality monitor.
fn pull(s: &mut Stream, group: &str, stage: &str) {
    s.inputs = vec![Input::Gammity(GammityInput {
        id: PULL_INPUT.to_owned(),
        enabled: true,
        pnr: None,
        priority: None,
        timeout_s: Some(PULL_TIMEOUT_S),
        from: vec![group.to_owned()],
        stream: None,
        stage: Some(stage.to_owned()),
        transport: LinkPull::Auto,
        latency_ms: None,
        mirror: Default::default(),
        filter: Default::default(),
        url: None,
        peer: None,
        key: None,
        previous_key: None,
        publisher: None,
        allow_plaintext: false,
        ca: None,
    })];
    s.backup = Default::default();
    s.processing = Default::default();
    s.scramble = None;
    s.epg = None;
    s.quality = StreamQuality::default();
}

/// Every output of a staged stream that `derive` keeps, for tests: id and kind.
#[cfg(test)]
fn outputs_of(s: &StagedStream) -> Vec<(&str, &'static str)> {
    s.stream
        .outputs
        .iter()
        .map(|o| (o.id(), o.kind()))
        .collect()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]
#[path = "stage_tests.rs"]
mod tests;
