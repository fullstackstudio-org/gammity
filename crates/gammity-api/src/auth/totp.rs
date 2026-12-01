//! The TOTP second factor (RFC 6238 over the HOTP of RFC 4226): HMAC-SHA-1, 6 digits,
//! 30-second steps. A code is accepted for the current step and one step either side (clock
//! drift of the phone), and only for a step later than the last one the user logged in with,
//! so a code that was used once is refused for the rest of its window (see
//! [`super::AuthState`], which keeps the last step per user in memory).
//!
//! Recovery codes: ten random codes of 80 bits (`xxxx-xxxx-xxxx-xxxx`, base32 lower case),
//! shown once; the config keeps only their SHA-256. With that much entropy a fast hash is
//! enough (as for API tokens); a used code is removed from the config.

use gammity_config::base32;
use ring::hmac;

use super::crypto;

/// Length of a step in seconds.
pub const STEP_S: u64 = 30;
/// Digits of a code.
pub const DIGITS: u32 = 6;
/// Steps accepted before and after the current one.
pub const SKEW: u64 = 1;
/// Length of a new secret in bytes (160 bits, the HMAC-SHA-1 block recommendation).
pub const KEY_LEN: usize = 20;
/// Number of recovery codes handed out at enrolment.
pub const RECOVERY_CODES: usize = 10;
/// Issuer shown by authenticator apps.
pub const ISSUER: &str = "gammity";

/// The HOTP value of `key` at `counter` with `digits` digits (RFC 4226, section 5.3).
#[must_use]
pub fn hotp(key: &[u8], counter: u64, digits: u32) -> u32 {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
    let tag = hmac::sign(&key, &counter.to_be_bytes());
    let mac = tag.as_ref();
    let offset = usize::from(mac[mac.len() - 1] & 0x0f);
    let binary = (u32::from(mac[offset]) & 0x7f) << 24
        | u32::from(mac[offset + 1]) << 16
        | u32::from(mac[offset + 2]) << 8
        | u32::from(mac[offset + 3]);
    binary % 10u32.pow(digits)
}

/// The TOTP step of a Unix time.
#[must_use]
pub fn step_of(unix_s: u64) -> u64 {
    unix_s / STEP_S
}

/// The 6-digit code of `key` at `step`, zero-padded.
#[must_use]
pub fn code_at(key: &[u8], step: u64) -> String {
    format!("{:06}", hotp(key, step, DIGITS))
}

/// Whether `text` has the form of a TOTP code (6 digits, spaces ignored).
#[must_use]
pub fn looks_like_code(text: &str) -> bool {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    digits.len() == DIGITS as usize && digits.bytes().all(|b| b.is_ascii_digit())
}

/// The step `code` belongs to when it is valid for `key` at `now_step` (± [`SKEW`]) and
/// later than `last_used` (replay protection). Every candidate step is computed and
/// compared in constant time.
#[must_use]
pub fn verify(key: &[u8], code: &str, now_step: u64, last_used: Option<u64>) -> Option<u64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut found = None;
    for step in now_step.saturating_sub(SKEW)..=now_step.saturating_add(SKEW) {
        let matches = crypto::ct_eq(code_at(key, step).as_bytes(), code.as_bytes());
        if matches && last_used.is_none_or(|last| step > last) && found.is_none() {
            found = Some(step);
        }
    }
    found
}

/// A new random secret. `None` without randomness.
#[must_use]
pub fn new_secret() -> Option<Vec<u8>> {
    let mut key = vec![0u8; KEY_LEN];
    getrandom::fill(&mut key).ok()?;
    Some(key)
}

/// The `otpauth://` URI that authenticator apps read from the QR code.
#[must_use]
pub fn otpauth_uri(user: &str, secret_b32: &str) -> String {
    let label = format!("{ISSUER}:{user}");
    format!(
        "otpauth://totp/{}?secret={secret_b32}&issuer={ISSUER}&algorithm=SHA1&digits={DIGITS}&period={STEP_S}",
        percent_encode(&label)
    )
}

/// Percent-encodes everything but the unreserved characters of RFC 3986 (and `:` in the
/// label, which authenticator apps expect between issuer and account).
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The QR code of `text` as an SVG document (black modules on white, with a quiet zone).
#[must_use]
pub fn qr_svg(text: &str) -> Option<String> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    Some(
        code.render::<svg::Color<'_>>()
            .min_dimensions(200, 200)
            .dark_color(svg::Color("#000000"))
            .light_color(svg::Color("#ffffff"))
            .build(),
    )
}

