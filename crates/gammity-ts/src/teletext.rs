//! EBU teletext subtitles (ETSI EN 300 706) as carried in DVB (ETSI EN 300 472).
//!
//! A teletext PID carries PES packets (`stream_id` 0xBD, `data_identifier` 0x10..=0x1F)
//! whose payload is a list of data units; units `0x02` (teletext) and `0x03` (teletext
//! subtitles) hold one 42-byte teletext packet each, sent least significant bit first.
//!
//! [`TeletextDecoder`] follows the pages it is asked for (`888`, ...) and reports every
//! change of what such a page shows as a [`PageUpdate`] (a [`Screen`] with a PTS):
//!
//! - Hamming 8/4 (addresses, page numbers, control bits), Hamming 24/18 (enhancement
//!   triplets) and odd parity (characters) are checked; a character with a parity error
//!   becomes a space, a packet with an uncorrectable address is dropped.
//! - Page reception follows the magazine: a page runs from its header (packet X/0) to the
//!   next header of the same magazine (or of any magazine in serial mode, control bit C11).
//!   Since subtitle pages usually travel in one PES, a page is also reported at the end of
//!   every PES that changed it, with the PTS of the PES that carried its header; rows that
//!   arrive later without a new header update it with their own PTS.
//! - Erase page (C4) starts from an empty page; without it the page keeps its rows and the
//!   new rows replace them (sub-page updates).
//! - Characters: the Latin G0 set with the national option subsets selected by C12..C14
//!   (and the character set designation of packets X/28/0 and M/29/0), the Latin G2 set and
//!   diacritical marks from enhancement packets X/26 (accented letters, Dutch `ĳ`).
//! - Spacing attributes: colours become [`Colour`]s; on subtitle and newsflash pages only
//!   the boxed text is shown (start box/end box), as a television does; double height and
//!   size codes are ignored, mosaic characters are shown as spaces.
//!
//! [`encode::encode_screen`] goes the other way: it turns a [`Screen`] into the packets of
//! one subtitle page (boxed, centred rows with colours, accents through X/26 enhancements).
//!
//! Everything here is pure: no I/O, no panics on broken input.

use crate::subtitle::{Colour, LineBuilder, Screen, ScreenUpdate};

/// `data_unit_id` of EBU teletext (non-subtitle) data.
pub const DATA_UNIT_TELETEXT: u8 = 0x02;
/// `data_unit_id` of EBU teletext subtitle data.
pub const DATA_UNIT_SUBTITLE: u8 = 0x03;
/// Length of a teletext data unit.
const UNIT_LEN: usize = 44;
/// Displayable rows of a page (1..=23; 24 is the navigation row).
const ROWS: usize = 24;
/// Characters per row.
pub(crate) const COLS: usize = 40;
/// Most enhancement characters kept per page.
const MAX_ENHANCEMENTS: usize = 256;

/// Encodes 4 data bits as a Hamming 8/4 byte (in transmission bit order, LSB first).
#[must_use]
pub const fn hamming_8_4_encode(d: u8) -> u8 {
    let d1 = d & 1;
    let d2 = (d >> 1) & 1;
    let d3 = (d >> 2) & 1;
    let d4 = (d >> 3) & 1;
    let p1 = 1 ^ d1 ^ d3 ^ d4;
    let p2 = 1 ^ d1 ^ d2 ^ d4;
    let p3 = 1 ^ d1 ^ d2 ^ d3;
    let p4 = 1 ^ p1 ^ d1 ^ p2 ^ d2 ^ p3 ^ d3 ^ d4;
    p1 | (d1 << 1) | (p2 << 2) | (d2 << 3) | (p3 << 4) | (d3 << 5) | (p4 << 6) | (d4 << 7)
}

const fn build_hamming_8_4() -> [u8; 256] {
    let mut table = [0xFF; 256];
    let mut b = 0;
    while b < 256 {
        let mut d = 0;
        while d < 16 {
            if (b as u8 ^ hamming_8_4_encode(d)).count_ones() <= 1 {
                table[b] = d;
            }
            d += 1;
        }
        b += 1;
    }
    table
}

static HAMMING_8_4: [u8; 256] = build_hamming_8_4();

/// Decodes a Hamming 8/4 byte (transmission bit order): the 4 data bits, with a single bit
/// error corrected, or `None` for a double error.
#[must_use]
pub fn hamming_8_4(b: u8) -> Option<u8> {
    let d = HAMMING_8_4[usize::from(b)];
    (d != 0xFF).then_some(d)
}

/// Encodes 18 data bits as a Hamming 24/18 triplet (three bytes, transmission bit order).
#[must_use]
pub fn hamming_24_18_encode(data: u32) -> [u8; 3] {
    // Bit positions 1..=24; data bits go to the positions that are not powers of two
    // (except 24, the overall parity).
    let mut word: u32 = 0;
    let mut bit = 0;
    for pos in 1..=23u32 {
        if pos.is_power_of_two() {
            continue;
        }
        if data >> bit & 1 != 0 {
            word |= 1 << (pos - 1);
        }
        bit += 1;
    }
    for p in 0..5 {
        let mask = 1u32 << p;
        let ones = (1..=23u32)
            .filter(|pos| pos & mask != 0 && *pos != mask)
            .filter(|pos| word >> (pos - 1) & 1 != 0)
            .count();
        if ones % 2 == 0 {
            word |= 1 << (mask - 1);
        }
    }
    if word.count_ones().is_multiple_of(2) {
        word |= 1 << 23;
    }
    let b = word.to_le_bytes();
    [b[0], b[1], b[2]]
}

