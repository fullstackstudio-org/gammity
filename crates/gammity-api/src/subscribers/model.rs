//! The subscriber record (AD-31) and its validation.
//!
//! A subscriber is an Xtream "line": a username and password, switched on or off, with an
//! optional expiry, a connection limit, address and user-agent rules and the packages it may
//! watch. The password is kept as it is (Xtream credentials travel in every URL); the `Debug`
//! output of every type here hides it so it cannot end up in a log line.

use std::{fmt, net::IpAddr};

use gammity_config::{Issue, model::Cidr};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Longest username in bytes.
pub const MAX_USERNAME: usize = 64;
/// Longest password in bytes.
pub const MAX_PASSWORD: usize = 128;
/// Longest `notes` in bytes.
pub const MAX_NOTES: usize = 4096;
/// Most entries in `allowed_ips`, `allowed_user_agents` and `packages` each.
pub const MAX_LIST: usize = 256;
/// Longest entry of `allowed_user_agents` in bytes.
pub const MAX_USER_AGENT: usize = 256;
/// Longest package name in bytes (as for `packages[].id`).
pub const MAX_PACKAGE: usize = 64;
/// Latest accepted expiry: 9999-12-31T23:59:59Z.
pub const MAX_EXPIRES_AT: u64 = 253_402_300_799;
/// The package name that entitles a subscriber to every stream.
pub const ALL_PACKAGES: &str = "*";

/// One subscriber as stored. `last_seen` and the active connections are derived and kept
/// elsewhere (see [`super::SubscriberStore::last_seen`] and [`super::ConnectionLimiter`]).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscriber {
    /// Allocated by the store, never reused.
    pub id: u64,
    /// Unique; 1 to 64 of `A-Z a-z 0-9 . _ @ -`.
    pub username: String,
    /// 1 to 128 bytes, stored as it is.
    pub password: String,
    /// A disabled subscriber is refused.
    pub enabled: bool,
    /// A trial line (shown as such; it got the default trial expiry when it was created).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trial: bool,
    /// Unix seconds after which the subscriber is refused; none = never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Most distinct client sessions at the same time; 0 = unlimited.
    pub max_connections: u32,
    /// Client networks the subscriber may connect from; empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_ips: Vec<Cidr>,
    /// Case-insensitive substrings of which the client's user agent must contain one;
    /// empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_user_agents: Vec<String>,
    /// Package names (from `streams[].packages`); `"*"` = every stream.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Free text for the operator.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds of the last change.
    pub updated_at: u64,
}

/// The state of a subscriber at a moment, in the order the checks apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriberState {
    /// Enabled, not expired, not a trial.
    Active,
    /// Enabled and past `expires_at`.
    Expired,
    /// Switched off.
    Disabled,
    /// Enabled, not expired, a trial.
    Trial,
}

impl SubscriberState {
    /// The name used in the API (`active`, `expired`, `disabled`, `trial`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Disabled => "disabled",
            Self::Trial => "trial",
        }
    }
}

impl Subscriber {
    /// The state at Unix second `now`: disabled wins over expired, expired over trial.
    #[must_use]
    pub fn state(&self, now: u64) -> SubscriberState {
        if !self.enabled {
            SubscriberState::Disabled
        } else if self.is_expired(now) {
            SubscriberState::Expired
        } else if self.trial {
            SubscriberState::Trial
        } else {
            SubscriberState::Active
        }
    }

    /// Whether `expires_at` has passed at Unix second `now`.
    #[must_use]
    pub fn is_expired(&self, now: u64) -> bool {
        self.expires_at.is_some_and(|at| now >= at)
    }

