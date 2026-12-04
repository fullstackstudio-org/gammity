//! CEA-608 closed captions carried as ATSC A/53 `cc_data` in video.
//!
//! - [`extract`] finds the `cc_data` triplets of an access unit: in H.264 and HEVC SEI
//!   messages (`user_data_registered_itu_t_t35`, provider ATSC, `GA94`), and in MPEG-2
//!   video user data (`GA94`). Emulation prevention bytes are removed first.
//! - [`ChannelProbe`] tells which caption channels (CC1..CC4, and whether CEA-708 data is
//!   present) a stream carries, for detection.
//! - [`Cea608Decoder`] decodes one channel (CC1..CC4) into [`ScreenUpdate`]s: pop-on (the
//!   screen changes at end of caption), roll-up (at every carriage return) and paint-on
//!   (at the end of every frame that changed the screen). Control codes sent twice are
//!   handled once; characters with a parity error are dropped.
//!
//! The caller must feed the triplets of the frames in presentation order (decode order
//! differs when the video has B-frames) with the PTS of each frame.
//!
//! CEA-708 (DTVCC) data is recognised but not decoded.

use crate::subtitle::{Colour, LineBuilder, Screen, ScreenUpdate};

/// Rows of the caption grid.
const ROWS: usize = 15;
/// Columns of the caption grid.
const COLS: usize = 32;

/// The video codec the `cc_data` comes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CcCodec {
    /// H.264 (SEI, NAL type 6).
    H264,
    /// HEVC (prefix/suffix SEI, NAL types 39/40).
    Hevc,
    /// MPEG-2 video (user data, start code 0xB2).
    Mpeg2,
}

/// One `cc_data` construct: `cc_valid`, `cc_type` and the two bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CcTriplet {
    /// `cc_valid`.
    pub valid: bool,
    /// `cc_type`: 0 field 1 (CC1/CC2), 1 field 2 (CC3/CC4), 2/3 DTVCC (CEA-708).
    pub cc_type: u8,
    /// `cc_data_1`, `cc_data_2` (with parity).
    pub data: [u8; 2],
}

/// Parses ATSC user data starting at `GA94` and appends its `cc_data` triplets.
pub fn parse_atsc_user_data(data: &[u8], out: &mut Vec<CcTriplet>) {
    let Some(rest) = data.strip_prefix(b"GA94") else {
        return;
    };
    // user_data_type_code 0x03: cc_data.
    let [0x03, flags, _em, triplets @ ..] = rest else {
        return;
    };
    if flags & 0x40 == 0 {
        return; // process_cc_data_flag
    }
    let count = usize::from(flags & 0x1F);
    for t in triplets.as_chunks::<3>().0.iter().take(count) {
        out.push(CcTriplet {
            valid: t[0] & 0x04 != 0,
            cc_type: t[0] & 0x03,
            data: [t[1], t[2]],
        });
    }
}

/// Removes emulation prevention bytes (`00 00 03` becomes `00 00`).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Parses an SEI RBSP (after the NAL header) and appends the caption triplets.
fn parse_sei(rbsp: &[u8], out: &mut Vec<CcTriplet>) {
    let mut i = 0;
    while i < rbsp.len() {
        if rbsp[i] == 0x80 && i + 1 == rbsp.len() {
            break; // rbsp trailing bits
        }
        let mut read = || -> Option<usize> {
            let mut v = 0usize;
            loop {
                let b = *rbsp.get(i)?;
                i += 1;
                v += usize::from(b);
                if b != 0xFF {
                    return Some(v);
                }
            }
        };
        let (Some(kind), Some(size)) = (read(), read()) else {
            return;
        };
        let Some(payload) = rbsp.get(i..i + size) else {
            return;
        };
        i += size;
        if kind != 4 {
            continue;
        }
        // user_data_registered_itu_t_t35: country code (0xB5 = USA), provider 0x0031.
        let p = match payload {
            [0xB5, 0x00, 0x31, rest @ ..] => rest,
            _ => continue,
        };
        parse_atsc_user_data(p, out);
    }
}

