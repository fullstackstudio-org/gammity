//! Descriptors: raw tag/length/data triples plus typed views of the common ones.
//!
//! Tables keep descriptors as raw [`Descriptor`] values so that parse/serialize is byte-exact
//! for any descriptor, known or not. [`Descriptor::known`] decodes the descriptors gammity
//! needs to understand into a [`KnownDescriptor`], and [`KnownDescriptor::to_descriptor`]
//! turns a typed value back into raw form for tables that gammity generates itself.

use std::fmt;

use crate::delivery::{
    CableDelivery, EXT_TAG_T2_DELIVERY, SatelliteDelivery, T2Delivery, TerrestrialDelivery,
};
use crate::psi::PsiError;
use crate::psi::tdt_tot::UtcTime;
use crate::text::{Charset, DvbString, encode_bounded};

/// Descriptor tags used in this crate.
pub mod tag {
    /// ISO/IEC 13818-1 registration_descriptor.
    pub const REGISTRATION: u8 = 0x05;
    /// ISO/IEC 13818-1 CA_descriptor.
    pub const CA: u8 = 0x09;
    /// ISO/IEC 13818-1 ISO_639_language_descriptor.
    pub const ISO_639_LANGUAGE: u8 = 0x0A;
    /// ETSI EN 300 468 teletext_descriptor.
    pub const TELETEXT: u8 = 0x56;
    /// ETSI EN 300 468 subtitling_descriptor.
    pub const SUBTITLING: u8 = 0x59;
    /// ETSI EN 300 468 AC-3_descriptor.
    pub const AC3: u8 = 0x6A;
    /// ETSI EN 300 468 enhanced_AC-3_descriptor.
    pub const EAC3: u8 = 0x7A;
    /// ETSI EN 300 468 DTS_descriptor.
    pub const DTS: u8 = 0x7B;
    /// ETSI EN 300 468 AAC_descriptor.
    pub const AAC: u8 = 0x7C;
    /// ATSC A/52 AC-3 audio descriptor (used with stream type 0x81).
    pub const ATSC_AC3: u8 = 0x81;
    /// ETSI EN 300 468 VBI_teletext_descriptor.
    pub const VBI_TELETEXT: u8 = 0x46;
    /// ETSI EN 300 468 network_name_descriptor.
    pub const NETWORK_NAME: u8 = 0x40;
    /// ETSI EN 300 468 service_list_descriptor.
    pub const SERVICE_LIST: u8 = 0x41;
    /// ETSI EN 300 468 satellite_delivery_system_descriptor.
    pub const SATELLITE_DELIVERY: u8 = 0x43;
    /// ETSI EN 300 468 cable_delivery_system_descriptor.
    pub const CABLE_DELIVERY: u8 = 0x44;
    /// ETSI EN 300 468 terrestrial_delivery_system_descriptor.
    pub const TERRESTRIAL_DELIVERY: u8 = 0x5A;
    /// ETSI EN 300 468 extension_descriptor (carries the T2 delivery system descriptor).
    pub const EXTENSION: u8 = 0x7F;
    /// ETSI EN 300 468 service_descriptor.
    pub const SERVICE: u8 = 0x48;
    /// ETSI EN 300 468 short_event_descriptor.
    pub const SHORT_EVENT: u8 = 0x4D;
    /// ETSI EN 300 468 extended_event_descriptor.
    pub const EXTENDED_EVENT: u8 = 0x4E;
    /// ETSI EN 300 468 content_descriptor.
    pub const CONTENT: u8 = 0x54;
    /// ETSI EN 300 468 parental_rating_descriptor.
    pub const PARENTAL_RATING: u8 = 0x55;
    /// ETSI EN 300 468 local_time_offset_descriptor.
    pub const LOCAL_TIME_OFFSET: u8 = 0x58;
    /// ETSI EN 300 468 private_data_specifier_descriptor.
    pub const PRIVATE_DATA_SPECIFIER: u8 = 0x5F;
    /// EACEM / NorDig (v1) logical_channel_descriptor (a private descriptor).
    pub const LOGICAL_CHANNEL: u8 = 0x83;
    /// NorDig v2 logical_channel_descriptor (a private descriptor).
    pub const LOGICAL_CHANNEL_V2: u8 = 0x87;
}

/// `private_data_specifier` value of EACEM (used with the logical channel descriptor).
pub const PDS_EACEM: u32 = 0x0000_0028;
/// `private_data_specifier` value of NorDig.
pub const PDS_NORDIG: u32 = 0x0000_0029;

/// A raw descriptor: tag plus up to 255 bytes of data.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Descriptor {
    /// `descriptor_tag`.
    pub tag: u8,
    /// The descriptor payload (without tag and length bytes).
    pub data: Vec<u8>,
}

impl Descriptor {
    /// Creates a descriptor, rejecting payloads longer than 255 bytes.
    pub fn new(tag: u8, data: Vec<u8>) -> Result<Self, PsiError> {
        if data.len() > usize::from(u8::MAX) {
            return Err(PsiError::TooLong(data.len()));
        }
        Ok(Self { tag, data })
    }

    /// Size on the wire (tag + length + data).
    #[must_use]
    pub fn encoded_len(&self) -> usize {
        2 + self.data.len()
    }

    /// Parses a descriptor loop that fills `bytes` exactly.
    pub fn parse_loop(mut bytes: &[u8]) -> Result<Vec<Self>, PsiError> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let (&tag, rest) = bytes.split_first().ok_or(PsiError::Truncated)?;
            let (&len, rest) = rest.split_first().ok_or(PsiError::Truncated)?;
            let (data, rest) = rest
                .split_at_checked(usize::from(len))
                .ok_or(PsiError::Truncated)?;
            out.push(Self {
                tag,
                data: data.to_vec(),
            });
            bytes = rest;
        }
        Ok(out)
    }

    /// Total encoded size of a descriptor loop.
    #[must_use]
    pub fn loop_len(descriptors: &[Self]) -> usize {
        descriptors.iter().map(Self::encoded_len).sum()
    }

    /// Writes a descriptor loop (without a length prefix).
    ///
    /// Descriptors built through the public fields can exceed 255 bytes of data; those are
    /// rejected with [`PsiError::TooLong`] and nothing is written for them.
    pub fn write_loop(descriptors: &[Self], out: &mut Vec<u8>) -> Result<(), PsiError> {
        for d in descriptors {
            let len = u8::try_from(d.data.len()).map_err(|_| PsiError::TooLong(d.data.len()))?;
            out.push(d.tag);
            out.push(len);
            out.extend_from_slice(&d.data);
        }
        Ok(())
    }

    /// Decodes this descriptor if its tag is one gammity knows.
    ///
    /// Returns `Ok(None)` for unknown tags and an error if a known descriptor is malformed.
    pub fn known(&self) -> Result<Option<KnownDescriptor>, PsiError> {
        KnownDescriptor::parse(self.tag, &self.data)
    }
}

/// A three-letter ISO 639-2 language code as carried in descriptors.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Language(pub [u8; 3]);

impl Language {
    /// The code as a string, if it is valid UTF-8 (normally lowercase ASCII).
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &b in &self.0 {
            let c = if b.is_ascii_graphic() { b as char } else { '?' };
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Language(\"{self}\")")
    }
}

