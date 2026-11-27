//! Event information table (EIT) on PID 0x12: present/following (`table_id` 0x4E actual,
//! 0x4F other) and schedule (0x50..=0x5F actual, 0x60..=0x6F other).

use crate::descriptor::{
    Descriptor, ExtendedEventDescriptor, KnownDescriptor, ShortEventDescriptor,
};
use crate::psi::tdt_tot::{BcdDuration, UtcTime};
use crate::psi::{
    PsiError, SectionParts, TABLE_ID_EIT_PF_ACTUAL, TABLE_ID_EIT_PF_OTHER,
    TABLE_ID_EIT_SCHEDULE_ACTUAL, TABLE_ID_EIT_SCHEDULE_OTHER, chunk_by_size, loop_len_field,
    ordered_sections, take_descriptor_loop,
};
use crate::section::{CRC_LEN, LONG_HEADER_LEN, LongSection, MAX_SECTION_LENGTH};

/// Fixed bytes of the EIT body before the event loop.
const EIT_BODY_HEADER: usize = 6;
/// Room for the event loop in one section (sections may be up to 4096 bytes).
const EVENT_LOOP_BUDGET: usize =
    MAX_SECTION_LENGTH + 3 - LONG_HEADER_LEN - CRC_LEN - EIT_BODY_HEADER;
/// Length of one schedule segment.
const SEGMENT_SECS: i64 = 3 * 3600;
/// Segments per schedule table (4 days).
const SEGMENTS_PER_TABLE: i64 = 32;
/// Sections per segment.
const SECTIONS_PER_SEGMENT: usize = 8;
/// Schedule tables per direction (actual / other).
const SCHEDULE_TABLES: i64 = 16;

/// The `event_id` gammity uses for generated events: minutes since the Unix epoch of the
/// start time, modulo 65536 (AD-12). Unique within the 45-day window per service.
#[must_use]
pub fn event_id_for_start(start_unix: i64) -> u16 {
    (start_unix.div_euclid(60) & 0xFFFF) as u16
}

/// The ids of the service an EIT describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EitService {
    /// `service_id`.
    pub service_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
}

/// One event of an EIT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EitEvent {
    /// `event_id`.
    pub event_id: u16,
    /// `start_time` (may be [`UtcTime::UNDEFINED`]).
    pub start_time: UtcTime,
    /// `duration`.
    pub duration: BcdDuration,
    /// 3-bit `running_status` (see [`crate::psi::sdt::running_status`]).
    pub running_status: u8,
    /// `free_CA_mode`.
    pub free_ca_mode: bool,
    /// Descriptors (short/extended event, content, parental rating, ...), raw.
    pub descriptors: Vec<Descriptor>,
}

impl EitEvent {
    /// Creates an event from Unix start time and duration in seconds, with `event_id` from
    /// [`event_id_for_start`]. A start time outside the DVB range becomes undefined.
    #[must_use]
    pub fn new(start_unix: i64, duration_secs: u32, descriptors: Vec<Descriptor>) -> Self {
        Self {
            event_id: event_id_for_start(start_unix),
            start_time: UtcTime::from_unix(start_unix).unwrap_or(UtcTime::UNDEFINED),
            duration: BcdDuration::from_secs(duration_secs),
            running_status: 0,
            free_ca_mode: false,
            descriptors,
        }
    }

    /// Start time in Unix seconds.
    #[must_use]
    pub fn start_unix(&self) -> Option<i64> {
        self.start_time.to_unix()
    }

    /// End time in Unix seconds.
    #[must_use]
    pub fn end_unix(&self) -> Option<i64> {
        Some(self.start_unix()? + i64::from(self.duration.to_secs()?))
    }

    /// The first well-formed short event descriptor.
    #[must_use]
    pub fn short_event(&self) -> Option<ShortEventDescriptor> {
        self.descriptors.iter().find_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::ShortEvent(s))) => Some(s),
            _ => None,
        })
    }

    /// The joined text of all well-formed extended event descriptors (empty if none).
    #[must_use]
    pub fn extended_text(&self) -> String {
        let parts: Vec<ExtendedEventDescriptor> = self
            .descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::ExtendedEvent(x))) => Some(x),
                _ => None,
            })
            .collect();
        ExtendedEventDescriptor::join(&parts)
    }

    fn encoded_len(&self) -> usize {
        12 + Descriptor::loop_len(&self.descriptors)
    }
}

