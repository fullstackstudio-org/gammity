//! The CSV export of session records: RFC 4180 quoting, and a guard against formulas.
//!
//! A spreadsheet treats a cell that starts with `=`, `+`, `-` or `@` as a formula, and a
//! client controls its own `User-Agent` and (through a token or SRT stream id) its user name,
//! so such a value is prefixed with a single quote, which makes the cell plain text.

use crate::dto::SessionRecord;

/// The columns, in order.
pub const COLUMNS: [&str; 19] = [
    "id",
    "stream",
    "stream_name",
    "output",
    "protocol",
    "user",
    "ip",
    "user_agent",
    "started_at",
    "ended_at",
    "duration_s",
    "bytes",
    "end_reason",
    "rendition",
    "client",
    "client_claimed",
    "client_app",
    "country",
    "viewer",
];

/// Whether a spreadsheet would read the text as a formula.
fn is_formula(text: &str) -> bool {
    text.starts_with(['=', '+', '-', '@', '\t', '\r'])
}

/// Appends `value` as one CSV field: formula-guarded, and quoted when it holds a comma, a
/// quote or a line break.
pub fn push_field(out: &mut String, value: &str) {
    let guarded = is_formula(value);
    let needs_quotes = guarded || value.contains([',', '"', '\r', '\n']);
    if !needs_quotes {
        out.push_str(value);
        return;
    }
    out.push('"');
    if guarded {
        out.push('\'');
    }
    for c in value.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
}

/// The header line, with its line ending.
#[must_use]
pub fn header() -> String {
    let mut out = String::new();
    for (i, name) in COLUMNS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(name);
    }
    out.push_str("\r\n");
    out
}

/// One record as a line, with its line ending.
#[must_use]
pub fn row(r: &SessionRecord) -> String {
    let mut out = String::with_capacity(256);
    let duration = r.duration_s.to_string();
    let bytes = r.bytes.to_string();
    let fields: [&str; 19] = [
        &r.id,
        &r.stream,
        r.stream_name.as_deref().unwrap_or(""),
        &r.output,
        &r.protocol,
        r.user.as_deref().unwrap_or(""),
        r.ip.as_deref().unwrap_or(""),
        r.user_agent.as_deref().unwrap_or(""),
        &r.started_at,
        &r.ended_at,
        &duration,
        &bytes,
        &r.end_reason,
        r.rendition.as_deref().unwrap_or(""),
        r.client.as_deref().unwrap_or(""),
        r.client_claimed.as_deref().unwrap_or(""),
        r.client_app.as_deref().unwrap_or(""),
        r.country.as_deref().unwrap_or(""),
        r.viewer.as_deref().unwrap_or(""),
    ];
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_field(&mut out, f);
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::session_stats::testutil::record;

    fn field(value: &str) -> String {
        let mut out = String::new();
        push_field(&mut out, value);
        out
    }

    #[test]
    fn plain_values_stay_plain_and_special_ones_are_quoted() {
        assert_eq!(field("news"), "news");
        assert_eq!(field(""), "");
        assert_eq!(field("a,b"), "\"a,b\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(field("two\nlines"), "\"two\nlines\"");
        assert_eq!(field("cr\rlf"), "\"cr\rlf\"");
        assert_eq!(
            field("Mozilla/5.0 (X11; Linux)"),
            "Mozilla/5.0 (X11; Linux)"
        );
    }

    #[test]
    fn values_that_start_a_formula_are_made_plain_text() {
        for bad in ["=1+1", "+1", "-1", "@SUM(A1)", "\t=1", "\r=1"] {
            let got = field(bad);
            assert!(got.starts_with("\"'"), "{bad:?} -> {got:?}");
        }
        assert_eq!(field("=cmd|' /C calc'!A0"), "\"'=cmd|' /C calc'!A0\"");
        // The guard comes before the quote doubling: a quote inside is still doubled.
        assert_eq!(field("=\"x\""), "\"'=\"\"x\"\"\"");
        // A dash inside a value is nothing special.
        assert_eq!(field("a-b"), "a-b");
        assert_eq!(
            field("2026-11-28T10:00:00.000Z"),
            "2026-11-28T10:00:00.000Z"
        );
    }

    #[test]
    fn a_row_has_one_field_per_column_with_crlf() {
        let mut r = record("news", "=evil", 1_795_865_696_789, 90);
        r.user_agent = Some("Player, \"v2\"".into());
        r.stream_name = Some("News, live".into());
        let line = row(&r);
        assert!(line.ends_with("\r\n"));
        assert!(line.contains("\"'=evil\""));
        assert!(line.contains("\"Player, \"\"v2\"\"\""));
        assert!(line.contains("\"News, live\""));
        assert_eq!(header().matches(',').count(), COLUMNS.len() - 1);
        assert!(header().starts_with("id,stream,stream_name"));
        // Columns are only ever appended, so readers that go by position keep working.
        assert!(header().ends_with(
            ",end_reason,rendition,client,client_claimed,client_app,country,viewer\r\n"
        ));
        assert!(line.ends_with(",90,1000,client_closed,,,,,,\r\n"));
        // The rendition of a session on a part of an inline stream comes before the client.
        r.rendition = Some("sd".into());
        r.client = Some("DVR server, main".into());
        r.client_claimed = Some("transcoder99".into());
        r.client_app = Some("v26.11-0-release".into());
        r.country = Some("NL".into());
        r.viewer = Some("user-42".into());
        assert!(row(&r).ends_with(
            ",90,1000,client_closed,sd,\"DVR server, main\",transcoder99,v26.11-0-release,NL,user-42\r\n"
        ));
    }
}
