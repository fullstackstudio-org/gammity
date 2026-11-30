//! Subscriber and package types of the API (task 12.3): `GET/POST /subscribers`,
//! `GET/PUT/DELETE /subscribers/{id}`, `POST /subscribers/bulk`, `POST /subscribers/{id}/kick`,
//! `POST /subscribers/import` and `GET /packages`.
//!
//! The request types that carry a password hide it from their `Debug` output.

use std::fmt;

use gammity_config::model::CountryRules;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::subscribers::SubscriberState;

/// Reads a field that may be absent (`None`), `null` (`Some(None)`) or a value
/// (`Some(Some(v))`).
fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// One subscriber as the API shows it: the stored record plus what is derived from it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberView {
    /// Allocated by the store, never reused.
    pub id: u64,
    /// Unique; 1 to 64 of `A-Z a-z 0-9 . _ @ -`.
    pub username: String,
    /// The password. Absent for the `observer` role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// A disabled subscriber is refused.
    pub enabled: bool,
    /// A trial line.
    pub trial: bool,
    /// Unix seconds after which the subscriber is refused; absent = never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Most distinct client sessions at the same time; 0 = unlimited.
    pub max_connections: u32,
    /// Client networks the subscriber may connect from (CIDR); empty = any.
    pub allowed_ips: Vec<String>,
    /// Case-insensitive substrings of which the user agent must contain one; empty = any.
    pub allowed_user_agents: Vec<String>,
    /// Package names; `"*"` = every stream.
    pub packages: Vec<String>,
    /// Free text.
    pub notes: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds of the last change.
    pub updated_at: u64,
    /// `active`, `expired`, `disabled` or `trial` right now.
    pub state: SubscriberState,
    /// Connection slots held right now (reserved or confirmed).
    pub active_connections: u32,
    /// Unix seconds of the last admission, since gammity started or the last compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
}

impl fmt::Debug for SubscriberView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberView")
            .field("id", &self.id)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// Number of subscribers per state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberCounts {
    /// Every subscriber.
    pub total: u64,
    /// Enabled, not expired, not a trial.
    pub active: u64,
    /// Enabled and past `expires_at`.
    pub expired: u64,
    /// Switched off.
    pub disabled: u64,
    /// Enabled, not expired, a trial.
    pub trial: u64,
}

/// Answer of `GET /subscribers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberList {
    /// This page.
    pub items: Vec<SubscriberView>,
    /// Subscribers that match the filters (all pages).
    pub total: u64,
    /// Subscribers per state over the whole store, whatever the filters are.
    pub counts: SubscriberCounts,
    /// Pass this as `cursor` (with the same `sort` and `order`) to get the next page; absent
    /// on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Body of `POST /subscribers`. Every field is optional: a missing username (10 characters)
/// and password (12 characters) are generated from an alphabet without look-alike characters.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSubscriberRequest {
    /// Default: generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Default: generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Default `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// A trial line. Without `expires_at` it expires `subscribers.trial_hours` from now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<bool>,
    /// Unix seconds after which the subscriber is refused. Default: never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Default 1; 0 = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    /// CIDR networks; default empty (any address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_ips: Option<Vec<String>>,
    /// Substrings of the user agent; default empty (any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_user_agents: Option<Vec<String>>,
    /// Package names; default empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
    /// Free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl fmt::Debug for CreateSubscriberRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateSubscriberRequest")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// Body of `PUT /subscribers/{id}`: the fields present are changed, the others stay.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSubscriberRequest {
    /// New username (must stay unique); the subscriber's running sessions close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// New password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Switch on or off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Mark or unmark as trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<bool>,
    /// New expiry in Unix seconds; `null` removes it.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<u64>")]
    pub expires_at: Option<Option<u64>>,
    /// New connection limit; 0 = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    /// New address rules (CIDR); empty = any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_ips: Option<Vec<String>>,
    /// New user-agent rules; empty = any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_user_agents: Option<Vec<String>>,
    /// New packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
    /// New notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl fmt::Debug for UpdateSubscriberRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateSubscriberRequest")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// Answer of `DELETE /subscribers/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberDeleted {
    /// The removed subscriber's id.
    pub id: u64,
    /// Its username.
    pub username: String,
}

