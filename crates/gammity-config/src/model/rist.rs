//! RIST inputs and outputs (`type: "rist"`), on librist. See docs/rist.md.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    cas::Descramble,
    defaults::{self as d, is_default},
};
use crate::secret::Secret;

use super::PlayPolicy;

/// Most peers (the main one plus `peers`) of one RIST input or output.
pub const RIST_MAX_PEERS: usize = 8;
/// Smallest and largest recovery buffer, milliseconds.
pub const RIST_BUFFER_RANGE_MS: (u32, u32) = (50, 30_000);
/// Longest passphrase librist keeps.
pub const RIST_MAX_SECRET_LEN: usize = 127;
/// Longest SRP username or password.
pub const RIST_MAX_SRP_LEN: usize = 255;
/// Most SRP accounts of one listener.
pub const RIST_MAX_USERS: usize = 64;

/// An SRP account of a RIST listener (main and advanced profile): the user name and password
/// a sender has to present. The password is never stored by librist or gammity itself, only
/// a salted verifier derived from it when the input or output starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RistUser {
    /// User name, 1 to 255 bytes.
    #[schemars(length(min = 1, max = 255))]
    pub username: String,
    /// Password, 1 to 255 bytes.
    pub password: Secret,
}

/// RIST profile (VSF TR-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RistProfile {
    /// TR-06-1: RTP over UDP with RTCP NACKs on the next port. Even ports; no encryption;
    /// one flow per port.
    Simple,
    /// TR-06-2: a GRE tunnel over one UDP port, PSK encryption, several peers.
    #[default]
    Main,
    /// TR-06-3: the main profile with the advanced framing (32-bit sequence numbers).
    Advanced,
}

/// Who opens the RIST connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RistMode {
    /// Connect to `host:port`.
    Caller,
    /// Bind `port` (on `host`, if set) and wait for the other side.
    Listener,
}

/// AES key length of RIST PSK encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum RistAes {
    /// AES-128.
    #[default]
    #[serde(rename = "128")]
    Aes128,
    /// AES-256.
    #[serde(rename = "256")]
    Aes256,
}

impl RistAes {
    /// The key length in bits.
    #[must_use]
    pub fn bits(self) -> u16 {
        match self {
            Self::Aes128 => 128,
            Self::Aes256 => 256,
        }
    }
}

/// A further path of a RIST input or output: a second line, another network or another
/// site. An input merges what arrives on all its paths (bonding, redundancy); an output
/// sends to all of them (see `weight`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RistPeer {
    /// `caller` or `listener`. Default: the mode of the input or output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RistMode>,
    /// Remote host (caller) or local address or multicast group to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener).
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Network interface (name or IP address) of this path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Output only: 0 sends every packet over this path (redundancy, the default); above 0
    /// spreads the packets over the paths with a weight in that ratio (bonding).
    #[serde(default, skip_serializing_if = "is_default")]
    pub weight: u32,
}

