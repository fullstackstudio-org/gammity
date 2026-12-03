//! Packet capture files: a small pure-Rust reader for classic pcap and pcapng, the decoding of
//! the UDP datagrams in the frames (Ethernet, VLAN, Linux cooked, raw IP, loopback; IPv4 and
//! IPv6), the RTP header strip, and a writer for classic pcap with synthetic UDP/IP framing.
//!
//! The reader is incremental: bytes go in with [`PcapReader::push`], records come out of
//! [`PcapReader::next_record`] as soon as they are complete, so a capture of any size can be read
//! in chunks. Nothing here does I/O or panics on untrusted input; a malformed file is an
//! [`PcapError`].
//!
//! Timestamps are nanoseconds since the Unix epoch.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Link types (`LINKTYPE_*`) that [`decode_udp`] understands.
pub mod linktype {
    /// BSD loopback (4-byte address family in host order).
    pub const NULL: u32 = 0;
    /// Ethernet.
    pub const ETHERNET: u32 = 1;
    /// Raw IP (IPv4 or IPv6, by the version nibble).
    pub const RAW: u32 = 101;
    /// OpenBSD loopback (address family in network order).
    pub const LOOP: u32 = 108;
    /// Linux cooked capture v1.
    pub const LINUX_SLL: u32 = 113;
    /// Raw IPv4.
    pub const IPV4: u32 = 228;
    /// Raw IPv6.
    pub const IPV6: u32 = 229;
    /// Linux cooked capture v2.
    pub const LINUX_SLL2: u32 = 276;
}

/// The largest captured frame the reader accepts (a bigger length is a corrupt file).
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// What can be wrong with a capture file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcapError {
    /// The file does not start with a pcap or pcapng header.
    BadMagic,
    /// A record or block announces an impossible length.
    Corrupt(&'static str),
}

impl std::fmt::Display for PcapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not a pcap or pcapng file"),
            Self::Corrupt(why) => write!(f, "corrupt capture file: {why}"),
        }
    }
}

impl std::error::Error for PcapError {}

/// One captured frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Capture time, nanoseconds since the Unix epoch (0 for a pcapng simple packet block,
    /// which has no timestamp).
    pub ts_ns: u64,
    /// `LINKTYPE_*` of the interface the frame came from.
    pub linktype: u32,
    /// The captured bytes (possibly shorter than the packet on the wire).
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Unknown,
    Classic {
        big: bool,
        nanos: bool,
        linktype: u32,
    },
    Ng {
        big: bool,
    },
}

/// An interface of a pcapng section.
#[derive(Debug, Clone, Copy)]
struct Iface {
    linktype: u32,
    /// Nanoseconds per timestamp tick, as a fraction `num / den`.
    ticks_per_s: u128,
}

/// Incremental reader of pcap and pcapng.
#[derive(Debug)]
pub struct PcapReader {
    buf: Vec<u8>,
    pos: usize,
    format: Format,
    ifaces: Vec<Iface>,
    last_ts: u64,
    failed: bool,
}

impl Default for PcapReader {
    fn default() -> Self {
        Self::new()
    }
}

fn u16_at(b: &[u8], at: usize, big: bool) -> Option<u16> {
    let v: [u8; 2] = b.get(at..at + 2)?.try_into().ok()?;
    Some(if big {
        u16::from_be_bytes(v)
    } else {
        u16::from_le_bytes(v)
    })
}

fn u32_at(b: &[u8], at: usize, big: bool) -> Option<u32> {
    let v: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
    Some(if big {
        u32::from_be_bytes(v)
    } else {
        u32::from_le_bytes(v)
    })
}

