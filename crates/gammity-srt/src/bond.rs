//! SRT bonding: one connection over several network paths (libsrt socket groups).
//!
//! - Caller ([`connect_bonded`]): a group of the chosen [`BondMode`] connects one link per
//!   path. The connection is ready as soon as one link is up; the others keep connecting in
//!   the background, and a link that fails or breaks is connected again (by the SRT thread,
//!   once a second per link) for as long as the connection lives. The connection only ends
//!   when every link is down.
//! - Listener ([`crate::SrtServer::bind_bonded`]): one listening socket per path with
//!   `SRTO_GROUPCONNECT`; the links of a caller's group may arrive on any of them and are
//!   handed out once, as one connection.
//! - `broadcast`: every packet goes over every link and the receiver keeps the first copy, so
//!   a path can fail without a gap (bandwidth times the number of paths). `backup`: one link
//!   carries the stream (the highest `weight`), the others stand by and take over when it
//!   becomes unstable.
//!
//! Every link carries the options of the connection (latency, passphrase, stream id, packet
//! filter, bandwidth). The peer must support bonding: libsrt 1.5 built with bonding, such as
//! gammity or `srt-live-transmit` from a build with `ENABLE_BONDING`.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::SrtBonding;
use gammity_srt_sys as ffi;

use crate::rt::{self, GroupTarget};
use crate::{SrtConnection, SrtError, SrtLinkStats, SrtOptions, connect_error, resolve};

/// How a bonded connection uses its paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BondMode {
    /// Every packet over every path.
    Broadcast,
    /// One path at a time, the others stand by.
    Backup,
}

impl BondMode {
    pub(crate) fn group_type(self) -> i32 {
        match self {
            Self::Broadcast => ffi::SRT_GTYPE_BROADCAST,
            Self::Backup => ffi::SRT_GTYPE_BACKUP,
        }
    }

    /// The name used in the config and the API (`broadcast`, `backup`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Broadcast => "broadcast",
            Self::Backup => "backup",
        }
    }
}

impl From<SrtBonding> for BondMode {
    fn from(b: SrtBonding) -> Self {
        match b {
            SrtBonding::Broadcast => Self::Broadcast,
            SrtBonding::Backup => Self::Backup,
        }
    }
}

/// One path of a bonded connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BondPath {
    /// Caller: the remote host (name or address). Listener: unused (see `local_ips`).
    pub host: Option<String>,
    /// Caller: the remote port. Listener: the local port.
    pub port: u16,
    /// Caller: the source address of the link (the first one counts; empty for the default
    /// route). Listener: the addresses to listen on (empty for all IPv4 addresses).
    pub local_ips: Vec<IpAddr>,
    /// Scope id (interface index) of the link-local IPv6 addresses in `local_ips`; 0: none.
    pub local_scope: u32,
    /// `backup`, caller side: priority of the path (higher is preferred).
    pub weight: u16,
}

impl BondPath {
    /// `host:port` with brackets around an IPv6 address.
    fn remote(&self) -> Option<String> {
        let host = self
            .host
            .as_deref()?
            .trim_start_matches('[')
            .trim_end_matches(']');
        Some(if host.contains(':') {
            format!("[{host}]:{}", self.port)
        } else {
            format!("{host}:{}", self.port)
        })
    }
}

/// The state of one link of a bonded connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathState {
    /// The link is still connecting.
    Connecting,
    /// The link carries data.
    Active,
    /// The link is connected and stands by (`backup`), or has carried nothing yet.
    Standby,
    /// The link broke; it is about to be removed (and connected again by a caller).
    Broken,
}

impl PathState {
    pub(crate) fn from_member(memberstate: i32, sockstate: i32) -> Self {
        match memberstate {
            ffi::SRT_GST_RUNNING => Self::Active,
            ffi::SRT_GST_BROKEN => Self::Broken,
            ffi::SRT_GST_IDLE => Self::Standby,
            _ if sockstate == ffi::SRTS_CONNECTED => Self::Standby,
            _ => Self::Connecting,
        }
    }

