//! The stored record of a finished session: building it from what the registry reports, the
//! IP truncation of `settings.sessions.record_ip`, and the UTC calendar helpers the day files
//! and the range filters need (no date crate: the formats are fixed).

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_core::SessionEnd;

use crate::dto::SessionRecord;
use crate::monitoring::rfc3339_utc;

/// Longest `User-Agent` kept in a record.
const MAX_USER_AGENT: usize = 256;
/// Longest user name kept in a record.
const MAX_USER: usize = 128;

/// Milliseconds since the Unix epoch.
#[must_use]
pub fn unix_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// The moment `ms` milliseconds after the Unix epoch.
#[must_use]
pub fn from_unix_ms(ms: i64) -> SystemTime {
    if ms >= 0 {
        UNIX_EPOCH + std::time::Duration::from_millis(ms.unsigned_abs())
    } else {
        UNIX_EPOCH - std::time::Duration::from_millis(ms.unsigned_abs())
    }
}

/// `2026-11-28T12:34:56.789Z` for `ms` since the epoch.
#[must_use]
pub fn rfc3339_ms(ms: i64) -> String {
    rfc3339_utc(from_unix_ms(ms))
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
#[must_use]
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day number (days since 1970-01-01).
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The UTC day number (days since the epoch) of a moment.
#[must_use]
pub fn day_of(ms: i64) -> i64 {
    ms.div_euclid(86_400_000)
}

/// `YYYY-MM-DD` of a day number.
#[must_use]
pub fn day_name(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The day number of `YYYY-MM-DD`.
#[must_use]
pub fn parse_day(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(r)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Reject 2026-02-31 and the like: the date must survive the round trip.
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

/// Parses an RFC 3339 timestamp (`2026-11-28T12:34:56Z`, optional fraction, `Z` or a
/// `+HH:MM` offset) into milliseconds since the epoch.
#[must_use]
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once(['T', 't', ' '])?;
    let day = parse_day(date)?;
    let rest = rest.trim_end();
    let (clock, offset_ms) = if let Some(c) = rest.strip_suffix(['Z', 'z']) {
        (c, 0)
    } else {
        let i = rest.rfind(['+', '-']).filter(|&i| i >= 8)?;
        let (c, off) = rest.split_at(i);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let (h, m) = off[1..].split_once(':')?;
        let minutes = h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?;
        (c, sign * minutes * 60_000)
    };
    let (hms, frac) = clock.split_once('.').unwrap_or((clock, ""));
    let mut parts = hms.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h > 23 || m > 59 || s > 60 {
        return None;
    }
    if !frac.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let millis: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    Some(day * 86_400_000 + ((h * 60 + m) * 60 + s) * 1000 + millis - offset_ms)
}

/// The network of an address: the /24 of an IPv4 address, the /48 of an IPv6 address.
#[must_use]
pub fn truncate_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            IpAddr::from([o[0], o[1], o[2], 0])
        }
        IpAddr::V6(v6) => {
            let mut o = v6.octets();
            o[6..].fill(0);
            IpAddr::from(o)
        }
    }
}