    /// Whether `ip` may connect (`allowed_ips` empty or one of them contains it).
    #[must_use]
    pub fn allows_ip(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            IpAddr::V4(_) => ip,
        };
        self.allowed_ips.is_empty() || self.allowed_ips.iter().any(|net| net.contains(ip))
    }

    /// Whether `user_agent` passes `allowed_user_agents` (case-insensitive substrings).
    #[must_use]
    pub fn allows_user_agent(&self, user_agent: &str) -> bool {
        if self.allowed_user_agents.is_empty() {
            return true;
        }
        let agent = user_agent.to_ascii_lowercase();
        self.allowed_user_agents
            .iter()
            .any(|want| agent.contains(&want.to_ascii_lowercase()))
    }

    /// Whether the subscriber may watch a stream in `stream_packages`: it holds `"*"` or
    /// one of those packages. A stream in no package is only open to `"*"`.
    #[must_use]
    pub fn entitled<S: AsRef<str>>(&self, stream_packages: &[S]) -> bool {
        self.packages
            .iter()
            .any(|p| p == ALL_PACKAGES || stream_packages.iter().any(|s| s.as_ref() == p.as_str()))
    }

    /// The problems of the fields (everything but username uniqueness, which only the store
    /// can check). Paths are field names (`username`, `allowed_user_agents[2]`).
    #[must_use]
    pub fn issues(&self) -> Vec<Issue> {
        let mut issues = Vec::new();
        if let Some(problem) = username_problem(&self.username) {
            issues.push(Issue::error("username", problem));
        }
        if let Some(problem) = password_problem(&self.password) {
            issues.push(Issue::error("password", problem));
        }
        if let Some(at) = self.expires_at
            && (at == 0 || at > MAX_EXPIRES_AT)
        {
            issues.push(Issue::error(
                "expires_at",
                format!("must be a Unix time in seconds between 1 and {MAX_EXPIRES_AT}"),
            ));
        }
        if self.allowed_ips.len() > MAX_LIST {
            issues.push(Issue::error(
                "allowed_ips",
                format!("at most {MAX_LIST} networks"),
            ));
        }
        list_issues(
            &mut issues,
            "allowed_user_agents",
            &self.allowed_user_agents,
            |agent| {
                (agent.trim().is_empty()
                    || agent.len() > MAX_USER_AGENT
                    || agent.chars().any(char::is_control))
                .then(|| format!("must be 1 to {MAX_USER_AGENT} bytes without control characters"))
            },
        );
        list_issues(&mut issues, "packages", &self.packages, package_problem);
        for (i, package) in self.packages.iter().enumerate() {
            if self.packages[..i].contains(package) {
                issues.push(Issue::error(
                    format!("packages[{i}]"),
                    format!("package {package:?} is listed twice"),
                ));
            }
        }
        if self.notes.len() > MAX_NOTES {
            issues.push(Issue::error("notes", format!("at most {MAX_NOTES} bytes")));
        }
        issues
    }
}

/// Checks the length of a list field and every entry with `problem`.
fn list_issues(
    issues: &mut Vec<Issue>,
    field: &str,
    items: &[String],
    problem: impl Fn(&str) -> Option<String>,
) {
    if items.len() > MAX_LIST {
        issues.push(Issue::error(field, format!("at most {MAX_LIST} entries")));
    }
    for (i, item) in items.iter().enumerate() {
        if let Some(message) = problem(item) {
            issues.push(Issue::error(format!("{field}[{i}]"), message));
        }
    }
}

/// What is wrong with `username`, if anything.
#[must_use]
pub fn username_problem(username: &str) -> Option<String> {
    let ok = !username.is_empty()
        && username.len() <= MAX_USERNAME
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'-'));
    (!ok).then(|| format!("must be 1 to {MAX_USERNAME} letters, digits, '.', '_', '@' or '-'"))
}

/// What is wrong with `password`, if anything. Besides the length, control characters and
/// the URL delimiters `/`, `?` and `#` are refused: Xtream clients put the password in the
/// path of every stream URL.
#[must_use]
pub fn password_problem(password: &str) -> Option<String> {
    if password.is_empty() || password.len() > MAX_PASSWORD {
        return Some(format!("must be 1 to {MAX_PASSWORD} bytes"));
    }
    if password
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '?' | '#'))
    {
        return Some("must not contain control characters, '/', '?' or '#'".to_owned());
    }
    None
}

/// What is wrong with a package name, if anything (the rules of `packages[].id`, plus `"*"`).
#[must_use]
pub fn package_problem(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_PACKAGE
        && !name.chars().any(|c| c.is_control() || c.is_whitespace());
    (!ok).then(|| {
        format!("must be 1 to {MAX_PACKAGE} characters without spaces or control characters")
    })
}

impl fmt::Debug for Subscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscriber")
            .field("id", &self.id)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("enabled", &self.enabled)
            .field("trial", &self.trial)
            .field("expires_at", &self.expires_at)
            .field("max_connections", &self.max_connections)
            .field("allowed_ips", &self.allowed_ips)
            .field("allowed_user_agents", &self.allowed_user_agents)
            .field("packages", &self.packages)
            .field("notes", &self.notes)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// The fields of a subscriber to create; the store allocates `id` and the timestamps.
