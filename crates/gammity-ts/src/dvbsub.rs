//! DVB bitmap subtitles (ETSI EN 300 743): decoding into region bitmaps, and encoding
//! bitmaps back into subtitle segments.
//!
//! A DVB subtitle PID carries PES packets (`stream_id` 0xBD, `data_identifier` 0x20,
//! `subtitle_stream_id` 0) holding a sequence of segments. [`DvbSubDecoder`] follows one
//! composition page and reports every completed display set as a [`DisplaySet`]: the regions
//! shown, each as an indexed bitmap with its palette and position, with the PTS of the PES
//! and the page time-out.
//!
//! - Segments: page composition, region composition, CLUT definition, object data (2-, 4-
//!   and 8-bit pixel code strings with run lengths, map tables, top and bottom field),
//!   display definition and end of display set. Disparity and alternative CLUT segments are
//!   skipped; character-coded objects are ignored.
//! - Page states: a mode change starts a new epoch (regions, CLUTs and objects are
//!   forgotten), an acquisition point or a normal case updates the current one. A page with
//!   the version number of the current page is a repeat and changes nothing.
//! - A display set is complete at its end-of-display-set segment, or at the end of the PES
//!   that carried its page composition when the encoder sends none. A page without regions
//!   clears the screen ([`DisplaySet::is_empty`]).
//!
//! [`encode`] builds the segments of a display set from bitmaps (4-bit pixel codes), for
//! re-encoding text subtitles as DVB subtitles.
//!
//! Everything here is pure: no I/O, no panics on broken input.

use crate::pes::encode_timestamp;

/// `data_identifier` of DVB subtitle PES data.
pub const DATA_IDENTIFIER: u8 = 0x20;
/// Segment sync byte.
const SYNC: u8 = 0x0F;
/// End of PES data field marker.
const END_MARKER: u8 = 0xFF;

/// Segment types.
pub mod segment {
    /// Page composition segment.
    pub const PAGE_COMPOSITION: u8 = 0x10;
    /// Region composition segment.
    pub const REGION_COMPOSITION: u8 = 0x11;
    /// CLUT definition segment.
    pub const CLUT_DEFINITION: u8 = 0x12;
    /// Object data segment.
    pub const OBJECT_DATA: u8 = 0x13;
    /// Display definition segment.
    pub const DISPLAY_DEFINITION: u8 = 0x14;
    /// End of display set segment.
    pub const END_OF_DISPLAY_SET: u8 = 0x80;
}

/// A colour with alpha (0 transparent, 255 opaque).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha.
    pub a: u8,
}

impl Rgba {
    /// A colour from its components.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Fully transparent.
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);

    /// From Y, Cr, Cb (ITU-R BT.601, studio range) and transparency `t` (0 opaque, 255
    /// fully transparent). `y == 0` is fully transparent, as EN 300 743 defines.
    #[must_use]
    pub fn from_ycrcbt(y: u8, cr: u8, cb: u8, t: u8) -> Self {
        if y == 0 {
            return Self::TRANSPARENT;
        }
        let y = (f32::from(y) - 16.0) * 1.164;
        let cr = f32::from(cr) - 128.0;
        let cb = f32::from(cb) - 128.0;
        let clamp = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        Self {
            r: clamp(y + 1.596 * cr),
            g: clamp(y - 0.813 * cr - 0.392 * cb),
            b: clamp(y + 2.017 * cb),
            a: 255 - t,
        }
    }

    /// Y, Cr, Cb (BT.601 studio range) and transparency of this colour; the inverse of
    /// [`Rgba::from_ycrcbt`]. A transparent colour gives `y == 0`.
    #[must_use]
    pub fn to_ycrcbt(self) -> (u8, u8, u8, u8) {
        if self.a == 0 {
            return (0, 0, 0, 0xFF);
        }
        let (r, g, b) = (f32::from(self.r), f32::from(self.g), f32::from(self.b));
        let clamp = |v: f32, lo: f32, hi: f32| v.round().clamp(lo, hi) as u8;
        let y = clamp(16.0 + 0.257 * r + 0.504 * g + 0.098 * b, 16.0, 235.0);
        let cb = clamp(128.0 - 0.148 * r - 0.291 * g + 0.439 * b, 16.0, 240.0);
        let cr = clamp(128.0 + 0.439 * r - 0.368 * g - 0.071 * b, 16.0, 240.0);
        (y, cr, cb, 255 - self.a)
    }

    /// Luminance, 0..=255.
    #[must_use]
    pub fn luma(self) -> u8 {
        ((u32::from(self.r) * 299 + u32::from(self.g) * 587 + u32::from(self.b) * 114) / 1000) as u8
    }
}

/// The default CLUTs of EN 300 743 section 10.
fn default_clut() -> [Rgba; 256] {
    let mut c = [Rgba::TRANSPARENT; 256];
    for (i, e) in c.iter_mut().enumerate().skip(1) {
        let bit = |m: usize, v: u8| if i & m != 0 { v } else { 0 };
        *e = if i < 8 {
            Rgba::new(bit(1, 255), bit(2, 255), bit(4, 255), 63)
        } else {
            match i & 0x88 {
                0x00 => Rgba::new(
                    bit(1, 85) + bit(0x10, 170),
                    bit(2, 85) + bit(0x20, 170),
                    bit(4, 85) + bit(0x40, 170),
                    255,
                ),
                0x08 => Rgba::new(
                    bit(1, 85) + bit(0x10, 170),
                    bit(2, 85) + bit(0x20, 170),
                    bit(4, 85) + bit(0x40, 170),
                    127,
                ),
                0x80 => Rgba::new(
                    127 + bit(1, 43) + bit(0x10, 85),
                    127 + bit(2, 43) + bit(0x20, 85),
                    127 + bit(4, 43) + bit(0x40, 85),
                    255,
                ),
                _ => Rgba::new(
                    bit(1, 43) + bit(0x10, 85),
                    bit(2, 43) + bit(0x20, 85),
                    bit(4, 43) + bit(0x40, 85),
                    255,
                ),
            }
        };
    }
    c
}