/// Appends the position after every `00 00 01` start code in `es`, in order.
///
/// Looks for the `01` byte eight bytes at a time and checks the two bytes before it only
/// where a word holds one (compressed video has about one `01` byte in 256). Start codes
/// cannot overlap, so this finds exactly the ones a byte-by-byte scan finds.
fn start_codes(es: &[u8], starts: &mut Vec<usize>) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let check = |j: usize, starts: &mut Vec<usize>| {
        if es[j] == 1 && es[j - 1] == 0 && es[j - 2] == 0 {
            starts.push(j + 1);
        }
    };
    // `j` is the position of the `01` byte.
    let mut j = 2;
    while let Some(word) = es.get(j..j + 8) {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(word);
        let x = u64::from_le_bytes(bytes) ^ ONES;
        // Nonzero when some byte of `x` is zero, i.e. some byte of the word is 01 (may flag
        // more bytes than that; every candidate is checked).
        if x.wrapping_sub(ONES) & !x & HIGHS != 0 {
            for k in j..j + 8 {
                check(k, starts);
            }
        }
        j += 8;
    }
    while j < es.len() {
        check(j, starts);
        j += 1;
    }
}

/// Finds the caption triplets in (the start of) an access unit in Annex B form and
/// appends them to `out`.
pub fn extract(codec: CcCodec, es: &[u8], out: &mut Vec<CcTriplet>) {
    let mut starts = Vec::new();
    start_codes(es, &mut starts);
    for (n, &s) in starts.iter().enumerate() {
        let end = starts
            .get(n + 1)
            .map_or(es.len(), |&next| next.saturating_sub(3));
        let Some(unit) = es.get(s..end.max(s)) else {
            continue;
        };
        let Some(&first) = unit.first() else { continue };
        match codec {
            CcCodec::H264 if first & 0x1F == 6 => parse_sei(&unescape(&unit[1..]), out),
            CcCodec::Hevc if matches!(first >> 1 & 0x3F, 39 | 40) && unit.len() > 2 => {
                parse_sei(&unescape(&unit[2..]), out);
            }
            CcCodec::Mpeg2 if first == 0xB2 => parse_atsc_user_data(&unit[1..], out),
            _ => {}
        }
    }
}

/// Which caption services a stream carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelProbe {
    /// The current data channel per field (0 or 1), from the last control code.
    current: [Option<u8>; 2],
    /// Bit 0..=3: CC1..CC4 carried text or control codes; bit 4: DTVCC data.
    seen: u8,
}

/// Bit of [`ChannelProbe::seen`] for CEA-708 data.
pub const PROBE_DTVCC: u8 = 0x10;

impl ChannelProbe {
    /// Looks at one triplet.
    pub fn push(&mut self, t: &CcTriplet) {
        if !t.valid {
            return;
        }
        if t.cc_type >= 2 {
            if t.data != [0, 0] {
                self.seen |= PROBE_DTVCC;
            }
            return;
        }
        let field = usize::from(t.cc_type);
        let (Some(b1), Some(_)) = (strip(t.data[0]), strip(t.data[1])) else {
            return;
        };
        if (0x10..=0x1F).contains(&b1) {
            let ch = b1 >> 3 & 1;
            self.current[field] = Some(ch);
            self.seen |= 1 << (field as u8 * 2 + ch);
        } else if b1 >= 0x20
            && let Some(ch) = self.current[field]
        {
            self.seen |= 1 << (field as u8 * 2 + ch);
        }
    }

    /// Bit 0..=3: CC1..CC4 seen; [`PROBE_DTVCC`]: CEA-708 data seen.
    #[must_use]
    pub fn seen(&self) -> u8 {
        self.seen
    }

    /// Forgets what was seen (keeps the current channels).
    pub fn clear(&mut self) {
        self.seen = 0;
    }
}

/// The 7-bit value of an odd-parity byte (`None` on a parity error).
fn strip(b: u8) -> Option<u8> {
    (b.count_ones() % 2 == 1).then_some(b & 0x7F)
}

/// Basic character set (0x20..=0x7F), where it differs from ASCII.
fn basic_char(b: u8) -> char {
    match b {
        0x2A => 'á',
        0x5C => 'é',
        0x5E => 'í',
        0x5F => 'ó',
        0x60 => 'ú',
        0x7B => 'ç',
        0x7C => '÷',
        0x7D => 'Ñ',
        0x7E => 'ñ',
        0x7F => '█',
        _ => char::from(b),
    }
}

