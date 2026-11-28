//! The EN 50221 wire formats above the link layer: length fields, transport protocol data
//! units (TPDUs), session protocol data units (SPDUs), application protocol data units
//! (APDUs), and the objects the host builds or reads (`ca_pmt`, `date_time`,
//! `application_info`, `ca_info`, MMI text). Pure functions; everything from the module is
//! hostile input and parsed without panics.
//!
//! Written from ETSI EN 50221 (and the kernel UAPI `linux/dvb/ca.h` for the device side).

use gammity_ts::Pmt;

// -- transport layer (EN 50221 A.4.1) --------------------------------------------------------

/// Status of the module after each response (`SB`).
pub const T_SB: u8 = 0x80;
/// Host asks for the data the module has (`RCV`).
pub const T_RCV: u8 = 0x81;
/// Host opens a transport connection.
pub const T_CREATE_TC: u8 = 0x82;
/// Module confirms a new transport connection.
pub const T_CTC_REPLY: u8 = 0x83;
/// Either side closes a transport connection.
pub const T_DELETE_TC: u8 = 0x84;
/// Reply to [`T_DELETE_TC`].
pub const T_DTC_REPLY: u8 = 0x85;
/// Module asks for another transport connection.
pub const T_REQUEST_TC: u8 = 0x86;
/// Host answers with a new connection id.
pub const T_NEW_TC: u8 = 0x87;
/// Host refuses a request.
pub const T_TC_ERROR: u8 = 0x88;
/// The last (or only) data fragment.
pub const T_DATA_LAST: u8 = 0xA0;
/// More data fragments follow.
pub const T_DATA_MORE: u8 = 0xA1;

/// `SB_value`: the module has data for the host.
pub const SB_DATA_AVAILABLE: u8 = 0x80;

// -- session layer (EN 50221 7.2.7) ---------------------------------------------------------

/// Carries an APDU of a session.
pub const S_SESSION_NUMBER: u8 = 0x90;
/// Module opens a session to a host resource.
pub const S_OPEN_REQUEST: u8 = 0x91;
/// Host answers [`S_OPEN_REQUEST`].
pub const S_OPEN_RESPONSE: u8 = 0x92;
/// Host opens a session to a module resource (not used).
pub const S_CREATE: u8 = 0x93;
/// Answer to [`S_CREATE`].
pub const S_CREATE_RESPONSE: u8 = 0x94;
/// Either side closes a session.
pub const S_CLOSE_REQUEST: u8 = 0x95;
/// Answer to [`S_CLOSE_REQUEST`].
pub const S_CLOSE_RESPONSE: u8 = 0x96;

/// Session status: opened.
pub const SS_OK: u8 = 0x00;
/// Session status: the resource does not exist.
pub const SS_NOT_EXIST: u8 = 0xF0;
/// Session status: the resource exists in a lower version.
pub const SS_LOWER_VERSION: u8 = 0xF2;

// -- resources (EN 50221 8.8) ---------------------------------------------------------------

/// Resource Manager, version 1.
pub const RES_RESOURCE_MANAGER: u32 = 0x0001_0041;
/// Application Information, version 1 (versions 2 and 3 are accepted too).
pub const RES_APPLICATION_INFO: u32 = 0x0002_0041;
/// Conditional Access Support, version 1.
pub const RES_CA_SUPPORT: u32 = 0x0003_0041;
/// Host Control, version 1 (not offered).
pub const RES_HOST_CONTROL: u32 = 0x0020_0041;
/// Date-Time, version 1.
pub const RES_DATE_TIME: u32 = 0x0024_0041;
/// MMI, version 1.
pub const RES_MMI: u32 = 0x0040_0041;

/// The resources the host offers, in its `profile` reply.
pub const HOST_RESOURCES: [u32; 5] = [
    RES_RESOURCE_MANAGER,
    RES_APPLICATION_INFO,
    RES_CA_SUPPORT,
    RES_DATE_TIME,
    RES_MMI,
];

/// Class and type of a resource id (without the version bits).
#[must_use]
pub fn resource_class_type(id: u32) -> u32 {
    id & !0x3F
}

/// The version of a resource id.
#[must_use]
pub fn resource_version(id: u32) -> u32 {
    id & 0x3F
}

// -- application layer (EN 50221 8.8, table 58) ---------------------------------------------

