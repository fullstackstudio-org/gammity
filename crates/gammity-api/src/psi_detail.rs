//! The analyzer's PSI/SI tree as an API object, with decoded descriptors.
//!
//! Descriptors gammity understands ([`gammity_ts::KnownDescriptor`]) become name/value
//! fields; others keep their name (when it is a well-known tag) and their payload as hex.
//! Texts from the stream are passed on as plain text; the dashboard never renders them as
//! markup.

use gammity_core::analyzer::{EitPf, PsiTreeSnapshot};
use gammity_ts::descriptor::tag;
use gammity_ts::psi::sdt::running_status as rs;
use gammity_ts::{Descriptor, EitEvent, KnownDescriptor, Nit, Sdt};

use crate::convert::{codec_name, kind_of};
use crate::dto::{
    CatInfo, DescriptorField, DescriptorInfo, EitEventInfo, EitPfInfo, NitInfo, NitTransportInfo,
    PatInfo, PatProgram, PmtInfo, PmtStreamInfo, PsiDetail, SdtInfo, SdtServiceInfo, TotInfo,
};

/// Most payload bytes shown as hex for an undecoded descriptor.
const HEX_LIMIT: usize = 64;

/// Name of a descriptor tag (ISO/IEC 13818-1 and ETSI EN 300 468).
fn tag_name(t: u8) -> Option<&'static str> {
    Some(match t {
        0x02 => "video stream",
        0x03 => "audio stream",
        0x04 => "hierarchy",
        tag::REGISTRATION => "registration",
        0x06 => "data stream alignment",
        0x07 => "target background grid",
        0x08 => "video window",
        tag::CA => "conditional access",
        tag::ISO_639_LANGUAGE => "ISO 639 language",
        0x0B => "system clock",
        0x0C => "multiplex buffer utilization",
        0x0D => "copyright",
        0x0E => "maximum bitrate",
        0x0F => "private data indicator",
        0x10 => "smoothing buffer",
        0x11 => "STD",
        0x12 => "IBP",
        0x1B => "MPEG-4 video",
        0x1C => "MPEG-4 audio",
        0x26 => "metadata",
        0x28 => "AVC video",
        0x2A => "AVC timing and HRD",
        0x2B => "MPEG-2 AAC audio",
        0x38 => "HEVC video",
        0x3F => "extension",
        tag::NETWORK_NAME => "network name",
        tag::SERVICE_LIST => "service list",
        0x42 => "stuffing",
        0x43 => "satellite delivery system",
        0x44 => "cable delivery system",
        0x45 => "VBI data",
        tag::VBI_TELETEXT => "VBI teletext",
        0x47 => "bouquet name",
        tag::SERVICE => "service",
        0x49 => "country availability",
        0x4A => "linkage",
        0x4B => "NVOD reference",
        0x4C => "time shifted service",
        tag::SHORT_EVENT => "short event",
        tag::EXTENDED_EVENT => "extended event",
        0x50 => "component",
        0x51 => "mosaic",
        0x52 => "stream identifier",
        0x53 => "CA identifier",
        tag::CONTENT => "content",
        tag::PARENTAL_RATING => "parental rating",
        tag::TELETEXT => "teletext",
        0x57 => "telephone",
        tag::LOCAL_TIME_OFFSET => "local time offset",
        tag::SUBTITLING => "subtitling",
        0x5A => "terrestrial delivery system",
        0x5B => "multilingual network name",
        0x5D => "multilingual service name",
        tag::PRIVATE_DATA_SPECIFIER => "private data specifier",
        0x62 => "frequency list",
        0x64 => "data broadcast",
        0x66 => "data broadcast id",
        0x69 => "PDC",
        tag::AC3 => "AC-3",
        0x6B => "ancillary data",
        0x6F => "application signalling",
        tag::EAC3 => "E-AC-3",
        tag::DTS => "DTS",
        tag::AAC => "AAC",
        0x7F => "DVB extension",
        tag::LOGICAL_CHANNEL => "logical channel",
        _ => return None,
    })
}

fn field(name: &str, value: impl std::fmt::Display) -> DescriptorField {
    DescriptorField {
        name: name.to_owned(),
        value: value.to_string(),
    }
}

fn hex_u16(v: u16) -> String {
    format!("0x{v:04X}")
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut s: String = bytes
        .iter()
        .take(HEX_LIMIT)
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    if bytes.len() > HEX_LIMIT {
        s.push_str(" ...");
    }
    s
}

/// Printable form of a 3-letter code (language, country).
fn code3(bytes: [u8; 3]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect()
}