const SPECIAL: [char; 16] = [
    '®', '°', '½', '¿', '™', '¢', '£', '♪', 'à', ' ', 'è', 'â', 'ê', 'î', 'ô', 'û',
];
const EXTENDED_1: [char; 32] = [
    'Á', 'É', 'Ó', 'Ú', 'Ü', 'ü', '‘', '¡', '*', '\'', '—', '©', '℠', '•', '“', '”', //
    'À', 'Â', 'Ç', 'È', 'Ê', 'Ë', 'ë', 'Î', 'Ï', 'ï', 'Ô', 'Ù', 'ù', 'Û', '«', '»',
];
const EXTENDED_2: [char; 32] = [
    'Ã', 'ã', 'Í', 'Ì', 'ì', 'Ò', 'ò', 'Õ', 'õ', '{', '}', '\\', '^', '_', '|', '~', //
    'Ä', 'ä', 'Ö', 'ö', 'ß', '¥', '¤', '│', 'Å', 'å', 'Ø', 'ø', '┌', '┐', '└', '┘',
];
const PAC_COLOURS: [Colour; 7] = [
    Colour::White,
    Colour::Green,
    Colour::Blue,
    Colour::Cyan,
    Colour::Red,
    Colour::Yellow,
    Colour::Magenta,
];

