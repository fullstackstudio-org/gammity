//! Import of tables in the XML format of TSDuck (`tstabcomp`, `tsp -P inject`) into custom
//! tables ([`gammity_config::model::CustomTable`]).
//!
//! The common tables map onto the JSON model one to one: PAT, PMT, CAT, NIT, BAT, SDT, EIT,
//! TDT, TOT and AIT, plus `generic_long_table` and `generic_short_table`. Descriptors with a
//! model become typed descriptors; `generic_descriptor` becomes a generic one. A descriptor
//! or table this importer does not know is left out with a warning (it cannot be encoded
//! without knowing its syntax): compile the file with `tstabcomp` and import the binary
//! sections instead. A `<metadata PID="..."/>` element sets the PID of the table.
//!
//! Defaults follow the TSDuck model (`tsduck.tables.model.xml`): for example
//! `test_application_flag` of the AIT defaults to true and `FEC_outer` of the cable delivery
//! descriptor to RS.

use gammity_config::model::{
    AitApplicationDef, AitDef, AppNameDef, AppProfileDef, BatDef, CatDef, ContentEntryDef,
    CustomTable, DescriptorDef, EitDef, EitEventDef, ExtendedEventItemDef, GenericLongDef,
    GenericShortDef, HttpUrlDef, LanguageEntryDef, LcnEntryDef, LocalTimeOffsetRegionDef, NitDef,
    ParentalRatingDef, PatDef, PatProgram, PmtDef, PmtStreamDef, SdtDef, SdtServiceDef,
    ServiceListEntryDef, TableDef, TdtDef, TotDef, TransportStreamDef,
};
use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// The tables of a TSDuck XML file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TsduckImport {
    /// One custom table per table of the file, in file order.
    pub tables: Vec<CustomTable>,
    /// What was left out or approximated.
    pub warnings: Vec<String>,
}

/// Largest input accepted (the dashboard uploads a file).
pub const MAX_XML_BYTES: usize = 4 * 1024 * 1024;
/// Deepest element nesting accepted.
const MAX_DEPTH: usize = 32;

/// One element of the document.
#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        // TSDuck attribute names are case-insensitive.
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&Node> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// The text with all whitespace removed (hexadecimal content).
    fn hex(&self) -> String {
        self.text.chars().filter(|c| !c.is_whitespace()).collect()
    }
}

/// Parses the document into a tree.
fn parse_tree(xml: &str) -> Result<Node, String> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<Node> = vec![Node::default()];
    let start = |e: &BytesStart<'_>| -> Node {
        let qname = e.name();
        let name: &str = qname.as_ref();
        Node {
            name: name.to_owned(),
            attrs: e
                .attributes()
                .flatten()
                .map(|a| {
                    let key: &str = a.key.as_ref();
                    let value = a
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_or_else(|_| a.value.to_string(), std::borrow::Cow::into_owned);
                    (key.to_owned(), value)
                })
                .collect(),
            children: Vec::new(),
            text: String::new(),
        }
    };
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("invalid XML near byte {}: {e}", reader.buffer_position()))?;
        match event {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return Err(format!("the XML is nested deeper than {MAX_DEPTH} levels"));
                }
                stack.push(start(&e));
            }
            Event::Empty(e) => {
                let node = start(&e);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            }
            Event::End(_) => {
                let node = stack.pop().ok_or("unbalanced XML")?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => return Err("unbalanced XML".to_owned()),
                }
            }
            Event::Text(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&t.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::CData(c) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&c.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                if let Some(n) = stack.last_mut() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        n.text.push(c);
                    } else if let Some(s) = resolve_predefined_entity(&r) {
                        n.text.push_str(s);
                    }
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    if stack.len() != 1 {
        return Err("the XML ends before all elements are closed".to_owned());
    }
    let mut doc = stack.pop().unwrap_or_default();
    match doc.children.len() {
        1 => Ok(doc.children.remove(0)),
        0 => Err("the document is empty".to_owned()),
        _ => Err("the document has more than one root element".to_owned()),
    }
}

