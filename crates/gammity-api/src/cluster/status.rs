//! The status document of this node (AD-46, AD-47): identity, roles and groups, load, and
//! capacity and usage per resource. Built once per heartbeat tick from in-memory state (the
//! stats hub's rows and sessions, the config), so answering a poll does no work beyond
//! filling in the clock.

use gammity_config::model::{Cluster, Config, Input};

use gammity_transcode::GpuVendor;
use gammity_transcode::report::NodeReport;

use crate::dto::{
    ControllerInfo, DetectedLink, GpuReport, NodeLoad, NodeResources, NodeStatus, SessionInfo,
    StreamRow, StreamState, TranscodeReport,
};

use super::view::PROTOCOL;

/// What the status is made from.
#[derive(Debug, Clone, Copy)]
pub struct LocalFacts<'a> {
    /// The running config.
    pub config: &'a Config,
    /// Its cluster section.
    pub cluster: &'a Cluster,
    /// The stream rows of the stats hub.
    pub rows: &'a [StreamRow],
    /// The live viewer sessions.
    pub sessions: &'a [SessionInfo],
    /// CPU use of gammity, percent of the machine.
    pub cpu_percent: Option<f32>,
    /// CPU use of the machine, percent.
    pub host_cpu_percent: Option<f32>,
    /// CPU cores of the machine.
    pub cores: usize,
    /// Free space of the archive filesystem, GB, when known.
    pub dvr_free_gb: Option<f64>,
    /// Generation of the local catalogue.
    pub catalogue_gen: u64,
    /// Generation of the local DVR range table.
    pub dvr_gen: u64,
    /// Revision of the running config (short form).
    pub revision: &'a str,
    /// What the transcoders of this node can do and take (task 15.8); `None` before the
    /// capability probe ran or without a transcoder manager.
    pub transcode: Option<&'a NodeReport>,
    /// The detected link speed of the interface the node serves on: the bandwidth capacity
    /// in and out when the config declares none.
    pub detected: Option<&'a DetectedLink>,
}

/// The GPU list and the transcode report of capacity and usage, from the manager's report.
fn transcode_parts(
    report: Option<&NodeReport>,
) -> (
    Vec<GpuReport>,
    Option<TranscodeReport>,
    Option<TranscodeReport>,
) {
    let Some(r) = report else {
        return (Vec::new(), None, None);
    };
    let gpus = r
        .gpus
        .iter()
        .map(|g| GpuReport {
            id: g.id.clone(),
            index: g.index.unwrap_or(0),
            name: g.name.clone().unwrap_or_default(),
            vendor: match g.vendor {
                GpuVendor::Nvidia => "nvidia",
                GpuVendor::Intel => "intel",
                GpuVendor::Amd => "amd",
                GpuVendor::Other => "other",
            }
            .to_owned(),
            enabled: g.enabled,
            degraded: g.degraded,
            max_sessions: g.max_sessions,
            sessions: g.sessions,
            memory_max_mb: g.memory_max_mb,
            memory_used_mb: g.memory_used_mb,
            encoders: g.encoders.clone(),
            decoders: g.decoders.clone(),
            filters: g.filters.clone(),
        })
        .collect();
    let capacity = TranscodeReport {
        encoders: r.encoders.clone(),
        filters: r.filters.clone(),
        cores: None,
    };
    let usage = TranscodeReport {
        encoders: Vec::new(),
        filters: Vec::new(),
        cores: Some((r.cores * 100.0).round() / 100.0),
    };
    (gpus, Some(capacity), Some(usage))
}

#[allow(clippy::cast_precision_loss)]
fn mbps(bps: u64) -> f64 {
    (bps as f64 / 1_000_000.0 * 1000.0).round() / 1000.0
}

