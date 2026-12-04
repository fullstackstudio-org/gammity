//! InfluxDB exporter: line protocol over HTTP, `/api/v2/write` or the 1.x `/write`.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::{InfluxApi, InfluxExporter};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{FailureLog, http_client, pct};
use crate::ApiState;
use crate::dto::SessionRecord;
use crate::session_stats::SessionEvent;
use crate::session_stats::record::parse_rfc3339;
use crate::snapshot::{self, Snapshot};

/// Most ended sessions kept for the next write while InfluxDB is unreachable.
const MAX_PENDING_SESSIONS: usize = 50_000;

/// The `gammity_session` lines of ended sessions: one point per session at the moment it
/// ended, with the stream, protocol, output, user and end reason as tags and the duration,
/// the bytes and the record id as fields. The client address is not exported.
#[must_use]
pub fn session_lines<'a>(
    records: impl IntoIterator<Item = &'a SessionRecord>,
    global: &BTreeMap<String, String>,
) -> String {
    let mut out = String::new();
    for r in records {
        let ended_ms = parse_rfc3339(&r.ended_at).unwrap_or(0).max(0);
        line(
            &mut out,
            "gammity_session",
            global,
            &[
                ("stream", &r.stream),
                ("protocol", &r.protocol),
                ("output", &r.output),
                ("user", r.user.as_deref().unwrap_or("")),
                ("end_reason", &r.end_reason),
            ],
            &[
                ("duration_s", int(r.duration_s)),
                ("bytes", int(r.bytes)),
                ("session_id", field_str(&r.id)),
            ],
            u128::try_from(ended_ms).unwrap_or(0) * 1_000_000,
        );
    }
    out
}

/// A tag key, tag value or field key: `,`, `=` and spaces are escaped.
fn esc_tag(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace(',', "\\,")
        .replace('=', "\\=")
        .replace(' ', "\\ ")
}

fn esc_measurement(v: &str) -> String {
    v.replace(',', "\\,").replace(' ', "\\ ")
}

