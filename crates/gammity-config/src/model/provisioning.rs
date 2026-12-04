//! Provisioning: streams that follow an external list. A source asks a `source_discover` hook
//! for the channels of a provider and turns them into streams (as a reviewable proposal, or
//! applied automatically); see docs/hooks-source-discover.md.
//!
//! Provisioning writes ordinary config: a discovered stream is a stream like any other, and
//! the `provisioned` marker on it, not its id, links it to its source.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};

/// Most entries of a source's `ignore` list.
pub const MAX_PROVISION_IGNORE: usize = 10_000;
/// Largest `max_channels`.
pub const MAX_PROVISION_CHANNELS: u32 = 20_000;

/// The `provisioning` section: the sources that create and update streams from a list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Provisioning {
    /// The sources. Each one asks its hook for a list and turns it into a proposal; what is
    /// done with the proposal depends on its `apply` setting. Applies live: nothing
    /// restarts, and only an applied proposal changes streams.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ProvisioningSource>,
}

/// One provisioning source. The `type` key selects what it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProvisioningSource {
    /// `discover`: a provider's channel list becomes streams, one per channel, each a copy
    /// of a template stream with the provider's fields on top.
    Discover(DiscoverSource),
    /// `metadata`: names, descriptions, logos and the like of streams that already exist are
    /// kept in step with an external system (a CMS, an EPG manager). It never creates,
    /// disables or removes a stream.
    Metadata(MetadataSource),
}

impl ProvisioningSource {
    /// The source id, unique within `provisioning.sources`.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Discover(s) => &s.id,
            Self::Metadata(s) => &s.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Discover(_) => "discover",
            Self::Metadata(_) => "metadata",
        }
    }

    /// Whether the source is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::Discover(s) => s.enabled,
            Self::Metadata(s) => s.enabled,
        }
    }

    /// The id of the endpoint the source asks.
    #[must_use]
    pub fn hook(&self) -> &str {
        match self {
            Self::Discover(s) => &s.hook,
            Self::Metadata(s) => &s.hook,
        }
    }
}

/// A stream field that a provisioning source may own: the source sets it when the stream is
/// made and keeps it in step afterwards (only when the answer carries it).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionField {
    /// `name`.
    Name,
    /// `category`.
    Category,
    /// `logo` (an `http(s)` URL).
    Logo,
    /// `tvg_id`.
    TvgId,
    /// `inputs`: the channel's inputs (network caller types only).
    Inputs,
    /// `description`.
    Description,
    /// `tags`.
    Tags,
    /// `processing.service.name` (the service name in the SDT).
    ServiceName,
    /// `processing.service.provider` (the provider name in the SDT).
    Provider,
}

impl ProvisionField {
    /// The default of `fields`: `name`, `category`, `logo`, `tvg_id` and `inputs`.
    pub const DEFAULT: [Self; 5] = [
        Self::Name,
        Self::Category,
        Self::Logo,
        Self::TvgId,
        Self::Inputs,
    ];

    /// The default of `fields` of a `metadata` source: the seven descriptive fields.
    pub const METADATA_DEFAULT: [Self; 7] = [
        Self::Name,
        Self::Description,
        Self::Category,
        Self::Logo,
        Self::TvgId,
        Self::ServiceName,
        Self::Provider,
    ];

    /// The name as it appears in `fields`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Category => "category",
            Self::Logo => "logo",
            Self::TvgId => "tvg_id",
            Self::Inputs => "inputs",
            Self::Description => "description",
            Self::Tags => "tags",
            Self::ServiceName => "service_name",
            Self::Provider => "provider",
        }
    }
}

/// How a proposal is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionApply {
    /// Nothing changes until an operator applies the proposal, all of it or selected
    /// channels, in the dashboard or through the API.
    #[default]
    Review,
    /// gammity applies the proposal itself after every run, as the actor `hook:<source id>`.
    /// Guarded: when a run would disable or remove more than `max_missing_pct` of the
    /// source's streams, or an item does not validate, nothing is applied and the proposal
    /// waits for review.
    Auto,
}

/// What happens to a stream whose channel is no longer in the provider's list. Only judged
/// when the answer says it is `complete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionOnMissing {
    /// The stream is disabled and marked `provisioned.missing`; it is enabled again when the
    /// channel returns.
    #[default]
    Disable,
    /// The stream is removed.
    Remove,
    /// The stream is left as it is.
    Keep,
}