/// `profile_enq`.
pub const A_PROFILE_ENQ: u32 = 0x9F_8010;
/// `profile`.
pub const A_PROFILE: u32 = 0x9F_8011;
/// `profile_change`.
pub const A_PROFILE_CHANGE: u32 = 0x9F_8012;
/// `application_info_enq`.
pub const A_APP_INFO_ENQ: u32 = 0x9F_8020;
/// `application_info`.
pub const A_APP_INFO: u32 = 0x9F_8021;
/// `enter_menu`.
pub const A_ENTER_MENU: u32 = 0x9F_8022;
/// `ca_info_enq`.
pub const A_CA_INFO_ENQ: u32 = 0x9F_8030;
/// `ca_info`.
pub const A_CA_INFO: u32 = 0x9F_8031;
/// `ca_pmt`.
pub const A_CA_PMT: u32 = 0x9F_8032;
/// `ca_pmt_reply`.
pub const A_CA_PMT_REPLY: u32 = 0x9F_8033;
/// `date_time_enq`.
pub const A_DATE_TIME_ENQ: u32 = 0x9F_8440;
/// `date_time`.
pub const A_DATE_TIME: u32 = 0x9F_8441;
/// `close_mmi`.
pub const A_CLOSE_MMI: u32 = 0x9F_8800;
/// `display_control`.
pub const A_DISPLAY_CONTROL: u32 = 0x9F_8801;
/// `display_reply`.
pub const A_DISPLAY_REPLY: u32 = 0x9F_8802;
/// `text_last`.
pub const A_TEXT_LAST: u32 = 0x9F_8803;
/// `text_more`.
pub const A_TEXT_MORE: u32 = 0x9F_8804;
/// `enq`.
pub const A_ENQ: u32 = 0x9F_8807;
/// `answ`.
pub const A_ANSW: u32 = 0x9F_8808;
/// `menu_last`.
pub const A_MENU_LAST: u32 = 0x9F_8809;
/// `menu_more`.
pub const A_MENU_MORE: u32 = 0x9F_880A;
/// `list_last`.
pub const A_LIST_LAST: u32 = 0x9F_880C;
/// `list_more`.
pub const A_LIST_MORE: u32 = 0x9F_880D;

/// `ca_pmt_list_management`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ListManagement {
    /// Not first, not last of a list.
    More = 0x00,
    /// First of a list of several.
    First = 0x01,
    /// Last of a list of several.
    Last = 0x02,
    /// A list of one.
    Only = 0x03,
    /// Adds a program to the list.
    Add = 0x04,
    /// A new version of a program already in the list.
    Update = 0x05,
}

impl ListManagement {
    /// From the wire value.
    #[must_use]
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0x00 => Self::More,
            0x01 => Self::First,
            0x02 => Self::Last,
            0x03 => Self::Only,
            0x04 => Self::Add,
            0x05 => Self::Update,
            _ => return None,
        })
    }

    /// The list management of entry `index` of a list of `len` programs.
    #[must_use]
    pub fn of_list(index: usize, len: usize) -> Self {
        match (index, len) {
            (_, 1) => Self::Only,
            (0, _) => Self::First,
            (i, n) if i + 1 == n => Self::Last,
            _ => Self::More,
        }
    }
}

/// `ca_pmt_cmd_id`: descramble.
pub const CMD_OK_DESCRAMBLING: u8 = 0x01;
/// `ca_pmt_cmd_id`: stop descrambling.
pub const CMD_NOT_SELECTED: u8 = 0x04;

// -- length field (EN 50221 8.3.1) ----------------------------------------------------------

/// Appends the length field of `len`.
pub fn put_length(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        // Checked: below 128.
        out.push(u8::try_from(len).unwrap_or(0));
        return;
    }
    let bytes = len.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    let used = &bytes[skip..];
    out.push(0x80 | u8::try_from(used.len()).unwrap_or(0));
    out.extend_from_slice(used);
}

/// Reads a length field: `(length, bytes used)`.
#[must_use]
pub fn get_length(data: &[u8]) -> Option<(usize, usize)> {
    let first = *data.first()?;
    if first & 0x80 == 0 {
        return Some((usize::from(first), 1));
    }
    let n = usize::from(first & 0x7F);
    if n == 0 || n > 3 || data.len() < 1 + n {
        return None;
    }
    let len = data[1..=n]
        .iter()
        .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
    Some((len, 1 + n))
}

// -- TPDUs ----------------------------------------------------------------------------------

/// A command TPDU of the host: tag, length, connection id, data.
#[must_use]
pub fn command_tpdu(tag: u8, tcid: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 6);
    out.push(tag);
    put_length(&mut out, data.len() + 1);
    out.push(tcid);
    out.extend_from_slice(data);
    out
}

