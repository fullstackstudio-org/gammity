//! Dashboard settings.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use crate::secret::Secret;

/// Settings of the embedded dashboard.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct UiConfig {
    /// Other gammity instances the dashboard can switch to (server switcher in the top bar)
    /// and that the "All servers" page summarises. Each remote server must list the origin of
    /// this dashboard in its `http.cors_origins`.
    #[serde(
        serialize_with = "super::node::serialize_written",
        skip_serializing_if = "super::node::none_written"
    )]
    pub servers: Vec<UiServer>,
    /// Optional dashboard features that are hidden until switched on. They only change what the
    /// dashboard shows; nothing here starts, stops or restarts a stream.
    #[serde(skip_serializing_if = "is_default")]
    pub features: UiFeatures,
    /// Show every change with its full diff in a review dialog before it is saved. Off: Save
    /// applies at once and a message offers Undo and the details; deleting something or a
    /// change that restarts several channels still asks first.
    #[serde(default, skip_serializing_if = "super::defaults::is_false")]
    #[schemars(extend("default" = false))]
    pub review_changes: bool,
}

/// Optional parts of the dashboard that can be switched on or off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct UiFeatures {
    /// Show the Multiplexes tab under Streams. On by default. The tab stays visible while the
    /// config already has a multiplex, so turning this off never hides existing ones.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub multiplexes: bool,
    /// Show the Transcoders tab under Streams, for shared transcoders that several streams use.
    /// Off by default. Transcoding inside a stream works without it, and the tab stays visible
    /// while the config already has a shared transcoder, so existing setups lose nothing.
    #[serde(skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub transcoders: bool,
    /// Show the Mosaic page: a wall of live preview pictures of every stream. Off by default;
    /// the overview already shows the channels with their pictures.
    #[serde(skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub mosaic: bool,
    /// Show tags and categories of streams in the dashboard: the fields on a stream, the
    /// filters and the columns of the stream list. On by default. Turning it off only hides
    /// them in the dashboard; tags and categories in the config keep working.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub tags: bool,
}

impl Default for UiFeatures {
    fn default() -> Self {
        Self {
            multiplexes: true,
            transcoders: false,
            mosaic: false,
            tags: true,
        }
    }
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
    /// Set by `Config::resolve` on an entry made from `nodes[]` or `manage`; never from a
    /// config file.
    #[serde(skip)]
    #[schemars(skip)]
    pub node: super::NodeMark,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_are_off_and_not_written_by_default() {
        let ui = UiConfig::default();
        assert!(!ui.features.transcoders);
        assert!(ui.features.multiplexes);
        assert_eq!(serde_json::to_value(&ui).unwrap(), serde_json::json!({}));
    }

    #[test]
    fn features_roundtrip_and_reject_unknown_keys() {
        let ui: UiConfig =
            serde_json::from_str(r#"{ "features": { "transcoders": true } }"#).unwrap();
        assert!(ui.features.transcoders);
        assert_eq!(
            serde_json::to_value(&ui).unwrap(),
            serde_json::json!({ "features": { "transcoders": true } })
        );
        assert!(serde_json::from_str::<UiConfig>(r#"{ "features": { "nope": true } }"#).is_err());
    }

    #[test]
    fn multiplexes_default_on_and_only_written_when_off() {
        let ui: UiConfig =
            serde_json::from_str(r#"{ "features": { "transcoders": true } }"#).unwrap();
        assert!(ui.features.multiplexes);
        let off: UiConfig =
            serde_json::from_str(r#"{ "features": { "multiplexes": false } }"#).unwrap();
        assert!(!off.features.multiplexes);
        assert_eq!(
            serde_json::to_value(&off).unwrap(),
            serde_json::json!({ "features": { "multiplexes": false } })
        );
    }
}
