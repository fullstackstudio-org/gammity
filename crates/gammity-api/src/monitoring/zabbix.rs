//! Zabbix exporter: the Zabbix sender protocol to a trapper port (10051 by default).
//!
//! The host in Zabbix needs *Zabbix trapper* items with the keys below (or a template with
//! the discovery rules `gammity.streams.discovery`, `gammity.inputs.discovery` and
//! `gammity.outputs.discovery`, which this exporter pushes as well). Values are pushed every
//! `interval_s`; a push that fails is logged once and tried again at the next interval.
//!
//! Keys: `gammity.uptime`, `gammity.sessions`, `gammity.streams`, `gammity.streams.onair`,
//! `gammity.in_bps`, `gammity.out_bps`, `gammity.process.cpu_seconds`,
//! `gammity.process.rss_bytes`, `gammity.process.threads`, `gammity.process.open_fds`;
//! per stream `gammity.stream.<item>[<stream>]` with `onair`, `status`, `input_bps`,
//! `output_bps`, `cc_errors`, `pes_errors`, `pcr_errors`, `sessions`, `failovers`, and for
//! streams with quality monitoring `quality` (the state) and `quality_incidents`;
//! per input `gammity.input.<item>[<stream>,<input>]` with `up`, `bitrate_bps`, `health`,
//! `cc_errors`; per output `gammity.output.<item>[<stream>,<output>]` with `state`, `bytes`,
//! `dropped_chunks`.

use std::time::Duration;

use gammity_config::model::ZabbixExporter;
use serde::Serialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::FailureLog;
use crate::ApiState;
use crate::snapshot::{self, Snapshot};

/// Items per packet.
const BATCH: usize = 1000;
/// Largest answer read.
const MAX_ANSWER: u64 = 64 * 1024;

fn name<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The `(key, value)` pairs for one reading.
#[must_use]
pub fn items(snap: &Snapshot) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |key: String, value: String| out.push((key, value));
    let sys = &snap.system;
    add("gammity.uptime".into(), sys.uptime_s.to_string());
    add("gammity.sessions".into(), sys.sessions.to_string());
    add("gammity.streams".into(), sys.streams.to_string());
    add(
        "gammity.streams.onair".into(),
        sys.streams_onair.to_string(),
    );
    add("gammity.in_bps".into(), sys.in_bps.to_string());
    add("gammity.out_bps".into(), sys.out_bps.to_string());
    if let Some(v) = sys.cpu_seconds {
        add("gammity.process.cpu_seconds".into(), v.to_string());
    }
    if let Some(v) = sys.rss_bytes {
        add("gammity.process.rss_bytes".into(), v.to_string());
    }
    if let Some(v) = sys.threads {
        add("gammity.process.threads".into(), v.to_string());
    }
    if let Some(v) = sys.open_fds {
        add("gammity.process.open_fds".into(), v.to_string());
    }

    let streams: Vec<_> = snap
        .streams
        .iter()
        .map(|s| json!({ "{#STREAM}": s.id }))
        .collect();
    let inputs: Vec<_> = snap
        .streams
        .iter()
        .flat_map(|s| {
            s.inputs
                .iter()
                .map(move |i| json!({ "{#STREAM}": s.id, "{#INPUT}": i.id }))
        })
        .collect();
    let outputs: Vec<_> = snap
        .streams
        .iter()
        .flat_map(|s| {
            s.outputs
                .iter()
                .map(move |o| json!({ "{#STREAM}": s.id, "{#OUTPUT}": o.id }))
        })
        .collect();
    add(
        "gammity.streams.discovery".into(),
        json!({ "data": streams }).to_string(),
    );
    add(
        "gammity.inputs.discovery".into(),
        json!({ "data": inputs }).to_string(),
    );
    add(
        "gammity.outputs.discovery".into(),
        json!({ "data": outputs }).to_string(),
    );

    for s in &snap.streams {
        let k = |item: &str| format!("gammity.stream.{item}[{}]", s.id);
        add(k("onair"), u8::from(s.onair()).to_string());
        add(k("status"), name(&s.status));
        add(k("input_bps"), s.input_bps.to_string());
        add(k("output_bps"), s.output_bps.to_string());
        add(k("sessions"), s.session_count().to_string());
        add(k("failovers"), s.failovers.to_string());
        if let Some(q) = &s.quality {
            add(k("quality"), name(&q.state));
            let n =
                q.incidents.black + q.incidents.freeze + q.incidents.silence + q.incidents.loudness;
            add(k("quality_incidents"), n.to_string());
        }
        if let Some(e) = s.errors {
            add(k("cc_errors"), e.cc.to_string());
            add(k("pes_errors"), e.pes.to_string());
            add(k("pcr_errors"), e.pcr.to_string());
        }
        for i in &s.inputs {
            let k = |item: &str| format!("gammity.input.{item}[{},{}]", s.id, i.id);
            add(k("up"), u8::from(i.up).to_string());
            add(k("bitrate_bps"), i.bitrate_bps.to_string());
            add(k("health"), name(&i.health));
            if let Some(e) = i.errors {
                add(k("cc_errors"), e.cc.to_string());
            }
        }
        for o in &s.outputs {
            let k = |item: &str| format!("gammity.output.{item}[{},{}]", s.id, o.id);
            add(k("state"), name(&o.state));
            if let Some((bytes, dropped, _)) = o.counters {
                add(k("bytes"), bytes.to_string());
                add(k("dropped_chunks"), dropped.to_string());
            }
        }
    }
    out
}