/// Answer of `POST /subscribers/{id}/kick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberKicked {
    /// Sessions closed; the client may connect again.
    pub closed: u64,
}

/// What `POST /subscribers/bulk` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkSubscribersAction {
    /// Create `count` subscribers named `prefix` plus a number.
    Create,
    /// Push the expiry of subscribers that expire by `days` days (from the later of the
    /// expiry and now); subscribers without an expiry are skipped.
    Extend,
    /// Set (or, with `null`, remove) the expiry.
    SetExpiry,
    /// Switch on.
    Enable,
    /// Switch off.
    Disable,
    /// Add the package `package`.
    AddPackage,
    /// Remove the package `package`.
    RemovePackage,
    /// Delete.
    Delete,
}

/// A selection of subscribers by the same filters as `GET /subscribers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscriberFilter {
    /// Substring of the username or the notes (case-insensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Holds exactly this package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// In this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SubscriberState>,
}

/// Body of `POST /subscribers/bulk`: one action on up to 10,000 subscribers, applied as one
/// batch (all of them or none). Every action but `create` selects its subscribers with `ids`
/// or `filter` (not both).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkSubscribersRequest {
    /// What to do.
    pub action: BulkSubscribersAction,
    /// The subscribers by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<u64>>,
    /// The subscribers by filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<SubscriberFilter>,
    /// `create`: how many (1 to 10,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// `create`: the username prefix; the names are the prefix plus a number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// `create`: the first number; default 1. The numbers are padded with zeros to the width
    /// of the last one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<u32>,
    /// `create`: the other fields of every new subscriber (no username; a password given
    /// here is shared, otherwise each one gets its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<CreateSubscriberRequest>,
    /// `extend`: days to add (1 to 36,500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    /// `set_expiry`: Unix seconds, or `null` for never.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<u64>")]
    pub expires_at: Option<Option<u64>>,
    /// `add_package` and `remove_package`: the package name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

impl fmt::Debug for BulkSubscribersRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BulkSubscribersRequest")
            .field("action", &self.action)
            .field("ids", &self.ids.as_ref().map(Vec::len))
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

/// Answer of `POST /subscribers/bulk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BulkSubscribersResult {
    /// The action done.
    pub action: BulkSubscribersAction,
    /// Subscribers created, changed or deleted.
    pub count: u64,
    /// Selected subscribers that needed no change (already enabled, package already held,
    /// no expiry to extend, ...).
    pub skipped: u64,
    /// The ids of the subscribers that were changed or deleted, or created.
    pub ids: Vec<u64>,
    /// `create` only: the new subscribers with their credentials.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<SubscriberView>,
}

/// Answer of `POST /subscribers/import`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriberImportResult {
    /// Lines that created a subscriber.
    pub created: u64,
    /// Lines that replaced an existing subscriber (`mode=replace`).
    pub replaced: u64,
    /// Lines whose username exists already (`mode=skip`).
    pub skipped: u64,
}

/// One package of `GET /packages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageInfo {
    /// The package name `streams[].packages` and the subscribers use.
    pub id: String,
    /// Display name of a declared package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether `packages[]` declares it; otherwise the name is only used by streams or
    /// subscribers.
    pub declared: bool,
    /// Country rules of a declared package that has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countries: Option<CountryRules>,
    /// The streams that list the package in `streams[].packages`.
    pub streams: Vec<String>,
    /// Subscribers that list the package.
    pub subscribers: u64,
}

/// Answer of `GET /packages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageList {
    /// Declared packages and names used by streams or subscribers, sorted by id.
    pub packages: Vec<PackageInfo>,
    /// Subscribers that hold `"*"` (every stream).
    pub wildcard_subscribers: u64,
}