/// Decoded fields of a known descriptor.
fn known_fields(k: &KnownDescriptor) -> Vec<DescriptorField> {
    let mut f = Vec::new();
    match k {
        KnownDescriptor::Registration {
            format_identifier, ..
        } => f.push(field("format_identifier", code3_4(*format_identifier))),
        KnownDescriptor::Ca(ca) => {
            f.push(field("ca_system_id", hex_u16(ca.ca_system_id)));
            f.push(field("ca_pid", hex_u16(ca.ca_pid)));
        }
        KnownDescriptor::Iso639(entries) => {
            for e in entries {
                f.push(field("language", e.language));
                f.push(field("audio_type", e.audio_type));
            }
        }
        KnownDescriptor::Ac3(d) => {
            if let Some(c) = d.component_type {
                f.push(field("component_type", format!("0x{c:02X}")));
            }
            if let Some(b) = d.bsid {
                f.push(field("bsid", b));
            }
        }
        KnownDescriptor::Eac3(d) => {
            if let Some(c) = d.component_type {
                f.push(field("component_type", format!("0x{c:02X}")));
            }
            if let Some(b) = d.bsid {
                f.push(field("bsid", b));
            }
        }
        KnownDescriptor::Teletext(entries) => {
            for e in entries {
                f.push(field(
                    "page",
                    format!(
                        "{} type {} magazine {} page {:02X}",
                        e.language, e.teletext_type, e.magazine, e.page
                    ),
                ));
            }
        }
        KnownDescriptor::Subtitling(entries) => {
            for e in entries {
                f.push(field(
                    "subtitles",
                    format!(
                        "{} type 0x{:02X} composition {} ancillary {}",
                        e.language, e.subtitling_type, e.composition_page_id, e.ancillary_page_id
                    ),
                ));
            }
        }
        KnownDescriptor::NetworkName(name) => f.push(field("network_name", name.decode())),
        KnownDescriptor::ServiceList(entries) => {
            for e in entries {
                f.push(field(
                    "service",
                    format!("{} type 0x{:02X}", e.service_id, e.service_type),
                ));
            }
        }
        KnownDescriptor::Service(s) => {
            f.push(field("service_type", format!("0x{:02X}", s.service_type)));
            f.push(field("provider_name", s.provider_name.decode()));
            f.push(field("service_name", s.service_name.decode()));
        }
        KnownDescriptor::ShortEvent(e) => {
            f.push(field("language", e.language));
            f.push(field("event_name", e.event_name.decode()));
            f.push(field("text", e.text.decode()));
        }
        KnownDescriptor::ExtendedEvent(e) => {
            f.push(field(
                "number",
                format!("{} of {}", e.descriptor_number, e.last_descriptor_number),
            ));
            f.push(field("language", e.language));
            for item in &e.items {
                f.push(field(&item.description.decode(), item.item.decode()));
            }
            f.push(field("text", e.text.decode()));
        }
        KnownDescriptor::Content(entries) => {
            for e in entries {
                f.push(field(
                    "content",
                    format!("{:X}/{:X} user 0x{:02X}", e.level1, e.level2, e.user_byte),
                ));
            }
        }
        KnownDescriptor::ParentalRating(entries) => {
            for e in entries {
                let age = e
                    .minimum_age()
                    .map_or_else(|| format!("0x{:02X}", e.rating), |a| format!("{a}+"));
                f.push(field("rating", format!("{} {age}", code3(e.country))));
            }
        }
        KnownDescriptor::LocalTimeOffset(entries) => {
            for e in entries {
                f.push(field(
                    "offset",
                    format!(
                        "{} region {}: {:+} min, next {:+} min",
                        code3(e.country),
                        e.region_id,
                        e.offset(),
                        e.next_offset()
                    ),
                ));
            }
        }
        KnownDescriptor::LogicalChannel(entries) => {
            for e in entries {
                f.push(field(
                    "channel",
                    format!(
                        "service {} LCN {}{}",
                        e.service_id,
                        e.lcn,
                        if e.visible { "" } else { " (hidden)" }
                    ),
                ));
            }
        }
        _ => {}
    }
    f
}

fn code3_4(b: [u8; 4]) -> String {
    b.iter()
        .map(|&c| {
            if c.is_ascii_graphic() {
                char::from(c)
            } else {
                '.'
            }
        })
        .collect()
}

/// One descriptor as an API object.
fn descriptor(d: &Descriptor) -> DescriptorInfo {
    let fields = match d.known() {
        Ok(Some(k)) => known_fields(&k),
        _ => Vec::new(),
    };
    DescriptorInfo {
        tag: d.tag,
        name: tag_name(d.tag).map_or_else(|| format!("tag 0x{:02X}", d.tag), str::to_owned),
        length: u16::try_from(d.data.len()).unwrap_or(u16::MAX),
        hex: fields.is_empty().then(|| hex_bytes(&d.data)),
        fields,
    }
}

fn descriptors(list: &[Descriptor]) -> Vec<DescriptorInfo> {
    list.iter().map(descriptor).collect()
}

/// `running_status` as a word.
fn running(status: u8) -> String {
    match status {
        rs::UNDEFINED => "undefined",
        rs::NOT_RUNNING => "not running",
        rs::STARTS_SOON => "starts in a few seconds",
        rs::PAUSING => "pausing",
        rs::RUNNING => "running",
        rs::OFF_AIR => "off air",
        _ => "reserved",
    }
    .to_owned()
}

