//! Decoding of sections into the JSON model of the custom tables.
//!
//! Decoding is lossless: a descriptor is only shown by type when encoding that typed form
//! gives back exactly the same bytes; anything else (an unknown tag, text in another
//! character table, reserved bits that are not set) stays a `generic` descriptor.

use gammity_ts::crc32_mpeg2;
use gammity_ts::section::section_length;
use gammity_ts::text::decode as decode_text;
use gammity_ts::{BcdDuration, UtcTime};

use super::encode::{encode_descriptor, short_with_crc};
use super::util::{code3_text, format_duration, format_time, to_hex};
use super::{CustomTableError, table_ids};
use crate::model::{
    AitApplicationDef, AitDef, AppNameDef, AppProfileDef, BatDef, CatDef, ContentEntryDef,
    DescriptorDef, EitDef, EitEventDef, ExtendedEventItemDef, GenericLongDef, GenericShortDef,
    HttpUrlDef, LanguageEntryDef, LcnEntryDef, LocalTimeOffsetRegionDef, NitDef, ParentalRatingDef,
    PatDef, PatProgram, PmtDef, PmtStreamDef, SdtDef, SdtServiceDef, ServiceListEntryDef, TableDef,
    TdtDef, TotDef, TransportStreamDef,
};

type Result<T> = std::result::Result<T, CustomTableError>;

fn err(path: impl Into<String>, message: impl Into<String>) -> CustomTableError {
    CustomTableError {
        path: path.into(),
        message: message.into(),
    }
}

/// Facts about one section, for the preview.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct DecodedSection {
    /// `table_id`.
    pub table_id: u8,
    /// `table_id_extension` (long sections).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_id_extension: Option<u16>,
    /// `section_number` (long sections).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_number: Option<u8>,
    /// `last_section_number` (long sections).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_section_number: Option<u8>,
    /// Total size in bytes.
    pub size: usize,
    /// The CRC (sections that carry one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc: Option<String>,
    /// The section in hexadecimal.
    pub hex: String,
}

/// Facts about each section.
#[must_use]
pub fn decode_sections(sections: &[Vec<u8>]) -> Vec<DecodedSection> {
    sections
        .iter()
        .map(|s| {
            let long = s.get(1).is_some_and(|b| b & 0x80 != 0) && s.len() >= 12;
            let crc = (long || s.first().copied().is_some_and(short_with_crc))
                .then(|| s.last_chunk::<4>())
                .flatten()
                .map(|c| format!("{:#010x}", u32::from_be_bytes(*c)));
            DecodedSection {
                table_id: s.first().copied().unwrap_or(0xFF),
                table_id_extension: long.then(|| u16::from_be_bytes([s[3], s[4]])),
                section_number: long.then(|| s[6]),
                last_section_number: long.then(|| s[7]),
                size: s.len(),
                crc,
                hex: to_hex(s),
            }
        })
        .collect()
}

/// Where descriptors are found: AIT descriptor tags below 0x40 have their own meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Mpeg,
    Ait,
}

/// A cursor over bytes.
struct Rd<'a> {
    data: &'a [u8],
    path: &'a str,
}

impl<'a> Rd<'a> {
    fn new(data: &'a [u8], path: &'a str) -> Self {
        Self { data, path }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self
            .data
            .split_at_checked(n)
            .ok_or_else(|| err(self.path, "ends before the data it announces"))?;
        self.data = b;
        Ok(a)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn len12(&mut self) -> Result<&'a [u8]> {
        let n = usize::from(self.u16()? & 0x0FFF);
        self.take(n)
    }

    fn text8(&mut self) -> Result<String> {
        let n = usize::from(self.u8()?);
        Ok(decode_text(self.take(n)?))
    }