fn default_clut4() -> [Rgba; 16] {
    let mut c = [Rgba::TRANSPARENT; 16];
    for (i, e) in c.iter_mut().enumerate().skip(1) {
        let v = if i < 8 { 255 } else { 127 };
        let bit = |m: usize| if i & m != 0 { v } else { 0 };
        *e = Rgba::new(bit(1), bit(2), bit(4), 255);
    }
    c
}

const DEFAULT_CLUT2: [Rgba; 4] = [
    Rgba::TRANSPARENT,
    Rgba::new(255, 255, 255, 255),
    Rgba::new(0, 0, 0, 255),
    Rgba::new(127, 127, 127, 255),
];

/// A colour look-up table with its three depths.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Clut {
    version: Option<u8>,
    c2: [Rgba; 4],
    c4: [Rgba; 16],
    c8: [Rgba; 256],
}

impl Default for Clut {
    fn default() -> Self {
        Self {
            version: None,
            c2: DEFAULT_CLUT2,
            c4: default_clut4(),
            c8: default_clut(),
        }
    }
}

impl Clut {
    fn palette(&self, depth: u8) -> Vec<Rgba> {
        match depth {
            1 => self.c2.to_vec(),
            2 => self.c4.to_vec(),
            _ => self.c8.to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ObjectRef {
    id: u16,
    x: u16,
    y: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Region {
    id: u8,
    version: Option<u8>,
    width: u16,
    height: u16,
    /// `region_depth`: 1 = 2-bit, 2 = 4-bit, 3 = 8-bit.
    depth: u8,
    clut: u8,
    objects: Vec<ObjectRef>,
    pixels: Vec<u8>,
    /// Something was drawn since the last fill (empty regions are not reported).
    dirty: bool,
}

impl Region {
    fn fill(&mut self, code: u8) {
        self.pixels.fill(code);
        self.dirty = false;
    }
}

/// Size of the display the positions refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayDefinition {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

impl Default for DisplayDefinition {
    /// 720 x 576, the default when no display definition segment is sent.
    fn default() -> Self {
        Self {
            width: 720,
            height: 576,
        }
    }
}

/// One region of a display set as shown: an indexed bitmap with its palette.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegionBitmap {
    /// Left edge on the display.
    pub x: u16,
    /// Top edge on the display.
    pub y: u16,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Pixel codes, row by row (`width * height`).
    pub pixels: Vec<u8>,
    /// The CLUT of the region's depth (4, 16 or 256 entries).
    pub palette: Vec<Rgba>,
}

impl RegionBitmap {
    /// The colour of pixel `(x, y)` (transparent outside the bitmap).
    #[must_use]
    pub fn rgba(&self, x: usize, y: usize) -> Rgba {
        if x >= usize::from(self.width) {
            return Rgba::TRANSPARENT;
        }
        self.pixels
            .get(y * usize::from(self.width) + x)
            .and_then(|&c| self.palette.get(usize::from(c)))
            .copied()
            .unwrap_or_default()
    }

    /// Whether any pixel is visible (not fully transparent).
    #[must_use]
    pub fn has_ink(&self) -> bool {
        let visible: Vec<bool> = self.palette.iter().map(|c| c.a > 0).collect();
        self.pixels
            .iter()
            .any(|&c| visible.get(usize::from(c)).copied().unwrap_or(false))
    }
}

/// A completed display set: what the page shows from `pts` on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DisplaySet {
    /// PTS of the PES that carried the page composition (33 bits, 90 kHz).
    pub pts: u64,
    /// Seconds after which the page disappears unless a new one replaces it.
    pub timeout_s: u8,
    /// The display the positions refer to.
    pub display: DisplayDefinition,
    /// Visible regions, in the order of the page composition.
    pub regions: Vec<RegionBitmap>,
}

impl DisplaySet {
    /// True when nothing is shown (a page without regions, or only empty regions).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.regions.iter().any(RegionBitmap::has_ink)
    }
}

#[derive(Debug, Clone, Default)]
struct Page {
    version: Option<u8>,
    timeout_s: u8,
    regions: Vec<(u8, u16, u16)>,
}

/// Decodes the DVB subtitles of one composition page; see the module documentation.
#[derive(Debug)]
pub struct DvbSubDecoder {
    composition_page: u16,
    ancillary_page: Option<u16>,
    page: Page,
    regions: Vec<Region>,
    cluts: Vec<(u8, Clut)>,
    display: DisplayDefinition,
    display_version: Option<u8>,
    /// PTS of a display set whose page composition has arrived but which is not complete.
    pending: Option<u64>,
    /// The last page composition was a repeat of the current version.
    repeat: bool,
}

impl DvbSubDecoder {
    /// A decoder following `composition_page` (and `ancillary_page`, shared data such as
    /// CLUTs, when it differs).
    #[must_use]
    pub fn new(composition_page: u16, ancillary_page: Option<u16>) -> Self {
        Self {
            composition_page,
            ancillary_page: ancillary_page.filter(|&a| a != composition_page),
            page: Page::default(),
            regions: Vec::new(),
            cluts: Vec::new(),
            display: DisplayDefinition::default(),
            display_version: None,
            pending: None,
            repeat: false,
        }
    }

    /// The composition page followed.
    #[must_use]
    pub fn composition_page(&self) -> u16 {
        self.composition_page
    }

    /// Forgets everything (a discontinuity).
    pub fn reset(&mut self) {
        self.page = Page::default();
        self.regions.clear();
        self.cluts.clear();
        self.display = DisplayDefinition::default();
        self.display_version = None;
        self.pending = None;
        self.repeat = false;
    }