/// RIST input: receives a transport stream over RIST.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RistInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// RIST profile: `simple`, `main` (default) or `advanced`. Both sides must use the same.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RistProfile>)]
    pub profile: RistProfile,
    /// `listener` waits for the sender on `port`, `caller` connects to a sender that
    /// listens on `host:port`.
    pub mode: RistMode,
    /// Remote host (caller), or local address or multicast group to bind (listener;
    /// default all IPv4 addresses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener). Even for the simple profile.
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Network interface (name or IP address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Further paths (bonding or redundancy): what arrives on any of them is merged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<RistPeer>,
    /// Recovery buffer in milliseconds: how long a lost packet may take to be resent. Use
    /// about 4 to 8 times the round-trip time, and the same value on the sender.
    #[serde(
        default = "d::rist_buffer_ms::get",
        skip_serializing_if = "d::rist_buffer_ms::is"
    )]
    #[schemars(transform = d::rist_buffer_ms::schema)]
    #[schemars(range(min = 50, max = 30000))]
    pub buffer_ms: u32,
    /// Pre-shared passphrase for AES encryption (main and advanced profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// AES key length with `secret`: `128` (default) or `256`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RistAes>)]
    pub aes: RistAes,
    /// SRP user name (main and advanced profile). A caller presents it to the listener it
    /// connects to; a listener without `users` accepts this one user. Needs `password`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 255))]
    pub username: Option<String>,
    /// SRP password of `username`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// SRP accounts a listener accepts (several senders with their own credentials). A sender
    /// that does not authenticate with one of them delivers nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<RistUser>,
    /// Interoperate with librist older than 0.2.16 when authenticating with SRP (for instance
    /// the 0.2.11 `ristsender`/`ristreceiver` and TSDuck of Debian and Ubuntu): those use an
    /// unpadded SRP wire format and have no option for it. Set it on this side when the other
    /// end is such a version; leave it off against librist 0.2.16 or newer, gammity included.
    /// Needs SRP credentials.
    #[serde(default, skip_serializing_if = "crate::model::defaults::is_false")]
    pub srp_compat: bool,
    /// Ceiling of the return traffic (retransmission requests) in kbit/s. Default: librist's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub bandwidth_kbps: Option<u32>,
    /// Name this side gives in its RTCP reports (CNAME). Default: librist's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cname: Option<String>,
    /// Access policy for senders publishing to this listener; replaces `auth.publish`. Only
    /// `allow`, `deny` and `backend` apply: the sender's address and, with SRP, the user it
    /// authenticated as reach the backend. Checked once the sender has connected; its data is
    /// dropped until then and for good when refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PlayPolicy>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// RIST output: sends the stream over RIST.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RistOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` or `rist` caller,
    /// `rtmp` push, `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the
    /// others. Only for streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the primary (first)
    /// rendition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (a `rist`
    /// caller among them), `always` for the others. Without `cluster.standby` it has no
    /// effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// RIST profile: `simple`, `main` (default) or `advanced`. Both sides must use the same.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RistProfile>)]
    pub profile: RistProfile,
    /// `caller` sends to a receiver that listens on `host:port`; `listener` waits on `port`
    /// for a receiver to connect.
    pub mode: RistMode,
    /// Remote host or multicast group (caller), or local address to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener). Even for the simple profile.
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Network interface (name or IP address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// With `peers`: 0 sends every packet over the main path (redundancy, the default); above
    /// 0 takes part in bonding with this weight.
    #[serde(default, skip_serializing_if = "is_default")]
    pub weight: u32,
    /// Further paths (bonding or redundancy, see `weight`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<RistPeer>,
    /// Recovery buffer in milliseconds: how long sent packets are kept for retransmission.
    /// Use the same value as the receiver.
    #[serde(
        default = "d::rist_buffer_ms::get",
        skip_serializing_if = "d::rist_buffer_ms::is"
    )]
    #[schemars(transform = d::rist_buffer_ms::schema)]
    #[schemars(range(min = 50, max = 30000))]
    pub buffer_ms: u32,
    /// Pre-shared passphrase for AES encryption (main and advanced profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// AES key length with `secret`: `128` (default) or `256`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RistAes>)]
    pub aes: RistAes,
    /// SRP user name (main and advanced profile). A caller presents it to the listener it
    /// connects to; a listener without `users` accepts this one user. Needs `password`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 255))]
    pub username: Option<String>,
    /// SRP password of `username`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// SRP accounts a listener accepts (several senders with their own credentials). A sender
    /// that does not authenticate with one of them delivers nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<RistUser>,
    /// Interoperate with librist older than 0.2.16 when authenticating with SRP (for instance
    /// the 0.2.11 `ristsender`/`ristreceiver` and TSDuck of Debian and Ubuntu): those use an
    /// unpadded SRP wire format and have no option for it. Set it on this side when the other
    /// end is such a version; leave it off against librist 0.2.16 or newer, gammity included.
    /// Needs SRP credentials.
    #[serde(default, skip_serializing_if = "crate::model::defaults::is_false")]
    pub srp_compat: bool,
    /// Ceiling of payload plus retransmissions per path in kbit/s. Default: librist's
    /// (100000). Set it above the stream's bitrate with room for retransmissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub bandwidth_kbps: Option<u32>,
    /// Name this side gives in its RTCP reports (CNAME). Default: librist's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cname: Option<String>,
}

