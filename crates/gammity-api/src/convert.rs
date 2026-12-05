//! Conversions from runtime and config types to the API's data types.

use std::collections::HashMap;

use gammity_config::ConfigProblem as CfgProblem;
use gammity_core::analyzer::PsiSnapshot;
use gammity_core::{AnalyzerSnapshot, OutputStatus, SessionSnapshot};
use gammity_ts::{Codec, StreamKind};
use serde_json::Value;

use crate::dto;
use crate::dto::{
    AnalyzerInfo, ConfigProblem, EsRow, OcrInfo, OutputState, PcrInfo, PidKind, PidRow, ProgramRow,
    PsiTree, SessionInfo, SessionParam, SubtitleKind, SubtitleTrackRow,
};

#[cfg(test)]
use gammity_config::redact::REDACTED;

/// Display name of a codec.
pub(crate) fn codec_name(codec: Codec) -> String {
    match codec {
        Codec::Mpeg1Video => "MPEG-1".to_owned(),
        Codec::Mpeg2Video => "MPEG-2".to_owned(),
        Codec::Mpeg4Video => "MPEG-4".to_owned(),
        Codec::H264 => "H.264".to_owned(),
        Codec::Hevc => "HEVC".to_owned(),
        Codec::Mpeg1Audio => "MPEG audio".to_owned(),
        Codec::Mpeg2Audio => "MPEG-2 audio".to_owned(),
        Codec::AacAdts => "AAC".to_owned(),
        Codec::AacLatm => "AAC-LATM".to_owned(),
        Codec::Ac3 => "AC-3".to_owned(),
        Codec::Eac3 => "E-AC-3".to_owned(),
        Codec::Dts => "DTS".to_owned(),
        Codec::Opus => "Opus".to_owned(),
        Codec::DvbSubtitle => "DVB-subtitles".to_owned(),
        Codec::Teletext => "Teletext".to_owned(),
        Codec::Other(t) => format!("type 0x{t:02X}"),
    }
}

pub(crate) fn kind_of(kind: StreamKind) -> PidKind {
    match kind {
        StreamKind::Video => PidKind::Video,
        StreamKind::Audio => PidKind::Audio,
        StreamKind::Subtitle => PidKind::Subtitle,
        StreamKind::Teletext => PidKind::Teletext,
        StreamKind::Data => PidKind::Data,
    }
}

fn kind_word(kind: PidKind) -> &'static str {
    match kind {
        PidKind::Video => "video",
        PidKind::Audio => "audio",
        PidKind::Subtitle => "subtitles",
        PidKind::Teletext => "teletext",
        PidKind::Data => "data",
        PidKind::Psi => "table",
        PidKind::Null => "null",
        PidKind::Unknown => "unknown",
    }
}

