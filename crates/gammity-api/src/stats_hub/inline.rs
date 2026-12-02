//! Composition of the rows and the status of streams that are transcoded inline (AD-75): the
//! hub collects every lowered part like any stream, then folds the parts of each inline stream
//! into the one row and status the operator sees. Input fields come from the source part,
//! output fields from the primary rendition, sessions and outputs from every part, and the
//! transcoder's state from the manager.

use std::collections::{HashMap, HashSet};

use gammity_config::inline::InlineStream;
use gammity_config::model::{Config, Output};
use gammity_core::{RuntimeRegistry, StreamId};
use gammity_transcode::{TranscoderManager, TranscoderState, TranscoderStatus};

use crate::dto::{
    InlineRenditionStatus, OutputInfo, SessionInfo, StreamPartInfo, StreamRow, StreamState,
    StreamStatus, StreamTranscodeBadge,
};
use crate::inline_facade::{Facade, Facet, PartRef};

/// The output ids of the primary rendition of `s`: an output with one of these ids on another
/// rendition is a ladder copy, not an output of its own.
fn primary_outputs<'c>(config: &'c Config, s: &InlineStream) -> HashSet<&'c str> {
    config
        .stream(&s.parent)
        .map(|c| c.outputs.iter().map(Output::id).collect())
        .unwrap_or_default()
}

