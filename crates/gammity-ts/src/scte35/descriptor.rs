//! Splice descriptors of a `splice_info_section`.

use super::{CUEI, Reader, Scte35Error, put_uint};

/// Splice descriptor tags (with identifier `CUEI`).
pub mod tag {
    /// `avail_descriptor`.
    pub const AVAIL: u8 = 0x00;
    /// `DTMF_descriptor`.
    pub const DTMF: u8 = 0x01;
    /// `segmentation_descriptor`.
    pub const SEGMENTATION: u8 = 0x02;
    /// `time_descriptor`.
    pub const TIME: u8 = 0x03;
}

/// A splice descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpliceDescriptor {
    /// `avail_descriptor`: `provider_avail_id`.
    Avail(u32),
    /// `DTMF_descriptor`.
    Dtmf {
        /// `preroll` in tenths of a second.
        preroll: u8,
        /// The DTMF characters (ASCII `0`-`9`, `*`, `#`).
        chars: Vec<u8>,
    },
    /// `segmentation_descriptor`.
    Segmentation(SegmentationDescriptor),
    /// `time_descriptor`: TAI time of the splice.
    Time {
        /// `TAI_seconds` (48 bits).
        tai_seconds: u64,
        /// `TAI_ns`.
        tai_ns: u32,
        /// `UTC_offset` (seconds TAI is ahead of UTC).
        utc_offset: u16,
    },
    /// Any other descriptor (another tag, or another identifier than `CUEI`), raw.
    Other {
        /// `splice_descriptor_tag`.
        tag: u8,
        /// `identifier`.
        identifier: u32,
        /// The bytes after the identifier.
        data: Vec<u8>,
    },
}

impl SpliceDescriptor {
    pub(super) fn read_loop(mut data: &[u8]) -> Result<Vec<Self>, Scte35Error> {
        let mut out = Vec::new();
        while !data.is_empty() {
            let tag = data[0];
            let len = usize::from(*data.get(1).ok_or(Scte35Error::Truncated)?);
            let body = data.get(2..2 + len).ok_or(Scte35Error::Truncated)?;
            out.push(Self::read(tag, body)?);
            data = &data[2 + len..];
        }
        Ok(out)
    }

    fn read(tag: u8, body: &[u8]) -> Result<Self, Scte35Error> {
        let mut r = Reader::new(body);
        let identifier = r.u32()?;
        if identifier != CUEI {
            return Ok(Self::Other {
                tag,
                identifier,
                data: r.rest().to_vec(),
            });
        }
        let parsed = match tag {
            tag::AVAIL => Self::Avail(r.u32()?),
            tag::DTMF => {
                let preroll = r.u8()?;
                let count = usize::from(r.u8()? >> 5);
                Self::Dtmf {
                    preroll,
                    chars: r.bytes(count)?.to_vec(),
                }
            }
            tag::SEGMENTATION => Self::Segmentation(SegmentationDescriptor::read(&mut r)?),
            tag::TIME => Self::Time {
                tai_seconds: r.uint(6)?,
                tai_ns: r.u32()?,
                utc_offset: r.u16()?,
            },
            _ => {
                return Ok(Self::Other {
                    tag,
                    identifier,
                    data: r.rest().to_vec(),
                });
            }
        };
        Ok(parsed)
    }

    pub(super) fn write(&self, out: &mut Vec<u8>) -> Result<(), Scte35Error> {
        let mut body = Vec::with_capacity(32);
        put_uint(&mut body, u64::from(self.identifier()), 4);
        match self {
            Self::Avail(id) => put_uint(&mut body, u64::from(*id), 4),
            Self::Dtmf { preroll, chars } => {
                if chars.len() > 7 {
                    return Err(Scte35Error::Invalid("dtmf_count"));
                }
                body.push(*preroll);
                body.push((chars.len() as u8) << 5 | 0x1F);
                body.extend_from_slice(chars);
            }
            Self::Segmentation(s) => s.write(&mut body)?,
            Self::Time {
                tai_seconds,
                tai_ns,
                utc_offset,
            } => {
                put_uint(&mut body, *tai_seconds & 0xFFFF_FFFF_FFFF, 6);
                put_uint(&mut body, u64::from(*tai_ns), 4);
                put_uint(&mut body, u64::from(*utc_offset), 2);
            }
            Self::Other { data, .. } => body.extend_from_slice(data),
        }
        let len =
            u8::try_from(body.len()).map_err(|_| Scte35Error::Invalid("descriptor_length"))?;
        out.push(self.tag());
        out.push(len);
        out.extend_from_slice(&body);
        Ok(())
    }

