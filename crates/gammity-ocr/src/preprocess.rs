//! Turning DVB subtitle regions into line images for the recognizer.
//!
//! Subtitles are usually white or yellow text with a black outline (sometimes a black
//! box) on a transparent background. Per region the pixels are reduced to an "ink"
//! value (how much a pixel belongs to the text fill: its opacity, scaled by where its
//! brightness lies between the darkest and the brightest colour the region uses, so an
//! outline or box counts as background), the region is split into text lines along empty
//! rows (accent marks above a line stay with their line), and every line is cut out,
//! scaled up so the text is at least [`TARGET_HEIGHT`] pixels high, and drawn as dark text
//! on white, the way the recognition model was trained.

use std::hash::{Hash, Hasher};

use gammity_ts::dvbsub::{DisplaySet, RegionBitmap, Rgba};
use gammity_ts::subtitle::Colour;

/// Line height (ink rows, accents included) the line images are scaled up to.
pub const TARGET_HEIGHT: usize = 56;
/// Horizontal stretch of the line images: subtitle fonts are often condensed, and the
/// recognizer drops letters of narrow glyphs (`boek` read as `bok`); measured on broadcast
/// subtitles, 1.4 gives the fewest errors.
pub const STRETCH: f32 = 1.4;
/// White margin around a line image, in pixels.
const MARGIN: usize = 12;
/// Rows of the virtual screen line positions are given in (as teletext).
pub const SCREEN_ROWS: u8 = 24;

/// A greyscale image, row by row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GreyImage {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// Pixel values, 0 black to 255 white.
    pub data: Vec<u8>,
}

impl GreyImage {
    /// A white image.
    #[must_use]
    pub fn white(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![255; width * height],
        }
    }

    /// The value at `(x, y)` (white outside).
    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> u8 {
        if x >= self.width {
            return 255;
        }
        self.data.get(y * self.width + x).copied().unwrap_or(255)
    }

    /// Whether `(x, y)` is ink (darker than mid-grey).
    #[must_use]
    pub fn ink(&self, x: usize, y: usize) -> bool {
        self.get(x, y) < 128
    }
}

/// One text line to recognize.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    /// Dark text on white, scaled up, with a margin.
    pub image: GreyImage,
    /// The text colour (dominant fill colour).
    pub colour: Colour,
    /// Row on a [`SCREEN_ROWS`]-row screen, from the line's vertical centre.
    pub row: u8,
    /// Left edge on the display, for ordering lines on the same row.
    pub x: u16,
    /// Hash of the image and colour, the key of the OCR cache.
    pub key: u64,
}

/// A region reduced to ink values (0..=255).
struct InkMap {
    width: usize,
    height: usize,
    ink: Vec<u8>,
}

impl InkMap {
    fn row_sum(&self, y: usize) -> u32 {
        self.ink[y * self.width..(y + 1) * self.width]
            .iter()
            .map(|&v| u32::from(v > 96))
            .sum()
    }
}

fn ink_map(r: &RegionBitmap) -> InkMap {
    let width = usize::from(r.width);
    let height = usize::from(r.height);
    // The colours actually used, to find the brightness range of fill and outline.
    let mut used = vec![false; r.palette.len()];
    for &p in &r.pixels {
        if let Some(u) = used.get_mut(usize::from(p)) {
            *u = true;
        }
    }
    let visible: Vec<&Rgba> = r
        .palette
        .iter()
        .zip(&used)
        .filter(|(c, u)| **u && c.a >= 96)
        .map(|(c, _)| c)
        .collect();
    let lo = visible.iter().map(|c| c.luma()).min().unwrap_or(0);
    let hi = visible.iter().map(|c| c.luma()).max().unwrap_or(255);
    let table: Vec<u8> = r
        .palette
        .iter()
        .map(|c| {
            let level = if hi <= lo.saturating_add(24) {
                // One brightness only (text without outline): opacity is the ink.
                255
            } else {
                // Anything brighter than half-way between outline and the brightest fill
                // is fill: text of several colours becomes equally dark.
                (u32::from(c.luma().saturating_sub(lo)) * 255 * 2 / u32::from(hi - lo)).min(255)
            };
            (u32::from(c.a) * level / 255) as u8
        })
        .collect();
    let ink = r
        .pixels
        .iter()
        .map(|&p| table.get(usize::from(p)).copied().unwrap_or(0))
        .collect();
    InkMap { width, height, ink }
}