/// The settings a RIST input and output share, for validation and the transport.
#[derive(Debug, Clone, Copy)]
pub struct RistLink<'a> {
    /// Profile.
    pub profile: RistProfile,
    /// Mode of the main path.
    pub mode: RistMode,
    /// Host of the main path.
    pub host: Option<&'a str>,
    /// Port of the main path.
    pub port: u16,
    /// Interface of the main path.
    pub interface: Option<&'a str>,
    /// Weight of the main path (output).
    pub weight: u32,
    /// Further paths.
    pub peers: &'a [RistPeer],
    /// Recovery buffer.
    pub buffer_ms: u32,
    /// Passphrase.
    pub secret: Option<&'a Secret>,
    /// Key length.
    pub aes: RistAes,
    /// Bandwidth ceiling.
    pub bandwidth_kbps: Option<u32>,
    /// CNAME.
    pub cname: Option<&'a str>,
    /// SRP user name.
    pub username: Option<&'a str>,
    /// SRP password.
    pub password: Option<&'a Secret>,
    /// SRP accounts of a listener.
    pub users: &'a [RistUser],
    /// SRP wire format of librist before 0.2.16.
    pub srp_compat: bool,
}

impl RistInput {
    /// The transport settings.
    #[must_use]
    pub fn link(&self) -> RistLink<'_> {
        RistLink {
            profile: self.profile,
            mode: self.mode,
            host: self.host.as_deref(),
            port: self.port,
            interface: self.interface.as_deref(),
            weight: 0,
            peers: &self.peers,
            buffer_ms: self.buffer_ms,
            secret: self.secret.as_ref(),
            aes: self.aes,
            bandwidth_kbps: self.bandwidth_kbps,
            cname: self.cname.as_deref(),
            username: self.username.as_deref(),
            password: self.password.as_ref(),
            users: &self.users,
            srp_compat: self.srp_compat,
        }
    }
}

impl RistOutput {
    /// The transport settings.
    #[must_use]
    pub fn link(&self) -> RistLink<'_> {
        RistLink {
            profile: self.profile,
            mode: self.mode,
            host: self.host.as_deref(),
            port: self.port,
            interface: self.interface.as_deref(),
            weight: self.weight,
            peers: &self.peers,
            buffer_ms: self.buffer_ms,
            secret: self.secret.as_ref(),
            aes: self.aes,
            bandwidth_kbps: self.bandwidth_kbps,
            cname: self.cname.as_deref(),
            username: self.username.as_deref(),
            password: self.password.as_ref(),
            users: &self.users,
            srp_compat: self.srp_compat,
        }
    }

    /// Whether the output sends to a destination of its own (some path is a caller).
    #[must_use]
    pub fn is_push(&self) -> bool {
        self.link().paths().any(|p| p.mode == RistMode::Caller)
    }
}

/// One path of a [`RistLink`], with the defaults of the main path applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RistPath<'a> {
    /// Caller or listener.
    pub mode: RistMode,
    /// Host or address.
    pub host: Option<&'a str>,
    /// Port.
    pub port: u16,
    /// Interface.
    pub interface: Option<&'a str>,
    /// Weight (output).
    pub weight: u32,
}

impl<'a> RistLink<'a> {
    /// The main path followed by the further ones.
    pub fn paths(&self) -> impl Iterator<Item = RistPath<'a>> + '_ {
        let main = RistPath {
            mode: self.mode,
            host: self.host,
            port: self.port,
            interface: self.interface,
            weight: self.weight,
        };
        std::iter::once(main).chain(self.peers.iter().map(|p| RistPath {
            mode: p.mode.unwrap_or(self.mode),
            host: p.host.as_deref(),
            port: p.port,
            interface: p.interface.as_deref(),
            weight: p.weight,
        }))
    }