impl PcapReader {
    /// A reader that expects the file from its first byte.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            format: Format::Unknown,
            ifaces: Vec::new(),
            last_ts: 0,
            failed: false,
        }
    }

    /// Starts over for a new pass over the same file.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Adds bytes of the file.
    pub fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && self.pos >= self.buf.len() / 2 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Bytes pushed but not consumed yet (a partial record at the end of a file).
    #[must_use]
    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// The next complete frame, `Ok(None)` when more bytes are needed.
    pub fn next_record(&mut self) -> Result<Option<Record>, PcapError> {
        if self.failed {
            return Err(PcapError::Corrupt("earlier error"));
        }
        loop {
            let step = match self.format {
                Format::Unknown => self.read_file_header(),
                Format::Classic { .. } => self.read_classic(),
                Format::Ng { .. } => self.read_block(),
            };
            match step {
                Ok(Step::Record(r)) => return Ok(Some(r)),
                Ok(Step::Again) => {}
                Ok(Step::NeedMore) => return Ok(None),
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
        }
    }

    fn avail(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    fn read_file_header(&mut self) -> Result<Step, PcapError> {
        let b = self.avail();
        if b.len() < 4 {
            return Ok(Step::NeedMore);
        }
        let magic = [b[0], b[1], b[2], b[3]];
        if magic == [0x0A, 0x0D, 0x0D, 0x0A] {
            // pcapng: the section header block decides the byte order.
            self.format = Format::Ng { big: false };
            return Ok(Step::Again);
        }
        let (big, nanos) = match u32::from_le_bytes(magic) {
            0xA1B2_C3D4 => (false, false),
            0xA1B2_3C4D => (false, true),
            0xD4C3_B2A1 => (true, false),
            0x4D3C_B2A1 => (true, true),
            _ => return Err(PcapError::BadMagic),
        };
        if b.len() < 24 {
            return Ok(Step::NeedMore);
        }
        let linktype = u32_at(b, 20, big).unwrap_or(0);
        self.pos += 24;
        self.format = Format::Classic {
            big,
            nanos,
            linktype,
        };
        Ok(Step::Again)
    }

    fn read_classic(&mut self) -> Result<Step, PcapError> {
        let Format::Classic {
            big,
            nanos,
            linktype,
        } = self.format
        else {
            return Ok(Step::NeedMore);
        };
        let b = self.avail();
        if b.len() < 16 {
            return Ok(Step::NeedMore);
        }
        let sec = u64::from(u32_at(b, 0, big).unwrap_or(0));
        let frac = u64::from(u32_at(b, 4, big).unwrap_or(0));
        let incl = u32_at(b, 8, big).unwrap_or(0) as usize;
        if incl > MAX_FRAME {
            return Err(PcapError::Corrupt("record longer than 16 MiB"));
        }
        if b.len() < 16 + incl {
            return Ok(Step::NeedMore);
        }
        let ts_ns = sec * 1_000_000_000 + if nanos { frac } else { frac * 1000 };
        let data = b[16..16 + incl].to_vec();
        self.pos += 16 + incl;
        self.last_ts = ts_ns;
        Ok(Step::Record(Record {
            ts_ns,
            linktype,
            data,
        }))
    }

    fn read_block(&mut self) -> Result<Step, PcapError> {
        let Format::Ng { big: mut be } = self.format else {
            return Ok(Step::NeedMore);
        };
        let b = &self.buf[self.pos..];
        if b.len() < 12 {
            return Ok(Step::NeedMore);
        }
        let kind_le = u32_at(b, 0, false).unwrap_or(0);
        if kind_le == 0x0A0D_0D0A {
            // Section header: the byte-order magic is at offset 8.
            let order = u32_at(b, 8, false).unwrap_or(0);
            be = match order {
                0x1A2B_3C4D => false,
                0x4D3C_2B1A => true,
                _ => return Err(PcapError::Corrupt("bad byte-order magic")),
            };
            self.format = Format::Ng { big: be };
        }
        let b = &self.buf[self.pos..];
        let kind = u32_at(b, 0, be).unwrap_or(0);
        let total = u32_at(b, 4, be).unwrap_or(0) as usize;
        if !(12..=MAX_FRAME + 64).contains(&total) || !total.is_multiple_of(4) {
            return Err(PcapError::Corrupt("bad block length"));
        }
        if b.len() < total {
            return Ok(Step::NeedMore);
        }
        let body = &b[8..total - 4];
        let mut out = Step::Again;
        match kind {
            0x0A0D_0D0A => self.ifaces.clear(),
            1 => {
                let linktype = u32::from(u16_at(body, 0, be).unwrap_or(0));
                let mut ticks_per_s = 1_000_000u128;
                // Options start after linktype(2) reserved(2) snaplen(4).
                let mut at = 8;
                while at + 4 <= body.len() {
                    let code = u16_at(body, at, be).unwrap_or(0);
                    let len = usize::from(u16_at(body, at + 2, be).unwrap_or(0));
                    if code == 0 {
                        break;
                    }
                    if code == 9
                        && len >= 1
                        && let Some(&r) = body.get(at + 4)
                    {
                        ticks_per_s = if r & 0x80 == 0 {
                            10u128.checked_pow(u32::from(r & 0x7F)).unwrap_or(1)
                        } else {
                            1u128 << u32::from(r & 0x7F).min(100)
                        };
                    }
                    at += 4 + len.div_ceil(4) * 4;
                }
                self.ifaces.push(Iface {
                    linktype,
                    ticks_per_s: ticks_per_s.max(1),
                });
            }
            6 => {
                let iface = u32_at(body, 0, be).unwrap_or(0) as usize;
                let hi = u64::from(u32_at(body, 4, be).unwrap_or(0));
                let lo = u64::from(u32_at(body, 8, be).unwrap_or(0));
                let cap = u32_at(body, 12, be).unwrap_or(0) as usize;
                if let (Some(iface), Some(data)) = (self.ifaces.get(iface), body.get(20..20 + cap))
                {
                    let ticks = u128::from((hi << 32) | lo);
                    let ts_ns = u64::try_from(ticks * 1_000_000_000 / iface.ticks_per_s)
                        .unwrap_or(u64::MAX);
                    self.last_ts = ts_ns;
                    out = Step::Record(Record {
                        ts_ns,
                        linktype: iface.linktype,
                        data: data.to_vec(),
                    });
                }
            }
            3 => {
                // Simple packet block: no timestamp, the first interface.
                let orig = u32_at(body, 0, be).unwrap_or(0) as usize;
                let data = body.get(4..).unwrap_or(&[]);
                let cap = orig.min(data.len());
                if let Some(iface) = self.ifaces.first() {
                    out = Step::Record(Record {
                        ts_ns: self.last_ts,
                        linktype: iface.linktype,
                        data: data[..cap].to_vec(),
                    });
                }
            }
            _ => {}
        }
        self.pos += total;
        Ok(out)
    }
}

enum Step {
    Record(Record),
    Again,
    NeedMore,
}

/// A UDP datagram found in a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datagram<'a> {
    /// Source address and port.
    pub src: SocketAddr,
    /// Destination address and port.
    pub dst: SocketAddr,
    /// The UDP payload.
    pub payload: &'a [u8],
}

