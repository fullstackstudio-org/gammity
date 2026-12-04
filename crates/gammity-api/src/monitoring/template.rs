//! Alert templates (AD-43): text with `{{field}}` placeholders, filled from the event. There
//! is no logic and no engine, only substitution; an empty optional field renders as nothing.
//! The grammar and the field names are checked by `gammity-config` when the config loads, so a
//! template that gets here parses.

use std::collections::BTreeMap;

use gammity_config::alert_template::{self, EXTRA_PREFIX, Segment};
use serde_json::Value;

use super::events::AlertEvent;
use super::rfc3339_utc;

/// How the value of a field is written into the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escape {
    /// As is (plain text bodies).
    None,
    /// As the contents of a JSON string: quotes, backslashes and control characters escaped.
    Json,
}

/// The values a template can use, as text (empty when the event has no such value).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields {
    /// The event kind (`input_switch`), or `test` for a test message.
    pub event: String,
    /// The stream id.
    pub stream: String,
    /// The display name of the stream, empty when it has none.
    pub stream_name: String,
    /// The part of a stream that is transcoded inline the event is about (`source`, a
    /// rendition id or `transcode`); empty for any other event.
    pub part: String,
    /// The input concerned.
    pub input: String,
    /// The previous input of a switch.
    pub from: String,
    /// Why, for people.
    pub reason: String,
    /// A number belonging to the event.
    pub value: String,
    /// When, RFC 3339 in UTC.
    pub time: String,
    /// The host name of this server.
    pub host: String,
    /// The gammity version.
    pub version: String,
    /// Link to the stream in the dashboard, empty without `monitoring.dashboard_url`.
    pub url: String,
    /// The alert rule of a `rule_firing` or `rule_resolved` event (its id), empty otherwise.
    pub rule: String,
    /// How serious the event is: `info`, `warning` or `critical`.
    pub severity: String,
    /// The name of the alert rule for people (not a template field; the id when it has none).
    pub rule_name: String,
    /// The fields an `alert.enrich` hook added, as text, for `{{extra.<key>}}` and the lines
    /// of the text exporters. Empty without enrichment.
    pub extra: BTreeMap<String, String>,
}

