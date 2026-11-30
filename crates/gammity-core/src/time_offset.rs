//! The local time offset of a TOT (EN 300 468 section 6.2.20), shared by the stream PSI
//! carousel and the multiplex SI.
//!
//! With an IANA zone the current offset, the next change and the offset after it come from
//! `jiff`, so daylight saving time needs no configuration. A fixed offset never changes: the
//! descriptor then carries the current time as `time_of_change` and the same offset as next.

use gammity_ts::UtcTime;
use gammity_ts::descriptor::LocalTimeOffsetEntry;

/// Where the offset of a TOT comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TotOffset {
    /// Follow an IANA zone, such as `Europe/Amsterdam`, including its daylight saving changes.
    Zone(String),
    /// A fixed offset in minutes east of UTC.
    Fixed(i32),
}

/// The local time offset descriptor content of a generated TOT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotSpec {
    /// ISO 3166-1 alpha-3 country code.
    pub country: [u8; 3],
    /// 6-bit `country_region_id`.
    pub region_id: u8,
    /// Current offset source.
    pub offset: TotOffset,
}

/// The local time offset entry of `spec` at `unix` (`utc` is the same instant as a DVB time).
/// `who` names the stream or multiplex in log messages. `None` when the zone is unknown.
#[must_use]
pub fn local_time_offset_entry(
    spec: &TotSpec,
    unix: i64,
    utc: UtcTime,
    who: &str,
) -> Option<LocalTimeOffsetEntry> {
    let (current, change, next) = match &spec.offset {
        TotOffset::Fixed(minutes) => (*minutes, utc, *minutes),
        TotOffset::Zone(zone) => {
            let tz = match jiff::tz::TimeZone::get(zone) {
                Ok(tz) => tz,
                Err(e) => {
                    tracing::warn!(who, timezone = %zone, error = %e, "unknown time zone; no TOT");
                    return None;
                }
            };
            let now = jiff::Timestamp::from_second(unix).ok()?;
            let minutes = |secs: i32| -> i32 { secs / 60 };
            let current = minutes(tz.to_offset(now).seconds());
            let (change, next) = tz
                .following(now)
                .next()
                .and_then(|t| {
                    let at = UtcTime::from_unix(t.timestamp().as_second())?;
                    Some((at, minutes(t.offset().seconds())))
                })
                .unwrap_or((utc, current));
            (current, change, next)
        }
    };
    let negative = current < 0;
    if next != 0 && (next < 0) != negative && current != 0 {
        tracing::warn!(
            who,
            "local time offset changes sign; the next offset is approximate"
        );
    }
    let magnitude = |m: i32| u16::try_from(m.unsigned_abs()).unwrap_or(u16::MAX);
    Some(LocalTimeOffsetEntry {
        country: spec.country,
        region_id: spec.region_id & 0x3F,
        negative,
        offset_minutes: magnitude(current),
        time_of_change: change,
        next_offset_minutes: magnitude(next),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::stages::carousel::tot_section;
    use gammity_ts::Tot;

    fn nl() -> TotSpec {
        TotSpec {
            country: *b"NLD",
            region_id: 0,
            offset: TotOffset::Zone("Europe/Amsterdam".to_owned()),
        }
    }

    fn section(spec: &TotSpec, unix: i64) -> Vec<u8> {
        let utc = UtcTime::from_unix(unix).expect("time");
        tot_section(spec, unix, utc, "test").expect("TOT")
    }

    // 2026-03-01 12:00:00 UTC, before the March DST change.
    const WINTER: i64 = 1_772_366_400;
    // 2026-03-29 01:00:05 UTC: five seconds after Amsterdam went to summer time.
    const SUMMER: i64 = 1_774_746_005;

    #[test]
    fn winter_tot_matches_the_reference_bytes() {
        // Built independently (python: MJD, BCD and CRC_32 of the spec): +01:00 now, change at
        // 2026-03-29 01:00:00 UTC to +02:00.
        let expected = hex("73701aeeac120000f00f580d4e4c44020100eec801000002004d00c68f");
        assert_eq!(section(&nl(), WINTER), expected);
    }

    #[test]
    fn tot_across_the_dst_change() {
        let after = section(&nl(), SUMMER);
        assert_eq!(
            after,
            hex("73701aeec8010005f00f580d4e4c44020200ef9a0100000100d6fa81af"),
            "+02:00 now, change on 2026-10-25 01:00:00 UTC back to +01:00"
        );
        let tot = Tot::parse(&after).expect("valid CRC");
        let e = &tot.local_time_offsets()[0];
        assert_eq!((e.offset(), e.next_offset()), (120, 60));
        // One second before the change the current offset is still +01:00.
        let before = Tot::parse(&section(&nl(), 1_774_746_000 - 1)).expect("TOT");
        let e = &before.local_time_offsets()[0];
        assert_eq!((e.offset(), e.next_offset()), (60, 120));
        assert_eq!(e.time_of_change.to_unix(), Some(1_774_746_000));
    }

    #[test]
    fn fixed_offset_has_no_change() {
        let spec = TotSpec {
            offset: TotOffset::Fixed(60),
            ..nl()
        };
        let expected = hex("73701aeeac120000f00f580d4e4c44020100eeac1200000100b349904c");
        assert_eq!(section(&spec, WINTER), expected);
        // Negative offsets set the polarity bit.
        let spec = TotSpec {
            offset: TotOffset::Fixed(-210),
            ..nl()
        };
        let tot = Tot::parse(&section(&spec, WINTER)).expect("TOT");
        let e = &tot.local_time_offsets()[0];
        assert!(e.negative);
        assert_eq!((e.offset(), e.next_offset()), (-210, -210));
    }

    #[test]
    fn unknown_zone_gives_no_tot() {
        let spec = TotSpec {
            offset: TotOffset::Zone("Mars/Olympus".to_owned()),
            ..nl()
        };
        let utc = UtcTime::from_unix(WINTER).expect("time");
        assert!(tot_section(&spec, WINTER, utc, "test").is_none());
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }
}
