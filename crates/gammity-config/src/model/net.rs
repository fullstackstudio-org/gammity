//! Small network value types: CIDR ranges and the `rtp` tri-state.

use std::{borrow::Cow, fmt, net::IpAddr, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// An IP network in CIDR notation (`10.0.0.0/8`, `2001:db8::/32`). A bare address means a
/// single host (`/32` or `/128`) and is written back without a prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Build a CIDR; `None` when the prefix is longer than the address family allows.
    #[must_use]
    pub fn new(addr: IpAddr, prefix: u8) -> Option<Self> {
        (prefix <= max_prefix(addr)).then_some(Self { addr, prefix })
    }

    /// The address as written (host bits are not cleared).
    #[must_use]
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length in bits.
    #[must_use]
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether `ip` lies inside this network. Different address families never match.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                prefix_matches(u32::from(net).into(), u32::from(ip).into(), self.prefix, 32)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                prefix_matches(u128::from(net), u128::from(ip), self.prefix, 128)
            }
            _ => false,
        }
    }
}

fn max_prefix(addr: IpAddr) -> u8 {
    if addr.is_ipv4() { 32 } else { 128 }
}

fn prefix_matches(net: u128, ip: u128, prefix: u8, bits: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let shift = u32::from(bits - prefix);
    (net >> shift) == (ip >> shift)
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (addr_text, prefix_text) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr_text
            .parse()
            .map_err(|_| format!("invalid IP address in {s:?}"))?;
        let prefix = match prefix_text {
            Some(p) => p
                .parse::<u8>()
                .map_err(|_| format!("invalid prefix length in {s:?}"))?,
            None => max_prefix(addr),
        };
        Self::new(addr, prefix).ok_or_else(|| format!("prefix length too large in {s:?}"))
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prefix == max_prefix(self.addr) {
            write!(f, "{}", self.addr)
        } else {
            write!(f, "{}/{}", self.addr, self.prefix)
        }
    }
}

impl Serialize for Cidr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Cidr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for Cidr {
    fn schema_name() -> Cow<'static, str> {
        "Cidr".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "An IP network in CIDR notation, for example `10.0.0.0/8`. A bare address means a single host.",
            "examples": ["10.0.0.0/8", "2001:db8::/32", "192.168.1.10"]
        })
    }
}

/// One entry of an IP allow list: a single address (`192.0.2.7`), a network in CIDR notation
/// (`10.0.0.0/24`, `2001:db8::/32`) or an inclusive range (`10.0.0.5-10.0.0.20`,
/// `2001:db8::1-2001:db8::ff`). Both ends of a range are of the same family and the start is
/// not above the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpRule {
    /// A single address or a network.
    Net(Cidr),
    /// An inclusive range of addresses.
    Range(IpAddr, IpAddr),
}

impl IpRule {
    /// Whether `ip` is matched by this entry. Different address families never match.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match self {
            Self::Net(net) => net.contains(ip),
            Self::Range(IpAddr::V4(a), IpAddr::V4(b)) => {
                matches!(ip, IpAddr::V4(ip) if *a <= ip && ip <= *b)
            }
            Self::Range(IpAddr::V6(a), IpAddr::V6(b)) => {
                matches!(ip, IpAddr::V6(ip) if *a <= ip && ip <= *b)
            }
            Self::Range(..) => false,
        }
    }
}

impl From<Cidr> for IpRule {
    fn from(net: Cidr) -> Self {
        Self::Net(net)
    }
}

impl FromStr for IpRule {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let Some((a, b)) = s.split_once('-') else {
            return s.parse::<Cidr>().map(Self::Net);
        };
        // An IPv4-mapped IPv6 address (`::ffff:10.0.0.1`) is the IPv4 address it wraps: clients
        // are matched in that form too, so both ends are brought to it.
        let start: IpAddr = a
            .trim()
            .parse::<IpAddr>()
            .map_err(|_| format!("invalid start address in the range {s:?}"))?
            .to_canonical();
        let end: IpAddr = b
            .trim()
            .parse::<IpAddr>()
            .map_err(|_| format!("invalid end address in the range {s:?}"))?
            .to_canonical();
        if start.is_ipv4() != end.is_ipv4() {
            return Err(format!("the range {s:?} mixes an IPv4 and an IPv6 address"));
        }
        if start > end {
            return Err(format!("the range {s:?} starts after it ends"));
        }
        Ok(Self::Range(start, end))
    }
}

impl fmt::Display for IpRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Net(net) => write!(f, "{net}"),
            Self::Range(a, b) => write!(f, "{a}-{b}"),
        }
    }
}

impl Serialize for IpRule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for IpRule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for IpRule {
    fn schema_name() -> Cow<'static, str> {
        "IpRule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "An IP allow-list entry: a single address, a network in CIDR notation or an inclusive range `start-end` (same address family).",
            "examples": ["192.168.1.10", "10.0.0.0/24", "2001:db8::/32", "10.0.0.5-10.0.0.20", "2001:db8::1-2001:db8::ff"]
        })
    }
}

/// RTP encapsulation of a UDP input: `"auto"` (detect), `true` or `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtpMode {
    /// Detect RTP from the first packets.
    #[default]
    Auto,
    /// Always expect RTP.
    On,
    /// Never expect RTP (plain TS over UDP).
    Off,
}

