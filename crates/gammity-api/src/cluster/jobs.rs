//! The job model of the cluster (AD-48, task 15.6): the controller turns the placed streams
//! and transcoders of its config into jobs, each with a demand per resource and hard
//! constraints. Pure: the same config always gives the same jobs, in the same order.
//!
//! - `ingest:<stream>`: the inputs, descrambling, processing and push outputs of a stream
//!   with `placement`, on exactly one member of `placement.ingest`.
//! - `transcode:<transcoder>`: a transcoder with `placement` (the whole ladder), on one
//!   member of its group.
//! - `dvr:<stream>#<n>`: replica `n` (from 1) of the recording of a placed stream with
//!   `placement.dvr`; replicas of one stream never share a node.
//!
//! A job is **exclusive** when two copies of it would be harmful: an ingest job that reads a
//! tuner, sends to a push output (UDP, a modulator, an SRT caller, RTMP or HTTP push) or
//! scrambles (Simulcrypt). The scheduler re-places an exclusive job only once its old node
//! can no longer run it (AD-49).

use std::collections::BTreeSet;

use gammity_config::model::{Config, Input, OutputStage, Rendition, Stream, Transcoder, Video};
use serde::{Deserialize, Serialize};

/// The bitrate counted for a stream without `placement.bitrate_mbps`, Mbit/s.
pub const DEFAULT_BITRATE_MBPS: f64 = 8.0;

/// The retention counted for the archive space of a DVR job without `retention_h`, hours.
const DEFAULT_RETENTION_H: f64 = 24.0;

/// What a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// The ingest stage of a stream.
    Ingest,
    /// A transcoder.
    Transcode,
    /// One DVR replica of a stream.
    Dvr,
}

impl JobKind {
    /// The prefix of the job id.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Transcode => "transcode",
            Self::Dvr => "dvr",
        }
    }
}

/// What a job takes of a node, per resource (AD-47). Tuners are a constraint, not an amount
/// (several programmes share one tuner).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Demand {
    /// CPU cores.
    pub cpu: f64,
    /// Incoming bandwidth, Mbit/s.
    pub mbps_in: f64,
    /// Outgoing bandwidth, Mbit/s.
    pub mbps_out: f64,
    /// Archive space, GB.
    pub dvr_gb: f64,
}

impl Demand {
    /// The demand per resource as `[cpu, mbps_in, mbps_out, dvr_gb]`.
    #[must_use]
    pub fn as_array(&self) -> [f64; 4] {
        [self.cpu, self.mbps_in, self.mbps_out, self.dvr_gb]
    }

    /// This demand with a measured bitrate instead of the estimated one.
    #[must_use]
    pub fn with_measured(mut self, kind: JobKind, mbps: f64) -> Self {
        if !(mbps.is_finite() && mbps >= 0.0) {
            return self;
        }
        match kind {
            JobKind::Ingest => {
                self.mbps_in = mbps;
                self.mbps_out = mbps;
            }
            JobKind::Transcode => self.mbps_out = mbps,
            JobKind::Dvr => self.mbps_in = mbps,
        }
        self
    }
}

/// One job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// `ingest:<stream>`, `transcode:<transcoder>` or `dvr:<stream>#<n>`.
    pub id: String,
    /// What it is.
    pub kind: JobKind,
    /// The stream or transcoder it belongs to.
    pub subject: String,
    /// The group it is placed in.
    pub group: String,
    /// The members of the group, sorted (empty when the group does not exist).
    pub candidates: Vec<String>,
    /// Higher is placed first.
    pub priority: u32,
    /// What it takes of a node (an estimate until the job reports a measured bitrate).
    pub demand: Demand,
    /// Adapters (by id) the node must have.
    pub adapters: Vec<String>,
    /// The zone the node must be in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Why it is exclusive (empty: it is not).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive: Vec<String>,
    /// Jobs with the same key never share a node (the replicas of one archive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spread: Option<String>,
    /// Exclusive for more than its gated push outputs: a stream of it reads a tuner or
    /// scrambles with Simulcrypt (the predicate of `stage::stops_when_fenced`, task 15.7).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slow_stop: bool,
}