/// Row (0-based) of a preamble address code.
fn pac_row(b1: u8, b2: u8) -> Option<usize> {
    let high = b2 & 0x20 != 0;
    let row = match (b1 & 0x07, high) {
        (1, false) => 1,
        (1, true) => 2,
        (2, false) => 3,
        (2, true) => 4,
        (5, false) => 5,
        (5, true) => 6,
        (6, false) => 7,
        (6, true) => 8,
        (7, false) => 9,
        (7, true) => 10,
        (0, false) => 11,
        (3, false) => 12,
        (3, true) => 13,
        (4, false) => 14,
        (4, true) => 15,
        _ => return None,
    };
    Some(row - 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    colour: Colour,
    italic: bool,
}

type Memory = [[Option<Cell>; COLS]; ROWS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    PopOn,
    RollUp(usize),
    PaintOn,
}

/// Decodes one CEA-608 channel; see the module documentation.
#[derive(Debug)]
pub struct Cea608Decoder {
    /// 0 for CC1/CC2, 1 for CC3/CC4.
    field: u8,
    /// 0 for CC1/CC3, 1 for CC2/CC4.
    channel: u8,
    /// The data channel of the field, from the last control code.
    current: Option<u8>,
    mode: Option<Mode>,
    displayed: Memory,
    hidden: Memory,
    row: usize,
    col: usize,
    colour: Colour,
    italic: bool,
    /// The last control code pair, to drop its repetition.
    last_control: Option<[u8; 2]>,
    /// The displayed memory changed in paint-on mode since the last report.
    dirty: bool,
}

impl Cea608Decoder {
    /// A decoder for `cc` 1..=4 (CC1..CC4).
    #[must_use]
    pub fn new(cc: u8) -> Self {
        let n = cc.clamp(1, 4) - 1;
        Self {
            field: n >> 1,
            channel: n & 1,
            current: None,
            mode: None,
            displayed: [[None; COLS]; ROWS],
            hidden: [[None; COLS]; ROWS],
            row: ROWS - 1,
            col: 0,
            colour: Colour::White,
            italic: false,
            last_control: None,
            dirty: false,
        }
    }

    /// Forgets all state (after a discontinuity).
    pub fn reset(&mut self) {
        let cc = self.field * 2 + self.channel + 1;
        *self = Self::new(cc);
    }

    /// Feeds one triplet of a frame with PTS `pts`.
    pub fn push(&mut self, t: &CcTriplet, pts: u64, out: &mut Vec<ScreenUpdate>) {
        if !t.valid || t.cc_type != self.field {
            return;
        }
        let (Some(b1), Some(b2)) = (strip(t.data[0]), strip(t.data[1])) else {
            self.last_control = None;
            return;
        };
        if b1 == 0 && b2 == 0 {
            return; // padding
        }
        if (0x10..=0x1F).contains(&b1) {
            if self.last_control == Some([b1, b2]) {
                self.last_control = None;
                return; // the repeated control code
            }
            self.last_control = Some([b1, b2]);
            let ch = b1 >> 3 & 1;
            self.current = Some(ch);
            if ch == self.channel {
                self.control(b1 & !0x08, b2, pts, out);
            }
            return;
        }
        self.last_control = None;
        if self.current != Some(self.channel) || b1 < 0x20 {
            return;
        }
        self.put(basic_char(b1));
        if b2 >= 0x20 {
            self.put(basic_char(b2));
        }
    }

    /// Ends a frame: in paint-on mode a changed screen is reported now.
    pub fn end_frame(&mut self, pts: u64, out: &mut Vec<ScreenUpdate>) {
        if self.dirty {
            self.dirty = false;
            self.emit(pts, out);
        }
    }

    fn emit(&self, pts: u64, out: &mut Vec<ScreenUpdate>) {
        out.push(ScreenUpdate {
            pts,
            screen: screen(&self.displayed),
        });
    }

    /// The memory characters go to in the current mode.
    fn target(&mut self) -> &mut Memory {
        match self.mode {
            Some(Mode::PopOn) | None => &mut self.hidden,
            _ => &mut self.displayed,
        }
    }

    fn put(&mut self, ch: char) {
        if self.mode.is_none() {
            return;
        }
        let (row, col) = (self.row, self.col.min(COLS - 1));
        let cell = Cell {
            ch,
            colour: self.colour,
            italic: self.italic,
        };
        self.target()[row][col] = Some(cell);
        self.col = (col + 1).min(COLS - 1);
        if self.mode == Some(Mode::PaintOn) {
            self.dirty = true;
        }
    }

    fn control(&mut self, b1: u8, b2: u8, pts: u64, out: &mut Vec<ScreenUpdate>) {
        match (b1, b2) {
            // Miscellaneous control codes (0x14 field 1, 0x15 field 2).
            (0x14 | 0x15, 0x20..=0x2F) => self.misc(b2, pts, out),
            // Tab offsets.
            (0x17, 0x21..=0x23) => self.col = (self.col + usize::from(b2 - 0x20)).min(COLS - 1),
            // Mid-row codes: style, shown as a space.
            (0x11, 0x20..=0x2F) => {
                let c = usize::from((b2 - 0x20) >> 1);
                if c == 7 {
                    self.italic = true;
                } else {
                    self.colour = PAC_COLOURS[c];
                    self.italic = false;
                }
                self.put(' ');
            }
            // Special characters.
            (0x11, 0x30..=0x3F) => self.put(SPECIAL[usize::from(b2 - 0x30)]),
            // Extended characters replace the standard character sent before them.
            (0x12 | 0x13, 0x20..=0x3F) => {
                let set = if b1 == 0x12 { &EXTENDED_1 } else { &EXTENDED_2 };
                self.backspace();
                self.put(set[usize::from(b2 - 0x20)]);
            }
            // Preamble address codes.
            (0x10..=0x17, 0x40..=0x7F) => {
                let Some(row) = pac_row(b1, b2) else { return };
                if let Some(Mode::RollUp(n)) = self.mode
                    && row != self.row
                {
                    // Move the roll-up window to the new base row.
                    let mem = std::mem::replace(&mut self.displayed, [[None; COLS]; ROWS]);
                    for i in 0..n {
                        if let (Some(from), Some(to)) =
                            (self.row.checked_sub(i), row.checked_sub(i))
                        {
                            self.displayed[to] = mem[from];
                        }
                    }
                }
                self.row = row;
                let attr = b2 & 0x1E;
                if attr >= 0x10 {
                    self.col = usize::from((attr - 0x10) >> 1) * 4;
                    self.colour = Colour::White;
                    self.italic = false;
                } else {
                    self.col = 0;
                    let c = usize::from(attr >> 1);
                    self.italic = c == 7;
                    self.colour = if c == 7 {
                        Colour::White
                    } else {
                        PAC_COLOURS[c]
                    };
                }
            }
            _ => {}
        }
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        }
        let (row, col) = (self.row, self.col);
        self.target()[row][col] = None;
    }

    fn misc(&mut self, b2: u8, pts: u64, out: &mut Vec<ScreenUpdate>) {
        match b2 {
            0x20 => self.mode = Some(Mode::PopOn),
            0x25..=0x27 => {
                let n = usize::from(b2 - 0x23);
                if !matches!(self.mode, Some(Mode::RollUp(_))) {
                    let had_text = self.displayed.iter().flatten().any(Option::is_some);
                    self.displayed = [[None; COLS]; ROWS];
                    self.hidden = [[None; COLS]; ROWS];
                    self.row = ROWS - 1;
                    self.col = 0;
                    if had_text {
                        self.emit(pts, out);
                    }
                }
                self.mode = Some(Mode::RollUp(n));
            }
            0x29 => self.mode = Some(Mode::PaintOn),
            0x21 => {
                self.backspace();
                if self.mode == Some(Mode::PaintOn) {
                    self.dirty = true;
                }
            }
            0x24 => {
                let (row, col) = (self.row, self.col);
                for c in &mut self.target()[row][col..] {
                    *c = None;
                }
            }
            0x2C => {
                self.displayed = [[None; COLS]; ROWS];
                self.dirty = false;
                self.emit(pts, out);
            }
            0x2D => {
                if let Some(Mode::RollUp(n)) = self.mode {
                    // The line is complete: what is on screen now is reported, then the
                    // window scrolls up for the next line.
                    self.emit(pts, out);
                    let top = (self.row + 1).saturating_sub(n);
                    for r in top..self.row {
                        self.displayed[r] = self.displayed[r + 1];
                    }
                    if top > 0 {
                        self.displayed[top - 1] = [None; COLS];
                    }
                    self.displayed[self.row] = [None; COLS];
                    self.col = 0;
                } else {
                    self.row = (self.row + 1).min(ROWS - 1);
                    self.col = 0;
                }
            }
            0x2E => self.hidden = [[None; COLS]; ROWS],
            0x2F => {
                std::mem::swap(&mut self.displayed, &mut self.hidden);
                self.mode = Some(Mode::PopOn);
                self.dirty = false;
                self.emit(pts, out);
            }
            _ => {}
        }
    }
}