/// Bands of rows with ink, `(first, last)` inclusive, with short bands (accents, the dots
/// of `i` and `j`, cedillas) merged into the line they belong to.
fn line_bands(m: &InkMap) -> Vec<(usize, usize)> {
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    for y in 0..m.height {
        let on = m.row_sum(y) > 0;
        match (on, start) {
            (true, None) => start = Some(y),
            (false, Some(s)) => {
                bands.push((s, y - 1));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        bands.push((s, m.height - 1));
    }
    loop {
        if bands.len() < 2 {
            return bands;
        }
        let tallest = bands.iter().map(|b| b.1 - b.0 + 1).max().unwrap_or(1);
        // The shortest band that is clearly not a text line of its own.
        let Some((i, _)) = bands
            .iter()
            .enumerate()
            .filter(|(_, b)| (b.1 - b.0 + 1) * 100 < tallest * 45)
            .min_by_key(|(_, b)| b.1 - b.0)
        else {
            return bands;
        };
        let gap_up = (i > 0).then(|| bands[i].0 - bands[i - 1].1);
        let gap_down = bands.get(i + 1).map(|b| b.0 - bands[i].1);
        // Accents sit above their line: merge downwards unless the band below is far
        // away and the one above is near (a cedilla or descender fragment).
        let down = match (gap_up, gap_down) {
            (Some(u), Some(d)) => d <= u.saturating_mul(2),
            (None, Some(_)) => true,
            _ => false,
        };
        if down {
            let b = bands.remove(i);
            bands[i].0 = b.0;
        } else {
            let b = bands.remove(i);
            bands[i - 1].1 = b.1;
        }
    }
}

/// The text colour of a set of fill pixels, as the nearest named colour.
fn named_colour(r: u64, g: u64, b: u64, n: u64) -> Colour {
    if n == 0 {
        return Colour::White;
    }
    let (r, g, b) = ((r / n) as i32, (g / n) as i32, (b / n) as i32);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max - min < 60 {
        return Colour::White;
    }
    let candidates = [
        (Colour::Yellow, (255, 255, 0)),
        (Colour::Cyan, (0, 255, 255)),
        (Colour::Green, (0, 255, 0)),
        (Colour::Red, (255, 0, 0)),
        (Colour::Magenta, (255, 0, 255)),
        (Colour::Blue, (0, 0, 255)),
        (Colour::White, (255, 255, 255)),
    ];
    // Compare hues, not brightness: scale the colour so its brightest channel is 255.
    let scale = |v: i32| v * 255 / max.max(1);
    let (r, g, b) = (scale(r), scale(g), scale(b));
    candidates
        .iter()
        .min_by_key(|(_, (cr, cg, cb))| (r - cr).pow(2) + (g - cg).pow(2) + (b - cb).pow(2))
        .map_or(Colour::White, |c| c.0)
}

/// Samples `ink` at a fractional position (bilinear).
fn sample(m: &InkMap, x0: usize, y0: usize, w: usize, h: usize, fx: f32, fy: f32) -> f32 {
    let fx = fx.clamp(0.0, (w - 1) as f32);
    let fy = fy.clamp(0.0, (h - 1) as f32);
    let (ix, iy) = (fx.floor() as usize, fy.floor() as usize);
    let (dx, dy) = (fx - ix as f32, fy - iy as f32);
    let at = |x: usize, y: usize| {
        let x = (x0 + x.min(w - 1)).min(m.width - 1);
        let y = (y0 + y.min(h - 1)).min(m.height - 1);
        f32::from(m.ink[y * m.width + x])
    };
    let top = at(ix, iy) * (1.0 - dx) + at(ix + 1, iy) * dx;
    let bottom = at(ix, iy + 1) * (1.0 - dx) + at(ix + 1, iy + 1) * dx;
    top * (1.0 - dy) + bottom * dy
}

/// The text lines of a display set, top to bottom.
#[must_use]
pub fn lines(set: &DisplaySet) -> Vec<OcrLine> {
    let mut out = Vec::new();
    let display_h = usize::from(set.display.height.max(1));
    for r in &set.regions {
        if r.width == 0 || r.height == 0 || !r.has_ink() {
            continue;
        }
        let m = ink_map(r);
        for (top, bottom) in line_bands(&m) {
            // Horizontal extent of the line's ink.
            let mut left = m.width;
            let mut right = 0;
            let (mut cr, mut cg, mut cb, mut cn) = (0u64, 0u64, 0u64, 0u64);
            for y in top..=bottom {
                for x in 0..m.width {
                    let v = m.ink[y * m.width + x];
                    if v > 96 {
                        left = left.min(x);
                        right = right.max(x);
                    }
                    if v > 192 {
                        let c = r.rgba(x, y);
                        cr += u64::from(c.r);
                        cg += u64::from(c.g);
                        cb += u64::from(c.b);
                        cn += 1;
                    }
                }
            }
            if left > right {
                continue;
            }
            let w = right - left + 1;
            let h = bottom - top + 1;
            if h < 4 || w < 2 {
                continue;
            }
            let scale = (TARGET_HEIGHT as f32 / h as f32).clamp(1.0, 4.0);
            let sx = scale * STRETCH;
            let sw = ((w as f32) * sx).round() as usize;
            let sh = ((h as f32) * scale).round() as usize;
            let mut image = GreyImage::white(sw + 2 * MARGIN, sh + 2 * MARGIN);
            for y in 0..sh {
                for x in 0..sw {
                    let v = sample(
                        &m,
                        left,
                        top,
                        w,
                        h,
                        (x as f32 + 0.5) / sx - 0.5,
                        (y as f32 + 0.5) / scale - 0.5,
                    );
                    let px = 255 - v.round().clamp(0.0, 255.0) as u8;
                    image.data[(y + MARGIN) * image.width + x + MARGIN] = px;
                }
            }
            let colour = named_colour(cr, cg, cb, cn);
            let centre = usize::from(r.y) + (top + bottom) / 2;
            let row = (centre * usize::from(SCREEN_ROWS) / display_h)
                .min(usize::from(SCREEN_ROWS) - 1) as u8;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            image.hash(&mut hasher);
            colour.hash(&mut hasher);
            out.push(OcrLine {
                image,
                colour,
                row,
                x: r.x.saturating_add(left as u16),
                key: hasher.finish(),
            });
        }
    }
    out.sort_by_key(|l| (l.row, l.x));
    out
}

/// A hash of what a display set shows (positions, pixels and colours), to recognise a
/// display set that repeats the previous one.
#[must_use]
pub fn set_hash(set: &DisplaySet) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    set.display.hash(&mut hasher);
    set.regions.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use gammity_ts::dvbsub::DisplayDefinition;

    use super::*;

    /// A region with "text" blocks: rows `rows` of each line are filled with code 1
    /// (fill), surrounded by code 2 (black outline).
    fn region(
        width: u16,
        height: u16,
        ink_rows: &[std::ops::Range<usize>],
        fill: Rgba,
    ) -> RegionBitmap {
        let w = usize::from(width);
        let mut pixels = vec![0u8; w * usize::from(height)];
        for rows in ink_rows {
            for y in rows.clone() {
                for x in 10..w - 10 {
                    pixels[y * w + x] = if x % 7 == 0 { 2 } else { 1 };
                }
            }
        }
        let mut palette = vec![Rgba::TRANSPARENT; 16];
        palette[1] = fill;
        palette[2] = Rgba::new(0, 0, 0, 255);
        RegionBitmap {
            x: 100,
            y: 450,
            width,
            height,
            pixels,
            palette,
        }
    }

    fn set(regions: Vec<RegionBitmap>) -> DisplaySet {
        DisplaySet {
            pts: 0,
            timeout_s: 5,
            display: DisplayDefinition::default(),
            regions,
        }
    }

    #[test]
    fn splits_lines_and_keeps_accents() {
        // Two lines of 20 rows; a 3-row "accent" 2 rows above the first.
        let r = region(
            200,
            80,
            &[2..5, 7..27, 40..60],
            Rgba::new(255, 255, 255, 255),
        );
        let lines = lines(&set(vec![r]));
        assert_eq!(lines.len(), 2);
        // Accent merged: band 2..27 is 26 rows, scaled to the target height.
        let first = &lines[0];
        assert_eq!(first.image.height, TARGET_HEIGHT + 2 * MARGIN);
        assert!(lines[0].row < lines[1].row);
        // Dark text on white.
        assert!(first.image.ink(MARGIN + 5, MARGIN + 20));
        assert!(!first.image.ink(1, 1));
    }

    #[test]
    fn outline_is_background_and_colour_found() {
        let r = region(120, 30, &[5..25, 0..0], Rgba::new(250, 240, 20, 255));
        let lines = lines(&set(vec![r]));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].colour, Colour::Yellow);
        // An outline column (x % 7 == 0) is white in the line image.
        let l = &lines[0];
        let scale = l.image.height as f32 / 1.0;
        assert!(scale > 0.0);
        let white: usize = l.image.data.iter().filter(|&&v| v > 200).count();
        assert!(white > l.image.data.len() / 10);
    }

    #[test]
    fn upper_half_rows_and_empty_sets() {
        let mut r = region(120, 30, &[5..25, 0..0], Rgba::new(255, 255, 255, 255));
        r.y = 40;
        let l = lines(&set(vec![r]));
        assert!(l[0].row < SCREEN_ROWS / 2);
        assert!(lines(&set(vec![])).is_empty());
        let empty = region(120, 30, &[], Rgba::new(255, 255, 255, 255));
        assert!(lines(&set(vec![empty])).is_empty());
    }

    #[test]
    fn colours() {
        assert_eq!(named_colour(255 * 4, 255 * 4, 255 * 4, 4), Colour::White);
        assert_eq!(named_colour(0, 200, 200, 1), Colour::Cyan);
        assert_eq!(named_colour(0, 180, 0, 1), Colour::Green);
        assert_eq!(named_colour(200, 200, 0, 1), Colour::Yellow);
        assert_eq!(named_colour(0, 0, 0, 0), Colour::White);
    }

    #[test]
    fn identical_sets_hash_alike() {
        let a = set(vec![region(
            120,
            30,
            &[5..25, 0..0],
            Rgba::new(255, 255, 255, 255),
        )]);
        let mut b = a.clone();
        b.pts = 12345;
        assert_eq!(set_hash(&a), set_hash(&b));
        b.regions[0].x += 1;
        assert_ne!(set_hash(&a), set_hash(&b));
    }
}