/// The enabled task outputs of part `id` that are not ladder copies, and how many of them
/// run (an on-demand HLS/DASH output that waits counts as running, as in the row).
fn own_outputs(
    config: &Config,
    runtime: &RuntimeRegistry,
    id: &str,
    copies: &HashSet<&str>,
) -> (u32, u32) {
    let Some(cfg) = config.stream(id) else {
        return (0, 0);
    };
    let own: Vec<&Output> = cfg
        .outputs
        .iter()
        .filter(|o| o.enabled() && !matches!(o, Output::Link(_)) && !copies.contains(o.id()))
        .collect();
    let on_demand: HashSet<&str> = own
        .iter()
        .filter(|o| match o {
            Output::Hls(h) => h.on_demand,
            Output::Dash(d) => d.on_demand,
            _ => false,
        })
        .map(|o| o.id())
        .collect();
    let ids: HashSet<&str> = own.iter().map(|o| o.id()).collect();
    let running = runtime.supervised(&StreamId::new(id)).map_or(0, |i| {
        i.outputs
            .iter()
            .filter(|o| ids.contains(o.id.as_str()))
            .filter(|o| {
                let status = o.status.borrow();
                *status == gammity_core::OutputStatus::Running
                    || (*status == gammity_core::OutputStatus::Idle
                        && on_demand.contains(o.id.as_str()))
            })
            .count()
    });
    (count(ids.len()), count(running))
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Lists the sessions on the hidden parts of an inline stream (the source part, a rendition
/// other than the primary one) under the stream, with the part in `rendition`: the operator
/// has one stream, and its sessions say which rendition each client watches.
pub(crate) fn attribute_sessions(sessions: &mut [SessionInfo], facade: &Facade) {
    if facade.map().is_empty() {
        return;
    }
    for s in sessions {
        if let Some((parent, part)) = facade.session_scope(&s.stream) {
            s.stream = parent;
            s.rendition = Some(part);
        }
    }
}

/// The badge of a transcoder status.
pub(crate) fn badge(s: &InlineStream, status: Option<&TranscoderStatus>) -> StreamTranscodeBadge {
    let renditions = count(s.renditions.len());
    let Some(t) = status else {
        return StreamTranscodeBadge {
            state: "unknown".to_owned(),
            renditions,
            speed: None,
            fps: None,
            hw: None,
            device: None,
            error: None,
        };
    };
    let running = t.state == TranscoderState::Running;
    StreamTranscodeBadge {
        state: t.state.as_str().to_owned(),
        renditions,
        speed: t
            .progress
            .as_ref()
            .filter(|_| running)
            .and_then(|p| p.speed),
        fps: t.progress.as_ref().filter(|_| running).and_then(|p| p.fps),
        hw: t.hw.clone(),
        device: t.device.clone(),
        error: t.reason.clone().filter(|_| {
            matches!(
                t.state,
                TranscoderState::Backoff
                    | TranscoderState::Failed
                    | TranscoderState::Unavailable
                    | TranscoderState::Queued
            )
        }),
    }
}

/// Folds the rows of the parts of every inline stream: the row with the stream's own id
/// becomes the composed row of the stream, the other parts are marked with `part_of`.
pub(crate) fn compose_rows(
    rows: &mut [StreamRow],
    facade: &Facade,
    runtime: &RuntimeRegistry,
    transcoders: Option<&TranscoderManager>,
    dvr: Option<&gammity_dvr::DvrHandle>,
) {
    if facade.map().is_empty() {
        return;
    }
    let index: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.clone(), i))
        .collect();
    for row in rows.iter_mut() {
        if facade.is_hidden(&row.id)
            && let Some((parent, part)) = facade.owner(&row.id)
        {
            row.part_of = Some(parent.to_owned());
            row.role = Some(part.role().to_owned());
        }
    }
    let config = facade.config();
    for s in facade.map().streams() {
        let Some(&primary) = index.get(&s.parent) else {
            continue;
        };
        let source = index.get(&s.source).map(|&i| rows[i].clone());
        let others: Vec<StreamRow> = s
            .renditions
            .iter()
            .skip(1)
            .filter_map(|r| index.get(&r.stream).map(|&i| rows[i].clone()))
            .collect();
        let status = transcoders.and_then(|m| m.status(&s.transcoder));
        let copies = primary_outputs(config, s);
        let mut outputs_total = rows[primary].outputs_total;
        let mut outputs_running = rows[primary].outputs_running;
        for part in s.parts().into_iter().filter(|p| *p != s.parent) {
            let (total, running) = own_outputs(config, runtime, part, &copies);
            outputs_total += total;
            outputs_running += running;
        }
        let dvr_part = facade.facet(&s.parent, Facet::Dvr);
        let dvr_badge = (dvr_part != s.parent)
            .then(|| config.stream(&dvr_part))
            .flatten()
            .map(|c| {
                let mut c = c.clone();
                c.id.clone_from(&s.parent);
                crate::dvr::badge(dvr, &c)
            });
        let row = &mut rows[primary];
        if let Some(src) = &source {
            row.active_input.clone_from(&src.active_input);
            row.inputs_total = src.inputs_total;
            row.inputs_up = src.inputs_up;
            row.input_bitrate_bps = src.input_bitrate_bps;
            row.cc_errors = src.cc_errors;
            row.ca.clone_from(&src.ca);
            row.scrambled = row.scrambled || src.scrambled;
            row.restarts += src.restarts;
            row.sessions += src.sessions;
        }
        for o in &others {
            row.sessions += o.sessions;
        }
        row.outputs_total = outputs_total;
        row.outputs_running = outputs_running;
        if let Some(d) = dvr_badge {
            row.dvr = d;
        }
        if !matches!(
            row.status,
            StreamState::Onair | StreamState::Off | StreamState::Idle
        ) {
            row.issue = match &source {
                Some(src) if src.status != StreamState::Onair => {
                    src.issue.clone().or_else(|| Some("no input".to_owned()))
                }
                _ => status
                    .as_ref()
                    .filter(|t| t.state != TranscoderState::Running)
                    .map(|t| match &t.reason {
                        Some(reason) => format!("transcoder {}: {reason}", t.state.as_str()),
                        None => format!("transcoder {}", t.state.as_str()),
                    })
                    .or_else(|| row.issue.clone()),
            };
        }
        row.transcode = Some(badge(s, status.as_ref()));
    }
}

/// The `parts` of the status of inline stream `s`.
pub(crate) fn parts(s: &InlineStream, facade: &Facade, rows: &[StreamRow]) -> Vec<StreamPartInfo> {
    s.parts()
        .into_iter()
        .filter_map(|id| {
            let row = rows.iter().find(|r| r.id == id)?;
            let (_, part) = facade.owner(id)?;
            let (rendition, primary) = match part {
                PartRef::Rendition { id, primary } => (Some(id.to_owned()), primary),
                _ => (None, false),
            };
            Some(StreamPartInfo {
                id: id.to_owned(),
                role: part.role().to_owned(),
                rendition,
                primary,
                state: row.status,
                bitrate_kbps: row.bitrate_bps.div_ceil(1000),
                // The caller sets the primary's own count (its row sums every part).
                sessions: row.sessions,
            })
        })
        .collect()
}

