//! Declared packages (`packages[]`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::CountryRules,
    defaults::{self as d, is_default},
};

/// A package (subscription group). Streams join a package by listing its id in
/// `streams[].packages`; that works without an entry here too (a plain name). An entry adds a
/// display name and country rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Package {
    /// The package name `streams[].packages` and the access backends use. Unique.
    pub id: String,
    /// Display name for the dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Country rules of the package (GeoIP, see `settings.geoip`). When at least one package
    /// of a stream defines rules, the client must pass the rules of at least one of them, on
    /// top of the country rules of the stream's access policy.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CountryRules>)]
    pub countries: CountryRules,
}