/// One entry of an ISO 639 language descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Iso639Entry {
    /// Language code.
    pub language: Language,
    /// `audio_type` (0 undefined, 1 clean effects, 2 hearing impaired, 3 visual impaired commentary).
    pub audio_type: u8,
}

/// CA descriptor contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaDescriptor {
    /// `CA_system_ID`.
    pub ca_system_id: u16,
    /// PID carrying ECMs (in a PMT) or EMMs (in a CAT).
    pub ca_pid: u16,
    /// Remaining private data bytes.
    pub private_data: Vec<u8>,
}

/// DVB AC-3 descriptor contents (tag 0x6A).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ac3Descriptor {
    /// `component_type`, if present.
    pub component_type: Option<u8>,
    /// `bsid`, if present.
    pub bsid: Option<u8>,
    /// `mainid`, if present.
    pub mainid: Option<u8>,
    /// `asvc`, if present.
    pub asvc: Option<u8>,
    /// `additional_info` bytes.
    pub additional_info: Vec<u8>,
}

/// DVB enhanced AC-3 descriptor contents (tag 0x7A).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Eac3Descriptor {
    /// `component_type`, if present.
    pub component_type: Option<u8>,
    /// `bsid`, if present.
    pub bsid: Option<u8>,
    /// `mainid`, if present.
    pub mainid: Option<u8>,
    /// `asvc`, if present.
    pub asvc: Option<u8>,
    /// `mixinfoexists`.
    pub mix_info_exists: bool,
    /// `substream1`, if present.
    pub substream1: Option<u8>,
    /// `substream2`, if present.
    pub substream2: Option<u8>,
    /// `substream3`, if present.
    pub substream3: Option<u8>,
    /// `additional_info` bytes.
    pub additional_info: Vec<u8>,
}

/// Extension tag of the Opus audio descriptor (ETSI TS 102 366 annex / "Opus in MPEG-TS"),
/// carried in an extension descriptor (tag 0x7F).
pub const EXT_TAG_OPUS_AUDIO: u8 = 0x80;

/// Opus audio descriptor contents (extension descriptor, extension tag 0x80).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusDescriptor {
    /// `channel_config_code`: 1 to 8 name the Opus channel mapping family 0 and 1 layouts with
    /// that many channels (1 mono, 2 stereo, 6 5.1, 8 7.1); `0x81` is a dual mono pair.
    pub channel_config_code: u8,
}

impl OpusDescriptor {
    /// The number of channels the code stands for, if it is one gammity knows.
    #[must_use]
    pub fn channels(self) -> Option<u8> {
        match self.channel_config_code {
            n @ 1..=8 => Some(n),
            0x81 => Some(2),
            _ => None,
        }
    }
}

/// One entry of a teletext descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeletextEntry {
    /// Language code.
    pub language: Language,
    /// 5-bit `teletext_type` (1 initial page, 2 subtitle page, 5 subtitle for hearing impaired, ...).
    pub teletext_type: u8,
    /// 3-bit `teletext_magazine_number`.
    pub magazine: u8,
    /// `teletext_page_number` (two BCD digits).
    pub page: u8,
}

/// One entry of a DVB subtitling descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitlingEntry {
    /// Language code.
    pub language: Language,
    /// `subtitling_type`.
    pub subtitling_type: u8,
    /// `composition_page_id`.
    pub composition_page_id: u16,
    /// `ancillary_page_id`.
    pub ancillary_page_id: u16,
}

/// Largest descriptor payload.
const MAX_DESCRIPTOR_DATA: usize = 255;

/// Service descriptor contents (tag 0x48).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServiceDescriptor {
    /// `service_type` (0x01 digital TV, 0x02 radio, 0x16 H.264 SD, 0x19 H.264 HD, 0x1F HEVC, ...).
    pub service_type: u8,
    /// `service_provider_name`.
    pub provider_name: DvbString,
    /// `service_name`.
    pub service_name: DvbString,
}

impl ServiceDescriptor {
    /// Builds a service descriptor, shortening the names so that the descriptor fits.
    #[must_use]
    pub fn new(service_type: u8, provider: &str, name: &str, charset: Charset) -> Self {
        // service_type + two length bytes.
        let budget = MAX_DESCRIPTOR_DATA - 3;
        let (service_name, _) = encode_bounded(name, charset, budget);
        let (provider_name, _) = encode_bounded(provider, charset, budget - service_name.len());
        Self {
            service_type,
            provider_name: DvbString(provider_name),
            service_name: DvbString(service_name),
        }
    }
}

/// Short event descriptor contents (tag 0x4D).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortEventDescriptor {
    /// `ISO_639_language_code`.
    pub language: Language,
    /// `event_name`.
    pub event_name: DvbString,
    /// `text` (short description).
    pub text: DvbString,
}

impl ShortEventDescriptor {
    /// Builds a short event descriptor; the name is kept whole if possible and the text gets
    /// the remaining room.
    #[must_use]
    pub fn new(language: Language, name: &str, text: &str, charset: Charset) -> Self {
        // Language code + two length bytes.
        let budget = MAX_DESCRIPTOR_DATA - 5;
        let (event_name, _) = encode_bounded(name, charset, budget);
        let (text, _) = encode_bounded(text, charset, budget - event_name.len());
        Self {
            language,
            event_name: DvbString(event_name),
            text: DvbString(text),
        }
    }
}

/// One item (description + value) of an extended event descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedEventItem {
    /// `item_description`, e.g. "Director".
    pub description: DvbString,
    /// `item`.
    pub item: DvbString,
}

/// Extended event descriptor contents (tag 0x4E).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedEventDescriptor {
    /// 4-bit `descriptor_number`.
    pub descriptor_number: u8,
    /// 4-bit `last_descriptor_number`.
    pub last_descriptor_number: u8,
    /// `ISO_639_language_code`.
    pub language: Language,
    /// Items.
    pub items: Vec<ExtendedEventItem>,
    /// `text` (this descriptor's part of the long description).
    pub text: DvbString,
}

/// Room for text in an extended event descriptor without items.
const EXTENDED_EVENT_TEXT_ROOM: usize = MAX_DESCRIPTOR_DATA - 6;

impl ExtendedEventDescriptor {
    /// Splits a long description over as many descriptors as needed (at most 16, the rest is
    /// cut off). Every part is encoded on its own (selector included) and no character is
    /// split between descriptors. Empty text gives no descriptors.
    #[must_use]
    pub fn split(language: Language, text: &str, charset: Charset) -> Vec<Self> {
        let mut parts = Vec::new();
        let mut rest = text;
        while !rest.is_empty() && parts.len() < 16 {
            let (encoded, used) = encode_bounded(rest, charset, EXTENDED_EVENT_TEXT_ROOM);
            if used == 0 {
                break;
            }
            rest = rest.get(used..).unwrap_or_default();
            // Text made only of dropped control characters encodes to nothing.
            if !encoded.is_empty() {
                parts.push(DvbString(encoded));
            }
        }
        let last = u8::try_from(parts.len().saturating_sub(1)).unwrap_or(15);
        parts
            .into_iter()
            .zip(0u8..)
            .map(|(text, number)| Self {
                descriptor_number: number,
                last_descriptor_number: last,
                language,
                items: Vec::new(),
                text,
            })
            .collect()
    }