/// Decodes a Hamming 24/18 triplet (transmission bit order): the 18 data bits, with a
/// single bit error corrected, or `None` when the triplet cannot be corrected.
#[must_use]
pub fn hamming_24_18(b: [u8; 3]) -> Option<u32> {
    let mut a = u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16;
    // Low five bits: the syndrome (all ones when every parity group is odd); bit 5: the
    // overall parity.
    let mut test: u32 = 0;
    for i in 0..23 {
        if a >> i & 1 != 0 {
            test ^= 0x20 | (i + 1);
        }
    }
    if a >> 23 & 1 != 0 {
        test ^= 0x20;
    }
    if test & 0x1F != 0x1F {
        if test & 0x20 != 0 {
            return None; // two errors
        }
        let pos = 0x1F ^ (test & 0x1F);
        if pos == 0 || pos > 24 {
            return None;
        }
        a ^= 1 << (pos - 1);
    }
    Some((a & 0x4) >> 2 | (a & 0x70) >> 3 | (a & 0x7F00) >> 4 | (a & 0x7F_0000) >> 5)
}

/// The 7-bit character of an odd-parity byte, or `None` on a parity error.
#[must_use]
pub fn odd_parity(b: u8) -> Option<u8> {
    (b.count_ones() % 2 == 1).then_some(b & 0x7F)
}

/// Adds odd parity to a 7-bit character.
#[must_use]
pub fn with_odd_parity(c: u8) -> u8 {
    let c = c & 0x7F;
    if c.count_ones().is_multiple_of(2) {
        c | 0x80
    } else {
        c
    }
}

/// A teletext page: magazine 1..=8 and the page byte (two BCD digits for normal pages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId {
    /// Magazine, 1..=8.
    pub magazine: u8,
    /// Page byte (`0x88` for page 888).
    pub page: u8,
}

impl PageId {
    /// The page with this three-digit number (100..=899), if it is one.
    #[must_use]
    pub fn from_number(n: u16) -> Option<Self> {
        if !(100..=899).contains(&n) {
            return None;
        }
        let magazine = u8::try_from(n / 100).ok()?;
        let tens = u8::try_from(n / 10 % 10).ok()?;
        let units = u8::try_from(n % 10).ok()?;
        Some(Self {
            magazine,
            page: tens << 4 | units,
        })
    }

    /// The page of a teletext descriptor entry (magazine 0 means 8).
    #[must_use]
    pub fn from_descriptor(magazine: u8, page: u8) -> Self {
        let magazine = magazine & 0x07;
        Self {
            magazine: if magazine == 0 { 8 } else { magazine },
            page,
        }
    }

    /// The three-digit page number, when the page byte is two decimal digits.
    #[must_use]
    pub fn number(self) -> Option<u16> {
        let tens = self.page >> 4;
        let units = self.page & 0x0F;
        (tens < 10 && units < 10)
            .then(|| u16::from(self.magazine) * 100 + u16::from(tens) * 10 + u16::from(units))
    }
}

/// Latin G0 national option subsets (ETSI EN 300 706, table 36).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NationalSubset {
    /// The plain Latin G0 set (ASCII positions).
    None,
    /// English.
    English,
    /// German.
    German,
    /// Swedish, Finnish, Hungarian.
    SwedishFinnishHungarian,
    /// Italian.
    Italian,
    /// French.
    French,
    /// Portuguese, Spanish.
    PortugueseSpanish,
    /// Czech, Slovak.
    CzechSlovak,
    /// Polish.
    Polish,
    /// Turkish.
    Turkish,
    /// Serbian, Croatian, Slovenian.
    SerbianCroatianSlovenian,
    /// Romanian.
    Romanian,
    /// Estonian.
    Estonian,
    /// Latvian, Lithuanian.
    LatvianLithuanian,
}

/// The positions of the G0 set that the national option subsets replace.
const NATIONAL_POSITIONS: [u8; 13] = [
    0x23, 0x24, 0x40, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F, 0x60, 0x7B, 0x7C, 0x7D, 0x7E,
];

impl NationalSubset {
    /// The subset for a character set designation (7 bits: group in the upper four, the
    /// national option C12..C14 in the lower three). Groups that are not Latin fall back to
    /// the plain Latin set.
    #[must_use]
    pub fn from_designation(code: u8) -> Self {
        use NationalSubset as N;
        const GROUPS: [[NationalSubset; 8]; 4] = [
            [
                N::English,
                N::German,
                N::SwedishFinnishHungarian,
                N::Italian,
                N::French,
                N::PortugueseSpanish,
                N::CzechSlovak,
                N::None,
            ],
            [
                N::Polish,
                N::German,
                N::SwedishFinnishHungarian,
                N::Italian,
                N::French,
                N::None,
                N::CzechSlovak,
                N::None,
            ],
            [
                N::English,
                N::German,
                N::SwedishFinnishHungarian,
                N::Italian,
                N::French,
                N::PortugueseSpanish,
                N::Turkish,
                N::None,
            ],
            [
                N::None,
                N::None,
                N::None,
                N::None,
                N::None,
                N::SerbianCroatianSlovenian,
                N::None,
                N::Romanian,
            ],
        ];
        let group = usize::from(code >> 3 & 0x0F);
        GROUPS
            .get(group)
            .map_or(N::None, |g| g[usize::from(code & 7)])
    }