/// A field value of a hook as text: a string as is, a number or a boolean as written in JSON.
fn extra_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl Fields {
    /// The fields of `event`. `stream_name` and `dashboard_url` come from the running config.
    #[must_use]
    pub fn of(
        event: &AlertEvent,
        host: Option<&str>,
        stream_name: Option<&str>,
        dashboard_url: Option<&str>,
    ) -> Self {
        let url = match dashboard_url {
            Some(base) if !event.stream.is_empty() && !event.test => {
                format!("{}/#/streams/{}", base.trim_end_matches('/'), event.stream)
            }
            _ => String::new(),
        };
        Self {
            event: event.event_name().to_owned(),
            stream: event.stream.clone(),
            stream_name: stream_name.unwrap_or_default().to_owned(),
            part: event.part.clone().unwrap_or_default(),
            input: event.input.clone().unwrap_or_default(),
            from: event.from.clone().unwrap_or_default(),
            reason: event.reason.clone().unwrap_or_default(),
            value: event.value.map(|v| v.to_string()).unwrap_or_default(),
            time: rfc3339_utc(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(event.at_ms),
            ),
            host: host.unwrap_or_default().to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            url,
            extra: event
                .extra
                .iter()
                .flatten()
                .map(|(k, v)| (k.clone(), extra_text(v)))
                .collect(),
            rule: event.rule.clone().unwrap_or_default(),
            severity: event.severity().as_str().to_owned(),
            rule_name: event.rule_name.clone().unwrap_or_default(),
        }
    }

    fn get(&self, name: &str) -> &str {
        if let Some(key) = name.strip_prefix(EXTRA_PREFIX) {
            return self.extra.get(key).map_or("", String::as_str);
        }
        match name {
            "event" => &self.event,
            "stream" => &self.stream,
            "stream_name" => &self.stream_name,
            "part" => &self.part,
            "input" => &self.input,
            "from" => &self.from,
            "reason" => &self.reason,
            "value" => &self.value,
            "time" => &self.time,
            "host" => &self.host,
            "version" => &self.version,
            "url" => &self.url,
            "rule" => &self.rule,
            "severity" => &self.severity,
            _ => "",
        }
    }

    /// The stream as people know it: `News HD (news)`, or just the id.
    #[must_use]
    pub fn stream_label(&self) -> String {
        if self.stream_name.is_empty() || self.stream_name == self.stream {
            self.stream.clone()
        } else {
            format!("{} ({})", self.stream_name, self.stream)
        }
    }

    /// The enrichment as `key: value` lines (in key order), one per field; empty without
    /// enrichment. The values were cleaned of control characters when they were accepted.
    #[must_use]
    pub fn extra_lines(&self) -> Vec<String> {
        self.extra
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect()
    }

    /// [`Fields::describe`] followed by the enrichment, one `key: value` line each.
    #[must_use]
    pub fn describe_with_extra(&self) -> String {
        let mut text = self.describe();
        for line in self.extra_lines() {
            text.push('\n');
            text.push_str(&line);
        }
        text
    }

    /// The name of the rule, or its id when it has no name.
    #[must_use]
    pub fn rule_label(&self) -> &str {
        if self.rule_name.is_empty() {
            &self.rule
        } else {
            &self.rule_name
        }
    }

    /// The part in words: `source part`, `transcoder` or `rendition sd`. Rendition ids can
    /// never be `source` or `transcode` (reserved), so the three are unambiguous.
    fn part_words(&self) -> String {
        match self.part.as_str() {
            "source" => "source part".to_owned(),
            "transcode" => "transcoder".to_owned(),
            rendition => format!("rendition {rendition}"),
        }
    }

    /// One line that says what happened, for chat messages and mail lines when the exporter
    /// has no template: `[edge1] News HD (news): input_switch, input backup (from main) - no data`.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut line = String::new();
        if !self.host.is_empty() {
            line.push_str(&format!("[{}] ", self.host));
        }
        if self.event == "test" {
            line.push_str("gammity test message");
            if !self.reason.is_empty() {
                line.push_str(": ");
                line.push_str(&self.reason);
            }
            return line;
        }
        if !self.rule.is_empty() {
            // An alert rule: the rule is the news, the stream (when it has one) is where.
            if self.stream.is_empty() {
                line.push_str(&format!("{}: {}", self.event, self.rule));
            } else {
                line.push_str(&format!(
                    "{}: {}, rule {}",
                    self.stream_label(),
                    self.event,
                    self.rule
                ));
            }
            line.push_str(&format!(" ({})", self.severity));
            if !self.input.is_empty() {
                line.push_str(&format!(", {}", self.input));
            }
            if !self.reason.is_empty() {
                line.push_str(" - ");
                line.push_str(&self.reason);
            }
            return line;
        }
        // Events without a stream that are about something else say so in their own words.
        match self.event.as_str() {
            "hook_failing" | "hook_recovered" => {
                let what = if self.event == "hook_failing" {
                    "failing"
                } else {
                    "works again"
                };
                line.push_str(&format!("hook {}: {what}", self.input));
                if !self.reason.is_empty() {
                    line.push_str(" - ");
                    line.push_str(&self.reason);
                }
                return line;
            }
            "config_changed" => {
                line.push_str(&format!("config changed: revision {}", self.input));
                if !self.reason.is_empty() {
                    line.push_str(" (");
                    line.push_str(&self.reason);
                    line.push(')');
                }
                return line;
            }
            _ => {}
        }
        line.push_str(&format!("{}: {}", self.stream_label(), self.event));
        if !self.part.is_empty() {
            line.push_str(&format!(", {}", self.part_words()));
        }
        if !self.input.is_empty() {
            line.push_str(&format!(", input {}", self.input));
            if !self.from.is_empty() {
                line.push_str(&format!(" (from {})", self.from));
            }
        }
        if !self.value.is_empty() {
            line.push_str(&format!(", value {}", self.value));
        }
        if !self.reason.is_empty() {
            line.push_str(" - ");
            line.push_str(&self.reason);
        }
        line
    }
}