/// The UDP datagram in `frame` (of link type `linktype`), if it carries one. Fragmented IP
/// packets, other protocols and truncated frames give `None`.
#[must_use]
pub fn decode_udp(linktype: u32, frame: &[u8]) -> Option<Datagram<'_>> {
    let (ip, version_hint) = match linktype {
        linktype::ETHERNET => {
            let mut at = 12;
            let mut ethertype = u16_at(frame, at, true)?;
            // Up to two VLAN tags (802.1Q, 802.1ad).
            for _ in 0..2 {
                if ethertype == 0x8100 || ethertype == 0x88A8 {
                    at += 4;
                    ethertype = u16_at(frame, at, true)?;
                }
            }
            let hint = match ethertype {
                0x0800 => 4,
                0x86DD => 6,
                _ => return None,
            };
            (frame.get(at + 2..)?, Some(hint))
        }
        linktype::NULL | linktype::LOOP => (frame.get(4..)?, None),
        linktype::LINUX_SLL => {
            let proto = u16_at(frame, 14, true)?;
            let hint = match proto {
                0x0800 => 4,
                0x86DD => 6,
                _ => return None,
            };
            (frame.get(16..)?, Some(hint))
        }
        linktype::LINUX_SLL2 => {
            let proto = u16_at(frame, 0, true)?;
            let hint = match proto {
                0x0800 => 4,
                0x86DD => 6,
                _ => return None,
            };
            (frame.get(20..)?, Some(hint))
        }
        linktype::RAW | linktype::IPV4 | linktype::IPV6 => (frame, None),
        _ => return None,
    };
    let version = ip.first()? >> 4;
    if version_hint.is_some_and(|h| h != version) {
        return None;
    }
    match version {
        4 => decode_ipv4(ip),
        6 => decode_ipv6(ip),
        _ => None,
    }
}