fn screen(mem: &Memory) -> Screen {
    let mut lines = Vec::new();
    for (r, row) in mem.iter().enumerate() {
        let mut b = LineBuilder::default();
        for cell in row {
            match cell {
                Some(c) => b.push(Some(c.ch), c.colour, c.italic),
                None => b.push(None, Colour::White, false),
            }
        }
        if let Some(l) = b.finish(u8::try_from(r).unwrap_or(0)) {
            lines.push(l);
        }
    }
    Screen {
        lines,
        rows: ROWS as u8,
    }
}

/// Builders for caption data, for tests and fixtures.
pub mod encode {
    use super::CcTriplet;

    /// Adds odd parity.
    #[must_use]
    pub fn parity(b: u8) -> u8 {
        let b = b & 0x7F;
        if b.count_ones().is_multiple_of(2) {
            b | 0x80
        } else {
            b
        }
    }

    /// A field-1 triplet with these two bytes (parity added).
    #[must_use]
    pub fn field1(b1: u8, b2: u8) -> CcTriplet {
        CcTriplet {
            valid: true,
            cc_type: 0,
            data: [parity(b1), parity(b2)],
        }
    }

    /// The pairs that show `text` as a pop-on caption on the bottom rows of CC1: load
    /// (RCL), erase hidden memory, a PAC per line, the characters, end of caption. Control
    /// codes are sent twice, as encoders do.
    #[must_use]
    pub fn pop_on(lines: &[&str]) -> Vec<[u8; 2]> {
        let mut v = vec![[0x14, 0x20], [0x14, 0x20], [0x14, 0x2E], [0x14, 0x2E]];
        let first = 15 - lines.len();
        for (i, line) in lines.iter().enumerate() {
            let pac = pac(first + i);
            v.push(pac);
            v.push(pac);
            for pair in line.as_bytes().chunks(2) {
                v.push([pair[0], pair.get(1).copied().unwrap_or(0)]);
            }
        }
        v.push([0x14, 0x2F]);
        v.push([0x14, 0x2F]);
        v
    }