/// One object of a TPDU from the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tpdu {
    /// The tag.
    pub tag: u8,
    /// The transport connection id.
    pub tcid: u8,
    /// What follows the connection id.
    pub data: Vec<u8>,
}

/// Splits what one read from the module carries into its objects (a data TPDU, then `SB`).
/// Stops at the first object that does not parse.
#[must_use]
pub fn parse_tpdus(mut data: &[u8]) -> Vec<Tpdu> {
    let mut out = Vec::new();
    while data.len() >= 3 {
        let tag = data[0];
        let Some((len, used)) = get_length(&data[1..]) else {
            break;
        };
        let start = 1 + used;
        if len == 0 || data.len() < start + len {
            break;
        }
        out.push(Tpdu {
            tag,
            tcid: data[start],
            data: data[start + 1..start + len].to_vec(),
        });
        data = &data[start + len..];
    }
    out
}

// -- SPDUs ----------------------------------------------------------------------------------

/// An SPDU from the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spdu {
    /// `open_session_request` for a resource.
    OpenRequest(u32),
    /// `close_session_request` of a session.
    CloseRequest(u16),
    /// `close_session_response` (to a close the host asked for).
    CloseResponse(u16),
    /// An APDU on a session.
    Apdu(u16, Vec<u8>),
    /// Something else (ignored).
    Other(u8),
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]))
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(i)?,
        *d.get(i + 1)?,
        *d.get(i + 2)?,
        *d.get(i + 3)?,
    ]))
}

/// Parses an SPDU.
#[must_use]
pub fn parse_spdu(data: &[u8]) -> Option<Spdu> {
    let tag = *data.first()?;
    let (len, used) = get_length(data.get(1..)?)?;
    let body = data.get(1 + used..1 + used + len)?;
    Some(match tag {
        S_OPEN_REQUEST => Spdu::OpenRequest(u32_at(body, 0)?),
        S_CLOSE_REQUEST => Spdu::CloseRequest(u16_at(body, 0)?),
        S_CLOSE_RESPONSE => Spdu::CloseResponse(u16_at(body, 1)?),
        S_SESSION_NUMBER => Spdu::Apdu(u16_at(body, 0)?, data.get(1 + used + len..)?.to_vec()),
        other => Spdu::Other(other),
    })
}

/// `open_session_response`.
#[must_use]
pub fn open_response(status: u8, resource: u32, session: u16) -> Vec<u8> {
    let mut out = vec![S_OPEN_RESPONSE, 7, status];
    out.extend_from_slice(&resource.to_be_bytes());
    out.extend_from_slice(&session.to_be_bytes());
    out
}

/// `close_session_response`.
#[must_use]
pub fn close_response(status: u8, session: u16) -> Vec<u8> {
    let mut out = vec![S_CLOSE_RESPONSE, 3, status];
    out.extend_from_slice(&session.to_be_bytes());
    out
}

/// `close_session_request` (host side).
#[must_use]
pub fn close_request(session: u16) -> Vec<u8> {
    let mut out = vec![S_CLOSE_REQUEST, 2];
    out.extend_from_slice(&session.to_be_bytes());
    out
}

/// An APDU on session `session`.
#[must_use]
pub fn session_apdu(session: u16, apdu: &[u8]) -> Vec<u8> {
    let mut out = vec![S_SESSION_NUMBER, 2];
    out.extend_from_slice(&session.to_be_bytes());
    out.extend_from_slice(apdu);
    out
}

// -- APDUs ----------------------------------------------------------------------------------

/// An APDU: tag and body.
#[must_use]
pub fn apdu(tag: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 6);
    out.extend_from_slice(&tag.to_be_bytes()[1..]);
    put_length(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

/// Splits the APDUs of one session SPDU: `(tag, body)` each.
#[must_use]
pub fn parse_apdus(mut data: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut out = Vec::new();
    while data.len() >= 4 {
        let tag = u32::from_be_bytes([0, data[0], data[1], data[2]]);
        let Some((len, used)) = get_length(&data[3..]) else {
            break;
        };
        let start = 3 + used;
        let Some(body) = data.get(start..start + len) else {
            break;
        };
        out.push((tag, body.to_vec()));
        data = &data[start + len..];
    }
    out
}

/// `profile` with these resources.
#[must_use]
pub fn profile(resources: &[u32]) -> Vec<u8> {
    let body: Vec<u8> = resources.iter().flat_map(|r| r.to_be_bytes()).collect();
    apdu(A_PROFILE, &body)
}

/// What `application_info` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    /// `application_type`.
    pub app_type: u8,
    /// `application_manufacturer`.
    pub manufacturer: u16,
    /// `manufacturer_code`.
    pub code: u16,
    /// The menu string, printable ASCII only.
    pub name: String,
}