/// Context of one element, for messages.
struct Cx<'a> {
    warnings: &'a mut Vec<String>,
    path: String,
}

impl Cx<'_> {
    fn warn(&mut self, msg: impl Into<String>) {
        if self.warnings.len() < 200 {
            self.warnings.push(format!("{}: {}", self.path, msg.into()));
        }
    }
}

type R<T> = Result<T, String>;

/// An integer attribute: decimal or `0x` hexadecimal; `,`, `_` and spaces are ignored.
fn int(text: &str) -> Option<u64> {
    let t: String = text
        .chars()
        .filter(|c| !matches!(c, ',' | '_' | ' '))
        .collect();
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

fn get<T: TryFrom<u64>>(n: &Node, name: &str) -> R<T> {
    let v = n
        .attr(name)
        .ok_or_else(|| format!("<{}> needs the attribute {name}", n.name))?;
    int(v)
        .and_then(|v| T::try_from(v).ok())
        .ok_or_else(|| format!("<{}> {name}={v:?} is not a valid number", n.name))
}

fn get_or<T: TryFrom<u64>>(n: &Node, name: &str, default: T) -> R<T> {
    if n.attr(name).is_some() {
        get(n, name)
    } else {
        Ok(default)
    }
}

fn get_opt<T: TryFrom<u64>>(n: &Node, name: &str) -> R<Option<T>> {
    if n.attr(name).is_some() {
        get(n, name).map(Some)
    } else {
        Ok(None)
    }
}

fn boolean(n: &Node, name: &str, default: bool) -> R<bool> {
    match n.attr(name).map(|v| v.trim().to_ascii_lowercase()) {
        None => Ok(default),
        Some(v) => match v.as_str() {
            "true" | "yes" | "1" | "on" => Ok(true),
            "false" | "no" | "0" | "off" => Ok(false),
            _ => Err(format!("<{}> {name}={v:?} is not true or false", n.name)),
        },
    }
}

fn text(n: &Node, name: &str) -> R<String> {
    n.attr(name)
        .map(str::to_owned)
        .ok_or_else(|| format!("<{}> needs the attribute {name}", n.name))
}

/// A choice from a list of names (case-insensitive) or a number.
fn choice(n: &Node, name: &str, names: &[(&str, u8)], default: Option<u8>) -> R<u8> {
    let Some(v) = n.attr(name) else {
        return default.ok_or_else(|| format!("<{}> needs the attribute {name}", n.name));
    };
    names
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(v.trim()))
        .map(|(_, code)| *code)
        .or_else(|| int(v).and_then(|i| u8::try_from(i).ok()))
        .ok_or_else(|| format!("<{}> {name}={v:?} is not one of the known values", n.name))
}

const RUNNING: &[(&str, u8)] = &[
    ("undefined", 0),
    ("not-running", 1),
    ("starting", 2),
    ("pausing", 3),
    ("running", 4),
    ("off-air", 5),
];

const FEC_INNER: &[(&str, u8)] = &[
    ("undefined", 0),
    ("1/2", 1),
    ("2/3", 2),
    ("3/4", 3),
    ("5/6", 4),
    ("7/8", 5),
    ("8/9", 6),
    ("3/5", 7),
    ("4/5", 8),
    ("9/10", 9),
    ("none", 15),
];

const CODE_RATE: &[(&str, u8)] = &[("1/2", 0), ("2/3", 1), ("3/4", 2), ("5/6", 3), ("7/8", 4)];

/// TSDuck time `YYYY-MM-DD hh:mm:ss` (kept as text; the encoder checks it).
fn time(n: &Node, name: &str) -> R<String> {
    text(n, name).map(|t| t.trim().to_owned())
}

/// The text of a child element (`<event_name>`), empty when absent.
fn child_text(n: &Node, name: &str) -> String {
    n.child(name).map(|c| c.text.clone()).unwrap_or_default()
}

