//! The GeoIP status of the API (`GET /geoip`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where the database in use came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeoIpSource {
    /// Downloaded by gammity into `data_dir/geoip/` (DB-IP, or `settings.geoip.url`).
    Download,
    /// The file of `settings.geoip.path`.
    File,
}

/// What the GeoIP service is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeoIpState {
    /// `settings.geoip.enabled` is off: sessions have no country.
    Disabled,
    /// No database yet and no failure so far: the first download or read is under way.
    Loading,
    /// A database is loaded and answers (see `error` for a failed renewal).
    Loaded,
    /// There is no usable database (see `error`): sessions have no country.
    Failed,
}

/// Answer of `GET /geoip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GeoIpStatus {
    /// What the service is doing.
    pub state: GeoIpState,
    /// Where the database in use came from.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<GeoIpSource>,
    /// The file of the database in use.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub database: Option<String>,
    /// The type the database names itself, such as `DBIP-Country-Lite`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub database_type: Option<String>,
    /// When the database was built, RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub build_date: Option<String>,
    /// When gammity read the database into memory, RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loaded_at: Option<String>,
    /// When the downloaded file was fetched, RFC 3339 in UTC. Only for a download.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub downloaded_at: Option<String>,
    /// A download is running right now.
    pub downloading: bool,
    /// Why the last download or read failed. With `state` `loaded` the previous database
    /// keeps answering.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// The credit the database's licence asks for (DB-IP, CC BY 4.0), to show wherever
    /// countries are shown. Absent for other databases.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub attribution: Option<String>,
}