    /// The PAC for row `row` (0-based), white, column 0.
    #[must_use]
    pub fn pac(row: usize) -> [u8; 2] {
        const TABLE: [(u8, u8); 15] = [
            (0x11, 0x40),
            (0x11, 0x60),
            (0x12, 0x40),
            (0x12, 0x60),
            (0x15, 0x40),
            (0x15, 0x60),
            (0x16, 0x40),
            (0x16, 0x60),
            (0x17, 0x40),
            (0x17, 0x60),
            (0x10, 0x40),
            (0x13, 0x40),
            (0x13, 0x60),
            (0x14, 0x40),
            (0x14, 0x60),
        ];
        let (a, b) = TABLE[row.min(14)];
        [a, b]
    }

    /// An H.264 SEI NAL unit (with start code) carrying these field-1 pairs as A/53
    /// `cc_data`, emulation prevention applied.
    #[must_use]
    pub fn h264_sei(pairs: &[[u8; 2]]) -> Vec<u8> {
        let mut user = vec![0xB5, 0x00, 0x31];
        user.extend_from_slice(b"GA94");
        user.push(0x03);
        user.push(0x40 | u8::try_from(pairs.len().min(31)).unwrap_or(31));
        user.push(0xFF);
        for p in pairs.iter().take(31) {
            user.extend_from_slice(&[0xFC, parity(p[0]), parity(p[1])]);
        }
        user.push(0xFF);
        let mut rbsp = vec![4u8];
        let mut size = user.len();
        while size >= 255 {
            rbsp.push(0xFF);
            size -= 255;
        }
        rbsp.push(u8::try_from(size).unwrap_or(0));
        rbsp.extend_from_slice(&user);
        rbsp.push(0x80);
        let mut nal = vec![0, 0, 0, 1, 0x06];
        let mut zeros = 0;
        for b in rbsp {
            if zeros >= 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            nal.push(b);
        }
        nal
    }
}

#[cfg(test)]
mod tests {
    use super::encode::{field1, h264_sei, pac, pop_on};
    use super::*;