/// Composes the status of inline stream `s` from the raw status of its parts (`raw` is the
/// status of each part as a stream of its own).
pub(crate) fn compose_status(
    s: &InlineStream,
    facade: &Facade,
    summary: StreamRow,
    mut primary: StreamStatus,
    raw: &HashMap<String, StreamStatus>,
    transcoder: Option<&TranscoderStatus>,
) -> StreamStatus {
    let config = facade.config();
    let copies = primary_outputs(config, s);
    let mut part_rows: Vec<StreamRow> = vec![primary.summary.clone()];
    if let Some(src) = raw.get(&s.source) {
        primary.inputs.clone_from(&src.inputs);
        primary.backup = src.backup.clone();
        part_rows.push(src.summary.clone());
    }
    for part in s.parts().into_iter().filter(|p| *p != s.parent) {
        let Some(st) = raw.get(part) else {
            continue;
        };
        let Some((_, p)) = facade.owner(part) else {
            continue;
        };
        if part != s.source {
            part_rows.push(st.summary.clone());
        }
        primary.outputs.extend(
            st.outputs
                .iter()
                .filter(|o| !copies.contains(o.id.as_str()))
                .cloned()
                .map(|o| OutputInfo {
                    rendition: Some(p.name().to_owned()),
                    ..o
                }),
        );
        let mut sessions = st.sessions.clone();
        attribute_sessions(&mut sessions, facade);
        primary.sessions.extend(sessions);
    }
    let mut parts = parts(s, facade, &part_rows);
    if let Some(p) = parts.iter_mut().find(|p| p.primary) {
        p.sessions = count(
            primary
                .sessions
                .iter()
                .filter(|x| x.stream == s.parent && x.rendition.is_none())
                .count(),
        );
    }
    primary.parts = parts;
    primary.transcode = Some(badge(s, transcoder));
    primary.summary = summary;
    primary
}

/// The renditions of `GET /streams/{id}/transcode`.
pub(crate) fn renditions(
    s: &InlineStream,
    raw_rows: &HashMap<String, StreamRow>,
    sessions: &HashMap<String, u32>,
    transcoder: Option<&TranscoderStatus>,
) -> Vec<InlineRenditionStatus> {
    let running = transcoder.is_some_and(|t| t.state == TranscoderState::Running);
    s.renditions
        .iter()
        .enumerate()
        .map(|(k, r)| {
            let row = raw_rows.get(&r.stream);
            let worker = transcoder.and_then(|t| t.renditions.iter().find(|x| x.id == r.id));
            InlineRenditionStatus {
                id: r.id.clone(),
                stream: r.stream.clone(),
                primary: k == 0,
                state: row.map_or(StreamState::Starting, |row| row.status),
                encoder: worker.and_then(|w| w.encoder.clone()),
                hw: transcoder.and_then(|t| t.hw.clone()),
                device: transcoder.and_then(|t| t.device.clone()),
                fps: transcoder
                    .filter(|_| running)
                    .and_then(|t| t.progress.as_ref())
                    .and_then(|p| p.fps),
                speed: transcoder
                    .filter(|_| running)
                    .and_then(|t| t.progress.as_ref())
                    .and_then(|p| p.speed),
                bitrate_kbps: row.map_or(0, |row| row.bitrate_bps.div_ceil(1000)),
                readers: worker.map_or(0, |w| u64::try_from(w.subscribers).unwrap_or(u64::MAX)),
                sessions: sessions.get(&r.stream).copied().unwrap_or(0),
                notes: worker.map(|w| w.notes.clone()).unwrap_or_default(),
                last_error: transcoder
                    .filter(|_| !running)
                    .and_then(|t| t.reason.clone()),
            }
        })
        .collect()
}
