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
//!   its archive from the others (`sync: { from: [<dvr group>], mode: "repair" }`), unless
//!   the node's DVR policy says `storage_sync: false`. Without `placement.dvr` the stream
//!   records where it is ingested. The node's DVR policy (AD-N11) is applied on top by the
//!   merge.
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
//! - **multiplexes** with `placement` run on the node of `mux:<id>`, as configured (one that
//!   `cluster.nodes` names to one node is not placed: the merge runs it on that node). The streams of their services are pulled there when
//!   they do not run there anyway: a placed stream from its ingest group (`stage: "ingest"`),
//!   a rendition stream from its transcode group (`stage: "transcode"`), a stream without
//!   placement that `cluster.nodes` keeps on other nodes from those nodes (`stage: "any"`).
//!   Such a pulled source has none of its own outputs (unless the node also delivers it), no
//!   archive, and is pulled all the time, also when it is an on-demand stream. A deliver node
//!   that may run a multiplex of the stream (it is in the multiplex's group) pulls it all the
//!   time too, decided from the group, so a multiplex moving to or from it does not restart it.
//!
//! - **inline transcoding** (AD-75): the file config is lowered first
//!   ([`super::jobs::lowered`]), so a stream with `transcode` and `placement` is the placed
//!   source part `<id>~source` (ingest; its own outputs are only those bound to
//!   `rendition: "source"`), the transcoder `<id>~transcode` (its `transcode.placement`, else
//!   the ingest group) and the rendition streams, which run like the rendition streams of a
//!   standalone transcoder. A deliver node pulls the renditions from the transcode group and
//!   the source part only for an output bound to the source. The archive of the stream
//!   (`transcode.record: "output"`, the default) is the primary rendition's: recorded on the
//!   nodes of the `dvr:<id>~source#<n>` jobs (pulled from the transcode group), or where the
//!   stream is transcoded without `placement.dvr`, never on a node that only delivers.
//!
//! A placed stream that none of this applies to does not run here (the merge disables
//! every placed stream that is not staged). Streams without `placement` are untouched,
//! except one that a multiplex here needs as a source.
//!
//! **Exclusive jobs** (AD-49) obey the node's fence. Their push outputs are gated
//! ([`GateRule::Job`]): the gate of the output follows the fence and the table at every
//! flush, so the stream itself keeps running while the fence is lapsed (its viewer outputs
//! too) and only what must not be sent twice stops. An exclusive job whose exclusivity is
//! not only in push outputs (a tuner, Simulcrypt) is not derived at all while the node is
//! not fenced in: the stream stops. A multiplex job follows the same rules: its push outputs
//! are gated (gate key `mux:<id>/<output>`), and one with a Simulcrypt-scrambled service is
//! not derived while the node is not fenced in.

use std::collections::{BTreeMap, BTreeSet};

use gammity_config::effective::{is_mux_placed, is_placed, rendition_of};
use gammity_config::inline;
use gammity_config::model::{
    Config, DvrSync, DvrSyncFrom, DvrSyncMode, GammityInput, Input, LinkPull, OutputStage, Stream,
    StreamQuality,
};
use gammity_config::{Origin, Stage, StagedMux, StagedStream};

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
    let lowered = super::jobs::lowered(file);
    let file: &Config = &lowered;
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
    let mux_sources = muxes(file, own, table, fenced_in, &mut out);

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
        let mux_source = mux_sources.contains(stream.id.as_str());
        let staged = match rendition_of(file, stream) {
            Some(tc) if inline_primary(stream, tc) => inline_rendition(
                file,
                stream,
                tc,
                own,
                table,
                transcoders_here.contains(tc),
                mux_source,
            ),
            Some(tc) => rendition(
                file,
                stream,
                tc,
                own,
                transcoders_here.contains(tc),
                mux_source,
            ),
            None => placed_stream(
                file,
                stream,
                own,
                table,
                fenced_in,
                Sources {
                    transcoder: sources_here.contains(stream.id.as_str()),
                    mux: mux_source,
                },
            ),
        };
        if let Some(s) = staged {
            out.stage.streams.push(s);
        }
    }
    // Sources of the multiplexes here that are not placed but kept on other nodes by their
    // `cluster.nodes`: pulled from those nodes.
    for stream in file.streams.iter().filter(|s| s.enabled) {
        if is_placed(file, stream) || !mux_sources.contains(stream.id.as_str()) {
            continue;
        }
        let Some(nodes) = stream
            .cluster
            .as_ref()
            .map(|c| &c.nodes)
            .filter(|n| !n.is_empty() && !n.iter().any(|n| n == own))
        else {
            continue;
        };
        let mut s = stream.clone();
        pull_from(&mut s, nodes, "any");
        s.outputs.clear();
        // The archive is recorded where the stream runs, not where a multiplex reads it.
        s.dvr = None;
        s.on_demand = None;
        out.stage.streams.push(StagedStream {
            stream: s,
            stage: "deliver".to_owned(),
            jobs: Vec::new(),
            origin: Origin::cluster("multiplex source".to_owned(), nodes.clone()),
        });
    }
    out.stage.transcoders = transcoders_here.into_iter().map(str::to_owned).collect();
    out
}