    /// Checks what can be checked without resolving anything; the messages name the field.
    pub fn check(&self) -> Result<(), String> {
        let paths: Vec<RistPath<'_>> = self.paths().collect();
        if paths.len() > RIST_MAX_PEERS {
            return Err(format!(
                "`peers`: at most {} further paths",
                RIST_MAX_PEERS - 1
            ));
        }
        for (k, p) in paths.iter().enumerate() {
            let at = if k == 0 {
                String::new()
            } else {
                format!("`peers[{}]`: ", k - 1)
            };
            if p.port == 0 {
                return Err(format!("{at}`port` must be set"));
            }
            if self.profile == RistProfile::Simple && p.port % 2 != 0 {
                return Err(format!(
                    "{at}the simple profile needs an even `port` (RTCP uses the next one)"
                ));
            }
            let host = p.host.map(str::trim).filter(|h| !h.is_empty());
            if p.mode == RistMode::Caller && host.is_none() {
                return Err(format!("{at}a caller needs `host`"));
            }
            if let Some(h) = host
                && !plain(h)
            {
                return Err(format!("{at}`host` must not contain `&`, `?` or spaces"));
            }
            if let Some(i) = p.interface
                && (i.trim().is_empty() || !plain(i))
            {
                return Err(format!("{at}`interface` is not valid"));
            }
        }
        for (a, pa) in paths.iter().enumerate() {
            for pb in &paths[a + 1..] {
                if pa.mode == RistMode::Listener
                    && pb.mode == RistMode::Listener
                    && pa.port == pb.port
                    && pa.host == pb.host
                {
                    return Err(format!("two listening paths use port {}", pa.port));
                }
            }
        }
        let (lo, hi) = RIST_BUFFER_RANGE_MS;
        if !(lo..=hi).contains(&self.buffer_ms) {
            return Err(format!("`buffer_ms` must be {lo} to {hi}"));
        }
        if let Some(secret) = self.secret {
            if self.profile == RistProfile::Simple {
                return Err(
                    "the simple profile has no encryption: use `main` or `advanced` for `secret`"
                        .into(),
                );
            }
            if let Some(literal) = secret.literal() {
                if literal.is_empty() || literal.len() > RIST_MAX_SECRET_LEN {
                    return Err(format!(
                        "`secret` must be 1 to {RIST_MAX_SECRET_LEN} bytes long"
                    ));
                }
                if literal.chars().any(|c| c == '&' || c.is_control()) {
                    return Err("`secret` must not contain `&` or control characters".into());
                }
            }
        }
        self.check_srp(&paths)?;
        if let Some(cname) = self.cname
            && (cname.len() > RIST_MAX_SECRET_LEN || !plain(cname))
        {
            return Err("`cname` must be at most 127 characters without `&`, `?` or spaces".into());
        }
        Ok(())
    }
}

impl RistLink<'_> {
    /// The SRP settings: a profile with authentication, whole credentials, sane lengths.
    fn check_srp(&self, paths: &[RistPath<'_>]) -> Result<(), String> {
        let any = self.username.is_some() || self.password.is_some() || !self.users.is_empty();
        if !any {
            if self.srp_compat {
                return Err(
                    "`srp_compat` needs SRP credentials (`username` and `password`, or `users`)"
                        .into(),
                );
            }
            return Ok(());
        }
        if self.profile == RistProfile::Simple {
            return Err(
                "the simple profile has no authentication: use `main` or `advanced` for SRP".into(),
            );
        }
        if self.username.is_some() != self.password.is_some() {
            return Err("`username` and `password` go together".into());
        }
        if let Some(username) = self.username
            && (username.is_empty()
                || username.len() > RIST_MAX_SRP_LEN
                || username.chars().any(char::is_control))
        {
            return Err(format!(
                "`username` must be 1 to {RIST_MAX_SRP_LEN} bytes without control characters"
            ));
        }
        if let Some(literal) = self.password.and_then(Secret::literal)
            && (literal.is_empty() || literal.len() > RIST_MAX_SRP_LEN || literal.contains('\0'))
        {
            return Err(format!("`password` must be 1 to {RIST_MAX_SRP_LEN} bytes"));
        }
        if self.users.len() > RIST_MAX_USERS {
            return Err(format!("`users`: at most {RIST_MAX_USERS} accounts"));
        }
        if !self.users.is_empty() {
            if self.username.is_some() {
                return Err("use either `users` or `username` with `password`".into());
            }
            if !paths.iter().any(|p| p.mode == RistMode::Listener) {
                return Err("`users` are checked by a listener: this has no listening path".into());
            }
        }
        for (k, u) in self.users.iter().enumerate() {
            if u.username.is_empty()
                || u.username.len() > RIST_MAX_SRP_LEN
                || u.username.chars().any(char::is_control)
            {
                return Err(format!(
                    "`users[{k}].username` must be 1 to {RIST_MAX_SRP_LEN} bytes without control characters"
                ));
            }
            if let Some(literal) = u.password.literal()
                && (literal.is_empty()
                    || literal.len() > RIST_MAX_SRP_LEN
                    || literal.contains('\0'))
            {
                return Err(format!(
                    "`users[{k}].password` must be 1 to {RIST_MAX_SRP_LEN} bytes"
                ));
            }
            if self.users[..k].iter().any(|o| o.username == u.username) {
                return Err(format!(
                    "`users[{k}]`: username `{}` is used twice",
                    u.username
                ));
            }
        }
        Ok(())
    }
}

