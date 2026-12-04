//! Validation of `monitoring`: the exporters (InfluxDB, Zabbix, webhook, Slack, Telegram) and
//! the alert templates (AD-43).

use std::collections::HashMap;

use super::{ID_RULE, URL_RULE, Validator, is_http_url, valid_id};
use crate::alert_template::{self, is_json_content_type};
use crate::model::{
    AlertRouting, AlertRule, Config, EmailExporter, EmailTls, Exporter, InfluxApi, InfluxExporter,
    OpsgenieExporter, PagerDutyExporter, QuietHours, RuleMetric, RuleScope, SlackExporter,
    TeamsExporter, TelegramExporter, WebhookExporter,
};
use crate::secret::Secret;

/// What a template is rendered into, which decides how its values are escaped and whether
/// the result must be a JSON document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    /// Plain text (a Telegram message, the text of an e-mail).
    Text,
    /// A JSON document; values are escaped as JSON string contents.
    Json,
}

/// A value that exercises the escaping: a quote, a backslash and a line break.
const SAMPLE: &str = "a\"b\\c\nd";

/// Renders `source` with [`SAMPLE`] in every field, escaping like the runtime does for `body`.
fn render_sample(source: &str, body: Body) -> Result<String, String> {
    let mut out = String::new();
    for segment in alert_template::scan(source)? {
        match segment {
            alert_template::Segment::Text(t) => out.push_str(t),
            alert_template::Segment::Field(_) => match body {
                Body::Text => out.push_str(SAMPLE),
                Body::Json => {
                    let quoted = serde_json::to_string(SAMPLE).unwrap_or_default();
                    out.push_str(quoted.trim_matches('"'));
                }
            },
        }
    }
    Ok(out)
}

const ADDRESS_RULE: &str =
    "must be a plain address like name@example.com (no display name, spaces or brackets)";

/// Whether `address` is a plain `local@domain` mail address: printable ASCII or UTF-8 without
/// spaces, control characters, quotes, angle brackets, commas or a second `@`.
fn valid_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let bad = |c: char| c.is_whitespace() || c.is_control() || "<>(),;:\\\"[]@".contains(c);
    !local.is_empty()
        && local.len() <= 64
        && address.len() <= 254
        && !local.chars().any(bad)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.chars().any(bad)
}