/// The multiplexes placed by the cluster that run on `own` (into `out`, with the gate rule
/// of every push output of every placed multiplex); returns the streams their services use.
fn muxes<'c>(
    file: &'c Config,
    own: &str,
    table: &Table,
    fenced_in: bool,
    out: &mut StageOutput,
) -> BTreeSet<&'c str> {
    let mut sources = BTreeSet::new();
    for m in file.multiplexes.iter().filter(|m| m.enabled) {
        if !is_mux_placed(file, m) {
            continue;
        }
        let job = format!("mux:{}", m.id);
        let gate_stream = format!("mux:{}", m.id);
        for output in m.outputs.iter().filter(|o| o.enabled() && o.is_push()) {
            out.gate_rules.insert(
                gammity_core::gate::Gates::key(&gate_stream, output.id()),
                GateRule::Job(job.clone()),
            );
        }
        let slow = super::jobs::mux_stops_slowly(m);
        let assigned = runs_here(table, &job, own);
        let mut here = assigned;
        if here && !fenced_in && slow && exclusive(table, &job, true) {
            here = false;
        }
        // Like a placed stream: a multiplex whose job waits to come here keeps (or starts)
        // running with its gates closed, so the hand-over does not restart it.
        if !here
            && !slow
            && table.pending.get(&job).is_some_and(|p| {
                matches!(p.code, PendingCode::Fencing | PendingCode::Stopping)
                    && p.target.as_deref() == Some(own)
            })
        {
            here = true;
        }
        if !here {
            continue;
        }
        sources.extend(m.services.iter().map(|s| s.stream.as_str()));
        out.stage.muxes.push(StagedMux {
            id: m.id.clone(),
            jobs: if assigned { vec![job] } else { Vec::new() },
            origin: Origin::cluster(
                format!(
                    "placement: multiplex in group \"{}\"",
                    m.placement.as_ref().map_or("", |p| p.group.as_str())
                ),
                Vec::new(),
            ),
        });
    }
    sources
}

/// Why a node that does not ingest a placed stream needs it all the time.
#[derive(Debug, Clone, Copy, Default)]
struct Sources {
    /// A transcoder that runs here reads it.
    transcoder: bool,
    /// A multiplex that runs here has a service of it.
    mux: bool,
}