/// Rounds a frequency or symbol rate as TSDuck stores it.
fn hz(n: &Node, name: &str) -> R<u64> {
    get(n, name)
}

/// Descriptor element names of the AIT (their tags only mean this inside an AIT).
fn descriptor(n: &Node, cx: &mut Cx<'_>, ait: bool) -> R<Option<DescriptorDef>> {
    let lower = n.name.to_ascii_lowercase();
    let name = n.name.as_str();
    let d = match lower.as_str() {
        "generic_descriptor" => DescriptorDef::Generic {
            tag: get(n, "tag")?,
            data: n.hex(),
        },
        "registration_descriptor" => DescriptorDef::Registration {
            format_identifier: get(n, "format_identifier")?,
            additional_identification_info: n
                .child("additional_identification_info")
                .map(Node::hex)
                .unwrap_or_default(),
        },
        "ca_descriptor" => DescriptorDef::Ca {
            ca_system_id: get(n, "CA_system_id")?,
            ca_pid: get(n, "CA_PID")?,
            private_data: n.child("private_data").map(Node::hex).unwrap_or_default(),
        },
        "iso_639_language_descriptor" => DescriptorDef::Iso639Language {
            languages: n
                .children_named("language")
                .map(|l| {
                    Ok(LanguageEntryDef {
                        code: text(l, "code")?,
                        audio_type: get_or(l, "audio_type", 0)?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "network_name_descriptor" => DescriptorDef::NetworkName {
            network_name: text(n, "network_name")?,
        },
        "service_list_descriptor" => DescriptorDef::ServiceList {
            services: n
                .children_named("service")
                .map(|s| {
                    Ok(ServiceListEntryDef {
                        service_id: get(s, "service_id")?,
                        service_type: get(s, "service_type")?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "satellite_delivery_system_descriptor" => {
            let modulation_system =
                choice(n, "modulation_system", &[("DVB-S", 0), ("DVB-S2", 1)], None)?;
            DescriptorDef::SatelliteDeliverySystem {
                frequency: hz(n, "frequency")?,
                orbital_position: text(n, "orbital_position")?,
                east: choice(n, "west_east_flag", &[("west", 0), ("east", 1)], None)? == 1,
                polarization: choice(
                    n,
                    "polarization",
                    &[
                        ("horizontal", 0),
                        ("vertical", 1),
                        ("left", 2),
                        ("right", 3),
                    ],
                    None,
                )?,
                roll_off: if modulation_system == 1 {
                    choice(
                        n,
                        "roll_off",
                        &[("0.35", 0), ("0.25", 1), ("0.20", 2), ("reserved", 3)],
                        Some(0),
                    )?
                } else {
                    0
                },
                modulation_system,
                modulation_type: choice(
                    n,
                    "modulation_type",
                    &[("auto", 0), ("QPSK", 1), ("8PSK", 2), ("16-QAM", 3)],
                    Some(1),
                )?,
                symbol_rate: hz(n, "symbol_rate")?,
                fec_inner: choice(n, "FEC_inner", FEC_INNER, None)?,
            }
        }
        "cable_delivery_system_descriptor" => DescriptorDef::CableDeliverySystem {
            frequency: hz(n, "frequency")?,
            fec_outer: choice(
                n,
                "FEC_outer",
                &[("undefined", 0), ("none", 1), ("RS", 2)],
                Some(2),
            )?,
            modulation: choice(
                n,
                "modulation",
                &[
                    ("auto", 0),
                    ("16-QAM", 1),
                    ("32-QAM", 2),
                    ("64-QAM", 3),
                    ("128-QAM", 4),
                    ("256-QAM", 5),
                ],
                Some(1),
            )?,
            symbol_rate: hz(n, "symbol_rate")?,
            fec_inner: choice(n, "FEC_inner", FEC_INNER, None)?,
        },
        "terrestrial_delivery_system_descriptor" => DescriptorDef::TerrestrialDeliverySystem {
            centre_frequency: hz(n, "centre_frequency")?,
            bandwidth: choice(
                n,
                "bandwidth",
                &[("8MHz", 0), ("7MHz", 1), ("6MHz", 2), ("5MHz", 3)],
                None,
            )?,
            priority: choice(n, "priority", &[("LP", 0), ("HP", 1)], None)? == 1,
            time_slicing_indicator: boolean(n, "no_time_slicing", true)?,
            mpe_fec_indicator: boolean(n, "no_MPE_FEC", true)?,
            constellation: choice(
                n,
                "constellation",
                &[("QPSK", 0), ("16-QAM", 1), ("64-QAM", 2)],
                None,
            )?,
            hierarchy_information: get(n, "hierarchy_information")?,
            code_rate_hp_stream: choice(n, "code_rate_HP_stream", CODE_RATE, None)?,
            code_rate_lp_stream: choice(n, "code_rate_LP_stream", CODE_RATE, None)?,
            guard_interval: choice(
                n,
                "guard_interval",
                &[("1/32", 0), ("1/16", 1), ("1/8", 2), ("1/4", 3)],
                None,
            )?,
            transmission_mode: choice(
                n,
                "transmission_mode",
                &[("2k", 0), ("8k", 1), ("4k", 2)],
                None,
            )?,
            other_frequency_flag: boolean(n, "other_frequency", false)?,
        },
        "bouquet_name_descriptor" => DescriptorDef::BouquetName {
            bouquet_name: text(n, "bouquet_name")?,
        },
        "service_descriptor" => DescriptorDef::Service {
            service_type: get(n, "service_type")?,
            service_provider_name: n
                .attr("service_provider_name")
                .unwrap_or_default()
                .to_owned(),
            service_name: n.attr("service_name").unwrap_or_default().to_owned(),
        },
        "short_event_descriptor" => DescriptorDef::ShortEvent {
            language_code: text(n, "language_code")?,
            event_name: child_text(n, "event_name"),
            text: child_text(n, "text"),
        },
        "extended_event_descriptor" => DescriptorDef::ExtendedEvent {
            descriptor_number: get(n, "descriptor_number")?,
            last_descriptor_number: get(n, "last_descriptor_number")?,
            language_code: text(n, "language_code")?,
            items: n
                .children_named("item")
                .map(|i| ExtendedEventItemDef {
                    description: child_text(i, "description"),
                    name: child_text(i, "name"),
                })
                .collect(),
            text: child_text(n, "text"),
        },
        "component_descriptor" => DescriptorDef::Component {
            stream_content_ext: get_or(n, "stream_content_ext", 0x0F)?,
            stream_content: get(n, "stream_content")?,
            component_type: get(n, "component_type")?,
            component_tag: get_or(n, "component_tag", 0)?,
            language_code: text(n, "language_code")?,
            text: n.attr("text").unwrap_or_default().to_owned(),
        },
        "stream_identifier_descriptor" => DescriptorDef::StreamIdentifier {
            component_tag: get(n, "component_tag")?,
        },
        "content_descriptor" => DescriptorDef::Content {
            contents: n
                .children_named("content")
                .map(|c| {
                    Ok(ContentEntryDef {
                        content_nibble_level_1: get(c, "content_nibble_level_1")?,
                        content_nibble_level_2: get(c, "content_nibble_level_2")?,
                        user_byte: get_or(c, "user_byte", 0)?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "parental_rating_descriptor" => DescriptorDef::ParentalRating {
            countries: n
                .children_named("country")
                .map(|c| {
                    Ok(ParentalRatingDef {
                        country_code: text(c, "country_code")?,
                        rating: get(c, "rating")?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "local_time_offset_descriptor" => DescriptorDef::LocalTimeOffset {
            regions: n
                .children_named("region")
                .map(|r| {
                    let signed = |name: &str| -> R<i16> {
                        let v = text(r, name)?;
                        v.trim()
                            .parse::<i16>()
                            .map_err(|_| format!("<region> {name}={v:?} is not a number"))
                    };
                    Ok(LocalTimeOffsetRegionDef {
                        country_code: text(r, "country_code")?,
                        country_region_id: get_or(r, "country_region_id", 0)?,
                        local_time_offset: signed("local_time_offset")?,
                        time_of_change: time(r, "time_of_change")?,
                        next_time_offset: signed("next_time_offset")?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "private_data_specifier_descriptor" => {
            let v = text(n, "private_data_specifier")?;
            let pds = match v.trim().to_ascii_lowercase().as_str() {
                "eacem" => 0x28,
                "nordig" => 0x29,
                "ofcom" => 0x233A,
                other => int(other)
                    .and_then(|i| u32::try_from(i).ok())
                    .ok_or_else(|| {
                        format!("private_data_specifier {v:?} is not known: give it as a number")
                    })?,
            };
            DescriptorDef::PrivateDataSpecifier {
                private_data_specifier: pds,
            }
        }
        "data_broadcast_id_descriptor" => DescriptorDef::DataBroadcastId {
            data_broadcast_id: get(n, "data_broadcast_id")?,
            selector_bytes: n.child("selector_bytes").map(Node::hex).unwrap_or_default(),
        },
        "logical_channel_number_descriptor" | "eacem_logical_channel_number_descriptor" => {
            DescriptorDef::LogicalChannelNumber {
                services: n
                    .children_named("service")
                    .map(|s| {
                        Ok(LcnEntryDef {
                            service_id: get(s, "service_id")?,
                            logical_channel_number: get(s, "logical_channel_number")?,
                            visible_service: boolean(s, "visible_service", true)?,
                        })
                    })
                    .collect::<R<_>>()?,
            }
        }
        "application_descriptor" if ait => DescriptorDef::Application {
            profiles: n
                .children_named("profile")
                .map(|p| {
                    Ok(AppProfileDef {
                        application_profile: get(p, "application_profile")?,
                        version: text(p, "version")?,
                    })
                })
                .collect::<R<_>>()?,
            service_bound: boolean(n, "service_bound", false)?,
            visibility: get(n, "visibility")?,
            application_priority: get(n, "application_priority")?,
            transport_protocol_labels: n
                .children_named("transport_protocol")
                .map(|t| get(t, "label"))
                .collect::<R<_>>()?,
        },
        "application_name_descriptor" if ait => DescriptorDef::ApplicationName {
            names: n
                .children_named("language")
                .map(|l| {
                    Ok(AppNameDef {
                        language_code: text(l, "code")?,
                        application_name: text(l, "application_name")?,
                    })
                })
                .collect::<R<_>>()?,
        },
        "transport_protocol_descriptor" if ait => transport_protocol(n)?,
        "simple_application_location_descriptor" if ait => {
            DescriptorDef::SimpleApplicationLocation {
                initial_path: text(n, "initial_path")?,
            }
        }
        _ => {
            cx.warn(format!(
                "<{name}> is not supported and was left out; write it as <generic_descriptor> \
                 or import the table as binary sections (tstabcomp)"
            ));
            return Ok(None);
        }
    };
    Ok(Some(d))
}

/// The transport protocol descriptor of an AIT.
fn transport_protocol(n: &Node) -> R<DescriptorDef> {
    let label = get(n, "transport_protocol_label")?;
    let remote = |c: &Node| -> R<Vec<u8>> {
        let ids = (
            get_opt::<u16>(c, "original_network_id")?,
            get_opt::<u16>(c, "transport_stream_id")?,
            get_opt::<u16>(c, "service_id")?,
        );
        let mut b = Vec::new();
        if let (Some(onid), Some(tsid), Some(sid)) = ids {
            b.push(0xFF);
            b.extend_from_slice(&onid.to_be_bytes());
            b.extend_from_slice(&tsid.to_be_bytes());
            b.extend_from_slice(&sid.to_be_bytes());
        } else {
            b.push(0x7F);
        }
        Ok(b)
    };
    if let Some(http) = n.child("http") {
        return Ok(DescriptorDef::TransportProtocol {
            protocol_id: 3,
            transport_protocol_label: label,
            urls: http
                .children_named("url")
                .map(|u| {
                    Ok(HttpUrlDef {
                        base: text(u, "base")?,
                        extensions: u
                            .children_named("extension")
                            .map(|e| text(e, "value"))
                            .collect::<R<_>>()?,
                    })
                })
                .collect::<R<_>>()?,
            selector_bytes: String::new(),
        });
    }
    let (protocol_id, selector) = if let Some(oc) = n.child("object_carousel") {
        let mut b = remote(oc)?;
        b.push(get(oc, "component_tag")?);
        (1, b)
    } else if let Some(ip) = n.child("ip_mpe") {
        let mut b = remote(ip)?;
        b.push(if boolean(ip, "alignment_indicator", false)? {
            0xFF
        } else {
            0x7F
        });
        for u in ip.children_named("url") {
            let v = text(u, "value")?;
            let len = u8::try_from(v.len()).map_err(|_| "a URL is longer than 255 bytes")?;
            b.push(len);
            b.extend_from_slice(v.as_bytes());
        }
        (2, b)
    } else if let Some(p) = n.child("protocol") {
        let hex = gammity_config::custom_table::util::parse_hex(&p.hex())?;
        (get(p, "id")?, hex)
    } else {
        (get_or(n, "protocol_id", 0)?, Vec::new())
    };
    Ok(DescriptorDef::TransportProtocol {
        protocol_id,
        transport_protocol_label: label,
        urls: Vec::new(),
        selector_bytes: gammity_config::custom_table::util::to_hex(&selector),
    })
}

/// The descriptors among the children of `n` (other children are skipped).
fn descriptors(n: &Node, cx: &mut Cx<'_>, ait: bool, skip: &[&str]) -> R<Vec<DescriptorDef>> {
    let mut out = Vec::new();
    for c in &n.children {
        if c.name.eq_ignore_ascii_case("metadata")
            || skip.iter().any(|s| c.name.eq_ignore_ascii_case(s))
        {
            continue;
        }
        if let Some(d) = descriptor(c, cx, ait)? {
            out.push(d);
        }
    }
    Ok(out)
}

fn transport_streams(n: &Node, cx: &mut Cx<'_>) -> R<Vec<TransportStreamDef>> {
    n.children_named("transport_stream")
        .map(|t| {
            Ok(TransportStreamDef {
                transport_stream_id: get(t, "transport_stream_id")?,
                original_network_id: get(t, "original_network_id")?,
                descriptors: descriptors(t, cx, false, &[])?,
            })
        })
        .collect()
}

/// One table element.
#[expect(clippy::too_many_lines, reason = "one arm per table")]
fn table(n: &Node, cx: &mut Cx<'_>) -> R<Option<TableDef>> {
    let def = match n.name.to_ascii_uppercase().as_str() {
        "PAT" => TableDef::Pat(PatDef {
            transport_stream_id: get(n, "transport_stream_id")?,
            network_pid: get_opt(n, "network_PID")?,
            programs: n
                .children_named("service")
                .map(|s| {
                    Ok(PatProgram {
                        program_number: get(s, "service_id")?,
                        program_map_pid: get(s, "program_map_PID")?,
                    })
                })
                .collect::<R<_>>()?,
        }),
        "PMT" => TableDef::Pmt(PmtDef {
            program_number: get(n, "service_id")?,
            pcr_pid: get_or(n, "PCR_PID", 0x1FFF)?,
            descriptors: descriptors(n, cx, false, &["component"])?,
            streams: n
                .children_named("component")
                .map(|c| {
                    Ok(PmtStreamDef {
                        stream_type: get(c, "stream_type")?,
                        elementary_pid: get(c, "elementary_PID")?,
                        descriptors: descriptors(c, cx, false, &[])?,
                    })
                })
                .collect::<R<_>>()?,
        }),
        "CAT" => TableDef::Cat(CatDef {
            descriptors: descriptors(n, cx, false, &[])?,
        }),
        "NIT" => TableDef::Nit(NitDef {
            actual: boolean(n, "actual", true)?,
            network_id: get(n, "network_id")?,
            descriptors: descriptors(n, cx, false, &["transport_stream"])?,
            transport_streams: transport_streams(n, cx)?,
        }),
        "BAT" => TableDef::Bat(BatDef {
            bouquet_id: get(n, "bouquet_id")?,
            descriptors: descriptors(n, cx, false, &["transport_stream"])?,
            transport_streams: transport_streams(n, cx)?,
        }),
        "SDT" => TableDef::Sdt(SdtDef {
            actual: boolean(n, "actual", true)?,
            transport_stream_id: get(n, "transport_stream_id")?,
            original_network_id: get(n, "original_network_id")?,
            services: n
                .children_named("service")
                .map(|s| {
                    Ok(SdtServiceDef {
                        service_id: get(s, "service_id")?,
                        eit_schedule: boolean(s, "EIT_schedule", false)?,
                        eit_present_following: boolean(s, "EIT_present_following", false)?,
                        running_status: choice(s, "running_status", RUNNING, Some(0))?,
                        free_ca_mode: boolean(s, "CA_mode", false)?,
                        descriptors: descriptors(s, cx, false, &[])?,
                    })
                })
                .collect::<R<_>>()?,
        }),
        "EIT" => {
            let schedule = match n.attr("type").map(str::trim) {
                None => None,
                Some(t) if t.eq_ignore_ascii_case("pf") => None,
                Some(t) => Some(
                    int(t)
                        .and_then(|v| u8::try_from(v).ok())
                        .filter(|v| *v <= 15)
                        .ok_or_else(|| format!("<EIT> type={t:?} is not pf or 0..15"))?,
                ),
            };
            let actual = boolean(n, "actual", true)?;
            let own = match (schedule, actual) {
                (None, true) => 0x4E,
                (None, false) => 0x4F,
                (Some(i), true) => 0x50 + i,
                (Some(i), false) => 0x60 + i,
            };
            let last: Option<u8> = get_opt(n, "last_table_id")?;
            TableDef::Eit(EitDef {
                actual,
                schedule,
                service_id: get(n, "service_id")?,
                transport_stream_id: get(n, "transport_stream_id")?,
                original_network_id: get(n, "original_network_id")?,
                last_table_id: last.filter(|l| *l != own),
                events: n
                    .children_named("event")
                    .map(|e| {
                        Ok(EitEventDef {
                            event_id: get(e, "event_id")?,
                            start_time: time(e, "start_time")?,
                            duration: text(e, "duration")?,
                            running_status: choice(e, "running_status", RUNNING, Some(0))?,
                            free_ca_mode: boolean(e, "CA_mode", false)?,
                            descriptors: descriptors(e, cx, false, &[])?,
                        })
                    })
                    .collect::<R<_>>()?,
            })
        }
        "TDT" => TableDef::Tdt(TdtDef {
            utc_time: Some(time(n, "UTC_time")?),
        }),
        "TOT" => TableDef::Tot(TotDef {
            utc_time: Some(time(n, "UTC_time")?),
            descriptors: descriptors(n, cx, false, &[])?,
        }),
        "AIT" => TableDef::Ait(AitDef {
            application_type: get(n, "application_type")?,
            test_application_flag: boolean(n, "test_application_flag", true)?,
            descriptors: descriptors(n, cx, true, &["application"])?,
            applications: n
                .children_named("application")
                .map(|a| {
                    let id = a
                        .child("application_identifier")
                        .ok_or("<application> needs an <application_identifier>")?;
                    Ok(AitApplicationDef {
                        organization_id: get(id, "organization_id")?,
                        application_id: get(id, "application_id")?,
                        application_control_code: get(a, "control_code")?,
                        descriptors: descriptors(a, cx, true, &["application_identifier"])?,
                    })
                })
                .collect::<R<_>>()?,
        }),
        "GENERIC_LONG_TABLE" => TableDef::GenericLong(GenericLongDef {
            table_id: get(n, "table_id")?,
            table_id_extension: get_or(n, "table_id_ext", 0xFFFF)?,
            private_indicator: boolean(n, "private", true)?,
            sections: n.children_named("section").map(Node::hex).collect(),
        }),
        "GENERIC_SHORT_TABLE" => TableDef::GenericShort(GenericShortDef {
            table_id: get(n, "table_id")?,
            private_indicator: boolean(n, "private", true)?,
            payload: n.hex(),
        }),
        _ => {
            cx.warn(format!(
                "the table <{}> is not supported and was left out; import it as binary \
                 sections (compile the XML with tstabcomp)",
                n.name
            ));
            return Ok(None);
        }
    };
    Ok(Some(def))
}

/// A short name for a table: its type and main id.
fn name_of(def: &TableDef) -> String {
    match def {
        TableDef::Pat(t) => format!("PAT {}", t.transport_stream_id),
        TableDef::Pmt(t) => format!("PMT {}", t.program_number),
        TableDef::Cat(_) => "CAT".to_owned(),
        TableDef::Nit(t) => format!("NIT {}", t.network_id),
        TableDef::Bat(t) => format!("BAT {}", t.bouquet_id),
        TableDef::Sdt(t) => format!("SDT {}", t.transport_stream_id),
        TableDef::Eit(t) => format!("EIT {}", t.service_id),
        TableDef::Tdt(_) => "TDT".to_owned(),
        TableDef::Tot(_) => "TOT".to_owned(),
        TableDef::Ait(t) => format!("AIT {:#x}", t.application_type),
        TableDef::GenericLong(t) => format!("Table {:#04x}", t.table_id),
        TableDef::GenericShort(t) => format!("Table {:#04x}", t.table_id),
    }
}

/// Imports the tables of a TSDuck XML document.
///
/// # Errors
///
/// Fails on malformed XML, a root element other than `<tsduck>`, a document over
/// [`MAX_XML_BYTES`] and a table with a missing or invalid attribute (the message names the
/// table).
pub fn import_tsduck_xml(xml: &str) -> Result<TsduckImport, String> {
    if xml.len() > MAX_XML_BYTES {
        return Err(format!(
            "the file is larger than {} MiB",
            MAX_XML_BYTES / 1024 / 1024
        ));
    }
    let root = parse_tree(xml)?;
    if !root.name.eq_ignore_ascii_case("tsduck") {
        return Err(format!(
            "the root element is <{}>, a TSDuck table file starts with <tsduck>",
            root.name
        ));
    }
    let mut out = TsduckImport::default();
    for (i, n) in root.children.iter().enumerate() {
        let mut cx = Cx {
            warnings: &mut out.warnings,
            path: format!("<{}> (table {})", n.name, i + 1),
        };
        let def = table(n, &mut cx).map_err(|e| format!("<{}> (table {}): {e}", n.name, i + 1))?;
        let Some(def) = def else { continue };
        let pid = n
            .child("metadata")
            .map(|m| get_opt::<u16>(m, "PID"))
            .transpose()
            .map_err(|e| format!("<{}> (table {}): {e}", n.name, i + 1))?
            .flatten();
        out.tables.push(CustomTable {
            name: Some(name_of(&def)),
            enabled: true,
            pid,
            table: Some(def),
            ..CustomTable::default()
        });
    }
    if out.tables.is_empty() && out.warnings.is_empty() {
        out.warnings.push("the file contains no tables".to_owned());
    }
    Ok(out)
}