    /// Joins the text of a set of extended event descriptors (decoded part by part, in
    /// `descriptor_number` order).
    #[must_use]
    pub fn join(descriptors: &[Self]) -> String {
        let mut sorted: Vec<&Self> = descriptors.iter().collect();
        sorted.sort_by_key(|d| d.descriptor_number);
        sorted.iter().map(|d| d.text.decode()).collect()
    }
}

/// One entry of a content descriptor (tag 0x54).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentEntry {
    /// `content_nibble_level_1` (genre: 0x1 movie, 0x2 news, 0x4 sports, ...).
    pub level1: u8,
    /// `content_nibble_level_2`.
    pub level2: u8,
    /// `user_byte`.
    pub user_byte: u8,
}

/// One entry of a parental rating descriptor (tag 0x55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentalRatingEntry {
    /// ISO 3166 `country_code`.
    pub country: [u8; 3],
    /// `rating` (0x01..=0x0F: minimum age = rating + 3).
    pub rating: u8,
}

impl ParentalRatingEntry {
    /// The minimum age, for ratings 0x01..=0x0F.
    #[must_use]
    pub fn minimum_age(&self) -> Option<u8> {
        (1..=0x0F).contains(&self.rating).then(|| self.rating + 3)
    }
}

/// One entry of a service list descriptor (tag 0x41).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceListEntry {
    /// `service_id`.
    pub service_id: u16,
    /// `service_type`.
    pub service_type: u8,
}

/// One entry of a logical channel descriptor (tag 0x83, EACEM or NorDig v1).
///
/// EACEM uses a 10-bit channel number after five reserved bits, NorDig v1 a 14-bit number
/// after one reserved bit. Parsing reads 14 bits unless bits 10..=13 are all set (EACEM
/// reserved bits; no valid NorDig number reaches 15360), so both variants decode correctly.
/// Writing uses the NorDig layout with the reserved bit set, which EACEM receivers read as
/// the same number for channels below 1024.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LcnEntry {
    /// `service_id`.
    pub service_id: u16,
    /// `visible_service_flag`.
    pub visible: bool,
    /// `logical_channel_number`.
    pub lcn: u16,
}

/// One channel list of a NorDig v2 logical channel descriptor (tag 0x87).
///
/// The channel numbers use 10 bits in this descriptor, so `lcn` must be at most 1023.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LcnV2List {
    /// `channel_list_id`.
    pub list_id: u8,
    /// `channel_list_name`.
    pub list_name: DvbString,
    /// ISO 3166 `country_code`.
    pub country: [u8; 3],
    /// The services of the list.
    pub entries: Vec<LcnEntry>,
}

/// Wire layout of the logical channel descriptor with tag 0x83.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LcnLayout {
    /// EACEM: 10-bit channel number after five reserved bits (all set), `private_data_specifier`
    /// [`PDS_EACEM`].
    Eacem,
    /// NorDig v1: 14-bit channel number after one reserved bit (set), `private_data_specifier`
    /// [`PDS_NORDIG`].
    NordigV1,
}

/// One entry of a local time offset descriptor (tag 0x58).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimeOffsetEntry {
    /// ISO 3166 `country_code`.
    pub country: [u8; 3],
    /// 6-bit `country_region_id`.
    pub region_id: u8,
    /// `local_time_offset_polarity`: `true` means local time is behind UTC.
    pub negative: bool,
    /// `local_time_offset` in minutes.
    pub offset_minutes: u16,
    /// `time_of_change`.
    pub time_of_change: UtcTime,
    /// `next_time_offset` in minutes (same polarity).
    pub next_offset_minutes: u16,
}

impl LocalTimeOffsetEntry {
    /// The current offset from UTC in signed minutes.
    #[must_use]
    pub fn offset(&self) -> i32 {
        let m = i32::from(self.offset_minutes);
        if self.negative { -m } else { m }
    }

    /// The offset after `time_of_change` in signed minutes.
    #[must_use]
    pub fn next_offset(&self) -> i32 {
        let m = i32::from(self.next_offset_minutes);
        if self.negative { -m } else { m }
    }
}

/// Decodes a 4-digit BCD `hhmm` value into minutes.
fn bcd_hhmm_to_minutes(v: u16) -> Option<u16> {
    let [h, m] = v.to_be_bytes();
    let h = bcd_byte(h)?;
    let m = bcd_byte(m)?;
    (m < 60).then_some(u16::from(h) * 60 + u16::from(m))
}

/// Encodes minutes as a 4-digit BCD `hhmm` value (hours wrap at 100).
fn minutes_to_bcd_hhmm(minutes: u16) -> u16 {
    let h = ((minutes / 60) % 100) as u8;
    let m = (minutes % 60) as u8;
    u16::from_be_bytes([to_bcd(h), to_bcd(m)])
}

/// Decodes one BCD byte (two digits).
pub(crate) fn bcd_byte(b: u8) -> Option<u8> {
    let (hi, lo) = (b >> 4, b & 0x0F);
    (hi <= 9 && lo <= 9).then_some(hi * 10 + lo)
}

/// Encodes 0..=99 as one BCD byte.
pub(crate) fn to_bcd(v: u8) -> u8 {
    ((v / 10 % 10) << 4) | (v % 10)
}

/// Splits `data` into a length-prefixed field and the rest.
fn take_prefixed(data: &[u8]) -> Result<(&[u8], &[u8]), PsiError> {
    let (&len, rest) = data.split_first().ok_or(PsiError::Truncated)?;
    rest.split_at_checked(usize::from(len))
        .ok_or(PsiError::Truncated)
}

/// Appends a length-prefixed field.
fn push_prefixed(d: &mut Vec<u8>, field: &[u8]) -> Result<(), PsiError> {
    d.push(u8::try_from(field.len()).map_err(|_| PsiError::TooLong(field.len()))?);
    d.extend_from_slice(field);
    Ok(())
}

/// Checks that `data` consists of whole `N`-byte entries.
fn whole_entries<'a, const N: usize>(
    data: &'a [u8],
    what: &'static str,
) -> Result<&'a [[u8; N]], PsiError> {
    let (entries, rest) = data.as_chunks::<N>();
    if rest.is_empty() {
        Ok(entries)
    } else {
        Err(PsiError::Malformed(what))
    }
}

/// Parses the body of a NorDig v2 logical channel descriptor.
fn parse_lcn_v2(mut data: &[u8]) -> Result<Vec<LcnV2List>, PsiError> {
    let mut lists = Vec::new();
    while !data.is_empty() {
        let (&list_id, rest) = data.split_first().ok_or(PsiError::Truncated)?;
        let (name, rest) = take_prefixed(rest)?;
        let (country, rest) = rest.split_at_checked(3).ok_or(PsiError::Truncated)?;
        let (entries, rest) = take_prefixed(rest)?;
        let entries = whole_entries::<4>(entries, "NorDig v2 logical channel list length")?
            .iter()
            .map(|&[a, b, c, d]| {
                let word = u16::from_be_bytes([c, d]);
                LcnEntry {
                    service_id: u16::from_be_bytes([a, b]),
                    visible: word & 0x8000 != 0,
                    lcn: word & 0x03FF,
                }
            })
            .collect();
        lists.push(LcnV2List {
            list_id,
            list_name: DvbString(name.to_vec()),
            country: country.try_into().map_err(|_| PsiError::Truncated)?,
            entries,
        });
        data = rest;
    }
    Ok(lists)
}