/// The status document (without the clock and uptime, see [`stamp`]).
#[must_use]
pub fn build(f: &LocalFacts<'_>) -> NodeStatus {
    let own = f.cluster.own();
    let declared = own.map(|n| n.capacity.clone()).unwrap_or_default();
    #[allow(clippy::cast_precision_loss)]
    let cores = f.cores.max(1) as f64;
    let enabled_adapters: Vec<String> = f
        .config
        .adapters
        .iter()
        .filter(|a| a.enabled)
        .map(|a| a.id.clone())
        .collect();
    let running = |id: &str| {
        f.rows
            .iter()
            .find(|r| r.id == id)
            .is_some_and(|r| !matches!(r.status, StreamState::Off | StreamState::Idle))
    };
    let mut tuners_in_use: Vec<String> = Vec::new();
    for s in f
        .config
        .streams
        .iter()
        .filter(|s| s.enabled && running(&s.id))
    {
        for input in &s.inputs {
            if let Input::Dvb(d) = input
                && input.enabled()
                && enabled_adapters.contains(&d.adapter)
                && !tuners_in_use.contains(&d.adapter)
            {
                tuners_in_use.push(d.adapter.clone());
            }
        }
    }
    let in_bps: u64 = f
        .rows
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.input_bitrate_bps)
        .sum();
    let out_bps: u64 = f.sessions.iter().map(|s| s.bitrate_bps).sum();
    let sessions = u32::try_from(f.sessions.len()).unwrap_or(u32::MAX);
    let streams = u32::try_from(f.rows.iter().filter(|r| r.enabled).count()).unwrap_or(u32::MAX);
    let onair = u32::try_from(
        f.rows
            .iter()
            .filter(|r| r.status == StreamState::Onair)
            .count(),
    )
    .unwrap_or(u32::MAX);
    let (gpus, transcode_capacity, transcode_usage) = transcode_parts(f.transcode);
    NodeStatus {
        protocol: PROTOCOL.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        node: f.cluster.id.clone(),
        now_ms: 0,
        uptime_s: 0,
        roles: own.map(|n| n.roles.clone()).unwrap_or_default(),
        groups: f.cluster.groups_of(&f.cluster.id),
        zone: own.and_then(|n| n.zone.clone()),
        draining: false,
        controller: ControllerInfo::default(),
        shared: crate::dto::SharedSync::default(),
        load: NodeLoad {
            cpu_percent: f.cpu_percent,
            host_cpu_percent: f.host_cpu_percent,
            mbps_in: mbps(in_bps),
            mbps_out: mbps(out_bps),
            sessions,
            streams,
            streams_onair: onair,
        },
        capacity: NodeResources {
            cpu: Some(declared.cpu.unwrap_or(cores)),
            mbps_in: declared
                .mbps_in
                .map(f64::from)
                .or(f.detected.map(|d| d.mbps)),
            mbps_out: declared
                .mbps_out
                .map(f64::from)
                .or(f.detected.map(|d| d.mbps)),
            sessions: declared.sessions,
            dvr_gb: declared.dvr_gb.map(f64::from).or(f.dvr_free_gb),
            tuners: enabled_adapters,
            gpus,
            transcode: transcode_capacity,
        },
        usage: NodeResources {
            cpu: f
                .cpu_percent
                .map(|p| (f64::from(p) / 100.0 * cores * 100.0).round() / 100.0),
            mbps_in: Some(mbps(in_bps)),
            mbps_out: Some(mbps(out_bps)),
            sessions: Some(sessions),
            dvr_gb: None,
            tuners: tuners_in_use,
            gpus: Vec::new(),
            transcode: transcode_usage,
        },
        jobs: Vec::new(),
        assignments: None,
        controller_table: None,
        config_revision: f.revision.to_owned(),
        catalogue_gen: f.catalogue_gen,
        dvr_gen: f.dvr_gen,
        dvr_lag_ms: None,
        detected: f.detected.cloned(),
        pulls_from: std::collections::BTreeMap::new(),
        // Filled in when the status is sent (the key ring lives in the cluster service).
        key_epoch: 0,
        key_env: false,
        align: true,
    }
}