impl Job {
    /// Whether two copies of the job must never run.
    #[must_use]
    pub fn is_exclusive(&self) -> bool {
        !self.exclusive.is_empty()
    }

    /// Whether the job is exclusive for more than its gated push outputs (it reads a tuner or
    /// scrambles with Simulcrypt, also through a rendition stream): its node releases it by
    /// stopping the stream, which takes longer than closing a gate (task 15.7).
    #[must_use]
    pub fn stops_slowly(&self) -> bool {
        self.is_exclusive() && self.slow_stop
    }
}

/// The jobs of `config`, sorted by id. Without a cluster section there are none.
#[must_use]
pub fn extract(config: &Config) -> Vec<Job> {
    let Some(cluster) = &config.cluster else {
        return Vec::new();
    };
    let members = |group: &str| -> Vec<String> {
        let set: BTreeSet<&String> = cluster
            .groups
            .iter()
            .filter(|g| g.id == group)
            .flat_map(|g| g.nodes.iter())
            .collect();
        set.into_iter().cloned().collect()
    };
    let mut jobs = Vec::new();
    for stream in config.streams.iter().filter(|s| s.enabled) {
        let Some(p) = &stream.placement else {
            continue;
        };
        let bitrate = p
            .bitrate_mbps
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(DEFAULT_BITRATE_MBPS);
        jobs.push(Job {
            id: format!("ingest:{}", stream.id),
            kind: JobKind::Ingest,
            subject: stream.id.clone(),
            group: p.ingest.clone(),
            candidates: members(&p.ingest),
            priority: p.priority,
            demand: Demand {
                // Demuxing, processing and packetising: small, but it makes CPU count.
                cpu: 0.1 + bitrate * 0.01,
                mbps_in: bitrate,
                mbps_out: bitrate,
                dvr_gb: 0.0,
            },
            adapters: adapters(stream),
            zone: p.zone.clone(),
            exclusive: exclusive_reasons(stream),
            spread: None,
            slow_stop: super::stage::stops_when_fenced(stream),
        });
        if let Some(dvr) = &p.dvr {
            let gb = archive_gb(stream, bitrate);
            for n in 1..=dvr.replicas.max(1) {
                jobs.push(Job {
                    id: format!("dvr:{}#{n}", stream.id),
                    kind: JobKind::Dvr,
                    subject: stream.id.clone(),
                    group: dvr.group.clone(),
                    candidates: members(&dvr.group),
                    priority: p.priority,
                    demand: Demand {
                        cpu: 0.05,
                        mbps_in: bitrate,
                        mbps_out: 0.0,
                        dvr_gb: gb,
                    },
                    adapters: Vec::new(),
                    zone: p.zone.clone(),
                    exclusive: Vec::new(),
                    spread: Some(format!("dvr:{}", stream.id)),
                    slow_stop: false,
                });
            }
        }
    }
    for tc in config.transcoders.iter().filter(|t| t.enabled) {
        let Some(p) = &tc.placement else {
            continue;
        };
        let source_bitrate = config
            .streams
            .iter()
            .find(|s| s.id == tc.source)
            .and_then(|s| s.placement.as_ref())
            .and_then(|p| p.bitrate_mbps)
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(DEFAULT_BITRATE_MBPS);
        let renditions = renditions(config, tc);
        let cpu = p
            .cpu
            .filter(|c| c.is_finite() && *c >= 0.0)
            .unwrap_or_else(|| 0.5 + renditions.iter().map(rendition_cores).sum::<f64>());
        jobs.push(Job {
            id: format!("transcode:{}", tc.id),
            kind: JobKind::Transcode,
            subject: tc.id.clone(),
            group: p.group.clone(),
            candidates: members(&p.group),
            priority: p.priority,
            demand: Demand {
                cpu,
                mbps_in: source_bitrate,
                mbps_out: source_bitrate,
                dvr_gb: 0.0,
            },
            adapters: Vec::new(),
            zone: p.zone.clone(),
            exclusive: rendition_reasons(config, &tc.id),
            spread: None,
            slow_stop: config
                .streams
                .iter()
                .filter(|s| {
                    s.enabled && gammity_config::effective::rendition_of(config, s) == Some(&tc.id)
                })
                .any(super::stage::stops_when_fenced),
        });
    }
    jobs.sort_by(|a, b| a.id.cmp(&b.id));
    jobs
}