/// The PAT/PMT model as an API tree.
#[must_use]
pub fn psi_tree(psi: &PsiSnapshot) -> Option<PsiTree> {
    let pat = psi.pat.as_ref()?;
    let programs = pat
        .programs()
        .map(|entry| {
            let pmt = psi.pmt(entry.program_number);
            ProgramRow {
                program_number: entry.program_number,
                pmt_pid: entry.pid,
                pmt_seen: pmt.is_some(),
                version: pmt.map(|p| p.pmt.version),
                pcr_pid: pmt.map(|p| p.pmt.pcr_pid),
                streams: pmt
                    .map(|p| {
                        p.pmt
                            .streams
                            .iter()
                            .map(|s| EsRow {
                                pid: s.pid,
                                stream_type: s.stream_type,
                                codec: codec_name(s.codec()),
                                kind: kind_of(s.kind()),
                                language: s.language().map(|l| l.to_string()),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect();
    Some(PsiTree {
        transport_stream_id: pat.transport_stream_id,
        version: pat.version,
        network_pid: pat.network_pid(),
        programs,
    })
}

/// What the PSI model says about one PID.
#[derive(Debug, Clone)]
struct PidMeta {
    label: String,
    kind: PidKind,
    program: Option<u16>,
    stream_type: Option<u8>,
    codec: Option<String>,
    language: Option<String>,
}

impl PidMeta {
    fn table(label: String) -> Self {
        Self {
            label,
            kind: PidKind::Psi,
            program: None,
            stream_type: None,
            codec: None,
            language: None,
        }
    }
}

/// Labels and type information of the PIDs the PAT/PMT model explains.
fn pid_meta(psi: Option<&PsiSnapshot>) -> HashMap<u16, PidMeta> {
    let mut meta = HashMap::new();
    let Some(psi) = psi else {
        return meta;
    };
    let Some(pat) = &psi.pat else {
        return meta;
    };
    if let Some(nit) = pat.network_pid() {
        meta.insert(nit, PidMeta::table("NIT".to_owned()));
    }
    for entry in pat.programs() {
        meta.insert(
            entry.pid,
            PidMeta {
                program: Some(entry.program_number),
                ..PidMeta::table(format!("PMT (program {})", entry.program_number))
            },
        );
    }
    for entry in &psi.pmts {
        for es in &entry.pmt.streams {
            let codec = codec_name(es.codec());
            let kind = kind_of(es.kind());
            let mut label = match kind {
                PidKind::Video | PidKind::Audio | PidKind::Data if !codec.ends_with("audio") => {
                    format!("{codec} {}", kind_word(kind))
                }
                _ => codec.clone(),
            };
            let language = es.language().map(|l| l.to_string());
            if let Some(lang) = &language {
                label.push_str(&format!(" ({lang})"));
            }
            meta.insert(
                es.pid,
                PidMeta {
                    label,
                    kind,
                    program: Some(entry.pmt.program_number),
                    stream_type: Some(es.stream_type),
                    codec: Some(codec),
                    language,
                },
            );
        }
    }
    for entry in &psi.pmts {
        let pcr = entry.pmt.pcr_pid;
        if pcr == 0x1FFF {
            continue;
        }
        meta.entry(pcr)
            .and_modify(|m| {
                if !m.label.contains("PCR") {
                    m.label.push_str(" + PCR");
                }
            })
            .or_insert_with(|| PidMeta {
                kind: PidKind::Data,
                program: Some(entry.pmt.program_number),
                ..PidMeta::table("PCR".to_owned())
            });
    }
    meta
}

/// Name of a PID reserved by DVB/MPEG.
fn reserved_pid(pid: u16) -> Option<(&'static str, PidKind)> {
    Some(match pid {
        0x0000 => ("PAT", PidKind::Psi),
        0x0001 => ("CAT", PidKind::Psi),
        0x0002 => ("TSDT", PidKind::Psi),
        0x0010 => ("NIT", PidKind::Psi),
        0x0011 => ("SDT/BAT", PidKind::Psi),
        0x0012 => ("EIT", PidKind::Psi),
        0x0013 => ("RST", PidKind::Psi),
        0x0014 => ("TDT/TOT", PidKind::Psi),
        0x001E => ("DIT", PidKind::Psi),
        0x001F => ("SIT", PidKind::Psi),
        0x1FFF => ("Null packets", PidKind::Null),
        _ => return None,
    })
}

/// Nanoseconds to microseconds.
fn us(ns: u64) -> u64 {
    ns / 1000
}

/// The PCR numbers of a PID as an API object.
fn pcr_info(p: &gammity_core::analyzer::PcrSnapshot) -> PcrInfo {
    PcrInfo {
        window_pcrs: p.window_pcrs,
        interval_max_us: us(p.interval_max_ns),
        interval_avg_us: us(p.interval_avg_ns),
        jitter_us: us(p.jitter_ns),
        pcrs: p.pcrs,
        discontinuities: p.discontinuities,
        repetition_errors: p.repetition_errors,
    }
}

/// One analyzer as an API object: the PID table with labels and types from the PAT/PMT
/// model, and (with `include_psi`) the PAT/PMT model itself.
#[must_use]
pub fn analyzer_info(snap: &AnalyzerSnapshot, include_psi: bool) -> AnalyzerInfo {
    let meta = pid_meta(snap.psi.as_deref());
    let pids = snap
        .pids
        .iter()
        .map(|p| {
            let m = meta.get(&p.pid);
            let (label, kind) = reserved_pid(p.pid)
                .map(|(l, k)| (l.to_owned(), k))
                .or_else(|| m.map(|m| (m.label.clone(), m.kind)))
                .unwrap_or_else(|| (format!("PID 0x{:04X}", p.pid), PidKind::Unknown));
            PidRow {
                pid: p.pid,
                label,
                kind,
                bitrate_bps: p.bitrate_bps,
                packets: p.packets,
                cc_errors: p.cc_errors,
                scrambled: p.scrambled,
                program: m.and_then(|m| m.program),
                stream_type: m.and_then(|m| m.stream_type),
                codec: m.and_then(|m| m.codec.clone()),
                language: m.and_then(|m| m.language.clone()),
                pes_start_errors: p.pes_start_errors,
                pes_length_errors: p.pes_length_errors,
                pcr: p.pcr.as_ref().map(pcr_info),
            }
        })
        .collect();
    AnalyzerInfo {
        packets: snap.packets,
        bitrate_bps: snap.bitrate_bps,
        cc_errors: snap.cc_errors,
        sync_errors: snap.sync_errors,
        tei_errors: snap.tei_errors,
        pes_start_errors: snap.pes_start_errors,
        pes_length_errors: snap.pes_length_errors,
        pcr_discontinuities: snap.pcr_discontinuities,
        pcr_repetition_errors: snap.pcr_repetition_errors,
        pcr_jitter_us: us(snap.pcr_jitter_ns),
        stream_time_ms: snap.stream_time_unix.map(|s| s.saturating_mul(1000)),
        onair: snap.onair,
        scrambled: snap.scrambled,
        pids,
        subtitles: subtitle_tracks(snap),
        psi: if include_psi {
            snap.psi.as_deref().and_then(psi_tree)
        } else {
            None
        },
    }
}

/// Adds the OCR status of the DVB subtitle tracks of stream `stream`.
pub fn attach_ocr(rows: &mut [SubtitleTrackRow], stream: &str) {
    for r in rows
        .iter_mut()
        .filter(|r| r.kind == SubtitleKind::DvbSubtitle)
    {
        let key = format!("{stream}/{}/{}", r.pid, r.composition_page.unwrap_or(0));
        let (status, stats) = gammity_ocr::service::track_status(&key);
        r.ocr = Some(match stats {
            Some(t) => {
                use std::sync::atomic::Ordering::Relaxed;
                let text = t.last_text();
                OcrInfo {
                    status,
                    last_text: (!text.is_empty()).then_some(text),
                    last_us: Some(t.last_us.load(Relaxed)).filter(|&us| us > 0),
                    average_us: (t.events.load(Relaxed) > 0)
                        .then(|| t.total_us.load(Relaxed) / t.events.load(Relaxed)),
                    events: t.events.load(Relaxed),
                    reused: t.reused.load(Relaxed),
                    skipped: t.skipped.load(Relaxed),
                }
            }
            None => OcrInfo {
                status,
                last_text: None,
                last_us: None,
                average_us: None,
                events: 0,
                reused: 0,
                skipped: 0,
            },
        });
    }
}

/// The subtitle tracks an analyzer found: teletext subtitle pages (types 2 and 5) and DVB
/// subtitles from the PMTs, closed captions from the video PIDs.
#[must_use]
pub fn subtitle_tracks(snap: &AnalyzerSnapshot) -> Vec<SubtitleTrackRow> {
    use gammity_ts::KnownDescriptor;
    use gammity_ts::teletext::PageId;
    let mut out = Vec::new();
    let Some(psi) = snap.psi.as_deref() else {
        return out;
    };
    let lang = |l: gammity_ts::descriptor::Language| {
        let s = l.to_string();
        (!s.trim().is_empty()).then_some(s)
    };
    for entry in &psi.pmts {
        let program = entry.pmt.program_number;
        for s in &entry.pmt.streams {
            for d in &s.descriptors {
                match d.known() {
                    Ok(Some(KnownDescriptor::Teletext(entries))) => {
                        for e in entries.iter().filter(|e| matches!(e.teletext_type, 2 | 5)) {
                            let page = PageId::from_descriptor(e.magazine, e.page).number();
                            if out.iter().any(|r: &SubtitleTrackRow| {
                                r.pid == s.pid && r.page == page && page.is_some()
                            }) {
                                continue;
                            }
                            out.push(SubtitleTrackRow {
                                kind: SubtitleKind::Teletext,
                                program,
                                pid: s.pid,
                                page,
                                channel: None,
                                language: lang(e.language),
                                hearing_impaired: e.teletext_type == 5,
                                convertible: page.is_some(),
                                composition_page: None,
                                ocr: None,
                            });
                        }
                    }
                    Ok(Some(KnownDescriptor::Subtitling(entries))) => {
                        for e in entries {
                            out.push(SubtitleTrackRow {
                                kind: SubtitleKind::DvbSubtitle,
                                program,
                                pid: s.pid,
                                page: None,
                                channel: None,
                                language: lang(e.language),
                                hearing_impaired: (0x20..=0x2F).contains(&e.subtitling_type),
                                convertible: gammity_ocr::service::models_present(),
                                composition_page: Some(e.composition_page_id),
                                ocr: None,
                            });
                        }
                    }
                    _ => {}
                }
            }
            if let Some(p) = snap.pids.iter().find(|p| p.pid == s.pid && p.captions != 0) {
                for ch in 1..=4u8 {
                    if p.captions & 1 << (ch - 1) != 0 {
                        out.push(SubtitleTrackRow {
                            kind: SubtitleKind::Cea608,
                            program,
                            pid: s.pid,
                            page: None,
                            channel: Some(ch),
                            language: None,
                            hearing_impaired: false,
                            convertible: true,
                            composition_page: None,
                            ocr: None,
                        });
                    }
                }
                if p.captions & gammity_ts::cea608::PROBE_DTVCC != 0 {
                    out.push(SubtitleTrackRow {
                        kind: SubtitleKind::Cea708,
                        program,
                        pid: s.pid,
                        page: None,
                        channel: None,
                        language: None,
                        hearing_impaired: false,
                        convertible: false,
                        composition_page: None,
                        ocr: None,
                    });
                }
            }
        }
    }
    out
}

/// State of an output from the supervisor's status.
#[must_use]
pub fn output_state(status: &OutputStatus) -> (OutputState, Option<String>) {
    match status {
        OutputStatus::Idle => (OutputState::Idle, None),
        OutputStatus::Starting => (OutputState::Starting, None),
        OutputStatus::Running => (OutputState::Running, None),
        OutputStatus::Failed { reason } => (OutputState::Failed, Some(reason.clone())),
        OutputStatus::Stopped => (OutputState::Stopped, None),
        OutputStatus::Unavailable { reason } => (OutputState::Unavailable, Some(reason.clone())),
        OutputStatus::UnsupportedCodec { reason } => {
            (OutputState::UnsupportedCodec, Some(reason.clone()))
        }
        _ => (OutputState::Idle, None),
    }
}

/// The stable mode of an input as an API object.
/// The paths of a bonded SRT input or output for the API.
pub fn bonding_info(b: &gammity_core::BondSnapshot) -> crate::dto::BondingInfo {
    crate::dto::BondingInfo {
        mode: b.mode.to_owned(),
        paths: b
            .paths
            .iter()
            .map(|p| crate::dto::BondingPathInfo {
                address: p.address.clone(),
                interface: p.interface.clone(),
                state: p.state.as_str().to_owned(),
                peer: p.peer.clone(),
                rtt_us: p.rtt_us,
                rate_kbps: p.rate_kbps,
                packets: p.packets,
                lost: p.lost,
                retransmitted: p.retransmitted,
                dropped: p.dropped,
                bytes: p.bytes,
            })
            .collect(),
    }
}

pub fn stable_info(r: &gammity_core::stable::StableReport) -> crate::dto::StableInfo {
    use gammity_core::stable::BufferState;
    use gammity_core::stable::merge::Alignment;
    crate::dto::StableInfo {
        state: match r.state() {
            BufferState::Filling => crate::dto::StableState::Filling,
            BufferState::Playing => crate::dto::StableState::Playing,
            BufferState::Holding => crate::dto::StableState::Holding,
        },
        delay_ms: u64::try_from(r.delay.as_millis()).unwrap_or(u64::MAX),
        buffer_ms: r.buffer_ms.get(),
        buffer_bytes: r.buffer_bytes.get(),
        max_bytes: r.max_bytes as u64,
        underruns: r.underruns.get(),
        stall_s: r.stall_ms.get() / 1000,
        skips: r.skips.get(),
        gaps: r.gaps.get(),
        damaged: r.damaged_units.get(),
        standby_switches: r.standby_switches.get(),
        chosen: u32::try_from(r.chosen.get()).unwrap_or(0),
        capped: r.capped(),
        untimed_packets: r.rate_timed.get(),
        sources: r
            .members
            .iter()
            .map(|m| crate::dto::StableSourceInfo {
                label: m.label.clone(),
                running: m.running(),
                alignment: match m.alignment() {
                    Alignment::Aligned => "aligned",
                    Alignment::Unaligned => "unaligned",
                    Alignment::Unknown => "unknown",
                }
                .to_owned(),
                units: m.units.get(),
                won: m.won.get(),
                cc_errors: m.cc_errors.get(),
                fetch: m.fetch.as_deref().map(fetch_info),
            })
            .collect(),
    }
}

/// The device state of a capture input as an API object.
#[must_use]
pub fn capture_info(r: &gammity_core::capture::CaptureReport) -> crate::dto::CaptureInfo {
    crate::dto::CaptureInfo {
        state: r.state.clone(),
        reason: r.reason.clone(),
        video_device: r.video_device.clone(),
        resolved_device: r.resolved_device.clone(),
        device_name: r.device_name.clone(),
        audio_device: r.audio_device.clone(),
        video: r.video.as_ref().map(|v| crate::dto::CaptureVideoInfo {
            format: v.format.clone(),
            width: v.width,
            height: v.height,
            fps: v.fps,
        }),
        audio: r.audio.as_ref().map(|a| crate::dto::CaptureAudioInfo {
            sample_rate: a.sample_rate,
            channels: a.channels,
        }),
        dropped_frames: r.dropped_frames,
        duplicated_frames: r.duplicated_frames,
        av_drift_ms: r.av_drift_ms,
        restarts: r.restarts,
        encoder: r.encoder.clone(),
        hw: r.hw.clone(),
        retry_at_ms: r.retry_at_ms,
    }
}

/// The `input.resolve` state of an input as an API object.
#[must_use]
pub fn resolve_info(s: &gammity_core::ResolveSnapshot) -> crate::dto::ResolveInfo {
    crate::dto::ResolveInfo {
        hook: s.hook.clone(),
        state: s.state.as_str().to_owned(),
        at: s.at_ms,
        expires_in_s: s.expires_in_s,
        host: s.host.clone(),
        error: s.error.clone(),
    }
}

/// The fetch figures of an input as an API object.
/// The link figures of a RIST input or output.
#[must_use]
pub fn transport_info(t: &gammity_core::stats::TransportStats) -> crate::dto::TransportInfo {
    let s = t.snapshot();
    crate::dto::TransportInfo {
        protocol: s.protocol.to_owned(),
        peers: s.peers,
        rtt_us: s.rtt_us,
        bitrate_bps: s.bitrate_bps,
        packets: s.packets,
        missing: s.missing,
        recovered: s.recovered,
        lost: s.lost,
        retransmitted: s.retransmitted,
        buffer_ms: s.buffer_ms,
        quality_hundredths: s.quality_centi,
    }
}

pub fn fetch_info(r: &gammity_core::stable::FetchReport) -> crate::dto::FetchInfo {
    crate::dto::FetchInfo {
        segments: r.segments.get(),
        segment_failures: r.segment_failures.get(),
        retries: r.retries.get(),
        refetches: r.refetches.get(),
        stuck_playlists: r.stuck_playlists.get(),
        reconnects: r.reconnects.get(),
        variant_switches: r.variant_switches.get(),
        mirrors: r
            .mirrors()
            .into_iter()
            .map(|m| crate::dto::MirrorInfo {
                host: m.label,
                up: m.up,
                score: m.score,
                successes: m.successes,
                failures: m.failures,
                active: m.active,
            })
            .collect(),
    }
}

/// The T2-MI decapsulation of a source as an API object.
pub fn t2mi_info(report: &gammity_core::T2miReport) -> crate::dto::T2miInfo {
    let s = &report.stats;
    crate::dto::T2miInfo {
        pid: report.pid,
        plp: report.plp,
        plps: report
            .plps
            .iter()
            .map(|p| crate::dto::T2miPlp {
                plp: p.plp,
                frames: p.frames,
            })
            .collect(),
        ts_packets: s.ts_packets,
        ts_errors: s.ts_errors,
        t2mi_packets: s.t2mi_packets,
        crc_errors: s.crc_errors,
        count_gaps: s.count_gaps,
        lost_packets: s.lost_t2mi_packets,
        frames: s.plp_frames,
        bad_frames: s.bad_frames + s.unsupported_frames,
        inner_packets: s.inner_packets,
    }
}

/// A client session as an API object. `bitrate_bps` is the delivery rate over the last
/// second, which only the stats hub knows.
#[must_use]
pub fn session_info(s: &SessionSnapshot, bitrate_bps: u64) -> SessionInfo {
    SessionInfo {
        id: s.id.get(),
        stream: s.stream.to_string(),
        rendition: None,
        output: s.output.to_string(),
        protocol: s.protocol.to_string(),
        // The port of a client behind a trusted proxy is unknown (0): show the address only.
        remote: s.remote.map(|r| {
            if r.port() == 0 {
                r.ip().to_string()
            } else {
                r.to_string()
            }
        }),
        ip: s.remote.map(|r| r.ip().to_string()),
        client: s.client.clone(),
        client_claimed: s.client_claimed.clone(),
        client_app: s.client_app.clone(),
        country: None,
        player: s.player.clone(),
        user_agent: s.user_agent.clone(),
        peer_info: s.peer_info.clone(),
        user: s.user.clone(),
        viewer: s.viewer.clone(),
        query: s
            .query
            .iter()
            .map(|(key, value)| SessionParam {
                key: key.clone(),
                value: value.clone(),
            })
            .collect(),
        bitrate_bps,
        started_at_ms: s
            .started_at
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        age_s: s.age.as_secs(),
        bytes_sent: s.bytes_sent,
        lag_events: s.lag_events,
        dropped_chunks: s.dropped_chunks,
    }
}

/// A config problem as an API object.
#[must_use]
pub fn problem(p: &CfgProblem) -> ConfigProblem {
    ConfigProblem {
        path: p.path.clone(),
        message: p.message.clone(),
        line: p.line.and_then(|n| u32::try_from(n).ok()),
        column: p.column.and_then(|n| u32::try_from(n).ok()),
    }
}

/// Removes credentials and the query from a URL: `https://user:pw@host/a?token=x` becomes
/// `https://host/a`. Text that is not a URL is returned as is.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}{path}")
}

/// `rtmp://host[:port]/app` of an RTMP URL: no user info, no stream name, no query.
fn rtmp_app_url(url: &str) -> String {
    let url = redact_url(url);
    let Some((scheme, rest)) = url.split_once("://") else {
        return url;
    };
    let mut parts = rest.splitn(3, '/');
    let authority = parts.next().unwrap_or_default();
    match parts.next() {
        Some(app) if !app.is_empty() => format!("{scheme}://{authority}/{app}"),
        _ => format!("{scheme}://{authority}"),
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn host_port(host: &str, port: Option<u64>) -> String {
    match port {
        Some(p) if host.contains(':') => format!("[{host}]:{p}"),
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    }
}

/// A short, secret-free description of an input or output config object (its JSON form).
#[must_use]
pub fn target_of(config: &Value) -> Option<String> {
    let kind = str_of(config, "type")?;
    let port = config.get("port").and_then(Value::as_u64);
    match kind {
        "udp" => {
            let addr = str_of(config, "address")?;
            let rtp = config.get("rtp").is_some_and(|r| r == "true" || r == true);
            let scheme = if rtp { "rtp" } else { "udp" };
            Some(format!("{scheme}://{}", host_port(addr, port)))
        }
        // The `rtsp` output has no url (players come to the RTSP server); the input has one.
        "rtsp" if config.get("url").is_none() => Some(match str_of(config, "name") {
            Some(name) => format!("rtsp path {name}"),
            None => "rtsp path".to_owned(),
        }),
        "http" | "hls" | "rtsp" | "http_push" => str_of(config, "url").map(redact_url),
        // A stream name may be the key of the server: only the server and the application.
        "rtmp" if str_of(config, "mode") == Some("listener") => {
            Some(match str_of(config, "name") {
                Some(name) => format!("rtmp listener {name}"),
                None => "rtmp listener".to_owned(),
            })
        }
        "rtmp" => str_of(config, "url").map(rtmp_app_url),
        "srt" => {
            let mode = str_of(config, "mode").unwrap_or("caller");
            let host = str_of(config, "host").unwrap_or("0.0.0.0");
            Some(format!("srt {mode} {}", host_port(host, port)))
        }
        "file" => str_of(config, "path").map(str::to_owned),
        "dvb" => {
            let adapter = str_of(config, "adapter")?;
            Some(match config.get("pnr").and_then(Value::as_u64) {
                Some(pnr) => format!("dvb://{adapter} pnr {pnr}"),
                None => format!("dvb://{adapter}"),
            })
        }
        "http_ts" => str_of(config, "path").map(str::to_owned),
        _ => str_of(config, "path").map(str::to_owned),
    }
}

/// Replaces secrets in a serialized config with `***` (references like `${env:NAME}` stay;
/// URLs lose their user info and the values of their query parameters). See
/// [`gammity_config::redact`], which also restores them when a redacted config is sent back.
pub fn redact_config(value: &mut Value) {
    gammity_config::redact::redact(value);
}

/// The API form of an input's failover health and its cause.
pub(crate) fn input_health(health: gammity_core::Health) -> (dto::InputHealth, Option<String>) {
    use gammity_core::Health;
    match health {
        Health::Stopped => (dto::InputHealth::Stopped, None),
        Health::Starting => (dto::InputHealth::Starting, None),
        Health::Healthy => (dto::InputHealth::Healthy, None),
        Health::Unhealthy(cause) => (dto::InputHealth::Unhealthy, Some(cause.as_str().to_owned())),
    }
}

/// The API form of a stream's failover state.
pub(crate) fn backup_info(status: &gammity_core::BackupStatus) -> dto::BackupInfo {
    use gammity_core::BackupMode;
    dto::BackupInfo {
        mode: status.mode.map(|m| match m {
            BackupMode::Active => dto::BackupModeInfo::Active,
            BackupMode::Passive => dto::BackupModeInfo::Passive,
            BackupMode::Disabled => dto::BackupModeInfo::Disabled,
        }),
        automatic: status.manual.is_none(),
        manual: status.manual.clone(),
        active: status.active.clone(),
        on_air: status.on_air.clone(),
        all_failed: status.all_failed,
        preparing: status.preparing,
        avoided: status
            .inputs
            .iter()
            .filter(|i| i.avoided)
            .map(|i| i.id.clone())
            .collect(),
        maintenance_target: status.maintenance_target.clone(),
        last_switch: status.last_switch.as_ref().map(|s| dto::SwitchInfo {
            from: s.from.clone(),
            to: s.to.clone(),
            reason: s.reason.clone(),
            at_ms: s.at_ms,
            measured: s.metrics.as_ref().map(switch_measured),
        }),
        fallback: None,
        external: external_info(status),
    }
}

/// The hook that set an external value, from its source label: `hook <id>` (`input.select`)
/// or `ad break (hook <id>)` (`scte35.decide`).
fn hook_of_source(source: &str) -> Option<String> {
    let rest = source
        .strip_prefix("hook ")
        .or_else(|| source.strip_prefix("ad break (hook ")?.strip_suffix(')'))?;
    (!rest.is_empty()).then(|| rest.to_owned())
}

/// What a hook asks of the failover now: a break outranks a preference, as in the controller.
fn external_info(status: &gammity_core::BackupStatus) -> Option<dto::BackupExternal> {
    if let Some(o) = &status.timed_override {
        return Some(dto::BackupExternal {
            source: dto::BackupExternalSource::Scte35,
            hook: hook_of_source(&o.source),
            prefer: Some(o.input.clone()),
            avoid: Vec::new(),
            from_ms: Some(o.from_ms),
            until_ms: o.until_ms,
            on_air: o.on_air,
        });
    }
    let p = status.preference.as_ref()?;
    Some(dto::BackupExternal {
        source: dto::BackupExternalSource::Select,
        hook: hook_of_source(&p.source),
        prefer: p.prefer.clone(),
        avoid: p.avoid.clone(),
        from_ms: None,
        until_ms: p.until_ms,
        on_air: p.on_air,
    })
}

/// The API form of the fallback in force for `stream` of `config` (see
/// [`gammity_config::fallback::resolve`]).
pub(crate) fn fallback_info(
    config: &gammity_config::model::Config,
    stream: &gammity_config::model::Stream,
) -> dto::FallbackInfo {
    use gammity_config::fallback::Origin;
    use gammity_config::model::{Fallback, Input};
    let r = gammity_config::fallback::resolve(config, stream);
    let origin = match r.origin {
        Origin::Own => "own",
        Origin::Stream => "stream",
        Origin::Global => "global",
        Origin::None => "none",
    };
    let (kind, target, text) = match (&r.fallback, r.origin) {
        (Some(f), _) => match f {
            Fallback::None => (None, None, None),
            Fallback::Image(i) => (
                Some("image"),
                i.path.clone().or_else(|| i.url.clone()),
                i.text.clone(),
            ),
            Fallback::File(file) => (Some("file"), Some(file.path.clone()), None),
            Fallback::Stream(t) => (Some("stream"), Some(t.clone()), None),
            Fallback::Gammity(g) => (
                Some("gammity"),
                Some(format!("{}/{}", g.from.join(","), g.stream)),
                None,
            ),
        },
        (None, Origin::Own) => {
            match stream
                .inputs
                .iter()
                .find(|i| Some(i.id()) == r.input_id.as_deref())
            {
                Some(Input::Image(i)) => (
                    Some("image"),
                    i.path.clone().or_else(|| i.url.clone()),
                    i.text.clone(),
                ),
                Some(Input::File(f)) => (Some("file"), Some(f.path.clone()), None),
                _ => (None, None, None),
            }
        }
        (None, _) => (None, None, None),
    };
    dto::FallbackInfo {
        origin: origin.to_owned(),
        kind: kind.map(str::to_owned),
        input: r.input_id,
        target,
        text,
        skipped: r.skipped,
    }
}

/// The API form of a switch measurement.
pub(crate) fn switch_measured(m: &gammity_core::SwitchMetrics) -> dto::SwitchMeasured {
    dto::SwitchMeasured {
        cause: m.cause.to_owned(),
        gap_ms: m.gap_ms(),
        keyframe_aligned: m.keyframe_aligned,
        wait_ms: m.wait_ms,
    }
}

/// Failover state of a stream that does not run.
pub(crate) fn empty_backup() -> dto::BackupInfo {
    backup_info(&gammity_core::BackupStatus::default())
}

/// The API form of a stream event.
pub(crate) fn stream_event(e: &gammity_core::StreamEvent) -> dto::StreamEventInfo {
    dto::StreamEventInfo {
        stream: e.stream.to_string(),
        part: None,
        kind: e.kind.as_str().to_owned(),
        input: e.input.clone(),
        from: e.from.clone(),
        reason: e.reason.clone(),
        at_ms: e.at_ms,
        scte35: None,
        switch: e.switch.as_ref().map(switch_measured),
    }
}

/// `info` told in the words of the operator (AD-75): the event of a part of a stream that is
/// transcoded inline is of the stream, with the part it is about; the internal id of an
/// inline transcoder in `input` is replaced by the part `transcode`. `None` for an event about
/// the generated input of a rendition, which is not told.
pub(crate) fn scope_event(
    mut info: dto::StreamEventInfo,
    facade: &crate::inline_facade::Facade,
) -> Option<dto::StreamEventInfo> {
    if let Some(scope) = facade.event_scope(&info.stream, info.input.as_deref()) {
        if scope.internal {
            return None;
        }
        info.stream = scope.stream;
        info.part = Some(scope.part);
        if scope.drop_input {
            info.input = None;
        }
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_hook_is_read_from_the_label_of_the_source() {
        assert_eq!(hook_of_source("hook noc").as_deref(), Some("noc"));
        assert_eq!(
            hook_of_source("ad break (hook breaks)").as_deref(),
            Some("breaks")
        );
        for none in ["", "hook ", "ad break (hook )", "ad break", "manual"] {
            assert_eq!(hook_of_source(none), None, "{none:?}");
        }
    }

    #[test]
    fn a_break_outranks_a_preference_in_the_external_state() {
        use gammity_core::{BackupStatus, OverrideStatus, PreferenceStatus};
        assert!(external_info(&BackupStatus::default()).is_none());
        let preference = PreferenceStatus {
            source: "hook noc".to_owned(),
            prefer: Some("backup".to_owned()),
            avoid: vec!["main".to_owned()],
            until_ms: 5_000,
            on_air: true,
        };
        let mut status = BackupStatus {
            preference: Some(preference),
            ..BackupStatus::default()
        };
        let e = external_info(&status).unwrap();
        assert_eq!(e.source, dto::BackupExternalSource::Select);
        assert_eq!(e.hook.as_deref(), Some("noc"));
        assert_eq!(e.prefer.as_deref(), Some("backup"));
        assert_eq!(e.avoid, ["main"]);
        assert_eq!((e.from_ms, e.until_ms, e.on_air), (None, 5_000, true));

        status.timed_override = Some(OverrideStatus {
            source: "ad break (hook breaks)".to_owned(),
            input: "slate".to_owned(),
            from_ms: 1_000,
            until_ms: 2_000,
            on_air: false,
        });
        let e = external_info(&status).unwrap();
        assert_eq!(e.source, dto::BackupExternalSource::Scte35);
        assert_eq!(e.hook.as_deref(), Some("breaks"));
        assert_eq!(e.prefer.as_deref(), Some("slate"));
        assert!(e.avoid.is_empty());
        assert_eq!(
            (e.from_ms, e.until_ms, e.on_air),
            (Some(1_000), 2_000, false)
        );
    }

    #[test]
    fn subtitle_tracks_of_the_fixture() {
        use gammity_core::analyzer::{Analyzer, AnalyzerHandle};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/subtitles_spts.ts");
        let data = std::fs::read(path).unwrap();
        let h = AnalyzerHandle::new();
        let mut a = Analyzer::new(h.clone());
        let start = tokio::time::Instant::now();
        a.feed(&data, start);
        a.tick(start + std::time::Duration::from_secs(2));
        let rows = subtitle_tracks(&h.snapshot());
        #[allow(clippy::type_complexity)]
        let kinds: Vec<(
            SubtitleKind,
            u16,
            Option<u16>,
            Option<u8>,
            Option<&str>,
            bool,
        )> = rows
            .iter()
            .map(|r| {
                (
                    r.kind,
                    r.pid,
                    r.page,
                    r.channel,
                    r.language.as_deref(),
                    r.convertible,
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                (SubtitleKind::Cea608, 0x100, None, Some(1), None, true),
                (
                    SubtitleKind::Teletext,
                    0x102,
                    Some(888),
                    None,
                    Some("nld"),
                    true
                ),
                (
                    SubtitleKind::DvbSubtitle,
                    0x103,
                    None,
                    None,
                    Some("nld"),
                    false
                ),
            ]
        );
    }

    #[test]
    fn urls_lose_credentials_and_query() {
        assert_eq!(
            redact_url("https://user:pw@host.example:8443/live/a.ts?token=abc#x"),
            "https://host.example:8443/live/a.ts"
        );
        assert_eq!(redact_url("http://h/p"), "http://h/p");
        assert_eq!(redact_url("not a url"), "not a url");
    }

    #[test]
    fn config_secrets_are_redacted() {
        let mut v = json!({
            "auth": {
                "play": { "other": "x" },
                "backends": [{ "type": "flussonic", "id": "m", "url": "https://portal/check?key=portal-key",
                               "query": { "api_key": "query-key" } }]
            },
            "users": [{ "name": "a", "password_hash": "$argon2id$..." }],
            "streams": [{ "inputs": [
                { "type": "http", "url": "https://u:p@h/x?a=1", "headers": { "Authorization": "Bearer abc", "X": "${env:X}" } },
                { "type": "srt", "passphrase": "${env:SRT}" }
            ]}]
        });
        redact_config(&mut v);
        assert_eq!(v["auth"]["play"]["other"], "x");
        assert_eq!(v["users"][0]["password_hash"], REDACTED);
        let http = &v["streams"][0]["inputs"][0];
        assert_eq!(http["url"], "https://***@h/x?a=***");
        assert_eq!(v["auth"]["backends"][0]["query"]["api_key"], REDACTED);
        assert_eq!(
            v["auth"]["backends"][0]["url"],
            "https://portal/check?key=***"
        );
        assert_eq!(http["headers"]["Authorization"], REDACTED);
        assert_eq!(http["headers"]["X"], "${env:X}");
        assert_eq!(v["streams"][0]["inputs"][1]["passphrase"], "${env:SRT}");
        let text = v.to_string();
        for secret in ["Bearer abc", "u:p", "portal-key", "query-key"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
    }

    #[test]
    fn targets_are_short_descriptions() {
        assert_eq!(
            target_of(&json!({"type":"udp","address":"239.1.1.1","port":5000})).as_deref(),
            Some("udp://239.1.1.1:5000")
        );
        assert_eq!(
            target_of(&json!({"type":"udp","address":"::1","port":5000,"rtp":true})).as_deref(),
            Some("rtp://[::1]:5000")
        );
        assert_eq!(
            target_of(&json!({"type":"http","url":"http://u:p@h/x?t=1"})).as_deref(),
            Some("http://h/x")
        );
        assert_eq!(
            target_of(&json!({"type":"rtsp","url":"rtsp://admin:pw@cam:554/s1?token=x"}))
                .as_deref(),
            Some("rtsp://cam:554/s1")
        );
        assert_eq!(
            target_of(&json!({"type":"rtmp","url":"rtmps://u:p@live.example.com:443/app/SECRET-key?key=1"}))
                .as_deref(),
            Some("rtmps://live.example.com:443/app")
        );
        assert_eq!(
            target_of(&json!({"type":"srt","mode":"listener","port":9000})).as_deref(),
            Some("srt listener 0.0.0.0:9000")
        );
        assert_eq!(
            target_of(&json!({"type":"file","path":"a.ts"})).as_deref(),
            Some("a.ts")
        );
    }
}