    /// The characters at [`NATIONAL_POSITIONS`].
    fn table(self) -> &'static [char; 13] {
        use NationalSubset as N;
        match self {
            N::None => &[
                '#', '$', '@', '[', '\\', ']', '^', '_', '`', '{', '|', '}', '~',
            ],
            N::English => &[
                '£', '$', '@', '←', '½', '→', '↑', '#', '―', '¼', '‖', '¾', '÷',
            ],
            N::German => &[
                '#', '$', '§', 'Ä', 'Ö', 'Ü', '^', '_', '°', 'ä', 'ö', 'ü', 'ß',
            ],
            N::SwedishFinnishHungarian => &[
                '#', '¤', 'É', 'Ä', 'Ö', 'Å', 'Ü', '_', 'é', 'ä', 'ö', 'å', 'ü',
            ],
            N::Italian => &[
                '£', '$', 'é', '°', 'ç', '→', '↑', '#', 'ù', 'à', 'ò', 'è', 'ì',
            ],
            N::French => &[
                'é', 'ï', 'à', 'ë', 'ê', 'ù', 'î', '#', 'è', 'â', 'ô', 'û', 'ç',
            ],
            N::PortugueseSpanish => &[
                'ç', '$', '¡', 'á', 'é', 'í', 'ó', 'ú', '¿', 'ü', 'ñ', 'è', 'à',
            ],
            N::CzechSlovak => &[
                '#', 'ů', 'č', 'ť', 'ž', 'ý', 'í', 'ř', 'é', 'á', 'ě', 'ú', 'š',
            ],
            N::Polish => &[
                '#', 'ń', 'ą', 'Ƶ', 'Ś', 'Ł', 'ć', 'ó', 'ę', 'ż', 'ś', 'ł', 'ź',
            ],
            N::Turkish => &[
                '₺', 'ğ', 'İ', 'Ş', 'Ö', 'Ç', 'Ü', 'Ğ', 'ı', 'ş', 'ö', 'ç', 'ü',
            ],
            N::SerbianCroatianSlovenian => &[
                '#', 'Ë', 'Č', 'Ć', 'Ž', 'Đ', 'Š', 'ë', 'č', 'ć', 'ž', 'đ', 'š',
            ],
            N::Romanian => &[
                '#', '¤', 'Ţ', 'Â', 'Ş', 'Ă', 'Î', 'ı', 'ţ', 'â', 'ş', 'ă', 'î',
            ],
            N::Estonian => &[
                '#', 'õ', 'Š', 'Ä', 'Ö', 'Ž', 'Ü', 'Õ', 'š', 'ä', 'ö', 'ž', 'ü',
            ],
            N::LatvianLithuanian => &[
                '#', '$', 'Š', 'ė', 'ę', 'Ž', 'č', 'ū', 'š', 'ą', 'ų', 'ž', 'į',
            ],
        }
    }

    /// The character of a 7-bit G0 code (0x20..=0x7F).
    #[must_use]
    pub fn g0(self, code: u8) -> char {
        if let Some(i) = NATIONAL_POSITIONS.iter().position(|&p| p == code) {
            return self.table()[i];
        }
        match code {
            0x7F => '■',
            0x20..=0x7E => char::from(code),
            _ => ' ',
        }
    }
}

/// The Latin G2 supplementary set, 0x20..=0x7F (ETSI EN 300 706, table 37).
pub(crate) const G2_LATIN: [char; 96] = [
    ' ', '¡', '¢', '£', '$', '¥', '#', '§', '¤', '‘', '“', '«', '←', '↑', '→', '↓', //
    '°', '±', '²', '³', '×', 'µ', '¶', '·', '÷', '’', '”', '»', '¼', '½', '¾', '¿', //
    ' ', '`', '´', 'ˆ', '˜', '¯', '˘', '˙', '¨', '.', '˚', '¸', '_', '˝', '˛', 'ˇ', //
    '―', '¹', '®', '©', '™', '♪', '₠', '‰', 'α', ' ', ' ', ' ', '⅛', '⅜', '⅝', '⅞', //
    'Ω', 'Æ', 'Đ', 'ª', 'Ħ', ' ', 'Ĳ', 'Ŀ', 'Ł', 'Ø', 'Œ', 'º', 'Þ', 'Ŧ', 'Ŋ', 'ŉ', //
    'ĸ', 'æ', 'đ', 'ð', 'ħ', 'ı', 'ĳ', 'ŀ', 'ł', 'ø', 'œ', 'ß', 'þ', 'ŧ', 'ŋ', ' ', //
];

/// The G2 character of a 7-bit code.
#[must_use]
pub fn g2(code: u8) -> char {
    code.checked_sub(0x20)
        .and_then(|i| G2_LATIN.get(usize::from(i)))
        .copied()
        .unwrap_or(' ')
}

/// Precomposed letters per diacritical mark (index 1..=15 as in G2 column 4): the base
/// letters and the composed letters, position by position.
pub(crate) const COMPOSED: [(&str, &str); 15] = [
    ("AEIOUaeiou", "ÀÈÌÒÙàèìòù"),                             // 1 grave
    ("AEIOUYaeiouyCcNnSsZzLlRr", "ÁÉÍÓÚÝáéíóúýĆćŃńŚśŹźĹĺŔŕ"), // 2 acute
    ("AEIOUaeiouCcGgHhJjSsWwYy", "ÂÊÎÔÛâêîôûĈĉĜĝĤĥĴĵŜŝŴŵŶŷ"), // 3 circumflex
    ("ANOanoIiUu", "ÃÑÕãñõĨĩŨũ"),                             // 4 tilde
    ("AaEeIiOoUu", "ĀāĒēĪīŌōŪū"),                             // 5 macron
    ("AaGgUu", "ĂăĞğŬŭ"),                                     // 6 breve
    ("CcEeGgIZz", "ĊċĖėĠġİŻż"),                               // 7 dot above
    ("AEIOUaeiouyY", "ÄËÏÖÜäëïöüÿŸ"),                         // 8 diaeresis
    ("", ""),                                                 // 9 dot below
    ("AaUu", "ÅåŮů"),                                         // 10 ring
    ("CcSsTtGgKkLlNnRr", "ÇçŞşŢţĢģĶķĻļŅņŖŗ"),                 // 11 cedilla
    ("", ""),                                                 // 12 low line
    ("OoUu", "ŐőŰű"),                                         // 13 double acute
    ("AaEeIiUu", "ĄąĘęĮįŲų"),                                 // 14 ogonek
    ("CcDdEeNnRrSsTtZzLl", "ČčĎďĚěŇňŘřŠšŤťŽžĽľ"),             // 15 caron
];

/// Unicode combining characters for the diacritical marks 1..=15.
const COMBINING: [char; 15] = [
    '\u{300}', '\u{301}', '\u{302}', '\u{303}', '\u{304}', '\u{306}', '\u{307}', '\u{308}',
    '\u{323}', '\u{30A}', '\u{327}', '\u{332}', '\u{30B}', '\u{328}', '\u{30C}',
];