/// A string field value, quoted.
fn field_str(v: &str) -> String {
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The snake_case name of an enum.
fn name<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// One line: measurement, tags, fields, timestamp.
fn line(
    out: &mut String,
    measurement: &str,
    global: &BTreeMap<String, String>,
    tags: &[(&str, &str)],
    fields: &[(&str, String)],
    ts_ns: u128,
) {
    if fields.is_empty() {
        return;
    }
    out.push_str(&esc_measurement(measurement));
    let mut all: Vec<(String, String)> = global
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .chain(tags.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    // Influx wants tags sorted by key for the best write performance.
    all.sort();
    for (k, v) in &all {
        let _ = write!(out, ",{}={}", esc_tag(k), esc_tag(v));
    }
    out.push(' ');
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{}={v}", esc_tag(k));
    }
    let _ = writeln!(out, " {ts_ns}");
}

fn int(v: impl Into<u64>) -> String {
    format!("{}i", v.into())
}

/// The line protocol body for one reading. `ts_ns` is the timestamp of every point.
#[must_use]
pub fn line_protocol(snap: &Snapshot, global: &BTreeMap<String, String>, ts_ns: u128) -> String {
    let mut out = String::with_capacity(4096);
    let sys = &snap.system;
    let mut fields = vec![
        ("uptime_s", int(sys.uptime_s)),
        ("streams", int(sys.streams as u64)),
        ("streams_onair", int(sys.streams_onair)),
        ("sessions", int(sys.sessions as u64)),
        ("in_bps", int(sys.in_bps)),
        ("out_bps", int(sys.out_bps)),
    ];
    if let Some(v) = sys.cpu_seconds {
        fields.push(("cpu_seconds", format!("{v}")));
    }
    if let Some(v) = sys.rss_bytes {
        fields.push(("rss_bytes", int(v)));
    }
    if let Some(v) = sys.threads {
        fields.push(("threads", int(v)));
    }
    if let Some(v) = sys.open_fds {
        fields.push(("open_fds", int(v)));
    }
    line(&mut out, "gammity_system", global, &[], &fields, ts_ns);

    for s in &snap.streams {
        let mut fields = vec![
            ("onair", int(u8::from(s.onair()))),
            ("status", field_str(&name(&s.status))),
            ("input_bitrate_bps", int(s.input_bps)),
            ("output_bitrate_bps", int(s.output_bps)),
            ("sessions", int(s.session_count() as u64)),
            ("failovers", int(s.failovers)),
        ];
        if let Some(e) = s.errors {
            fields.push(("cc_errors", int(e.cc)));
            fields.push(("pes_errors", int(e.pes)));
            fields.push(("pcr_errors", int(e.pcr)));
        }
        if let Some(v) = s.scrambled {
            fields.push(("scrambled", int(u8::from(v))));
        }
        if let Some(v) = s.active_priority {
            fields.push(("active_input_priority", int(v)));
        }
        if let Some(q) = &s.quality {
            fields.push(("quality", field_str(&name(&q.state))));
            fields.push((
                "quality_incidents",
                int(q.incidents.black
                    + q.incidents.freeze
                    + q.incidents.silence
                    + q.incidents.loudness),
            ));
        }
        line(
            &mut out,
            "gammity_stream",
            global,
            &[("stream", &s.id)],
            &fields,
            ts_ns,
        );
        if let Some(q) = &s.quality {
            for (pid, m, st, i) in &q.loudness {
                let fields: Vec<(&str, String)> = [
                    ("momentary_lufs", m),
                    ("short_term_lufs", st),
                    ("integrated_lufs", i),
                ]
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k, format!("{v}"))))
                .collect();
                if fields.is_empty() {
                    continue;
                }
                let pid = pid.to_string();
                line(
                    &mut out,
                    "gammity_stream_loudness",
                    global,
                    &[("stream", &s.id), ("pid", &pid)],
                    &fields,
                    ts_ns,
                );
            }
        }
        for (protocol, n) in &s.sessions {
            line(
                &mut out,
                "gammity_stream_sessions",
                global,
                &[("stream", &s.id), ("protocol", protocol.as_str())],
                &[("sessions", int(*n as u64))],
                ts_ns,
            );
        }
        for i in &s.inputs {
            let mut fields = vec![
                ("up", int(u8::from(i.up))),
                ("bitrate_bps", int(i.bitrate_bps)),
                ("health", field_str(&name(&i.health))),
            ];
            if let Some(e) = i.errors {
                fields.push(("cc_errors", int(e.cc)));
                fields.push(("pes_errors", int(e.pes)));
                fields.push(("pcr_errors", int(e.pcr)));
            }
            line(
                &mut out,
                "gammity_input",
                global,
                &[("stream", &s.id), ("input", &i.id)],
                &fields,
                ts_ns,
            );
        }
        for o in &s.outputs {
            let mut fields = vec![("state", field_str(&name(&o.state)))];
            if let Some((bytes, dropped, failures)) = o.counters {
                fields.push(("bytes", int(bytes)));
                fields.push(("dropped_chunks", int(dropped)));
                fields.push(("failures", int(failures)));
            }
            line(
                &mut out,
                "gammity_output",
                global,
                &[("stream", &s.id), ("output", &o.id)],
                &fields,
                ts_ns,
            );
        }
    }
    out
}

/// The write URL of the exporter.
fn write_url(cfg: &InfluxExporter) -> String {
    let base = cfg.url.trim_end_matches('/');
    match cfg.api {
        InfluxApi::V2 => format!(
            "{base}/api/v2/write?org={}&bucket={}&precision=ns",
            pct(cfg.org.as_deref().unwrap_or_default()),
            pct(cfg.bucket.as_deref().unwrap_or_default()),
        ),
        InfluxApi::V1 => format!(
            "{base}/write?db={}&precision=ns",
            pct(cfg.database.as_deref().unwrap_or_default()),
        ),
    }
}