    /// `splice_descriptor_tag`.
    #[must_use]
    pub fn tag(&self) -> u8 {
        match self {
            Self::Avail(_) => tag::AVAIL,
            Self::Dtmf { .. } => tag::DTMF,
            Self::Segmentation(_) => tag::SEGMENTATION,
            Self::Time { .. } => tag::TIME,
            Self::Other { tag, .. } => *tag,
        }
    }

    /// `identifier` (`CUEI` for the descriptors of SCTE 35).
    #[must_use]
    pub fn identifier(&self) -> u32 {
        match self {
            Self::Other { identifier, .. } => *identifier,
            _ => CUEI,
        }
    }
}

/// Delivery restrictions of a segmentation descriptor (`delivery_not_restricted_flag = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentationRestrictions {
    /// `web_delivery_allowed_flag`.
    pub web_delivery_allowed: bool,
    /// `no_regional_blackout_flag`.
    pub no_regional_blackout: bool,
    /// `archive_allowed_flag`.
    pub archive_allowed: bool,
    /// `device_restrictions` (2 bits).
    pub device_restrictions: u8,
}

/// A segmentation UPID (`segmentation_upid_type` plus its bytes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Upid {
    /// `segmentation_upid_type`.
    pub upid_type: u8,
    /// The UPID bytes.
    pub data: Vec<u8>,
}

impl Upid {
    /// A readable form: text for the character UPIDs (ISCI, Ad-ID, TID, ADI, URI, ...), the
    /// DOI form for EIDR, `0x`-hex for the binary ones, the parts of an MID joined by ` | `.
    #[must_use]
    pub fn display(&self) -> String {
        match self.upid_type {
            0x02 | 0x03 | 0x07 | 0x09 | 0x0B | 0x0E | 0x0F | 0x11 => {
                if self.data.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
                    String::from_utf8_lossy(&self.data).into_owned()
                } else {
                    super::hex(&self.data)
                }
            }
            0x0A if self.data.len() == 12 => {
                // EIDR: a 16-bit DOI suffix prefix ("10.5240") and 80 bits shown as hex groups.
                let prefix = u16::from_be_bytes([self.data[0], self.data[1]]);
                let h: String = self.data[2..].iter().map(|b| format!("{b:02X}")).collect();
                format!(
                    "10.{prefix}/{}-{}-{}-{}-{}",
                    &h[0..4],
                    &h[4..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20]
                )
            }
            0x0D => {
                let mut parts = Vec::new();
                let mut rest = self.data.as_slice();
                while rest.len() >= 2 {
                    let t = rest[0];
                    let n = usize::from(rest[1]);
                    let Some(d) = rest.get(2..2 + n) else { break };
                    parts.push(format!(
                        "{}: {}",
                        upid_type_name(t),
                        Upid {
                            upid_type: t,
                            data: d.to_vec()
                        }
                        .display()
                    ));
                    rest = &rest[2 + n..];
                }
                parts.join(" | ")
            }
            _ if self.data.is_empty() => String::new(),
            _ => super::hex(&self.data),
        }
    }
}

/// `segmentation_descriptor()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentationDescriptor {
    /// `segmentation_event_id`.
    pub event_id: u32,
    /// `segmentation_event_cancel_indicator`; the rest is then not sent.
    pub cancel: bool,
    /// `segmentation_event_id_compliance_indicator` (SCTE 35 2020; reserved before).
    pub event_id_compliance: bool,
    /// `(component_tag, pts_offset)` of a component segmentation; `None` for the program.
    pub components: Option<Vec<(u8, u64)>>,
    /// `segmentation_duration` (40 bits, 90 kHz), when `segmentation_duration_flag` is set.
    pub duration: Option<u64>,
    /// Delivery restrictions; `None` when `delivery_not_restricted_flag` is set.
    pub restrictions: Option<SegmentationRestrictions>,
    /// The UPID.
    pub upid: Upid,
    /// `segmentation_type_id`.
    pub type_id: u8,
    /// `segment_num`.
    pub segment_num: u8,
    /// `segments_expected`.
    pub segments_expected: u8,
    /// `(sub_segment_num, sub_segments_expected)`, for the placement opportunity, overlay
    /// and ad block start types when present.
    pub sub_segment: Option<(u8, u8)>,
}