/// A letter with diacritical mark `mark` (1..=15): precomposed when Unicode has it, else
/// the letter followed by the combining mark.
#[must_use]
pub fn compose(base: char, mark: u8) -> String {
    let Some(i) = usize::from(mark).checked_sub(1).filter(|&i| i < 15) else {
        return base.to_string();
    };
    let (from, to) = COMPOSED[i];
    if let Some(pos) = from.chars().position(|c| c == base)
        && let Some(c) = to.chars().nth(pos)
    {
        return c.to_string();
    }
    if base == ' ' {
        return g2(0x40 + mark).to_string();
    }
    let mut s = base.to_string();
    s.push(COMBINING[i]);
    s
}

/// Control bits of a page header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Control {
    /// C4: erase page.
    pub erase: bool,
    /// C5: newsflash.
    pub newsflash: bool,
    /// C6: subtitle.
    pub subtitle: bool,
    /// C7: suppress header.
    pub suppress_header: bool,
    /// C10: inhibit display.
    pub inhibit_display: bool,
    /// C11: magazine serial.
    pub serial: bool,
    /// C12..C14 as a number (C12 the most significant bit).
    pub national: u8,
}

/// A change of what a followed page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUpdate {
    /// The page (three-digit number, or `magazine * 100 + page byte` for hex pages).
    pub page: u16,
    /// What it shows from then on.
    pub update: ScreenUpdate,
}

/// A character placed by an enhancement packet (X/26).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Enhancement {
    row: u8,
    col: u8,
    text: String,
}

/// What is known of a followed page's content.
#[derive(Debug, Clone, Default)]
struct Content {
    /// 7-bit characters per row (`None`: parity error or never received). Row 0 unused.
    rows: Vec<[Option<u8>; COLS]>,
    enhancements: Vec<Enhancement>,
    control: Control,
    /// Character set designation from X/28/0 (group and option).
    designation: Option<u8>,
}

impl Content {
    fn empty() -> Self {
        Self {
            rows: vec![[None; COLS]; ROWS],
            ..Self::default()
        }
    }
}

/// The page a magazine is receiving.
#[derive(Debug)]
struct Reception {
    page: PageId,
    /// Index into the followed pages, when this is one of them.
    followed: Option<usize>,
    content: Content,
    /// PTS the changes since the last report take effect at.
    pts: Option<u64>,
    /// Changed since it was last reported.
    dirty: bool,
    /// Reported at least once (later changes take the PTS of their own PES).
    reported: bool,
    /// Active position of the enhancement packets.
    active_row: u8,
}

/// Decodes followed teletext pages; see the module documentation.
#[derive(Debug)]
pub struct TeletextDecoder {
    pages: Vec<PageId>,
    /// The last reported content per followed page (the base for pages sent without C4).
    shown: Vec<Option<Content>>,
    magazines: [Option<Reception>; 8],
    /// Character set designation from M/29/0, per magazine.
    m29: [Option<u8>; 8],
    /// PTS of the PES being decoded (or of the last PES that had one).
    pts: Option<u64>,
}

impl TeletextDecoder {
    /// A decoder following `pages` (three-digit numbers; invalid numbers are ignored).
    #[must_use]
    pub fn new(pages: &[u16]) -> Self {
        let pages: Vec<PageId> = pages
            .iter()
            .filter_map(|&n| PageId::from_number(n))
            .collect();
        Self::with_pages(pages)
    }

    /// A decoder following these pages.
    #[must_use]
    pub fn with_pages(mut pages: Vec<PageId>) -> Self {
        pages.sort_unstable();
        pages.dedup();
        let shown = vec![None; pages.len()];
        Self {
            pages,
            shown,
            magazines: Default::default(),
            m29: [None; 8],
            pts: None,
        }
    }

    /// The followed pages.
    #[must_use]
    pub fn pages(&self) -> &[PageId] {
        &self.pages
    }

    /// Forgets all reception state (after a discontinuity).
    pub fn reset(&mut self) {
        self.magazines = Default::default();
        self.shown = vec![None; self.pages.len()];
        self.m29 = [None; 8];
        self.pts = None;
    }

    /// Decodes the payload of one teletext PES (the bytes after the PES header, starting
    /// with `data_identifier`) with its PTS. Changes of followed pages are appended to `out`.
    pub fn push_pes(&mut self, pts: Option<u64>, payload: &[u8], out: &mut Vec<PageUpdate>) {
        if pts.is_some() {
            self.pts = pts;
        }
        let Some((&data_identifier, mut rest)) = payload.split_first() else {
            return;
        };
        if !(0x10..=0x1F).contains(&data_identifier) {
            return;
        }
        while let [id, len, tail @ ..] = rest {
            let len = usize::from(*len);
            let Some(unit) = tail.get(..len) else { break };
            if matches!(*id, DATA_UNIT_TELETEXT | DATA_UNIT_SUBTITLE) && len == UNIT_LEN {
                let mut packet = [0u8; UNIT_LEN];
                for (o, b) in packet.iter_mut().zip(unit) {
                    *o = b.reverse_bits();
                }
                self.packet(&packet, out);
            }
            rest = &tail[len..];
        }
        // End of the PES: report what changed.
        for m in 0..8 {
            self.report(m, out);
        }
    }

    /// One teletext packet (bit order already corrected): clock run-in/field byte,
    /// framing code, two address bytes, 40 data bytes.
    fn packet(&mut self, p: &[u8; UNIT_LEN], out: &mut Vec<PageUpdate>) {
        let (Some(a), Some(b)) = (hamming_8_4(p[2]), hamming_8_4(p[3])) else {
            return;
        };
        let magazine = match a & 7 {
            0 => 8,
            m => m,
        };
        let m = usize::from(magazine - 1);
        let row = (a >> 3) | (b << 1);
        let data: &[u8; COLS] = p[4..].try_into().unwrap_or(&[0; COLS]);
        match row {
            0 => self.header(magazine, data, out),
            1..=23 => {
                let pts = self.pts;
                if let Some(r) = self.receiving(m) {
                    let line = &mut r.content.rows[usize::from(row)];
                    for (c, &byte) in line.iter_mut().zip(data) {
                        *c = odd_parity(byte);
                    }
                    r.touch(pts);
                }
            }
            26 => {
                let pts = self.pts;
                if let Some(r) = self.receiving(m) {
                    r.enhance(data);
                    r.touch(pts);
                }
            }
            28 => {
                if let Some(designation) = designation_packet(data)
                    && let Some(r) = self.receiving(m)
                {
                    r.content.designation = Some(designation);
                }
            }
            29 => {
                if let Some(designation) = designation_packet(data) {
                    self.m29[m] = Some(designation);
                }
            }
            _ => {}
        }
    }

