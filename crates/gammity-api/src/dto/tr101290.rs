//! The ETSI TR 101 290 report of one side of a stream (`GET /streams/{id}/tr101290`, the
//! WebSocket message `stream.tr101290`).

use gammity_core::analyzer::tr101290::{Indicator, IndicatorStatus, TimeBase, Tr101290Snapshot};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The current state of one indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tr101290Status {
    /// No error now.
    Ok,
    /// An error in the last 5 s, or a condition that lasts (a table that stays away, sync
    /// lost, unreferenced PIDs present).
    Error,
    /// The table this indicator watches has not been seen (optional DVB SI, usual for IP).
    NotPresent,
    /// Not measured: needs the T-STD buffer model, or (PCR accuracy) a constant bit rate TS.
    NotApplicable,
}

impl From<IndicatorStatus> for Tr101290Status {
    fn from(s: IndicatorStatus) -> Self {
        match s {
            IndicatorStatus::Ok => Self::Ok,
            IndicatorStatus::Error => Self::Error,
            IndicatorStatus::NotPresent => Self::NotPresent,
            IndicatorStatus::NotApplicable => Self::NotApplicable,
        }
    }
}

/// One TR 101 290 indicator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tr101290Indicator {
    /// Official name (`PAT_error_2`, `PCR_accuracy_error`, ...).
    pub name: String,
    /// Section number in TR 101 290 (`1.3.a`, `2.4`, ...).
    pub number: String,
    /// Priority 1, 2 or 3.
    pub priority: u8,
    /// The indicator this one is part of (`PCR_error`, `NIT_error`, `SDT_error`, `EIT_error`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub group: Option<String>,
    /// What it means, in one line.
    pub description: String,
    /// Current state.
    pub status: Tr101290Status,
    /// Errors since the counters started.
    pub count: u64,
    /// First error, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub first_ms: Option<u64>,
    /// Last error, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_ms: Option<u64>,
    /// Errors in the last minute (15 s resolution).
    pub last_1m: u64,
    /// Errors in the last 15 minutes (1 min resolution).
    pub last_15m: u64,
    /// Errors in the last hour (1 min resolution).
    pub last_1h: u64,
}

/// The totals of one priority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tr101290Priority {
    /// 1, 2 or 3.
    pub priority: u8,
    /// An indicator of this priority is in error now.
    pub error: bool,
    /// Errors since the counters started.
    pub count: u64,
    /// Errors in the last minute.
    pub last_1m: u64,
}

/// The TR 101 290 report of one analyzer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tr101290Report {
    /// Changes whenever the content changes.
    pub revision: u64,
    /// When the counters started (analyzer start or the last reset), Unix milliseconds.
    pub since_ms: u64,
    /// Totals per priority (1, 2, 3).
    pub priorities: Vec<Tr101290Priority>,
    /// Every indicator, priority 1 first.
    pub indicators: Vec<Tr101290Indicator>,
    /// PIDs present that nothing refers to (at most 32).
    pub unreferenced_pids: Vec<u16>,
    /// Referenced PIDs that are missing now (at most 32).
    pub missing_pids: Vec<u16>,
    /// Largest PCR inaccuracy estimate of the last second, nanoseconds (constant bit rate
    /// only).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pcr_accuracy_max_ns: Option<u64>,
    /// The TS looked like constant bit rate in the last second (null packets, steady rate).
    pub constant_bitrate: bool,
    /// What the interval rules (PAT, PMT, PTS, SI repetition, timeouts) are timed by: `pcr`
    /// (the time the multiplexer sent each packet at, so bursty arrival over HTTP or HLS does
    /// not count) or `arrival` (the TS carries no PCR).
    #[serde(default)]
    pub time_base: Tr101290TimeBase,
}

/// What the interval rules of a TR 101 290 report are timed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tr101290TimeBase {
    /// The arrival of the packets at gammity (the TS carries no PCR).
    #[default]
    Arrival,
    /// The PCR of the TS.
    Pcr,
}

impl From<TimeBase> for Tr101290TimeBase {
    fn from(t: TimeBase) -> Self {
        match t {
            TimeBase::Arrival => Self::Arrival,
            TimeBase::Pcr => Self::Pcr,
        }
    }
}