/// Normalises a recovery code as typed: lower case, without spaces and dashes.
#[must_use]
pub fn normalize_recovery_code(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// The stored form of a recovery code: SHA-256 hex of the normalised code.
#[must_use]
pub fn hash_recovery_code(code: &str) -> String {
    crypto::sha256_hex(normalize_recovery_code(code).as_bytes())
}

/// New recovery codes (to show once) and their hashes (to store). `None` without randomness.
#[must_use]
pub fn new_recovery_codes() -> Option<(Vec<String>, Vec<String>)> {
    let mut codes = Vec::with_capacity(RECOVERY_CODES);
    for _ in 0..RECOVERY_CODES {
        let mut raw = [0u8; 10];
        getrandom::fill(&mut raw).ok()?;
        let text = base32::encode(&raw).to_ascii_lowercase();
        let groups: Vec<&str> = (0..4).map(|i| &text[i * 4..i * 4 + 4]).collect();
        codes.push(groups.join("-"));
    }
    let hashes = codes.iter().map(|c| hash_recovery_code(c)).collect();
    Some((codes, hashes))
}

/// The index of `code` among the stored recovery code `hashes`, compared in constant time
/// per hash.
#[must_use]
pub fn find_recovery_code(hashes: &[String], code: &str) -> Option<usize> {
    let wanted = hash_recovery_code(code);
    let mut found = None;
    for (i, stored) in hashes.iter().enumerate() {
        let stored = stored.to_ascii_lowercase();
        if crypto::ct_eq(stored.as_bytes(), wanted.as_bytes()) && found.is_none() {
            found = Some(i);
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// RFC 6238, appendix B: the SHA-1 key and the 8-digit codes at the test times.
    #[test]
    fn rfc6238_sha1_vectors() {
        let key = b"12345678901234567890";
        for (time, code) in [
            (59u64, 94_287_082u32),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(hotp(key, step_of(time), 8), code, "T = {time}");
        }
        // The 6-digit code is the last six digits of the same value.
        assert_eq!(code_at(key, step_of(59)), "287082");
    }

    /// RFC 4226, appendix D: the HOTP values for counters 0 to 9.
    #[test]
    fn rfc4226_hotp_vectors() {
        let key = b"12345678901234567890";
        let expected = [
            755_224, 287_082, 359_152, 969_429, 338_314, 254_676, 287_922, 162_583, 399_871,
            520_489,
        ];
        for (counter, value) in expected.iter().enumerate() {
            assert_eq!(hotp(key, counter as u64, 6), *value);
        }
    }

    #[test]
    fn window_and_replay() {
        let key = b"12345678901234567890";
        let now = 1_000_000;
        let code = code_at(key, now);
        assert_eq!(verify(key, &code, now, None), Some(now));
        // One step of drift either way is accepted, two are not.
        assert_eq!(
            verify(key, &code_at(key, now - 1), now, None),
            Some(now - 1)
        );
        assert_eq!(
            verify(key, &code_at(key, now + 1), now, None),
            Some(now + 1)
        );
        assert_eq!(verify(key, &code_at(key, now - 2), now, None), None);
        assert_eq!(verify(key, &code_at(key, now + 2), now, None), None);
        // A used step (or an earlier one) is refused: no replay within the window.
        assert_eq!(verify(key, &code, now, Some(now)), None);
        assert_eq!(verify(key, &code_at(key, now - 1), now, Some(now)), None);
        assert_eq!(
            verify(key, &code_at(key, now + 1), now, Some(now)),
            Some(now + 1)
        );
        // Formatting.
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert_eq!(verify(key, &spaced, now, None), Some(now));
        assert_eq!(verify(key, "12345", now, None), None);
        assert_eq!(verify(key, "abcdef", now, None), None);
    }

    #[test]
    fn recovery_codes_are_random_and_found_by_hash() {
        let (codes, hashes) = new_recovery_codes().unwrap();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert_eq!(codes[0].len(), 19);
        assert_ne!(codes[0], codes[1]);
        assert!(hashes.iter().all(|h| h.len() == 64));
        assert_eq!(find_recovery_code(&hashes, &codes[3]), Some(3));
        assert_eq!(
            find_recovery_code(&hashes, &codes[3].to_uppercase().replace('-', " ")),
            Some(3)
        );
        assert_eq!(find_recovery_code(&hashes, "aaaa-bbbb-cccc-dddd"), None);
    }

    #[test]
    fn otpauth_uri_and_qr() {
        let uri = otpauth_uri("ann smith", "JBSWY3DPEHPK3PXP");
        assert_eq!(
            uri,
            "otpauth://totp/gammity:ann%20smith?secret=JBSWY3DPEHPK3PXP&issuer=gammity&algorithm=SHA1&digits=6&period=30"
        );
        let svg = qr_svg(&uri).unwrap();
        assert!(svg.contains("<svg"), "{svg}");
    }
}