/// The adapters the enabled `dvb` inputs of `stream` read, sorted.
fn adapters(stream: &Stream) -> Vec<String> {
    let set: BTreeSet<&String> = stream
        .inputs
        .iter()
        .filter(|i| i.enabled())
        .filter_map(|i| match i {
            Input::Dvb(d) => Some(&d.adapter),
            _ => None,
        })
        .collect();
    set.into_iter().cloned().collect()
}

/// Why the ingest job of `stream` is exclusive (AD-49): a tuner, a push output or Simulcrypt.
fn exclusive_reasons(stream: &Stream) -> Vec<String> {
    let mut reasons = Vec::new();
    if stream
        .inputs
        .iter()
        .any(|i| i.enabled() && matches!(i, Input::Dvb(_)))
    {
        reasons.push("tuner".to_owned());
    }
    // Push outputs of the ingest stage: one moved to `deliver` (task 15.7) runs on every
    // deliver node by the operator's choice and does not make the ingest job exclusive.
    for output in stream.outputs.iter().filter(|o| o.enabled()) {
        if output.is_push() && output.stage() == OutputStage::Ingest {
            let reason = format!("push output {} ({})", output.id(), output.kind());
            reasons.push(reason);
        }
    }
    if stream.scramble.is_some() {
        reasons.push("simulcrypt".to_owned());
    }
    reasons
}

/// Why a transcode job is exclusive: its rendition streams (those with a `transcode` input
/// of the transcoder and no placement of their own, which run where the transcoder runs)
/// push or scramble.
fn rendition_reasons(config: &Config, transcoder: &str) -> Vec<String> {
    config
        .streams
        .iter()
        .filter(|s| s.enabled && s.placement.is_none())
        .filter(|s| {
            s.inputs.iter().any(|i| {
                i.enabled() && matches!(i, Input::Transcode(t) if t.transcoder == transcoder)
            })
        })
        .flat_map(|s| {
            exclusive_reasons(s)
                .into_iter()
                .map(move |r| format!("rendition stream {}: {r}", s.id))
        })
        .collect()
}

/// The archive space a recording of `stream` takes at `bitrate`, GB.
fn archive_gb(stream: &Stream, bitrate: f64) -> f64 {
    let dvr = stream.dvr.as_ref();
    let hours = dvr
        .and_then(|d| d.retention_h)
        .map_or(DEFAULT_RETENTION_H, f64::from);
    let gb = bitrate * hours * 3600.0 / 8.0 / 1000.0;
    match dvr.and_then(|d| d.max_size_gb) {
        Some(max) => gb.min(f64::from(max)),
        None => gb,
    }
}

/// The renditions of `tc`: its own, else those of its profile.
fn renditions<'c>(config: &'c Config, tc: &'c Transcoder) -> &'c [Rendition] {
    if !tc.renditions.is_empty() {
        return &tc.renditions;
    }
    tc.profile
        .as_deref()
        .and_then(|id| config.transcode_profile(id))
        .map_or(&[], |p| p.renditions.as_slice())
}