    /// The followed page magazine `m` (0-based) is receiving, if any.
    fn receiving(&mut self, m: usize) -> Option<&mut Reception> {
        self.magazines[m].as_mut().filter(|r| r.followed.is_some())
    }

    fn header(&mut self, magazine: u8, d: &[u8; COLS], out: &mut Vec<PageUpdate>) {
        let m = usize::from(magazine - 1);
        let units = hamming_8_4(d[0]);
        let tens = hamming_8_4(d[1]);
        let s2 = hamming_8_4(d[3]).unwrap_or(0);
        let s4 = hamming_8_4(d[5]).unwrap_or(0);
        let c7_10 = hamming_8_4(d[6]).unwrap_or(0);
        let c11_14 = hamming_8_4(d[7]).unwrap_or(0);
        let control = Control {
            erase: s2 & 0x8 != 0,
            newsflash: s4 & 0x4 != 0,
            subtitle: s4 & 0x8 != 0,
            suppress_header: c7_10 & 0x1 != 0,
            inhibit_display: c7_10 & 0x8 != 0,
            serial: c11_14 & 0x1 != 0,
            // C12 is the least significant data bit after C11; as a number it is the most
            // significant bit.
            national: (c11_14 >> 1 & 1) << 2 | (c11_14 >> 2 & 1) << 1 | (c11_14 >> 3 & 1),
        };
        // The header ends the page in progress of this magazine (every magazine in
        // serial mode).
        if control.serial {
            for i in 0..8 {
                self.finish(i, out);
            }
        } else {
            self.finish(m, out);
        }
        let (Some(units), Some(tens)) = (units, tens) else {
            return;
        };
        let page = PageId {
            magazine,
            page: tens << 4 | units,
        };
        if page.page == 0xFF {
            // Time filling header: no page follows.
            return;
        }
        let followed = self.pages.iter().position(|&p| p == page);
        let content = match followed {
            Some(i) => {
                let mut c = match (&self.shown[i], control.erase) {
                    (Some(prev), false) => prev.clone(),
                    _ => Content::empty(),
                };
                c.control = control;
                c.designation = None;
                c
            }
            None => Content::default(),
        };
        self.magazines[m] = Some(Reception {
            page,
            followed,
            content,
            pts: self.pts,
            dirty: followed.is_some(),
            reported: false,
            active_row: 0,
        });
    }

    /// Ends the reception of magazine `m` (0-based), reporting what changed.
    fn finish(&mut self, m: usize, out: &mut Vec<PageUpdate>) {
        self.report(m, out);
        self.magazines[m] = None;
    }

    /// Reports the page of magazine `m` (0-based) when it changed.
    fn report(&mut self, m: usize, out: &mut Vec<PageUpdate>) {
        let m29 = self.m29[m];
        let Some(r) = self.magazines[m].as_mut() else {
            return;
        };
        let Some(i) = r.followed else { return };
        if !r.dirty {
            return;
        }
        r.dirty = false;
        r.reported = true;
        let Some(pts) = r.pts else {
            // No PTS seen yet: nothing can be timed.
            self.shown[i] = Some(r.content.clone());
            return;
        };
        let screen = render(&r.content, m29);
        self.shown[i] = Some(r.content.clone());
        let page = r
            .page
            .number()
            .unwrap_or(u16::from(r.page.magazine) * 100 + u16::from(r.page.page));
        out.push(PageUpdate {
            page,
            update: ScreenUpdate { pts, screen },
        });
    }
}

impl Reception {
    /// A row or enhancement changed the page.
    fn touch(&mut self, pts: Option<u64>) {
        if self.reported && !self.dirty {
            // A change after the page was reported happens when its own PES says.
            self.pts = pts;
        }
        self.dirty = true;
    }

    /// Applies an enhancement packet (X/26): characters from G2 and letters with
    /// diacritical marks.
    fn enhance(&mut self, d: &[u8; COLS]) {
        if hamming_8_4(d[0]).is_none() {
            return;
        }
        for t in d[1..].as_chunks::<3>().0 {
            let Some(v) = hamming_24_18([t[0], t[1], t[2]]) else {
                continue;
            };
            let address = (v & 0x3F) as u8;
            let mode = (v >> 6 & 0x1F) as u8;
            let data = (v >> 11 & 0x7F) as u8;
            if address >= 40 {
                let row = if address == 40 { 24 } else { address - 40 };
                match mode {
                    0x01 | 0x04 => self.active_row = row,
                    0x07 => self.active_row = 0,
                    0x1F => return, // termination marker
                    _ => {}
                }
                continue;
            }
            let row = self.active_row;
            if !(1..=23).contains(&row) || data < 0x20 {
                continue;
            }
            let text = match mode {
                0x0F => g2(data).to_string(),
                0x10 => NationalSubset::None.g0(data).to_string(),
                0x11..=0x1F => compose(NationalSubset::None.g0(data), mode - 0x10),
                _ => continue,
            };
            let e = &mut self.content.enhancements;
            e.retain(|x| x.row != row || x.col != address);
            if e.len() < MAX_ENHANCEMENTS {
                e.push(Enhancement {
                    row,
                    col: address,
                    text,
                });
            }
        }
    }
}

/// The default G0/G2 designation of a format 1 packet X/28/0 or M/29/0.
fn designation_packet(d: &[u8; COLS]) -> Option<u8> {
    let designation = hamming_8_4(d[0])?;
    if designation != 0 && designation != 4 {
        return None;
    }
    let t1 = hamming_24_18([d[1], d[2], d[3]])?;
    Some((t1 >> 7 & 0x7F) as u8)
}