fn decode_ipv4(ip: &[u8]) -> Option<Datagram<'_>> {
    let ihl = usize::from(ip.first()? & 0x0F) * 4;
    if ihl < 20 || ip.len() < ihl + 8 || *ip.get(9)? != 17 {
        return None;
    }
    let flags_frag = u16_at(ip, 6, true)?;
    // More-fragments flag or a fragment offset: not reassembled.
    if flags_frag & 0x3FFF != 0 {
        return None;
    }
    let total = usize::from(u16_at(ip, 2, true)?);
    let end = if total >= ihl + 8 {
        total.min(ip.len())
    } else {
        ip.len()
    };
    let src = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
    let dst = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
    udp(ip.get(ihl..end)?, IpAddr::V4(src), IpAddr::V4(dst))
}

fn decode_ipv6(ip: &[u8]) -> Option<Datagram<'_>> {
    if ip.len() < 48 {
        return None;
    }
    let src: [u8; 16] = ip.get(8..24)?.try_into().ok()?;
    let dst: [u8; 16] = ip.get(24..40)?.try_into().ok()?;
    let mut next = ip[6];
    let mut at = 40;
    // Skip hop-by-hop, routing and destination option headers; fragments are not reassembled.
    for _ in 0..4 {
        match next {
            0 | 43 | 60 => {
                let len = (usize::from(*ip.get(at + 1)?) + 1) * 8;
                next = *ip.get(at)?;
                at += len;
            }
            _ => break,
        }
    }
    if next != 17 {
        return None;
    }
    udp(
        ip.get(at..)?,
        IpAddr::V6(Ipv6Addr::from(src)),
        IpAddr::V6(Ipv6Addr::from(dst)),
    )
}

fn udp(seg: &[u8], src: IpAddr, dst: IpAddr) -> Option<Datagram<'_>> {
    if seg.len() < 8 {
        return None;
    }
    let sp = u16_at(seg, 0, true)?;
    let dp = u16_at(seg, 2, true)?;
    let len = usize::from(u16_at(seg, 4, true)?);
    let end = if len >= 8 {
        len.min(seg.len())
    } else {
        seg.len()
    };
    Some(Datagram {
        src: SocketAddr::new(src, sp),
        dst: SocketAddr::new(dst, dp),
        payload: &seg[8..end],
    })
}

/// Whether `payload` is a whole number of TS packets, each starting with the sync byte.
#[must_use]
pub fn is_plain_ts(payload: &[u8]) -> bool {
    !payload.is_empty()
        && payload.len().is_multiple_of(188)
        && payload.as_chunks::<188>().0.iter().all(|p| p[0] == 0x47)
}

/// The TS packets in a UDP payload: the payload itself, or what follows the RTP header.
/// `None` when it is neither (or the RTP payload is not TS).
#[must_use]
pub fn ts_in_payload(payload: &[u8]) -> Option<&[u8]> {
    if is_plain_ts(payload) {
        return Some(payload);
    }
    let rest = strip_rtp(payload)?;
    is_plain_ts(rest).then_some(rest)
}

/// What follows the RTP header (CSRC list, extension and padding handled); `None` when the
/// bytes are not an RTP version 2 packet.
#[must_use]
pub fn strip_rtp(p: &[u8]) -> Option<&[u8]> {
    let first = *p.first()?;
    if p.len() < 12 || first >> 6 != 2 {
        return None;
    }
    let csrc = usize::from(first & 0x0F);
    let mut at = 12 + csrc * 4;
    if first & 0x10 != 0 {
        let words = usize::from(u16_at(p, at + 2, true)?);
        at += 4 + words * 4;
    }
    let mut end = p.len();
    if first & 0x20 != 0 {
        end = end.checked_sub(usize::from(*p.last()?))?;
    }
    p.get(at..end).filter(|s| !s.is_empty())
}