    /// The name used in the API (`connecting`, `active`, `standby`, `broken`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Active => "active",
            Self::Standby => "standby",
            Self::Broken => "broken",
        }
    }
}

/// One link of a bonded connection, as [`SrtConnection::paths`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtPathStats {
    /// Index of the configured path the link belongs to (`None` when it cannot be told).
    pub path: Option<usize>,
    /// Address of the peer of this link.
    pub peer: Option<SocketAddr>,
    /// Local address of this link.
    pub local: Option<SocketAddr>,
    /// State of the link.
    pub state: PathState,
    /// Weight of the link (`backup`; 0 when not set).
    pub weight: u16,
    /// Statistics of the link since it connected.
    pub link: SrtLinkStats,
}

/// What a bonded connection knows about its paths.
#[derive(Debug, Clone)]
pub(crate) struct BondInfo {
    pub mode: BondMode,
    pub paths: PathMap,
}

/// How links are matched to configured paths.
#[derive(Debug, Clone)]
pub(crate) enum PathMap {
    /// A caller: the link's token is the path index (of this many paths).
    Caller(usize),
    /// A listener: the link arrived on a listening address of a path.
    Listener(Arc<Vec<(SocketAddr, usize)>>),
}

impl PathMap {
    /// The path of a link with `token` and local address `local`.
    pub(crate) fn index_of(&self, token: Option<usize>, local: SocketAddr) -> Option<usize> {
        match self {
            Self::Caller(n) => token.filter(|t| t < n),
            Self::Listener(bound) => {
                // An exact address first, then a wildcard listener on the same port.
                bound
                    .iter()
                    .find(|(a, _)| *a == local)
                    .or_else(|| {
                        bound
                            .iter()
                            .find(|(a, _)| a.port() == local.port() && a.ip().is_unspecified())
                    })
                    .map(|(_, i)| *i)
            }
        }
    }
}

/// The link of each of `n` configured paths in `links` (from [`SrtConnection::paths`]):
/// `None` for a path without a link. When a path has several links (a lost one not yet
/// removed next to its replacement) the liveliest counts.
#[must_use]
pub fn links_by_path(links: Vec<SrtPathStats>, n: usize) -> Vec<Option<SrtPathStats>> {
    let rank = |s: PathState| match s {
        PathState::Active => 3,
        PathState::Standby => 2,
        PathState::Connecting => 1,
        PathState::Broken => 0,
    };
    let mut out: Vec<Option<SrtPathStats>> = vec![None; n];
    for link in links {
        let Some(slot) = link.path.and_then(|i| out.get_mut(i)) else {
            continue;
        };
        if slot
            .as_ref()
            .is_none_or(|old| rank(link.state) > rank(old.state))
        {
            *slot = Some(link);
        }
    }
    out
}