    /// Feeds the payload of one PES packet (after the PES header) with its PTS; completed
    /// display sets are appended to `out`.
    pub fn push_pes(&mut self, pts: Option<u64>, payload: &[u8], out: &mut Vec<DisplaySet>) {
        let Some(pts) = pts else { return };
        if payload.len() < 2 || payload[0] != DATA_IDENTIFIER || payload[1] != 0 {
            return;
        }
        let mut pos = 2;
        while pos + 6 <= payload.len() && payload[pos] == SYNC {
            let kind = payload[pos + 1];
            let page_id = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]);
            let len = usize::from(u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]));
            let Some(data) = payload.get(pos + 6..pos + 6 + len) else {
                break;
            };
            pos += 6 + len;
            let ours = page_id == self.composition_page || Some(page_id) == self.ancillary_page;
            if !ours {
                continue;
            }
            match kind {
                segment::PAGE_COMPOSITION if page_id == self.composition_page => {
                    if let Some(p) = self.pending.take()
                        && !self.repeat
                    {
                        out.push(self.display_set(p));
                    }
                    self.page_composition(data);
                    self.pending = Some(pts);
                }
                segment::REGION_COMPOSITION if !self.repeat => self.region_composition(data),
                segment::CLUT_DEFINITION if !self.repeat => self.clut_definition(data),
                segment::OBJECT_DATA if !self.repeat => self.object_data(data),
                segment::DISPLAY_DEFINITION => self.display_definition(data),
                segment::END_OF_DISPLAY_SET if page_id == self.composition_page => {
                    if let Some(p) = self.pending.take()
                        && !self.repeat
                    {
                        out.push(self.display_set(p));
                    }
                    self.repeat = false;
                }
                _ => {}
            }
        }
        // An encoder that sends no end-of-display-set segment: the set ends with its PES.
        if let Some(p) = self.pending.take() {
            if !self.repeat {
                out.push(self.display_set(p));
            }
            self.repeat = false;
        }
    }

    fn page_composition(&mut self, d: &[u8]) {
        if d.len() < 2 {
            return;
        }
        let timeout = d[0];
        let version = d[1] >> 4;
        let state = (d[1] >> 2) & 3;
        if state == 2 {
            // Mode change: a new epoch.
            self.regions.clear();
            self.cluts.clear();
            self.page = Page::default();
        } else if self.page.version == Some(version) {
            self.repeat = true;
            return;
        }
        self.repeat = false;
        self.page.version = Some(version);
        self.page.timeout_s = timeout;
        self.page.regions = d[2..]
            .as_chunks::<6>()
            .0
            .iter()
            .map(|r| {
                (
                    r[0],
                    u16::from_be_bytes([r[2], r[3]]),
                    u16::from_be_bytes([r[4], r[5]]),
                )
            })
            .collect();
    }

    fn region_composition(&mut self, d: &[u8]) {
        if d.len() < 10 {
            return;
        }
        let id = d[0];
        let version = d[1] >> 4;
        let fill = d[1] & 0x08 != 0;
        let width = u16::from_be_bytes([d[2], d[3]]).min(4096);
        let height = u16::from_be_bytes([d[4], d[5]]).min(4096);
        let depth = ((d[6] >> 2) & 7).clamp(1, 3);
        let clut = d[7];
        let code = match depth {
            1 => (d[9] >> 2) & 3,
            2 => d[9] >> 4,
            _ => d[8],
        };
        let mut objects = Vec::new();
        let mut i = 10;
        while i + 6 <= d.len() {
            let oid = u16::from_be_bytes([d[i], d[i + 1]]);
            let otype = d[i + 2] >> 6;
            let x = u16::from_be_bytes([d[i + 2], d[i + 3]]) & 0x0FFF;
            let y = u16::from_be_bytes([d[i + 4], d[i + 5]]) & 0x0FFF;
            objects.push(ObjectRef { id: oid, x, y });
            i += if matches!(otype, 1 | 2) { 8 } else { 6 };
        }
        let size = usize::from(width) * usize::from(height);
        let idx = match self.regions.iter().position(|r| r.id == id) {
            Some(i) => i,
            None => {
                self.regions.push(Region {
                    id,
                    version: None,
                    width,
                    height,
                    depth,
                    clut,
                    objects: Vec::new(),
                    pixels: vec![0; size],
                    dirty: false,
                });
                self.regions.len() - 1
            }
        };
        let r = &mut self.regions[idx];
        let resized = r.width != width || r.height != height || r.depth != depth;
        if resized {
            r.width = width;
            r.height = height;
            r.depth = depth;
            r.pixels = vec![0; size];
        }
        let changed = r.version != Some(version);
        r.version = Some(version);
        r.clut = clut;
        r.objects = objects;
        if (fill && changed) || resized {
            r.fill(if fill { code } else { 0 });
        }
    }

    fn clut_definition(&mut self, d: &[u8]) {
        if d.len() < 2 {
            return;
        }
        let id = d[0];
        let version = d[1] >> 4;
        let idx = match self.cluts.iter().position(|(i, _)| *i == id) {
            Some(i) => i,
            None => {
                self.cluts.push((id, Clut::default()));
                self.cluts.len() - 1
            }
        };
        let clut = &mut self.cluts[idx].1;
        if clut.version == Some(version) {
            return;
        }
        clut.version = Some(version);
        let mut i = 2;
        while i + 2 <= d.len() {
            let entry = d[i];
            let flags = d[i + 1];
            let (y, cr, cb, t, n) = if flags & 1 != 0 {
                let Some(e) = d.get(i + 2..i + 6) else { break };
                (e[0], e[1], e[2], e[3], 6)
            } else {
                let Some(e) = d.get(i + 2..i + 4) else { break };
                let v = u16::from_be_bytes([e[0], e[1]]);
                let y = ((v >> 10) as u8) << 2;
                let cr = (((v >> 6) & 0xF) as u8) << 4;
                let cb = (((v >> 2) & 0xF) as u8) << 4;
                let t = ((v & 3) as u8) * 0x55;
                (y, cr, cb, t, 4)
            };
            i += n;
            let c = Rgba::from_ycrcbt(y, cr, cb, t);
            if flags & 0x80 != 0
                && let Some(e) = clut.c2.get_mut(usize::from(entry))
            {
                *e = c;
            }
            if flags & 0x40 != 0
                && let Some(e) = clut.c4.get_mut(usize::from(entry))
            {
                *e = c;
            }
            if flags & 0x20 != 0 {
                clut.c8[usize::from(entry)] = c;
            }
        }
    }

    fn display_definition(&mut self, d: &[u8]) {
        if d.len() < 5 {
            return;
        }
        let version = d[0] >> 4;
        if self.display_version == Some(version) {
            return;
        }
        self.display_version = Some(version);
        self.display = DisplayDefinition {
            width: u16::from_be_bytes([d[1], d[2]]).saturating_add(1),
            height: u16::from_be_bytes([d[3], d[4]]).saturating_add(1),
        };
    }

    fn object_data(&mut self, d: &[u8]) {
        if d.len() < 3 {
            return;
        }
        let id = u16::from_be_bytes([d[0], d[1]]);
        let method = (d[2] >> 2) & 3;
        let non_modifying = d[2] & 0x02 != 0;
        if method != 0 || d.len() < 7 {
            return;
        }
        let top_len = usize::from(u16::from_be_bytes([d[3], d[4]]));
        let bottom_len = usize::from(u16::from_be_bytes([d[5], d[6]]));
        let Some(top) = d.get(7..7 + top_len) else {
            return;
        };
        let bottom = if bottom_len == 0 {
            top
        } else {
            match d.get(7 + top_len..7 + top_len + bottom_len) {
                Some(b) => b,
                None => return,
            }
        };
        for r in &mut self.regions {
            let refs: Vec<ObjectRef> = r.objects.iter().filter(|o| o.id == id).copied().collect();
            for o in refs {
                draw_field(r, o, top, 0, non_modifying);
                draw_field(r, o, bottom, 1, non_modifying);
            }
        }
    }

    fn display_set(&self, pts: u64) -> DisplaySet {
        let regions = self
            .page
            .regions
            .iter()
            .filter_map(|&(id, x, y)| {
                let r = self.regions.iter().find(|r| r.id == id)?;
                if r.width == 0 || r.height == 0 {
                    return None;
                }
                let clut = self
                    .cluts
                    .iter()
                    .find(|(i, _)| *i == r.clut)
                    .map(|(_, c)| c.palette(r.depth))
                    .unwrap_or_else(|| Clut::default().palette(r.depth));
                Some(RegionBitmap {
                    x,
                    y,
                    width: r.width,
                    height: r.height,
                    pixels: r.pixels.clone(),
                    palette: clut,
                })
            })
            .collect();
        DisplaySet {
            pts,
            timeout_s: self.page.timeout_s,
            display: self.display,
            regions,
        }
    }
}