fn colour(code: u8) -> Colour {
    match code & 7 {
        0 => Colour::Black,
        1 => Colour::Red,
        2 => Colour::Green,
        3 => Colour::Yellow,
        4 => Colour::Blue,
        5 => Colour::Magenta,
        6 => Colour::Cyan,
        _ => Colour::White,
    }
}

/// One character position after the spacing attributes are applied.
#[derive(Debug, Clone, Default)]
struct Cell {
    text: Option<String>,
    colour: Colour,
    boxed: bool,
}

/// What a page shows.
fn render(content: &Content, m29: Option<u8>) -> Screen {
    let c = &content.control;
    let designation = content.designation.or(m29).unwrap_or(0) & 0x78;
    let subset = NationalSubset::from_designation(designation | c.national);
    let mut screen = Screen {
        lines: Vec::new(),
        rows: ROWS as u8,
    };
    if c.inhibit_display {
        return screen;
    }
    let mut grid: Vec<Vec<Cell>> = Vec::with_capacity(ROWS);
    let mut any_box = false;
    for (row, chars) in content.rows.iter().enumerate().take(ROWS).skip(1) {
        let mut cells = Vec::with_capacity(COLS);
        let (mut fg, mut mosaic, mut boxed, mut conceal) = (Colour::White, false, false, false);
        for (col, &code) in chars.iter().enumerate() {
            let mut cell = Cell {
                text: None,
                colour: fg,
                boxed,
            };
            match code {
                None => {}
                Some(b @ 0x00..=0x07) => {
                    fg = colour(b);
                    mosaic = false;
                    conceal = false;
                }
                Some(0x0A) => boxed = false,
                Some(0x0B) => {
                    boxed = true;
                    any_box = true;
                }
                Some(b @ 0x10..=0x17) => {
                    fg = colour(b);
                    mosaic = true;
                    conceal = false;
                }
                Some(0x18) => conceal = true,
                Some(0x00..=0x1F) => {}
                Some(b) => {
                    let graphic = mosaic && !(0x40..=0x5F).contains(&b);
                    if !graphic && !conceal {
                        cell.text = Some(subset.g0(b).to_string());
                    }
                }
            }
            if let Some(e) = content
                .enhancements
                .iter()
                .find(|e| usize::from(e.row) == row && usize::from(e.col) == col)
            {
                cell.text = Some(e.text.clone());
            }
            cells.push(cell);
        }
        grid.push(cells);
    }
    let boxed_only = (c.subtitle || c.newsflash) && any_box;
    for (i, cells) in grid.into_iter().enumerate() {
        let mut line = LineBuilder::default();
        for cell in cells {
            let visible = !boxed_only || cell.boxed;
            match cell.text.filter(|_| visible) {
                Some(text) => {
                    for ch in text.chars() {
                        line.push(Some(ch), cell.colour, false);
                    }
                }
                None => line.push(None, cell.colour, false),
            }
        }
        if let Some(l) = line.finish(u8::try_from(i + 1).unwrap_or(0)) {
            screen.lines.push(l);
        }
    }
    screen
}

/// Builders for teletext packets and PES packets (used by the subtitle page encoder
/// [`encode_screen`](crate::teletext_encode::encode_screen), and by tests and fixtures).
pub mod encode {
    use super::{hamming_8_4_encode, hamming_24_18_encode, with_odd_parity};
    use crate::pes::encode_timestamp;
    pub use crate::teletext_encode::{encode_screen, pes_for_screen};

    /// One teletext packet: two address bytes and 40 data bytes, in transmission bit order
    /// before the DVB bit reversal.
    pub type Packet = [u8; 42];

    pub(crate) fn address(magazine: u8, row: u8) -> [u8; 2] {
        let m = magazine & 7;
        [
            hamming_8_4_encode(m | (row & 1) << 3),
            hamming_8_4_encode(row >> 1),
        ]
    }

    /// Header flags of [`header`].
    #[derive(Debug, Clone, Copy, Default)]
    pub struct HeaderFlags {
        /// C4 erase page.
        pub erase: bool,
        /// C6 subtitle.
        pub subtitle: bool,
        /// C11 serial mode.
        pub serial: bool,
        /// C12..C14 as a number (0 English, 1 German, 2 Swedish, 3 Italian, 4 French,
        /// 5 Portuguese/Spanish, 6 Czech/Slovak).
        pub national: u8,
    }

    /// A page header (X/0) for page `page` (`0x88`) of `magazine` (1..=8).
    #[must_use]
    pub fn header(magazine: u8, page: u8, flags: HeaderFlags) -> Packet {
        let mut p = [0u8; 42];
        p[..2].copy_from_slice(&address(magazine, 0));
        let n = flags.national & 7;
        let c11_14 = u8::from(flags.serial) | (n >> 2 & 1) << 1 | (n >> 1 & 1) << 2 | (n & 1) << 3;
        let fields = [
            page & 0x0F,
            page >> 4,
            0,
            if flags.erase { 0x8 } else { 0 },
            0,
            if flags.subtitle { 0x8 } else { 0 },
            0,
            c11_14,
        ];
        for (o, f) in p[2..10].iter_mut().zip(fields) {
            *o = hamming_8_4_encode(f);
        }
        for o in &mut p[10..] {
            *o = with_odd_parity(b' ');
        }
        p
    }

    /// A row (X/1..X/23) with up to 40 characters (7-bit codes; shorter rows are padded
    /// with spaces).
    #[must_use]
    pub fn row(magazine: u8, row: u8, text: &[u8]) -> Packet {
        let mut p = [0u8; 42];
        p[..2].copy_from_slice(&address(magazine, row));
        for (i, o) in p[2..].iter_mut().enumerate() {
            *o = with_odd_parity(text.get(i).copied().unwrap_or(b' '));
        }
        p
    }

    /// A subtitle row: start box twice, the text, end box twice.
    #[must_use]
    pub fn boxed_row(magazine: u8, row_number: u8, colour: u8, text: &[u8]) -> Packet {
        let mut line = vec![colour & 7, 0x0B, 0x0B];
        line.extend_from_slice(text);
        line.extend_from_slice(&[0x0A, 0x0A]);
        row(magazine, row_number, &line)
    }