/// A parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Field(String),
}

impl Template {
    /// Parses `source`.
    ///
    /// # Errors
    ///
    /// An unknown field or a `{{` without `}}`, described for people.
    pub fn parse(source: &str) -> Result<Self, String> {
        let parts = alert_template::scan(source)?
            .into_iter()
            .map(|s| match s {
                Segment::Text(t) => Part::Text(t.to_owned()),
                Segment::Field(f) => Part::Field(f.to_owned()),
            })
            .collect();
        Ok(Self { parts })
    }

    /// The text with every field replaced by its value, written as `escape` says.
    #[must_use]
    pub fn render(&self, fields: &Fields, escape: Escape) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Text(t) => out.push_str(t),
                Part::Field(name) => {
                    let value = fields.get(name);
                    match escape {
                        Escape::None => out.push_str(value),
                        Escape::Json => push_json_escaped(&mut out, value),
                    }
                }
            }
        }
        out
    }
}

/// Appends `value` as the contents of a JSON string (without the quotes).
fn push_json_escaped(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_config::model::WebhookEvent;

    fn fields() -> Fields {
        Fields {
            event: "input_switch".into(),
            stream: "news".into(),
            stream_name: "News \"HD\"".into(),
            part: String::new(),
            input: "backup".into(),
            from: "main".into(),
            reason: "line one\nline two \\ end".into(),
            value: String::new(),
            time: "2026-11-28T11:34:56.789Z".into(),
            host: "edge1".into(),
            version: "0.2.0".into(),
            url: String::new(),
            extra: BTreeMap::new(),
            rule: String::new(),
            severity: "warning".into(),
            rule_name: String::new(),
        }
    }

    #[test]
    fn extra_fields_render_in_templates_and_as_lines() {
        let mut f = fields();
        f.extra.insert("customer".into(), "ACME \"BV\"".into());
        f.extra.insert("tier".into(), "2".into());
        let t = Template::parse("{{extra.customer}}/{{extra.tier}}/{{extra.none}}").unwrap();
        assert_eq!(t.render(&f, Escape::None), "ACME \"BV\"/2/");
        assert_eq!(t.render(&f, Escape::Json), "ACME \\\"BV\\\"/2/");
        assert_eq!(f.extra_lines(), ["customer: ACME \"BV\"", "tier: 2"]);
        assert!(
            f.describe_with_extra()
                .ends_with("\ncustomer: ACME \"BV\"\ntier: 2")
        );
        assert_eq!(fields().describe_with_extra(), fields().describe());
    }

    #[test]
    fn hook_and_config_events_have_their_own_line() {
        let mut f = fields();
        f.event = "hook_failing".into();
        f.stream = String::new();
        f.stream_name = String::new();
        f.input = "policy".into();
        f.from = String::new();
        f.reason = "no answer in time".into();
        assert_eq!(
            f.describe(),
            "[edge1] hook policy: failing - no answer in time"
        );
        f.event = "hook_recovered".into();
        f.reason = String::new();
        assert_eq!(f.describe(), "[edge1] hook policy: works again");
        f.event = "config_changed".into();
        f.input = "0123456789abcdef".into();
        f.reason = "api by admin".into();
        assert_eq!(
            f.describe(),
            "[edge1] config changed: revision 0123456789abcdef (api by admin)"
        );
    }

    #[test]
    fn fields_are_substituted() {
        let t = Template::parse("{{stream}}: {{event}} -> {{ input }} ({{from}})").unwrap();
        assert_eq!(
            t.render(&fields(), Escape::None),
            "news: input_switch -> backup (main)"
        );
    }

    #[test]
    fn an_empty_optional_field_renders_as_nothing() {
        let t = Template::parse("[{{value}}]{{url}}").unwrap();
        assert_eq!(t.render(&fields(), Escape::None), "[]");
    }

    #[test]
    fn json_escaping_keeps_the_document_valid() {
        let t =
            Template::parse("{\"name\": \"{{stream_name}}\", \"why\": \"{{reason}}\"}").unwrap();
        let text = t.render(&fields(), Escape::Json);
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["name"], "News \"HD\"");
        assert_eq!(v["why"], "line one\nline two \\ end");
        // Plain text is left alone.
        assert!(t.render(&fields(), Escape::None).contains("News \"HD\""));
    }

    #[test]
    fn control_characters_are_escaped_as_unicode() {
        let mut f = fields();
        f.reason = "a\u{1}b\tc".into();
        let t = Template::parse("\"{{reason}}\"").unwrap();
        let text = t.render(&f, Escape::Json);
        assert_eq!(text, "\"a\\u0001b\\tc\"");
        assert_eq!(serde_json::from_str::<String>(&text).unwrap(), "a\u{1}b\tc");
    }

    #[test]
    fn unknown_fields_do_not_parse() {
        assert!(Template::parse("{{nope}}").unwrap_err().contains("nope"));
        assert!(Template::parse("{{event").is_err());
    }

    #[test]
    fn the_fields_of_an_event() {
        let mut e = AlertEvent::new(WebhookEvent::ErrorsHigh, "news");
        e.at_ms = 1_795_865_696_789;
        e.value = Some(42);
        let f = Fields::of(
            &e,
            Some("edge1"),
            Some("News HD"),
            Some("https://gammity.example.net/"),
        );
        assert_eq!(f.event, "errors_high");
        assert_eq!(f.value, "42");
        assert_eq!(f.time, "2026-11-28T11:34:56.789Z");
        assert_eq!(f.url, "https://gammity.example.net/#/streams/news");
        assert_eq!(f.stream_label(), "News HD (news)");
        assert_eq!(f.input, "");
        let none = Fields::of(&e, None, None, None);
        assert_eq!(none.url, "");
        assert_eq!(none.host, "");
    }

    #[test]
    fn the_default_description() {
        let f = Fields {
            event: "input_switch".into(),
            stream: "news".into(),
            input: "backup".into(),
            from: "main".into(),
            reason: "no data".into(),
            host: "edge1".into(),
            ..Fields::default()
        };
        assert_eq!(
            f.describe(),
            "[edge1] news: input_switch, input backup (from main) - no data"
        );
        let f = Fields {
            event: "test".into(),
            reason: "just checking".into(),
            ..Fields::default()
        };
        assert_eq!(f.describe(), "gammity test message: just checking");
    }

    #[test]
    fn the_part_of_an_inline_stream_is_a_field_and_in_the_description() {
        let mut e = AlertEvent::new(WebhookEvent::TranscoderDown, "news");
        e.part = Some("transcode".into());
        e.reason = Some("ffmpeg exited".into());
        let f = Fields::of(&e, None, None, None);
        assert_eq!(f.part, "transcode");
        let t = Template::parse("{{stream}}/{{part}}: {{event}}").unwrap();
        assert_eq!(
            t.render(&f, Escape::None),
            "news/transcode: transcoder_down"
        );
        assert_eq!(
            f.describe(),
            "news: transcoder_down, transcoder - ffmpeg exited"
        );
        for (part, words) in [
            ("source", "source part"),
            ("sd", "rendition sd"),
            ("transcode", "transcoder"),
        ] {
            e.part = Some(part.into());
            let d = Fields::of(&e, None, None, None).describe();
            assert!(d.contains(&format!(", {words} ")), "{d}");
        }
        // An event of a stream without parts has no part.
        let plain = Fields::of(
            &AlertEvent::new(WebhookEvent::InputUp, "news"),
            None,
            None,
            None,
        );
        assert_eq!(plain.part, "");
        assert_eq!(plain.describe(), "news: input_up");
    }
}