/// Parses the body of `application_info`.
#[must_use]
pub fn parse_app_info(body: &[u8]) -> Option<AppInfo> {
    let app_type = *body.first()?;
    let manufacturer = u16_at(body, 1)?;
    let code = u16_at(body, 3)?;
    let len = usize::from(*body.get(5)?);
    let text = body.get(6..6 + len).unwrap_or(&body[6.min(body.len())..]);
    Some(AppInfo {
        app_type,
        manufacturer,
        code,
        name: printable(text),
    })
}

/// The body of `application_info` (module side).
#[must_use]
pub fn app_info_body(info: &AppInfo) -> Vec<u8> {
    let mut out = vec![info.app_type];
    out.extend_from_slice(&info.manufacturer.to_be_bytes());
    out.extend_from_slice(&info.code.to_be_bytes());
    let name = info.name.as_bytes();
    let name = &name[..name.len().min(255)];
    out.push(u8::try_from(name.len()).unwrap_or(0));
    out.extend_from_slice(name);
    out
}

/// The CA system ids of a `ca_info` body.
#[must_use]
pub fn parse_ca_info(body: &[u8]) -> Vec<u16> {
    body.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect()
}

/// Keeps printable ASCII of a text from the module (DVB text, a character table byte first),
/// at most 64 characters.
#[must_use]
pub fn printable(text: &[u8]) -> String {
    text.iter()
        .filter(|b| (0x20..0x7F).contains(*b))
        .take(64)
        .map(|b| char::from(*b))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The first text of an MMI object (`menu_last`, `list_last`, `enq`, `text_last`), for the
/// log.
#[must_use]
pub fn mmi_title(tag: u32, body: &[u8]) -> String {
    match tag {
        A_TEXT_LAST | A_TEXT_MORE => printable(body),
        A_ENQ => body.get(2..).map(printable).unwrap_or_default(),
        A_MENU_LAST | A_MENU_MORE | A_LIST_LAST | A_LIST_MORE => body
            .get(1..)
            .and_then(|rest| parse_apdus(rest).into_iter().next())
            .map(|(_, text)| printable(&text))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The body of `date_time` for `unix_s` (UTC, no local offset): the MJD and the time in BCD.
#[must_use]
pub fn date_time_body(unix_s: u64) -> Vec<u8> {
    let days = unix_s / 86_400;
    let secs = unix_s % 86_400;
    let mjd = u16::try_from(40_587 + days).unwrap_or(u16::MAX);
    let bcd = |v: u64| u8::try_from(((v / 10) << 4) | (v % 10)).unwrap_or(0);
    let mut out = mjd.to_be_bytes().to_vec();
    out.push(bcd(secs / 3600));
    out.push(bcd(secs / 60 % 60));
    out.push(bcd(secs % 60));
    out
}

/// Builds the body of a `ca_pmt` from a raw PMT section: the program, its version, every CA
/// descriptor (program and stream level) and every elementary stream. `None` for a section
/// that does not parse.
#[must_use]
pub fn ca_pmt_body(section: &[u8], list: ListManagement, cmd: u8) -> Option<Vec<u8>> {
    let pmt = Pmt::parse(section).ok()?;
    let ca_descriptors = |ds: &[gammity_ts::descriptor::Descriptor]| -> Vec<u8> {
        let mut out = Vec::new();
        for d in ds.iter().filter(|d| d.tag == 0x09) {
            out.push(d.tag);
            out.push(u8::try_from(d.data.len()).unwrap_or(0));
            out.extend_from_slice(&d.data);
        }
        out
    };
    // The program level always carries the command (program_info_length 1 without CA
    // descriptors), so a module knows what to do with a clear program too; the stream level
    // only when it has CA descriptors.
    let info = |descs: Vec<u8>, always: bool, out: &mut Vec<u8>| {
        if descs.is_empty() && !always {
            out.extend_from_slice(&[0xF0, 0x00]);
        } else {
            let len = u16::try_from(descs.len() + 1).unwrap_or(0) & 0x0FFF;
            out.extend_from_slice(&(0xF000 | len).to_be_bytes());
            out.push(cmd);
            out.extend_from_slice(&descs);
        }
    };
    let mut out = vec![list as u8];
    out.extend_from_slice(&pmt.program_number.to_be_bytes());
    out.push(0xC0 | ((pmt.version & 0x1F) << 1) | u8::from(pmt.current_next));
    info(ca_descriptors(&pmt.program_descriptors), true, &mut out);
    for es in &pmt.streams {
        out.push(es.stream_type);
        out.extend_from_slice(&(0xE000 | (es.pid & 0x1FFF)).to_be_bytes());
        info(ca_descriptors(&es.descriptors), false, &mut out);
    }
    Some(out)
}

/// A parsed `ca_pmt` (module side, and for tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaPmt {
    /// `ca_pmt_list_management`.
    pub list: ListManagement,
    /// `program_number`.
    pub pnr: u16,
    /// `version_number`.
    pub version: u8,
    /// The `ca_pmt_cmd_id` (program level, else the first stream level one).
    pub cmd: Option<u8>,
    /// CA system ids of the descriptors.
    pub caids: Vec<u16>,
    /// The elementary stream PIDs.
    pub pids: Vec<u16>,
}

/// Parses the body of a `ca_pmt`.
#[must_use]
pub fn parse_ca_pmt(body: &[u8]) -> Option<CaPmt> {
    let list = ListManagement::from_u8(*body.first()?)?;
    let pnr = u16_at(body, 1)?;
    let version = (body.get(3)? >> 1) & 0x1F;
    let mut cmd = None;
    let mut caids = Vec::new();
    let mut read_info = |info: &[u8], cmd: &mut Option<u8>| {
        if let Some((first, descs)) = info.split_first() {
            cmd.get_or_insert(*first);
            let mut d = descs;
            while d.len() >= 2 {
                let len = usize::from(d[1]);
                if d[0] == 0x09
                    && let Some(id) = u16_at(d, 2)
                {
                    caids.push(id);
                }
                d = d.get(2 + len..).unwrap_or(&[]);
            }
        }
    };
    let plen = usize::from(u16_at(body, 4)? & 0x0FFF);
    read_info(body.get(6..6 + plen)?, &mut cmd);
    let mut rest = body.get(6 + plen..)?;
    let mut pids = Vec::new();
    while rest.len() >= 5 {
        pids.push(u16_at(rest, 1)? & 0x1FFF);
        let elen = usize::from(u16_at(rest, 3)? & 0x0FFF);
        read_info(rest.get(5..5 + elen)?, &mut cmd);
        rest = &rest[5 + elen..];
    }
    Some(CaPmt {
        list,
        pnr,
        version,
        cmd,
        caids,
        pids,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn length_fields() {
        for len in [0usize, 1, 127, 128, 255, 256, 4000, 70_000] {
            let mut out = Vec::new();
            put_length(&mut out, len);
            assert_eq!(get_length(&out), Some((len, out.len())), "{len}");
        }
        let mut out = Vec::new();
        put_length(&mut out, 0x81);
        assert_eq!(out, [0x81, 0x81]);
        assert_eq!(get_length(&[0x80]), None);
        assert_eq!(get_length(&[0x82, 1]), None);
    }

    #[test]
    fn tpdus_split() {
        let mut read = command_tpdu(T_DATA_LAST, 1, &[0x91, 0x04, 0, 1, 0, 0x41]);
        read.extend_from_slice(&[T_SB, 2, 1, SB_DATA_AVAILABLE]);
        let t = parse_tpdus(&read);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].tag, T_DATA_LAST);
        assert_eq!(
            parse_spdu(&t[0].data),
            Some(Spdu::OpenRequest(RES_RESOURCE_MANAGER))
        );
        assert_eq!(t[1].data, [SB_DATA_AVAILABLE]);
        // Truncated input never panics.
        for n in 0..read.len() {
            let _ = parse_tpdus(&read[..n]);
            let _ = parse_spdu(&read[..n]);
            let _ = parse_apdus(&read[..n]);
        }
    }

    #[test]
    fn date_time_is_mjd_and_bcd() {
        // 2026-11-28 12:34:56 UTC.
        let t = 1_795_869_296;
        let b = date_time_body(t);
        let mjd = u16::from_be_bytes([b[0], b[1]]);
        assert_eq!(u64::from(mjd), 40_587 + t / 86_400);
        assert_eq!(&b[2..], &[0x12, 0x34, 0x56]);
    }

    #[test]
    fn app_info_round_trip_and_hostile_text() {
        let info = AppInfo {
            app_type: 1,
            manufacturer: 0x1234,
            code: 0x5678,
            name: "Fake CAM".to_owned(),
        };
        assert_eq!(parse_app_info(&app_info_body(&info)), Some(info));
        assert_eq!(printable(b"\x05Bad\x1b[31m\x00 name\xff"), "Bad[31m name");
        assert_eq!(parse_app_info(&[1, 2]), None);
    }
}
