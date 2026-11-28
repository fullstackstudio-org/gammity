//! EBU teletext subtitle page encoder (ETSI EN 300 706 / EN 300 472): the inverse of
//! [`crate::teletext::TeletextDecoder`] for one [`Screen`].
//!
//! [`encode_screen`] produces the packets of one transmission of a subtitle page:
//!
//! - Header X/0 with C4 (erase page), C6 (subtitle) and C7 (suppress header) set, so a
//!   decoder replaces what the page showed and does not display the header row. C8/C9 are
//!   left clear and the subcode is zero. The national option bits C12..C14 select the Latin
//!   G0 subset for the language.
//! - Languages whose subset cannot be selected by C12..C14 alone (Polish, Turkish,
//!   Serbian/Croatian/Slovenian, Romanian) additionally get a packet X/28/0 carrying the
//!   character set group; the header carries the option bits. The designation bits are laid
//!   out exactly as [`crate::teletext::NationalSubset::from_designation`] reads them.
//! - One packet per text row (X/1..X/23): optional left padding, a colour spacing attribute,
//!   start box twice, the text, end box twice. Only the boxed text is displayed. The text is
//!   centred, spacing attributes take cells (a colour change at a space replaces that
//!   space, anywhere else it costs one extra cell that shows as a space), and lines longer
//!   than 37 cells are word-wrapped (words longer than a row are hard-broken). Double height
//!   and italics are not used.
//! - Characters the selected national subset (or the basic G0 set) has are written
//!   directly. Others are written as their base letter plus an X/26 enhancement triplet:
//!   "G0 character with diacritical mark" (modes 0x11..0x1F) or a G2 character (mode 0x0F).
//!   Characters that cannot be represented become `?`; combining marks and control
//!   characters are dropped, dashes become `-`, `…` becomes `...` and Romanian comma-below letters become the
//!   cedilla forms of the teletext set.
//! - Placement is bottom-aligned, ending at row 22 with one empty row between lines (rows
//!   20 and 22 for two lines), or top-aligned from row 2 when [`Screen::at_top`]. More than
//!   11 rows use consecutive rows; more than 22 rows are cut off. The source row numbers
//!   are not used otherwise.
//! - An empty screen yields only the header: it erases the page, which clears the subtitle.
//!
//! Everything here is pure and never panics.

use crate::subtitle::{Colour, Screen};
use crate::teletext::encode::{self, HeaderFlags, Packet};
use crate::teletext::{
    COMPOSED, G2_LATIN, NationalSubset, PageId, hamming_8_4_encode, hamming_24_18_encode,
};

/// Most text cells in a row (columns 3..=39, after the colour attribute and start box).
const MAX_TEXT: usize = 37;
/// Most rows of a page.
const MAX_ROWS: usize = 22;
/// Last row used for bottom-aligned subtitles.
const LAST_ROW: usize = 22;
/// Triplets in one X/26 packet.
const TRIPLETS: usize = 13;
/// X/26 designation codes 0..=15.
const MAX_ENHANCEMENT_PACKETS: u8 = 16;

type Styled = Vec<(char, Colour)>;
/// An X/26 triplet `(address, mode, data)`.
type Triplet = (u8, u8, u8);
/// The enhancement triplets of one text row (its number and the column triplets).
type RowEnhancements = (u8, Vec<Triplet>);

