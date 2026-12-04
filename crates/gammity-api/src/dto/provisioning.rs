//! Provisioning types of the API (`/provisioning`): the state of the sources, their pending
//! proposals and the answer of an apply. Hook URLs, answer bodies and input addresses never
//! appear here; an item names its channel key, its stream and the paths that change.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ChangePlan;

/// Answer of `GET /provisioning`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningOverview {
    /// Whether this node runs the schedule (`refresh_s`): always on a node of its own, only
    /// on the controller in a cluster. "Run now" and "Apply" work on every node.
    pub schedules: bool,
    /// The sources of the running config, in file order.
    pub sources: Vec<ProvisioningSourceStatus>,
}

/// The state of one provisioning source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningSourceStatus {
    /// Source id.
    pub id: String,
    /// `discover`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The `source_discover` hook it asks.
    pub hook: String,
    /// Whether the config enables it.
    pub enabled: bool,
    /// `review` or `auto`.
    pub apply: String,
    /// `disabled`, `idle` (not asked yet), `running`, `ok` (the last run worked) or `failing`
    /// (the last run failed; the last good answer is kept).
    pub state: String,
    /// The last run.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_run: Option<ProvisioningRun>,
    /// When a run last worked (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_success: Option<String>,
    /// When the schedule asks next (RFC 3339, UTC); absent when this node does not run the
    /// schedule or `refresh_s` is 0.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next_run: Option<String>,
    /// Why the last run failed, or why the last good answer cannot be used.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// Why the proposal was not applied automatically (`apply: "auto"` only): too many
    /// streams would go, an item cannot be applied, a `config.validate` hook refused, ...
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub held: Option<String>,
    /// Whether there is a last good answer.
    pub has_answer: bool,
    /// The channels of the last good answer that passed every check.
    pub channels: usize,
    /// The channels of the last good answer that failed a check.
    pub skipped: usize,
    /// Why the first of them failed (never an address).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub skipped_reason: Option<String>,
    /// How many streams carry this source's marker.
    pub managed: usize,
    /// What the pending proposal would do.
    pub pending: ProvisioningCounts,
}

/// One run of a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningRun {
    /// When it ended (RFC 3339, UTC).
    pub at: String,
    /// How long it took.
    pub duration_ms: u64,
    /// `ok` (a new list), `unchanged` (the hook kept its last list) or `failed`.
    pub result: String,
}

/// The items of a proposal by action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningCounts {
    /// New streams.
    pub add: usize,
    /// Streams whose owned fields change.
    pub update: usize,
    /// Streams enabled again (their channel returned).
    pub enable: usize,
    /// Streams disabled (their channel is gone).
    pub disable: usize,
    /// Streams removed (their channel is gone).
    pub remove: usize,
    /// Items that cannot be applied (counted in their action too).
    pub problems: usize,
}

/// Answer of `GET /provisioning/{id}`: the pending proposal and what applying it would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ProvisioningProposal {
    /// The source.
    pub source: ProvisioningSourceStatus,
    /// Why the whole proposal is refused (an empty answer without `confirm_empty`, a missing
    /// template); `items` is then empty.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// The items: the answer's order, then the streams of gone channels in config order.
    pub items: Vec<ProvisioningItem>,
    /// The change plan of applying the items (all, or the `keys` of the query) that can be
    /// applied. The `config.validate` hooks are asked when the change is applied, not here.
    pub plan: ChangePlan,
}

/// One item of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningItem {
    /// The channel key at the provider.
    pub key: String,
    /// `add`, `update`, `enable`, `disable` or `remove`.
    pub action: String,
    /// The stream id (for `add`: the id the new stream gets).
    pub stream: String,
    /// The paths that change (`name`, `inputs`, `enabled`, `provisioned.missing`, ...); empty
    /// for `add` and `remove`.
    pub changes: Vec<String>,
    /// Why the item cannot be applied; it is skipped when the proposal is applied.
    pub problems: Vec<String>,
}

/// Body of `POST /provisioning/{id}/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningApplyRequest {
    /// The channel keys to apply; all items when absent.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub keys: Option<Vec<String>>,
    /// The revision the change is based on (or `If-Match`); the running one when absent. The
    /// proposal is computed again on the config the change is made on, so a change made
    /// meanwhile is never overwritten.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision: Option<String>,
}

/// `data` of the answer of `POST /provisioning/{id}/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningApplyResult {
    /// Source id.
    pub source: String,
    /// What was applied.
    pub applied: ProvisioningCounts,
    /// Items of the selection that were not applied because they cannot be (with why).
    pub skipped: Vec<ProvisioningItem>,
}

/// WebSocket message `provisioning.changed`: some provisioning source changed its state or its
/// pending proposal. It carries no data: the client fetches `GET /provisioning` (and the
/// proposal it shows) again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisioningChanged {
    /// Counts the changes of this process; only a different value matters.
    pub revision: u64,
}