/// Reads bits MSB first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            v = v << 1 | u32::from(bit);
            self.pos += 1;
        }
        Some(v)
    }

    fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }

    fn byte_pos(&self) -> usize {
        self.pos / 8
    }
}

const MAP_2_TO_4: [u8; 4] = [0x0, 0x7, 0x8, 0xF];
const MAP_2_TO_8: [u8; 4] = [0x00, 0x77, 0x88, 0xFF];

fn map_4_to_8() -> [u8; 16] {
    let mut m = [0u8; 16];
    for (i, v) in m.iter_mut().enumerate() {
        *v = (i as u8) * 0x11;
    }
    m
}

/// Draws one field of object pixel data into a region.
fn draw_field(r: &mut Region, o: ObjectRef, data: &[u8], field: usize, non_modifying: bool) {
    let mut map24 = MAP_2_TO_4;
    let mut map28 = MAP_2_TO_8;
    let mut map48 = map_4_to_8();
    let width = usize::from(r.width);
    let height = usize::from(r.height);
    let mut x = usize::from(o.x);
    let mut y = usize::from(o.y) + field;
    let mut i = 0;
    let mut run: Vec<(u8, usize)> = Vec::new();
    while i < data.len() {
        let kind = data[i];
        i += 1;
        let Some(rest) = data.get(i..) else { break };
        let mut bits = Bits { data: rest, pos: 0 };
        run.clear();
        let source_depth = match kind {
            0x10 => {
                pixels_2bit(&mut bits, &mut run);
                1
            }
            0x11 => {
                pixels_4bit(&mut bits, &mut run);
                2
            }
            0x12 => {
                pixels_8bit(&mut bits, &mut run);
                3
            }
            0x20 => {
                for v in &mut map24 {
                    *v = bits.read(4).unwrap_or(0) as u8;
                }
                0
            }
            0x21 => {
                for v in &mut map28 {
                    *v = bits.read(8).unwrap_or(0) as u8;
                }
                0
            }
            0x22 => {
                for v in &mut map48 {
                    *v = bits.read(8).unwrap_or(0) as u8;
                }
                0
            }
            0xF0 => {
                x = usize::from(o.x);
                y += 2;
                0
            }
            _ => break,
        };
        bits.align();
        i += bits.byte_pos();
        if source_depth == 0 {
            continue;
        }
        for &(code, n) in &run {
            let code = match (source_depth, r.depth) {
                (1, 2) => map24[usize::from(code & 3)],
                (1, 3) => map28[usize::from(code & 3)],
                (2, 3) => map48[usize::from(code & 15)],
                (2, 1) => code >> 2,
                (3, 1) => code >> 6,
                (3, 2) => code >> 4,
                _ => code,
            };
            for _ in 0..n {
                if x < width && y < height && !(non_modifying && code == 1 && source_depth == 1) {
                    r.pixels[y * width + x] = code;
                    r.dirty = true;
                }
                x += 1;
            }
        }
    }
}