/// Appends one channel list of a NorDig v2 logical channel descriptor.
fn write_lcn_v2_list(list: &LcnV2List, d: &mut Vec<u8>) -> Result<(), PsiError> {
    d.push(list.list_id);
    push_prefixed(d, list.list_name.as_bytes())?;
    d.extend_from_slice(&list.country);
    let mut entries = Vec::with_capacity(list.entries.len() * 4);
    for e in &list.entries {
        if e.lcn > 0x03FF {
            return Err(PsiError::Malformed("NorDig v2 logical channel number"));
        }
        entries.extend_from_slice(&e.service_id.to_be_bytes());
        let word = (u16::from(e.visible) << 15) | 0x7C00 | e.lcn;
        entries.extend_from_slice(&word.to_be_bytes());
    }
    push_prefixed(d, &entries)
}

/// Service list descriptors for `entries`, split so that each fits 255 bytes (85 services).
/// No entries give no descriptors.
pub fn service_list_descriptors(entries: &[ServiceListEntry]) -> Result<Vec<Descriptor>, PsiError> {
    entries
        .chunks(MAX_DESCRIPTOR_DATA / 3)
        .map(|chunk| KnownDescriptor::ServiceList(chunk.to_vec()).to_descriptor())
        .collect()
}

/// The descriptors that carry a logical channel list in the transport stream loop of a NIT:
/// a `private_data_specifier` descriptor followed by one or more tag 0x83 descriptors (63
/// services each). Visible and hidden services are both listed. No entries give no
/// descriptors. Fails when a channel number does not fit the layout (EACEM 1023, NorDig v1
/// 16383).
pub fn lcn_descriptors(
    layout: LcnLayout,
    entries: &[LcnEntry],
) -> Result<Vec<Descriptor>, PsiError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let (pds, max_lcn, reserved) = match layout {
        LcnLayout::Eacem => (PDS_EACEM, 0x03FF, 0x7C00),
        LcnLayout::NordigV1 => (PDS_NORDIG, 0x3FFF, 0x4000),
    };
    let mut out = vec![KnownDescriptor::PrivateDataSpecifier(pds).to_descriptor()?];
    for chunk in entries.chunks(MAX_DESCRIPTOR_DATA / 4) {
        let mut data = Vec::with_capacity(chunk.len() * 4);
        for e in chunk {
            if e.lcn > max_lcn {
                return Err(PsiError::Malformed("logical channel number"));
            }
            data.extend_from_slice(&e.service_id.to_be_bytes());
            let word = (u16::from(e.visible) << 15) | reserved | e.lcn;
            data.extend_from_slice(&word.to_be_bytes());
        }
        out.push(Descriptor::new(tag::LOGICAL_CHANNEL, data)?);
    }
    Ok(out)
}

/// The descriptors that carry a NorDig v2 channel list in the transport stream loop of a NIT:
/// a NorDig `private_data_specifier` descriptor followed by one or more tag 0x87 descriptors.
/// A list that does not fit one descriptor is continued in the next with the same
/// `channel_list_id`. No entries give no descriptors.
pub fn lcn_v2_descriptors(
    list_id: u8,
    list_name: &DvbString,
    country: [u8; 3],
    entries: &[LcnEntry],
) -> Result<Vec<Descriptor>, PsiError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    // list_id + name length + name + country + entries length.
    let room = MAX_DESCRIPTOR_DATA
        .checked_sub(1 + 1 + list_name.len() + 3 + 1)
        .map(|r| r / 4)
        .filter(|&n| n > 0)
        .ok_or(PsiError::TooLong(list_name.len()))?;
    let mut out = vec![KnownDescriptor::PrivateDataSpecifier(PDS_NORDIG).to_descriptor()?];
    for chunk in entries.chunks(room) {
        out.push(
            KnownDescriptor::LogicalChannelV2(vec![LcnV2List {
                list_id,
                list_name: list_name.clone(),
                country,
                entries: chunk.to_vec(),
            }])
            .to_descriptor()?,
        );
    }
    Ok(out)
}

/// Typed form of the descriptors gammity understands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KnownDescriptor {
    /// Registration descriptor (tag 0x05).
    Registration {
        /// `format_identifier`, e.g. `b"HEVC"`, `b"AC-3"`.
        format_identifier: [u8; 4],
        /// `additional_identification_info`.
        additional: Vec<u8>,
    },
    /// CA descriptor (tag 0x09).
    Ca(CaDescriptor),
    /// ISO 639 language descriptor (tag 0x0A).
    Iso639(Vec<Iso639Entry>),
    /// DVB AC-3 descriptor (tag 0x6A).
    Ac3(Ac3Descriptor),
    /// DVB enhanced AC-3 descriptor (tag 0x7A).
    Eac3(Eac3Descriptor),
    /// Teletext descriptor (tag 0x56).
    Teletext(Vec<TeletextEntry>),
    /// DVB subtitling descriptor (tag 0x59).
    Subtitling(Vec<SubtitlingEntry>),
    /// Network name descriptor (tag 0x40).
    NetworkName(DvbString),
    /// Service list descriptor (tag 0x41).
    ServiceList(Vec<ServiceListEntry>),
    /// Service descriptor (tag 0x48).
    Service(ServiceDescriptor),
    /// Short event descriptor (tag 0x4D).
    ShortEvent(ShortEventDescriptor),
    /// Extended event descriptor (tag 0x4E).
    ExtendedEvent(ExtendedEventDescriptor),
    /// Content descriptor (tag 0x54).
    Content(Vec<ContentEntry>),
    /// Parental rating descriptor (tag 0x55).
    ParentalRating(Vec<ParentalRatingEntry>),
    /// Local time offset descriptor (tag 0x58).
    LocalTimeOffset(Vec<LocalTimeOffsetEntry>),
    /// Logical channel descriptor (tag 0x83, EACEM / NorDig v1).
    LogicalChannel(Vec<LcnEntry>),
    /// NorDig v2 logical channel descriptor (tag 0x87).
    LogicalChannelV2(Vec<LcnV2List>),
    /// Private data specifier descriptor (tag 0x5F): says whose private descriptors follow.
    PrivateDataSpecifier(u32),
    /// Cable delivery system descriptor (tag 0x44).
    CableDelivery(CableDelivery),
    /// Satellite delivery system descriptor (tag 0x43).
    SatelliteDelivery(SatelliteDelivery),
    /// Terrestrial delivery system descriptor (tag 0x5A).
    TerrestrialDelivery(TerrestrialDelivery),
    /// T2 delivery system descriptor (extension descriptor, tag 0x7F, extension tag 0x04).
    T2Delivery(T2Delivery),
    /// Opus audio descriptor (extension descriptor, tag 0x7F, extension tag 0x80).
    Opus(OpusDescriptor),
}

/// Reads optional fields in flag order from `data`, advancing it.
fn take_optional(present: bool, data: &mut &[u8]) -> Result<Option<u8>, PsiError> {
    if !present {
        return Ok(None);
    }
    let (&b, rest) = data.split_first().ok_or(PsiError::Truncated)?;
    *data = rest;
    Ok(Some(b))
}