pub(super) async fn run(cfg: InfluxExporter, api: ApiState, cancel: CancellationToken) {
    let id = cfg.id.clone();
    let client = match http_client(Duration::from_secs(u64::from(cfg.timeout_s))) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(exporter = %id, "{e}");
            return;
        }
    };
    let token = match cfg.token.as_ref().map(gammity_config::Secret::resolve) {
        Some(Ok(t)) => Some(t.into_owned()),
        Some(Err(e)) => {
            tracing::error!(exporter = %id, "token: {e}; the exporter does not start");
            return;
        }
        None => None,
    };
    let password = match cfg.password.as_ref().map(gammity_config::Secret::resolve) {
        Some(Ok(p)) => Some(p.into_owned()),
        Some(Err(e)) => {
            tracing::error!(exporter = %id, "password: {e}; the exporter does not start");
            return;
        }
        None => None,
    };
    let url = write_url(&cfg);
    let mut tick = tokio::time::interval(Duration::from_secs(u64::from(cfg.interval_s)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut log = FailureLog::default();
    // Ended sessions wait here until a write went through.
    let mut sessions = api.session_stats().subscribe();
    let mut pending: VecDeque<Arc<SessionRecord>> = VecDeque::new();
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        loop {
            match sessions.try_recv() {
                Ok(SessionEvent::Ended(r)) => {
                    if pending.len() >= MAX_PENDING_SESSIONS {
                        pending.pop_front();
                    }
                    pending.push_back(r);
                }
                Ok(SessionEvent::Started(_)) => {}
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                    tracing::warn!(exporter = %id, missed = n, "InfluxDB missed ended sessions");
                }
                Err(_) => break,
            }
        }
        let sent = pending.len();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut body = line_protocol(&snapshot::collect(&api), &cfg.tags, ts);
        body.push_str(&session_lines(pending.iter().map(|r| &**r), &cfg.tags));
        let mut request = client.post(&url).body(body);
        if let Some(t) = &token {
            request = request.header(reqwest::header::AUTHORIZATION, format!("Token {t}"));
        }
        if let Some(u) = &cfg.username {
            request = request.basic_auth(u, password.as_deref());
        }
        let result = tokio::select! {
            () = cancel.cancelled() => return,
            r = request.send() => r,
        };
        match result {
            Ok(r) if r.status().is_success() => {
                pending.drain(..sent.min(pending.len()));
                log.succeeded(&id, "InfluxDB write");
            }
            Ok(r) => log.failed(&id, "InfluxDB write", &format!("HTTP {}", r.status())),
            Err(e) => log.failed(&id, "InfluxDB write", &e.without_url().to_string()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn escaping_follows_the_line_protocol() {
        assert_eq!(esc_tag("a b,c=d"), "a\\ b\\,c\\=d");
        assert_eq!(esc_measurement("m,n o"), "m\\,n\\ o");
        assert_eq!(field_str("say \"hi\"\\"), "\"say \\\"hi\\\"\\\\\"");
    }

    #[test]
    fn an_ended_session_is_a_point_at_its_end() {
        let r = SessionRecord {
            id: "1795865000000-7".into(),
            stream: "news".into(),
            rendition: None,
            stream_name: None,
            output: "ts".into(),
            protocol: "hls".into(),
            user: Some("ann smith".into()),
            ip: Some("203.0.113.9".into()),
            user_agent: Some("VLC".into()),
            started_at: "2026-11-28T11:23:20.000Z".into(),
            ended_at: "2026-11-28T11:24:55.400Z".into(),
            duration_s: 95,
            bytes: 1234,
            end_reason: "timeout".into(),
            viewer: None,
            client: None,
            client_claimed: None,
            client_app: None,
            country: None,
        };
        let text = session_lines([&r], &BTreeMap::new());
        assert_eq!(
            text,
            "gammity_session,end_reason=timeout,output=ts,protocol=hls,stream=news,user=ann\\ smith duration_s=95i,bytes=1234i,session_id=\"1795865000000-7\" 1795865095400000000\n"
        );
        assert!(!text.contains("203.0.113.9"));
        assert!(!text.contains("VLC"));
        // Without a user the tag is left out.
        let mut anonymous = r;
        anonymous.user = None;
        assert!(!session_lines([&anonymous], &BTreeMap::new()).contains("user="));
    }

    #[test]
    fn a_line_has_sorted_tags_and_skips_empty_ones() {
        let mut out = String::new();
        let mut global = BTreeMap::new();
        global.insert("site".to_owned(), "head end".to_owned());
        global.insert("empty".to_owned(), String::new());
        line(
            &mut out,
            "m",
            &global,
            &[("stream", "a")],
            &[("v", "1i".to_owned())],
            5,
        );
        assert_eq!(out, "m,site=head\\ end,stream=a v=1i 5\n");
    }
}