/// The complete packets of one transmission of subtitle page `page` (a three-digit number,
/// 100..=899; an invalid number gives no packets) showing `screen`; see the module
/// documentation. `language` is an ISO 639-2 (or 639-1) code that selects the national
/// character subset; `None` or an unknown code selects the English subset.
#[must_use]
pub fn encode_screen(page: u16, screen: &Screen, language: Option<&str>) -> Vec<Packet> {
    let Some(id) = PageId::from_number(page) else {
        return Vec::new();
    };
    let set = CharSet::for_language(language);
    let rows = wrap_screen(screen);
    let numbers = row_numbers(rows.len(), screen.at_top());

    let mut header = encode::header(
        id.magazine,
        id.page,
        HeaderFlags {
            erase: true,
            subtitle: true,
            serial: false,
            national: set.option,
        },
    );
    // C7 (suppress header): bit 0 of the field with C7..C10 (the eighth header byte).
    header[8] = hamming_8_4_encode(0x1);
    let mut packets = vec![header];

    let mut enhancements: Vec<RowEnhancements> = Vec::new();
    for (chars, &number) in rows.iter().zip(&numbers) {
        let (lead, cells) = layout_cells(chars);
        let padding = (40usize.saturating_sub(cells.len()) / 2).saturating_sub(3);
        let mut line = vec![b' '; padding];
        line.push(colour_code(lead));
        line.extend_from_slice(&[0x0B, 0x0B]);
        let mut row_enhancements = Vec::new();
        for cell in &cells {
            match *cell {
                Cell::Attr(colour) => line.push(colour_code(colour)),
                Cell::Char(c) => {
                    let (code, enhancement) = glyph(set.subset, c);
                    if let (Some((mode, data)), Ok(col)) = (enhancement, u8::try_from(line.len()))
                        && col < 40
                    {
                        row_enhancements.push((col, mode, data));
                    }
                    line.push(code);
                }
            }
        }
        line.extend_from_slice(&[0x0A, 0x0A]);
        packets.push(encode::row(id.magazine, number, &line));
        if !row_enhancements.is_empty() {
            enhancements.push((number, row_enhancements));
        }
    }
    enhancement_packets(id.magazine, &enhancements, &mut packets);
    if set.group != 0 && !rows.is_empty() {
        packets.push(designation_packet(id.magazine, set.designation()));
    }
    packets
}

/// The complete teletext PES packet (PTS `pts`) for [`encode_screen`], ready to be
/// packetised onto the teletext PID.
#[must_use]
pub fn pes_for_screen(pts: u64, page: u16, screen: &Screen, language: Option<&str>) -> Vec<u8> {
    encode::pes(pts, &encode_screen(page, screen, language))
}

/// A national character set: the G0 subset with the group/option it is designated by.
struct CharSet {
    subset: NationalSubset,
    /// Character set group (upper four bits of the designation; 0 for the groups that
    /// C12..C14 alone can select).
    group: u8,
    /// C12..C14 as a number.
    option: u8,
}

impl CharSet {
    fn for_language(language: Option<&str>) -> Self {
        let lang = language.unwrap_or_default().trim().to_ascii_lowercase();
        let lang = lang.split(['-', '_']).next().unwrap_or_default();
        let (group, option) = match lang {
            "deu" | "ger" | "de" => (0, 1),
            "swe" | "fin" | "hun" | "sv" | "fi" | "hu" => (0, 2),
            "ita" | "it" => (0, 3),
            "fra" | "fre" | "fr" => (0, 4),
            "spa" | "por" | "es" | "pt" => (0, 5),
            "ces" | "cze" | "slk" | "slo" | "cs" | "sk" => (0, 6),
            "pol" | "pl" => (1, 0),
            "tur" | "tr" => (2, 6),
            "srp" | "hrv" | "slv" | "scr" | "scc" | "sr" | "hr" | "sl" => (3, 5),
            "ron" | "rum" | "ro" => (3, 7),
            _ => (0, 0),
        };
        Self {
            subset: NationalSubset::from_designation(group << 3 | option),
            group,
            option,
        }
    }

    fn designation(&self) -> u8 {
        self.group << 3 | self.option
    }
}

/// X/28/0 (format 1) with the default G0/G2 character set designation.
fn designation_packet(magazine: u8, designation: u8) -> Packet {
    let mut p = [0u8; 42];
    p[..2].copy_from_slice(&encode::address(magazine, 28));
    p[2] = hamming_8_4_encode(0); // designation code 0
    // Triplet 1: page function 0 (level 1 page), coding 0 (7-bit), then the designation.
    let t1 = u32::from(designation & 0x7F) << 7;
    p[3..6].copy_from_slice(&hamming_24_18_encode(t1));
    for chunk in p[6..].as_chunks_mut::<3>().0 {
        chunk.copy_from_slice(&hamming_24_18_encode(0));
    }
    p
}