fn plain(s: &str) -> bool {
    !s.chars()
        .any(|c| c == '&' || c == '?' || c.is_whitespace() || c.is_control())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn input(v: serde_json::Value) -> RistInput {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn defaults_and_round_trip() {
        let i = input(serde_json::json!({ "id": "r", "mode": "listener", "port": 5000 }));
        assert_eq!(i.profile, RistProfile::Main);
        assert_eq!(i.buffer_ms, 1000);
        assert_eq!(i.aes, RistAes::Aes128);
        assert_eq!(
            serde_json::to_value(&i).unwrap(),
            serde_json::json!({ "id": "r", "mode": "listener", "port": 5000 })
        );
        let o: RistOutput = serde_json::from_value(serde_json::json!({
            "id": "o", "mode": "caller", "host": "10.0.0.2", "port": 5000, "aes": "256",
            "secret": "abc", "peers": [{ "host": "10.1.0.2", "port": 5000, "weight": 3 }]
        }))
        .unwrap();
        assert_eq!(o.aes.bits(), 256);
        let paths: Vec<_> = o.link().paths().collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1].mode, RistMode::Caller, "inherits the main mode");
        assert_eq!(paths[1].weight, 3);
        assert!(o.is_push());
    }

    #[test]
    fn checks() {
        let check = |v: serde_json::Value| input(v).link().check();
        assert!(check(serde_json::json!({ "id": "r", "mode": "listener", "port": 5000 })).is_ok());
        assert!(check(serde_json::json!({ "id": "r", "mode": "caller", "port": 5000 })).is_err());
        assert!(
            check(serde_json::json!({ "id": "r", "mode": "listener", "port": 5001, "profile": "simple" }))
                .is_err()
        );
        assert!(
            check(serde_json::json!({ "id": "r", "mode": "listener", "port": 5000, "profile": "simple", "secret": "x" }))
                .is_err()
        );
        assert!(
            check(
                serde_json::json!({ "id": "r", "mode": "listener", "port": 5000, "secret": "a&b" })
            )
            .is_err()
        );
        assert!(
            check(
                serde_json::json!({ "id": "r", "mode": "listener", "port": 5000, "buffer_ms": 10 })
            )
            .is_err()
        );
        assert!(
            check(
                serde_json::json!({ "id": "r", "mode": "listener", "port": 5000,
                "peers": [{ "port": 5000 }] })
            )
            .is_err(),
            "two listeners on one port"
        );
        assert!(
            check(
                serde_json::json!({ "id": "r", "mode": "listener", "port": 5000,
                "peers": [{ "mode": "caller", "port": 6000 }] })
            )
            .unwrap_err()
            .starts_with("`peers[0]`")
        );
        let many: Vec<_> = (0..8)
            .map(|k| serde_json::json!({ "port": 6000 + 2 * k }))
            .collect();
        assert!(
            check(
                serde_json::json!({ "id": "r", "mode": "listener", "port": 5000, "peers": many })
            )
            .is_err()
        );
        // An environment reference is checked when it is resolved, not here.
        assert!(
            check(serde_json::json!({ "id": "r", "mode": "listener", "port": 5000, "secret": "${RIST_KEY}" }))
                .is_ok()
        );
    }
}
