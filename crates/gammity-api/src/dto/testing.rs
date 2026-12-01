//! Types of the test, probe and helper endpoints (task 18.5, B1): "does this entry work?"
//! without saving it, and the lists the settings forms pick from. Nothing here changes state.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyzerInfo, StreamEventInfo};

/// One fact a test found, for the result line of the dashboard. The labels of one answer are
/// unique (the dashboard keys its list on them).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestDetail {
    /// What it is ("Card", "Clock skew").
    pub label: String,
    /// The value, as text.
    pub value: String,
}

/// The answer of every `POST .../test` endpoint: `ok` says whether the thing works, `summary`
/// is the headline. A test that ran and failed is an ordinary `200` with `ok: false`; the
/// HTTP status is an error only when the request could not be run at all (malformed body,
/// unknown stream, a secret placeholder without a stored value, rate limit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestResponse {
    /// The test passed.
    pub ok: bool,
    /// One sentence: what was found, or why it failed. Never holds a secret.
    pub summary: String,
    /// Facts behind the headline.
    #[serde(default)]
    pub details: Vec<TestDetail>,
    /// How long the test took, in milliseconds.
    pub latency_ms: u64,
}

/// Answer of `POST /inputs/probe`: the test answer plus what the signal looked like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProbeResponse {
    /// The headline and the facts.
    #[serde(flatten)]
    pub test: TestResponse,
    /// The input type that was probed.
    pub kind: String,
    /// Transport stream bytes received during the probe.
    pub bytes: u64,
    /// Seconds from the start to the first data (`None`: no data arrived).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub first_data_ms: Option<u64>,
    /// The analysis of what arrived: bit rate, PIDs with types and codecs, scrambling, the
    /// PAT/PMT model. Absent when no transport stream data arrived.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub analyzer: Option<AnalyzerInfo>,
}

/// One input of a stream in `GET /streams/{id}/ecm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamEcmInput {
    /// Input id.
    pub input: String,
    /// The descrambling of the input: counters, the ECM numbers, the softcam in charge.
    pub descramble: super::DescrambleInfo,
}

/// Answer of `GET /streams/{id}/ecm`: the ECM and control word side of a stream. Counters and
/// events only; control words, ECM content and credentials never appear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamEcm {
    /// Stream id.
    pub stream: String,
    /// The inputs of the stream that descramble, in config order.
    pub inputs: Vec<StreamEcmInput>,
    /// The softcams those inputs name, with their connection state and ECM numbers.
    pub softcams: Vec<super::SoftcamInfo>,
    /// The latest descrambling events of the stream (`bad_key`, `cw_timeout`, `cam_down`,
    /// `softcam_failover`, `softcam_recovered`, `ecmg_down`, `cp_extended`), oldest first, at
    /// most 50.
    pub events: Vec<StreamEventInfo>,
}

/// A multicast address and port that is free in the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MulticastFree {
    /// The group address.
    pub address: String,
    /// The port.
    pub port: u16,
}

/// A group:port that the config already uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MulticastClash {
    /// The group address.
    pub address: String,
    /// The port.
    pub port: u16,
    /// Who uses it: `input` or `output`.
    pub role: String,
    /// The stream (or multiplex) that has it.
    pub stream: String,
    /// The input or output id.
    pub entry: String,
}

/// Answer of `GET /suggest/multicast`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MulticastSuggestion {
    /// The range that was searched, as asked (`239.255.0.0/24`).
    pub range: String,
    /// The port the suggestion is for.
    pub port: u16,
    /// The first free group:port in the range, in order; `None` when the range is full.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next: Option<MulticastFree>,
    /// Up to ten free group:ports in the range.
    pub free: Vec<MulticastFree>,
    /// Every use of a group in the range (for the same or another port).
    pub used: Vec<MulticastClash>,
    /// When `check` was asked: the uses of exactly that group:port.
    pub clashes: Vec<MulticastClash>,
}

/// A network interface of this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetInterfaceInfo {
    /// Name (`eth0`), what `interface` settings take.
    pub name: String,
    /// Administratively up.
    pub up: bool,
    /// Loopback.
    pub loopback: bool,
    /// Can carry multicast.
    pub multicast: bool,
    /// IPv4 addresses.
    pub ipv4: Vec<String>,
    /// IPv6 addresses.
    pub ipv6: Vec<String>,
}

/// Answer of `GET /system/interfaces`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetInterfaces {
    /// The interfaces, by name.
    pub interfaces: Vec<NetInterfaceInfo>,
}

impl TestResponse {
    /// A passed test.
    #[must_use]
    pub fn pass(summary: impl Into<String>) -> Self {
        Self::new(true, summary)
    }

    /// A failed test.
    #[must_use]
    pub fn fail(summary: impl Into<String>) -> Self {
        Self::new(false, summary)
    }

    fn new(ok: bool, summary: impl Into<String>) -> Self {
        Self {
            ok,
            summary: summary.into(),
            details: Vec::new(),
            latency_ms: 0,
        }
    }

    /// Adds a fact.
    #[must_use]
    pub fn with(mut self, label: &str, value: impl Into<String>) -> Self {
        self.details.push(TestDetail {
            label: label.to_owned(),
            value: value.into(),
        });
        self
    }

    /// Adds a fact when there is a value.
    #[must_use]
    pub fn with_opt(self, label: &str, value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => self.with(label, v),
            None => self,
        }
    }

    /// Sets how long the test took.
    #[must_use]
    pub fn took(mut self, started: std::time::Instant) -> Self {
        self.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self
    }
}