/// Writes classic pcap files (microsecond timestamps, Ethernet link type) in which every record
/// is a UDP datagram, real or synthetic.
#[derive(Debug, Default)]
pub struct PcapWriter {
    ip_id: u16,
}

/// Where synthetic datagrams come from and go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoints {
    /// Source address and port.
    pub src: SocketAddr,
    /// Destination address and port.
    pub dst: SocketAddr,
}

impl Endpoints {
    /// Documentation addresses (RFC 5737), for datagrams that never existed on a network.
    #[must_use]
    pub fn synthetic() -> Self {
        Self {
            src: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 50_000),
            dst: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(233, 252, 0, 1)), 5_000),
        }
    }
}

/// Packets in one synthetic datagram (the usual 1316 bytes).
pub const SYNTHETIC_TS_PACKETS: usize = 7;

/// Adds `data` to a ones-complement running sum.
fn add_sum(mut sum: u32, data: &[u8]) -> u32 {
    for pair in data.chunks(2) {
        let w = u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]);
        sum += u32::from(w);
    }
    sum
}

fn fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn checksum(data: &[u8]) -> u16 {
    fold(add_sum(0, data))
}

fn mac_for(ip: &IpAddr) -> [u8; 6] {
    match ip {
        IpAddr::V4(v4) if v4.is_multicast() => {
            let o = v4.octets();
            [0x01, 0x00, 0x5E, o[1] & 0x7F, o[2], o[3]]
        }
        IpAddr::V4(v4) => {
            let o = v4.octets();
            [0x02, 0x00, o[0], o[1], o[2], o[3]]
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            if v6.is_multicast() {
                [0x33, 0x33, o[12], o[13], o[14], o[15]]
            } else {
                [0x02, 0x00, o[12], o[13], o[14], o[15]]
            }
        }
    }
}

impl PcapWriter {
    /// A writer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The 24-byte file header.
    #[must_use]
    pub fn file_header() -> [u8; 24] {
        let mut h = [0u8; 24];
        h[0..4].copy_from_slice(&0xA1B2_C3D4u32.to_le_bytes());
        h[4..6].copy_from_slice(&2u16.to_le_bytes());
        h[6..8].copy_from_slice(&4u16.to_le_bytes());
        h[16..20].copy_from_slice(&65_535u32.to_le_bytes());
        h[20..24].copy_from_slice(&linktype::ETHERNET.to_le_bytes());
        h
    }

