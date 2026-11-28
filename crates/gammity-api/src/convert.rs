//! Conversions from runtime and config types to the API's data types.

use std::collections::HashMap;

use gammity_config::ConfigProblem as CfgProblem;
use gammity_core::analyzer::PsiSnapshot;
use gammity_core::{AnalyzerSnapshot, OutputStatus, SessionSnapshot};
use gammity_ts::{Codec, StreamKind};
use serde_json::Value;

use crate::dto;
use crate::dto::{
    AnalyzerInfo, ConfigProblem, EsRow, OutputState, PcrInfo, PidKind, PidRow, ProgramRow, PsiTree,
    SessionInfo, SessionParam,
};

/// Placeholder for a redacted secret.
pub const REDACTED: &str = "***";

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
        psi: if include_psi {
            snap.psi.as_deref().and_then(psi_tree)
        } else {
            None
        },
    }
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
        _ => (OutputState::Idle, None),
    }
}

/// A client session as an API object. `bitrate_bps` is the delivery rate over the last
/// second, which only the stats hub knows.
#[must_use]
pub fn session_info(s: &SessionSnapshot, bitrate_bps: u64) -> SessionInfo {
    SessionInfo {
        id: s.id.get(),
        stream: s.stream.to_string(),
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
        user_agent: s.user_agent.clone(),
        peer_info: s.peer_info.clone(),
        user: s.user.clone(),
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
        "http" | "hls" => str_of(config, "url").map(redact_url),
        "srt" => {
            let mode = str_of(config, "mode").unwrap_or("caller");
            let host = str_of(config, "host").unwrap_or("0.0.0.0");
            Some(format!("srt {mode} {}", host_port(host, port)))
        }
        "file" => str_of(config, "path").map(str::to_owned),
        "http_ts" => str_of(config, "path").map(str::to_owned),
        _ => str_of(config, "path").map(str::to_owned),
    }
}

/// Whether a JSON key holds a secret.
fn secret_key(key: &str) -> bool {
    matches!(
        key,
        "passphrase" | "token_secret" | "password" | "password_hash" | "token" | "token_hash"
    )
}

fn redact_string(value: &mut Value) {
    // A reference to an environment variable is not a secret; the value it resolves to is.
    if let Value::String(s) = value
        && !(s.starts_with("${env:") && s.ends_with('}'))
    {
        *s = REDACTED.to_owned();
    }
}

/// Replaces secrets in a serialized config with `***` (references like `${env:NAME}` stay).
pub fn redact_config(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if secret_key(key) {
                    redact_string(v);
                } else if key == "headers" {
                    if let Value::Object(headers) = v {
                        headers.values_mut().for_each(redact_string);
                    }
                } else if key == "url" {
                    if let Value::String(s) = v {
                        *s = redact_url_keep_path(s);
                    }
                } else {
                    redact_config(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_config),
        _ => {}
    }
}

/// Like [`redact_url`] but keeps the query (it is part of the configured address), replacing
/// only the user info.
fn redact_url_keep_path(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    match authority.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{REDACTED}@{host}{tail}"),
        None => url.to_owned(),
    }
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
        last_switch: status.last_switch.as_ref().map(|s| dto::SwitchInfo {
            from: s.from.clone(),
            to: s.to.clone(),
            reason: s.reason.clone(),
            at_ms: s.at_ms,
        }),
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
        kind: e.kind.as_str().to_owned(),
        input: e.input.clone(),
        from: e.from.clone(),
        reason: e.reason.clone(),
        at_ms: e.at_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            "auth": { "play": { "token_secret": "hunter2", "other": "x" } },
            "users": [{ "name": "a", "password_hash": "$argon2id$..." }],
            "streams": [{ "inputs": [
                { "type": "http", "url": "https://u:p@h/x?a=1", "headers": { "Authorization": "Bearer abc", "X": "${env:X}" } },
                { "type": "srt", "passphrase": "${env:SRT}" }
            ]}]
        });
        redact_config(&mut v);
        assert_eq!(v["auth"]["play"]["token_secret"], REDACTED);
        assert_eq!(v["auth"]["play"]["other"], "x");
        assert_eq!(v["users"][0]["password_hash"], REDACTED);
        let http = &v["streams"][0]["inputs"][0];
        assert_eq!(http["url"], "https://***@h/x?a=1");
        assert_eq!(http["headers"]["Authorization"], REDACTED);
        assert_eq!(http["headers"]["X"], "${env:X}");
        assert_eq!(v["streams"][0]["inputs"][1]["passphrase"], "${env:SRT}");
        let text = v.to_string();
        assert!(!text.contains("hunter2") && !text.contains("Bearer abc") && !text.contains("u:p"));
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
            target_of(&json!({"type":"srt","mode":"listener","port":9000})).as_deref(),
            Some("srt listener 0.0.0.0:9000")
        );
        assert_eq!(
            target_of(&json!({"type":"file","path":"a.ts"})).as_deref(),
            Some("a.ts")
        );
    }
}