impl KnownDescriptor {
    /// Decodes a descriptor payload for `tag`. Returns `Ok(None)` for unknown tags.
    pub fn parse(tag: u8, data: &[u8]) -> Result<Option<Self>, PsiError> {
        let parsed = match tag {
            tag::REGISTRATION => {
                let (id, additional) = data.split_at_checked(4).ok_or(PsiError::Truncated)?;
                Self::Registration {
                    format_identifier: id.try_into().map_err(|_| PsiError::Truncated)?,
                    additional: additional.to_vec(),
                }
            }
            tag::CA => {
                let (head, private) = data.split_at_checked(4).ok_or(PsiError::Truncated)?;
                let [a, b, c, d] = <[u8; 4]>::try_from(head).map_err(|_| PsiError::Truncated)?;
                Self::Ca(CaDescriptor {
                    ca_system_id: u16::from_be_bytes([a, b]),
                    ca_pid: u16::from_be_bytes([c & 0x1F, d]),
                    private_data: private.to_vec(),
                })
            }
            tag::ISO_639_LANGUAGE => {
                if !data.len().is_multiple_of(4) {
                    return Err(PsiError::Malformed("ISO 639 descriptor length"));
                }
                Self::Iso639(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&[a, b, c, audio_type]| Iso639Entry {
                            language: Language([a, b, c]),
                            audio_type,
                        })
                        .collect(),
                )
            }
            tag::TELETEXT => {
                if !data.len().is_multiple_of(5) {
                    return Err(PsiError::Malformed("teletext descriptor length"));
                }
                Self::Teletext(
                    data.as_chunks::<5>()
                        .0
                        .iter()
                        .map(|&[a, b, c, tm, page]| TeletextEntry {
                            language: Language([a, b, c]),
                            teletext_type: tm >> 3,
                            magazine: tm & 0x07,
                            page,
                        })
                        .collect(),
                )
            }
            tag::SUBTITLING => {
                if !data.len().is_multiple_of(8) {
                    return Err(PsiError::Malformed("subtitling descriptor length"));
                }
                Self::Subtitling(
                    data.as_chunks::<8>()
                        .0
                        .iter()
                        .map(
                            |&[a, b, c, subtitling_type, c0, c1, a0, a1]| SubtitlingEntry {
                                language: Language([a, b, c]),
                                subtitling_type,
                                composition_page_id: u16::from_be_bytes([c0, c1]),
                                ancillary_page_id: u16::from_be_bytes([a0, a1]),
                            },
                        )
                        .collect(),
                )
            }
            tag::AC3 => {
                let (&flags, mut rest) = data.split_first().ok_or(PsiError::Truncated)?;
                let component_type = take_optional(flags & 0x80 != 0, &mut rest)?;
                let bsid = take_optional(flags & 0x40 != 0, &mut rest)?;
                let mainid = take_optional(flags & 0x20 != 0, &mut rest)?;
                let asvc = take_optional(flags & 0x10 != 0, &mut rest)?;
                Self::Ac3(Ac3Descriptor {
                    component_type,
                    bsid,
                    mainid,
                    asvc,
                    additional_info: rest.to_vec(),
                })
            }
            tag::EAC3 => {
                let (&flags, mut rest) = data.split_first().ok_or(PsiError::Truncated)?;
                let component_type = take_optional(flags & 0x80 != 0, &mut rest)?;
                let bsid = take_optional(flags & 0x40 != 0, &mut rest)?;
                let mainid = take_optional(flags & 0x20 != 0, &mut rest)?;
                let asvc = take_optional(flags & 0x10 != 0, &mut rest)?;
                let substream1 = take_optional(flags & 0x04 != 0, &mut rest)?;
                let substream2 = take_optional(flags & 0x02 != 0, &mut rest)?;
                let substream3 = take_optional(flags & 0x01 != 0, &mut rest)?;
                Self::Eac3(Eac3Descriptor {
                    component_type,
                    bsid,
                    mainid,
                    asvc,
                    mix_info_exists: flags & 0x08 != 0,
                    substream1,
                    substream2,
                    substream3,
                    additional_info: rest.to_vec(),
                })
            }
            tag::NETWORK_NAME => Self::NetworkName(DvbString(data.to_vec())),
            tag::SERVICE_LIST => Self::ServiceList(
                whole_entries::<3>(data, "service list descriptor length")?
                    .iter()
                    .map(|&[a, b, service_type]| ServiceListEntry {
                        service_id: u16::from_be_bytes([a, b]),
                        service_type,
                    })
                    .collect(),
            ),
            tag::SERVICE => {
                let (&service_type, rest) = data.split_first().ok_or(PsiError::Truncated)?;
                let (provider, rest) = take_prefixed(rest)?;
                let (name, rest) = take_prefixed(rest)?;
                if !rest.is_empty() {
                    return Err(PsiError::LengthMismatch);
                }
                Self::Service(ServiceDescriptor {
                    service_type,
                    provider_name: DvbString(provider.to_vec()),
                    service_name: DvbString(name.to_vec()),
                })
            }
            tag::SHORT_EVENT => {
                let (lang, rest) = data.split_at_checked(3).ok_or(PsiError::Truncated)?;
                let (name, rest) = take_prefixed(rest)?;
                let (text, rest) = take_prefixed(rest)?;
                if !rest.is_empty() {
                    return Err(PsiError::LengthMismatch);
                }
                Self::ShortEvent(ShortEventDescriptor {
                    language: Language(lang.try_into().map_err(|_| PsiError::Truncated)?),
                    event_name: DvbString(name.to_vec()),
                    text: DvbString(text.to_vec()),
                })
            }
            tag::EXTENDED_EVENT => {
                let (head, rest) = data.split_at_checked(4).ok_or(PsiError::Truncated)?;
                let [numbers, l0, l1, l2] =
                    <[u8; 4]>::try_from(head).map_err(|_| PsiError::Truncated)?;
                let (mut item_bytes, rest) = take_prefixed(rest)?;
                let mut items = Vec::new();
                while !item_bytes.is_empty() {
                    let (description, r) = take_prefixed(item_bytes)?;
                    let (item, r) = take_prefixed(r)?;
                    items.push(ExtendedEventItem {
                        description: DvbString(description.to_vec()),
                        item: DvbString(item.to_vec()),
                    });
                    item_bytes = r;
                }
                let (text, rest) = take_prefixed(rest)?;
                if !rest.is_empty() {
                    return Err(PsiError::LengthMismatch);
                }
                Self::ExtendedEvent(ExtendedEventDescriptor {
                    descriptor_number: numbers >> 4,
                    last_descriptor_number: numbers & 0x0F,
                    language: Language([l0, l1, l2]),
                    items,
                    text: DvbString(text.to_vec()),
                })
            }
            tag::CONTENT => Self::Content(
                whole_entries::<2>(data, "content descriptor length")?
                    .iter()
                    .map(|&[n, user_byte]| ContentEntry {
                        level1: n >> 4,
                        level2: n & 0x0F,
                        user_byte,
                    })
                    .collect(),
            ),
            tag::PARENTAL_RATING => Self::ParentalRating(
                whole_entries::<4>(data, "parental rating descriptor length")?
                    .iter()
                    .map(|&[a, b, c, rating]| ParentalRatingEntry {
                        country: [a, b, c],
                        rating,
                    })
                    .collect(),
            ),
            tag::LOCAL_TIME_OFFSET => {
                let mut entries = Vec::new();
                for e in whole_entries::<13>(data, "local time offset descriptor length")? {
                    let [a, b, c, region, o0, o1, t0, t1, t2, t3, t4, n0, n1] = *e;
                    entries.push(LocalTimeOffsetEntry {
                        country: [a, b, c],
                        region_id: region >> 2,
                        negative: region & 0x01 != 0,
                        offset_minutes: bcd_hhmm_to_minutes(u16::from_be_bytes([o0, o1]))
                            .ok_or(PsiError::Malformed("local_time_offset"))?,
                        time_of_change: UtcTime([t0, t1, t2, t3, t4]),
                        next_offset_minutes: bcd_hhmm_to_minutes(u16::from_be_bytes([n0, n1]))
                            .ok_or(PsiError::Malformed("next_time_offset"))?,
                    });
                }
                Self::LocalTimeOffset(entries)
            }
            tag::LOGICAL_CHANNEL => Self::LogicalChannel(
                whole_entries::<4>(data, "logical channel descriptor length")?
                    .iter()
                    .map(|&[a, b, c, d]| {
                        let word = u16::from_be_bytes([c, d]);
                        let lcn = if word & 0x3C00 == 0x3C00 {
                            word & 0x03FF
                        } else {
                            word & 0x3FFF
                        };
                        LcnEntry {
                            service_id: u16::from_be_bytes([a, b]),
                            visible: word & 0x8000 != 0,
                            lcn,
                        }
                    })
                    .collect(),
            ),
            tag::LOGICAL_CHANNEL_V2 => Self::LogicalChannelV2(parse_lcn_v2(data)?),
            tag::PRIVATE_DATA_SPECIFIER => Self::PrivateDataSpecifier(u32::from_be_bytes(
                <[u8; 4]>::try_from(data).map_err(|_| {
                    if data.len() < 4 {
                        PsiError::Truncated
                    } else {
                        PsiError::LengthMismatch
                    }
                })?,
            )),
            tag::CABLE_DELIVERY => Self::CableDelivery(CableDelivery::parse(data)?),
            tag::SATELLITE_DELIVERY => Self::SatelliteDelivery(SatelliteDelivery::parse(data)?),
            tag::TERRESTRIAL_DELIVERY => {
                Self::TerrestrialDelivery(TerrestrialDelivery::parse(data)?)
            }
            tag::EXTENSION => match data.split_first() {
                Some((&EXT_TAG_T2_DELIVERY, rest)) => Self::T2Delivery(T2Delivery::parse(rest)?),
                Some((&EXT_TAG_OPUS_AUDIO, rest)) => Self::Opus(OpusDescriptor {
                    channel_config_code: *rest.first().ok_or(PsiError::Truncated)?,
                }),
                // Other extension descriptors are not decoded.
                Some(_) => return Ok(None),
                None => return Err(PsiError::Truncated),
            },
            _ => return Ok(None),
        };
        Ok(Some(parsed))
    }

    /// The descriptor tag of this value.
    #[must_use]
    pub fn tag(&self) -> u8 {
        match self {
            Self::Registration { .. } => tag::REGISTRATION,
            Self::Ca(_) => tag::CA,
            Self::Iso639(_) => tag::ISO_639_LANGUAGE,
            Self::Ac3(_) => tag::AC3,
            Self::Eac3(_) => tag::EAC3,
            Self::Teletext(_) => tag::TELETEXT,
            Self::Subtitling(_) => tag::SUBTITLING,
            Self::NetworkName(_) => tag::NETWORK_NAME,
            Self::ServiceList(_) => tag::SERVICE_LIST,
            Self::Service(_) => tag::SERVICE,
            Self::ShortEvent(_) => tag::SHORT_EVENT,
            Self::ExtendedEvent(_) => tag::EXTENDED_EVENT,
            Self::Content(_) => tag::CONTENT,
            Self::ParentalRating(_) => tag::PARENTAL_RATING,
            Self::LocalTimeOffset(_) => tag::LOCAL_TIME_OFFSET,
            Self::LogicalChannel(_) => tag::LOGICAL_CHANNEL,
            Self::LogicalChannelV2(_) => tag::LOGICAL_CHANNEL_V2,
            Self::PrivateDataSpecifier(_) => tag::PRIVATE_DATA_SPECIFIER,
            Self::CableDelivery(_) => tag::CABLE_DELIVERY,
            Self::SatelliteDelivery(_) => tag::SATELLITE_DELIVERY,
            Self::TerrestrialDelivery(_) => tag::TERRESTRIAL_DELIVERY,
            Self::T2Delivery(_) | Self::Opus(_) => tag::EXTENSION,
        }
    }

    /// Encodes the value as a raw descriptor (reserved bits set to 1).
    pub fn to_descriptor(&self) -> Result<Descriptor, PsiError> {
        let mut d = Vec::new();
        match self {
            Self::Registration {
                format_identifier,
                additional,
            } => {
                d.extend_from_slice(format_identifier);
                d.extend_from_slice(additional);
            }
            Self::Ca(ca) => {
                d.extend_from_slice(&ca.ca_system_id.to_be_bytes());
                d.extend_from_slice(&(0xE000 | (ca.ca_pid & 0x1FFF)).to_be_bytes());
                d.extend_from_slice(&ca.private_data);
            }
            Self::Iso639(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(e.audio_type);
                }
            }
            Self::Teletext(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(((e.teletext_type & 0x1F) << 3) | (e.magazine & 0x07));
                    d.push(e.page);
                }
            }
            Self::Subtitling(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(e.subtitling_type);
                    d.extend_from_slice(&e.composition_page_id.to_be_bytes());
                    d.extend_from_slice(&e.ancillary_page_id.to_be_bytes());
                }
            }
            Self::Ac3(a) => {
                let fields = [a.component_type, a.bsid, a.mainid, a.asvc];
                let flags = fields
                    .iter()
                    .zip([0x80u8, 0x40, 0x20, 0x10])
                    .filter(|(f, _)| f.is_some())
                    .fold(0x0F, |acc, (_, bit)| acc | bit);
                d.push(flags);
                d.extend(fields.iter().flatten());
                d.extend_from_slice(&a.additional_info);
            }
            Self::Eac3(e) => {
                let fields = [
                    (e.component_type, 0x80u8),
                    (e.bsid, 0x40),
                    (e.mainid, 0x20),
                    (e.asvc, 0x10),
                    (e.substream1, 0x04),
                    (e.substream2, 0x02),
                    (e.substream3, 0x01),
                ];
                let mut flags = if e.mix_info_exists { 0x08 } else { 0 };
                for (f, bit) in fields {
                    if f.is_some() {
                        flags |= bit;
                    }
                }
                d.push(flags);
                d.extend(fields.iter().filter_map(|(f, _)| *f));
                d.extend_from_slice(&e.additional_info);
            }
            Self::NetworkName(name) => d.extend_from_slice(name.as_bytes()),
            Self::ServiceList(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.service_id.to_be_bytes());
                    d.push(e.service_type);
                }
            }
            Self::Service(s) => {
                d.push(s.service_type);
                push_prefixed(&mut d, s.provider_name.as_bytes())?;
                push_prefixed(&mut d, s.service_name.as_bytes())?;
            }
            Self::ShortEvent(s) => {
                d.extend_from_slice(&s.language.0);
                push_prefixed(&mut d, s.event_name.as_bytes())?;
                push_prefixed(&mut d, s.text.as_bytes())?;
            }
            Self::ExtendedEvent(x) => {
                d.push(((x.descriptor_number & 0x0F) << 4) | (x.last_descriptor_number & 0x0F));
                d.extend_from_slice(&x.language.0);
                let mut items = Vec::new();
                for item in &x.items {
                    push_prefixed(&mut items, item.description.as_bytes())?;
                    push_prefixed(&mut items, item.item.as_bytes())?;
                }
                push_prefixed(&mut d, &items)?;
                push_prefixed(&mut d, x.text.as_bytes())?;
            }
            Self::Content(entries) => {
                for e in entries {
                    d.push(((e.level1 & 0x0F) << 4) | (e.level2 & 0x0F));
                    d.push(e.user_byte);
                }
            }
            Self::ParentalRating(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.country);
                    d.push(e.rating);
                }
            }
            Self::LocalTimeOffset(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.country);
                    d.push(((e.region_id & 0x3F) << 2) | 0x02 | u8::from(e.negative));
                    d.extend_from_slice(&minutes_to_bcd_hhmm(e.offset_minutes).to_be_bytes());
                    d.extend_from_slice(&e.time_of_change.0);
                    d.extend_from_slice(&minutes_to_bcd_hhmm(e.next_offset_minutes).to_be_bytes());
                }
            }
            Self::LogicalChannel(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.service_id.to_be_bytes());
                    let word = (u16::from(e.visible) << 15) | 0x4000 | (e.lcn & 0x3FFF);
                    d.extend_from_slice(&word.to_be_bytes());
                }
            }
            Self::LogicalChannelV2(lists) => {
                for list in lists {
                    write_lcn_v2_list(list, &mut d)?;
                }
            }
            Self::PrivateDataSpecifier(pds) => d.extend_from_slice(&pds.to_be_bytes()),
            Self::CableDelivery(c) => c.write(&mut d)?,
            Self::SatelliteDelivery(s) => s.write(&mut d)?,
            Self::TerrestrialDelivery(t) => t.write(&mut d),
            Self::T2Delivery(t2) => {
                d.push(EXT_TAG_T2_DELIVERY);
                t2.write(&mut d)?;
            }
            Self::Opus(o) => {
                d.push(EXT_TAG_OPUS_AUDIO);
                d.push(o.channel_config_code);
            }
        }
        Descriptor::new(self.tag(), d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(k: &KnownDescriptor) {
        let raw = k.to_descriptor().expect("encode");
        assert_eq!(raw.known().expect("decode").as_ref(), Some(k));
    }

    #[test]
    fn loop_parse_and_write() {
        let bytes = [
            0x0A, 4, b'n', b'l', b'd', 0, 0xFE, 0, 0x05, 4, b'H', b'E', b'V', b'C',
        ];
        let descs = Descriptor::parse_loop(&bytes).expect("parse");
        assert_eq!(descs.len(), 3);
        assert_eq!(descs[1].tag, 0xFE);
        assert!(descs[1].data.is_empty());
        assert_eq!(Descriptor::loop_len(&descs), bytes.len());
        let mut out = Vec::new();
        Descriptor::write_loop(&descs, &mut out).expect("write");
        assert_eq!(out, bytes);
    }

    #[test]
    fn truncated_loop_is_error() {
        assert_eq!(Descriptor::parse_loop(&[0x0A]), Err(PsiError::Truncated));
        assert_eq!(
            Descriptor::parse_loop(&[0x0A, 4, 1, 2]),
            Err(PsiError::Truncated)
        );
    }

    #[test]
    fn oversized_descriptor_rejected() {
        assert!(Descriptor::new(1, vec![0; 256]).is_err());
        let bad = Descriptor {
            tag: 1,
            data: vec![0; 300],
        };
        assert!(Descriptor::write_loop(&[bad], &mut Vec::new()).is_err());
    }

    #[test]
    fn iso639() {
        let d = Descriptor {
            tag: tag::ISO_639_LANGUAGE,
            data: b"eng\x00deu\x03".to_vec(),
        };
        let Some(KnownDescriptor::Iso639(entries)) = d.known().expect("ok") else {
            panic!("not iso639");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].language.as_str(), Some("eng"));
        assert_eq!(entries[1].audio_type, 3);
        assert_eq!(entries[1].language.to_string(), "deu");
        roundtrip(&KnownDescriptor::Iso639(entries));
        let bad = Descriptor {
            tag: tag::ISO_639_LANGUAGE,
            data: vec![1, 2, 3],
        };
        assert!(bad.known().is_err());
    }

    #[test]
    fn registration_and_ca() {
        roundtrip(&KnownDescriptor::Registration {
            format_identifier: *b"AC-3",
            additional: vec![1, 2],
        });
        roundtrip(&KnownDescriptor::Ca(CaDescriptor {
            ca_system_id: 0x2600,
            ca_pid: 0x1234,
            private_data: vec![9, 9],
        }));
        let ca = Descriptor {
            tag: tag::CA,
            data: vec![0x06, 0x04, 0xFF, 0xFF],
        };
        let Some(KnownDescriptor::Ca(c)) = ca.known().expect("ok") else {
            panic!("not CA");
        };
        assert_eq!(c.ca_system_id, 0x0604);
        assert_eq!(c.ca_pid, 0x1FFF);
        assert!(
            Descriptor {
                tag: tag::CA,
                data: vec![1, 2]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn opus_audio_descriptor() {
        roundtrip(&KnownDescriptor::Opus(OpusDescriptor {
            channel_config_code: 2,
        }));
        let d = KnownDescriptor::Opus(OpusDescriptor {
            channel_config_code: 6,
        })
        .to_descriptor()
        .unwrap();
        assert_eq!((d.tag, d.data.as_slice()), (tag::EXTENSION, &[0x80, 6][..]));
        assert_eq!(
            OpusDescriptor {
                channel_config_code: 6
            }
            .channels(),
            Some(6)
        );
        assert_eq!(
            OpusDescriptor {
                channel_config_code: 0x81
            }
            .channels(),
            Some(2)
        );
        assert_eq!(
            OpusDescriptor {
                channel_config_code: 0x42
            }
            .channels(),
            None
        );
        // The extension tag without its code.
        assert!(
            Descriptor {
                tag: tag::EXTENSION,
                data: vec![0x80]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn ac3_and_eac3() {
        roundtrip(&KnownDescriptor::Ac3(Ac3Descriptor::default()));
        roundtrip(&KnownDescriptor::Ac3(Ac3Descriptor {
            component_type: Some(0x42),
            bsid: None,
            mainid: Some(1),
            asvc: None,
            additional_info: vec![7],
        }));
        roundtrip(&KnownDescriptor::Eac3(Eac3Descriptor {
            component_type: Some(1),
            bsid: Some(16),
            mix_info_exists: true,
            substream2: Some(5),
            ..Eac3Descriptor::default()
        }));
        // Flag set without the byte.
        assert!(
            Descriptor {
                tag: tag::AC3,
                data: vec![0x80]
            }
            .known()
            .is_err()
        );
        assert!(
            Descriptor {
                tag: tag::EAC3,
                data: vec![]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn teletext_and_subtitling() {
        let t = Descriptor {
            tag: tag::TELETEXT,
            data: vec![b'n', b'l', b'd', 2 << 3, 0x88],
        };
        let Some(KnownDescriptor::Teletext(entries)) = t.known().expect("ok") else {
            panic!("not teletext");
        };
        assert_eq!(entries[0].teletext_type, 2);
        assert_eq!(entries[0].magazine, 0);
        assert_eq!(entries[0].page, 0x88);
        roundtrip(&KnownDescriptor::Teletext(entries));

        roundtrip(&KnownDescriptor::Subtitling(vec![SubtitlingEntry {
            language: Language(*b"fra"),
            subtitling_type: 0x10,
            composition_page_id: 1,
            ancillary_page_id: 2,
        }]));
        assert!(
            Descriptor {
                tag: tag::SUBTITLING,
                data: vec![0; 7]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn unknown_tag() {
        assert_eq!(
            Descriptor {
                tag: 0xF0,
                data: vec![]
            }
            .known(),
            Ok(None)
        );
    }

    #[test]
    fn dvb_si_descriptors_roundtrip() {
        roundtrip(&KnownDescriptor::NetworkName(DvbString::from("Net")));
        roundtrip(&KnownDescriptor::ServiceList(vec![
            ServiceListEntry {
                service_id: 1,
                service_type: 0x19,
            },
            ServiceListEntry {
                service_id: 0xFFFF,
                service_type: 2,
            },
        ]));
        roundtrip(&KnownDescriptor::Service(ServiceDescriptor::new(
            0x01,
            "Provider",
            "NPO 1",
            Charset::Iso6937,
        )));
        roundtrip(&KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
            Language(*b"nld"),
            "Journaal",
            "Het nieuws",
            Charset::Utf8,
        )));
        roundtrip(&KnownDescriptor::ExtendedEvent(ExtendedEventDescriptor {
            descriptor_number: 1,
            last_descriptor_number: 2,
            language: Language(*b"eng"),
            items: vec![ExtendedEventItem {
                description: DvbString::from("Director"),
                item: DvbString::from("Someone"),
            }],
            text: DvbString::from("More text"),
        }));
        roundtrip(&KnownDescriptor::Content(vec![ContentEntry {
            level1: 0x4,
            level2: 0x3,
            user_byte: 0xAA,
        }]));
        roundtrip(&KnownDescriptor::ParentalRating(vec![
            ParentalRatingEntry {
                country: *b"NLD",
                rating: 0x09,
            },
        ]));
        roundtrip(&KnownDescriptor::LocalTimeOffset(vec![
            LocalTimeOffsetEntry {
                country: *b"BRA",
                region_id: 3,
                negative: true,
                offset_minutes: 180,
                time_of_change: UtcTime([0xC0, 0x79, 0x12, 0x45, 0x00]),
                next_offset_minutes: 120,
            },
        ]));
        roundtrip(&KnownDescriptor::LogicalChannel(vec![
            LcnEntry {
                service_id: 10,
                visible: true,
                lcn: 1,
            },
            LcnEntry {
                service_id: 11,
                visible: false,
                lcn: 9999,
            },
        ]));
    }

    #[test]
    fn service_descriptor_bytes_and_limits() {
        let d = KnownDescriptor::Service(ServiceDescriptor::new(1, "P", "N", Charset::Iso6937))
            .to_descriptor()
            .expect("encode");
        assert_eq!(d.data, [1, 1, b'P', 1, b'N']);
        let long = "x".repeat(400);
        let s = ServiceDescriptor::new(1, &long, &long, Charset::Utf8);
        assert_eq!(s.service_name.len(), 252);
        assert!(s.provider_name.is_empty());
        let d = KnownDescriptor::Service(s).to_descriptor().expect("fits");
        assert_eq!(d.data.len(), 255);
        let e = ShortEventDescriptor::new(Language(*b"nld"), "Naam", &long, Charset::Utf8);
        let d = KnownDescriptor::ShortEvent(e)
            .to_descriptor()
            .expect("fits");
        assert_eq!(d.data.len(), 255);
        // Trailing bytes after the last field.
        let bad = Descriptor {
            tag: tag::SERVICE,
            data: vec![1, 0, 0, 9],
        };
        assert_eq!(bad.known(), Err(PsiError::LengthMismatch));
        let bad = Descriptor {
            tag: tag::SHORT_EVENT,
            data: vec![b'n', b'l', b'd', 5, b'a'],
        };
        assert_eq!(bad.known(), Err(PsiError::Truncated));
    }

    #[test]
    fn extended_event_split_and_join() {
        let text = "Ä".repeat(300) + "end";
        let parts = ExtendedEventDescriptor::split(Language(*b"deu"), &text, Charset::Utf8);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.last_descriptor_number == 2));
        for p in &parts {
            let d = KnownDescriptor::ExtendedEvent(p.clone())
                .to_descriptor()
                .expect("fits");
            assert!(d.data.len() <= 255);
        }
        let mut shuffled = parts;
        shuffled.reverse();
        assert_eq!(ExtendedEventDescriptor::join(&shuffled), text);
        assert!(ExtendedEventDescriptor::split(Language(*b"deu"), "", Charset::Utf8).is_empty());
        let huge = "y".repeat(10_000);
        assert_eq!(
            ExtendedEventDescriptor::split(Language(*b"deu"), &huge, Charset::Iso6937).len(),
            16
        );
    }

    #[test]
    fn lcn_eacem_and_nordig_layouts() {
        // EACEM: visible, five reserved bits set, LCN 21.
        let eacem = Descriptor {
            tag: tag::LOGICAL_CHANNEL,
            data: vec![0x00, 0x05, 0xFC, 0x15],
        };
        // NorDig v1: visible, reserved bit set, LCN 1234.
        let nordig = Descriptor {
            tag: tag::LOGICAL_CHANNEL,
            data: vec![0x00, 0x06, 0xC4, 0xD2],
        };
        let Ok(Some(KnownDescriptor::LogicalChannel(e))) = eacem.known() else {
            panic!("not LCN");
        };
        assert_eq!(e[0].lcn, 21);
        assert!(e[0].visible);
        let Ok(Some(KnownDescriptor::LogicalChannel(n))) = nordig.known() else {
            panic!("not LCN");
        };
        assert_eq!(n[0].lcn, 1234);
        assert_eq!(n[0].service_id, 6);
        let written = KnownDescriptor::LogicalChannel(e)
            .to_descriptor()
            .expect("encode");
        assert_eq!(written.data, [0x00, 0x05, 0xC0, 0x15]);
        assert!(
            Descriptor {
                tag: tag::LOGICAL_CHANNEL,
                data: vec![0; 5]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn parental_rating_age_and_bcd_errors() {
        let r = ParentalRatingEntry {
            country: *b"NLD",
            rating: 0x09,
        };
        assert_eq!(r.minimum_age(), Some(12));
        assert_eq!(ParentalRatingEntry { rating: 0, ..r }.minimum_age(), None);
        let mut data = vec![b'N', b'L', b'D', 0x02, 0x01, 0x00];
        data.extend_from_slice(&[0xC0, 0x79, 0x12, 0x45, 0x00, 0x02, 0x00]);
        let ok = Descriptor {
            tag: tag::LOCAL_TIME_OFFSET,
            data: data.clone(),
        };
        let Ok(Some(KnownDescriptor::LocalTimeOffset(e))) = ok.known() else {
            panic!("not LTO");
        };
        assert_eq!((e[0].offset(), e[0].next_offset()), (60, 120));
        data[4] = 0x1A;
        let bad = Descriptor {
            tag: tag::LOCAL_TIME_OFFSET,
            data,
        };
        assert_eq!(bad.known(), Err(PsiError::Malformed("local_time_offset")));
    }
}