/// Packs the enhancements (per row, columns ascending) into X/26 packets, repeating the
/// row address at the start of each packet; what does not fit in 16 packets is dropped
/// (those characters stay their base letters).
fn enhancement_packets(magazine: u8, rows: &[RowEnhancements], out: &mut Vec<Packet>) {
    let mut current: Vec<Triplet> = Vec::new();
    let mut current_row: Option<u8> = None;
    let mut count: u8 = 0;
    for (row, items) in rows {
        for &(col, mode, data) in items {
            let needed = if current_row == Some(*row) { 1 } else { 2 };
            if current.len() + needed > TRIPLETS {
                if count >= MAX_ENHANCEMENT_PACKETS {
                    return;
                }
                out.push(encode::enhancement(magazine, count, &current));
                count += 1;
                current.clear();
                current_row = None;
            }
            if current_row != Some(*row) {
                // Row address group: address 40 + row, mode 0x04 (set active position).
                current.push((40 + row, 0x04, 0));
                current_row = Some(*row);
            }
            current.push((col, mode, data));
        }
    }
    if !current.is_empty() && count < MAX_ENHANCEMENT_PACKETS {
        out.push(encode::enhancement(magazine, count, &current));
    }
}

/// Teletext rows for `n` text rows: bottom-aligned ending at row 22, or top-aligned from
/// row 2, with one empty row between them while that fits.
fn row_numbers(n: usize, top: bool) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let step = if n <= 11 { 2 } else { 1 };
    let first = if top {
        step
    } else {
        LAST_ROW.saturating_sub(step * (n - 1)).max(1)
    };
    (0..n)
        .map(|i| u8::try_from(first + step * i).unwrap_or(23))
        .collect()
}

/// The spacing attribute code of a colour (alpha colours 0x00..=0x07).
fn colour_code(colour: Colour) -> u8 {
    match colour {
        Colour::Black => 0,
        Colour::Red => 1,
        Colour::Green => 2,
        Colour::Yellow => 3,
        Colour::Blue => 4,
        Colour::Magenta => 5,
        Colour::Cyan => 6,
        Colour::White => 7,
    }
}

/// One cell of a text row after the spacing attributes are placed.
#[derive(Debug, Clone, Copy)]
enum Cell {
    Attr(Colour),
    Char(char),
}

/// The cells of a row of styled characters and the colour in force at its start: a colour
/// change at a space takes that space as its attribute cell, elsewhere it adds a cell.
fn layout_cells(chars: &[(char, Colour)]) -> (Colour, Vec<Cell>) {
    let lead = chars
        .iter()
        .find(|(c, _)| *c != ' ')
        .map_or(Colour::White, |&(_, colour)| colour);
    let mut cells: Vec<Cell> = Vec::with_capacity(chars.len());
    let mut current = lead;
    for &(c, colour) in chars {
        if c != ' ' && colour != current {
            if matches!(cells.last(), Some(Cell::Char(' '))) {
                cells.pop();
            }
            cells.push(Cell::Attr(colour));
            current = colour;
        }
        cells.push(Cell::Char(c));
    }
    while matches!(cells.last(), Some(Cell::Char(' '))) {
        cells.pop();
    }
    (lead, cells)
}

fn cell_count(chars: &[(char, Colour)]) -> usize {
    layout_cells(chars).1.len()
}

/// Appends a character in the form the page can show: whitespace becomes a space, dashes a
/// hyphen, `…` three dots; combining marks and control characters are dropped.
fn push_normalised(out: &mut Styled, ch: char, colour: Colour) {
    match ch {
        '\u{300}'..='\u{36F}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}' => {}
        '–' | '—' | '‐' | '‑' | '−' => out.push(('-', colour)),
        // Romanian comma-below letters: the teletext set has the cedilla forms.
        'ș' => out.push(('ş', colour)),
        'ț' => out.push(('ţ', colour)),
        'Ș' => out.push(('Ş', colour)),
        'Ț' => out.push(('Ţ', colour)),
        '…' => out.extend([('.', colour); 3]),
        c if c.is_whitespace() => out.push((' ', colour)),
        c if c.is_control() => {}
        c => out.push((c, colour)),
    }
}

/// The text rows of a screen: every line split into words and wrapped to rows of at most
/// [`MAX_TEXT`] cells.
fn wrap_screen(screen: &Screen) -> Vec<Styled> {
    let mut rows: Vec<Styled> = Vec::new();
    for line in &screen.lines {
        let mut chars: Styled = Vec::new();
        for span in &line.spans {
            for ch in span.text.chars() {
                push_normalised(&mut chars, ch, span.colour);
            }
        }
        let words: Vec<Styled> = chars
            .split(|&(c, _)| c == ' ')
            .filter(|w| !w.is_empty())
            .map(<[_]>::to_vec)
            .collect();
        wrap_words(&words, &mut rows);
        if rows.len() >= MAX_ROWS {
            break;
        }
    }
    rows.truncate(MAX_ROWS);
    rows
}

