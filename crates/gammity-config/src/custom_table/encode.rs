//! Encoding of custom tables into complete sections (CRC included).

use gammity_ts::crc32_mpeg2;
use gammity_ts::section::{LongSection, section_length};
use gammity_ts::text::{Charset, encode as encode_text, is_representable};
use gammity_ts::{BcdDuration, UtcTime};

use super::util::{code3, parse_base64, parse_duration, parse_hex, parse_time};
use super::{CustomTableError, MAX_PRIVATE_SECTION_LENGTH, MAX_SI_SECTION_LENGTH, table_ids};
use crate::model::{
    AitDef, BatDef, CatDef, CustomTable, DescriptorDef, EitDef, GenericLongDef, GenericShortDef,
    NitDef, PatDef, PmtDef, SdtDef, TableDef, TdtDef, TotDef, TransportStreamDef,
};

type Result<T> = std::result::Result<T, CustomTableError>;

fn err(path: impl Into<String>, message: impl Into<String>) -> CustomTableError {
    CustomTableError {
        path: path.into(),
        message: message.into(),
    }
}

/// Encodes text: in the default table (ISO 6937, no selector byte) when it can be, else in
/// UTF-8.
fn text(s: &str) -> Vec<u8> {
    if is_representable(s, Charset::Iso6937) {
        encode_text(s, Charset::Iso6937)
    } else {
        encode_text(s, Charset::Utf8)
    }
}

/// A length-prefixed text (8-bit length).
fn text8(out: &mut Vec<u8>, s: &str, path: &str) -> Result<()> {
    let bytes = text(s);
    let len = u8::try_from(bytes.len()).map_err(|_| {
        err(
            path,
            format!("is {} bytes long, at most 255 fit", bytes.len()),
        )
    })?;
    out.push(len);
    out.extend_from_slice(&bytes);
    Ok(())
}

fn hex(s: &str, path: &str) -> Result<Vec<u8>> {
    parse_hex(s).map_err(|e| err(path, e))
}

fn code(s: &str, path: &str) -> Result<[u8; 3]> {
    code3(s).map_err(|e| err(path, e))
}

fn utc(s: &str, path: &str) -> Result<UtcTime> {
    let unix = parse_time(s).map_err(|e| err(path, e))?;
    UtcTime::from_unix(unix)
        .ok_or_else(|| err(path, format!("{s:?} is outside the DVB time range")))
}

fn max(path: &str, value: u64, max: u64) -> Result<()> {
    if value > max {
        return Err(err(path, format!("{value} is larger than {max}")));
    }
    Ok(())
}

/// 8 BCD digits of `value` (which must be below 10^8).
fn bcd32(value: u64) -> u32 {
    let mut v = value;
    let mut out = 0u32;
    for i in 0..8 {
        out |= ((v % 10) as u32) << (4 * i);
        v /= 10;
    }
    out
}

/// BCD minutes of a local time offset (`hh mm`).
fn bcd_offset(minutes: u16) -> [u8; 2] {
    let h = minutes / 60;
    let m = minutes % 60;
    [
        (((h / 10) << 4) | (h % 10)) as u8,
        (((m / 10) << 4) | (m % 10)) as u8,
    ]
}

// ---------------------------------------------------------------------------------------
// Descriptors