/// One section of an event information table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eit {
    /// `table_id` (0x4E, 0x4F, 0x50..=0x6F).
    pub table_id: u8,
    /// `service_id`.
    pub service_id: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// `segment_last_section_number`.
    pub segment_last_section_number: u8,
    /// `last_table_id`.
    pub last_table_id: u8,
    /// Events in wire order.
    pub events: Vec<EitEvent>,
}

impl SectionParts for Eit {
    fn section_number(&self) -> u8 {
        self.section_number
    }
    fn last_section_number(&self) -> u8 {
        self.last_section_number
    }
    fn same_table(&self, other: &Self) -> bool {
        self.table_id == other.table_id
            && self.service_id == other.service_id
            && self.transport_stream_id == other.transport_stream_id
            && self.original_network_id == other.original_network_id
            && self.version == other.version
            && self.current_next == other.current_next
    }
}

/// Whether `table_id` is an EIT table id.
#[must_use]
pub fn is_eit_table_id(table_id: u8) -> bool {
    (TABLE_ID_EIT_PF_ACTUAL..=0x6F).contains(&table_id)
}

impl Eit {
    /// The service ids of this section.
    #[must_use]
    pub fn service(&self) -> EitService {
        EitService {
            service_id: self.service_id,
            transport_stream_id: self.transport_stream_id,
            original_network_id: self.original_network_id,
        }
    }

    /// Whether this is an "actual transport stream" table.
    #[must_use]
    pub fn is_actual(&self) -> bool {
        self.table_id == TABLE_ID_EIT_PF_ACTUAL
            || (TABLE_ID_EIT_SCHEDULE_ACTUAL..TABLE_ID_EIT_SCHEDULE_OTHER).contains(&self.table_id)
    }

    /// Whether this is a present/following table.
    #[must_use]
    pub fn is_present_following(&self) -> bool {
        matches!(
            self.table_id,
            TABLE_ID_EIT_PF_ACTUAL | TABLE_ID_EIT_PF_OTHER
        )
    }

    /// For a schedule table, its index 0..=15 (each table covers four days).
    #[must_use]
    pub fn schedule_index(&self) -> Option<u8> {
        match self.table_id {
            id @ TABLE_ID_EIT_SCHEDULE_ACTUAL..=0x5F => Some(id - TABLE_ID_EIT_SCHEDULE_ACTUAL),
            id @ TABLE_ID_EIT_SCHEDULE_OTHER..=0x6F => Some(id - TABLE_ID_EIT_SCHEDULE_OTHER),
            _ => None,
        }
    }

