//! Custom tables: complete sections the operator defined, put into the carousel of a stream
//! ([`PsiCarousel`](super::PsiCarousel)) or a multiplex ([`MuxSi`](crate::mux::MuxSi)) next to
//! the generated tables, or instead of one of them.
//!
//! - **Replace.** A table in `replace` mode takes the place of the generated table with the
//!   same identity ([`table_identity`]: `table_id` alone for the tables a transport stream
//!   carries once, `table_id` plus extension for the rest). The generator asks
//!   [`CustomTables::replaces`] before it puts a table into the carousel and leaves it out.
//!   The first version of the custom table follows the version the generated table had, so
//!   receivers notice the change.
//! - **Add.** A table in `add` mode whose identity a generated table has after all (the
//!   config could not know, for example the PMT of a program number taken from the input) is
//!   held back while that table is generated: the generated one wins, with a warning.
//! - **PIDs.** A table is held back while its PID carries an elementary stream or a PMT of
//!   the output.
//! - **Time.** A TDT or TOT without a fixed time gets the clock written into `UTC_time` at
//!   every repetition.
//!
//! Versions belong to the carousel: a table only gets a new version when its content
//! changes. Nothing here runs per packet; [`CustomTables::apply`] runs when the generated
//! tables or the output PIDs change and [`CustomTables::tick`] when a time table is due.

use std::time::Duration;

use gammity_ts::psi::{TABLE_ID_TOT, table_identity};
use gammity_ts::{UtcTime, crc32_mpeg2};
use tokio::time::Instant;

use super::carousel::{Carousel, TableKey};

/// One custom table as the runtime sends it (compiled from the config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomTableSpec {
    /// Name for logs.
    pub label: String,
    /// The PID it goes out on.
    pub pid: u16,
    /// Repetition interval.
    pub interval: Duration,
    /// Sent instead of the generated table with the same identity.
    pub replace: bool,
    /// `table_id` of the sections.
    pub table_id: u8,
    /// `table_id_extension` (0 for short sections).
    pub extension: u16,
    /// Complete sections, CRC included (the carousel sets the version).
    pub sections: Vec<Vec<u8>>,
    /// TDT or TOT whose `UTC_time` is the clock at every repetition.
    pub live_time: bool,
}

impl CustomTableSpec {
    /// `(table_id, extension)` as [`table_identity`] defines it.
    #[must_use]
    pub fn identity(&self) -> (u8, u16) {
        table_identity(self.table_id, self.extension)
    }

    /// The carousel key of the table.
    #[must_use]
    pub fn key(&self) -> TableKey {
        TableKey {
            table_id: self.table_id,
            extension: self.extension,
        }
    }
}

/// Why a table is not sent right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A generated table with the same identity is sent (mode `add`).
    Generated,
    /// The PID carries an elementary stream or a PMT.
    PidBusy,
    /// The carousel refused the sections.
    Invalid,
}

#[derive(Debug)]
struct Slot {
    spec: CustomTableSpec,
    /// In the carousel.
    active: bool,
    /// Why it is held back (logged once per reason).
    held: Option<Held>,
    /// Next rewrite of `UTC_time` (live time tables).
    next_time: Option<Instant>,
}

/// The custom tables of one stream or multiplex. See the module docs.
#[derive(Debug, Default)]
pub struct CustomTables {
    owner: String,
    slots: Vec<Slot>,
}

/// Unix seconds of the system clock.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Writes `utc` into the `UTC_time` of a TDT or TOT section (and the CRC of a TOT).
fn stamp_time(section: &mut [u8], utc: UtcTime) {
    if let Some(field) = section.get_mut(3..8) {
        field.copy_from_slice(&utc.0);
    }
    if section.first() == Some(&TABLE_ID_TOT) && section.len() >= 12 {
        let end = section.len() - 4;
        let crc = crc32_mpeg2(&section[..end]);
        section[end..].copy_from_slice(&crc.to_be_bytes());
    }
}