/// The stream `stream` with `placement` as it runs on `own`, if it runs here.
fn placed_stream(
    file: &Config,
    stream: &Stream,
    own: &str,
    table: &Table,
    fenced_in: bool,
    sources: Sources,
) -> Option<StagedStream> {
    let source_here = sources.transcoder || sources.mux;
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
    // The source part of a stream transcoded inline that records its output: its DVR jobs
    // record the primary rendition (`inline_rendition`), not the source.
    let records_elsewhere = super::jobs::is_inline_source(&stream.id) && stream.dvr.is_none();
    let dvr_jobs: Vec<String> = if records_elsewhere {
        Vec::new()
    } else {
        dvr_jobs_here(table, &stream.id, own)
    };
    // The source part of an inline stream is delivered only for an output bound to it
    // (`rendition: "source"`): a deliver node does not pull the untranscoded stream otherwise.
    let deliver_here = members(file, &p.deliver).contains(own)
        && (!super::jobs::is_inline_source(&stream.id)
            || stream
                .outputs
                .iter()
                .any(|o| o.enabled() && o.stage() == OutputStage::Deliver));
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
        let may_record = !records_elsewhere
            && p.dvr
                .as_ref()
                .is_some_and(|d| members(file, std::slice::from_ref(&d.group)).contains(own));
        let may_transcode = file.transcoders.iter().any(|t| {
            t.enabled
                && t.source == stream.id
                && t.placement
                    .as_ref()
                    .is_some_and(|tp| members(file, std::slice::from_ref(&tp.group)).contains(own))
        });
        // Decided from the multiplexes' groups, not the table, like recording and transcoding.
        let may_mux = file.multiplexes.iter().any(|m| {
            m.enabled
                && is_mux_placed(file, m)
                && m.services.iter().any(|sv| sv.stream == stream.id)
                && m.placement
                    .as_ref()
                    .is_some_and(|mp| members(file, std::slice::from_ref(&mp.group)).contains(own))
        });
        if may_record
            || may_transcode
            || may_mux
            || !dvr_jobs.is_empty()
            || sources.transcoder
            || sources.mux
        {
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
        && gammity_config::nodes::policy::syncs_storage(file, own)
    {
        // The replicas keep each other complete (not on a node with `storage_sync: false`,
        // AD-N11): each fills its holes from the archives of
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
        (sources.transcoder, "transcoder source"),
        (sources.mux, "multiplex source"),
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

/// The DVR jobs of placed stream `id` that run on `own` by the table, sorted.
fn dvr_jobs_here(table: &Table, id: &str, own: &str) -> Vec<String> {
    table
        .entries
        .keys()
        .filter(|j| {
            j.strip_prefix("dvr:")
                .and_then(|r| r.split_once('#'))
                .is_some_and(|(s, _)| s == id)
        })
        .filter(|j| runs_here(table, j, own))
        .cloned()
        .collect()
}

/// Whether `stream` (a rendition stream of transcoder `tc`) is the primary rendition of a
/// stream transcoded inline: it keeps the stream's id, and `tc` is `<id>~transcode`.
fn inline_primary(stream: &Stream, tc: &str) -> bool {
    inline::split_part(tc)
        .is_some_and(|(parent, part)| part == inline::TRANSCODE && parent == stream.id)
}

/// The primary rendition `stream` of the stream transcoded inline whose transcoder is `tc`, as
/// it runs on `own`, if it runs here: like [`rendition`], and it carries the archive of the
/// stream (`transcode.record: "output"`): recorded on the nodes of the DVR jobs of the source
/// part (`placement.dvr`, pulled from the transcode group where the ladder does not run), else
/// where the stream is transcoded; never on a node that only delivers it.
#[allow(clippy::too_many_arguments)]
fn inline_rendition(
    file: &Config,
    stream: &Stream,
    tc: &str,
    own: &str,
    table: &Table,
    tc_here: bool,
    mux_source: bool,
) -> Option<StagedStream> {
    let transcoder = file.transcoders.iter().find(|t| t.id == tc)?;
    let group = transcoder.placement.as_ref()?.group.clone();
    let source = file.streams.iter().find(|s| s.id == transcoder.source)?;
    let p = source.placement.as_ref()?;
    let records = stream.dvr.is_some();
    let dvr_jobs = if records && p.dvr.is_some() {
        dvr_jobs_here(table, &source.id, own)
    } else {
        Vec::new()
    };
    let record_here = records
        && if p.dvr.is_some() {
            !dvr_jobs.is_empty()
        } else {
            tc_here
        };
    let deliver_here = members(file, &p.deliver).contains(own);
    let parent = stream.id.as_str();
    let mut s = stream.clone();
    let mut jobs: Vec<String> = Vec::new();
    let stage = if tc_here {
        jobs.push(format!("transcode:{tc}"));
        "transcode"
    } else if deliver_here || mux_source || !dvr_jobs.is_empty() {
        pull(&mut s, &group, "transcode");
        s.outputs
            .retain(|o| deliver_here && o.stage() == OutputStage::Deliver);
        // Recording needs the stream all the time; decided from the DVR group, so a replica
        // that moves to or from this node does not restart the stream.
        let may_record = records
            && p.dvr
                .as_ref()
                .is_some_and(|d| members(file, std::slice::from_ref(&d.group)).contains(own));
        if mux_source || may_record || !dvr_jobs.is_empty() {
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
        && gammity_config::nodes::policy::syncs_storage(file, own)
    {
        // The replicas keep each other complete, as those of a placed stream do.
        dvr.sync = Some(DvrSync {
            from: DvrSyncFrom::Upstreams(vec![d.group.clone()]),
            mode: DvrSyncMode::Repair,
        });
    }
    jobs.extend(dvr_jobs);
    jobs.sort();
    let roles: Vec<&str> = [
        (stage == "transcode", "transcode"),
        (record_here, "dvr"),
        (deliver_here, "deliver"),
        (mux_source, "multiplex source"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    let providers = if stage == "transcode" {
        Vec::new()
    } else {
        vec![group]
    };
    Some(StagedStream {
        stream: s,
        stage: stage.to_owned(),
        jobs,
        origin: Origin::cluster(
            format!("transcoding of stream \"{parent}\": {}", roles.join(", ")),
            providers,
        ),
    })
}

/// A rendition stream of the placed transcoder `tc` as it runs on `own`, if it runs here.
/// `mux_source`: a multiplex here has a service of it, so it is pulled here all the time.
fn rendition(
    file: &Config,
    stream: &Stream,
    tc: &str,
    own: &str,
    tc_here: bool,
    mux_source: bool,
) -> Option<StagedStream> {
    let job = format!("transcode:{tc}");
    let label = match inline::split_part(tc) {
        Some((parent, _)) => format!("transcoding of stream \"{parent}\""),
        None => format!("rendition of transcoder \"{tc}\""),
    };
    if tc_here {
        return Some(StagedStream {
            stream: stream.clone(),
            stage: "transcode".to_owned(),
            jobs: vec![job],
            origin: Origin::cluster(label, Vec::new()),
        });
    }
    let transcoder = file.transcoders.iter().find(|t| t.id == tc)?;
    let group = transcoder.placement.as_ref()?.group.clone();
    let source = file.streams.iter().find(|s| s.id == transcoder.source)?;
    let deliver_here = source
        .placement
        .as_ref()
        .is_some_and(|p| members(file, &p.deliver).contains(own));
    if !deliver_here && !mux_source {
        return None;
    }
    let mut s = stream.clone();
    pull(&mut s, &group, "transcode");
    s.outputs
        .retain(|o| deliver_here && o.stage() == OutputStage::Deliver);
    if mux_source {
        s.on_demand = None;
    }
    if !deliver_here {
        // Only a multiplex reads it here: no archive of its own.
        s.dvr = None;
    }
    let role = match (deliver_here, mux_source) {
        (true, true) => "deliver, multiplex source",
        (true, false) => "deliver",
        _ => "multiplex source",
    };
    Some(StagedStream {
        stream: s,
        stage: "deliver".to_owned(),
        jobs: Vec::new(),
        origin: Origin::cluster(format!("{label}: {role}"), vec![group]),
    })
}

/// Makes `s` a stream pulled from the nodes of `group` that run it as `stage`: one `gammity`
/// input, no processing of its own (the ingest node did it), no scrambling, no backup, no
/// guide of its own (the link derivation mirrors the upstream's guide), no quality monitor.
fn pull(s: &mut Stream, group: &str, stage: &str) {
    pull_from(s, std::slice::from_ref(&group.to_owned()), stage);
}

/// [`pull`] from the nodes or groups `from`.
fn pull_from(s: &mut Stream, from: &[String], stage: &str) {
    s.inputs = vec![Input::Gammity(GammityInput {
        id: PULL_INPUT.to_owned(),
        enabled: true,
        pnr: None,
        priority: None,
        timeout_s: Some(PULL_TIMEOUT_S),
        from: from.to_vec(),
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