    fn code3(&mut self) -> Result<String> {
        let b = self.take(3)?;
        Ok(code3_text([b[0], b[1], b[2]]))
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

fn time(bytes: &[u8]) -> Option<String> {
    let u = UtcTime(bytes.try_into().ok()?);
    u.to_unix().map(format_time)
}

fn bcd_value(bytes: &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for b in bytes {
        let (hi, lo) = (b >> 4, b & 0x0F);
        if hi > 9 || lo > 9 {
            return None;
        }
        v = v * 100 + u64::from(hi) * 10 + u64::from(lo);
    }
    Some(v)
}

/// 7 BCD digits of a symbol rate in 100 symbol/s steps (the last nibble is `FEC_inner`).
fn symbol_rate(b: &[u8]) -> Option<u64> {
    let last = b.get(3)? >> 4;
    if last > 9 {
        return None;
    }
    Some((bcd_value(b.get(..3)?)? * 10 + u64::from(last)) * 100)
}

fn bcd_minutes(b: [u8; 2]) -> Option<i16> {
    let h = bcd_value(&b[..1])?;
    let m = bcd_value(&b[1..])?;
    i16::try_from(h * 60 + m).ok()
}

/// Decodes one descriptor payload by type; `None` when the tag is not one of the typed
/// descriptors or the payload does not parse.
#[expect(clippy::too_many_lines, reason = "one arm per descriptor type")]
fn typed(tag: u8, data: &[u8], ctx: Ctx, pds: u32) -> Option<DescriptorDef> {
    let mut r = Rd::new(data, "");
    let d = match (ctx, tag) {
        (Ctx::Ait, 0x00) => {
            let n = usize::from(r.u8().ok()?);
            let mut pr = Rd::new(r.take(n).ok()?, "");
            let mut profiles = Vec::new();
            while !pr.is_empty() {
                let application_profile = pr.u16().ok()?;
                let v = pr.take(3).ok()?;
                profiles.push(AppProfileDef {
                    application_profile,
                    version: format!("{}.{}.{}", v[0], v[1], v[2]),
                });
            }
            let b = r.u8().ok()?;
            let application_priority = r.u8().ok()?;
            DescriptorDef::Application {
                profiles,
                service_bound: b & 0x80 != 0,
                visibility: (b >> 5) & 0x03,
                application_priority,
                transport_protocol_labels: r.data.to_vec(),
            }
        }
        (Ctx::Ait, 0x01) => {
            let mut names = Vec::new();
            while !r.is_empty() {
                names.push(AppNameDef {
                    language_code: r.code3().ok()?,
                    application_name: r.text8().ok()?,
                });
            }
            DescriptorDef::ApplicationName { names }
        }
        (Ctx::Ait, 0x02) => {
            let protocol_id = r.u16().ok()?;
            let transport_protocol_label = r.u8().ok()?;
            let mut urls = Vec::new();
            let selector = r.data;
            if protocol_id == 3 {
                while !r.is_empty() {
                    let n = usize::from(r.u8().ok()?);
                    let base = String::from_utf8(r.take(n).ok()?.to_vec()).ok()?;
                    let count = r.u8().ok()?;
                    let mut extensions = Vec::new();
                    for _ in 0..count {
                        let n = usize::from(r.u8().ok()?);
                        extensions.push(String::from_utf8(r.take(n).ok()?.to_vec()).ok()?);
                    }
                    urls.push(HttpUrlDef { base, extensions });
                }
            }
            DescriptorDef::TransportProtocol {
                protocol_id,
                transport_protocol_label,
                selector_bytes: if urls.is_empty() {
                    to_hex(selector)
                } else {
                    String::new()
                },
                urls,
            }
        }
        (Ctx::Ait, 0x15) => DescriptorDef::SimpleApplicationLocation {
            initial_path: String::from_utf8(data.to_vec()).ok()?,
        },
        (_, 0x05) => DescriptorDef::Registration {
            format_identifier: r.u32().ok()?,
            additional_identification_info: to_hex(r.data),
        },
        (_, 0x09) => DescriptorDef::Ca {
            ca_system_id: r.u16().ok()?,
            ca_pid: r.u16().ok()? & 0x1FFF,
            private_data: to_hex(r.data),
        },
        (_, 0x0A) => {
            let mut languages = Vec::new();
            while !r.is_empty() {
                languages.push(LanguageEntryDef {
                    code: r.code3().ok()?,
                    audio_type: r.u8().ok()?,
                });
            }
            DescriptorDef::Iso639Language { languages }
        }
        (_, 0x40) => DescriptorDef::NetworkName {
            network_name: decode_text(data),
        },
        (_, 0x41) => {
            let mut services = Vec::new();
            while !r.is_empty() {
                services.push(ServiceListEntryDef {
                    service_id: r.u16().ok()?,
                    service_type: r.u8().ok()?,
                });
            }
            DescriptorDef::ServiceList { services }
        }
        (_, 0x43) => {
            let b = r.take(11).ok()?;
            let flags = b[6];
            let modulation_system = (flags >> 2) & 0x01;
            DescriptorDef::SatelliteDeliverySystem {
                frequency: bcd_value(&b[..4])? * 10_000,
                orbital_position: {
                    let v = bcd_value(&b[4..6])?;
                    format!("{}.{}", v / 10, v % 10)
                },
                east: flags & 0x80 != 0,
                polarization: (flags >> 5) & 0x03,
                roll_off: if modulation_system == 1 {
                    (flags >> 3) & 0x03
                } else {
                    0
                },
                modulation_system,
                modulation_type: flags & 0x03,
                symbol_rate: symbol_rate(&b[7..11])?,
                fec_inner: b[10] & 0x0F,
            }
        }
        (_, 0x44) => {
            let b = r.take(11).ok()?;
            DescriptorDef::CableDeliverySystem {
                frequency: bcd_value(&b[..4])? * 100,
                fec_outer: b[5] & 0x0F,
                modulation: b[6],
                symbol_rate: symbol_rate(&b[7..11])?,
                fec_inner: b[10] & 0x0F,
            }
        }
        (_, 0x47) => DescriptorDef::BouquetName {
            bouquet_name: decode_text(data),
        },
        (_, 0x48) => DescriptorDef::Service {
            service_type: r.u8().ok()?,
            service_provider_name: r.text8().ok()?,
            service_name: r.text8().ok()?,
        },
        (_, 0x4D) => DescriptorDef::ShortEvent {
            language_code: r.code3().ok()?,
            event_name: r.text8().ok()?,
            text: r.text8().ok()?,
        },
        (_, 0x4E) => {
            let n = r.u8().ok()?;
            let language_code = r.code3().ok()?;
            let len = usize::from(r.u8().ok()?);
            let mut ir = Rd::new(r.take(len).ok()?, "");
            let mut items = Vec::new();
            while !ir.is_empty() {
                items.push(ExtendedEventItemDef {
                    description: ir.text8().ok()?,
                    name: ir.text8().ok()?,
                });
            }
            DescriptorDef::ExtendedEvent {
                descriptor_number: n >> 4,
                last_descriptor_number: n & 0x0F,
                language_code,
                items,
                text: r.text8().ok()?,
            }
        }
        (_, 0x50) => {
            let b = r.u8().ok()?;
            DescriptorDef::Component {
                stream_content_ext: b >> 4,
                stream_content: b & 0x0F,
                component_type: r.u8().ok()?,
                component_tag: r.u8().ok()?,
                language_code: r.code3().ok()?,
                text: decode_text(r.data),
            }
        }
        (_, 0x52) => DescriptorDef::StreamIdentifier {
            component_tag: r.u8().ok()?,
        },
        (_, 0x54) => {
            let mut contents = Vec::new();
            while !r.is_empty() {
                let n = r.u8().ok()?;
                contents.push(ContentEntryDef {
                    content_nibble_level_1: n >> 4,
                    content_nibble_level_2: n & 0x0F,
                    user_byte: r.u8().ok()?,
                });
            }
            DescriptorDef::Content { contents }
        }
        (_, 0x55) => {
            let mut countries = Vec::new();
            while !r.is_empty() {
                countries.push(ParentalRatingDef {
                    country_code: r.code3().ok()?,
                    rating: r.u8().ok()?,
                });
            }
            DescriptorDef::ParentalRating { countries }
        }
        (_, 0x58) => {
            let mut regions = Vec::new();
            while !r.is_empty() {
                let country_code = r.code3().ok()?;
                let b = r.u8().ok()?;
                let negative = b & 0x01 != 0;
                let sign = |v: i16| if negative { -v } else { v };
                let off = r.take(2).ok()?;
                let local = bcd_minutes([off[0], off[1]])?;
                let change = time(r.take(5).ok()?)?;
                let next = r.take(2).ok()?;
                let next = bcd_minutes([next[0], next[1]])?;
                regions.push(LocalTimeOffsetRegionDef {
                    country_code,
                    country_region_id: b >> 2,
                    local_time_offset: sign(local),
                    time_of_change: change,
                    next_time_offset: sign(next),
                });
            }
            DescriptorDef::LocalTimeOffset { regions }
        }
        (_, 0x5A) => {
            let b = r.take(11).ok()?;
            DescriptorDef::TerrestrialDeliverySystem {
                centre_frequency: u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])) * 10,
                bandwidth: b[4] >> 5,
                priority: b[4] & 0x10 != 0,
                time_slicing_indicator: b[4] & 0x08 != 0,
                mpe_fec_indicator: b[4] & 0x04 != 0,
                constellation: b[5] >> 6,
                hierarchy_information: (b[5] >> 3) & 0x07,
                code_rate_hp_stream: b[5] & 0x07,
                code_rate_lp_stream: b[6] >> 5,
                guard_interval: (b[6] >> 3) & 0x03,
                transmission_mode: (b[6] >> 1) & 0x03,
                other_frequency_flag: b[6] & 0x01 != 0,
            }
        }
        (_, 0x5F) => DescriptorDef::PrivateDataSpecifier {
            private_data_specifier: r.u32().ok()?,
        },
        (_, 0x66) => DescriptorDef::DataBroadcastId {
            data_broadcast_id: r.u16().ok()?,
            selector_bytes: to_hex(r.data),
        },
        (Ctx::Mpeg, 0x83) if pds == 0x28 => {
            let mut services = Vec::new();
            while !r.is_empty() {
                let service_id = r.u16().ok()?;
                let v = r.u16().ok()?;
                services.push(LcnEntryDef {
                    service_id,
                    logical_channel_number: v & 0x03FF,
                    visible_service: v & 0x8000 != 0,
                });
            }
            DescriptorDef::LogicalChannelNumber { services }
        }
        _ => return None,
    };
    Some(d)
}

