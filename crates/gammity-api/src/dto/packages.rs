//! Package types of the API: `GET /packages`.

use gammity_config::model::CountryRules;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One package of `GET /packages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageInfo {
    /// The package name `streams[].packages` uses.
    pub id: String,
    /// Display name of a declared package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether `packages[]` declares it; otherwise the name is only used by streams.
    pub declared: bool,
    /// Country rules of a declared package that has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countries: Option<CountryRules>,
    /// The streams that list the package in `streams[].packages`.
    pub streams: Vec<String>,
}

/// Answer of `GET /packages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageList {
    /// Declared packages and names used by streams, sorted by id.
    pub packages: Vec<PackageInfo>,
}