impl SegmentationDescriptor {
    /// A program segmentation of `type_id` with no UPID and no restrictions.
    #[must_use]
    pub fn new(event_id: u32, type_id: u8, duration: Option<u64>) -> Self {
        Self {
            event_id,
            cancel: false,
            event_id_compliance: true,
            components: None,
            duration,
            restrictions: None,
            upid: Upid::default(),
            type_id,
            segment_num: 0,
            segments_expected: 0,
            sub_segment: None,
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, Scte35Error> {
        let event_id = r.u32()?;
        let b = r.u8()?;
        let mut s = Self::new(event_id, 0, None);
        s.cancel = b & 0x80 != 0;
        s.event_id_compliance = b & 0x40 != 0;
        if s.cancel {
            return Ok(s);
        }
        let flags = r.u8()?;
        let program = flags & 0x80 != 0;
        let has_duration = flags & 0x40 != 0;
        let not_restricted = flags & 0x20 != 0;
        if !not_restricted {
            s.restrictions = Some(SegmentationRestrictions {
                web_delivery_allowed: flags & 0x10 != 0,
                no_regional_blackout: flags & 0x08 != 0,
                archive_allowed: flags & 0x04 != 0,
                device_restrictions: flags & 0x03,
            });
        }
        if !program {
            let count = r.u8()?;
            let mut c = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                let tag = r.u8()?;
                let hi = r.u8()?;
                let lo = r.uint(4)?;
                c.push((tag, ((u64::from(hi) & 0x01) << 32) | lo));
            }
            s.components = Some(c);
        }
        if has_duration {
            s.duration = Some(r.uint(5)?);
        }
        let upid_type = r.u8()?;
        let upid_len = usize::from(r.u8()?);
        s.upid = Upid {
            upid_type,
            data: r.bytes(upid_len)?.to_vec(),
        };
        s.type_id = r.u8()?;
        s.segment_num = r.u8()?;
        s.segments_expected = r.u8()?;
        if segmentation_type::has_sub_segments(s.type_id) && r.remaining() >= 2 {
            s.sub_segment = Some((r.u8()?, r.u8()?));
        }
        Ok(s)
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Scte35Error> {
        put_uint(out, u64::from(self.event_id), 4);
        out.push(u8::from(self.cancel) << 7 | u8::from(self.event_id_compliance) << 6 | 0x3F);
        if self.cancel {
            return Ok(());
        }
        let mut flags = 0u8;
        if self.components.is_none() {
            flags |= 0x80;
        }
        if self.duration.is_some() {
            flags |= 0x40;
        }
        match &self.restrictions {
            None => flags |= 0x20 | 0x1F,
            Some(r) => {
                flags |= u8::from(r.web_delivery_allowed) << 4
                    | u8::from(r.no_regional_blackout) << 3
                    | u8::from(r.archive_allowed) << 2
                    | (r.device_restrictions & 0x03);
            }
        }
        out.push(flags);
        if let Some(c) = &self.components {
            out.push(u8::try_from(c.len()).map_err(|_| Scte35Error::Invalid("component_count"))?);
            for (tag, offset) in c {
                out.push(*tag);
                let o = offset & super::PTS_MASK;
                out.push(0xFE | (o >> 32) as u8);
                put_uint(out, o & 0xFFFF_FFFF, 4);
            }
        }
        if let Some(d) = self.duration {
            put_uint(out, d & 0xFF_FFFF_FFFF, 5);
        }
        out.push(self.upid.upid_type);
        out.push(
            u8::try_from(self.upid.data.len())
                .map_err(|_| Scte35Error::Invalid("segmentation_upid_length"))?,
        );
        out.extend_from_slice(&self.upid.data);
        out.push(self.type_id);
        out.push(self.segment_num);
        out.push(self.segments_expected);
        if let Some((n, e)) = self.sub_segment {
            out.push(n);
            out.push(e);
        }
        Ok(())
    }
}

/// `segmentation_type_id` values and their meaning.
pub mod segmentation_type {
    /// Program Start.
    pub const PROGRAM_START: u8 = 0x10;
    /// Program End.
    pub const PROGRAM_END: u8 = 0x11;
    /// Chapter Start.
    pub const CHAPTER_START: u8 = 0x20;
    /// Chapter End.
    pub const CHAPTER_END: u8 = 0x21;
    /// Break Start.
    pub const BREAK_START: u8 = 0x22;
    /// Break End.
    pub const BREAK_END: u8 = 0x23;
    /// Provider Advertisement Start.
    pub const PROVIDER_AD_START: u8 = 0x30;
    /// Provider Advertisement End.
    pub const PROVIDER_AD_END: u8 = 0x31;
    /// Distributor Advertisement Start.
    pub const DISTRIBUTOR_AD_START: u8 = 0x32;
    /// Distributor Advertisement End.
    pub const DISTRIBUTOR_AD_END: u8 = 0x33;
    /// Provider Placement Opportunity Start.
    pub const PROVIDER_PO_START: u8 = 0x34;
    /// Provider Placement Opportunity End.
    pub const PROVIDER_PO_END: u8 = 0x35;
    /// Distributor Placement Opportunity Start.
    pub const DISTRIBUTOR_PO_START: u8 = 0x36;
    /// Distributor Placement Opportunity End.
    pub const DISTRIBUTOR_PO_END: u8 = 0x37;

    /// Types that start an ad break (a `CUE-OUT`): break, advertisement, placement
    /// opportunity, overlay placement opportunity and ad block starts.
    #[must_use]
    pub fn is_out(t: u8) -> bool {
        matches!(
            t,
            0x22 | 0x30 | 0x32 | 0x34 | 0x36 | 0x38 | 0x3A | 0x44 | 0x46
        )
    }

    /// The end types that belong to [`is_out`].
    #[must_use]
    pub fn is_in(t: u8) -> bool {
        matches!(
            t,
            0x23 | 0x31 | 0x33 | 0x35 | 0x37 | 0x39 | 0x3B | 0x45 | 0x47
        )
    }

    /// Types with `sub_segment_num` and `sub_segments_expected`.
    #[must_use]
    pub fn has_sub_segments(t: u8) -> bool {
        matches!(t, 0x34 | 0x36 | 0x38 | 0x3A | 0x44 | 0x46)
    }
}

/// The name of a `segmentation_type_id` as SCTE 35 writes it.
#[must_use]
pub fn segmentation_type_name(t: u8) -> &'static str {
    match t {
        0x00 => "Not Indicated",
        0x01 => "Content Identification",
        0x02 => "Call Ad Server",
        0x10 => "Program Start",
        0x11 => "Program End",
        0x12 => "Program Early Termination",
        0x13 => "Program Breakaway",
        0x14 => "Program Resumption",
        0x15 => "Program Runover Planned",
        0x16 => "Program Runover Unplanned",
        0x17 => "Program Overlap Start",
        0x18 => "Program Blackout Override",
        0x19 => "Program Join",
        0x20 => "Chapter Start",
        0x21 => "Chapter End",
        0x22 => "Break Start",
        0x23 => "Break End",
        0x24 => "Opening Credit Start",
        0x25 => "Opening Credit End",
        0x26 => "Closing Credit Start",
        0x27 => "Closing Credit End",
        0x30 => "Provider Advertisement Start",
        0x31 => "Provider Advertisement End",
        0x32 => "Distributor Advertisement Start",
        0x33 => "Distributor Advertisement End",
        0x34 => "Provider Placement Opportunity Start",
        0x35 => "Provider Placement Opportunity End",
        0x36 => "Distributor Placement Opportunity Start",
        0x37 => "Distributor Placement Opportunity End",
        0x38 => "Provider Overlay Placement Opportunity Start",
        0x39 => "Provider Overlay Placement Opportunity End",
        0x3A => "Distributor Overlay Placement Opportunity Start",
        0x3B => "Distributor Overlay Placement Opportunity End",
        0x3C => "Provider Promo Start",
        0x3D => "Provider Promo End",
        0x3E => "Distributor Promo Start",
        0x3F => "Distributor Promo End",
        0x40 => "Unscheduled Event Start",
        0x41 => "Unscheduled Event End",
        0x42 => "Alternate Content Opportunity Start",
        0x43 => "Alternate Content Opportunity End",
        0x44 => "Provider Ad Block Start",
        0x45 => "Provider Ad Block End",
        0x46 => "Distributor Ad Block Start",
        0x47 => "Distributor Ad Block End",
        0x50 => "Network Start",
        0x51 => "Network End",
        _ => "Reserved",
    }
}

/// The name of a `segmentation_upid_type`.
#[must_use]
pub fn upid_type_name(t: u8) -> &'static str {
    match t {
        0x00 => "Not Used",
        0x01 => "User Defined",
        0x02 => "ISCI",
        0x03 => "Ad-ID",
        0x04 => "UMID",
        0x05 => "ISAN (deprecated)",
        0x06 => "ISAN",
        0x07 => "TID",
        0x08 => "TI",
        0x09 => "ADI",
        0x0A => "EIDR",
        0x0B => "ATSC Content Identifier",
        0x0C => "MPU",
        0x0D => "MID",
        0x0E => "ADS Information",
        0x0F => "URI",
        0x10 => "UUID",
        0x11 => "SCR",
        _ => "Reserved",
    }
}