/// Decodes a descriptor loop.
fn descriptors(bytes: &[u8], ctx: Ctx, path: &str) -> Result<Vec<DescriptorDef>> {
    let mut r = Rd::new(bytes, path);
    let mut out = Vec::new();
    let mut pds = 0u32;
    while !r.is_empty() {
        let tag = r.u8()?;
        let len = usize::from(r.u8()?);
        let data = r.take(len)?;
        let generic = DescriptorDef::Generic {
            tag,
            data: to_hex(data),
        };
        let mut raw = vec![tag, len as u8];
        raw.extend_from_slice(data);
        let d = typed(tag, data, ctx, pds)
            .filter(|d| encode_descriptor(d, "").is_ok_and(|e| e == raw))
            .unwrap_or(generic);
        if let DescriptorDef::PrivateDataSpecifier {
            private_data_specifier,
        } = d
        {
            pds = private_data_specifier;
        }
        out.push(d);
    }
    Ok(out)
}

/// The body of a long section (between `last_section_number` and the CRC), after checking
/// its length.
fn long_body(s: &[u8], i: usize) -> Result<&[u8]> {
    let path = format!("sections[{i}]");
    let len = section_length(s).ok_or_else(|| err(&path, "is too short"))?;
    if s.len() != 3 + len || s.len() < 12 {
        return Err(err(
            &path,
            "has a section_length that does not match its size",
        ));
    }
    Ok(&s[8..s.len() - 4])
}