/// A `discover` source: creates and updates streams from a provider's channel list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscoverSource {
    /// Unique id; shown on the streams it made and used as the actor `hook:<id>` of an
    /// automatic apply.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled sources are not asked and propose nothing; their streams stay as they are.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Id of a `source_discover` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters), for
    /// example the package to list. They are shown in the dashboard and the API: do not put
    /// credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Seconds between two runs. 0 asks only on demand ("Run now"), else 60 to 604800.
    /// Default: 3600.
    #[serde(
        default = "d::provisioning_refresh_s::get",
        skip_serializing_if = "d::provisioning_refresh_s::is"
    )]
    #[schemars(transform = d::provisioning_refresh_s::schema)]
    #[schemars(range(max = 604800))]
    pub refresh_s: u32,
    /// Id of the template stream: a stream that must be disabled (it is never started) and
    /// is never changed by provisioning. A new channel becomes a copy of it with the
    /// provider's fields on top; everything the provider does not own (outputs, processing,
    /// DVR, backup policy, access) comes from the template once and belongs to the operator
    /// afterwards.
    pub template: String,
    /// Prefix of the ids of the streams made here: the prefix plus the channel key in lower
    /// case. Lower case letters, digits, `_` and `-`, at most 16 characters, unique among
    /// the sources. Default: the source id plus `-`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,15}$"))]
    pub id_prefix: Option<String>,
    /// The stream fields the provider owns. On a later run only the owned fields that the
    /// answer carries are compared and updated. Empty (default): `name`, `category`, `logo`,
    /// `tvg_id` and `inputs`. Also allowed: `description`, `tags`, `service_name`,
    /// `provider`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ProvisionField>,
    /// `review` (default): the operator applies the proposal. `auto`: gammity applies it,
    /// within the limits of `max_missing_pct`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ProvisionApply>)]
    pub apply: ProvisionApply,
    /// What happens to a stream whose channel is gone from a `complete` answer: `disable`
    /// (default), `remove` or `keep`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ProvisionOnMissing>)]
    pub on_missing: ProvisionOnMissing,
    /// With `apply: "auto"`: when a run would disable or remove more than this percentage
    /// of the source's streams, nothing is applied and the proposal waits for review.
    /// Default: 20.
    #[serde(
        default = "d::provisioning_max_missing_pct::get",
        skip_serializing_if = "d::provisioning_max_missing_pct::is"
    )]
    #[schemars(transform = d::provisioning_max_missing_pct::schema)]
    #[schemars(range(max = 100))]
    pub max_missing_pct: u32,
    /// Most channels an answer may list; a longer list is refused. Default: 5000.
    #[serde(
        default = "d::provisioning_max_channels::get",
        skip_serializing_if = "d::provisioning_max_channels::is"
    )]
    #[schemars(transform = d::provisioning_max_channels::schema)]
    #[schemars(range(min = 1, max = 20000))]
    pub max_channels: u32,
    /// Channel keys to skip: they are never made into streams and never proposed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
}

impl DiscoverSource {
    /// The prefix of the stream ids: `id_prefix`, else the source id plus `-`.
    #[must_use]
    pub fn id_prefix(&self) -> String {
        self.id_prefix
            .clone()
            .unwrap_or_else(|| format!("{}-", self.id))
    }

    /// The fields the provider owns: `fields`, else [`ProvisionField::DEFAULT`].
    #[must_use]
    pub fn fields(&self) -> Vec<ProvisionField> {
        if self.fields.is_empty() {
            ProvisionField::DEFAULT.to_vec()
        } else {
            self.fields.clone()
        }
    }
}

/// A `metadata` source: keeps the descriptive fields of existing streams in step with an
/// external system. It changes only the fields it owns, only on streams that exist, and a
/// change restarts nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MetadataSource {
    /// Unique id; used as the actor `hook:<id>` of an automatic apply.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled sources are not asked and propose nothing.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Id of a `stream_metadata` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters). They
    /// are shown in the dashboard and the API: do not put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Seconds between two runs. 0 asks only on demand ("Run now"), else 60 to 604800.
    /// Default: 3600.
    #[serde(
        default = "d::provisioning_refresh_s::get",
        skip_serializing_if = "d::provisioning_refresh_s::is"
    )]
    #[schemars(transform = d::provisioning_refresh_s::schema)]
    #[schemars(range(max = 604800))]
    pub refresh_s: u32,
    /// The streams the source covers: stream ids or `tag:<tag>`. Empty (default): every
    /// stream, except the ones a `discover` source made and that this source does not name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// The stream fields the source owns. A field the answer leaves out is left alone.
    /// Empty (default): `name`, `description`, `category`, `logo`, `tvg_id`, `service_name`
    /// and `provider`. `inputs` and `tags` are not available here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ProvisionField>,
    /// `auto` (default): gammity applies the change itself after every run, because these
    /// fields restart nothing. `review`: the operator applies the proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub apply: Option<ProvisionApply>,
    /// Not accepted: a `metadata` source never makes streams. Parsed only so that validation
    /// can say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub template: Option<String>,
    /// Not accepted: a `metadata` source never makes streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub id_prefix: Option<String>,
    /// Not accepted: a `metadata` source never disables or removes streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub on_missing: Option<ProvisionOnMissing>,
    /// Not accepted: a `metadata` source never disables or removes streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub max_missing_pct: Option<u32>,
    /// Not accepted: a `metadata` source has no channel list to ignore keys of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub ignore: Vec<String>,
}

impl MetadataSource {
    /// The fields the source owns: `fields`, else [`ProvisionField::METADATA_DEFAULT`].
    #[must_use]
    pub fn fields(&self) -> Vec<ProvisionField> {
        if self.fields.is_empty() {
            ProvisionField::METADATA_DEFAULT.to_vec()
        } else {
            self.fields.clone()
        }
    }

    /// How a proposal is applied: `apply`, else `auto`.
    #[must_use]
    pub fn apply(&self) -> ProvisionApply {
        self.apply.unwrap_or(ProvisionApply::Auto)
    }
}

/// The marker on a stream that a provisioning source made. It, not the stream id, links the
/// stream to its channel at the provider, so an operator may rename the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provisioned {
    /// Id of the provisioning source.
    pub source: String,
    /// The channel's key at the provider (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`).
    pub key: String,
    /// Set by provisioning when the channel is no longer in the provider's list and the
    /// stream was disabled for it; cleared again when the channel returns.
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub missing: bool,
}