impl Serialize for RtpMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::On => serializer.serialize_bool(true),
            Self::Off => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for RtpMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = RtpMode;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"auto\", true or false")
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> Result<RtpMode, E> {
                Ok(if v { RtpMode::On } else { RtpMode::Off })
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<RtpMode, E> {
                match v {
                    "auto" => Ok(RtpMode::Auto),
                    _ => Err(E::invalid_value(de::Unexpected::Str(v), &self)),
                }
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl JsonSchema for RtpMode {
    fn schema_name() -> Cow<'static, str> {
        "RtpMode".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "`\"auto\"` detects RTP, `true` always expects RTP, `false` never.",
            "anyOf": [
                { "type": "string", "const": "auto" },
                { "type": "boolean" }
            ],
            "default": "auto"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_roundtrip_and_contains() {
        let net: Cidr = "10.0.0.0/8".parse().unwrap();
        assert_eq!(net.to_string(), "10.0.0.0/8");
        assert!(net.contains("10.200.1.1".parse().unwrap()));
        assert!(!net.contains("11.0.0.1".parse().unwrap()));
        assert!(!net.contains("::1".parse().unwrap()));
        let host: Cidr = "192.168.1.5".parse().unwrap();
        assert_eq!(host.to_string(), "192.168.1.5");
        assert!(host.contains("192.168.1.5".parse().unwrap()));
        assert!(!host.contains("192.168.1.6".parse().unwrap()));
        let all: Cidr = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
        let v6: Cidr = "2001:db8::/32".parse().unwrap();
        assert!(v6.contains("2001:db8:1::1".parse().unwrap()));
    }

    #[test]
    fn cidr_rejects_garbage() {
        assert!("10.0.0.0/33".parse::<Cidr>().is_err());
        assert!("nope".parse::<Cidr>().is_err());
        assert!("10.0.0.0/x".parse::<Cidr>().is_err());
    }

    #[test]
    fn ip_rules_take_addresses_networks_and_ranges() {
        let host: IpRule = "192.0.2.7".parse().unwrap();
        assert!(host.contains("192.0.2.7".parse().unwrap()));
        assert!(!host.contains("192.0.2.8".parse().unwrap()));
        let net: IpRule = "10.0.0.0/24".parse().unwrap();
        assert!(net.contains("10.0.0.200".parse().unwrap()));
        assert!(!net.contains("10.0.1.1".parse().unwrap()));
        let range: IpRule = "10.0.0.5-10.0.0.20".parse().unwrap();
        for (ip, inside) in [
            ("10.0.0.4", false),
            ("10.0.0.5", true),
            ("10.0.0.20", true),
            ("10.0.0.21", false),
        ] {
            assert_eq!(range.contains(ip.parse().unwrap()), inside, "{ip}");
        }
        assert!(!range.contains("::1".parse().unwrap()));
        assert_eq!(range.to_string(), "10.0.0.5-10.0.0.20");
        let v6: IpRule = "2001:db8::1-2001:db8::ff".parse().unwrap();
        assert!(v6.contains("2001:db8::80".parse().unwrap()));
        assert!(!v6.contains("2001:db8::100".parse().unwrap()));
        assert!(!v6.contains("10.0.0.6".parse().unwrap()));
        let v6net: IpRule = "2001:db8::/32".parse().unwrap();
        assert!(v6net.contains("2001:db8:5::1".parse().unwrap()));
    }

    #[test]
    fn mapped_range_ends_become_ipv4() {
        let r: IpRule = "::ffff:10.0.0.5-::ffff:10.0.0.9".parse().unwrap();
        assert_eq!(r.to_string(), "10.0.0.5-10.0.0.9");
        assert!(r.contains("10.0.0.7".parse().unwrap()));
        assert!(!r.contains("10.0.0.10".parse().unwrap()));
        // One mapped end and one plain IPv4 end is one range; a mapped end with a real IPv6
        // end mixes families and is refused.
        assert!("::ffff:10.0.0.5-10.0.0.9".parse::<IpRule>().is_ok());
        assert!("::ffff:10.0.0.5-2001:db8::1".parse::<IpRule>().is_err());
    }

    #[test]
    fn ip_rule_errors_are_english() {
        let e = "10.0.0.0/33".parse::<IpRule>().unwrap_err();
        assert!(e.contains("prefix length too large"), "{e}");
    }

    #[test]
    fn ip_rules_reject_bad_ranges() {
        for bad in [
            "10.0.0.9-10.0.0.1",
            "10.0.0.1-::2",
            "10.0.0.1-",
            "-10.0.0.1",
            "10.0.0.1-nope",
            "10.0.0.0/33",
        ] {
            assert!(bad.parse::<IpRule>().is_err(), "{bad}");
        }
        // A single-address range is fine.
        assert!("10.0.0.1-10.0.0.1".parse::<IpRule>().is_ok());
    }

    #[test]
    fn rtp_mode_serde() {
        for (text, mode) in [
            ("\"auto\"", RtpMode::Auto),
            ("true", RtpMode::On),
            ("false", RtpMode::Off),
        ] {
            assert_eq!(serde_json::from_str::<RtpMode>(text).unwrap(), mode);
            assert_eq!(serde_json::to_string(&mode).unwrap(), text);
        }
        assert!(serde_json::from_str::<RtpMode>("\"yes\"").is_err());
    }
}
