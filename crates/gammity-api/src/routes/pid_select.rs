//! `GET /streams/{id}/pids/select[?select=<selector>][&input=<id>][&part=<name>]`: the
//! elementary streams of the program an input delivers, described in the vocabulary of PID
//! selectors (kind, codec name, language, position), and which of them a selector picks.
//!
//! It is the live side of the PID selector builder: the table offers what can be selected,
//! `matched` is what `drop_pids` / `keep_pids` would match and `resolved` the PID a `pid_map`
//! entry with the selector as `from` maps (the first match). For a selector with fallbacks
//! (`audio:aac:nld | audio#0`) `alternatives` says per alternative whether it matches now and
//! `alternative` which one is in use. Selectors resolve against the
//! input program (before any filtering or remapping), so this reads the input on air unless
//! `?input=` names another one. Read-only.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{self as cfg, PidSelector};
use gammity_core::StreamId;
use gammity_core::analyzer::psi::PmtEntry;
use gammity_core::stream::stages::{self as stages, InputProgram, PidRef};
use gammity_ts::{Codec, StreamKind};
use serde::Deserialize;

use crate::ApiState;
use crate::dto::{PidSelectResponse, SelectAlternative, SelectablePid};
use crate::inline_facade::{Facade, Facet};
use crate::router::{fail, lookup_analyzer, ok};

/// The query of `GET /streams/{id}/pids/select`.
#[derive(Debug, Deserialize)]
pub(crate) struct SelectQuery {
    select: Option<String>,
    input: Option<String>,
    part: Option<String>,
}

/// `GET /streams/{id}/pids/select`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<SelectQuery>,
) -> Response {
    let selector = match q.select.as_deref().filter(|s| !s.trim().is_empty()) {
        None => None,
        Some(text) => match text.parse::<PidSelector>() {
            Ok(sel) => Some(sel),
            Err(e) => return fail(StatusCode::BAD_REQUEST, "invalid_selector", &e, &[]),
        },
    };
    let target = match Facade::of(&api).resolve(&id, q.part.as_deref(), Facet::Inputs) {
        Ok(t) => t,
        Err(r) => return *r,
    };
    if api
        .config()
        .effective_state()
        .config
        .stream(&target)
        .is_none()
    {
        return crate::router::stream_not_found(&id);
    }
    let input = q.input.clone().or_else(|| {
        api.runtime()
            .active_input(&StreamId::new(&target))
            .map(|i| i.id)
    });
    let mut response = PidSelectResponse {
        stream: id.clone(),
        input: input.clone(),
        program: None,
        pmt_pid: None,
        pcr_pid: None,
        streams: Vec::new(),
        select: selector.as_ref().map(ToString::to_string),
        matched: Vec::new(),
        resolved: None,
        alternatives: Vec::new(),
        alternative: None,
        alternative_select: None,
    };
    let Some(input_id) = input else {
        return ok(&api, &response);
    };
    let handle = match lookup_analyzer(&api, &id, Some(&input_id), q.part.as_deref()) {
        Ok(h) => h,
        Err(r) => return *r,
    };
    let pnr = api
        .config()
        .effective_state()
        .config
        .stream(&target)
        .and_then(|s| s.inputs.iter().find(|i| i.id() == input_id))
        .and_then(cfg::Input::pnr);
    let Some(tree) = handle
        .as_ref()
        .and_then(gammity_core::AnalyzerHandle::psi_tree)
    else {
        return ok(&api, &response);
    };
    let entry = match pnr {
        Some(p) => tree.psi.pmt(p),
        None => tree.psi.pmts.first(),
    };
    let Some(entry) = entry else {
        return ok(&api, &response);
    };
    let program = program_of(entry, tree.psi.pat.as_ref().map(|p| p.transport_stream_id));
    let bitrates = handle.map(|h| h.snapshot().pids).unwrap_or_default();
    response.program = Some(entry.pmt.program_number);
    response.pmt_pid = Some(entry.pid);
    response.pcr_pid = Some(entry.pmt.pcr_pid).filter(|p| *p != gammity_ts::packet::PID_NULL);
    if let Some(sel) = &selector {
        preview(sel, &program, &mut response);
    }
    response.streams = describe(&program, &response.matched, |pid| {
        bitrates
            .iter()
            .find(|p| p.pid == pid)
            .map_or(0, |p| p.bitrate_bps)
    });
    ok(&api, &response)
}

/// Fills `matched`, `resolved` and the alternatives of `response` for `sel` against
/// `program`.
fn preview(sel: &PidSelector, program: &InputProgram, response: &mut PidSelectResponse) {
    // A config that parsed always converts; the core knows every config codec.
    let Some(r) = gammity_output::filter::pid_ref(sel) else {
        return;
    };
    response.matched = stages::select_pids(&r, program);
    response.resolved = response.matched.first().copied();
    let alts = sel.alternatives();
    response.alternatives = alts
        .iter()
        .map(|a| {
            let pids = gammity_output::filter::pid_ref(a)
                .map(|r| stages::present_pids(&r, program))
                .unwrap_or_default();
            SelectAlternative {
                select: a.to_string(),
                matches: !pids.is_empty(),
                pids,
            }
        })
        .collect();
    let chosen = stages::chosen_alternative(&r, program).unwrap_or(0);
    if !response.matched.is_empty()
        && let Some(a) = alts.get(chosen)
    {
        response.alternative = u32::try_from(chosen).ok();
        response.alternative_select = Some(a.to_string());
    }
}

