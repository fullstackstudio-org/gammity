//! Read-only helpers of the settings forms (task 18.5, B1): the ECM view of a stream, the next
//! free multicast group, and the network interfaces of the machine. None of them changes state.
//!
//! - `GET /streams/{id}/ecm`: the descrambling of every input that descrambles (counters, the
//!   softcam in charge, the last ECM answer), the softcams these inputs name with their ECM
//!   numbers, and the latest descrambling events of the stream. Control words, ECM content
//!   and credentials never appear.
//! - `GET /suggest/multicast?range=239.255.0.0/24&port=1234&check=239.255.0.9:1234`: the first
//!   free group in the range (a group is free when no UDP input or output of the config uses
//!   it, on any port), a list of free ones, who uses the groups in the range, and, with
//!   `check`, who has that group:port.
//! - `GET /system/interfaces`: the network interfaces and their addresses, for the pickers of
//!   `interface` settings.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{Config, Input, Output};
use serde::Deserialize;

use crate::ApiState;
use crate::dto::{
    MulticastClash, MulticastFree, MulticastSuggestion, NetInterfaceInfo, NetInterfaces, StreamEcm,
    StreamEcmInput,
};
use crate::router::{fail, ok, stream_not_found};

/// Descrambling events returned by `GET /streams/{id}/ecm`.
const ECM_EVENTS: usize = 50;

/// `GET /streams/{id}/ecm`.
pub(crate) async fn ecm(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(status) = api.hub().stream_status(&id) else {
        return stream_not_found(&id);
    };
    // The status of a stream that is transcoded inline lists the inputs of its source part;
    // the softcam users and descrambling events are those of that part.
    let ecm_id =
        crate::inline_facade::Facade::of(&api).facet(&id, crate::inline_facade::Facet::Ecm);
    let inputs: Vec<StreamEcmInput> = status
        .inputs
        .iter()
        .filter_map(|i| {
            i.descramble.clone().map(|descramble| StreamEcmInput {
                input: i.id.clone(),
                descramble,
            })
        })
        .collect();
    let (softcams, events) = match api.cas() {
        Some(cas) => (
            cas.softcams()
                .into_iter()
                .filter(|s| s.users.iter().any(|u| u.stream == ecm_id))
                .collect(),
            cas.recent_events(&ecm_id, ECM_EVENTS),
        ),
        None => (Vec::new(), Vec::new()),
    };
    ok(
        &api,
        &StreamEcm {
            stream: id,
            inputs,
            softcams,
            events,
        },
    )
}

// ---- multicast --------------------------------------------------------------------------

/// Query of `GET /suggest/multicast`.
#[derive(Debug, Deserialize)]
pub(crate) struct MulticastQuery {
    /// An IPv4 network (`239.255.0.0/24`) or one address; at most a /16. Default
    /// `239.255.0.0/16`.
    range: Option<String>,
    /// The port the suggestion is for. Default 1234.
    port: Option<u16>,
    /// `address` or `address:port`: report who uses it.
    check: Option<String>,
}

/// Most groups listed in `used`.
const USED_MAX: usize = 500;
/// Most groups listed in `free`.
const FREE_MAX: usize = 10;

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// `a.b.c.d/len` or `a.b.c.d` as the first and last address of the network.
fn parse_range(text: &str) -> Result<(u32, u32), String> {
    let (addr, len) = match text.split_once('/') {
        Some((a, l)) => (
            a,
            l.parse::<u32>().map_err(|_| "the prefix is not a number")?,
        ),
        None => (text, 32),
    };
    let addr: Ipv4Addr = addr
        .trim()
        .parse()
        .map_err(|_| "the range is not an IPv4 network like 239.255.0.0/24".to_owned())?;
    if !addr.is_multicast() {
        return Err("the range is not in the multicast space 224.0.0.0/4".to_owned());
    }
    if !(16..=32).contains(&len) {
        return Err("the prefix is 16 to 32 (at most 65536 groups)".to_owned());
    }
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    let first = u32::from(addr) & mask;
    let last = first | !mask;
    if !Ipv4Addr::from(first).is_multicast() || !Ipv4Addr::from(last).is_multicast() {
        return Err("the range leaves the multicast space 224.0.0.0/4".to_owned());
    }
    Ok((first, last))
}

/// A multicast group:port that the config uses.
struct Use {
    group: Ipv4Addr,
    port: u16,
    role: &'static str,
    owner: String,
    entry: String,
}

/// Every UDP input and output of the config that has an IPv4 multicast group.
fn uses(config: &Config) -> Vec<Use> {
    let mut found = Vec::new();
    let mut output = |owner: &str, o: &Output| {
        if let Output::Udp(u) = o
            && let IpAddr::V4(group) = u.address
            && group.is_multicast()
        {
            found.push(Use {
                group,
                port: u.port,
                role: "output",
                owner: owner.to_owned(),
                entry: u.id.clone(),
            });
        }
    };
    for stream in &config.streams {
        for o in &stream.outputs {
            output(&stream.id, o);
        }
    }
    for mux in &config.multiplexes {
        for o in &mux.outputs {
            output(&mux.id, o);
        }
    }
    for stream in &config.streams {
        for input in &stream.inputs {
            if let Input::Udp(u) = input
                && let IpAddr::V4(group) = u.address
                && group.is_multicast()
            {
                found.push(Use {
                    group,
                    port: u.port,
                    role: "input",
                    owner: stream.id.clone(),
                    entry: u.id.clone(),
                });
            }
        }
    }
    found
}