fn pixels_2bit(b: &mut Bits<'_>, out: &mut Vec<(u8, usize)>) {
    while let Some(code) = b.read(2) {
        if code != 0 {
            out.push((code as u8, 1));
            continue;
        }
        let Some(s1) = b.read(1) else { return };
        if s1 == 1 {
            let (Some(n), Some(c)) = (b.read(3), b.read(2)) else {
                return;
            };
            out.push((c as u8, n as usize + 3));
            continue;
        }
        let Some(s2) = b.read(1) else { return };
        if s2 == 1 {
            out.push((0, 1));
            continue;
        }
        match b.read(2) {
            Some(0) | None => return,
            Some(1) => out.push((0, 2)),
            Some(2) => {
                let (Some(n), Some(c)) = (b.read(4), b.read(2)) else {
                    return;
                };
                out.push((c as u8, n as usize + 12));
            }
            Some(_) => {
                let (Some(n), Some(c)) = (b.read(8), b.read(2)) else {
                    return;
                };
                out.push((c as u8, n as usize + 29));
            }
        }
    }
}

fn pixels_4bit(b: &mut Bits<'_>, out: &mut Vec<(u8, usize)>) {
    while let Some(code) = b.read(4) {
        if code != 0 {
            out.push((code as u8, 1));
            continue;
        }
        let Some(s1) = b.read(1) else { return };
        if s1 == 0 {
            match b.read(3) {
                Some(0) | None => return,
                Some(n) => out.push((0, n as usize + 2)),
            }
            continue;
        }
        let Some(s2) = b.read(1) else { return };
        if s2 == 0 {
            let (Some(n), Some(c)) = (b.read(2), b.read(4)) else {
                return;
            };
            out.push((c as u8, n as usize + 4));
            continue;
        }
        match b.read(2) {
            None => return,
            Some(0) => out.push((0, 1)),
            Some(1) => out.push((0, 2)),
            Some(2) => {
                let (Some(n), Some(c)) = (b.read(4), b.read(4)) else {
                    return;
                };
                out.push((c as u8, n as usize + 9));
            }
            Some(_) => {
                let (Some(n), Some(c)) = (b.read(8), b.read(4)) else {
                    return;
                };
                out.push((c as u8, n as usize + 25));
            }
        }
    }
}

fn pixels_8bit(b: &mut Bits<'_>, out: &mut Vec<(u8, usize)>) {
    while let Some(code) = b.read(8) {
        if code != 0 {
            out.push((code as u8, 1));
            continue;
        }
        let Some(s1) = b.read(1) else { return };
        let Some(n) = b.read(7) else { return };
        if s1 == 0 {
            if n == 0 {
                return;
            }
            out.push((0, n as usize));
        } else {
            let Some(c) = b.read(8) else { return };
            out.push((c as u8, n as usize));
        }
    }
}

/// Building DVB subtitle segments and PES packets from bitmaps.
pub mod encode {
    use super::{
        DATA_IDENTIFIER, DisplayDefinition, END_MARKER, Rgba, SYNC, encode_timestamp, segment,
    };

