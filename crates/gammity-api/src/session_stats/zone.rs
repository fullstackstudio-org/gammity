//! The time zone the statistics count days in: the server's own (the system zone), or the IANA
//! zone a request names with `tz`. A day is a calendar day of that zone, so a day that has a
//! daylight-saving change is 23 or 25 hours long and still one bucket.
//!
//! The day *files* stay UTC days (see [`super::store`]); only the grouping by day, the meaning
//! of a date in `from` and `to`, and the names of exported files follow the zone.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// A zone and the name it is shown under.
#[derive(Debug, Clone)]
pub struct StatsZone {
    tz: TimeZone,
    name: String,
}

impl StatsZone {
    /// The zone of the server (`TZ`, else `/etc/localtime`); UTC when it cannot be told.
    #[must_use]
    pub fn system() -> Self {
        Self::from_tz(TimeZone::system())
    }

    /// The zone with this IANA name (`Europe/Amsterdam`), `None` when it is unknown.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        let tz = TimeZone::get(name.trim()).ok()?;
        Some(Self::from_tz(tz))
    }

    /// UTC.
    #[must_use]
    pub fn utc() -> Self {
        Self {
            tz: TimeZone::UTC,
            name: "UTC".to_owned(),
        }
    }

    fn from_tz(tz: TimeZone) -> Self {
        let name = tz.iana_name().map_or_else(
            || {
                // A zone without an IANA name (a POSIX `TZ` string): say its offset now.
                let offset = tz.to_offset(Timestamp::now());
                if offset.seconds() == 0 {
                    "UTC".to_owned()
                } else {
                    format!("UTC{offset}")
                }
            },
            str::to_owned,
        );
        Self { tz, name }
    }

    /// The name shown to people and returned by the API.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    fn date_of(&self, ms: i64) -> Option<Date> {
        let ts = Timestamp::from_millisecond(ms).ok()?;
        Some(ts.to_zoned_datetime(self.tz.clone()).date())
    }

    /// `YYYY-MM-DD` of the calendar day `ms` falls on in this zone.
    #[must_use]
    pub fn day_name(&self, ms: i64) -> String {
        self.date_of(ms).map_or_else(
            || super::record::day_name(super::record::day_of(ms)),
            |d| format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day()),
        )
    }

    /// The clock hour `ms` falls in, as `YYYY-MM-DDTHH:00+HH:MM` (start of the hour and its UTC
    /// offset, so the repeated hour of a fall-back change has two distinct keys).
    #[must_use]
    pub fn hour_name(&self, ms: i64) -> String {
        let Ok(ts) = Timestamp::from_millisecond(ms) else {
            return String::new();
        };
        let z = ts.to_zoned_datetime(self.tz.clone());
        let secs = self.tz.to_offset(ts).seconds();
        let (sign, abs) = if secs < 0 { ('-', -secs) } else { ('+', secs) };
        format!(
            "{:04}-{:02}-{:02}T{:02}:00{sign}{:02}:{:02}",
            z.year(),
            z.month(),
            z.day(),
            z.hour(),
            abs / 3600,
            abs % 3600 / 60
        )
    }

    /// The first moment (ms since the epoch) of the civil date `year-month-day`; when midnight
    /// does not exist that day (a change at 00:00), the first moment that does.
    #[must_use]
    pub fn day_start_ms(&self, year: i16, month: i8, day: i8) -> Option<i64> {
        let date = Date::new(year, month, day).ok()?;
        let zoned = date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(self.tz.clone())
            .ok()?;
        Some(zoned.timestamp().as_millisecond())
    }

    /// The first moment of the day after the civil date.
    #[must_use]
    pub fn next_day_start_ms(&self, year: i16, month: i8, day: i8) -> Option<i64> {
        let next = Date::new(year, month, day).ok()?.tomorrow().ok()?;
        self.day_start_ms(next.year(), next.month(), next.day())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ams() -> StatsZone {
        StatsZone::named("Europe/Amsterdam").unwrap()
    }

    fn ms(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn a_day_is_a_calendar_day_of_the_zone() {
        let z = ams();
        assert_eq!(z.name(), "Europe/Amsterdam");
        // 23:30 UTC on 1 December is already 2 December in Amsterdam (UTC+1).
        assert_eq!(z.day_name(ms("2026-12-01T23:30:00Z")), "2026-12-02");
        assert_eq!(z.day_name(ms("2026-12-01T22:59:59Z")), "2026-12-01");
        assert_eq!(
            StatsZone::utc().day_name(ms("2026-12-01T23:30:00Z")),
            "2026-12-01"
        );
        // Summer time is UTC+2.
        assert_eq!(z.day_name(ms("2026-07-01T22:00:00Z")), "2026-07-02");
    }

    #[test]
    fn dates_start_at_local_midnight_and_dst_days_have_23_or_25_hours() {
        let z = ams();
        assert_eq!(
            z.day_start_ms(2026, 12, 2),
            Some(ms("2026-12-01T23:00:00Z"))
        );
        let hours = |y, m, d| {
            (z.next_day_start_ms(y, m, d).unwrap() - z.day_start_ms(y, m, d).unwrap()) / 3_600_000
        };
        // Spring forward 2026-03-29, fall back 2026-10-25, an ordinary day in between.
        assert_eq!(hours(2026, 3, 29), 23);
        assert_eq!(hours(2026, 10, 25), 25);
        assert_eq!(hours(2026, 6, 1), 24);
        // The last hour of the long day and the first of the next fall in different buckets.
        let start = z.day_start_ms(2026, 10, 25).unwrap();
        let next = z.next_day_start_ms(2026, 10, 25).unwrap();
        assert_eq!(z.day_name(start), "2026-10-25");
        assert_eq!(z.day_name(next - 1), "2026-10-25");
        assert_eq!(z.day_name(next), "2026-10-26");
    }

    #[test]
    fn hours_carry_their_offset_so_a_repeated_hour_has_two_keys() {
        let z = ams();
        assert_eq!(
            z.hour_name(ms("2026-12-01T10:15:00Z")),
            "2026-12-01T11:00+01:00"
        );
        // Clocks go back at 03:00 local on 25 October: 02:xx happens twice.
        assert_eq!(
            z.hour_name(ms("2026-10-25T00:30:00Z")),
            "2026-10-25T02:00+02:00"
        );
        assert_eq!(
            z.hour_name(ms("2026-10-25T01:30:00Z")),
            "2026-10-25T02:00+01:00"
        );
        assert_eq!(
            StatsZone::utc().hour_name(ms("2026-12-01T10:15:00Z")),
            "2026-12-01T10:00+00:00"
        );
    }

    #[test]
    fn unknown_zones_are_refused_and_nonsense_dates_have_no_start() {
        assert!(StatsZone::named("Mars/Olympus").is_none());
        assert!(ams().day_start_ms(2026, 2, 30).is_none());
    }

    #[test]
    fn the_system_zone_always_has_a_name() {
        assert!(!StatsZone::system().name().is_empty());
    }
}
