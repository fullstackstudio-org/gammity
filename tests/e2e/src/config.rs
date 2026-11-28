//! Builders for the JSON config fragments the scenarios use.

use serde_json::{Value, json};

use crate::process::fixture_path;

/// What the processing stage of a scenario does to the stream, and what the checks must
/// therefore expect in the output.
#[derive(Debug, Clone, Default)]
pub struct Transform {
    /// Select this program from an MPTS (`pnr` on the input).
    pub pnr: Option<u16>,
    /// The program the output must carry when it is not `pnr`: without `pnr` an MPTS input
    /// yields its first program.
    pub expect_pnr: Option<u16>,
    /// PIDs to drop (`processing.drop_pids`).
    pub drop: Vec<u16>,
    /// PIDs to renumber, `(from, to)` (`processing.pid_map`).
    pub remap: Vec<(u16, u16)>,
}

impl Transform {
    /// No processing.
    pub fn none() -> Self {
        Self::default()
    }

    /// Drop these PIDs.
    pub fn dropping(pids: &[u16]) -> Self {
        Self {
            drop: pids.to_vec(),
            ..Self::default()
        }
    }

    /// Renumber these PIDs.
    pub fn remapping(map: &[(u16, u16)]) -> Self {
        Self {
            remap: map.to_vec(),
            ..Self::default()
        }
    }

    /// Select a program of an MPTS.
    pub fn program(pnr: u16) -> Self {
        Self {
            pnr: Some(pnr),
            ..Self::default()
        }
    }

    /// The program the output carries, `None` for "the only one" (an SPTS source).
    pub fn expected_pnr(&self) -> Option<u16> {
        self.pnr.or(self.expect_pnr)
    }

    /// The output PID for a source PID.
    pub fn map_pid(&self, pid: u16) -> u16 {
        self.remap
            .iter()
            .find(|(from, _)| *from == pid)
            .map_or(pid, |(_, to)| *to)
    }

    fn processing(&self) -> Value {
        let mut p = serde_json::Map::new();
        if !self.drop.is_empty() {
            p.insert("drop_pids".into(), json!(self.drop));
        }
        if !self.remap.is_empty() {
            let map: Vec<Value> = self
                .remap
                .iter()
                .map(|(from, to)| json!({ "from": from, "to": to }))
                .collect();
            p.insert("pid_map".into(), Value::Array(map));
        }
        Value::Object(p)
    }
}

/// One stream with one input, the given outputs and the processing of `transform`.
pub fn stream(id: &str, mut input: Value, outputs: Vec<Value>, transform: &Transform) -> Value {
    if let Some(pnr) = transform.pnr {
        input["pnr"] = json!(pnr);
    }
    let mut stream = json!({ "id": id, "inputs": [input], "outputs": outputs });
    let processing = transform.processing();
    if processing.as_object().is_some_and(|o| !o.is_empty()) {
        stream["processing"] = processing;
    }
    stream
}

/// UDP input bound to `127.0.0.1:port`.
pub fn udp_input(port: u16) -> Value {
    json!({ "type": "udp", "id": "in", "address": "127.0.0.1", "port": port })
}

/// File input playing a fixture in a loop, paced on its PCRs.
pub fn file_input(fixture: &str) -> Value {
    json!({ "type": "file", "id": "in", "path": fixture_path(fixture), "loop": true })
}

/// HTTP-TS input pulling from `url`.
pub fn http_input(url: &str) -> Value {
    json!({ "type": "http", "id": "in", "url": url })
}

/// SRT input; `mode` is `"listener"` or `"caller"`.
pub fn srt_input(mode: &str, port: u16) -> Value {
    json!({
        "type": "srt", "id": "in", "mode": mode, "host": "127.0.0.1", "port": port,
        "latency_ms": 200, "connect_timeout_s": 5
    })
}

/// UDP output towards `127.0.0.1:port`.
pub fn udp_output(port: u16) -> Value {
    json!({ "type": "udp", "id": "out", "address": "127.0.0.1", "port": port })
}

/// SRT output; `mode` is `"listener"` (on `127.0.0.1:port`) or `"caller"` (to it), with
/// `passphrase` when given.
pub fn srt_output(mode: &str, port: u16, passphrase: Option<&str>) -> Value {
    let mut v = json!({
        "type": "srt", "id": "srt", "mode": mode, "host": "127.0.0.1", "port": port,
        "latency_ms": 200, "connect_timeout_s": 5
    });
    if let Some(p) = passphrase {
        v["passphrase"] = p.into();
    }
    v
}

/// HTTP-TS output on the default path `/play/{id}`.
pub fn http_output() -> Value {
    json!({ "type": "http_ts", "id": "http" })
}