fn program_of(entry: &PmtEntry, tsid: Option<u16>) -> InputProgram {
    InputProgram {
        transport_stream_id: tsid.unwrap_or_default(),
        pmt_pid: entry.pid,
        pmt: entry.pmt.clone(),
    }
}

/// The selector kind of a stream with `codec`.
fn kind_of(codec: Codec) -> cfg::SelectKind {
    if codec == Codec::Other(gammity_ts::scte35::STREAM_TYPE) {
        return cfg::SelectKind::Scte35;
    }
    match codec.kind() {
        StreamKind::Video => cfg::SelectKind::Video,
        StreamKind::Audio => cfg::SelectKind::Audio,
        StreamKind::Subtitle => cfg::SelectKind::Subtitle,
        StreamKind::Teletext => cfg::SelectKind::Teletext,
        StreamKind::Data => cfg::SelectKind::Data,
    }
}

/// The selector name of `codec`, if selectors can name it.
fn codec_name(codec: Codec) -> Option<&'static str> {
    stages::CODEC_NAMES
        .iter()
        .find(|(_, c)| *c == codec)
        .map(|(n, _)| *n)
}

/// The table of [`PidSelectResponse::streams`].
fn describe(
    program: &InputProgram,
    matched: &[u16],
    bitrate: impl Fn(u16) -> u64,
) -> Vec<SelectablePid> {
    let streams = &program.pmt.streams;
    let mut out = Vec::with_capacity(streams.len());
    for (i, s) in streams.iter().enumerate() {
        let codec = s.codec();
        let kind = kind_of(codec);
        let position = streams.get(..i).map_or(0, |b| {
            b.iter().filter(|x| kind_of(x.codec()) == kind).count()
        });
        let language = s
            .language()
            .map(|l| l.0.map(|b| b.to_ascii_lowercase()))
            .filter(|l| l.iter().all(u8::is_ascii_lowercase))
            .and_then(|l| String::from_utf8(l.to_vec()).ok());
        out.push(SelectablePid {
            pid: s.pid,
            kind: kind.as_str().to_owned(),
            codec: codec_name(codec).map(str::to_owned),
            stream_type: s.stream_type,
            position: u32::try_from(position).unwrap_or(u32::MAX),
            bitrate_bps: bitrate(s.pid),
            selector: shortest_selector(program, s.pid, kind, codec_name(codec), language.as_ref()),
            matched: matched.contains(&s.pid),
            language,
        });
    }
    out
}