/// The CPU cores a software rendition takes, by its height (unknown: like 1080p). The GPU
/// accounting of hardware transcoding comes with task 15.8; until then `placement.cpu`
/// overrides this estimate.
fn rendition_cores(r: &Rendition) -> f64 {
    match &r.video {
        Video::Copy(_) => 0.25,
        Video::Encode(e) => match e.height.or(e.width.map(|w| w * 9 / 16)) {
            Some(h) if h <= 480 => 1.0,
            Some(h) if h <= 720 => 1.5,
            Some(h) if h <= 1080 => 3.0,
            Some(_) => 6.0,
            None => 3.0,
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(streams: &str, transcoders: &str) -> Config {
        let text = format!(
            r#"{{ "version": 1,
              "adapters": [ {{ "id": "sat1", "tune": {{ "system": "dvbs2", "frequency_mhz": 11000, "polarization": "h", "symbol_rate": 27500 }} }} ],
              "streams": {streams}, "transcoders": {transcoders},
              "cluster": {{ "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
                "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1", "roles": ["ingest", "dvr", "transcode"] }},
                           {{ "id": "b", "url": "http://127.0.0.1:2", "roles": ["ingest", "dvr", "transcode"] }} ],
                "groups": [ {{ "id": "in", "nodes": ["b", "a"], "roles": ["ingest", "dvr", "transcode"] }} ] }} }}"#
        );
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn placed_streams_and_transcoders_become_jobs() {
        let c = config(
            r#"[
              { "id": "tv", "inputs": [ { "id": "i", "type": "dvb", "adapter": "sat1", "pnr": 1 } ],
                "outputs": [ { "type": "udp", "id": "mc", "address": "239.255.0.9", "port": 1234 } ],
                "dvr": { "retention_h": 2 },
                "placement": { "ingest": "in", "dvr": { "group": "in", "replicas": 2 }, "priority": 7, "bitrate_mbps": 10 } },
              { "id": "web", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                "outputs": [ { "type": "hls", "id": "h" } ],
                "placement": { "ingest": "in" } },
              { "id": "local", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.2" } ] },
              { "id": "web-hd", "inputs": [ { "id": "r", "type": "transcode", "transcoder": "ladder", "rendition": "hd" } ],
                "outputs": [ { "type": "udp", "id": "mc", "address": "239.255.0.8", "port": 1234 } ] },
              { "id": "off", "enabled": false, "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.3" } ],
                "placement": { "ingest": "in" } } ]"#,
            r#"[ { "id": "ladder", "source": "web", "placement": { "group": "in" },
                   "renditions": [ { "id": "hd", "video": { "codec": "h264", "height": 1080 } },
                                   { "id": "sd", "video": { "codec": "h264", "height": 360 } } ] } ]"#,
        );
        let jobs = extract(&c);
        let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "dvr:tv#1",
                "dvr:tv#2",
                "ingest:tv",
                "ingest:web",
                "transcode:ladder"
            ]
        );
        let tv = jobs.iter().find(|j| j.id == "ingest:tv").unwrap();
        assert_eq!(tv.candidates, ["a", "b"]);
        assert_eq!(tv.adapters, ["sat1"]);
        assert_eq!(tv.priority, 7);
        assert_eq!(tv.exclusive, ["tuner", "push output mc (udp)"]);
        // A tuner job stops slowly (task 15.7), a gated push job does not.
        assert!(tv.stops_slowly());
        // A tuner job stops slowly (task 15.7), a gated push job does not.
        assert!(tv.stops_slowly());
        assert!((tv.demand.mbps_in - 10.0).abs() < 1e-9);
        let web = jobs.iter().find(|j| j.id == "ingest:web").unwrap();
        assert!(!web.is_exclusive());
        assert!((web.demand.mbps_in - DEFAULT_BITRATE_MBPS).abs() < 1e-9);
        let dvr = jobs.iter().find(|j| j.id == "dvr:tv#2").unwrap();
        assert_eq!(dvr.spread.as_deref(), Some("dvr:tv"));
        // 10 Mbit/s for 2 hours.
        assert!(
            (dvr.demand.dvr_gb - 9.0).abs() < 1e-9,
            "{}",
            dvr.demand.dvr_gb
        );
        let tc = jobs.iter().find(|j| j.id == "transcode:ladder").unwrap();
        assert!((tc.demand.cpu - 4.5).abs() < 1e-9, "{}", tc.demand.cpu);
        assert_eq!(
            tc.exclusive,
            ["rendition stream web-hd: push output mc (udp)"]
        );
        assert!(!tc.stops_slowly());
        assert!(!tc.stops_slowly());
        // Deterministic.
        assert_eq!(extract(&c), jobs);
    }

    #[test]
    fn a_measured_bitrate_replaces_the_estimate() {
        let d = Demand {
            cpu: 1.0,
            mbps_in: 8.0,
            mbps_out: 8.0,
            dvr_gb: 0.0,
        };
        let m = d.with_measured(JobKind::Ingest, 3.0);
        assert_eq!((m.mbps_in, m.mbps_out, m.cpu), (3.0, 3.0, 1.0));
        assert_eq!(d.with_measured(JobKind::Ingest, f64::NAN), d);
    }
}