    /// The byte-by-byte scan `start_codes` replaced.
    fn start_codes_naive(es: &[u8]) -> Vec<usize> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= es.len() {
            if es[i] == 0 && es[i + 1] == 0 && es[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        starts
    }

    proptest::proptest! {
        #[test]
        fn start_codes_match_the_byte_by_byte_scan(
            es in proptest::collection::vec(proptest::sample::select(vec![0u8, 0, 0, 1, 1, 2, 3, 0xB2, 0xFF]), 0..300)
        ) {
            let mut fast = Vec::new();
            start_codes(&es, &mut fast);
            proptest::prop_assert_eq!(fast, start_codes_naive(&es));
        }
    }

    #[test]
    fn start_codes_edge_cases() {
        for es in [
            &[][..],
            &[0, 0],
            &[0, 0, 1],
            &[0, 0, 0, 1],
            &[0, 0, 1, 0, 0, 1],
            &[1, 0, 0, 1, 0],
            &[0, 0, 0, 0, 0, 1, 0x06, 0, 0, 1],
            &[5, 5, 0, 0, 1, 9, 0, 0, 2, 0, 0, 1],
        ] {
            let mut fast = Vec::new();
            start_codes(es, &mut fast);
            assert_eq!(fast, start_codes_naive(es), "{es:?}");
        }
    }

    fn run(dec: &mut Cea608Decoder, frames: &[(u64, Vec<[u8; 2]>)]) -> Vec<ScreenUpdate> {
        let mut out = Vec::new();
        for (pts, pairs) in frames {
            for p in pairs {
                dec.push(&field1(p[0], p[1]), *pts, &mut out);
            }
            dec.end_frame(*pts, &mut out);
        }
        out
    }

    #[test]
    fn sei_roundtrip() {
        let pairs = pop_on(&["Hi"]);
        let mut es = vec![0, 0, 0, 1, 0x09, 0xF0];
        es.extend(h264_sei(&pairs));
        es.extend([0, 0, 0, 1, 0x65, 0x88, 0x84]);
        let mut out = Vec::new();
        extract(CcCodec::H264, &es, &mut out);
        assert_eq!(out.len(), pairs.len());
        assert!(out.iter().all(|t| t.valid && t.cc_type == 0));
        assert_eq!(out[0].data, [encode::parity(0x14), encode::parity(0x20)]);
        let mut probe = ChannelProbe::default();
        for t in &out {
            probe.push(t);
        }
        assert_eq!(probe.seen(), 0b0001, "CC1 only");
    }

    #[test]
    fn pop_on_shows_at_end_of_caption() {
        let mut d = Cea608Decoder::new(1);
        let pairs = pop_on(&["Hello,", "world!"]);
        // One pair per frame, 3003 ticks apart.
        let frames: Vec<(u64, Vec<[u8; 2]>)> = pairs
            .iter()
            .enumerate()
            .map(|(i, p)| (1000 + i as u64 * 3003, vec![*p]))
            .collect();
        let out = run(&mut d, &frames);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].screen.text(), "Hello,\nworld!");
        assert_eq!(out[0].screen.lines[0].row, 13);
        // The EOC is the second-to-last pair (its repetition is ignored).
        assert_eq!(out[0].pts, 1000 + (pairs.len() as u64 - 2) * 3003);
        // Erase displayed memory clears it.
        let out = run(&mut d, &[(90_000, vec![[0x14, 0x2C], [0x14, 0x2C]])]);
        assert_eq!(out.len(), 1);
        assert!(out[0].screen.is_empty());
    }

    #[test]
    fn roll_up_scrolls_on_carriage_return() {
        let mut d = Cea608Decoder::new(1);
        let out = run(
            &mut d,
            &[
                (100, vec![[0x14, 0x25], [0x14, 0x25], pac(14), pac(14)]),
                (200, vec![*b"On"]),
                (300, vec![[b'e', 0]]),
                (400, vec![[0x14, 0x2D], [0x14, 0x2D]]),
                (500, vec![*b"Tw", [b'o', 0]]),
                (600, vec![[0x14, 0x2D]]),
                (700, vec![[b'X', 0], [0x14, 0x2D]]),
            ],
        );
        let texts: Vec<String> = out.iter().map(|u| u.screen.text()).collect();
        assert_eq!(texts, ["One", "One\nTwo", "Two\nX"]);
        assert_eq!(out[0].pts, 400);
        assert_eq!(out[2].screen.lines[1].row, 14);
    }

    #[test]
    fn paint_on_reports_per_frame_and_special_characters() {
        let mut d = Cea608Decoder::new(1);
        let out = run(
            &mut d,
            &[
                (10, vec![[0x14, 0x29], [0x14, 0x29], pac(14), [b'a', 0x2A]]),
                (20, vec![[0x11, 0x37], [b'e', 0], [0x12, 0x25]]),
            ],
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].screen.text(), "aá");
        // ♪, then 'e' replaced by the extended 'ü'.
        assert_eq!(out[1].screen.text(), "aá♪ü");
    }

    #[test]
    fn other_channel_is_ignored() {
        let mut d = Cea608Decoder::new(1);
        // CC2 uses 0x1C for its miscellaneous codes.
        let pairs: Vec<[u8; 2]> = pop_on(&["x"])
            .into_iter()
            .map(|[a, b]| {
                if (0x10..=0x17).contains(&a) {
                    [a | 0x08, b]
                } else {
                    [a, b]
                }
            })
            .collect();
        assert!(run(&mut d, &[(1, pairs.clone())]).is_empty());
        let mut d2 = Cea608Decoder::new(2);
        assert_eq!(run(&mut d2, &[(1, pairs)])[0].screen.text(), "x");
    }

    #[test]
    fn junk_does_not_panic() {
        let mut out = Vec::new();
        for n in 0..300usize {
            let es: Vec<u8> = (0..n).map(|i| (i * 31 % 7) as u8).collect();
            extract(CcCodec::H264, &es, &mut out);
            extract(CcCodec::Hevc, &es, &mut out);
            extract(CcCodec::Mpeg2, &es, &mut out);
        }
        let mut d = Cea608Decoder::new(1);
        let mut ups = Vec::new();
        for i in 0..5000u32 {
            let t = CcTriplet {
                valid: true,
                cc_type: 0,
                data: [(i * 13) as u8, (i * 7 + 3) as u8],
            };
            d.push(&t, u64::from(i), &mut ups);
            d.end_frame(u64::from(i), &mut ups);
        }
    }
}
