//! Known clients: names for the machines that pull streams.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::net::Cidr;

/// Most known clients a config may list.
pub const MAX_KNOWN_CLIENTS: usize = 256;
/// Most addresses or networks one known client may list.
pub const MAX_CLIENT_MATCHES: usize = 64;
/// Most user agent patterns one known client may list.
pub const MAX_CLIENT_PATTERNS: usize = 32;
/// Longest user agent pattern of a known client, in characters.
pub const MAX_CLIENT_PATTERN: usize = 128;
/// Longest display name of a known client, in characters.
pub const MAX_CLIENT_NAME: usize = 64;
/// Longest description of a known client, in characters.
pub const MAX_CLIENT_DESCRIPTION: usize = 256;

/// How the address list and the user agent list of an entry combine when both are filled in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchCombine {
    /// A session matches when its address is in the address list **or** its user agent contains
    /// one of the user agent texts (the default).
    #[default]
    Any,
    /// A session matches only when its address is in the address list **and** its user agent
    /// contains one of the texts. Protocols without a `User-Agent` (SRT, RTMP, UDP) never match
    /// an entry that lists user agents here.
    All,
}

impl MatchCombine {
    /// True for the default, so it is left out of the written config.
    #[must_use]
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }
}

/// A machine (or group of machines) that pulls streams from this server, named by its IP
/// addresses and/or the `User-Agent` it sends. Sessions whose client address falls inside one of
/// the `match` entries (or whose user agent contains one of the `user_agents` texts, see
/// `combine`) show the name next to (and in the lists, instead of) the bare address, so "who fetches what" is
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
    #[serde(rename = "match", default, skip_serializing_if = "Vec::is_empty")]
    pub r#match: Vec<Cidr>,
    /// Texts to look for in the `User-Agent` header (HTTP-TS, HLS, DASH, Icecast), for example
    /// `Flussonic` or `VLC/`. A session matches when its user agent contains any of them,
    /// ignoring case (the same rule as `known_players`). Protocols without a user agent never
    /// match on this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_agents: Vec<String>,
    /// How `match` and `user_agents` combine when both are listed: `any` (the default) or `all`.
    #[serde(default, skip_serializing_if = "MatchCombine::is_any")]
    pub combine: MatchCombine,
    /// Free text for the operators, shown in the settings only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Most known players a config may list.
pub const MAX_KNOWN_PLAYERS: usize = 256;
/// Most user agent patterns one known player may list.
pub const MAX_PLAYER_PATTERNS: usize = 32;
/// Longest user agent pattern, in characters.
pub const MAX_PLAYER_PATTERN: usize = 128;

/// A player (an app, a set-top box, a DVR) named by the `User-Agent` it sends and/or its IP
/// address. A session whose user agent contains one of the `user_agent` texts (case does not
/// matter), or whose address is in `addresses` (see `combine`), shows this name as its player in the dashboard, the API (field `player`) and the session records. Purely
/// informational: it plays no part in access. A `player` query parameter on the play URL names
/// the player directly and wins over this list. Entries are tried in order; the first match
/// wins. Changes apply to sessions that start afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KnownPlayer {
    /// Display name, unique within `settings.known_players` (for example `VLC` or
    /// `Living room box`). At most 64 characters of single-line text.
    pub name: String,
    /// Texts to look for in the `User-Agent` header, for example `VLC/` or `ExoPlayer`. A
    /// session matches when its user agent contains any of them, ignoring case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_agent: Vec<String>,
    /// IPv4 or IPv6 addresses and networks in CIDR notation that belong to this player.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<Cidr>,
    /// How `user_agent` and `addresses` combine when both are listed: `any` (the default) or
    /// `all`. With `all`, protocols without a user agent never match.
    #[serde(default, skip_serializing_if = "MatchCombine::is_any")]
    pub combine: MatchCombine,
}