    /// Appends one record (header and frame) holding a UDP datagram to `out`; returns the
    /// number of bytes appended. `payload` longer than the UDP limit is truncated.
    pub fn datagram(
        &mut self,
        out: &mut Vec<u8>,
        ts_ns: u64,
        ends: Endpoints,
        payload: &[u8],
    ) -> usize {
        let start = out.len();
        let payload = &payload[..payload.len().min(65_000)];
        let v6 = ends.dst.is_ipv6() || ends.src.is_ipv6();
        let ip_len = if v6 { 40 } else { 20 };
        let frame_len = 14 + ip_len + 8 + payload.len();
        out.extend_from_slice(&((ts_ns / 1_000_000_000) as u32).to_le_bytes());
        out.extend_from_slice(&(((ts_ns % 1_000_000_000) / 1000) as u32).to_le_bytes());
        out.extend_from_slice(&(frame_len as u32).to_le_bytes());
        out.extend_from_slice(&(frame_len as u32).to_le_bytes());
        out.extend_from_slice(&mac_for(&ends.dst.ip()));
        out.extend_from_slice(&mac_for(&ends.src.ip()));
        let udp_len = (8 + payload.len()) as u16;
        if v6 {
            let to6 = |a: IpAddr| match a {
                IpAddr::V6(v) => v,
                IpAddr::V4(v) => v.to_ipv6_mapped(),
            };
            out.extend_from_slice(&0x86DDu16.to_be_bytes());
            out.extend_from_slice(&[0x60, 0, 0, 0]);
            out.extend_from_slice(&udp_len.to_be_bytes());
            out.extend_from_slice(&[17, 64]);
            out.extend_from_slice(&to6(ends.src.ip()).octets());
            out.extend_from_slice(&to6(ends.dst.ip()).octets());
        } else {
            let v4 = |a: IpAddr| match a {
                IpAddr::V4(v) => v,
                IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
            };
            self.ip_id = self.ip_id.wrapping_add(1);
            let mut ip = [0u8; 20];
            ip[0] = 0x45;
            ip[2..4].copy_from_slice(&((20 + 8 + payload.len()) as u16).to_be_bytes());
            ip[4..6].copy_from_slice(&self.ip_id.to_be_bytes());
            ip[8] = 64;
            ip[9] = 17;
            ip[12..16].copy_from_slice(&v4(ends.src.ip()).octets());
            ip[16..20].copy_from_slice(&v4(ends.dst.ip()).octets());
            let sum = checksum(&ip);
            ip[10..12].copy_from_slice(&sum.to_be_bytes());
            out.extend_from_slice(&0x0800u16.to_be_bytes());
            out.extend_from_slice(&ip);
        }
        let mut udp = Vec::with_capacity(8);
        udp.extend_from_slice(&ends.src.port().to_be_bytes());
        udp.extend_from_slice(&ends.dst.port().to_be_bytes());
        udp.extend_from_slice(&udp_len.to_be_bytes());
        udp.extend_from_slice(&[0, 0]);
        if v6 {
            // The IPv6 checksum is mandatory: pseudo-header, UDP header and payload.
            let to6 = |a: IpAddr| match a {
                IpAddr::V6(v) => v,
                IpAddr::V4(v) => v.to_ipv6_mapped(),
            };
            let mut sum = add_sum(0, &to6(ends.src.ip()).octets());
            sum = add_sum(sum, &to6(ends.dst.ip()).octets());
            sum += u32::from(udp_len) + 17;
            sum = add_sum(sum, &udp);
            sum = add_sum(sum, payload);
            let c = fold(sum);
            udp[6..8].copy_from_slice(&(if c == 0 { 0xFFFF } else { c }).to_be_bytes());
        }
        out.extend_from_slice(&udp);
        out.extend_from_slice(payload);
        out.len() - start
    }

