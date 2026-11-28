//! Generated EIT handed to a running pipeline: [`LiveEit`].
//!
//! The EIT generator (in `gammity-epg`) runs outside the packet path, one task per stream. It
//! serializes the present/following and schedule sections and publishes them as an
//! [`EitFeed`] through the stream's [`LiveEit`] handle. The PSI carousel picks a new feed up on
//! its next batch: it writes the outgoing `service_id`, `transport_stream_id` and
//! `original_network_id` into the sections (only the carousel knows them; they follow
//! `set_pnr`/`set_tsid`/`set_onid` and the input), lets the carousel decide the version
//! numbers and re-packetizes only the tables whose content changed. A new feed therefore never
//! restarts the stream.

use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use gammity_ts::packet::TS_PACKET_SIZE;

/// Payload bytes of a TS packet that carry section data.
const PACKET_PAYLOAD: usize = TS_PACKET_SIZE - 4;

/// Number of TS packets one section occupies when it is packetized on its own (pointer field
/// plus section, stuffed up to the packet boundary), as the carousel does.
#[must_use]
pub fn section_packets(section_len: usize) -> usize {
    (section_len + 1).div_ceil(PACKET_PAYLOAD)
}

/// A group of sections of one table repeated at one interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiPart {
    /// Repetition interval.
    pub interval: Duration,
    /// Complete sections (CRC included). The ids and the version are overwritten by the
    /// carousel.
    pub sections: Vec<Vec<u8>>,
}

impl SiPart {
    /// Bitrate of this part in bit/s when it is repeated at its interval.
    #[must_use]
    pub fn bitrate_bps(&self) -> u64 {
        let packets: usize = self.sections.iter().map(|s| section_packets(s.len())).sum();
        let bits = (packets * TS_PACKET_SIZE * 8) as u64;
        let ms = self.interval.as_millis().max(1) as u64;
        bits.saturating_mul(1000) / ms
    }
}

/// One EIT sub-table (`table_id` of one service), split into parts that may repeat at
/// different intervals (the schedule of the next day more often than later days). All parts
/// share one version number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiTable {
    /// `table_id` (0x4E present/following, 0x50..=0x5F schedule).
    pub table_id: u8,
    /// The parts, in section order.
    pub parts: Vec<SiPart>,
}

impl SiTable {
    /// Bitrate of the table in bit/s.
    #[must_use]
    pub fn bitrate_bps(&self) -> u64 {
        self.parts.iter().map(SiPart::bitrate_bps).sum()
    }
}

/// The generated EIT of one stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EitFeed {
    /// Present/following is generated (sets `EIT_present_following_flag` in the SDT).
    pub present_following: bool,
    /// The schedule is generated (sets `EIT_schedule_flag` in the SDT).
    pub schedule: bool,
    /// The tables to send; tables of an earlier feed that are missing here stop.
    pub tables: Vec<SiTable>,
}

impl EitFeed {
    /// Bitrate of all tables together in bit/s.
    #[must_use]
    pub fn bitrate_bps(&self) -> u64 {
        self.tables.iter().map(SiTable::bitrate_bps).sum()
    }
}

/// Shared, live [`EitFeed`] of one stream. The generator replaces the value; a running
/// pipeline picks the change up on its next batch. Reading is lock-free.
#[derive(Debug, Clone, Default)]
pub struct LiveEit(Arc<ArcSwap<EitFeed>>);

impl LiveEit {
    /// Creates a handle holding an empty feed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the feed (no-op when it is unchanged, so readers see no change).
    pub fn set(&self, feed: EitFeed) {
        if **self.0.load() != feed {
            self.0.store(Arc::new(feed));
        }
    }

    /// The current feed.
    pub fn get(&self) -> Arc<EitFeed> {
        self.0.load_full()
    }

    /// Whether `seen` is still the current feed (cheap; no reference count change).
    pub(crate) fn is_current(&self, seen: &Arc<EitFeed>) -> bool {
        Arc::ptr_eq(&*self.0.load(), seen)
    }

    /// Whether both handles share the same feed slot.
    #[must_use]
    pub fn same_handle(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_per_section() {
        assert_eq!(section_packets(1), 1);
        assert_eq!(section_packets(183), 1);
        assert_eq!(section_packets(184), 2);
        assert_eq!(section_packets(4096), 23);
    }

    #[test]
    fn bitrate_of_a_part() {
        let part = SiPart {
            interval: Duration::from_secs(2),
            sections: vec![vec![0; 100], vec![0; 300]],
        };
        // 1 + 2 packets every 2 s.
        assert_eq!(part.bitrate_bps(), 3 * 188 * 8 / 2);
    }

    #[test]
    fn set_is_a_noop_for_the_same_feed() {
        let live = LiveEit::new();
        let seen = live.get();
        live.set(EitFeed::default());
        assert!(live.is_current(&seen));
        live.set(EitFeed {
            present_following: true,
            ..EitFeed::default()
        });
        assert!(!live.is_current(&seen));
    }
}