/// The address as it is stored: in full, or only its network.
#[must_use]
pub fn stored_ip(ip: IpAddr, record_ip: bool) -> String {
    if record_ip {
        ip.to_string()
    } else {
        truncate_ip(ip).to_string()
    }
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// What the config knows about the stream of a session when it ends.
#[derive(Debug, Clone, Default)]
pub struct StreamInfo {
    /// Display name.
    pub name: Option<String>,
}

/// The record of a session that ended.
#[must_use]
pub fn build(end: &SessionEnd, info: &StreamInfo, record_ip: bool) -> SessionRecord {
    let s = &end.snapshot;
    let started_ms = unix_ms(s.started_at);
    let ended_ms = unix_ms(end.ended_at).max(started_ms);
    SessionRecord {
        id: format!("{started_ms}-{}", s.id),
        stream: s.stream.to_string(),
        rendition: None,
        stream_name: info.name.clone().filter(|n| !n.is_empty()),
        output: s.output.to_string(),
        protocol: s.protocol.as_str().to_owned(),
        user: s
            .user
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| cut(u, MAX_USER)),
        ip: s.remote.map(|a| stored_ip(a.ip(), record_ip)),
        user_agent: s
            .user_agent
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| cut(u, MAX_USER_AGENT)),
        started_at: rfc3339_ms(started_ms),
        ended_at: rfc3339_ms(ended_ms),
        duration_s: u64::try_from((ended_ms - started_ms) / 1000).unwrap_or(0),
        bytes: s.bytes_sent,
        end_reason: end.reason.to_owned(),
        viewer: s.viewer.as_deref().map(|v| cut(v, MAX_USER)),
        client: s
            .client
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
        client_claimed: s.client_claimed.clone(),
        client_app: s.client_app.clone(),
        country: None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_core::{OutputId, SessionId, SessionProtocol, SessionSnapshot, StreamId};
    use std::time::Duration;

    #[test]
    fn calendar_round_trips() {
        for day in [-1, 0, 59, 60, 365, 11_017, 20_000, 24_000] {
            assert_eq!(parse_day(&day_name(day)), Some(day), "day {day}");
        }
        assert_eq!(day_name(0), "1970-01-01");
        assert_eq!(parse_day("2026-02-29"), None);
        assert_eq!(parse_day("2024-02-29"), Some(days_from_civil(2024, 2, 29)));
        assert_eq!(parse_day("2026-13-01"), None);
        assert_eq!(parse_day("2026-1-01"), None);
    }

    #[test]
    fn rfc3339_parses_what_it_prints() {
        let ms = 1_795_865_696_789;
        assert_eq!(rfc3339_ms(ms), "2026-11-28T11:34:56.789Z");
        assert_eq!(parse_rfc3339("2026-11-28T11:34:56.789Z"), Some(ms));
        assert_eq!(parse_rfc3339("2026-11-28T11:34:56Z"), Some(ms - 789));
        assert_eq!(parse_rfc3339("2026-11-28T12:34:56.789+01:00"), Some(ms));
        assert_eq!(parse_rfc3339("2026-11-28T10:34:56.789-01:00"), Some(ms));
        assert_eq!(parse_rfc3339("2026-11-28"), None);
        assert_eq!(parse_rfc3339("yesterday"), None);
        assert_eq!(parse_rfc3339("2026-11-28T25:00:00Z"), None);
    }

    #[test]
    fn ips_are_cut_to_their_network() {
        let v4: IpAddr = "203.0.113.77".parse().unwrap();
        let v6: IpAddr = "2001:db8:abcd:1234:5678:9abc:def0:1234".parse().unwrap();
        assert_eq!(stored_ip(v4, true), "203.0.113.77");
        assert_eq!(stored_ip(v4, false), "203.0.113.0");
        assert_eq!(
            stored_ip(v6, true),
            "2001:db8:abcd:1234:5678:9abc:def0:1234"
        );
        assert_eq!(stored_ip(v6, false), "2001:db8:abcd::");
    }

    fn end() -> SessionEnd {
        let started = from_unix_ms(1_795_865_000_000);
        SessionEnd {
            snapshot: SessionSnapshot {
                id: SessionId::from_raw(7),
                stream: StreamId::new("news"),
                output: OutputId::new("ts"),
                remote: Some("203.0.113.77:5000".parse().unwrap()),
                user_agent: Some("VLC/3.0".into()),
                protocol: SessionProtocol::Hls,
                peer_info: None,
                user: Some("ann".into()),
                query: vec![("token".into(), "***".into())],
                client: Some("transcoder80".into()),
                client_claimed: None,
                client_app: None,
                player: None,
                viewer: None,
                started_at: started,
                age: Duration::from_secs(95),
                bytes_sent: 1234,
                chunks_sent: 3,
                lag_events: 0,
                dropped_chunks: 0,
            },
            ended_at: started + Duration::from_millis(95_400),
            reason: "client_closed",
        }
    }

    #[test]
    fn a_record_has_the_documented_shape() {
        let info = StreamInfo {
            name: Some("News 24".into()),
        };
        let r = build(&end(), &info, true);
        assert_eq!(r.id, "1795865000000-7");
        assert_eq!(r.stream, "news");
        assert_eq!(r.stream_name.as_deref(), Some("News 24"));
        assert_eq!(r.protocol, "hls");
        assert_eq!(r.user.as_deref(), Some("ann"));
        assert_eq!(r.ip.as_deref(), Some("203.0.113.77"));
        assert_eq!(r.started_at, "2026-11-28T11:23:20.000Z");
        assert_eq!(r.ended_at, "2026-11-28T11:24:55.400Z");
        assert_eq!(r.duration_s, 95);
        assert_eq!(r.bytes, 1234);
        assert_eq!(r.end_reason, "client_closed");
        assert_eq!(r.client.as_deref(), Some("transcoder80"));

        // The line is plain JSON; no secrets (the query string is never stored).
        let json = serde_json::to_value(&r).unwrap();
        assert!(json.get("query").is_none());
        let back: SessionRecord = serde_json::from_value(json).unwrap();
        assert_eq!(back, r);

        // Only the network of the address is kept when `record_ip` is off.
        let masked = build(&end(), &info, false);
        assert_eq!(masked.ip.as_deref(), Some("203.0.113.0"));
    }

    #[test]
    fn records_with_the_removed_package_field_still_parse() {
        let old = r#"{"id":"1-1","stream":"news","output":"ts","protocol":"hls",
            "packages":["gold"],"country":"NL",
            "started_at":"2026-11-28T11:23:20.000Z","ended_at":"2026-11-28T11:24:55.400Z",
            "duration_s":95,"bytes":1,"end_reason":"client_closed"}"#;
        let r: SessionRecord = serde_json::from_str(old).unwrap();
        assert_eq!(r.stream, "news");
        let line = serde_json::to_string(&r).unwrap();
        assert!(!line.contains("packages"), "{line}");
        // The country of a record is kept (GeoIP names it again, for statistics only).
        assert_eq!(r.country.as_deref(), Some("NL"));
        assert!(line.contains(r#""country":"NL""#), "{line}");
    }

    #[test]
    fn optional_fields_stay_out_of_the_line() {
        let mut e = end();
        e.snapshot.remote = None;
        e.snapshot.user = None;
        e.snapshot.user_agent = None;
        e.snapshot.client = None;
        e.snapshot.client_claimed = None;
        e.snapshot.client_app = None;
        let r = build(&e, &StreamInfo::default(), true);
        let json = serde_json::to_value(&r).unwrap();
        for key in [
            "ip",
            "user",
            "user_agent",
            "stream_name",
            "client",
            "client_claimed",
            "client_app",
        ] {
            assert!(json.get(key).is_none(), "{key}");
        }
    }
}