    /// An enhancement packet X/26 with up to 13 triplets `(address, mode, data)`; the rest
    /// is filled with termination markers.
    #[must_use]
    pub fn enhancement(magazine: u8, designation: u8, triplets: &[(u8, u8, u8)]) -> Packet {
        let mut p = [0u8; 42];
        p[..2].copy_from_slice(&address(magazine, 26));
        p[2] = hamming_8_4_encode(designation & 0x0F);
        for i in 0..13 {
            let (a, m, d) = triplets.get(i).copied().unwrap_or((63, 0x1F, 0));
            let v = u32::from(a & 0x3F) | u32::from(m & 0x1F) << 6 | u32::from(d & 0x7F) << 11;
            p[3 + i * 3..6 + i * 3].copy_from_slice(&hamming_24_18_encode(v));
        }
        p
    }

    /// A complete teletext PES packet (`stream_id` 0xBD) with these packets as subtitle
    /// data units (`data_identifier` 0x10, data unit 0x03), PTS `pts`. As EN 300 472 asks,
    /// `PES_header_data_length` is 0x24 and the packet is padded with stuffing data units
    /// (id 0xFF) so that it fills whole TS packets; the last stuffing unit is shortened to
    /// fit exactly, so every unit in the payload is well-formed.
    #[must_use]
    pub fn pes(pts: u64, packets: &[Packet]) -> Vec<u8> {
        let mut payload = vec![0x10u8]; // data_identifier: EBU data
        for p in packets {
            payload.push(super::DATA_UNIT_SUBTITLE);
            payload.push(0x2C);
            let mut unit = [0u8; 44];
            unit[0] = 0xC0 | 21; // field parity, line offset
            unit[1] = 0xE4; // framing code
            unit[2..].copy_from_slice(p);
            payload.extend(unit.iter().map(|b| b.reverse_bits()));
        }
        // 9 bytes of PES header + 0x24 header data + payload, padded to N * 184.
        let header = 9 + 0x24;
        let mut total = (header + payload.len()).div_ceil(184) * 184;
        let mut pad = total - header - payload.len();
        if pad == 1 {
            // A stuffing unit needs at least two bytes (id and length).
            total += 184;
            pad += 184;
        }
        while pad > 0 {
            let mut unit = pad.min(46);
            if pad - unit == 1 {
                unit -= 1;
            }
            payload.push(0xFF);
            payload.push(u8::try_from(unit - 2).unwrap_or(0x2C));
            payload.extend(std::iter::repeat_n(0xFFu8, unit - 2));
            pad -= unit;
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&[0, 0, 1, 0xBD]);
        let len = u16::try_from(total - 6).unwrap_or(u16::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&[0x85, 0x80, 0x24]);
        out.extend_from_slice(&encode_timestamp(0x2, pts));
        out.extend(std::iter::repeat_n(0xFF, 0x24 - 5));
        out.extend_from_slice(&payload);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::encode::{HeaderFlags, boxed_row, enhancement, header, pes, row};
    use super::*;

    fn decode(
        decoder: &mut TeletextDecoder,
        pts: u64,
        packets: &[encode::Packet],
    ) -> Vec<PageUpdate> {
        let pes = pes(pts, packets);
        let mut out = Vec::new();
        decoder.push_pes(Some(pts), &pes[9 + 0x24..], &mut out);
        out
    }

    fn sub(erase: bool) -> HeaderFlags {
        HeaderFlags {
            erase,
            subtitle: true,
            ..HeaderFlags::default()
        }
    }

    #[test]
    fn hamming_8_4_known_values_and_correction() {
        let known = [
            0x15, 0x02, 0x49, 0x5E, 0x64, 0x73, 0x38, 0x2F, 0xD0, 0xC7, 0x8C, 0x9B, 0xA1, 0xB6,
            0xFD, 0xEA,
        ];
        for (d, &b) in known.iter().enumerate() {
            assert_eq!(hamming_8_4_encode(d as u8), b);
            assert_eq!(hamming_8_4(b), Some(d as u8));
            for bit in 0..8 {
                assert_eq!(
                    hamming_8_4(b ^ 1 << bit),
                    Some(d as u8),
                    "single error corrected"
                );
            }
            assert_eq!(hamming_8_4(b ^ 0b11), None, "double error detected");
        }
    }

    #[test]
    fn hamming_24_18_roundtrip_and_correction() {
        for v in [0u32, 1, 0x2_AAAA, 0x1_5555, 0x3_FFFF, 0x1234] {
            let t = hamming_24_18_encode(v);
            assert_eq!(hamming_24_18(t), Some(v));
            for bit in 0..24 {
                let mut e = t;
                e[bit / 8] ^= 1 << (bit % 8);
                assert_eq!(hamming_24_18(e), Some(v), "bit {bit} corrected for {v:#x}");
            }
            let mut e = t;
            e[0] ^= 0b101;
            assert_eq!(hamming_24_18(e), None, "double error detected");
        }
    }

    #[test]
    fn parity() {
        assert_eq!(odd_parity(with_odd_parity(b'A')), Some(b'A'));
        assert_eq!(odd_parity(with_odd_parity(b'A') ^ 0x01), None);
        assert_eq!(with_odd_parity(b'C'), 0x43);
        assert_eq!(with_odd_parity(b'A'), 0xC1);
    }

    #[test]
    fn page_numbers() {
        let p = PageId::from_number(888).unwrap();
        assert_eq!((p.magazine, p.page), (8, 0x88));
        assert_eq!(p.number(), Some(888));
        assert_eq!(PageId::from_descriptor(0, 0x88), p);
        assert_eq!(PageId::from_number(99), None);
        assert_eq!(
            PageId {
                magazine: 1,
                page: 0xFA
            }
            .number(),
            None
        );
    }

    #[test]
    fn subtitle_page_is_assembled_with_box_and_colour() {
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(
            &mut d,
            90_000,
            &[
                header(8, 0x88, sub(true)),
                row(8, 1, b"not boxed: hidden"),
                boxed_row(8, 22, 3, b"Hallo daar"),
                boxed_row(8, 23, 7, b"tweede regel"),
            ],
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].page, 888);
        assert_eq!(out[0].update.pts, 90_000);
        let s = &out[0].update.screen;
        assert_eq!(s.text(), "Hallo daar\ntweede regel");
        assert_eq!(s.lines[0].row, 22);
        assert_eq!(s.lines[0].spans[0].colour, Colour::Yellow);
        assert_eq!(s.lines[1].spans[0].colour, Colour::White);

        // An erase without rows clears the screen.
        let out = decode(&mut d, 180_000, &[header(8, 0x88, sub(true))]);
        assert_eq!(out.len(), 1);
        assert!(out[0].update.screen.is_empty());
        assert_eq!(out[0].update.pts, 180_000);
    }