fn nit(n: &Nit) -> NitInfo {
    NitInfo {
        actual: n.actual,
        network_id: n.network_id,
        version: n.version,
        name: n.network_name(),
        descriptors: descriptors(&n.network_descriptors),
        transport_streams: n
            .transport_streams
            .iter()
            .map(|t| NitTransportInfo {
                transport_stream_id: t.transport_stream_id,
                original_network_id: t.original_network_id,
                descriptors: descriptors(&t.descriptors),
            })
            .collect(),
    }
}

fn sdt(s: &Sdt) -> SdtInfo {
    SdtInfo {
        actual: s.actual,
        transport_stream_id: s.transport_stream_id,
        original_network_id: s.original_network_id,
        version: s.version,
        services: s
            .services
            .iter()
            .map(|svc| SdtServiceInfo {
                service_id: svc.service_id,
                name: svc.name(),
                provider: svc.provider(),
                service_type: svc.service_descriptor().map(|d| d.service_type),
                running_status: running(svc.running_status),
                free_ca_mode: svc.free_ca_mode,
                eit_schedule: svc.eit_schedule,
                eit_present_following: svc.eit_present_following,
                descriptors: descriptors(&svc.descriptors),
            })
            .collect(),
    }
}

fn event(e: &EitEvent) -> EitEventInfo {
    let short = e.short_event();
    EitEventInfo {
        event_id: e.event_id,
        start_ms: e.start_unix().map(|s| s.saturating_mul(1000)),
        duration_s: e.duration.to_secs(),
        running_status: running(e.running_status),
        title: short.as_ref().map(|s| s.event_name.decode()),
        text: short
            .as_ref()
            .map(|s| s.text.decode())
            .filter(|t| !t.is_empty()),
        language: short.as_ref().map(|s| s.language.to_string()),
        descriptors: descriptors(&e.descriptors),
    }
}

fn eit_pf(e: &EitPf) -> EitPfInfo {
    EitPfInfo {
        actual: e.actual,
        service_id: e.service_id,
        transport_stream_id: e.transport_stream_id,
        original_network_id: e.original_network_id,
        version: e.version,
        present: e.present.as_ref().map(event),
        following: e.following.as_ref().map(event),
    }
}

/// The tree of one analyzer as an API object; `time_unix` is the analyzer's current
/// TDT/TOT time.
#[must_use]
pub fn psi_detail(tree: &PsiTreeSnapshot, time_unix: Option<i64>) -> PsiDetail {
    let psi = &tree.psi;
    let si = &tree.si;
    PsiDetail {
        revision: tree.revision,
        pat: psi.pat.as_ref().map(|pat| PatInfo {
            transport_stream_id: pat.transport_stream_id,
            version: pat.version,
            network_pid: pat.network_pid(),
            programs: pat
                .programs()
                .map(|e| PatProgram {
                    program_number: e.program_number,
                    pmt_pid: e.pid,
                })
                .collect(),
        }),
        pmts: psi
            .pmts
            .iter()
            .map(|e| PmtInfo {
                program_number: e.pmt.program_number,
                pmt_pid: e.pid,
                version: e.pmt.version,
                pcr_pid: e.pmt.pcr_pid,
                descriptors: descriptors(&e.pmt.program_descriptors),
                streams: e
                    .pmt
                    .streams
                    .iter()
                    .map(|s| PmtStreamInfo {
                        pid: s.pid,
                        stream_type: s.stream_type,
                        codec: codec_name(s.codec()),
                        kind: kind_of(s.kind()),
                        language: s.language().map(|l| l.to_string()),
                        descriptors: descriptors(&s.descriptors),
                    })
                    .collect(),
            })
            .collect(),
        cat: si.cat.as_ref().map(|c| CatInfo {
            version: c.version,
            descriptors: descriptors(&c.descriptors),
        }),
        nit_actual: si.nit_actual.as_ref().map(nit),
        nit_other: si.nit_other.iter().map(nit).collect(),
        sdt_actual: si.sdt_actual.as_ref().map(sdt),
        sdt_other: si.sdt_other.iter().map(sdt).collect(),
        eit_pf: si.eit_pf.iter().map(eit_pf).collect(),
        tot: si.tot.as_ref().map(|t| TotInfo {
            descriptors: descriptors(&t.descriptors),
        }),
        time_ms: time_unix.map(|s| s.saturating_mul(1000)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_descriptors() {
        let lang = Descriptor::new(tag::ISO_639_LANGUAGE, b"nld\x00".to_vec()).expect("d");
        let d = descriptor(&lang);
        assert_eq!(d.name, "ISO 639 language");
        assert_eq!(d.fields[0].name, "language");
        assert_eq!(d.fields[0].value, "nld");
        assert!(d.hex.is_none());

        let unknown = Descriptor::new(0xE7, vec![1, 2, 0xAB]).expect("d");
        let d = descriptor(&unknown);
        assert_eq!(d.name, "tag 0xE7");
        assert_eq!(d.hex.as_deref(), Some("01 02 AB"));
        assert!(d.fields.is_empty());
    }
}
