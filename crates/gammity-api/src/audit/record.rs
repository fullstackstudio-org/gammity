//! The stored audit record (also the line format of `<data_dir>/audit/YYYY-MM.jsonl`), the
//! actors it names, and the month helpers of the file names.

use std::net::IpAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::{Principal, Via};
use crate::session_stats::record::{civil_from_days, days_from_civil};

/// Who or what caused an audited event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuditActor {
    /// A dashboard user (login session).
    User,
    /// An API token.
    Token,
    /// The anonymous localhost administrator of the former no-users mode (only in records
    /// of older versions; there is no anonymous access any more).
    Loopback,
    /// An edit of the config file itself (editor, deployment tool, `SIGHUP`).
    File,
    /// gammity itself.
    System,
    /// The shared config of the cluster, applied on this node (AD-55); `actor_name` is
    /// `cluster:<controller id>`, the original actor is in `detail`.
    Cluster,
}

impl AuditActor {
    /// The name used in filters and the files.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Token => "token",
            Self::Loopback => "loopback",
            Self::File => "file",
            Self::System => "system",
            Self::Cluster => "cluster",
        }
    }
}

/// One change of the configuration: a path and the values before and after. Secrets are
/// shown as `***`; a secret that changed has `changed: true` because both sides look equal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditChange {
    /// Where, as `streams[main].outputs[0].port`; list entries that have an `id` (or a
    /// `name`) are addressed by it.
    pub path: String,
    /// The value before; absent when the value did not exist (it was added).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub before: Option<Value>,
    /// The value after; absent when the value was removed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub after: Option<Value>,
    /// `true` when the value is a secret that changed (its redacted form is the same before
    /// and after).
    #[serde(skip_serializing_if = "is_false", default)]
    pub changed: bool,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if"
)]
fn is_false(b: &bool) -> bool {
    !*b
}

/// One audit log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditRecord {
    /// When it happened, RFC 3339 in UTC with milliseconds.
    pub time: String,
    /// Who or what did it.
    pub actor: AuditActor,
    /// The user or token name (the attempted name for a failed login); absent for the
    /// anonymous localhost administrator, the file and the system.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub actor_name: Option<String>,
    /// The role of the actor (`admin`, `operator`, `observer`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub role: Option<String>,
    /// The client address (full, as seen after trusted proxy handling).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ip: Option<String>,
    /// What was done, dotted: `config.put`, `stream.create`, `stream.update`, `stream.delete`,
    /// `stream.rename`, `stream.enable`, `multiplex.update`, `adapter.restart`, `user.create`,
    /// `session.close`, `auth.login`, `auth.login_failed`, `auth.logout`, `auth.remember_*`,
    /// `config.reload` (an edit of the file), ...
    pub action: String,
    /// What it was done to (a stream id, a user name, ...).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    /// The config revision before the change (short form).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision_before: Option<String>,
    /// The config revision after the change (short form).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision_after: Option<String>,
    /// The changes of the configuration, at most 200 and 64 KiB.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub changes: Vec<AuditChange>,
    /// More changes were made than `changes` lists.
    #[serde(skip_serializing_if = "is_false", default)]
    pub changes_truncated: bool,
    /// More about actions that change no config (the ids of a bulk action, the stream of a
    /// closed session).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<Value>,
    /// `ok`, or `failed` for a refused login.
    pub result: String,
}

/// One page of `GET /audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditRecords {
    /// The records of this page, newest first.
    pub records: Vec<AuditRecord>,
    /// Pass this as `cursor` to get the next page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next_cursor: Option<String>,
    /// How the log is doing.
    pub status: AuditStatus,
}

/// The state of the audit log itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditStatus {
    /// `settings.audit.enabled`.
    pub enabled: bool,
    /// `false` while the last write failed (the log is not writable): records are lost until
    /// it works again.
    pub writable: bool,
    /// Records written since gammity started.
    pub written: u64,
    /// Records lost since gammity started (queue full or write failed).
    pub dropped: u64,
}