/// Decodes the sections of one table into the JSON model. Sections of tables without a
/// model decode as `generic_long` or `generic_short`.
#[expect(clippy::too_many_lines, reason = "one arm per table type")]
pub fn decode_table(sections: &[Vec<u8>]) -> Result<TableDef> {
    let first = sections
        .first()
        .ok_or_else(|| err("sections", "there are none"))?;
    let table_id = *first
        .first()
        .ok_or_else(|| err("sections[0]", "is empty"))?;
    let long = first.get(1).is_some_and(|b| b & 0x80 != 0);
    if long {
        for (i, s) in sections.iter().enumerate() {
            let body_end = s.len().saturating_sub(4);
            if s.len() >= 12 && crc32_mpeg2(&s[..body_end]).to_be_bytes() != s[body_end..] {
                return Err(err(format!("sections[{i}]"), "has a wrong CRC"));
            }
        }
    }
    let ext = if long && first.len() >= 5 {
        u16::from_be_bytes([first[3], first[4]])
    } else {
        0
    };
    let bodies = || -> Result<Vec<&[u8]>> {
        sections
            .iter()
            .enumerate()
            .map(|(i, s)| long_body(s, i))
            .collect()
    };
    let def = match (long, table_id) {
        (true, table_ids::PAT) => {
            let mut t = PatDef {
                transport_stream_id: ext,
                network_pid: None,
                programs: Vec::new(),
            };
            for body in bodies()? {
                let mut r = Rd::new(body, "table.programs");
                while !r.is_empty() {
                    let n = r.u16()?;
                    let pid = r.u16()? & 0x1FFF;
                    if n == 0 {
                        t.network_pid = Some(pid);
                    } else {
                        t.programs.push(PatProgram {
                            program_number: n,
                            program_map_pid: pid,
                        });
                    }
                }
            }
            TableDef::Pat(t)
        }
        (true, table_ids::PMT) => {
            let body = bodies()?.into_iter().next().unwrap_or_default();
            let mut r = Rd::new(body, "table");
            let pcr_pid = r.u16()? & 0x1FFF;
            let descs = descriptors(r.len12()?, Ctx::Mpeg, "table.descriptors")?;
            let mut streams = Vec::new();
            while !r.is_empty() {
                let stream_type = r.u8()?;
                let elementary_pid = r.u16()? & 0x1FFF;
                let d = descriptors(r.len12()?, Ctx::Mpeg, "table.streams")?;
                streams.push(PmtStreamDef {
                    stream_type,
                    elementary_pid,
                    descriptors: d,
                });
            }
            TableDef::Pmt(PmtDef {
                program_number: ext,
                pcr_pid,
                descriptors: descs,
                streams,
            })
        }
        (true, table_ids::CAT) => {
            let mut descs = Vec::new();
            for body in bodies()? {
                descs.extend(descriptors(body, Ctx::Mpeg, "table.descriptors")?);
            }
            TableDef::Cat(CatDef { descriptors: descs })
        }
        (true, table_ids::NIT_ACTUAL | table_ids::NIT_OTHER | table_ids::BAT) => {
            let mut descs = Vec::new();
            let mut tss = Vec::new();
            for body in bodies()? {
                let mut r = Rd::new(body, "table");
                descs.extend(descriptors(r.len12()?, Ctx::Mpeg, "table.descriptors")?);
                let mut lr = Rd::new(r.len12()?, "table.transport_streams");
                while !lr.is_empty() {
                    let transport_stream_id = lr.u16()?;
                    let original_network_id = lr.u16()?;
                    let d = descriptors(lr.len12()?, Ctx::Mpeg, "table.transport_streams")?;
                    tss.push(TransportStreamDef {
                        transport_stream_id,
                        original_network_id,
                        descriptors: d,
                    });
                }
            }
            if table_id == table_ids::BAT {
                TableDef::Bat(BatDef {
                    bouquet_id: ext,
                    descriptors: descs,
                    transport_streams: tss,
                })
            } else {
                TableDef::Nit(NitDef {
                    actual: table_id == table_ids::NIT_ACTUAL,
                    network_id: ext,
                    descriptors: descs,
                    transport_streams: tss,
                })
            }
        }
        (true, table_ids::SDT_ACTUAL | table_ids::SDT_OTHER) => {
            let mut onid = 0;
            let mut services = Vec::new();
            for body in bodies()? {
                let mut r = Rd::new(body, "table");
                onid = r.u16()?;
                r.u8()?;
                while !r.is_empty() {
                    let service_id = r.u16()?;
                    let flags = r.u8()?;
                    let v = r.u16()?;
                    let d = descriptors(
                        r.take(usize::from(v & 0x0FFF))?,
                        Ctx::Mpeg,
                        "table.services",
                    )?;
                    services.push(SdtServiceDef {
                        service_id,
                        eit_schedule: flags & 0x02 != 0,
                        eit_present_following: flags & 0x01 != 0,
                        running_status: (v >> 13) as u8,
                        free_ca_mode: v & 0x1000 != 0,
                        descriptors: d,
                    });
                }
            }
            TableDef::Sdt(SdtDef {
                actual: table_id == table_ids::SDT_ACTUAL,
                transport_stream_id: ext,
                original_network_id: onid,
                services,
            })
        }
        (true, 0x4E..=0x6F) => {
            let mut t = EitDef {
                actual: matches!(table_id, 0x4E | 0x50..=0x5F),
                schedule: (table_id >= 0x50).then_some(table_id & 0x0F),
                service_id: ext,
                transport_stream_id: 0,
                original_network_id: 0,
                last_table_id: None,
                events: Vec::new(),
            };
            for body in bodies()? {
                let mut r = Rd::new(body, "table");
                t.transport_stream_id = r.u16()?;
                t.original_network_id = r.u16()?;
                r.u8()?;
                let last = r.u8()?;
                t.last_table_id = (last != table_id).then_some(last);
                while !r.is_empty() {
                    let event_id = r.u16()?;
                    let start = r.take(5)?;
                    let duration = r.take(3)?;
                    let v = r.u16()?;
                    let d =
                        descriptors(r.take(usize::from(v & 0x0FFF))?, Ctx::Mpeg, "table.events")?;
                    t.events.push(EitEventDef {
                        event_id,
                        start_time: time(start).unwrap_or_default(),
                        duration: BcdDuration([duration[0], duration[1], duration[2]])
                            .to_secs()
                            .map(format_duration)
                            .unwrap_or_default(),
                        running_status: (v >> 13) as u8,
                        free_ca_mode: v & 0x1000 != 0,
                        descriptors: d,
                    });
                }
            }
            TableDef::Eit(t)
        }
        (true, table_ids::AIT) => {
            let mut descs = Vec::new();
            let mut applications = Vec::new();
            for body in bodies()? {
                let mut r = Rd::new(body, "table");
                descs.extend(descriptors(r.len12()?, Ctx::Ait, "table.descriptors")?);
                let mut ar = Rd::new(r.len12()?, "table.applications");
                while !ar.is_empty() {
                    let organization_id = ar.u32()?;
                    let application_id = ar.u16()?;
                    let application_control_code = ar.u8()?;
                    let d = descriptors(ar.len12()?, Ctx::Ait, "table.applications")?;
                    applications.push(AitApplicationDef {
                        organization_id,
                        application_id,
                        application_control_code,
                        descriptors: d,
                    });
                }
            }
            TableDef::Ait(AitDef {
                application_type: ext & 0x7FFF,
                test_application_flag: ext & 0x8000 != 0,
                descriptors: descs,
                applications,
            })
        }
        (true, _) => TableDef::GenericLong(GenericLongDef {
            table_id,
            table_id_extension: ext,
            private_indicator: first[1] & 0x40 != 0,
            sections: bodies()?.into_iter().map(to_hex).collect(),
        }),
        (false, table_ids::TDT) if first.len() == 8 => TableDef::Tdt(TdtDef {
            utc_time: time(&first[3..8]),
        }),
        (false, table_ids::TOT) if first.len() >= 14 => {
            let body = &first[3..first.len() - 4];
            let mut r = Rd::new(body, "table");
            let utc_time = time(r.take(5)?);
            let descs = descriptors(r.len12()?, Ctx::Mpeg, "table.descriptors")?;
            TableDef::Tot(TotDef {
                utc_time,
                descriptors: descs,
            })
        }
        (false, _) => TableDef::GenericShort(GenericShortDef {
            table_id,
            private_indicator: first[1] & 0x40 != 0,
            payload: to_hex(first.get(3..).unwrap_or_default()),
        }),
    };
    Ok(def)
}