    /// Appends TS `packets` (whole 188-byte packets) as synthetic datagrams of
    /// [`SYNTHETIC_TS_PACKETS`] packets each; returns the bytes appended.
    pub fn ts(&mut self, out: &mut Vec<u8>, ts_ns: u64, ends: Endpoints, packets: &[u8]) -> usize {
        let mut n = 0;
        for part in packets.chunks(SYNTHETIC_TS_PACKETS * 188) {
            n += self.datagram(out, ts_ns, ends, part);
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_payload(n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n * 188];
        for p in v.chunks_mut(188) {
            p[0] = 0x47;
            p[1] = 0x1F;
            p[2] = 0xFF;
            p[3] = 0x10;
        }
        v
    }

    fn pcap_of(datagrams: &[(u64, Endpoints, Vec<u8>)]) -> Vec<u8> {
        let mut w = PcapWriter::new();
        let mut out = PcapWriter::file_header().to_vec();
        for (ts, e, p) in datagrams {
            w.datagram(&mut out, *ts, *e, p);
        }
        out
    }

    #[test]
    fn writer_and_reader_agree() {
        let e = Endpoints::synthetic();
        let file = pcap_of(&[
            (1_000_000_000, e, ts_payload(7)),
            (1_500_250_000, e, ts_payload(1)),
        ]);
        let mut r = PcapReader::new();
        // Feed in odd pieces: the reader must wait for complete records.
        for piece in file.chunks(13) {
            r.push(piece);
        }
        let a = r.next_record().unwrap().unwrap();
        assert_eq!(a.ts_ns, 1_000_000_000);
        let d = decode_udp(a.linktype, &a.data).unwrap();
        assert_eq!(d.src, e.src);
        assert_eq!(d.dst, e.dst);
        assert_eq!(d.payload, ts_payload(7));
        let b = r.next_record().unwrap().unwrap();
        assert_eq!(b.ts_ns, 1_500_250_000);
        assert!(r.next_record().unwrap().is_none());
    }

    #[test]
    fn ipv6_round_trip() {
        let e = Endpoints {
            src: "[2001:db8::1]:4000".parse().unwrap(),
            dst: "[ff02::1234]:5000".parse().unwrap(),
        };
        let file = pcap_of(&[(5, e, ts_payload(2))]);
        let mut r = PcapReader::new();
        r.push(&file);
        let rec = r.next_record().unwrap().unwrap();
        let d = decode_udp(rec.linktype, &rec.data).unwrap();
        assert_eq!((d.src, d.dst), (e.src, e.dst));
        assert_eq!(d.payload.len(), 376);
    }

    #[test]
    fn truncated_tail_is_not_a_record() {
        let file = pcap_of(&[(1, Endpoints::synthetic(), ts_payload(7))]);
        let mut r = PcapReader::new();
        r.push(&file[..file.len() - 5]);
        assert!(r.next_record().unwrap().is_none());
        assert!(r.pending() > 0);
    }

    #[test]
    fn garbage_is_rejected() {
        let mut r = PcapReader::new();
        r.push(b"this is not a capture file at all");
        assert_eq!(r.next_record(), Err(PcapError::BadMagic));
        let mut r = PcapReader::new();
        let mut h = PcapWriter::file_header().to_vec();
        h.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0x7F, 0, 0, 0, 0]);
        r.push(&h);
        assert!(matches!(r.next_record(), Err(PcapError::Corrupt(_))));
    }

    #[test]
    fn nanosecond_and_big_endian_headers() {
        // Big-endian nanosecond file with one raw-IP record.
        let mut e = Vec::new();
        let mut inner = PcapWriter::new();
        inner.datagram(&mut e, 0, Endpoints::synthetic(), &ts_payload(1));
        let frame = &e[16 + 14..];
        let mut file = Vec::new();
        file.extend_from_slice(&0xA1B2_3C4Du32.to_be_bytes());
        file.extend_from_slice(&[0, 2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
        file.extend_from_slice(&linktype::RAW.to_be_bytes());
        file.extend_from_slice(&7u32.to_be_bytes());
        file.extend_from_slice(&123u32.to_be_bytes());
        file.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        file.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        file.extend_from_slice(frame);
        let mut r = PcapReader::new();
        r.push(&file);
        let rec = r.next_record().unwrap().unwrap();
        assert_eq!(rec.ts_ns, 7_000_000_123);
        assert_eq!(rec.linktype, linktype::RAW);
        assert_eq!(
            decode_udp(rec.linktype, &rec.data).unwrap().payload.len(),
            188
        );
    }

    fn ng_block(kind: u32, body: &[u8]) -> Vec<u8> {
        let mut padded = body.to_vec();
        while !padded.len().is_multiple_of(4) {
            padded.push(0);
        }
        let total = (padded.len() + 12) as u32;
        let mut b = Vec::new();
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&total.to_le_bytes());
        b.extend_from_slice(&padded);
        b.extend_from_slice(&total.to_le_bytes());
        b
    }

    #[test]
    fn pcapng_with_nanosecond_resolution() {
        let mut shb = Vec::new();
        shb.extend_from_slice(&0x1A2B_3C4Du32.to_le_bytes());
        shb.extend_from_slice(&[1, 0, 0, 0]);
        shb.extend_from_slice(&u64::MAX.to_le_bytes());
        let mut idb = Vec::new();
        idb.extend_from_slice(&1u16.to_le_bytes()); // Ethernet
        idb.extend_from_slice(&[0, 0]);
        idb.extend_from_slice(&65_535u32.to_le_bytes());
        // if_tsresol = 9 (nanoseconds)
        idb.extend_from_slice(&[9, 0, 1, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
        let mut frame = Vec::new();
        PcapWriter::new().datagram(&mut frame, 0, Endpoints::synthetic(), &ts_payload(7));
        let frame = frame[16..].to_vec();
        let ticks: u64 = 3_000_000_042;
        let mut epb = Vec::new();
        epb.extend_from_slice(&0u32.to_le_bytes());
        epb.extend_from_slice(&((ticks >> 32) as u32).to_le_bytes());
        epb.extend_from_slice(&(ticks as u32).to_le_bytes());
        epb.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        epb.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        epb.extend_from_slice(&frame);
        let mut file = ng_block(0x0A0D_0D0A, &shb);
        file.extend(ng_block(1, &idb));
        file.extend(ng_block(6, &epb));
        file.extend(ng_block(0xBAD, &[1, 2, 3, 4]));
        let mut r = PcapReader::new();
        for piece in file.chunks(7) {
            r.push(piece);
        }
        let rec = r.next_record().unwrap().unwrap();
        assert_eq!(rec.ts_ns, 3_000_000_042);
        assert_eq!(rec.linktype, linktype::ETHERNET);
        let d = decode_udp(rec.linktype, &rec.data).unwrap();
        assert_eq!(d.payload.len(), 7 * 188);
        assert!(r.next_record().unwrap().is_none());
    }

    #[test]
    fn rtp_is_stripped() {
        let mut p = vec![0x80, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        p.extend(ts_payload(7));
        assert_eq!(ts_in_payload(&p).unwrap().len(), 7 * 188);
        assert_eq!(ts_in_payload(&ts_payload(2)).unwrap().len(), 376);
        // Not TS: an RTP packet of something else, and noise.
        assert!(ts_in_payload(&[0x80, 96, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 3]).is_none());
        assert!(ts_in_payload(b"hello").is_none());
        // CSRC, extension and padding.
        let mut q = vec![0xB1, 33, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1];
        q.extend_from_slice(&[0; 4]); // one CSRC
        q.extend_from_slice(&[0xBE, 0xDE, 0, 1, 0, 0, 0, 0]); // extension, one word
        q.extend(ts_payload(1));
        q.extend_from_slice(&[0, 0, 3]); // three bytes of padding
        assert_eq!(ts_in_payload(&q).unwrap().len(), 188);
    }

    #[test]
    fn fragments_and_other_protocols_are_skipped() {
        let mut f = Vec::new();
        PcapWriter::new().datagram(&mut f, 0, Endpoints::synthetic(), &ts_payload(1));
        let mut frame = f[16..].to_vec();
        assert!(decode_udp(linktype::ETHERNET, &frame).is_some());
        frame[14 + 6] = 0x20; // more fragments
        assert!(decode_udp(linktype::ETHERNET, &frame).is_none());
        frame[14 + 6] = 0;
        frame[14 + 9] = 6; // TCP
        assert!(decode_udp(linktype::ETHERNET, &frame).is_none());
        assert!(decode_udp(linktype::ETHERNET, &frame[..10]).is_none());
    }

    #[test]
    fn linux_cooked_and_vlan() {
        let mut f = Vec::new();
        PcapWriter::new().datagram(&mut f, 0, Endpoints::synthetic(), &ts_payload(1));
        let ip = &f[16 + 14..];
        let mut sll = vec![0u8; 14];
        sll.extend_from_slice(&0x0800u16.to_be_bytes());
        sll.extend_from_slice(ip);
        assert!(decode_udp(linktype::LINUX_SLL, &sll).is_some());
        let mut vlan = f[16..16 + 12].to_vec();
        vlan.extend_from_slice(&[0x81, 0x00, 0x00, 0x05, 0x08, 0x00]);
        vlan.extend_from_slice(ip);
        assert!(decode_udp(linktype::ETHERNET, &vlan).is_some());
    }

    #[test]
    fn synthetic_ts_is_split_in_datagrams_of_seven_packets() {
        let mut w = PcapWriter::new();
        let mut out = PcapWriter::file_header().to_vec();
        w.ts(&mut out, 9, Endpoints::synthetic(), &ts_payload(15));
        let mut r = PcapReader::new();
        r.push(&out);
        let mut sizes = Vec::new();
        while let Some(rec) = r.next_record().unwrap() {
            sizes.push(decode_udp(rec.linktype, &rec.data).unwrap().payload.len() / 188);
        }
        assert_eq!(sizes, [7, 7, 1]);
    }
}