fn clash(u: &Use) -> MulticastClash {
    MulticastClash {
        address: u.group.to_string(),
        port: u.port,
        role: u.role.to_owned(),
        stream: u.owner.clone(),
        entry: u.entry.clone(),
    }
}

/// Reserved link-local multicast: `224.0.0.0/23` (local network control and internetwork
/// control blocks) is never suggested.
fn reserved(group: Ipv4Addr) -> bool {
    let o = group.octets();
    o[0] == 224 && o[1] == 0 && o[2] <= 1
}

/// `GET /suggest/multicast`.
pub(crate) async fn suggest_multicast(
    State(api): State<ApiState>,
    Query(query): Query<MulticastQuery>,
) -> Response {
    let range_text = query
        .range
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("239.255.0.0/16")
        .to_owned();
    let (first, last) = match parse_range(&range_text) {
        Ok(r) => r,
        Err(message) => return bad(&message),
    };
    let port = query.port.unwrap_or(1234);
    if port == 0 {
        return bad("the port is 1 to 65535");
    }
    let config = api.config().effective();
    let all = uses(&config);
    let mut by_group: BTreeMap<u32, Vec<&Use>> = BTreeMap::new();
    for u in &all {
        by_group.entry(u32::from(u.group)).or_default().push(u);
    }
    let free: Vec<MulticastFree> = (first..=last)
        .map(Ipv4Addr::from)
        .filter(|g| !reserved(*g) && !by_group.contains_key(&u32::from(*g)))
        .take(FREE_MAX)
        .map(|g| MulticastFree {
            address: g.to_string(),
            port,
        })
        .collect();
    let used: Vec<MulticastClash> = by_group
        .range(first..=last)
        .flat_map(|(_, list)| list.iter().map(|u| clash(u)))
        .take(USED_MAX)
        .collect();
    let mut clashes = Vec::new();
    if let Some(check) = query
        .check
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        let (address, check_port) = match check.split_once(':') {
            Some((a, p)) => match p.parse::<u16>() {
                Ok(p) => (a, Some(p)),
                Err(_) => return bad("`check` is `address` or `address:port`"),
            },
            None => (check, None),
        };
        let Ok(group) = address.parse::<Ipv4Addr>() else {
            return bad("`check` is `address` or `address:port`");
        };
        let wanted = check_port.unwrap_or(port);
        clashes = all
            .iter()
            .filter(|u| u.group == group && u.port == wanted)
            .map(clash)
            .collect();
    }
    ok(
        &api,
        &MulticastSuggestion {
            range: range_text,
            port,
            next: free.first().cloned(),
            free,
            used,
            clashes,
        },
    )
}

// ---- interfaces -------------------------------------------------------------------------

/// `GET /system/interfaces`.
pub(crate) async fn interfaces(State(api): State<ApiState>) -> Response {
    match gammity_input::list_interfaces() {
        Ok(list) => ok(
            &api,
            &NetInterfaces {
                interfaces: list
                    .into_iter()
                    .map(|i| NetInterfaceInfo {
                        name: i.name,
                        up: i.up,
                        loopback: i.loopback,
                        multicast: i.multicast,
                        ipv4: i.ipv4.iter().map(ToString::to_string).collect(),
                        ipv6: i.ipv6.iter().map(ToString::to_string).collect(),
                    })
                    .collect(),
            },
        ),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "interfaces_unavailable",
            &format!("cannot list the network interfaces: {e}"),
            &[],
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_a_multicast_network() {
        assert_eq!(
            parse_range("239.255.0.0/30").unwrap(),
            (
                u32::from(Ipv4Addr::new(239, 255, 0, 0)),
                u32::from(Ipv4Addr::new(239, 255, 0, 3))
            )
        );
        assert_eq!(
            parse_range("239.1.2.3").unwrap().0,
            parse_range("239.1.2.3").unwrap().1
        );
        assert!(parse_range("10.0.0.0/24").is_err());
        assert!(parse_range("239.0.0.0/8").is_err());
        assert!(parse_range("239.0.0.0/x").is_err());
        assert!(parse_range("nonsense").is_err());
    }

    #[test]
    fn the_local_control_blocks_are_reserved() {
        assert!(reserved(Ipv4Addr::new(224, 0, 0, 5)));
        assert!(reserved(Ipv4Addr::new(224, 0, 1, 1)));
        assert!(!reserved(Ipv4Addr::new(224, 0, 2, 1)));
        assert!(!reserved(Ipv4Addr::new(239, 255, 0, 1)));
    }
}