    /// Parses one complete EIT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        if !is_eit_table_id(s.table_id) {
            return Err(PsiError::UnexpectedTableId(s.table_id));
        }
        let (head, mut rest) = s
            .body
            .split_at_checked(EIT_BODY_HEADER)
            .ok_or(PsiError::Truncated)?;
        let [t0, t1, n0, n1, segment_last_section_number, last_table_id] =
            <[u8; EIT_BODY_HEADER]>::try_from(head).map_err(|_| PsiError::Truncated)?;
        let mut events = Vec::new();
        while !rest.is_empty() {
            let (hdr, r) = rest.split_at_checked(10).ok_or(PsiError::Truncated)?;
            let [e0, e1, s0, s1, s2, s3, s4, d0, d1, d2] =
                <[u8; 10]>::try_from(hdr).map_err(|_| PsiError::Truncated)?;
            let len_hi = r.first().copied().unwrap_or(0);
            let (descriptors, r) = take_descriptor_loop(r)?;
            events.push(EitEvent {
                event_id: u16::from_be_bytes([e0, e1]),
                start_time: UtcTime([s0, s1, s2, s3, s4]),
                duration: BcdDuration([d0, d1, d2]),
                running_status: len_hi >> 5,
                free_ca_mode: len_hi & 0x10 != 0,
                descriptors,
            });
            rest = r;
        }
        Ok(Self {
            table_id: s.table_id,
            service_id: s.table_id_extension,
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            transport_stream_id: u16::from_be_bytes([t0, t1]),
            original_network_id: u16::from_be_bytes([n0, n1]),
            segment_last_section_number,
            last_table_id,
            events,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        if !is_eit_table_id(self.table_id) {
            return Err(PsiError::UnexpectedTableId(self.table_id));
        }
        let mut body = Vec::with_capacity(EIT_BODY_HEADER + 64);
        body.extend_from_slice(&self.transport_stream_id.to_be_bytes());
        body.extend_from_slice(&self.original_network_id.to_be_bytes());
        body.push(self.segment_last_section_number);
        body.push(self.last_table_id);
        for e in &self.events {
            body.extend_from_slice(&e.event_id.to_be_bytes());
            body.extend_from_slice(&e.start_time.0);
            body.extend_from_slice(&e.duration.0);
            let [hi, lo] = loop_len_field(Descriptor::loop_len(&e.descriptors), 0x0FFF)?;
            body.push(
                ((e.running_status & 0x07) << 5) | (u8::from(e.free_ca_mode) << 4) | (hi & 0x0F),
            );
            body.push(lo);
            Descriptor::write_loop(&e.descriptors, &mut body)?;
        }
        LongSection {
            table_id: self.table_id,
            private_indicator: true,
            table_id_extension: self.service_id,
            version: self.version,
            current_next: self.current_next,
            section_number: self.section_number,
            last_section_number: self.last_section_number,
            body: &body,
        }
        .write(MAX_SECTION_LENGTH, out)
    }

    /// Serializes into a new buffer.
    pub fn to_section(&self) -> Result<Vec<u8>, PsiError> {
        let mut out = Vec::new();
        self.serialize(&mut out)?;
        Ok(out)
    }

    /// Merges the sections of one sub-table version into a single EIT (events in section
    /// order). All sections from 0 to `last_section_number` must be present, so this suits
    /// present/following tables and complete, non-segmented schedules.
    pub fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        let ordered = ordered_sections(sections, "EIT sections")?;
        let first = ordered.first().ok_or(PsiError::Truncated)?;
        Ok(Self {
            section_number: 0,
            last_section_number: 0,
            segment_last_section_number: 0,
            events: ordered
                .iter()
                .flat_map(|s| s.events.iter().cloned())
                .collect(),
            ..(*first).clone()
        })
    }

    /// Builds the two sections of a present/following table: section 0 holds the present
    /// event, section 1 the following one (either may be empty).
    #[must_use]
    pub fn present_following(
        service: EitService,
        actual: bool,
        version: u8,
        present: Option<EitEvent>,
        following: Option<EitEvent>,
    ) -> [Self; 2] {
        let table_id = if actual {
            TABLE_ID_EIT_PF_ACTUAL
        } else {
            TABLE_ID_EIT_PF_OTHER
        };
        let section = |number: u8, event: Option<EitEvent>| Self {
            table_id,
            service_id: service.service_id,
            version: version & 0x1F,
            current_next: true,
            section_number: number,
            last_section_number: 1,
            transport_stream_id: service.transport_stream_id,
            original_network_id: service.original_network_id,
            segment_last_section_number: 1,
            last_table_id: table_id,
            events: event.into_iter().collect(),
        };
        [section(0, present), section(1, following)]
    }

    /// Builds the schedule sections for one service (EN 300 468 5.2.4, TS 101 211 4.1.4).
    ///
    /// The schedule starts at midnight UTC of the day containing `now_unix`. Each table
    /// (`0x50 + k` actual or `0x60 + k` other) covers four days in 32 segments of three
    /// hours; a segment holds up to eight sections, numbered `segment * 8 + n`. Events are
    /// placed in the segment of their start time (an event that started before midnight but
    /// is still running goes into the first segment); events without a valid start time,
    /// ended before midnight or starting 64 days or more later are left out. Segments
    /// without events up to the last used segment of a table get one empty section, and
    /// tables before the last used one are always present. Returns no sections when there
    /// are no events, and [`PsiError::TooLong`] if a segment needs more than eight sections.
    pub fn schedule(
        service: EitService,
        actual: bool,
        version: u8,
        now_unix: i64,
        events: &[EitEvent],
    ) -> Result<Vec<Self>, PsiError> {
        let midnight = now_unix - now_unix.rem_euclid(86_400);
        let mut placed: Vec<(i64, &EitEvent)> = events
            .iter()
            .filter_map(|e| {
                let start = e.start_unix()?;
                let end = e.end_unix().unwrap_or(start);
                if end <= midnight && start < midnight {
                    return None;
                }
                let segment = (start - midnight).max(0) / SEGMENT_SECS;
                (segment < SCHEDULE_TABLES * SEGMENTS_PER_TABLE).then_some((segment, e))
            })
            .collect();
        placed.sort_by_key(|&(_, e)| e.start_unix());
        let Some(last_segment) = placed.iter().map(|&(s, _)| s).max() else {
            return Ok(Vec::new());
        };
        let base = if actual {
            TABLE_ID_EIT_SCHEDULE_ACTUAL
        } else {
            TABLE_ID_EIT_SCHEDULE_OTHER
        };
        let last_table = last_segment / SEGMENTS_PER_TABLE;
        let last_table_id = base + last_table as u8;

        let mut out = Vec::new();
        for table in 0..=last_table {
            let table_id = base + table as u8;
            let first_seg = table * SEGMENTS_PER_TABLE;
            let used_last = placed
                .iter()
                .map(|&(s, _)| s)
                .filter(|s| (first_seg..first_seg + SEGMENTS_PER_TABLE).contains(s))
                .max()
                .unwrap_or(first_seg);
            let mut table_sections = Vec::new();
            for segment in first_seg..=used_last {
                let in_segment: Vec<EitEvent> = placed
                    .iter()
                    .filter(|&&(s, _)| s == segment)
                    .map(|&(_, e)| e.clone())
                    .collect();
                let chunks = chunk_by_size(&in_segment, EVENT_LOOP_BUDGET, EitEvent::encoded_len)?;
                if chunks.len() > SECTIONS_PER_SEGMENT {
                    return Err(PsiError::TooLong(chunks.len()));
                }
                let first_number = ((segment - first_seg) as usize) * SECTIONS_PER_SEGMENT;
                let segment_last = (first_number + chunks.len() - 1) as u8;
                for (i, chunk) in chunks.iter().enumerate() {
                    table_sections.push(Self {
                        table_id,
                        service_id: service.service_id,
                        version: version & 0x1F,
                        current_next: true,
                        section_number: (first_number + i) as u8,
                        last_section_number: 0,
                        transport_stream_id: service.transport_stream_id,
                        original_network_id: service.original_network_id,
                        segment_last_section_number: segment_last,
                        last_table_id,
                        events: chunk.to_vec(),
                    });
                }
            }
            let last_section = table_sections.last().map_or(0, |s| s.section_number);
            for s in &mut table_sections {
                s.last_section_number = last_section;
            }
            out.extend(table_sections);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{ContentEntry, Language, ParentalRatingEntry};
    use crate::text::Charset;

    const SVC: EitService = EitService {
        service_id: 0x0102,
        transport_stream_id: 0x42,
        original_network_id: 0x2210,
    };
    // 2025-11-28 00:00:00 UTC.
    const DAY: i64 = 1_764_288_000;

    fn event(start: i64, secs: u32, name: &str) -> EitEvent {
        let mut descriptors = vec![
            KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
                Language(*b"nld"),
                name,
                "Korte beschrijving",
                Charset::Utf8,
            ))
            .to_descriptor()
            .expect("descriptor"),
            KnownDescriptor::Content(vec![ContentEntry {
                level1: 2,
                level2: 0,
                user_byte: 0,
            }])
            .to_descriptor()
            .expect("descriptor"),
            KnownDescriptor::ParentalRating(vec![ParentalRatingEntry {
                country: *b"NLD",
                rating: 9,
            }])
            .to_descriptor()
            .expect("descriptor"),
        ];
        let long = "Een lange beschrijving met accenten: café, naïef, één. ".repeat(12);
        for x in ExtendedEventDescriptor::split(Language(*b"nld"), &long, Charset::Utf8) {
            descriptors.push(
                KnownDescriptor::ExtendedEvent(x)
                    .to_descriptor()
                    .expect("descriptor"),
            );
        }
        EitEvent::new(start, secs, descriptors)
    }

    #[test]
    fn event_id_is_minutes_since_epoch() {
        assert_eq!(event_id_for_start(0), 0);
        assert_eq!(event_id_for_start(60 * 65_537), 1);
        assert_eq!(event_id_for_start(-60), 0xFFFF);
    }

    #[test]
    fn present_following_roundtrip() {
        let [p, f] = Eit::present_following(
            SVC,
            true,
            7,
            Some(event(DAY + 3600, 1800, "Journaal")),
            Some(event(DAY + 5400, 3600, "Film")),
        );
        for (section, number) in [(&p, 0), (&f, 1)] {
            let bytes = section.to_section().expect("serialize");
            assert_eq!(bytes[0], TABLE_ID_EIT_PF_ACTUAL);
            let back = Eit::parse(&bytes).expect("parse");
            assert_eq!(&back, section);
            assert_eq!(back.section_number, number);
            assert!(back.is_actual() && back.is_present_following());
        }
        let e = &p.events[0];
        assert_eq!(e.start_unix(), Some(DAY + 3600));
        assert_eq!(e.end_unix(), Some(DAY + 5400));
        assert_eq!(
            e.short_event().map(|s| s.event_name.decode()).as_deref(),
            Some("Journaal")
        );
        assert!(
            e.extended_text()
                .starts_with("Een lange beschrijving met accenten: café")
        );
        assert_eq!(e.extended_text().chars().count(), 55 * 12);
        let merged = Eit::merge(&[f, p.clone()]).expect("merge");
        assert_eq!(merged.events.len(), 2);

        let [other, _] = Eit::present_following(SVC, false, 0, None, None);
        let bytes = other.to_section().expect("serialize");
        assert_eq!(bytes[0], TABLE_ID_EIT_PF_OTHER);
        assert!(!Eit::parse(&bytes).expect("parse").is_actual());
    }

    #[test]
    fn schedule_segments() {
        let now = DAY + 10 * 3600;
        let events = vec![
            // Started yesterday, still running: first segment.
            event(DAY - 1800, 3600, "Nacht"),
            // Ended yesterday: dropped.
            event(DAY - 7200, 3600, "Oud"),
            event(DAY + 4 * 3600, 3600, "Vier"),
            event(DAY + 4 * 3600 + 3600, 3600, "Vijf"),
            // Day 5: second table, segment 32 + 8 = 40 -> index 8 in table 0x51.
            event(DAY + 5 * 86_400, 3600, "Later"),
            // 64 days ahead: dropped.
            event(DAY + 64 * 86_400, 3600, "Te laat"),
        ];
        let sections = Eit::schedule(SVC, true, 3, now, &events).expect("schedule");
        let t0: Vec<&Eit> = sections.iter().filter(|s| s.table_id == 0x50).collect();
        let t1: Vec<&Eit> = sections.iter().filter(|s| s.table_id == 0x51).collect();
        assert_eq!(t0.len() + t1.len(), sections.len());
        // Table 0x50: segments 0 and 1 (00:00-06:00) are used.
        assert_eq!(
            t0.iter().map(|s| s.section_number).collect::<Vec<_>>(),
            [0, 8]
        );
        assert_eq!(t0[0].events.len(), 1);
        assert_eq!(t0[1].events.len(), 2);
        assert!(
            t0.iter()
                .all(|s| s.last_section_number == 8 && s.last_table_id == 0x51)
        );
        assert_eq!(t0[1].segment_last_section_number, 8);
        // Table 0x51: empty segments 0..=7, then segment 8 with one event.
        assert_eq!(t1.len(), 9);
        assert!(t1[..8].iter().all(|s| s.events.is_empty()));
        assert_eq!(t1[8].section_number, 64);
        assert_eq!(t1[8].events[0].start_unix(), Some(DAY + 5 * 86_400));
        for s in &sections {
            let bytes = s.to_section().expect("serialize");
            assert_eq!(&Eit::parse(&bytes).expect("parse"), s);
            assert_eq!(s.schedule_index(), Some(s.table_id - 0x50));
        }
        assert!(
            Eit::schedule(SVC, false, 0, now, &[])
                .expect("empty")
                .is_empty()
        );
        let other = Eit::schedule(SVC, false, 0, now, &events[2..3]).expect("other");
        assert_eq!(other[0].table_id, 0x60);
    }

    #[test]
    fn segment_overflow_is_an_error() {
        // 3 hours of one-minute events with large descriptors cannot fit 8 sections.
        let events: Vec<EitEvent> = (0..180).map(|i| event(DAY + i * 60, 60, "Kort")).collect();
        assert!(matches!(
            Eit::schedule(SVC, true, 0, DAY, &events),
            Err(PsiError::TooLong(_))
        ));
    }
}
