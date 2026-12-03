//! Small text helpers of the custom tables: hexadecimal, base64, DVB times and durations.

/// Parses hexadecimal text; whitespace is ignored, an optional `0x` prefix is allowed.
pub fn parse_hex(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    let digits: Vec<u8> = body.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return Err("has an odd number of hexadecimal digits".to_owned());
    }
    let value = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(format!(
                "contains {:?}, which is not a hexadecimal digit",
                c as char
            )),
        }
    };
    digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[hi, lo]| Ok((value(*hi)? << 4) | value(*lo)?))
        .collect()
}

/// Lowercase hexadecimal without separators.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Decodes standard base64 (padding optional, whitespace ignored).
pub fn parse_base64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut padding = false;
    for c in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        if c == b'=' {
            padding = true;
            continue;
        }
        if padding {
            return Err("has data after the padding".to_owned());
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err(format!("contains {:?}, which is not base64", c as char)),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if bits >= 6 {
        return Err("is not valid base64 (wrong length)".to_owned());
    }
    Ok(out)
}

/// Standard base64 with padding.
#[must_use]
pub fn to_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 0x3F) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day count since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn number(text: &str, what: &str) -> Result<u32, String> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{what} {text:?} is not a number"));
    }
    text.parse()
        .map_err(|_| format!("{what} {text:?} is too large"))
}

/// Parses `YYYY-MM-DD hh:mm:ss` (UTC; a `T` instead of the space and a trailing `Z` are
/// accepted) into Unix seconds.
pub fn parse_time(text: &str) -> Result<i64, String> {
    let bad = || format!("{text:?} is not a time in the form YYYY-MM-DD hh:mm:ss (UTC)");
    let t = text.trim().trim_end_matches('Z');
    let (date, time) = t
        .split_once(' ')
        .or_else(|| t.split_once('T'))
        .ok_or_else(bad)?;
    let mut d = date.split('-');
    let (y, m, day) = (
        d.next().ok_or_else(bad)?,
        d.next().ok_or_else(bad)?,
        d.next().ok_or_else(bad)?,
    );
    if d.next().is_some() {
        return Err(bad());
    }
    let mut c = time.split(':');
    let (h, mi, s) = (
        c.next().ok_or_else(bad)?,
        c.next().ok_or_else(bad)?,
        c.next().unwrap_or("0"),
    );
    if c.next().is_some() {
        return Err(bad());
    }
    let (y, m, day) = (number(y, "year")?, number(m, "month")?, number(day, "day")?);
    let (h, mi, s) = (
        number(h, "hour")?,
        number(mi, "minute")?,
        number(s, "second")?,
    );
    if !(1..=12).contains(&m) || day == 0 || day > 31 || h > 23 || mi > 59 || s > 59 {
        return Err(bad());
    }
    let days = days_from_civil(i64::from(y), m, day);
    if civil_from_days(days) != (i64::from(y), m, day) {
        return Err(format!("{text:?} is not a valid date"));
    }
    Ok(days * 86_400 + i64::from(h * 3600 + mi * 60 + s))
}

/// Formats Unix seconds as `YYYY-MM-DD hh:mm:ss`.
#[must_use]
pub fn format_time(unix: i64) -> String {
    let (y, m, d) = civil_from_days(unix.div_euclid(86_400));
    let secs = unix.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Parses `hh:mm:ss` (hours up to 99) into seconds.
pub fn parse_duration(text: &str) -> Result<u32, String> {
    let bad = || format!("{text:?} is not a duration in the form hh:mm:ss");
    let mut c = text.trim().split(':');
    let (h, m, s) = (
        c.next().ok_or_else(bad)?,
        c.next().ok_or_else(bad)?,
        c.next().ok_or_else(bad)?,
    );
    if c.next().is_some() {
        return Err(bad());
    }
    let (h, m, s) = (
        number(h, "hours")?,
        number(m, "minutes")?,
        number(s, "seconds")?,
    );
    if h > 99 || m > 59 || s > 59 {
        return Err(bad());
    }
    Ok(h * 3600 + m * 60 + s)
}

/// Formats seconds as `hh:mm:ss`.
#[must_use]
pub fn format_duration(secs: u32) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// A three-letter code (language or country) as its three bytes.
pub fn code3(text: &str) -> Result<[u8; 3], String> {
    let bytes = text.as_bytes();
    match <[u8; 3]>::try_from(bytes) {
        Ok(b) if b.iter().all(u8::is_ascii_alphabetic) => Ok(b),
        _ => Err(format!("{text:?} is not a three-letter code")),
    }
}

/// A three-byte code as text (bytes that are not letters are shown as `?`).
#[must_use]
pub fn code3_text(bytes: [u8; 3]) -> String {
    bytes
        .iter()
        .map(|b| {
            if b.is_ascii_graphic() {
                char::from(*b)
            } else {
                '?'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        assert_eq!(
            parse_hex("0x00 b0 0d").expect("hex"),
            vec![0x00, 0xB0, 0x0D]
        );
        assert_eq!(to_hex(&[0xAB, 0x01]), "ab01");
        assert!(parse_hex("abc").is_err());
        assert!(parse_hex("zz").is_err());
    }

    #[test]
    fn base64_round_trip() {
        for len in 0..20u8 {
            let data: Vec<u8> = (0..len).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(parse_base64(&to_base64(&data)).expect("b64"), data);
        }
        assert_eq!(to_base64(b"Man"), "TWFu");
        assert!(parse_base64("TW=u").is_err());
    }

    #[test]
    fn times() {
        let t = parse_time("2026-12-03 20:00:00").expect("time");
        assert_eq!(t, 1_796_328_000);
        assert_eq!(format_time(t), "2026-12-03 20:00:00");
        assert_eq!(parse_time("2026-12-03T20:00:00Z"), Ok(t));
        assert!(parse_time("2026-02-30 00:00:00").is_err());
        assert_eq!(parse_duration("01:30:05"), Ok(5405));
        assert_eq!(format_duration(5405), "01:30:05");
    }
}