impl Tr101290Report {
    /// The report of a core snapshot.
    #[must_use]
    pub fn of(s: &Tr101290Snapshot) -> Self {
        Self {
            revision: s.revision,
            since_ms: s.since_unix_ms,
            priorities: (1..=3)
                .map(|p| Tr101290Priority {
                    priority: p,
                    error: s.priority_in_error(p),
                    count: s.priority_count(p),
                    last_1m: s.priority_last_1m(p),
                })
                .collect(),
            indicators: s
                .indicators
                .iter()
                .map(|i| Tr101290Indicator {
                    name: i.indicator.name().to_owned(),
                    number: i.indicator.number().to_owned(),
                    priority: i.indicator.priority(),
                    group: i.indicator.group().map(str::to_owned),
                    description: i.indicator.description().to_owned(),
                    status: i.status.into(),
                    count: i.count,
                    first_ms: i.first_unix_ms,
                    last_ms: i.last_unix_ms,
                    last_1m: i.last_1m,
                    last_15m: i.last_15m,
                    last_1h: i.last_1h,
                })
                .collect(),
            unreferenced_pids: s.unreferenced_pids.clone(),
            missing_pids: s.missing_pids.clone(),
            pcr_accuracy_max_ns: s.pcr_accuracy_max_ns,
            constant_bitrate: s.constant_bitrate,
            time_base: s.time_base.into(),
        }
    }

    /// The report as CSV: one line per indicator, timestamps in RFC 3339 (UTC).
    #[must_use]
    pub fn to_csv(&self, stream: &str, input: Option<&str>) -> String {
        let mut out = String::from(
            "stream,side,priority,number,indicator,group,status,count,last_1m,last_15m,last_1h,first,last\r\n",
        );
        let side = input.map_or_else(|| "output".to_owned(), |i| format!("input {i}"));
        let time = |ms: Option<u64>| {
            ms.map(|ms| {
                crate::monitoring::rfc3339_utc(
                    std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms),
                )
            })
            .unwrap_or_default()
        };
        for i in &self.indicators {
            let status = match i.status {
                Tr101290Status::Ok => "ok",
                Tr101290Status::Error => "error",
                Tr101290Status::NotPresent => "not_present",
                Tr101290Status::NotApplicable => "not_applicable",
            };
            let cells = [
                csv_cell(stream),
                csv_cell(&side),
                i.priority.to_string(),
                i.number.clone(),
                i.name.clone(),
                i.group.clone().unwrap_or_default(),
                status.to_owned(),
                i.count.to_string(),
                i.last_1m.to_string(),
                i.last_15m.to_string(),
                i.last_1h.to_string(),
                time(i.first_ms),
                time(i.last_ms),
            ];
            out.push_str(&cells.join(","));
            out.push_str("\r\n");
        }
        out
    }
}

/// A CSV cell: quoted when it holds a comma, quote or line break; a leading `=`, `+`, `-` or
/// `@` is defused so a spreadsheet does not run it as a formula.
fn csv_cell(value: &str) -> String {
    let value = if value.starts_with(['=', '+', '-', '@']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

/// `GET /streams/{id}/tr101290[?input=<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tr101290Response {
    /// Stream id.
    pub stream: String,
    /// The input analyzed; absent for the outgoing stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The report; absent until the analyzer closed its first second (or while the input
    /// does not run).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub report: Option<Tr101290Report>,
}

/// WebSocket `stream.tr101290`: the TR 101 290 report of one side of a stream changed (topic
/// `stream:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamTr101290 {
    /// Stream id.
    pub stream: String,
    /// The input; absent for the outgoing stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The report; absent when it was cleared (input stopped, stream gone).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub report: Option<Tr101290Report>,
}

/// The names of every indicator, in report order (for documentation and tests).
#[must_use]
pub fn indicator_names() -> Vec<&'static str> {
    Indicator::ALL.iter().map(|i| i.name()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_has_a_line_per_indicator_and_defuses_formulas() {
        let snap = Tr101290Snapshot {
            revision: 3,
            since_unix_ms: 0,
            indicators: Indicator::ALL
                .iter()
                .map(
                    |&indicator| gammity_core::analyzer::tr101290::IndicatorSnapshot {
                        indicator,
                        status: IndicatorStatus::Ok,
                        count: u64::from(indicator == Indicator::ContinuityCountError),
                        first_unix_ms: (indicator == Indicator::ContinuityCountError)
                            .then_some(1_795_865_696_789),
                        last_unix_ms: None,
                        last_1m: 0,
                        last_15m: 0,
                        last_1h: 0,
                    },
                )
                .collect(),
            ..Tr101290Snapshot::default()
        };
        let report = Tr101290Report::of(&snap);
        assert_eq!(report.priorities[0].count, 1);
        let csv = report.to_csv("=news", Some("main"));
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 1 + Indicator::ALL.len());
        assert!(lines[1].starts_with("'=news,input main,1,1.1,TS_sync_loss,,ok,0"));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Continuity_count_error,,ok,1,0,0,0,2026-11-28T11:34:56.789Z,"))
        );
        assert_eq!(indicator_names().len(), Indicator::ALL.len());
    }
}