/// The shortest compound selector that picks exactly `pid`: the kind, then with the codec, the
/// language or both; else the most specific of those with the position of `pid` among its
/// matches. The PID number when no selector reaches it.
fn shortest_selector(
    program: &InputProgram,
    pid: u16,
    kind: cfg::SelectKind,
    codec: Option<&str>,
    lang: Option<&String>,
) -> String {
    let make = |codec: Option<&str>, lang: Option<&String>, index: Option<u32>| {
        PidSelector::from_select(cfg::StreamSelect {
            kind,
            codec: codec.map(str::to_owned),
            lang: lang.cloned(),
            index,
        })
    };
    let matches = |sel: &PidSelector| {
        gammity_output::filter::pid_ref(sel)
            .map(|r: PidRef| stages::select_pids(&r, program))
            .unwrap_or_default()
    };
    let mut candidates = vec![make(None, None, None)];
    if codec.is_some() {
        candidates.push(make(codec, None, None));
    }
    if lang.is_some() {
        candidates.push(make(None, lang, None));
    }
    if codec.is_some() && lang.is_some() {
        candidates.push(make(codec, lang, None));
    }
    let mut best: Option<(usize, &PidSelector, usize)> = None;
    for c in &candidates {
        let m = matches(c);
        if m == [pid] {
            return c.to_string();
        }
        // Otherwise the most specific candidate (fewest matches) with a position.
        if let Some(pos) = m.iter().position(|p| *p == pid)
            && best.is_none_or(|(n, _, _)| m.len() < n)
        {
            best = Some((m.len(), c, pos));
        }
    }
    match best.and_then(|(_, c, pos)| Some((c.as_select()?, u32::try_from(pos).ok()?))) {
        Some((sel, pos)) => PidSelector::from_select(cfg::StreamSelect {
            index: Some(pos),
            ..sel
        })
        .to_string(),
        None => pid.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_ts::descriptor::tag;
    use gammity_ts::{Descriptor, Pmt, PmtStream};

    fn es(stream_type: u8, pid: u16, lang: Option<&[u8; 3]>) -> PmtStream {
        PmtStream {
            stream_type,
            pid,
            descriptors: lang
                .map(|l| {
                    let mut d = l.to_vec();
                    d.push(0);
                    Descriptor::new(tag::ISO_639_LANGUAGE, d).unwrap()
                })
                .into_iter()
                .collect(),
        }
    }

    fn program(streams: Vec<PmtStream>) -> InputProgram {
        InputProgram {
            transport_stream_id: 1,
            pmt_pid: 0x1000,
            pmt: Pmt {
                program_number: 1,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: 0x100,
                program_descriptors: Vec::new(),
                streams,
            },
        }
    }

    #[test]
    fn the_table_names_every_stream_with_a_unique_selector() {
        let p = program(vec![
            es(0x1B, 0x100, None),
            es(0x0F, 0x101, Some(b"nld")),
            es(0x0F, 0x102, Some(b"eng")),
            es(0x04, 0x103, Some(b"nld")),
            es(0x04, 0x104, Some(b"nld")),
            es(0x86, 0x105, None),
        ]);
        let rows = describe(&p, &[0x101], |_| 7);
        type Row<'a> = (u16, &'a str, Option<&'a str>, u32, &'a str, bool);
        let got: Vec<Row<'_>> = rows
            .iter()
            .map(|r| {
                (
                    r.pid,
                    r.kind.as_str(),
                    r.codec.as_deref(),
                    r.position,
                    r.selector.as_str(),
                    r.matched,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (0x100, "video", Some("h264"), 0, "video", false),
                (0x101, "audio", Some("aac"), 0, "audio:aac:nld", true),
                (0x102, "audio", Some("aac"), 1, "audio:eng", false),
                (0x103, "audio", Some("mp2"), 2, "audio:mp2#0", false),
                (0x104, "audio", Some("mp2"), 3, "audio:mp2#1", false),
                (0x105, "scte35", None, 0, "scte35", false),
            ]
        );
        assert_eq!(rows[1].language.as_deref(), Some("nld"));
        assert_eq!(rows[0].bitrate_bps, 7);
        // Every proposed selector picks exactly its own stream.
        for r in &rows {
            let sel: PidSelector = r.selector.parse().unwrap();
            let pids = stages::select_pids(&gammity_output::filter::pid_ref(&sel).unwrap(), &p);
            assert_eq!(pids, vec![r.pid], "{}", r.selector);
        }
    }

    fn empty_response() -> PidSelectResponse {
        PidSelectResponse {
            stream: "s".into(),
            input: None,
            program: None,
            pmt_pid: None,
            pcr_pid: None,
            streams: Vec::new(),
            select: None,
            matched: Vec::new(),
            resolved: None,
            alternatives: Vec::new(),
            alternative: None,
            alternative_select: None,
        }
    }

    #[test]
    fn the_preview_reports_which_alternative_is_in_use() {
        let p = program(vec![
            es(0x1B, 0x100, None),
            es(0x0F, 0x101, Some(b"eng")),
            es(0x04, 0x102, Some(b"nld")),
            es(0x04, 0x103, Some(b"nld")),
        ]);
        let run = |text: &str| {
            let sel: PidSelector = text.parse().unwrap();
            let mut r = empty_response();
            preview(&sel, &p, &mut r);
            r
        };
        let r = run("audio:aac:nld | audio:nl | audio#0");
        assert_eq!(r.matched, vec![0x102, 0x103]);
        assert_eq!(r.resolved, Some(0x102));
        assert_eq!(r.alternative, Some(1));
        assert_eq!(r.alternative_select.as_deref(), Some("audio:nld"));
        let alts: Vec<(&str, bool, Vec<u16>)> = r
            .alternatives
            .iter()
            .map(|a| (a.select.as_str(), a.matches, a.pids.clone()))
            .collect();
        assert_eq!(
            alts,
            vec![
                ("audio:aac:nld", false, vec![]),
                ("audio:nld", true, vec![0x102, 0x103]),
                ("audio#0", true, vec![0x101]),
            ]
        );
        // A plain selector has one alternative.
        let r = run("video");
        assert_eq!(r.alternatives.len(), 1);
        assert_eq!(r.alternative, Some(0));
        assert_eq!(r.alternative_select.as_deref(), Some("video"));
        // Nothing matches: no alternative is in use.
        let r = run("audio:fra | teletext");
        assert!(r.matched.is_empty());
        assert_eq!(r.alternative, None);
        assert!(r.alternatives.iter().all(|a| !a.matches));
        // A literal PID that the program lacks is not a match, except as the last resort.
        let r = run("4000 | audio:eng");
        assert_eq!((r.matched.clone(), r.alternative), (vec![0x101], Some(1)));
        assert!(!r.alternatives[0].matches);
        let r = run("audio:fra | 4000");
        assert_eq!((r.matched.clone(), r.alternative), (vec![4000], Some(1)));
        assert!(!r.alternatives[1].matches);
    }
}