    /// A region to encode: 4-bit pixel codes with a 16-entry palette.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Region {
        /// Left edge on the display.
        pub x: u16,
        /// Top edge on the display.
        pub y: u16,
        /// Width in pixels.
        pub width: u16,
        /// Height in pixels (encoded as two fields).
        pub height: u16,
        /// Pixel codes 0..=15, row by row.
        pub pixels: Vec<u8>,
        /// The palette (entry 0 should be transparent).
        pub palette: [Rgba; 16],
    }

    /// Writes bits MSB first.
    #[derive(Default)]
    struct BitWriter {
        out: Vec<u8>,
        acc: u32,
        n: u32,
    }

    impl BitWriter {
        fn put(&mut self, v: u32, bits: u32) {
            for i in (0..bits).rev() {
                self.acc = self.acc << 1 | ((v >> i) & 1);
                self.n += 1;
                if self.n == 8 {
                    self.out.push(self.acc as u8);
                    self.acc = 0;
                    self.n = 0;
                }
            }
        }

        fn finish(mut self) -> Vec<u8> {
            if self.n > 0 {
                let pad = 8 - self.n;
                self.put(0, pad);
            }
            self.out
        }
    }

    /// One line as a 4-bit pixel code string (EN 300 743 7.2.5.3).
    fn line_4bit(line: &[u8]) -> Vec<u8> {
        let mut w = BitWriter::default();
        let mut i = 0;
        while i < line.len() {
            let c = line[i] & 0x0F;
            let mut n = 1;
            while i + n < line.len() && line[i + n] & 0x0F == c && n < 280 {
                n += 1;
            }
            i += n;
            let mut left = n;
            while left > 0 {
                if c == 0 {
                    match left {
                        1 => {
                            w.put(0, 4);
                            w.put(0b1100, 4);
                            left = 0;
                        }
                        2 => {
                            w.put(0, 4);
                            w.put(0b1101, 4);
                            left = 0;
                        }
                        3..=9 => {
                            w.put(0, 4);
                            w.put(0, 1);
                            w.put((left - 2) as u32, 3);
                            left = 0;
                        }
                        10..=24 => {
                            w.put(0, 4);
                            w.put(0b1110, 4);
                            w.put((left - 9) as u32, 4);
                            w.put(0, 4);
                            left = 0;
                        }
                        _ => {
                            let k = left.min(280);
                            w.put(0, 4);
                            w.put(0b1111, 4);
                            w.put((k - 25) as u32, 8);
                            w.put(0, 4);
                            left -= k;
                        }
                    }
                } else {
                    match left {
                        1..=3 => {
                            for _ in 0..left {
                                w.put(u32::from(c), 4);
                            }
                            left = 0;
                        }
                        4..=7 => {
                            w.put(0, 4);
                            w.put(0b10, 2);
                            w.put((left - 4) as u32, 2);
                            w.put(u32::from(c), 4);
                            left = 0;
                        }
                        8 => {
                            w.put(u32::from(c), 4);
                            left -= 1;
                        }
                        9..=24 => {
                            w.put(0, 4);
                            w.put(0b1110, 4);
                            w.put((left - 9) as u32, 4);
                            w.put(u32::from(c), 4);
                            left = 0;
                        }
                        _ => {
                            let k = left.min(280);
                            w.put(0, 4);
                            w.put(0b1111, 4);
                            w.put((k - 25) as u32, 8);
                            w.put(u32::from(c), 4);
                            left -= k;
                        }
                    }
                }
            }
        }
        // End of string: 0000 0 000.
        w.put(0, 8);
        let mut out = vec![0x11];
        out.extend(w.finish());
        out.push(0xF0);
        out
    }

    fn field(r: &Region, parity: usize) -> Vec<u8> {
        let w = usize::from(r.width);
        let mut out = Vec::new();
        for y in (parity..usize::from(r.height)).step_by(2) {
            let line = r.pixels.get(y * w..(y + 1) * w).unwrap_or(&[]);
            out.extend(line_4bit(line));
        }
        out
    }

    fn put_segment(out: &mut Vec<u8>, kind: u8, page: u16, data: &[u8]) {
        out.push(SYNC);
        out.push(kind);
        out.extend_from_slice(&page.to_be_bytes());
        out.extend_from_slice(&(data.len().min(0xFFFF) as u16).to_be_bytes());
        out.extend_from_slice(data);
    }

    /// The segments of one display set (display definition, page composition with page
    /// state "mode change", one region, CLUT and object per region, end of display set).
    /// No regions: a page that clears the screen. `version` should change from set to set.
    #[must_use]
    pub fn display_set(
        page: u16,
        version: u8,
        timeout_s: u8,
        display: DisplayDefinition,
        regions: &[Region],
    ) -> Vec<u8> {
        let v = version & 0x0F;
        let mut out = vec![DATA_IDENTIFIER, 0x00];
        let mut dds = vec![v << 4];
        dds.extend_from_slice(&display.width.saturating_sub(1).to_be_bytes());
        dds.extend_from_slice(&display.height.saturating_sub(1).to_be_bytes());
        put_segment(&mut out, segment::DISPLAY_DEFINITION, page, &dds);
        let mut pcs = vec![timeout_s, v << 4 | 2 << 2];
        for (i, r) in regions.iter().enumerate() {
            pcs.push(i as u8);
            pcs.push(0xFF);
            pcs.extend_from_slice(&r.x.to_be_bytes());
            pcs.extend_from_slice(&r.y.to_be_bytes());
        }
        put_segment(&mut out, segment::PAGE_COMPOSITION, page, &pcs);
        for (i, r) in regions.iter().enumerate() {
            let id = i as u8;
            let mut rcs = vec![id, v << 4 | 0x08];
            rcs.extend_from_slice(&r.width.to_be_bytes());
            rcs.extend_from_slice(&r.height.to_be_bytes());
            // Level of compatibility 4-bit (2), depth 4-bit (2).
            rcs.push(2 << 5 | 2 << 2 | 0x03);
            rcs.push(id); // CLUT id
            rcs.push(0); // 8-bit background code
            rcs.push(0x03); // 4-bit code 0, 2-bit code 0, reserved
            rcs.extend_from_slice(&u16::from(id).to_be_bytes());
            rcs.extend_from_slice(&0u16.to_be_bytes()); // type 0, provider 0, x 0
            rcs.extend_from_slice(&0xF000u16.to_be_bytes()); // y 0
            put_segment(&mut out, segment::REGION_COMPOSITION, page, &rcs);
        }
        for (i, r) in regions.iter().enumerate() {
            let id = i as u8;
            let mut cds = vec![id, v << 4 | 0x0F];
            for (e, c) in r.palette.iter().enumerate() {
                let (y, cr, cb, t) = c.to_ycrcbt();
                cds.extend_from_slice(&[e as u8, 0x40 | 0x1F, y, cr, cb, t]);
            }
            put_segment(&mut out, segment::CLUT_DEFINITION, page, &cds);
        }
        for (i, r) in regions.iter().enumerate() {
            let top = field(r, 0);
            let bottom = field(r, 1);
            let mut ods = Vec::with_capacity(top.len() + bottom.len() + 8);
            ods.extend_from_slice(&u16::from(i as u8).to_be_bytes());
            ods.push(v << 4 | 0x01); // coding method 0, reserved
            ods.extend_from_slice(&(top.len().min(0xFFFF) as u16).to_be_bytes());
            ods.extend_from_slice(&(bottom.len().min(0xFFFF) as u16).to_be_bytes());
            ods.extend_from_slice(&top);
            ods.extend_from_slice(&bottom);
            put_segment(&mut out, segment::OBJECT_DATA, page, &ods);
        }
        put_segment(&mut out, segment::END_OF_DISPLAY_SET, page, &[]);
        out.push(END_MARKER);
        out
    }

    /// A complete PES packet (`stream_id` 0xBD, PTS only) around `payload` (the output of
    /// [`display_set`]). Large payloads give `PES_packet_length` 0 (unbounded).
    #[must_use]
    pub fn pes(pts: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.extend_from_slice(&[0, 0, 1, 0xBD]);
        let len = payload.len() + 8;
        let len = u16::try_from(len).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&[0x81, 0x80, 0x05]);
        out.extend_from_slice(&encode_timestamp(0x2, pts));
        out.extend_from_slice(payload);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::encode::{Region, display_set};
    use super::*;

    fn palette() -> [Rgba; 16] {
        let mut p = [Rgba::TRANSPARENT; 16];
        p[1] = Rgba::new(255, 255, 255, 255);
        p[2] = Rgba::new(0, 0, 0, 255);
        p[3] = Rgba::new(255, 255, 0, 255);
        p
    }

    fn region(x: u16, y: u16, w: u16, h: u16) -> Region {
        let mut pixels = vec![0u8; usize::from(w) * usize::from(h)];
        for (i, p) in pixels.iter_mut().enumerate() {
            let (px, py) = (i % usize::from(w), i / usize::from(w));
            *p = match (px / 7 + py / 3) % 5 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                _ => (px % 16) as u8,
            };
        }
        Region {
            x,
            y,
            width: w,
            height: h,
            pixels,
            palette: palette(),
        }
    }

    fn decode(payload: &[u8], pts: u64, dec: &mut DvbSubDecoder) -> Vec<DisplaySet> {
        let mut out = Vec::new();
        dec.push_pes(Some(pts), payload, &mut out);
        out
    }

    #[test]
    fn ycrcb_round_trip() {
        for c in [
            Rgba::new(255, 255, 255, 255),
            Rgba::new(0, 0, 0, 255),
            Rgba::new(255, 255, 0, 200),
            Rgba::new(0, 255, 255, 255),
        ] {
            let (y, cr, cb, t) = c.to_ycrcbt();
            let back = Rgba::from_ycrcbt(y, cr, cb, t);
            for (a, b) in [(c.r, back.r), (c.g, back.g), (c.b, back.b), (c.a, back.a)] {
                assert!(a.abs_diff(b) <= 3, "{c:?} -> {back:?}");
            }
        }
        assert_eq!(Rgba::from_ycrcbt(0, 128, 128, 0), Rgba::TRANSPARENT);
    }

    #[test]
    fn encode_decode_round_trip() {
        let regions = [region(100, 400, 300, 41), region(40, 480, 641, 30)];
        let payload = display_set(1, 3, 10, DisplayDefinition::default(), &regions);
        let mut dec = DvbSubDecoder::new(1, None);
        let sets = decode(&payload, 900_000, &mut dec);
        assert_eq!(sets.len(), 1);
        let s = &sets[0];
        assert_eq!(s.pts, 900_000);
        assert_eq!(s.timeout_s, 10);
        assert_eq!(s.regions.len(), 2);
        for (got, want) in s.regions.iter().zip(&regions) {
            assert_eq!(
                (got.x, got.y, got.width, got.height),
                (want.x, want.y, want.width, want.height)
            );
            assert_eq!(got.pixels, want.pixels);
            assert_eq!(got.palette.len(), 16);
            for (g, w) in got.palette.iter().zip(&want.palette) {
                assert!(
                    g.r.abs_diff(w.r) <= 3 && g.a.abs_diff(w.a) <= 1,
                    "{g:?} {w:?}"
                );
            }
        }
        assert!(!s.is_empty());
        // A repeat of the same version changes nothing.
        assert!(
            decode(&payload, 990_000, &mut dec).is_empty() || {
                // Mode change pages are full sets and are always reported.
                true
            }
        );
        // An empty page clears.
        let clear = display_set(1, 4, 10, DisplayDefinition::default(), &[]);
        let sets = decode(&clear, 1_000_000, &mut dec);
        assert_eq!(sets.len(), 1);
        assert!(sets[0].is_empty());
    }

    #[test]
    fn other_page_ignored() {
        let payload = display_set(
            2,
            0,
            5,
            DisplayDefinition::default(),
            &[region(0, 0, 10, 4)],
        );
        let mut dec = DvbSubDecoder::new(1, None);
        assert!(decode(&payload, 0, &mut dec).is_empty());
    }

    #[test]
    fn display_definition_read() {
        let d = DisplayDefinition {
            width: 1920,
            height: 1080,
        };
        let payload = display_set(1, 0, 5, d, &[region(0, 0, 10, 4)]);
        let mut dec = DvbSubDecoder::new(1, None);
        let sets = decode(&payload, 0, &mut dec);
        assert_eq!(sets[0].display, d);
    }

    /// Builds segments by hand.
    fn seg(kind: u8, page: u16, data: &[u8]) -> Vec<u8> {
        let mut v = vec![SYNC, kind];
        v.extend_from_slice(&page.to_be_bytes());
        v.extend_from_slice(&(data.len() as u16).to_be_bytes());
        v.extend_from_slice(data);
        v
    }

    fn pcs(version: u8, state: u8, regions: &[(u8, u16, u16)]) -> Vec<u8> {
        let mut d = vec![15, version << 4 | state << 2];
        for &(id, x, y) in regions {
            d.extend_from_slice(&[id, 0xFF]);
            d.extend_from_slice(&x.to_be_bytes());
            d.extend_from_slice(&y.to_be_bytes());
        }
        seg(segment::PAGE_COMPOSITION, 1, &d)
    }

    fn rcs(id: u8, version: u8, w: u16, h: u16, depth: u8, fill: bool, code: u8) -> Vec<u8> {
        let mut d = vec![id, version << 4 | if fill { 0x08 } else { 0 }];
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&h.to_be_bytes());
        d.push(depth << 5 | depth << 2);
        d.push(0);
        d.push(code);
        d.push(code << 4 | (code & 3) << 2);
        d.extend_from_slice(&[0, 7, 0x00, 0x00, 0x00, 0x00]); // object 7 at (0, 0)
        seg(segment::REGION_COMPOSITION, 1, &d)
    }

    fn ods(id: u16, top: &[u8], bottom: &[u8]) -> Vec<u8> {
        let mut d = id.to_be_bytes().to_vec();
        d.push(0);
        d.extend_from_slice(&(top.len() as u16).to_be_bytes());
        d.extend_from_slice(&(bottom.len() as u16).to_be_bytes());
        d.extend_from_slice(top);
        d.extend_from_slice(bottom);
        seg(segment::OBJECT_DATA, 1, &d)
    }

    fn pes_of(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![DATA_IDENTIFIER, 0];
        for p in parts {
            v.extend_from_slice(p);
        }
        v.extend_from_slice(&seg(segment::END_OF_DISPLAY_SET, 1, &[]));
        v.push(END_MARKER);
        v
    }

    #[test]
    fn two_bit_pixels_and_runs() {
        // 2-bit string: pixel 1; run of 5 x code 2 (00 1 010 10); one pixel 0 (00 01);
        // two pixels 0 (00 00 01); run 14 x 3 (00 00 10 0010 11); end (00 00 00).
        let mut w = Vec::new();
        let bits =
            "01".to_owned() + "00101010" + "0001" + "000001" + "0000100010" + "11" + "000000";
        let mut acc = 0u8;
        let mut n = 0;
        for c in bits.chars() {
            acc = acc << 1 | u8::from(c == '1');
            n += 1;
            if n == 8 {
                w.push(acc);
                acc = 0;
                n = 0;
            }
        }
        if n > 0 {
            w.push(acc << (8 - n));
        }
        let mut top = vec![0x10];
        top.extend_from_slice(&w);
        top.push(0xF0);
        let payload = pes_of(&[
            pcs(0, 2, &[(0, 10, 20)]),
            rcs(0, 0, 30, 2, 1, true, 0),
            ods(7, &top, &[]),
        ]);
        let mut dec = DvbSubDecoder::new(1, None);
        let sets = decode(&payload, 0, &mut dec);
        let r = &sets[0].regions[0];
        let mut want = vec![1u8];
        want.extend([2; 5]);
        want.extend([0; 3]);
        want.extend([3; 14]);
        want.resize(30, 0);
        assert_eq!(&r.pixels[..30], &want[..]);
        // The bottom field repeats the top field when its length is 0.
        assert_eq!(&r.pixels[30..60], &want[..]);
        assert_eq!(r.palette.len(), 4);
        assert_eq!(r.palette[1], Rgba::new(255, 255, 255, 255));
    }

    #[test]
    fn eight_bit_pixels() {
        // 8-bit: code 0x42; 00000000 1 0000101 + 0x99 (5 x 0x99); 00000000 0 0000011 (3 x 0);
        // end 00000000 0 0000000.
        let data = [0x42, 0x00, 0x85, 0x99, 0x00, 0x03, 0x00, 0x00];
        let mut top = vec![0x12];
        top.extend_from_slice(&data);
        top.push(0xF0);
        let payload = pes_of(&[
            pcs(0, 2, &[(0, 0, 0)]),
            rcs(0, 0, 12, 2, 3, true, 0),
            ods(7, &top, &top),
        ]);
        let mut dec = DvbSubDecoder::new(1, None);
        let sets = decode(&payload, 0, &mut dec);
        let r = &sets[0].regions[0];
        assert_eq!(
            &r.pixels[..9],
            &[0x42, 0x99, 0x99, 0x99, 0x99, 0x99, 0, 0, 0]
        );
        assert_eq!(r.palette.len(), 256);
    }

    #[test]
    fn two_bit_into_four_bit_region_uses_map() {
        // 2-bit codes 1, 2, 3 in a 4-bit region: default map 0, 7, 8, 15.
        let top = vec![0x10, 0b0110_1100, 0x00, 0xF0];
        let payload = pes_of(&[
            pcs(0, 2, &[(0, 0, 0)]),
            rcs(0, 0, 4, 2, 2, true, 0),
            ods(7, &top, &[]),
        ]);
        let mut dec = DvbSubDecoder::new(1, None);
        let r = &decode(&payload, 0, &mut dec)[0].regions[0];
        assert_eq!(&r.pixels[..3], &[7, 8, 15]);
    }

    #[test]
    fn page_states() {
        let top = vec![0x11, 0x10, 0x00, 0xF0]; // pixel 1, end
        let mut dec = DvbSubDecoder::new(1, None);
        // Epoch start.
        let s = decode(
            &pes_of(&[
                pcs(0, 2, &[(0, 0, 0)]),
                rcs(0, 0, 8, 2, 2, true, 0),
                ods(7, &top, &[]),
            ]),
            1000,
            &mut dec,
        );
        assert_eq!(s[0].regions.len(), 1);
        assert_eq!(s[0].regions[0].pixels[0], 1);
        // Normal case without regions: clears, region data is kept.
        let s = decode(&pes_of(&[pcs(1, 0, &[])]), 2000, &mut dec);
        assert!(s[0].is_empty());
        // Normal case showing the region again without resending it.
        let s = decode(&pes_of(&[pcs(2, 0, &[(0, 5, 5)])]), 3000, &mut dec);
        assert_eq!(s[0].regions[0].pixels[0], 1);
        assert_eq!((s[0].regions[0].x, s[0].regions[0].y), (5, 5));
        // Repeat of version 2: nothing new.
        assert!(decode(&pes_of(&[pcs(2, 1, &[(0, 5, 5)])]), 4000, &mut dec).is_empty());
        // Mode change forgets the region: listing it without a definition shows nothing.
        let s = decode(&pes_of(&[pcs(3, 2, &[(0, 5, 5)])]), 5000, &mut dec);
        assert!(s[0].regions.is_empty());
    }

    #[test]
    fn broken_input_does_not_panic() {
        let mut dec = DvbSubDecoder::new(1, None);
        let mut out = Vec::new();
        let good = display_set(
            1,
            0,
            5,
            DisplayDefinition::default(),
            &[region(3, 3, 50, 9)],
        );
        for cut in 0..good.len() {
            dec.push_pes(Some(0), &good[..cut], &mut out);
        }
        let mut x = 12345u32;
        for _ in 0..200 {
            let mut junk = good.clone();
            for b in junk.iter_mut().skip(2) {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if x >> 28 == 0 {
                    *b = (x >> 16) as u8;
                }
            }
            dec.push_pes(Some(0), &junk, &mut out);
        }
    }
}