    #[test]
    fn other_pages_and_magazines_are_ignored() {
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(
            &mut d,
            1000,
            &[
                header(8, 0x89, sub(true)),
                boxed_row(8, 22, 7, b"page 889"),
                header(1, 0x00, HeaderFlags::default()),
                row(1, 5, b"page 100"),
            ],
        );
        assert!(out.is_empty());
    }

    #[test]
    fn rows_after_report_take_their_own_pts_and_no_erase_keeps_rows() {
        let mut d = TeletextDecoder::new(&[888]);
        decode(
            &mut d,
            1000,
            &[header(8, 0x88, sub(true)), boxed_row(8, 22, 7, b"een")],
        );
        // Same page, later PES, no header: added row.
        let out = decode(&mut d, 5000, &[boxed_row(8, 23, 7, b"twee")]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].update.pts, 5000);
        assert_eq!(out[0].update.screen.text(), "een\ntwee");
        // New header without erase keeps rows; row 22 replaced.
        let out = decode(
            &mut d,
            9000,
            &[header(8, 0x88, sub(false)), boxed_row(8, 22, 7, b"drie")],
        );
        assert_eq!(out[0].update.screen.text(), "drie\ntwee");
    }

    #[test]
    fn national_subsets() {
        // Dutch text with the German subset: ä ö ü ß at the national positions.
        let mut d = TeletextDecoder::new(&[888]);
        let flags = HeaderFlags {
            national: 1,
            ..sub(true)
        };
        let out = decode(
            &mut d,
            1,
            &[header(8, 0x88, flags), boxed_row(8, 22, 7, b"Gr|~e")],
        );
        assert_eq!(out[0].update.screen.text(), "Größe");
        // French: é ë è ç ù.
        let flags = HeaderFlags {
            national: 4,
            ..sub(true)
        };
        let out = decode(
            &mut d,
            2,
            &[header(8, 0x88, flags), boxed_row(8, 22, 7, b"caf# g[#rd")],
        );
        assert_eq!(out[0].update.screen.text(), "café gëérd");
        // English (default): £ and #.
        let out = decode(
            &mut d,
            3,
            &[header(8, 0x88, sub(true)), boxed_row(8, 22, 7, b"#5 _1")],
        );
        assert_eq!(out[0].update.screen.text(), "£5 #1");
        // Swedish: å ä ö.
        let flags = HeaderFlags {
            national: 2,
            ..sub(true)
        };
        let out = decode(
            &mut d,
            4,
            &[header(8, 0x88, flags), boxed_row(8, 22, 7, b"p} {ng|")],
        );
        assert_eq!(out[0].update.screen.text(), "på ängö");
    }

    #[test]
    fn enhancements_give_dutch_accents_and_ij() {
        // "ij cafe geerd" with X/26: é on "cafe", ë on "geeerd", ĳ as one
        // character from G2. Columns count from the start of the row text (after the
        // colour and two start box codes at columns 0..=2).
        let text = b"ij cafe geerd";
        let col = |i: u8| 3 + i;
        let triplets = [
            (40 + 22, 0x04, 0),    // active row 22
            (col(0), 0x0F, 0x76),  // G2 0x76: ij
            (col(1), 0x10, b' '),  // the j becomes a space
            (col(6), 0x12, b'e'),  // e acute
            (col(10), 0x18, b'e'), // e diaeresis
        ];
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(
            &mut d,
            7,
            &[
                header(8, 0x88, sub(true)),
                boxed_row(8, 22, 7, text),
                enhancement(8, 0, &triplets),
            ],
        );
        assert_eq!(out[0].update.screen.text(), "ĳ  café geërd");
    }

    #[test]
    fn serial_mode_header_ends_other_magazines() {
        let mut d = TeletextDecoder::new(&[888]);
        let serial = HeaderFlags {
            serial: true,
            ..sub(true)
        };
        let out = decode(
            &mut d,
            10,
            &[header(8, 0x88, serial), boxed_row(8, 22, 7, b"a")],
        );
        assert_eq!(out.len(), 1);
        // A header of magazine 1 in serial mode ends page 888; rows of magazine 8 after it
        // no longer belong to the page.
        let out = decode(
            &mut d,
            20,
            &[
                header(
                    1,
                    0x00,
                    HeaderFlags {
                        serial: true,
                        ..HeaderFlags::default()
                    },
                ),
                boxed_row(8, 23, 7, b"stray"),
            ],
        );
        assert!(out.is_empty());
    }

    #[test]
    fn broken_input_does_not_panic() {
        let mut d = TeletextDecoder::new(&[888]);
        let mut out = Vec::new();
        d.push_pes(Some(1), &[], &mut out);
        d.push_pes(Some(1), &[0x10, 0x03, 0x2C, 1, 2, 3], &mut out);
        d.push_pes(Some(1), &[0x10, 0x03, 0xFF], &mut out);
        let mut junk = vec![0x10];
        for i in 0..2000u32 {
            junk.push((i * 7919 % 251) as u8);
        }
        d.push_pes(Some(1), &junk, &mut out);
        let _ = out;
    }

    #[test]
    fn compose_falls_back_to_combining_marks() {
        assert_eq!(compose('e', 2), "é");
        assert_eq!(compose('e', 8), "ë");
        assert_eq!(compose('q', 2), "q\u{301}");
        assert_eq!(compose('e', 0), "e");
    }
}