/// `status` with the clock and uptime of the moment it is sent.
#[must_use]
pub fn stamp(mut status: NodeStatus, now_ms: u64, uptime_s: u64) -> NodeStatus {
    status.now_ms = now_ms;
    status.uptime_s = uptime_s;
    status
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config() -> Config {
        let text = r#"{ "version": 1,
            "adapters": [ { "id": "sat1", "tune": { "system": "dvbs2", "frequency_mhz": 11000, "polarization": "h", "symbol_rate": 27500 } },
                          { "id": "sat2", "tune": { "system": "dvbs2", "frequency_mhz": 12000, "polarization": "h", "symbol_rate": 27500 } } ],
            "streams": [
              { "id": "a", "inputs": [ { "id": "i1", "type": "dvb", "adapter": "sat1", "pnr": 1 } ] },
              { "id": "b", "inputs": [ { "id": "i1", "type": "udp", "address": "239.255.0.1" } ] } ],
            "cluster": { "id": "n1", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
              "nodes": [ { "id": "n1", "url": "http://127.0.0.1:18001", "roles": ["ingest"], "zone": "ams",
                           "capacity": { "mbps_out": 1000, "sessions": 50 } } ],
              "groups": [ { "id": "in", "nodes": ["n1"], "roles": ["ingest"] } ] } }"#;
        serde_json::from_str(text).unwrap()
    }

    fn row(id: &str, status: StreamState, input_bps: u64) -> StreamRow {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "tags": [], "enabled": true, "status": status,
            "inputs_total": 1, "inputs_up": 1, "outputs_total": 0, "outputs_running": 0,
            "bitrate_bps": input_bps, "input_bitrate_bps": input_bps, "cc_errors": 0,
            "cc_errors_1m": 0, "scrambled": false, "subtitles": false, "sessions": 0,
            "restarts": 0
        }))
        .unwrap()
    }

    #[test]
    fn capacity_and_usage_per_resource() {
        let config = config();
        let cluster = config.cluster.clone().unwrap();
        let rows = [
            row("a", StreamState::Onair, 4_000_000),
            row("b", StreamState::Error, 0),
        ];
        let s = build(&LocalFacts {
            config: &config,
            cluster: &cluster,
            rows: &rows,
            sessions: &[],
            cpu_percent: Some(25.0),
            host_cpu_percent: Some(50.0),
            cores: 8,
            dvr_free_gb: Some(120.5),
            catalogue_gen: 3,
            dvr_gen: 0,
            revision: "abc",
            transcode: None,
            detected: Some(&DetectedLink {
                interfaces: vec!["eth0".to_owned()],
                mbps: 10_000.0,
            }),
        });
        assert_eq!(s.node, "n1");
        assert_eq!(s.protocol, PROTOCOL);
        assert_eq!(s.groups, vec!["in".to_owned()]);
        assert_eq!(s.zone.as_deref(), Some("ams"));
        assert_eq!(s.capacity.cpu, Some(8.0));
        // Declared wins over detected; detected fills what is not declared.
        assert_eq!(s.capacity.mbps_out, Some(1000.0));
        assert_eq!(s.capacity.mbps_in, Some(10_000.0));
        assert_eq!(s.detected.as_ref().map(|d| d.mbps), Some(10_000.0));
        assert_eq!(s.capacity.sessions, Some(50));
        assert_eq!(s.capacity.dvr_gb, Some(120.5));
        assert_eq!(s.capacity.tuners, vec!["sat1", "sat2"]);
        assert_eq!(s.usage.tuners, vec!["sat1"]);
        assert_eq!(s.usage.cpu, Some(2.0));
        assert_eq!(s.load.mbps_in, 4.0);
        assert_eq!(s.load.streams, 2);
        assert_eq!(s.load.streams_onair, 1);
        assert_eq!(s.catalogue_gen, 3);
        assert!(s.align, "this build advertises alignment support");
        let stamped = stamp(s, 99, 7);
        assert_eq!((stamped.now_ms, stamped.uptime_s), (99, 7));
    }

    #[test]
    fn the_scheduler_counts_against_the_detected_link_speed() {
        use crate::cluster::capacity::{capacity_of, fits};
        use crate::cluster::jobs::Demand;
        let mut config = config();
        let mut cluster = config.cluster.clone().unwrap();
        cluster.nodes[0].capacity = gammity_config::model::NodeCapacity::default();
        config.cluster = Some(cluster.clone());
        let detected = DetectedLink {
            interfaces: vec!["eth0".to_owned()],
            mbps: 1_000.0,
        };
        let s = build(&LocalFacts {
            config: &config,
            cluster: &cluster,
            rows: &[],
            sessions: &[],
            cpu_percent: None,
            host_cpu_percent: None,
            cores: 8,
            dvr_free_gb: None,
            catalogue_gen: 0,
            dvr_gen: 0,
            revision: "abc",
            transcode: None,
            detected: Some(&detected),
        });
        let cap = capacity_of(&s.capacity);
        let load = [0.0, 0.0, 900.0, 0.0];
        let demand = |mbps: f64| Demand {
            cpu: 0.0,
            mbps_in: 0.0,
            mbps_out: mbps,
            dvr_gb: 0.0,
        };
        assert!(fits(&cap, &load, &demand(100.0)));
        assert!(
            !fits(&cap, &load, &demand(101.0)),
            "1 Gbit/s detected is the limit"
        );
        // Nothing detected and nothing declared: unlimited.
        let s = build(&LocalFacts {
            detected: None,
            config: &config,
            cluster: &cluster,
            rows: &[],
            sessions: &[],
            cpu_percent: None,
            host_cpu_percent: None,
            cores: 8,
            dvr_free_gb: None,
            catalogue_gen: 0,
            dvr_gen: 0,
            revision: "abc",
            transcode: None,
        });
        assert!(fits(&capacity_of(&s.capacity), &load, &demand(1e9)));
    }
}

#[cfg(test)]
mod align_flag_tests {
    use crate::dto::NodeStatus;

    #[test]
    fn align_flag_defaults_to_false_for_older_nodes_and_is_omitted_when_false() {
        // An older node sends no `align` key: it counts as not supporting alignment.
        let mut json = serde_json::to_value(NodeStatus::default()).unwrap();
        assert!(json.get("align").is_none());
        let back: NodeStatus = serde_json::from_value(json.clone()).unwrap();
        assert!(!back.align);
        json["align"] = serde_json::json!(true);
        let back: NodeStatus = serde_json::from_value(json).unwrap();
        assert!(back.align);
    }
}