/// Connects as caller over every path of `paths`, bonded in `mode`. Ready as soon as one link
/// is up; see the module documentation.
pub async fn connect_bonded(
    mode: BondMode,
    paths: &[BondPath],
    opts: &SrtOptions,
) -> Result<SrtConnection, SrtError> {
    opts.validate()?;
    if paths.is_empty() {
        return Err(SrtError::Invalid("bonding needs at least one path".into()));
    }
    let mut targets = Vec::with_capacity(paths.len());
    for (i, p) in paths.iter().enumerate() {
        let remote = p
            .remote()
            .ok_or_else(|| SrtError::Invalid(format!("path {} has no host", i + 1)))?;
        let local_ip = p.local_ips.first().copied();
        let target = resolve(&remote, local_ip, opts.connect_timeout).await?;
        targets.push(GroupTarget {
            local: local_ip.map(|ip| SocketAddr::new(ip, 0)),
            remote: target,
            weight: p.weight,
            token: i32::try_from(i).unwrap_or(i32::MAX),
        });
    }
    let first = targets.first().map(|t| t.remote);
    let group = opts.group(mode)?;
    // libsrt enforces the connect timeout itself; the outer limit is a safety net.
    let limit = opts.connect_timeout + Duration::from_secs(1);
    let retry = Duration::from_secs(1);
    let conn = rt::connect_group(group, targets, limit, retry)
        .await
        .map_err(|e| match connect_error(e) {
            // A peer without bonding answers, but not as a group: libsrt gives up without a
            // reason (it logs "the listener did not respond with group ID").
            SrtError::Rejected(crate::RejectKind::Other(_)) => {
                SrtError::Rejected(crate::RejectKind::Other(
                    "handshake failed on every path (does the peer support SRT bonding?)".into(),
                ))
            }
            other => other,
        })?;
    let bond = BondInfo {
        mode,
        paths: PathMap::Caller(paths.len()),
    };
    let mut c = SrtConnection::new(conn, first, opts.streamid.clone())
        .with_stats_out(opts.stats_out())
        .with_bond(Some(bond));
    // The peer of the first link that is up is the more useful address to show.
    if let Some(peer) = c
        .paths()
        .iter()
        .find(|p| p.state != PathState::Connecting)
        .and_then(|p| p.peer)
    {
        c.peer = Some(peer);
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap_or_else(|_| unreachable!())
    }

    #[test]
    fn links_are_matched_to_paths() {
        let caller = PathMap::Caller(2);
        assert_eq!(caller.index_of(Some(1), addr("10.0.0.1:5000")), Some(1));
        assert_eq!(caller.index_of(Some(2), addr("10.0.0.1:5000")), None);
        assert_eq!(caller.index_of(None, addr("10.0.0.1:5000")), None);

        let listener = PathMap::Listener(Arc::new(vec![
            (addr("0.0.0.0:9000"), 0),
            (addr("10.0.0.2:9001"), 1),
            (addr("10.0.0.3:9001"), 2),
        ]));
        assert_eq!(listener.index_of(None, addr("10.0.0.9:9000")), Some(0));
        assert_eq!(listener.index_of(None, addr("10.0.0.3:9001")), Some(2));
        assert_eq!(listener.index_of(None, addr("10.0.0.9:9001")), None);
    }

    #[test]
    fn the_liveliest_link_of_a_path_counts() {
        let link = |path: Option<usize>, state| SrtPathStats {
            path,
            peer: None,
            local: None,
            state,
            weight: 0,
            link: SrtLinkStats::default(),
        };
        let table = links_by_path(
            vec![
                link(Some(1), PathState::Broken),
                link(Some(1), PathState::Active),
                link(None, PathState::Active),
                link(Some(5), PathState::Active),
            ],
            3,
        );
        assert_eq!(table.len(), 3);
        assert!(table[0].is_none());
        assert_eq!(table[1].as_ref().map(|l| l.state), Some(PathState::Active));
        assert!(table[2].is_none());
    }

    #[test]
    fn member_states_map_to_path_states() {
        assert_eq!(
            PathState::from_member(ffi::SRT_GST_RUNNING, ffi::SRTS_CONNECTED),
            PathState::Active
        );
        assert_eq!(
            PathState::from_member(ffi::SRT_GST_IDLE, ffi::SRTS_CONNECTED),
            PathState::Standby
        );
        assert_eq!(
            PathState::from_member(ffi::SRT_GST_PENDING, ffi::SRTS_CONNECTING),
            PathState::Connecting
        );
        assert_eq!(
            PathState::from_member(ffi::SRT_GST_BROKEN, ffi::SRTS_BROKEN),
            PathState::Broken
        );
    }

    #[test]
    fn remote_addresses_bracket_ipv6() {
        let p = |h: &str| BondPath {
            host: Some(h.into()),
            port: 9000,
            local_ips: Vec::new(),
            local_scope: 0,
            weight: 0,
        };
        assert_eq!(p("a.example").remote().as_deref(), Some("a.example:9000"));
        assert_eq!(p("[::1]").remote().as_deref(), Some("[::1]:9000"));
        assert_eq!(p("::1").remote().as_deref(), Some("[::1]:9000"));
    }
}