#[derive(Clone, PartialEq, Eq)]
pub struct NewSubscriber {
    /// See [`Subscriber::username`].
    pub username: String,
    /// See [`Subscriber::password`].
    pub password: String,
    /// Default `true`.
    pub enabled: bool,
    /// See [`Subscriber::trial`].
    pub trial: bool,
    /// See [`Subscriber::expires_at`].
    pub expires_at: Option<u64>,
    /// Default 1.
    pub max_connections: u32,
    /// See [`Subscriber::allowed_ips`].
    pub allowed_ips: Vec<Cidr>,
    /// See [`Subscriber::allowed_user_agents`].
    pub allowed_user_agents: Vec<String>,
    /// See [`Subscriber::packages`].
    pub packages: Vec<String>,
    /// See [`Subscriber::notes`].
    pub notes: String,
}

impl NewSubscriber {
    /// A subscriber with these credentials and the defaults (enabled, one connection, no
    /// packages).
    #[must_use]
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
            ..Self::default()
        }
    }

    /// The record with `id`, created and updated at `now`.
    #[must_use]
    pub fn into_subscriber(self, id: u64, now: u64) -> Subscriber {
        Subscriber {
            id,
            username: self.username,
            password: self.password,
            enabled: self.enabled,
            trial: self.trial,
            expires_at: self.expires_at,
            max_connections: self.max_connections,
            allowed_ips: self.allowed_ips,
            allowed_user_agents: self.allowed_user_agents,
            packages: self.packages,
            notes: self.notes,
            created_at: now,
            updated_at: now,
        }
    }
}

impl Default for NewSubscriber {
    fn default() -> Self {
        Self {
            username: String::new(),
            password: String::new(),
            enabled: true,
            trial: false,
            expires_at: None,
            max_connections: 1,
            allowed_ips: Vec::new(),
            allowed_user_agents: Vec::new(),
            packages: Vec::new(),
            notes: String::new(),
        }
    }
}

impl fmt::Debug for NewSubscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSubscriber")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("enabled", &self.enabled)
            .field("trial", &self.trial)
            .field("expires_at", &self.expires_at)
            .field("max_connections", &self.max_connections)
            .finish_non_exhaustive()
    }
}

/// A partial change: every `Some` field replaces the stored value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SubscriberPatch {
    /// New username (must stay unique).
    pub username: Option<String>,
    /// New password.
    pub password: Option<String>,
    /// Switch on or off.
    pub enabled: Option<bool>,
    /// Mark or unmark as trial.
    pub trial: Option<bool>,
    /// `Some(None)` removes the expiry.
    pub expires_at: Option<Option<u64>>,
    /// New connection limit.
    pub max_connections: Option<u32>,
    /// New address rules.
    pub allowed_ips: Option<Vec<Cidr>>,
    /// New user-agent rules.
    pub allowed_user_agents: Option<Vec<String>>,
    /// New packages.
    pub packages: Option<Vec<String>>,
    /// New notes.
    pub notes: Option<String>,
}

impl SubscriberPatch {
    /// Applies the patch to `s` (timestamps are the caller's business).
    pub fn apply(&self, s: &mut Subscriber) {
        if let Some(v) = &self.username {
            s.username.clone_from(v);
        }
        if let Some(v) = &self.password {
            s.password.clone_from(v);
        }
        if let Some(v) = self.enabled {
            s.enabled = v;
        }
        if let Some(v) = self.trial {
            s.trial = v;
        }
        if let Some(v) = self.expires_at {
            s.expires_at = v;
        }
        if let Some(v) = self.max_connections {
            s.max_connections = v;
        }
        if let Some(v) = &self.allowed_ips {
            s.allowed_ips.clone_from(v);
        }
        if let Some(v) = &self.allowed_user_agents {
            s.allowed_user_agents.clone_from(v);
        }
        if let Some(v) = &self.packages {
            s.packages.clone_from(v);
        }
        if let Some(v) = &self.notes {
            s.notes.clone_from(v);
        }
    }
}