/// Who did something, as far as the request told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    /// Kind of actor.
    pub actor: AuditActor,
    /// User or token name.
    pub name: Option<String>,
    /// Role name.
    pub role: Option<String>,
    /// Client address.
    pub ip: Option<IpAddr>,
}

impl Who {
    /// The caller of a request.
    #[must_use]
    pub fn of(principal: Option<&Principal>, ip: Option<IpAddr>) -> Self {
        match principal {
            Some(p) => Self {
                actor: match p.via {
                    Via::Session { .. } => AuditActor::User,
                    Via::ApiToken => AuditActor::Token,
                },
                name: p.user.clone(),
                role: Some(role_name(p.role).to_owned()),
                ip,
            },
            None => Self {
                actor: AuditActor::System,
                name: None,
                role: None,
                ip,
            },
        }
    }

    /// An edit of the config file.
    #[must_use]
    pub fn file() -> Self {
        Self {
            actor: AuditActor::File,
            name: None,
            role: None,
            ip: None,
        }
    }
}

/// The name of a role as the log shows it.
#[must_use]
pub fn role_name(role: gammity_config::model::Role) -> &'static str {
    use gammity_config::model::Role;
    match role {
        Role::Admin => "admin",
        Role::Operator => "operator",
        Role::Observer => "observer",
        Role::Stream => "stream",
    }
}

impl AuditRecord {
    /// A record of `action` by `who`, now, that succeeded and has nothing else filled in.
    #[must_use]
    pub fn new(who: &Who, action: &str, time_ms: i64) -> Self {
        Self {
            time: crate::session_stats::record::rfc3339_ms(time_ms),
            actor: who.actor,
            actor_name: who.name.clone(),
            role: who.role.clone(),
            ip: who.ip.map(|ip| ip.to_string()),
            action: action.to_owned(),
            target: None,
            revision_before: None,
            revision_after: None,
            changes: Vec::new(),
            changes_truncated: false,
            detail: None,
            result: "ok".to_owned(),
        }
    }
}

/// The month number of a day number (days since 1970-01-01): `year * 12 + month - 1`.
#[must_use]
pub fn month_of_day(day: i64) -> i64 {
    let (y, m, _) = civil_from_days(day);
    y * 12 + (m - 1)
}

/// The month number of a moment (milliseconds since the epoch).
#[must_use]
pub fn month_of(ms: i64) -> i64 {
    month_of_day(crate::session_stats::record::day_of(ms))
}

/// `YYYY-MM` of a month number.
#[must_use]
pub fn month_name(month: i64) -> String {
    format!(
        "{:04}-{:02}",
        month.div_euclid(12),
        month.rem_euclid(12) + 1
    )
}

/// The month number of `YYYY-MM`.
#[must_use]
pub fn parse_month(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 7 || b[4] != b'-' {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: i64 = text.get(5..7)?.parse().ok()?;
    if !(1..=12).contains(&month) || !text[0..4].bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(year * 12 + month - 1)
}

/// The first day (days since the epoch) of a month number.
#[must_use]
pub fn first_day_of_month(month: i64) -> i64 {
    days_from_civil(month.div_euclid(12), month.rem_euclid(12) + 1, 1)
}

/// The first millisecond of a month number.
#[must_use]
pub fn month_start_ms(month: i64) -> i64 {
    first_day_of_month(month) * 86_400_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_names_round_trip() {
        let ms = 1_796_040_000_000; // 2026-11-30
        assert_eq!(month_name(month_of(ms)), "2026-11");
        assert_eq!(parse_month("2026-11"), Some(month_of(ms)));
        assert_eq!(parse_month("2026-13"), None);
        assert_eq!(parse_month("2026-1"), None);
        assert_eq!(month_name(parse_month("2027-01").unwrap() - 1), "2026-12");
        assert_eq!(
            month_start_ms(parse_month("1970-02").unwrap()),
            31 * 86_400_000
        );
    }
}
