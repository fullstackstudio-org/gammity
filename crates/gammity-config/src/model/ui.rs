//! Dashboard settings.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// Settings of the embedded dashboard.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct UiConfig {
    /// Other gammity instances the dashboard can switch to (server switcher in the top bar)
    /// and that the "All servers" page summarises. Each remote server must list the origin of
    /// this dashboard in its `http.cors_origins`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<UiServer>,
    /// Show every change with its full diff in a review dialog before it is saved. Off: Save
    /// applies at once and a message offers Undo and the details; deleting something or a
    /// change that restarts several channels still asks first.
    #[serde(default, skip_serializing_if = "super::defaults::is_false")]
    #[schemars(extend("default" = false))]
    pub review_changes: bool,
}

/// One remote gammity instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiServer {
    /// Display name, unique within `ui.servers`.
    pub name: String,
    /// Base URL of the remote server's API listener, for example `https://tv2.example.net:8000`.
    pub url: String,
    /// API token of the remote server (`gammity token create` there). The local server uses it
    /// for the "All servers" summary; dashboard users with the operator or admin role receive
    /// it to talk to the remote API directly, observers never do. Use a token with the
    /// lowest role that is enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
}