impl fmt::Debug for SubscriberPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberPatch")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("enabled", &self.enabled)
            .field("trial", &self.trial)
            .field("expires_at", &self.expires_at)
            .field("max_connections", &self.max_connections)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub() -> Subscriber {
        NewSubscriber::new("alice", "s3cret").into_subscriber(1, 100)
    }

    fn paths(s: &Subscriber) -> Vec<String> {
        s.issues().into_iter().map(|i| i.path).collect()
    }

    #[test]
    fn a_default_subscriber_is_valid() {
        assert!(sub().issues().is_empty());
        assert_eq!(sub().max_connections, 1);
        assert!(sub().enabled);
    }

    #[test]
    fn usernames_take_a_limited_charset() {
        for good in ["a", "A.b_c@d-e", "0123456789", &"x".repeat(64)] {
            assert_eq!(username_problem(good), None, "{good}");
        }
        for bad in ["", "a b", "a/b", "é", "a:b", &"x".repeat(65)] {
            assert!(username_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn passwords_are_1_to_128_bytes_without_url_delimiters() {
        assert_eq!(password_problem("x"), None);
        assert_eq!(password_problem(&"x".repeat(128)), None);
        assert_eq!(password_problem("p@ss w0rd!$%&"), None);
        for bad in ["", "a/b", "a?b", "a#b", "a\nb", &"x".repeat(129)] {
            assert!(password_problem(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn field_problems_carry_their_path() {
        let mut s = sub();
        s.expires_at = Some(0);
        s.allowed_user_agents = vec!["vlc".into(), String::new()];
        s.packages = vec!["gold".into(), "with space".into(), "gold".into()];
        s.notes = "n".repeat(MAX_NOTES + 1);
        assert_eq!(
            paths(&s),
            [
                "expires_at",
                "allowed_user_agents[1]",
                "packages[1]",
                "packages[2]",
                "notes"
            ]
        );
        s.expires_at = Some(MAX_EXPIRES_AT + 1);
        assert!(paths(&s).contains(&"expires_at".to_owned()));
    }

    #[test]
    fn state_order_is_disabled_expired_trial_active() {
        let mut s = sub();
        assert_eq!(s.state(1000), SubscriberState::Active);
        s.trial = true;
        assert_eq!(s.state(1000), SubscriberState::Trial);
        s.expires_at = Some(1000);
        assert_eq!(s.state(999), SubscriberState::Trial);
        assert_eq!(s.state(1000), SubscriberState::Expired);
        s.enabled = false;
        assert_eq!(s.state(1000), SubscriberState::Disabled);
    }

    #[test]
    fn address_agent_and_package_rules() {
        let mut s = sub();
        let ip: IpAddr = "192.0.2.7".parse().unwrap();
        assert!(s.allows_ip(ip));
        s.allowed_ips = vec!["198.51.100.0/24".parse().unwrap()];
        assert!(!s.allows_ip(ip));
        s.allowed_ips.push("192.0.2.0/24".parse().unwrap());
        assert!(s.allows_ip(ip));
        assert!(s.allows_ip("::ffff:192.0.2.9".parse().unwrap()));

        assert!(s.allows_user_agent("anything"));
        s.allowed_user_agents = vec!["TiviMate".into()];
        assert!(s.allows_user_agent("tivimate/4.7 (Android)"));
        assert!(!s.allows_user_agent("VLC/3.0"));

        assert!(!s.entitled(&["gold"]));
        s.packages = vec!["gold".into()];
        assert!(s.entitled(&["silver", "gold"]));
        assert!(!s.entitled(&["silver"]));
        assert!(!s.entitled::<&str>(&[]));
        s.packages = vec![ALL_PACKAGES.into()];
        assert!(s.entitled::<&str>(&[]));
    }

    #[test]
    fn debug_never_shows_the_password() {
        let s = sub();
        assert!(!format!("{s:?}").contains("s3cret"));
        assert!(!format!("{:?}", NewSubscriber::new("a", "s3cret")).contains("s3cret"));
        let patch = SubscriberPatch {
            password: Some("s3cret".into()),
            ..SubscriberPatch::default()
        };
        assert!(!format!("{patch:?}").contains("s3cret"));
    }

    #[test]
    fn patches_replace_only_given_fields() {
        let mut s = sub();
        s.expires_at = Some(5000);
        SubscriberPatch {
            notes: Some("vip".into()),
            expires_at: Some(None),
            max_connections: Some(0),
            ..SubscriberPatch::default()
        }
        .apply(&mut s);
        assert_eq!(s.notes, "vip");
        assert_eq!(s.expires_at, None);
        assert_eq!(s.max_connections, 0);
        assert_eq!(s.username, "alice");
        assert_eq!(s.password, "s3cret");
    }
}
