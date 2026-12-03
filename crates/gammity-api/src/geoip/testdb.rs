//! A tiny MaxMind database built by hand for the tests (no real data in the repo): a binary
//! search tree with 24-bit records and a data section of `{ country: { iso_code } }` maps.

use std::net::IpAddr;

/// One network of the test database.
pub(crate) struct Net {
    pub(crate) ip: &'static str,
    pub(crate) prefix: u8,
    pub(crate) country: &'static str,
}

const EMPTY: u32 = u32::MAX;

fn string(out: &mut Vec<u8>, text: &str) {
    assert!(text.len() < 29);
    out.push(0x40 | u8::try_from(text.len()).unwrap());
    out.extend_from_slice(text.as_bytes());
}

/// A map header with `n` entries.
fn map(out: &mut Vec<u8>, n: u8) {
    out.push(0xE0 | n);
}

/// An unsigned integer of type `kind` (5 = u16, 6 = u32, 9 = u64, extended).
fn uint(out: &mut Vec<u8>, kind: u8, value: u64) {
    let bytes: Vec<u8> = value
        .to_be_bytes()
        .into_iter()
        .skip_while(|b| *b == 0)
        .collect();
    let len = u8::try_from(bytes.len()).unwrap();
    if kind <= 7 {
        out.push((kind << 5) | len);
    } else {
        out.push(len);
        out.push(kind - 7);
    }
    out.extend_from_slice(&bytes);
}

fn bits(ip: IpAddr, prefix: u8, v6_tree: bool) -> Vec<bool> {
    let mut bits = Vec::new();
    match ip {
        IpAddr::V4(v4) => {
            if v6_tree {
                bits.extend([false; 96]);
            }
            for byte in v4.octets() {
                for i in (0..8).rev() {
                    bits.push(byte >> i & 1 == 1);
                }
            }
            let keep = usize::from(prefix) + if v6_tree { 96 } else { 0 };
            bits.truncate(keep);
        }
        IpAddr::V6(v6) => {
            for byte in v6.octets() {
                for i in (0..8).rev() {
                    bits.push(byte >> i & 1 == 1);
                }
            }
            bits.truncate(usize::from(prefix));
        }
    }
    bits
}

/// The bytes of a database with the given networks. `ip_version` is 4 or 6; a version 6
/// database holds IPv4 networks under `::/96`.
pub(crate) fn build(nets: &[Net], ip_version: u16, build_epoch: u64) -> Vec<u8> {
    build_typed(nets, ip_version, build_epoch, "Test-Country")
}

/// Like [`build`] with a database type of your choice.
pub(crate) fn build_typed(
    nets: &[Net],
    ip_version: u16,
    build_epoch: u64,
    database_type: &str,
) -> Vec<u8> {
    // Data section: one map per distinct country.
    let mut data = Vec::new();
    let mut offsets: Vec<(&str, usize)> = Vec::new();
    for n in nets {
        if offsets.iter().any(|(c, _)| *c == n.country) {
            continue;
        }
        offsets.push((n.country, data.len()));
        map(&mut data, 1);
        string(&mut data, "country");
        map(&mut data, 1);
        string(&mut data, "iso_code");
        string(&mut data, n.country);
    }
    // Search tree. Records are either EMPTY, a node index (as a child) or a data index
    // tagged with the high bit.
    const DATA: u32 = 1 << 31;
    let mut nodes: Vec<[u32; 2]> = vec![[EMPTY, EMPTY]];
    for n in nets {
        let ip: IpAddr = n.ip.parse().unwrap();
        let path = bits(ip, n.prefix, ip_version == 6);
        let offset = offsets.iter().find(|(c, _)| *c == n.country).unwrap().1;
        let mut node = 0usize;
        for (depth, bit) in path.iter().enumerate() {
            let side = usize::from(*bit);
            if depth + 1 == path.len() {
                nodes[node][side] = DATA | u32::try_from(offset).unwrap();
            } else {
                if nodes[node][side] == EMPTY || nodes[node][side] & DATA != 0 {
                    nodes.push([EMPTY, EMPTY]);
                    nodes[node][side] = u32::try_from(nodes.len() - 1).unwrap();
                }
                node = nodes[node][side] as usize;
            }
        }
    }
    let node_count = u32::try_from(nodes.len()).unwrap();
    let resolve = |r: u32| -> u32 {
        if r == EMPTY {
            node_count
        } else if r & DATA != 0 {
            node_count + 16 + (r & !DATA)
        } else {
            r
        }
    };
    let mut out = Vec::new();
    for [l, r] in &nodes {
        for rec in [resolve(*l), resolve(*r)] {
            out.extend_from_slice(&rec.to_be_bytes()[1..]);
        }
    }
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&data);
    out.extend_from_slice(b"\xAB\xCD\xEFMaxMind.com");
    // Metadata.
    map(&mut out, 9);
    string(&mut out, "binary_format_major_version");
    uint(&mut out, 5, 2);
    string(&mut out, "binary_format_minor_version");
    uint(&mut out, 5, 0);
    string(&mut out, "build_epoch");
    uint(&mut out, 9, build_epoch);
    string(&mut out, "database_type");
    string(&mut out, database_type);
    string(&mut out, "description");
    map(&mut out, 0);
    string(&mut out, "ip_version");
    uint(&mut out, 5, u64::from(ip_version));
    string(&mut out, "languages");
    // An empty array: extended type 11 (array), size 0.
    out.push(0x00);
    out.push(11 - 7);
    string(&mut out, "node_count");
    uint(&mut out, 6, u64::from(node_count));
    string(&mut out, "record_size");
    uint(&mut out, 5, 24);
    out
}

/// The networks the tests use: documentation ranges, never real ones.
pub(crate) fn nets_a() -> Vec<Net> {
    vec![
        Net {
            ip: "203.0.113.0",
            prefix: 24,
            country: "NL",
        },
        Net {
            ip: "198.51.100.0",
            prefix: 24,
            country: "BE",
        },
        Net {
            ip: "2001:db8::",
            prefix: 32,
            country: "DE",
        },
    ]
}