impl CustomTables {
    /// The tables `specs` of `owner` (a stream or multiplex id, for logs).
    #[must_use]
    pub fn new(owner: impl Into<String>, specs: Vec<CustomTableSpec>) -> Self {
        Self {
            owner: owner.into(),
            slots: specs
                .into_iter()
                .map(|spec| Slot {
                    spec,
                    active: false,
                    held: None,
                    next_time: None,
                })
                .collect(),
        }
    }

    /// No custom tables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The specs, in config order.
    pub fn specs(&self) -> impl Iterator<Item = &CustomTableSpec> {
        self.slots.iter().map(|s| &s.spec)
    }

    /// Whether a custom table in `replace` mode takes the place of the generated table
    /// `key`: the generator must leave that table out of the carousel.
    #[must_use]
    pub fn replaces(&self, key: TableKey) -> bool {
        let identity = table_identity(key.table_id, key.extension);
        self.slots
            .iter()
            .any(|s| s.spec.replace && s.spec.identity() == identity)
    }

    /// Whether `key` is the key of a custom table in the carousel (so a generator never
    /// removes it).
    #[must_use]
    pub fn owns(&self, key: TableKey) -> bool {
        self.slots.iter().any(|s| s.active && s.spec.key() == key)
    }

    /// Puts the tables into `carousel`, or takes them out while they are held back.
    /// `busy_pids` are the PIDs of the elementary streams and PMTs of the output. The
    /// generated tables are the other keys of the carousel.
    pub fn apply(&mut self, carousel: &mut Carousel, busy_pids: &[u16], now: Instant) {
        if self.slots.is_empty() {
            return;
        }
        let own: Vec<TableKey> = self
            .slots
            .iter()
            .filter(|s| s.active)
            .map(|s| s.spec.key())
            .collect();
        let generated: Vec<(u8, u16)> = carousel
            .keys()
            .filter(|k| !own.contains(k))
            .map(|k| table_identity(k.table_id, k.extension))
            .collect();
        for i in 0..self.slots.len() {
            let held = {
                let s = &self.slots[i];
                if busy_pids.contains(&s.spec.pid) {
                    Some(Held::PidBusy)
                } else if !s.spec.replace && generated.contains(&s.spec.identity()) {
                    Some(Held::Generated)
                } else {
                    None
                }
            };
            match held {
                Some(reason) => self.hold(i, carousel, reason),
                None => self.put(i, carousel, now),
            }
        }
    }

    fn hold(&mut self, i: usize, carousel: &mut Carousel, reason: Held) {
        let owner = self.owner.clone();
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        if s.active {
            carousel.remove(s.spec.key());
            s.active = false;
        }
        if s.held != Some(reason) {
            s.held = Some(reason);
            let why = match reason {
                Held::Generated => {
                    "gammity generates a table with the same table_id and extension (use mode replace)"
                }
                Held::PidBusy => "its PID carries an elementary stream or a PMT of the output",
                Held::Invalid => "the carousel refused its sections",
            };
            tracing::warn!(owner = %owner, table = %s.spec.label, pid = s.spec.pid, "custom table not sent: {why}");
        }
    }

    fn put(&mut self, i: usize, carousel: &mut Carousel, now: Instant) {
        let Some(s) = self.slots.get(i) else { return };
        if s.active || s.held == Some(Held::Invalid) {
            return;
        }
        let key = s.spec.key();
        if s.spec.replace {
            // Continue after the version of the table this one replaces.
            let identity = s.spec.identity();
            if let Some(v) = carousel
                .version_where(|k| k != key && table_identity(k.table_id, k.extension) == identity)
            {
                carousel.seed_version(key, v);
            }
        }
        let ok = self.send(i, carousel, now);
        let owner = self.owner.clone();
        if let Some(s) = self.slots.get_mut(i) {
            if ok {
                s.active = true;
                if s.held.take().is_some() {
                    tracing::info!(owner = %owner, table = %s.spec.label, "custom table sent again");
                }
            } else if s.held != Some(Held::Invalid) {
                self.hold(i, carousel, Held::Invalid);
            }
        }
    }