/// Greedy word wrap of one line into `rows`; a word that does not fit a row on its own is
/// hard-broken.
fn wrap_words(words: &[Styled], rows: &mut Vec<Styled>) {
    let mut current: Styled = Vec::new();
    for word in words {
        let mut word: &[(char, Colour)] = word;
        while !word.is_empty() {
            let mut candidate = current.clone();
            if !candidate.is_empty() {
                candidate.push((' ', Colour::White));
            }
            candidate.extend_from_slice(word);
            if cell_count(&candidate) <= MAX_TEXT {
                current = candidate;
                break;
            }
            if !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                if rows.len() >= MAX_ROWS {
                    return;
                }
                continue;
            }
            // The word alone is longer than a row.
            let mut k = 1;
            while k < word.len() && cell_count(&word[..=k]) <= MAX_TEXT {
                k += 1;
            }
            rows.push(word[..k].to_vec());
            if rows.len() >= MAX_ROWS {
                return;
            }
            word = &word[k..];
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
}

/// The 7-bit code to write for `ch` and the enhancement `(mode, data)` that completes it.
fn glyph(subset: NationalSubset, ch: char) -> (u8, Option<(u8, u8)>) {
    if let Some(code) = (0x20..=0x7Eu8).find(|&code| subset.g0(code) == ch) {
        return (code, None);
    }
    // A letter with a diacritical mark: the base letter with a mark from table 28.
    for (i, (bases, composed)) in COMPOSED.iter().enumerate() {
        if let Some(pos) = composed.chars().position(|c| c == ch)
            && let Some(base) = bases.chars().nth(pos)
            && base.is_ascii()
            && let Ok(mark) = u8::try_from(i + 1)
        {
            let code = base as u8;
            return (code, Some((0x10 + mark, code)));
        }
    }
    // A character of the G2 supplementary set.
    if let Some(index) = G2_LATIN.iter().skip(1).position(|&c| c == ch)
        && let Ok(code) = u8::try_from(index + 1 + 0x20)
    {
        return (g2_fallback(ch), Some((0x0F, code)));
    }
    (b'?', None)
}

/// What a decoder that ignores X/26 shows for a G2-only character.
fn g2_fallback(ch: char) -> u8 {
    match ch {
        'ß' => b's',
        'œ' | 'ø' | 'ð' => b'o',
        'Œ' | 'Ø' => b'O',
        'æ' => b'a',
        'Æ' => b'A',
        'ĳ' => b'i',
        'Ĳ' => b'I',
        'đ' => b'd',
        'Đ' => b'D',
        'ł' | 'ŀ' => b'l',
        'Ł' | 'Ŀ' => b'L',
        'þ' => b'p',
        'Þ' => b'P',
        'ħ' => b'h',
        'Ħ' => b'H',
        _ => b'?',
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitle::{Line, Span};
    use crate::teletext::{PageUpdate, TeletextDecoder, hamming_8_4, odd_parity};

    fn line(row: u8, spans: &[(&str, Colour)]) -> Line {
        Line {
            row,
            spans: spans
                .iter()
                .map(|&(text, colour)| Span {
                    text: text.to_string(),
                    colour,
                    italic: false,
                })
                .collect(),
        }
    }

    fn screen(lines: Vec<Line>) -> Screen {
        Screen { lines, rows: 24 }
    }

    fn decode(
        decoder: &mut TeletextDecoder,
        pts: u64,
        page: u16,
        s: &Screen,
        language: &str,
    ) -> Vec<PageUpdate> {
        let pes = pes_for_screen(pts, page, s, Some(language));
        assert_eq!(pes.len() % 184, 0, "PES fills whole TS packets");
        let mut out = Vec::new();
        decoder.push_pes(Some(pts), &pes[9 + 0x24..], &mut out);
        out
    }

    fn row_of(p: &Packet) -> u8 {
        let a = hamming_8_4(p[0]).unwrap_or(0);
        let b = hamming_8_4(p[1]).unwrap_or(0);
        (a >> 3) | (b << 1)
    }

    const LINE_ONE: &str = "Dag allemaal, één café";
    const LINE_TWO: &str = "Größe façade naïef";

    #[test]
    fn roundtrip_with_accents_in_several_languages() {
        let input = screen(vec![
            line(20, &[(LINE_ONE, Colour::White)]),
            line(22, &[(LINE_TWO, Colour::Yellow)]),
        ]);
        for language in ["nld", "deu", "fra", "eng", "ita", "spa", "swe", "ces"] {
            let mut d = TeletextDecoder::new(&[888]);
            let out = decode(&mut d, 90_000, 888, &input, language);
            assert_eq!(out.len(), 1, "{language}");
            let s = &out[0].update.screen;
            assert_eq!(s.text(), format!("{LINE_ONE}\n{LINE_TWO}"), "{language}");
            assert_eq!(s.lines[0].spans.len(), 1);
            assert_eq!(s.lines[0].spans[0].colour, Colour::White);
            assert_eq!(s.lines[1].spans.len(), 1);
            assert_eq!(s.lines[1].spans[0].colour, Colour::Yellow);
            assert_eq!((s.lines[0].row, s.lines[1].row), (20, 22), "{language}");
            assert!(!s.at_top());
        }
    }

    #[test]
    fn top_aligned_screen_stays_at_top() {
        let input = screen(vec![
            line(1, &[("Boven", Colour::Cyan)]),
            line(3, &[("tweede", Colour::Green)]),
        ]);
        let mut d = TeletextDecoder::new(&[100]);
        let out = decode(&mut d, 1000, 100, &input, "nld");
        let s = &out[0].update.screen;
        assert_eq!(s.text(), "Boven\ntweede");
        assert_eq!((s.lines[0].row, s.lines[1].row), (2, 4));
        assert!(s.at_top());
        assert_eq!(s.lines[0].spans[0].colour, Colour::Cyan);
        assert_eq!(s.lines[1].spans[0].colour, Colour::Green);
    }

    #[test]
    fn colour_changes_within_a_line() {
        let input = screen(vec![line(
            22,
            &[("Hallo ", Colour::Red), ("wereld", Colour::Blue)],
        )]);
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(&mut d, 1000, 888, &input, "eng");
        let l = &out[0].update.screen.lines[0];
        assert_eq!(l.text(), "Hallo wereld");
        assert_eq!(l.spans.len(), 2);
        assert_eq!(l.spans[0].colour, Colour::Red);
        assert_eq!(l.spans[1].colour, Colour::Blue);
    }

    #[test]
    fn long_line_is_wrapped_at_words() {
        let text = "Dit is een heel lange regel die niet op een rij past nu";
        assert_eq!(text.chars().count(), 55);
        let input = screen(vec![line(22, &[(text, Colour::White)])]);
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(&mut d, 1000, 888, &input, "nld");
        let s = &out[0].update.screen;
        assert_eq!(s.lines.len(), 2);
        assert!(s.lines.iter().all(|l| l.text().chars().count() <= 37));
        assert_eq!(s.text().replace('\n', " "), text);
        assert_eq!((s.lines[0].row, s.lines[1].row), (20, 22));
    }

    #[test]
    fn empty_screen_clears_the_page() {
        let shown = screen(vec![line(22, &[("Hallo", Colour::White)])]);
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(&mut d, 90_000, 888, &shown, "nld");
        assert_eq!(out[0].update.screen.text(), "Hallo");
        let packets = encode_screen(888, &Screen::default(), Some("nld"));
        assert_eq!(packets.len(), 1, "only the header");
        let out = decode(&mut d, 180_000, 888, &Screen::default(), "nld");
        assert_eq!(out.len(), 1);
        assert!(out[0].update.screen.is_empty());
        assert_eq!(out[0].update.pts, 180_000);
    }

    #[test]
    fn languages_with_a_character_set_designation() {
        let cases = [
            ("pol", "Zażółć gęślą jaźń, ĄĆĘŃÓŹŻ"),
            ("tur", "Çağrı İstanbul şöyle ığüşçö"),
            ("hrv", "Čačak đak šuma žaba ćup"),
            ("ron", "Ţară şi mâncare, ăâîşţ"),
            ("swe", "Åke ställde frågan"),
        ];
        for (language, text) in cases {
            let input = screen(vec![line(22, &[(text, Colour::White)])]);
            let mut d = TeletextDecoder::new(&[888]);
            let out = decode(&mut d, 1000, 888, &input, language);
            assert_eq!(out[0].update.screen.text(), text, "{language}");
        }
    }

    #[test]
    fn packets_are_well_formed() {
        let input = screen(vec![
            line(20, &[(LINE_ONE, Colour::White)]),
            line(21, &[(LINE_TWO, Colour::Yellow)]),
            line(22, &[("ĳs œuvre æ ø ß", Colour::Cyan)]),
        ]);
        for language in [None, Some("deu"), Some("pol")] {
            let packets = encode_screen(888, &input, language);
            assert!(packets.len() > 4);
            for p in &packets {
                let a = hamming_8_4(p[0]).expect("address byte 1");
                assert!(hamming_8_4(p[1]).is_some(), "address byte 2");
                assert_eq!(a & 7, 0, "magazine 8 is written as 0");
                match row_of(p) {
                    0 => {
                        for &x in &p[2..10] {
                            assert!(hamming_8_4(x).is_some());
                        }
                        assert!(p[10..].iter().all(|&x| odd_parity(x).is_some()));
                    }
                    1..=23 => assert!(p[2..].iter().all(|&x| odd_parity(x).is_some())),
                    26 | 28 => assert!(hamming_8_4(p[2]).is_some()),
                    other => panic!("unexpected row {other}"),
                }
            }
        }
        assert!(encode_screen(99, &input, None).is_empty());
        assert!(encode_screen(900, &input, None).is_empty());
    }

    #[test]
    fn enhancements_are_split_over_packets() {
        // Many accented characters need more than one X/26 packet.
        let text = "éééééé éééééé éééééé éééééé";
        let input = screen(vec![
            line(18, &[(text, Colour::White)]),
            line(20, &[(text, Colour::White)]),
            line(22, &[(text, Colour::White)]),
        ]);
        let packets = encode_screen(888, &input, Some("nld"));
        let x26 = packets.iter().filter(|p| row_of(p) == 26).count();
        assert!(x26 >= 2, "got {x26}");
        let mut d = TeletextDecoder::new(&[888]);
        let out = decode(&mut d, 1000, 888, &input, "nld");
        assert_eq!(out[0].update.screen.lines.len(), 3);
        assert!(out[0].update.screen.lines.iter().all(|l| l.text() == text));
    }

    #[test]
    fn never_panics_on_extreme_input() {
        let long = "lorem ipsum é😀 dolor ".repeat(50);
        assert!(long.chars().count() >= 1000);
        let one_word = "ß".repeat(1000);
        let mut lines: Vec<Line> = (0..50)
            .map(|i| line(i % 24, &[(long.as_str(), Colour::Magenta)]))
            .collect();
        lines.push(line(3, &[(one_word.as_str(), Colour::Red)]));
        lines.push(line(4, &[("", Colour::White), ("   ", Colour::Blue)]));
        lines.push(line(5, &[("a\u{301}\u{0}\t…–€", Colour::Black)]));
        let input = screen(lines);
        for language in [None, Some("pol"), Some("xx"), Some("")] {
            let packets = encode_screen(888, &input, language);
            assert!(packets.len() <= 1 + 22 + 16 + 1);
            let pes = encode::pes(1, &packets);
            assert_eq!(pes.len() % 184, 0);
            let mut d = TeletextDecoder::new(&[888]);
            let mut out = Vec::new();
            d.push_pes(Some(1), &pes[9 + 0x24..], &mut out);
            assert_eq!(out.len(), 1);
            assert!(out[0].update.screen.lines.len() <= 22);
        }
        // A row without any text, and a screen of whitespace only.
        let blank = screen(vec![line(2, &[("  \t ", Colour::White)])]);
        assert_eq!(encode_screen(888, &blank, None).len(), 1);
    }

    #[test]
    fn pes_padding_is_well_formed_for_every_length() {
        for n in 0..12 {
            let packets: Vec<Packet> = (0..n).map(|i| encode::row(8, 1 + i, b"x")).collect();
            let pes = encode::pes(5, &packets);
            assert_eq!(pes.len() % 184, 0, "{n}");
            // Walk the data units: they must tile the payload exactly.
            let mut rest = &pes[9 + 0x24 + 1..];
            while let [_, len, tail @ ..] = rest {
                let len = usize::from(*len);
                assert!(tail.len() >= len, "{n}: unit longer than the PES");
                rest = &tail[len..];
            }
            assert!(rest.is_empty(), "{n}");
        }
    }
}
