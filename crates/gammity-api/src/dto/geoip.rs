//! The GeoIP status of the API (`GET /geoip`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether a GeoIP database is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeoIpState {
    /// `settings.geoip.database` is not set: every client address has an unknown country.
    NotConfigured,
    /// A database is loaded and answers.
    Loaded,
    /// The configured database could not be read or parsed (see `error`); every client
    /// address has an unknown country.
    Failed,
}

/// Answer of `GET /geoip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GeoIpStatus {
    /// Whether a database is in use.
    pub state: GeoIpState,
    /// The path of the database file, as resolved from `settings.geoip.database`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub database: Option<String>,
    /// The type the database names itself, such as `GeoLite2-Country`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub database_type: Option<String>,
    /// When the database was built, RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub build_date: Option<String>,
    /// When gammity read the file, RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loaded_at: Option<String>,
    /// Why the last attempt to read the file failed. With `state` `loaded` the previous
    /// database keeps answering.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}