    /// Puts the sections of slot `i` into the carousel (with the clock in time tables).
    fn send(&mut self, i: usize, carousel: &mut Carousel, now: Instant) -> bool {
        let Some(s) = self.slots.get_mut(i) else {
            return false;
        };
        let (key, pid) = (s.spec.key(), s.spec.pid);
        let result = if s.spec.live_time {
            let Some(utc) = UtcTime::from_unix(unix_now()) else {
                return false;
            };
            let mut section = s.spec.sections.first().cloned().unwrap_or_default();
            stamp_time(&mut section, utc);
            s.next_time = Some(now + s.spec.interval);
            // The rewrite drives the repetition: the carousel interval is only a fallback.
            let result = carousel.set_sections(key, pid, s.spec.interval * 2, &[&section], now);
            if result.is_ok() {
                // The time is written in whole seconds: a rewrite within the same second
                // leaves the content as it was, and the carousel would only repeat the
                // table at its fallback interval (twice the interval).
                carousel.make_due(key, now);
            }
            result
        } else {
            let refs: Vec<&[u8]> = s.spec.sections.iter().map(Vec::as_slice).collect();
            carousel.set_sections(key, pid, s.spec.interval, &refs, now)
        };
        if let Err(e) = &result {
            tracing::warn!(owner = %self.owner, table = %s.spec.label, error = %e, "custom table refused");
        }
        result.is_ok()
    }

    /// Rewrites the time tables that are due.
    pub fn tick(&mut self, carousel: &mut Carousel, now: Instant) {
        for i in 0..self.slots.len() {
            let due = self
                .slots
                .get(i)
                .is_some_and(|s| s.active && s.next_time.is_some_and(|t| now >= t));
            if due {
                self.send(i, carousel, now);
            }
        }
    }

    /// Takes every custom table out of `carousel` (the tables are about to be replaced).
    pub fn clear(&mut self, carousel: &mut Carousel) {
        for s in &mut self.slots {
            if s.active {
                carousel.remove(s.spec.key());
                s.active = false;
            }
        }
    }

