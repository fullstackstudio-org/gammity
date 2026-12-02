//! Known clients: names for the machines that pull streams.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::net::Cidr;

/// Most known clients a config may list.
pub const MAX_KNOWN_CLIENTS: usize = 256;
/// Most addresses or networks one known client may list.
pub const MAX_CLIENT_MATCHES: usize = 64;
/// Longest display name of a known client, in characters.
pub const MAX_CLIENT_NAME: usize = 64;
/// Longest description of a known client, in characters.
pub const MAX_CLIENT_DESCRIPTION: usize = 256;

/// A machine (or group of machines) that pulls streams from this server, named by its IP
/// addresses. Sessions whose client address falls inside one of the `match` entries show the
/// name next to (and in the lists, instead of) the bare address, so "who fetches what" is
/// readable without any change on the consumer side. The client address is the one every
/// session already carries: the TCP peer, or the `X-Forwarded-For` address when the peer is in
/// `http.trusted_proxies`.
///
/// Entries are tried in the order of the list and the first one that matches names the client,
/// so a narrow entry can sit above a wider network. Changing the list relabels open sessions
/// at once and restarts nothing. See `docs/known-clients.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KnownClient {
    /// Display name, unique within `settings.known_clients` (for example `transcoder80` or
    /// `DVR server`). At most 64 characters of single-line text.
    pub name: String,
    /// IPv4 or IPv6 addresses and networks in CIDR notation (`172.30.8.20`,
    /// `192.168.30.0/28`, `2001:db8::/48`) that belong to this client. A bare address means a
    /// single host. An IPv4-mapped IPv6 client address (`::ffff:192.0.2.7`) is matched as
    /// the IPv4 address it carries.
    #[serde(rename = "match")]
    pub r#match: Vec<Cidr>,
    /// Free text for the operators, shown in the settings only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}