/// Encodes one descriptor (tag, length, payload).
pub fn encode_descriptor(d: &DescriptorDef, path: &str) -> Result<Vec<u8>> {
    let (tag, payload) = descriptor_payload(d, path)?;
    let len = u8::try_from(payload.len()).map_err(|_| {
        err(
            path,
            format!(
                "the descriptor payload is {} bytes, at most 255 fit",
                payload.len()
            ),
        )
    })?;
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push(tag);
    out.push(len);
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Encodes a descriptor loop.
pub fn encode_descriptors(list: &[DescriptorDef], path: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (i, d) in list.iter().enumerate() {
        out.extend(encode_descriptor(d, &format!("{path}[{i}]"))?);
    }
    Ok(out)
}

#[expect(clippy::too_many_lines, reason = "one arm per descriptor type")]
fn descriptor_payload(d: &DescriptorDef, path: &str) -> Result<(u8, Vec<u8>)> {
    let mut p = Vec::new();
    let tag = match d {
        DescriptorDef::Generic { tag, data } => {
            p = hex(data, &format!("{path}.data"))?;
            *tag
        }
        DescriptorDef::Registration {
            format_identifier,
            additional_identification_info,
        } => {
            p.extend_from_slice(&format_identifier.to_be_bytes());
            p.extend(hex(
                additional_identification_info,
                &format!("{path}.additional_identification_info"),
            )?);
            0x05
        }
        DescriptorDef::Ca {
            ca_system_id,
            ca_pid,
            private_data,
        } => {
            max(&format!("{path}.ca_pid"), (*ca_pid).into(), 0x1FFF)?;
            p.extend_from_slice(&ca_system_id.to_be_bytes());
            p.extend_from_slice(&(0xE000 | ca_pid).to_be_bytes());
            p.extend(hex(private_data, &format!("{path}.private_data"))?);
            0x09
        }
        DescriptorDef::Iso639Language { languages } => {
            for (i, l) in languages.iter().enumerate() {
                p.extend_from_slice(&code(&l.code, &format!("{path}.languages[{i}].code"))?);
                p.push(l.audio_type);
            }
            0x0A
        }
        DescriptorDef::NetworkName { network_name } => {
            p = text(network_name);
            0x40
        }
        DescriptorDef::ServiceList { services } => {
            for s in services {
                p.extend_from_slice(&s.service_id.to_be_bytes());
                p.push(s.service_type);
            }
            0x41
        }
        DescriptorDef::SatelliteDeliverySystem {
            frequency,
            orbital_position,
            east,
            polarization,
            roll_off,
            modulation_system,
            modulation_type,
            symbol_rate,
            fec_inner,
        } => {
            let freq = frequency / 10_000;
            max(&format!("{path}.frequency"), freq, 99_999_999)?;
            let pos = parse_orbital(orbital_position).ok_or_else(|| {
                err(
                    format!("{path}.orbital_position"),
                    format!("{orbital_position:?} is not a position such as 19.2 (0.0..359.9)"),
                )
            })?;
            let sr = symbol_rate / 100;
            max(&format!("{path}.symbol_rate"), sr, 9_999_999)?;
            max(&format!("{path}.polarization"), (*polarization).into(), 3)?;
            max(&format!("{path}.roll_off"), (*roll_off).into(), 3)?;
            max(
                &format!("{path}.modulation_system"),
                (*modulation_system).into(),
                1,
            )?;
            max(
                &format!("{path}.modulation_type"),
                (*modulation_type).into(),
                3,
            )?;
            max(&format!("{path}.fec_inner"), (*fec_inner).into(), 15)?;
            p.extend_from_slice(&bcd32(freq).to_be_bytes());
            p.extend_from_slice(&(bcd32(u64::from(pos)) as u16).to_be_bytes());
            p.push(
                (u8::from(*east) << 7)
                    | (polarization << 5)
                    | (if *modulation_system == 1 {
                        roll_off << 3
                    } else {
                        0
                    })
                    | (modulation_system << 2)
                    | modulation_type,
            );
            let sr_bcd = bcd32(sr) << 4 | u32::from(*fec_inner);
            p.extend_from_slice(&sr_bcd.to_be_bytes());
            0x43
        }
        DescriptorDef::CableDeliverySystem {
            frequency,
            fec_outer,
            modulation,
            symbol_rate,
            fec_inner,
        } => {
            let freq = frequency / 100;
            max(&format!("{path}.frequency"), freq, 99_999_999)?;
            let sr = symbol_rate / 100;
            max(&format!("{path}.symbol_rate"), sr, 9_999_999)?;
            max(&format!("{path}.fec_outer"), (*fec_outer).into(), 15)?;
            max(&format!("{path}.fec_inner"), (*fec_inner).into(), 15)?;
            p.extend_from_slice(&bcd32(freq).to_be_bytes());
            p.extend_from_slice(&(0xFFF0 | u16::from(*fec_outer)).to_be_bytes());
            p.push(*modulation);
            let sr_bcd = bcd32(sr) << 4 | u32::from(*fec_inner);
            p.extend_from_slice(&sr_bcd.to_be_bytes());
            0x44
        }
        DescriptorDef::BouquetName { bouquet_name } => {
            p = text(bouquet_name);
            0x47
        }
        DescriptorDef::Service {
            service_type,
            service_provider_name,
            service_name,
        } => {
            p.push(*service_type);
            text8(
                &mut p,
                service_provider_name,
                &format!("{path}.service_provider_name"),
            )?;
            text8(&mut p, service_name, &format!("{path}.service_name"))?;
            0x48
        }
        DescriptorDef::ShortEvent {
            language_code,
            event_name,
            text: t,
        } => {
            p.extend_from_slice(&code(language_code, &format!("{path}.language_code"))?);
            text8(&mut p, event_name, &format!("{path}.event_name"))?;
            text8(&mut p, t, &format!("{path}.text"))?;
            0x4D
        }
        DescriptorDef::ExtendedEvent {
            descriptor_number,
            last_descriptor_number,
            language_code,
            items,
            text: t,
        } => {
            max(
                &format!("{path}.descriptor_number"),
                (*descriptor_number).into(),
                15,
            )?;
            max(
                &format!("{path}.last_descriptor_number"),
                (*last_descriptor_number).into(),
                15,
            )?;
            p.push(descriptor_number << 4 | last_descriptor_number);
            p.extend_from_slice(&code(language_code, &format!("{path}.language_code"))?);
            let mut list = Vec::new();
            for (i, item) in items.iter().enumerate() {
                text8(
                    &mut list,
                    &item.description,
                    &format!("{path}.items[{i}].description"),
                )?;
                text8(&mut list, &item.name, &format!("{path}.items[{i}].name"))?;
            }
            let len = u8::try_from(list.len())
                .map_err(|_| err(format!("{path}.items"), "are too long for one descriptor"))?;
            p.push(len);
            p.extend(list);
            text8(&mut p, t, &format!("{path}.text"))?;
            0x4E
        }
        DescriptorDef::Component {
            stream_content_ext,
            stream_content,
            component_type,
            component_tag,
            language_code,
            text: t,
        } => {
            max(
                &format!("{path}.stream_content_ext"),
                (*stream_content_ext).into(),
                15,
            )?;
            max(
                &format!("{path}.stream_content"),
                (*stream_content).into(),
                15,
            )?;
            p.push(stream_content_ext << 4 | stream_content);
            p.push(*component_type);
            p.push(*component_tag);
            p.extend_from_slice(&code(language_code, &format!("{path}.language_code"))?);
            p.extend(text(t));
            0x50
        }
        DescriptorDef::StreamIdentifier { component_tag } => {
            p.push(*component_tag);
            0x52
        }
        DescriptorDef::Content { contents } => {
            for (i, c) in contents.iter().enumerate() {
                let base = format!("{path}.contents[{i}]");
                max(
                    &format!("{base}.content_nibble_level_1"),
                    c.content_nibble_level_1.into(),
                    15,
                )?;
                max(
                    &format!("{base}.content_nibble_level_2"),
                    c.content_nibble_level_2.into(),
                    15,
                )?;
                p.push(c.content_nibble_level_1 << 4 | c.content_nibble_level_2);
                p.push(c.user_byte);
            }
            0x54
        }
        DescriptorDef::ParentalRating { countries } => {
            for (i, c) in countries.iter().enumerate() {
                p.extend_from_slice(&code(
                    &c.country_code,
                    &format!("{path}.countries[{i}].country_code"),
                )?);
                p.push(c.rating);
            }
            0x55
        }
        DescriptorDef::LocalTimeOffset { regions } => {
            for (i, r) in regions.iter().enumerate() {
                let base = format!("{path}.regions[{i}]");
                p.extend_from_slice(&code(&r.country_code, &format!("{base}.country_code"))?);
                max(
                    &format!("{base}.country_region_id"),
                    r.country_region_id.into(),
                    63,
                )?;
                let polarity = r.local_time_offset < 0;
                p.push(r.country_region_id << 2 | 0x02 | u8::from(polarity));
                for (name, v) in [
                    ("local_time_offset", r.local_time_offset),
                    ("next_time_offset", r.next_time_offset),
                ] {
                    if v.unsigned_abs() > 99 * 60 + 59 {
                        return Err(err(
                            format!("{base}.{name}"),
                            format!("{v} minutes is out of range"),
                        ));
                    }
                }
                p.extend_from_slice(&bcd_offset(r.local_time_offset.unsigned_abs()));
                p.extend_from_slice(&utc(&r.time_of_change, &format!("{base}.time_of_change"))?.0);
                p.extend_from_slice(&bcd_offset(r.next_time_offset.unsigned_abs()));
            }
            0x58
        }
        DescriptorDef::TerrestrialDeliverySystem {
            centre_frequency,
            bandwidth,
            priority,
            time_slicing_indicator,
            mpe_fec_indicator,
            constellation,
            hierarchy_information,
            code_rate_hp_stream,
            code_rate_lp_stream,
            guard_interval,
            transmission_mode,
            other_frequency_flag,
        } => {
            let f = centre_frequency / 10;
            max(&format!("{path}.centre_frequency"), f, u64::from(u32::MAX))?;
            max(&format!("{path}.bandwidth"), (*bandwidth).into(), 7)?;
            max(&format!("{path}.constellation"), (*constellation).into(), 3)?;
            max(
                &format!("{path}.hierarchy_information"),
                (*hierarchy_information).into(),
                7,
            )?;
            max(
                &format!("{path}.code_rate_hp_stream"),
                (*code_rate_hp_stream).into(),
                7,
            )?;
            max(
                &format!("{path}.code_rate_lp_stream"),
                (*code_rate_lp_stream).into(),
                7,
            )?;
            max(
                &format!("{path}.guard_interval"),
                (*guard_interval).into(),
                3,
            )?;
            max(
                &format!("{path}.transmission_mode"),
                (*transmission_mode).into(),
                3,
            )?;
            p.extend_from_slice(&(f as u32).to_be_bytes());
            p.push(
                bandwidth << 5
                    | u8::from(*priority) << 4
                    | u8::from(*time_slicing_indicator) << 3
                    | u8::from(*mpe_fec_indicator) << 2
                    | 0x03,
            );
            p.push(constellation << 6 | hierarchy_information << 3 | code_rate_hp_stream);
            p.push(
                code_rate_lp_stream << 5
                    | guard_interval << 3
                    | transmission_mode << 1
                    | u8::from(*other_frequency_flag),
            );
            p.extend_from_slice(&[0xFF; 4]);
            0x5A
        }
        DescriptorDef::PrivateDataSpecifier {
            private_data_specifier,
        } => {
            p.extend_from_slice(&private_data_specifier.to_be_bytes());
            0x5F
        }
        DescriptorDef::DataBroadcastId {
            data_broadcast_id,
            selector_bytes,
        } => {
            p.extend_from_slice(&data_broadcast_id.to_be_bytes());
            p.extend(hex(selector_bytes, &format!("{path}.selector_bytes"))?);
            0x66
        }
        DescriptorDef::LogicalChannelNumber { services } => {
            for (i, s) in services.iter().enumerate() {
                max(
                    &format!("{path}.services[{i}].logical_channel_number"),
                    s.logical_channel_number.into(),
                    1023,
                )?;
                p.extend_from_slice(&s.service_id.to_be_bytes());
                let v = u16::from(s.visible_service) << 15 | 0x7C00 | s.logical_channel_number;
                p.extend_from_slice(&v.to_be_bytes());
            }
            0x83
        }
        DescriptorDef::Application {
            profiles,
            service_bound,
            visibility,
            application_priority,
            transport_protocol_labels,
        } => {
            max(&format!("{path}.visibility"), (*visibility).into(), 3)?;
            let mut list = Vec::new();
            for (i, prof) in profiles.iter().enumerate() {
                let v = parse_version(&prof.version).ok_or_else(|| {
                    err(
                        format!("{path}.profiles[{i}].version"),
                        format!("{:?} is not a version such as 1.1.1", prof.version),
                    )
                })?;
                list.extend_from_slice(&prof.application_profile.to_be_bytes());
                list.extend_from_slice(&v);
            }
            let len = u8::try_from(list.len())
                .map_err(|_| err(format!("{path}.profiles"), "are too many"))?;
            p.push(len);
            p.extend(list);
            p.push(u8::from(*service_bound) << 7 | visibility << 5 | 0x1F);
            p.push(*application_priority);
            p.extend_from_slice(transport_protocol_labels);
            0x00
        }
        DescriptorDef::ApplicationName { names } => {
            for (i, n) in names.iter().enumerate() {
                p.extend_from_slice(&code(
                    &n.language_code,
                    &format!("{path}.names[{i}].language_code"),
                )?);
                text8(
                    &mut p,
                    &n.application_name,
                    &format!("{path}.names[{i}].application_name"),
                )?;
            }
            0x01
        }
        DescriptorDef::TransportProtocol {
            protocol_id,
            transport_protocol_label,
            urls,
            selector_bytes,
        } => {
            p.extend_from_slice(&protocol_id.to_be_bytes());
            p.push(*transport_protocol_label);
            if *protocol_id == 3 && !urls.is_empty() {
                for (i, u) in urls.iter().enumerate() {
                    let base = format!("{path}.urls[{i}]");
                    raw8(&mut p, u.base.as_bytes(), &format!("{base}.base"))?;
                    let n = u8::try_from(u.extensions.len())
                        .map_err(|_| err(format!("{base}.extensions"), "are too many"))?;
                    p.push(n);
                    for (k, e) in u.extensions.iter().enumerate() {
                        raw8(&mut p, e.as_bytes(), &format!("{base}.extensions[{k}]"))?;
                    }
                }
            } else {
                p.extend(hex(selector_bytes, &format!("{path}.selector_bytes"))?);
            }
            0x02
        }
        DescriptorDef::SimpleApplicationLocation { initial_path } => {
            p.extend_from_slice(initial_path.as_bytes());
            0x15
        }
    };
    Ok((tag, p))
}

/// A length-prefixed byte string (URLs in AIT descriptors are not DVB text).
fn raw8(out: &mut Vec<u8>, bytes: &[u8], path: &str) -> Result<()> {
    let len = u8::try_from(bytes.len()).map_err(|_| {
        err(
            path,
            format!("is {} bytes long, at most 255 fit", bytes.len()),
        )
    })?;
    out.push(len);
    out.extend_from_slice(bytes);
    Ok(())
}

/// `major.minor.micro` as three bytes.
pub(super) fn parse_version(s: &str) -> Option<[u8; 3]> {
    let mut it = s.trim().split('.').map(|p| p.parse::<u8>().ok());
    let v = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(v)
}

/// Orbital position text (`19.2`) in tenths of a degree.
pub(super) fn parse_orbital(s: &str) -> Option<u16> {
    let (whole, frac) = s.trim().split_once('.').unwrap_or((s.trim(), "0"));
    if frac.len() != 1 {
        return None;
    }
    let w: u16 = whole.parse().ok()?;
    let f: u16 = frac.parse().ok()?;
    let v = w.checked_mul(10)?.checked_add(f)?;
    (v <= 3599).then_some(v)
}

// ---------------------------------------------------------------------------------------
// Sections

/// Header fields of the long sections of one table.
struct LongHeader {
    table_id: u8,
    private: bool,
    extension: u16,
    /// Largest `section_length`.
    max_len: usize,
}

/// Writes the long sections of `bodies` (one per section) with numbering and CRCs.
fn finish_long(h: &LongHeader, bodies: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
    let last = u8::try_from(bodies.len().saturating_sub(1)).map_err(|_| {
        err(
            "table",
            format!("needs {} sections, at most 256 fit", bodies.len()),
        )
    })?;
    bodies
        .iter()
        .zip(0u8..)
        .map(|(body, n)| {
            let mut out = Vec::with_capacity(body.len() + 12);
            LongSection {
                table_id: h.table_id,
                private_indicator: h.private,
                table_id_extension: h.extension,
                version: 0,
                current_next: true,
                section_number: n,
                last_section_number: last,
                body,
            }
            .write(h.max_len, &mut out)
            .map_err(|e| err("table", format!("section {n}: {e}")))?;
            Ok(out)
        })
        .collect()
}

/// Bytes of a long section around its body (header after `section_length` plus CRC).
const LONG_OVERHEAD: usize = 5 + 4;

/// Splits a table of the shape `[12-bit loop of descriptors][12-bit loop of items]` (NIT,
/// BAT, AIT) over sections. `fixed` is written at the start of every section body.
fn two_loop_bodies(
    fixed: &[u8],
    descriptors: &[Vec<u8>],
    items: &[Vec<u8>],
    max_len: usize,
    path: &str,
) -> Result<Vec<Vec<u8>>> {
    let room = max_len - LONG_OVERHEAD - fixed.len() - 4;
    let mut bodies = Vec::new();
    let (mut d, mut i) = (0usize, 0usize);
    loop {
        let mut used = 0usize;
        let d_start = d;
        while let Some(desc) = descriptors.get(d) {
            if used + desc.len() > room {
                break;
            }
            used += desc.len();
            d += 1;
        }
        if d == d_start && d < descriptors.len() {
            return Err(err(path, "a descriptor does not fit in a section"));
        }
        let i_start = i;
        if d == descriptors.len() {
            while let Some(item) = items.get(i) {
                if used + item.len() > room {
                    break;
                }
                used += item.len();
                i += 1;
            }
            if i == i_start && i < items.len() && d == d_start {
                return Err(err(path, "an entry does not fit in a section"));
            }
        }
        let desc: Vec<u8> = descriptors[d_start..d].concat();
        let list: Vec<u8> = items[i_start..i].concat();
        let mut body = fixed.to_vec();
        body.extend_from_slice(&(0xF000 | desc.len() as u16).to_be_bytes());
        body.extend(desc);
        body.extend_from_slice(&(0xF000 | list.len() as u16).to_be_bytes());
        body.extend(list);
        bodies.push(body);
        if d == descriptors.len() && i == items.len() {
            return Ok(bodies);
        }
    }
}

/// Splits `prefix + items` over sections (PAT, SDT, CAT, EIT schedule).
fn item_bodies(
    prefix: &[u8],
    items: &[Vec<u8>],
    max_len: usize,
    path: &str,
) -> Result<Vec<Vec<u8>>> {
    let room = max_len - LONG_OVERHEAD - prefix.len();
    let mut bodies = Vec::new();
    let mut body = prefix.to_vec();
    for item in items {
        if item.len() > room {
            return Err(err(path, "an entry does not fit in a section"));
        }
        if body.len() + item.len() > max_len - LONG_OVERHEAD {
            bodies.push(std::mem::replace(&mut body, prefix.to_vec()));
        }
        body.extend_from_slice(item);
    }
    bodies.push(body);
    Ok(bodies)
}

/// Splits each descriptor list into encoded descriptors.
fn descriptor_list(list: &[DescriptorDef], path: &str) -> Result<Vec<Vec<u8>>> {
    list.iter()
        .enumerate()
        .map(|(i, d)| encode_descriptor(d, &format!("{path}[{i}]")))
        .collect()
}

/// A 12-bit descriptor loop with its length field (`0xF000 | len`).
fn loop12(list: &[DescriptorDef], path: &str) -> Result<Vec<u8>> {
    let bytes = encode_descriptors(list, path)?;
    if bytes.len() > 0x0FFF {
        return Err(err(path, "are too long for one descriptor loop"));
    }
    let mut out = (0xF000 | bytes.len() as u16).to_be_bytes().to_vec();
    out.extend(bytes);
    Ok(out)
}

fn pat(t: &PatDef) -> Result<Vec<Vec<u8>>> {
    let mut items = Vec::new();
    if let Some(pid) = t.network_pid {
        max("table.network_pid", pid.into(), 0x1FFF)?;
        items.push([0, 0, (0xE0 | (pid >> 8)) as u8, pid as u8].to_vec());
    }
    for (i, p) in t.programs.iter().enumerate() {
        max(
            &format!("table.programs[{i}].program_map_pid"),
            p.program_map_pid.into(),
            0x1FFF,
        )?;
        let mut e = p.program_number.to_be_bytes().to_vec();
        e.extend_from_slice(&(0xE000 | p.program_map_pid).to_be_bytes());
        items.push(e);
    }
    let h = LongHeader {
        table_id: table_ids::PAT,
        private: false,
        extension: t.transport_stream_id,
        max_len: MAX_SI_SECTION_LENGTH,
    };
    finish_long(&h, &item_bodies(&[], &items, h.max_len, "table.programs")?)
}

fn pmt(t: &PmtDef) -> Result<Vec<Vec<u8>>> {
    max("table.pcr_pid", t.pcr_pid.into(), 0x1FFF)?;
    let mut body = (0xE000 | t.pcr_pid).to_be_bytes().to_vec();
    body.extend(loop12(&t.descriptors, "table.descriptors")?);
    for (i, s) in t.streams.iter().enumerate() {
        let base = format!("table.streams[{i}]");
        max(
            &format!("{base}.elementary_pid"),
            s.elementary_pid.into(),
            0x1FFF,
        )?;
        body.push(s.stream_type);
        body.extend_from_slice(&(0xE000 | s.elementary_pid).to_be_bytes());
        body.extend(loop12(&s.descriptors, &format!("{base}.descriptors"))?);
    }
    if body.len() + LONG_OVERHEAD > MAX_SI_SECTION_LENGTH {
        return Err(err(
            "table",
            format!(
                "the PMT needs {} bytes, one section holds at most {MAX_SI_SECTION_LENGTH}",
                body.len() + LONG_OVERHEAD
            ),
        ));
    }
    finish_long(
        &LongHeader {
            table_id: table_ids::PMT,
            private: false,
            extension: t.program_number,
            max_len: MAX_SI_SECTION_LENGTH,
        },
        &[body],
    )
}

fn cat(t: &CatDef) -> Result<Vec<Vec<u8>>> {
    let items = descriptor_list(&t.descriptors, "table.descriptors")?;
    let h = LongHeader {
        table_id: table_ids::CAT,
        private: false,
        extension: 0xFFFF,
        max_len: MAX_SI_SECTION_LENGTH,
    };
    finish_long(
        &h,
        &item_bodies(&[], &items, h.max_len, "table.descriptors")?,
    )
}

fn transport_streams(list: &[TransportStreamDef]) -> Result<Vec<Vec<u8>>> {
    list.iter()
        .enumerate()
        .map(|(i, ts)| {
            let mut e = ts.transport_stream_id.to_be_bytes().to_vec();
            e.extend_from_slice(&ts.original_network_id.to_be_bytes());
            e.extend(loop12(
                &ts.descriptors,
                &format!("table.transport_streams[{i}].descriptors"),
            )?);
            Ok(e)
        })
        .collect()
}

fn nit_like(
    table_id: u8,
    extension: u16,
    descriptors: &[DescriptorDef],
    tss: &[TransportStreamDef],
) -> Result<Vec<Vec<u8>>> {
    let h = LongHeader {
        table_id,
        private: true,
        extension,
        max_len: MAX_SI_SECTION_LENGTH,
    };
    let descs = descriptor_list(descriptors, "table.descriptors")?;
    let items = transport_streams(tss)?;
    finish_long(
        &h,
        &two_loop_bodies(&[], &descs, &items, h.max_len, "table")?,
    )
}

fn nit(t: &NitDef) -> Result<Vec<Vec<u8>>> {
    let id = if t.actual {
        table_ids::NIT_ACTUAL
    } else {
        table_ids::NIT_OTHER
    };
    nit_like(id, t.network_id, &t.descriptors, &t.transport_streams)
}

fn bat(t: &BatDef) -> Result<Vec<Vec<u8>>> {
    nit_like(
        table_ids::BAT,
        t.bouquet_id,
        &t.descriptors,
        &t.transport_streams,
    )
}

fn sdt(t: &SdtDef) -> Result<Vec<Vec<u8>>> {
    let mut items = Vec::new();
    for (i, s) in t.services.iter().enumerate() {
        let base = format!("table.services[{i}]");
        max(
            &format!("{base}.running_status"),
            s.running_status.into(),
            7,
        )?;
        let descs = encode_descriptors(&s.descriptors, &format!("{base}.descriptors"))?;
        if descs.len() > 0x0FFF {
            return Err(err(format!("{base}.descriptors"), "are too long"));
        }
        let mut e = s.service_id.to_be_bytes().to_vec();
        e.push(0xFC | u8::from(s.eit_schedule) << 1 | u8::from(s.eit_present_following));
        let flags = u16::from(s.running_status) << 13 | u16::from(s.free_ca_mode) << 12;
        e.extend_from_slice(&(flags | descs.len() as u16).to_be_bytes());
        e.extend(descs);
        items.push(e);
    }
    let mut prefix = t.original_network_id.to_be_bytes().to_vec();
    prefix.push(0xFF);
    let h = LongHeader {
        table_id: if t.actual {
            table_ids::SDT_ACTUAL
        } else {
            table_ids::SDT_OTHER
        },
        private: true,
        extension: t.transport_stream_id,
        max_len: MAX_SI_SECTION_LENGTH,
    };
    finish_long(
        &h,
        &item_bodies(&prefix, &items, h.max_len, "table.services")?,
    )
}

/// The `table_id` of an EIT definition.
pub(super) fn eit_table_id(t: &EitDef) -> u8 {
    match (t.schedule, t.actual) {
        (None, true) => table_ids::EIT_PF_ACTUAL,
        (None, false) => table_ids::EIT_PF_OTHER,
        (Some(i), true) => table_ids::EIT_SCHEDULE_ACTUAL + (i & 0x0F),
        (Some(i), false) => table_ids::EIT_SCHEDULE_OTHER + (i & 0x0F),
    }
}

fn eit(t: &EitDef) -> Result<Vec<Vec<u8>>> {
    if t.schedule.is_some_and(|i| i > 15) {
        return Err(err("table.schedule", "must be 0..15"));
    }
    let table_id = eit_table_id(t);
    let mut events = Vec::new();
    for (i, e) in t.events.iter().enumerate() {
        let base = format!("table.events[{i}]");
        max(
            &format!("{base}.running_status"),
            e.running_status.into(),
            7,
        )?;
        let start = utc(&e.start_time, &format!("{base}.start_time"))?;
        let duration =
            parse_duration(&e.duration).map_err(|m| err(format!("{base}.duration"), m))?;
        let descs = encode_descriptors(&e.descriptors, &format!("{base}.descriptors"))?;
        if descs.len() > 0x0FFF {
            return Err(err(format!("{base}.descriptors"), "are too long"));
        }
        let mut b = e.event_id.to_be_bytes().to_vec();
        b.extend_from_slice(&start.0);
        b.extend_from_slice(&BcdDuration::from_secs(duration).0);
        let flags = u16::from(e.running_status) << 13 | u16::from(e.free_ca_mode) << 12;
        b.extend_from_slice(&(flags | descs.len() as u16).to_be_bytes());
        b.extend(descs);
        events.push(b);
    }
    let max_len = MAX_PRIVATE_SECTION_LENGTH;
    let prefix_without_flags = {
        let mut p = t.transport_stream_id.to_be_bytes().to_vec();
        p.extend_from_slice(&t.original_network_id.to_be_bytes());
        p
    };
    let last_table_id = t.last_table_id.unwrap_or(table_id);
    let mut bodies = if t.schedule.is_none() {
        if events.len() > 2 {
            return Err(err(
                "table.events",
                "a present/following EIT has at most two events (present, then following)",
            ));
        }
        let mut b: Vec<Vec<u8>> = events
            .iter()
            .map(|e| {
                let mut body = prefix_without_flags.clone();
                body.extend_from_slice(&[0, last_table_id]);
                body.extend_from_slice(e);
                body
            })
            .collect();
        if b.is_empty() {
            let mut body = prefix_without_flags;
            body.extend_from_slice(&[0, last_table_id]);
            b.push(body);
        }
        if let Some(too_long) = b.iter().find(|b| b.len() + LONG_OVERHEAD > max_len) {
            return Err(err(
                "table.events",
                format!(
                    "an event needs {} bytes, too long for a section",
                    too_long.len()
                ),
            ));
        }
        b
    } else {
        let mut prefix = prefix_without_flags;
        prefix.extend_from_slice(&[0, last_table_id]);
        item_bodies(&prefix, &events, max_len, "table.events")?
    };
    // segment_last_section_number: the sections form one segment.
    let last = u8::try_from(bodies.len().saturating_sub(1)).unwrap_or(u8::MAX);
    for b in &mut bodies {
        b[4] = last;
    }
    finish_long(
        &LongHeader {
            table_id,
            private: true,
            extension: t.service_id,
            max_len,
        },
        &bodies,
    )
}

/// The UTC time of a TDT or TOT, or the current time when it is left empty.
fn utc_or_now(value: Option<&str>) -> Result<UtcTime> {
    match value {
        Some(v) => utc(v, "table.utc_time"),
        None => {
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
            UtcTime::from_unix(unix)
                .ok_or_else(|| err("table.utc_time", "the clock is out of range"))
        }
    }
}

fn tdt(t: &TdtDef) -> Result<Vec<Vec<u8>>> {
    let u = utc_or_now(t.utc_time.as_deref())?;
    let mut s = vec![table_ids::TDT, 0x70, 0x05];
    s.extend_from_slice(&u.0);
    Ok(vec![s])
}

fn tot(t: &TotDef) -> Result<Vec<Vec<u8>>> {
    let u = utc_or_now(t.utc_time.as_deref())?;
    let descs = loop12(&t.descriptors, "table.descriptors")?;
    let len = 5 + descs.len() + 4;
    if len > MAX_SI_SECTION_LENGTH {
        return Err(err("table.descriptors", "are too long for a TOT section"));
    }
    let mut s = vec![table_ids::TOT, 0x70 | (len >> 8) as u8, len as u8];
    s.extend_from_slice(&u.0);
    s.extend(descs);
    let crc = crc32_mpeg2(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    Ok(vec![s])
}

fn ait(t: &AitDef) -> Result<Vec<Vec<u8>>> {
    max("table.application_type", t.application_type.into(), 0x7FFF)?;
    let descs = descriptor_list(&t.descriptors, "table.descriptors")?;
    let mut apps = Vec::new();
    for (i, a) in t.applications.iter().enumerate() {
        let mut e = a.organization_id.to_be_bytes().to_vec();
        e.extend_from_slice(&a.application_id.to_be_bytes());
        e.push(a.application_control_code);
        e.extend(loop12(
            &a.descriptors,
            &format!("table.applications[{i}].descriptors"),
        )?);
        apps.push(e);
    }
    let h = LongHeader {
        table_id: table_ids::AIT,
        private: true,
        extension: u16::from(t.test_application_flag) << 15 | t.application_type,
        max_len: MAX_SI_SECTION_LENGTH,
    };
    finish_long(
        &h,
        &two_loop_bodies(&[], &descs, &apps, h.max_len, "table")?,
    )
}

fn generic_long(t: &GenericLongDef) -> Result<Vec<Vec<u8>>> {
    if t.sections.is_empty() {
        return Err(err("table.sections", "needs at least one section"));
    }
    let bodies = t
        .sections
        .iter()
        .enumerate()
        .map(|(i, s)| hex(s, &format!("table.sections[{i}]")))
        .collect::<Result<Vec<_>>>()?;
    finish_long(
        &LongHeader {
            table_id: t.table_id,
            private: t.private_indicator,
            extension: t.table_id_extension,
            max_len: MAX_PRIVATE_SECTION_LENGTH,
        },
        &bodies,
    )
}

fn generic_short(t: &GenericShortDef) -> Result<Vec<Vec<u8>>> {
    let payload = hex(&t.payload, "table.payload")?;
    if payload.len() > MAX_PRIVATE_SECTION_LENGTH {
        return Err(err(
            "table.payload",
            format!(
                "is {} bytes, a section holds at most {MAX_PRIVATE_SECTION_LENGTH}",
                payload.len()
            ),
        ));
    }
    let len = payload.len();
    let mut s = vec![
        t.table_id,
        u8::from(t.private_indicator) << 6 | 0x30 | (len >> 8) as u8,
        len as u8,
    ];
    s.extend(payload);
    Ok(vec![s])
}

/// Encodes a table into its sections (version 0, CRC computed).
pub fn encode_table(def: &TableDef) -> Result<Vec<Vec<u8>>> {
    match def {
        TableDef::Pat(t) => pat(t),
        TableDef::Pmt(t) => pmt(t),
        TableDef::Cat(t) => cat(t),
        TableDef::Nit(t) => nit(t),
        TableDef::Bat(t) => bat(t),
        TableDef::Sdt(t) => sdt(t),
        TableDef::Eit(t) => eit(t),
        TableDef::Tdt(t) => tdt(t),
        TableDef::Tot(t) => tot(t),
        TableDef::Ait(t) => ait(t),
        TableDef::GenericLong(t) => generic_long(t),
        TableDef::GenericShort(t) => generic_short(t),
    }
}

/// True for a short section that carries a CRC (the TOT).
pub(super) fn short_with_crc(table_id: u8) -> bool {
    table_id == table_ids::TOT
}

/// Checks binary sections and recomputes their CRCs.
pub fn raw_sections(t: &CustomTable) -> Result<Vec<Vec<u8>>> {
    let (field, decoded): (&str, Vec<std::result::Result<Vec<u8>, String>>) = if t.hex.is_empty() {
        ("base64", t.base64.iter().map(|s| parse_base64(s)).collect())
    } else {
        ("hex", t.hex.iter().map(|s| parse_hex(s)).collect())
    };
    let mut out = Vec::with_capacity(decoded.len());
    let mut first: Option<(u8, Option<u16>)> = None;
    for (i, d) in decoded.into_iter().enumerate() {
        let path = format!("{field}[{i}]");
        let mut s = d.map_err(|e| err(&path, e))?;
        let len = section_length(&s)
            .ok_or_else(|| err(&path, "is shorter than a section header (3 bytes)"))?;
        if s.len() != 3 + len {
            return Err(err(
                &path,
                format!(
                    "is {} bytes, but its section_length says {} (3 + {len})",
                    s.len(),
                    3 + len
                ),
            ));
        }
        if len > MAX_PRIVATE_SECTION_LENGTH {
            return Err(err(
                &path,
                format!("section_length {len} is above {MAX_PRIVATE_SECTION_LENGTH}"),
            ));
        }
        let long = s[1] & 0x80 != 0;
        if long && s.len() < 12 {
            return Err(err(&path, "a long section is at least 12 bytes"));
        }
        let identity = (s[0], long.then(|| u16::from_be_bytes([s[3], s[4]])));
        match first {
            None => first = Some(identity),
            Some(f) if f != identity => {
                return Err(err(
                    &path,
                    "has another table_id or table_id_extension than the first section: one entry is one table",
                ));
            }
            Some(_) => {}
        }
        if long || short_with_crc(s[0]) {
            if s.len() < 7 {
                return Err(err(&path, "is too short for its CRC"));
            }
            let end = s.len() - 4;
            let crc = crc32_mpeg2(&s[..end]);
            s[end..].copy_from_slice(&crc.to_be_bytes());
        }
        out.push(s);
    }
    if out.is_empty() {
        return Err(err(field, "needs at least one section"));
    }
    Ok(out)
}