/// A sender packet: `ZBXD\x01`, the length (little-endian u64) and the JSON request.
#[must_use]
pub fn packet(host: &str, items: &[(String, String)]) -> Vec<u8> {
    let data: Vec<_> = items
        .iter()
        .map(|(key, value)| json!({ "host": host, "key": key, "value": value }))
        .collect();
    let body = json!({ "request": "sender data", "data": data }).to_string();
    let mut out = Vec::with_capacity(13 + body.len());
    out.extend_from_slice(b"ZBXD\x01");
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body.as_bytes());
    out
}

/// What the server said about a push: `Ok(info)` or the problem.
fn check_answer(raw: &[u8]) -> Result<String, String> {
    let body = raw
        .strip_prefix(b"ZBXD\x01")
        .and_then(|r| r.get(8..))
        .ok_or("the answer is not a Zabbix packet")?;
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "the answer is not JSON".to_owned())?;
    let info = v["info"].as_str().unwrap_or_default().to_owned();
    if v["response"] == "success" {
        Ok(info)
    } else {
        Err(format!("the server answered {v}"))
    }
}

async fn push(address: &str, timeout: Duration, packet: &[u8]) -> Result<String, String> {
    let work = async {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .map_err(|e| format!("cannot connect to {address}: {e}"))?;
        stream
            .write_all(packet)
            .await
            .map_err(|e| format!("cannot send: {e}"))?;
        let mut answer = Vec::new();
        stream
            .take(MAX_ANSWER)
            .read_to_end(&mut answer)
            .await
            .map_err(|e| format!("cannot read the answer: {e}"))?;
        check_answer(&answer)
    };
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| format!("no answer from {address} within {timeout:?}"))?
}

/// `host:port` with the default trapper port when none is given.
fn with_port(address: &str) -> String {
    let has_port = address.rsplit_once(':').is_some_and(|(h, p)| {
        !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && !h.ends_with(':')
    });
    if has_port {
        address.to_owned()
    } else {
        format!("{address}:10051")
    }
}

pub(super) async fn run(cfg: ZabbixExporter, api: ApiState, cancel: CancellationToken) {
    let address = with_port(&cfg.address);
    let timeout = Duration::from_secs(u64::from(cfg.timeout_s));
    let mut tick = tokio::time::interval(Duration::from_secs(u64::from(cfg.interval_s)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut log = FailureLog::default();
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let all = items(&snapshot::collect(&api));
        let mut result = Ok(());
        for chunk in all.chunks(BATCH) {
            let data = packet(&cfg.host, chunk);
            let sent = tokio::select! {
                () = cancel.cancelled() => return,
                r = push(&address, timeout, &data) => r,
            };
            match sent {
                Ok(info) => {
                    tracing::debug!(exporter = %cfg.id, "zabbix: {info}");
                    if info.contains("failed: ") && !info.contains("failed: 0;") {
                        tracing::debug!(
                            exporter = %cfg.id,
                            "zabbix did not accept every item (missing trapper items?): {info}"
                        );
                    }
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        match result {
            Ok(()) => log.succeeded(&cfg.id, "Zabbix push"),
            Err(e) => log.failed(&cfg.id, "Zabbix push", &e),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn packets_have_the_sender_header() {
        let p = packet(
            "gammity-1",
            &[("gammity.uptime".to_owned(), "5".to_owned())],
        );
        assert_eq!(&p[..5], b"ZBXD\x01");
        let len = u64::from_le_bytes(p[5..13].try_into().unwrap());
        assert_eq!(len as usize, p.len() - 13);
        let v: serde_json::Value = serde_json::from_slice(&p[13..]).unwrap();
        assert_eq!(v["request"], "sender data");
        assert_eq!(v["data"][0]["host"], "gammity-1");
        assert_eq!(v["data"][0]["key"], "gammity.uptime");
        assert_eq!(v["data"][0]["value"], "5");
    }

    #[test]
    fn the_default_port_is_added() {
        assert_eq!(with_port("zbx.example.net"), "zbx.example.net:10051");
        assert_eq!(with_port("zbx.example.net:10052"), "zbx.example.net:10052");
        assert_eq!(with_port("127.0.0.1"), "127.0.0.1:10051");
    }

    #[test]
    fn answers_are_checked() {
        let body = br#"{"response":"success","info":"processed: 2; failed: 0; total: 2"}"#;
        let mut raw = b"ZBXD\x01".to_vec();
        raw.extend_from_slice(&(body.len() as u64).to_le_bytes());
        raw.extend_from_slice(body);
        assert!(check_answer(&raw).unwrap().starts_with("processed: 2"));
        assert!(check_answer(b"garbage").is_err());
    }
}