/// Whether a literal Telegram chat id is usable: a number (negative for groups) or
/// `@channelusername`.
fn valid_chat_id(chat_id: &str) -> bool {
    if let Some(name) = chat_id.strip_prefix('@') {
        return (5..=32).contains(&name.len())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    }
    let digits = chat_id.strip_prefix('-').unwrap_or(chat_id);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

impl Validator {
    pub(super) fn monitoring(&mut self, c: &Config) {
        if let Some(url) = &c.monitoring.dashboard_url
            && (!is_http_url(url) || url.contains(['"', '\\']))
        {
            self.error("monitoring.dashboard_url", URL_RULE);
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, e) in c.monitoring.exporters.iter().enumerate() {
            let base = format!("monitoring.exporters[{i}]");
            if !valid_id(e.id()) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(e.id(), i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "exporter id {:?} also appears in monitoring.exporters[{first}]",
                        e.id()
                    ),
                );
            }
            self.exporter_enrich(&base, e);
            match e {
                Exporter::Influxdb(x) => self.influx_exporter(&base, x),
                Exporter::Webhook(x) => self.webhook_exporter(&base, x),
                Exporter::Slack(x) => self.slack_exporter(&base, x),
                Exporter::Teams(x) => self.teams_exporter(&base, x),
                Exporter::Telegram(x) => self.telegram_exporter(&base, x),
                Exporter::Pagerduty(x) => self.pagerduty_exporter(&base, x),
                Exporter::Opsgenie(x) => self.opsgenie_exporter(&base, x),
                Exporter::Email(x) => self.email_exporter(&base, x),
                Exporter::Zabbix(x) => {
                    if x.address.is_empty() || x.address.contains(char::is_whitespace) {
                        self.error(
                            &format!("{base}.address"),
                            "expected host or host:port without spaces",
                        );
                    }
                    if x.host.is_empty() {
                        self.error(&format!("{base}.host"), "must not be empty");
                    }
                    self.min(&format!("{base}.interval_s"), x.interval_s, 1);
                    self.min(&format!("{base}.timeout_s"), x.timeout_s, 1);
                }
            }
        }
        for (i, rule) in c.monitoring.rules.iter().enumerate() {
            self.alert_rule(c, &format!("monitoring.rules[{i}]"), i, rule);
        }
    }

    fn alert_rule(&mut self, c: &Config, base: &str, index: usize, rule: &AlertRule) {
        if !valid_id(&rule.id) {
            self.error(&format!("{base}.id"), ID_RULE);
        } else if let Some(first) = c.monitoring.rules[..index]
            .iter()
            .position(|r| r.id == rule.id)
        {
            self.error(
                &format!("{base}.id"),
                format!(
                    "rule id {:?} also appears in monitoring.rules[{first}]",
                    rule.id
                ),
            );
        }
        let metric = rule.metric;
        if metric.is_condition() {
            if rule.threshold.is_some() {
                self.error(
                    &format!("{base}.threshold"),
                    format!(
                        "{} is a yes/no condition and has no threshold",
                        metric.as_str()
                    ),
                );
            }
        } else {
            match rule.threshold {
                None => self.error(
                    &format!("{base}.threshold"),
                    format!("{} needs a threshold", metric.as_str()),
                ),
                Some(t) if !t.is_finite() || t < 0.0 => self.error(
                    &format!("{base}.threshold"),
                    "must be a number of at least 0",
                ),
                Some(t) if metric == RuleMetric::DiskFreePercent && t > 100.0 => {
                    self.error(&format!("{base}.threshold"), "a percentage is at most 100");
                }
                Some(_) => {}
            }
        }
        self.range(&format!("{base}.for_s"), u64::from(rule.for_s), 0, 86_400);
        self.range(
            &format!("{base}.clear_s"),
            u64::from(rule.clear_s),
            0,
            86_400,
        );
        if rule.repeat_s != 0 && rule.repeat_s < 60 {
            self.error(
                &format!("{base}.repeat_s"),
                "must be 0 (once) or at least 60 seconds",
            );
        }
        match metric.scope() {
            RuleScope::System => {
                if !rule.streams.is_empty() || !rule.tags.is_empty() {
                    self.error(
                        &format!("{base}.streams"),
                        format!("{} is about the server, not about streams", metric.as_str()),
                    );
                }
            }
            RuleScope::Adapter => {
                if !rule.tags.is_empty() {
                    self.error(&format!("{base}.tags"), "adapters have no tags");
                }
                for (k, id) in rule.streams.iter().enumerate() {
                    if !c.adapters.iter().any(|a| &a.id == id) {
                        self.warn(
                            &format!("{base}.streams[{k}]"),
                            format!("there is no adapter {id:?}"),
                        );
                    }
                }
            }
            RuleScope::Stream => {
                for (k, id) in rule.streams.iter().enumerate() {
                    if !c.streams.iter().any(|s| &s.id == id) {
                        self.warn(
                            &format!("{base}.streams[{k}]"),
                            format!("there is no stream {id:?}"),
                        );
                    }
                }
            }
        }
        for (k, tag) in rule.tags.iter().enumerate() {
            if tag.trim().is_empty() {
                self.error(&format!("{base}.tags[{k}]"), "must not be empty");
            }
        }
        for (k, id) in rule.exporters.iter().enumerate() {
            match c.monitoring.exporters.iter().find(|e| e.id() == id) {
                None => self.error(
                    &format!("{base}.exporters[{k}]"),
                    format!("there is no exporter {id:?}"),
                ),
                Some(e) if e.alerts().is_none() => self.error(
                    &format!("{base}.exporters[{k}]"),
                    format!("exporter {id:?} pushes metrics and does not deliver alerts"),
                ),
                Some(_) => {}
            }
        }
        if rule.enabled
            && rule.exporters.is_empty()
            && !c
                .monitoring
                .exporters
                .iter()
                .any(|e| e.enabled() && e.alerts().is_some())
        {
            self.warn(
                base,
                "no alert exporter is enabled, so this rule's alerts go nowhere",
            );
        }
    }

    fn influx_exporter(&mut self, base: &str, x: &InfluxExporter) {
        if !is_http_url(&x.url) {
            self.error(&format!("{base}.url"), URL_RULE);
        }
        self.min(&format!("{base}.interval_s"), x.interval_s, 1);
        self.min(&format!("{base}.timeout_s"), x.timeout_s, 1);
        match x.api {
            InfluxApi::V2 => {
                for (name, v) in [("org", &x.org), ("bucket", &x.bucket)] {
                    if v.as_deref().is_none_or(str::is_empty) {
                        self.error(
                            &format!("{base}.{name}"),
                            "is required for the v2 write API",
                        );
                    }
                }
                if x.token.is_none() {
                    self.warn(
                        &format!("{base}.token"),
                        "InfluxDB 2 normally needs an API token",
                    );
                }
            }
            InfluxApi::V1 => {
                if x.database.as_deref().is_none_or(str::is_empty) {
                    self.error(
                        &format!("{base}.database"),
                        "is required for the v1 write API",
                    );
                }
                if x.password.is_some() && x.username.is_none() {
                    self.error(
                        &format!("{base}.username"),
                        "is required together with password",
                    );
                }
            }
        }
        if let Some(t) = &x.token {
            self.secret(&format!("{base}.token"), t);
        }
        if let Some(p) = &x.password {
            self.secret(&format!("{base}.password"), p);
        }
        for (k, v) in &x.tags {
            if k.is_empty() || k.contains(['\n', '\r']) || v.contains(['\n', '\r']) {
                self.error(&format!("{base}.tags"), "tags must be single-line text");
            }
        }
    }

    /// The checks every alert exporter shares: the event list, the threshold, the limits and
    /// the template (rendered into `body`).
    fn alert_routing(&mut self, base: &str, r: &AlertRouting<'_>, body: Body) {
        self.min(&format!("{base}.timeout_s"), r.timeout_s, 1);
        self.min(&format!("{base}.queue"), r.queue, 1);
        for (k, ev) in r.events.iter().enumerate() {
            if r.events[..k].contains(ev) {
                self.error(&format!("{base}.events[{k}]"), "duplicate event");
            }
        }
        if let Some(t) = r.errors_threshold {
            self.min(&format!("{base}.errors_threshold"), t, 1);
        }
        if let Some(n) = r.max_per_minute {
            self.min(&format!("{base}.max_per_minute"), n, 1);
        }
        self.range(&format!("{base}.group_s"), u64::from(r.group_s), 0, 600);
        if let Some(q) = r.quiet_hours {
            self.quiet_hours(&format!("{base}.quiet_hours"), q);
        }
        if let Some(template) = r.template {
            self.template(&format!("{base}.template"), template, body);
        }
    }

    /// Checks the syntax of a template and, for a JSON body, that it renders to JSON.
    fn template(&mut self, path: &str, template: &str, body: Body) {
        match render_sample(template, body) {
            Err(e) => self.error(path, e),
            Ok(text) if body == Body::Json => {
                if let Err(e) = serde_json::from_str::<serde_json::Value>(&text) {
                    self.error(path, format!("does not render to a JSON document: {e}"));
                }
            }
            Ok(_) => {}
        }
    }

    fn webhook_exporter(&mut self, base: &str, x: &WebhookExporter) {
        if !is_http_url(&x.url) {
            self.error(&format!("{base}.url"), URL_RULE);
        }
        let json = x.content_type.as_deref().is_none_or(is_json_content_type);
        self.alert_routing(
            base,
            &x.routing(),
            if json { Body::Json } else { Body::Text },
        );
        for (name, value) in &x.headers {
            self.secret(&format!("{base}.headers.{name}"), value);
        }
        if let Some(ct) = &x.content_type
            && (ct.trim().is_empty() || ct.chars().any(char::is_control))
        {
            self.error(
                &format!("{base}.content_type"),
                "must be a media type such as application/json",
            );
        }
    }

    fn slack_exporter(&mut self, base: &str, x: &SlackExporter) {
        self.http_secret_url(&format!("{base}.url"), &x.url);
        self.alert_routing(base, &x.routing(), Body::Json);
    }

    fn quiet_hours(&mut self, base: &str, q: &QuietHours) {
        for (name, value) in [("from", &q.from), ("to", &q.to)] {
            if QuietHours::minutes(value).is_none() {
                self.error(
                    &format!("{base}.{name}"),
                    "must be a time like 07:30 (24-hour clock)",
                );
            }
        }
        if jiff::tz::TimeZone::get(q.zone()).is_err() {
            self.error(
                &format!("{base}.timezone"),
                "must be an IANA time zone such as Europe/Amsterdam or UTC",
            );
        }
    }

    fn teams_exporter(&mut self, base: &str, x: &TeamsExporter) {
        self.http_secret_url(&format!("{base}.url"), &x.url);
        self.alert_routing(base, &x.routing(), Body::Json);
    }

    fn pagerduty_exporter(&mut self, base: &str, x: &PagerDutyExporter) {
        let path = format!("{base}.routing_key");
        self.secret(&path, &x.routing_key);
        if let Some(key) = x.routing_key.literal()
            && (key.len() < 20 || key.contains(|c: char| !c.is_ascii_alphanumeric()))
        {
            self.error(
                &path,
                "must be the integration key of an Events API v2 integration (letters and digits)",
            );
        }
        if let Some(url) = &x.api_url
            && !is_http_url(url)
        {
            self.error(&format!("{base}.api_url"), URL_RULE);
        }
        self.alert_routing(base, &x.routing(), Body::Text);
    }

    fn opsgenie_exporter(&mut self, base: &str, x: &OpsgenieExporter) {
        let path = format!("{base}.api_key");
        self.secret(&path, &x.api_key);
        if let Some(key) = x.api_key.literal()
            && (key.is_empty() || key.contains(char::is_whitespace))
        {
            self.error(&path, "must be the API key of an Opsgenie API integration");
        }
        if let Some(url) = &x.api_url
            && !is_http_url(url)
        {
            self.error(&format!("{base}.api_url"), URL_RULE);
        }
        if x.team.as_deref().is_some_and(|t| t.trim().is_empty()) {
            self.error(&format!("{base}.team"), "must not be empty");
        }
        self.alert_routing(base, &x.routing(), Body::Text);
    }

    fn telegram_exporter(&mut self, base: &str, x: &TelegramExporter) {
        let path = format!("{base}.bot_token");
        self.secret(&path, &x.bot_token);
        if let Some(token) = x.bot_token.literal()
            && (token.is_empty() || token.contains(|c: char| c.is_whitespace() || c == '/'))
        {
            self.error(
                &path,
                "must be the bot token from BotFather, without spaces or slashes",
            );
        }
        if !valid_chat_id(&x.chat_id) {
            self.error(
                &format!("{base}.chat_id"),
                "must be a numeric chat id (negative for groups and channels) or @channelusername",
            );
        }
        self.alert_routing(base, &x.routing(), Body::Text);
    }

    fn email_exporter(&mut self, base: &str, x: &EmailExporter) {
        if x.host.is_empty() || x.host.contains(|c: char| c.is_whitespace() || c == '/') {
            self.error(
                &format!("{base}.host"),
                "must be a host name or address without spaces",
            );
        }
        if x.port == Some(0) {
            self.error(&format!("{base}.port"), "port 0 is not allowed");
        }
        if x.tls == EmailTls::None {
            self.warn(
                &format!("{base}.tls"),
                "without TLS the mail, and the password when there is one, travel in clear text",
            );
        }
        if x.username.as_deref().is_some_and(str::is_empty) {
            self.error(&format!("{base}.username"), "must not be empty");
        }
        if x.username.is_some() && x.password.is_none() {
            self.error(
                &format!("{base}.password"),
                "is required together with username",
            );
        }
        if x.password.is_some() && x.username.is_none() {
            self.error(
                &format!("{base}.username"),
                "is required together with password",
            );
        }
        if let Some(p) = &x.password {
            self.secret(&format!("{base}.password"), p);
        }
        if !valid_address(&x.from) {
            self.error(&format!("{base}.from"), ADDRESS_RULE);
        }
        if x.to.is_empty() {
            self.error(&format!("{base}.to"), "needs at least one recipient");
        }
        for (i, to) in x.to.iter().enumerate() {
            if !valid_address(to) {
                self.error(&format!("{base}.to[{i}]"), ADDRESS_RULE);
            } else if x.to[..i].contains(to) {
                self.error(&format!("{base}.to[{i}]"), "duplicate recipient");
            }
        }
        if let Some(subject) = &x.subject {
            self.template(&format!("{base}.subject"), subject, Body::Text);
        }
        self.alert_routing(base, &x.routing(), Body::Text);
    }

    /// A secret that is an `http(s)://` URL once resolved (checked when it is a literal).
    fn http_secret_url(&mut self, path: &str, url: &Secret) {
        self.secret(path, url);
        if let Some(literal) = url.literal() {
            if !is_http_url(literal) {
                self.error(path, URL_RULE);
            } else if literal.starts_with("http://") {
                self.warn(
                    path,
                    "the URL is not https; the secret in it travels in clear text",
                );
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn mail_addresses() {
        assert!(valid_address("gammity@example.com"));
        assert!(valid_address("ops+alerts@mail.example.com"));
        assert!(valid_address("jos\u{e9}@example.com"));
        for bad in [
            "",
            "plain",
            "@example.com",
            "a@",
            "a b@example.com",
            "a@b@example.com",
            "Name <a@example.com>",
            "a@example",
            "a@.example.com",
            "a,b@example.com",
            "a@example.com\r\nBcc: x@example.com",
        ] {
            assert!(!valid_address(bad), "{bad:?}");
        }
    }

    #[test]
    fn chat_ids() {
        assert!(valid_chat_id("123456"));
        assert!(valid_chat_id("-1001234567890"));
        assert!(valid_chat_id("@gammity_alerts"));
        assert!(!valid_chat_id(""));
        assert!(!valid_chat_id("-"));
        assert!(!valid_chat_id("@abc"));
        assert!(!valid_chat_id("12 34"));
    }

    #[test]
    fn json_sample_rendering_escapes_values() {
        let text = render_sample("{\"text\": \"{{reason}}\"}", Body::Json).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&text).is_ok(),
            "{text}"
        );
        let unescaped = render_sample("{\"text\": \"{{reason}}\"}", Body::Text).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&unescaped).is_err());
    }
}
