//! The paths of a bonded connection (SRT socket groups, docs/srt-bonding.md), as an input or
//! output reports them for the API, the dashboard and the metrics.
//!
//! The driver writes a fresh [`BondSnapshot`] about once a second; readers take a copy.

use std::sync::{Mutex, PoisonError};

/// The state of one configured path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BondPathState {
    /// No link on this path (not connected, or lost and not back yet).
    Down,
    /// The link is connecting.
    Connecting,
    /// The link carries the stream.
    Active,
    /// The link is up and stands by (`backup` bonding).
    Standby,
    /// The link broke and is about to be replaced.
    Broken,
}

impl BondPathState {
    /// The name used in the API and the metrics.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Connecting => "connecting",
            Self::Active => "active",
            Self::Standby => "standby",
            Self::Broken => "broken",
        }
    }

    /// Every state, in display order.
    pub const ALL: [Self; 5] = [
        Self::Active,
        Self::Standby,
        Self::Connecting,
        Self::Broken,
        Self::Down,
    ];
}

/// One configured path of a bonded connection. The counters are those of the path's current
/// link, since it connected (they restart when the link is connected again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BondPathSnapshot {
    /// The path as configured (`host:port`, `*:port` for a listener on all addresses).
    pub address: String,
    /// The local network interface of the path, when configured.
    pub interface: Option<String>,
    /// State of the path.
    pub state: BondPathState,
    /// Address of the peer of the link.
    pub peer: Option<String>,
    /// Round-trip time in microseconds.
    pub rtt_us: Option<u64>,
    /// Current rate of the link in kbit/s (received for an input, sent for an output).
    pub rate_kbps: u64,
    /// Data packets of the link (received or sent), retransmissions included.
    pub packets: u64,
    /// Packets detected lost (input) or reported lost by the peer (output).
    pub lost: u64,
    /// Retransmitted packets (received or sent).
    pub retransmitted: u64,
    /// Packets dropped as too late.
    pub dropped: u64,
    /// Bytes of the link (received or sent, SRT and UDP headers included).
    pub bytes: u64,
}

/// The paths of one bonded connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BondSnapshot {
    /// `broadcast` or `backup`.
    pub mode: &'static str,
    /// Every configured path, in config order.
    pub paths: Vec<BondPathSnapshot>,
}

/// Where a bonded input or output keeps its latest [`BondSnapshot`].
#[derive(Debug, Default)]
pub struct BondReport {
    snapshot: Mutex<Option<BondSnapshot>>,
}

impl BondReport {
    /// Replaces the snapshot.
    pub fn set(&self, snapshot: BondSnapshot) {
        *self.snapshot.lock().unwrap_or_else(PoisonError::into_inner) = Some(snapshot);
    }

    /// The latest snapshot, `None` before the first one (or for a connection that is not
    /// bonded).
    #[must_use]
    pub fn get(&self) -> Option<BondSnapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_keeps_the_latest_snapshot() {
        let report = BondReport::default();
        assert_eq!(report.get(), None);
        let snap = BondSnapshot {
            mode: "broadcast",
            paths: vec![BondPathSnapshot {
                address: "a:1".into(),
                interface: None,
                state: BondPathState::Down,
                peer: None,
                rtt_us: None,
                rate_kbps: 0,
                packets: 0,
                lost: 0,
                retransmitted: 0,
                dropped: 0,
                bytes: 0,
            }],
        };
        report.set(snap.clone());
        assert_eq!(report.get(), Some(snap));
        assert_eq!(BondPathState::Standby.as_str(), "standby");
    }
}