    /// When the next time table is due.
    #[must_use]
    pub fn next_due(&self) -> Option<Instant> {
        self.slots
            .iter()
            .filter(|s| s.active)
            .filter_map(|s| s.next_time)
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::TsBatch;
    use gammity_ts::packet::TS_PACKET_SIZE;
    use gammity_ts::{Pat, PatEntry, TsPacket};

    fn pat(tsid: u16, pmt: u16) -> Vec<u8> {
        Pat::new(
            tsid,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: pmt,
            }],
        )
        .to_section()
        .expect("pat")
    }

    fn spec(sections: Vec<Vec<u8>>, pid: u16, replace: bool) -> CustomTableSpec {
        let s = &sections[0];
        CustomTableSpec {
            label: "t".to_owned(),
            pid,
            interval: Duration::from_millis(100),
            replace,
            table_id: s[0],
            extension: u16::from_be_bytes([s[3], s[4]]),
            sections,
            live_time: false,
        }
    }

    fn versions(c: &mut Carousel, now: Instant) -> Vec<(u16, u8)> {
        let mut b = TsBatch::new();
        c.emit_due(now, &mut b);
        b.iter()
            .map(|p: &[u8; TS_PACKET_SIZE]| {
                let pkt = TsPacket::new(p);
                let payload = pkt.payload().expect("payload");
                (pkt.pid(), (payload[6] >> 1) & 0x1F)
            })
            .collect()
    }

    #[test]
    fn replace_takes_the_place_with_a_new_version() {
        let t0 = Instant::now();
        // As in the stream and the multiplex: versions are remembered in a store, so the
        // version of a table that left the carousel is still known.
        let mut c = Carousel::new().with_version_store(
            super::super::carousel::PsiVersionStore::new(),
            crate::stream::StreamId::new("s"),
        );
        let generated = TableKey {
            table_id: 0,
            extension: 1,
        };
        // The generated PAT went out twice already: version 1.
        c.set_sections(
            generated,
            0,
            Duration::from_millis(100),
            &[&pat(1, 0x100)],
            t0,
        )
        .expect("set");
        c.set_sections(
            generated,
            0,
            Duration::from_millis(100),
            &[&pat(1, 0x101)],
            t0,
        )
        .expect("set");
        assert_eq!(c.version(generated), Some(1));
        let mut custom = CustomTables::new("s", vec![spec(vec![pat(7, 0x200)], 0, true)]);
        assert!(
            custom.replaces(generated),
            "identity of a PAT ignores the tsid"
        );
        // The generator leaves its table out, then the custom one goes in.
        c.remove(generated);
        custom.apply(&mut c, &[], t0);
        let key = TableKey {
            table_id: 0,
            extension: 7,
        };
        assert_eq!(c.version(key), Some(2));
        assert!(custom.owns(key));
        assert_eq!(versions(&mut c, t0), vec![(0, 2)]);
    }

    #[test]
    fn add_is_held_while_the_table_is_generated_and_a_busy_pid_holds_it() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let generated = TableKey {
            table_id: 0,
            extension: 1,
        };
        c.set_sections(
            generated,
            0,
            Duration::from_millis(100),
            &[&pat(1, 0x100)],
            t0,
        )
        .expect("set");
        let mut custom = CustomTables::new("s", vec![spec(vec![pat(7, 0x200)], 0, false)]);
        custom.apply(&mut c, &[], t0);
        assert_eq!(c.len(), 1, "the generated PAT wins");
        c.remove(generated);
        custom.apply(&mut c, &[], t0);
        assert_eq!(c.len(), 1);
        assert!(
            c.version(TableKey {
                table_id: 0,
                extension: 7
            })
            .is_some()
        );
        // The PID becomes an elementary stream: the table stops.
        custom.apply(&mut c, &[0], t0);
        assert!(c.is_empty());
    }

    #[test]
    fn time_tables_carry_the_clock() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let tdt = vec![0x70, 0x70, 0x05, 0, 0, 0, 0, 0];
        let mut s = spec(vec![tdt], 0x14, false);
        s.extension = 0;
        s.live_time = true;
        s.interval = Duration::from_secs(1);
        let mut custom = CustomTables::new("s", vec![s]);
        custom.apply(&mut c, &[], t0);
        assert_eq!(custom.next_due(), Some(t0 + Duration::from_secs(1)));
        let mut b = TsBatch::new();
        c.emit_due(t0, &mut b);
        let p = b.iter().next().copied().expect("a TDT");
        let pkt = TsPacket::new(&p);
        let payload = pkt.payload().expect("payload");
        let utc = UtcTime(payload[4..9].try_into().expect("5 bytes"));
        let sent = utc.to_unix().expect("valid time");
        assert!((sent - unix_now()).abs() <= 2, "the TDT carries the clock");
        custom.tick(&mut c, t0 + Duration::from_secs(1));
        assert_eq!(custom.next_due(), Some(t0 + Duration::from_secs(2)));
    }

    /// The clock has a resolution of one second, the interval can be shorter: every rewrite
    /// must still go out, also when it falls in the same second as the one before.
    #[test]
    fn time_tables_repeat_at_an_interval_shorter_than_a_second() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let mut s = spec(vec![vec![0x70, 0x70, 0x05, 0, 0, 0, 0, 0]], 0x14, false);
        s.extension = 0;
        s.live_time = true;
        s.interval = Duration::from_millis(250);
        let mut custom = CustomTables::new("s", vec![s]);
        custom.apply(&mut c, &[], t0);
        for step in 0..8u32 {
            let at = t0 + Duration::from_millis(250) * step;
            custom.tick(&mut c, at);
            let mut b = TsBatch::new();
            c.emit_due(at, &mut b);
            assert_eq!(b.iter().count(), 1, "one TDT packet at step {step}");
        }
    }
}
