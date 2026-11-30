//! The subscriber store switch (`subscribers`, AD-30). The subscribers themselves are data in
//! `<data_dir>/subscribers/`, not configuration.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};

/// Subscribers (Xtream "lines"): accounts with a password, an expiry, a connection limit and
/// packages. They are kept in `<data_dir>/subscribers/` and managed through the API; this
/// section only switches the feature on and sets how it behaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscribersConfig {
    /// Open the subscriber store. Off by default.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub enabled: bool,
    /// What happens when a subscriber at the connection limit opens one more connection:
    /// `deny` refuses the new one, `kick_oldest` closes the oldest and admits the new one.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnLimit>)]
    pub on_limit: OnLimit,
    /// Seconds between re-checks of a running subscriber session, so that disabling,
    /// expiry or a changed address rule closes it.
    #[serde(
        default = "d::subscribers_recheck_s::get",
        skip_serializing_if = "d::subscribers_recheck_s::is"
    )]
    #[schemars(transform = d::subscribers_recheck_s::schema)]
    #[schemars(range(min = 1, max = 3600))]
    pub recheck_s: u32,
    /// Hours a trial subscriber runs when it is created without an explicit expiry.
    #[serde(
        default = "d::subscribers_trial_hours::get",
        skip_serializing_if = "d::subscribers_trial_hours::is"
    )]
    #[schemars(transform = d::subscribers_trial_hours::schema)]
    #[schemars(range(min = 1, max = 8760))]
    pub trial_hours: u32,
}

impl Default for SubscribersConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            on_limit: OnLimit::default(),
            recheck_s: d::subscribers_recheck_s::get(),
            trial_hours: d::subscribers_trial_hours::get(),
        }
    }
}

/// What to do with a connection beyond a subscriber's `max_connections`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    /// Refuse the new connection (403).
    #[default]
    Deny,
    /// Close the oldest connection of the subscriber and admit the new one.
    KickOldest,
}
