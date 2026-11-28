//! Rendering text cues into DVB subtitle bitmaps, with an embedded font.
//!
//! The font is a Latin subset of DejaVu Sans Bold (`assets/fonts`, Bitstream Vera licence
//! with DejaVu changes in the public domain), rasterised with `swash`. Text is drawn
//! like broadcast subtitles: the fill colour of each span with a black outline on a
//! transparent background, centred, bottom-aligned (or at the top when the source shows
//! it there), lines wrapped to 90 % of the display width. One screen becomes one region
//! with 4-bit pixel codes: 0 transparent, 1..=3 the outline with rising opacity, then four
//! fill levels (anti-aliasing against the outline) for each of up to three colours.

use gammity_ts::dvbsub::encode::Region;
use gammity_ts::dvbsub::{DisplayDefinition, Rgba};
use gammity_ts::subtitle::{Colour, Screen};
use swash::FontRef;
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;

/// The embedded font.
static FONT: &[u8] = include_bytes!("../../assets/fonts/DejaVuSans-Bold-subset.ttf");

/// Fill colours per region (4 levels each after transparent + 3 outline codes).
const MAX_COLOURS: usize = 3;

fn rgb(c: Colour) -> (u8, u8, u8) {
    match c {
        Colour::White => (255, 255, 255),
        Colour::Red => (255, 64, 64),
        Colour::Green => (64, 255, 64),
        Colour::Yellow => (255, 255, 0),
        Colour::Blue => (96, 96, 255),
        Colour::Magenta => (255, 64, 255),
        Colour::Cyan => (0, 255, 255),
        Colour::Black => (32, 32, 32),
    }
}

/// Draws screens into DVB subtitle regions.
pub struct Renderer {
    font: Option<FontRef<'static>>,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").finish_non_exhaustive()
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// One laid-out glyph: its character, colour and pen position.
struct Placed {
    c: char,
    colour: usize,
    x: f32,
}

impl Renderer {
    /// A renderer with the embedded font.
    #[must_use]
    pub fn new() -> Self {
        Self {
            font: FontRef::from_index(FONT, 0),
        }
    }

    /// Font size in pixels for a display of `height` lines.
    fn size(display: DisplayDefinition) -> f32 {
        (f32::from(display.height) * 30.0 / 576.0).max(12.0)
    }

    /// Lays out one row of styled text into lines no wider than `max_w`.
    fn layout(
        font: FontRef<'static>,
        px: f32,
        spans: &[(String, usize)],
        max_w: f32,
    ) -> Vec<(Vec<Placed>, f32)> {
        let glyph_metrics = font.glyph_metrics(&[]).scale(px);
        let advance = |c: char| glyph_metrics.advance_width(font.charmap().map(c));
        // Words with their colour per character.
        let mut words: Vec<Vec<(char, usize)>> = vec![Vec::new()];
        for (text, colour) in spans {
            for c in text.chars() {
                if c == ' ' {
                    if words.last().is_some_and(|w| !w.is_empty()) {
                        words.push(Vec::new());
                    }
                } else if let Some(w) = words.last_mut() {
                    let c = if font.charmap().map(c) != 0 { c } else { '?' };
                    w.push((c, *colour));
                }
            }
        }
        words.retain(|w| !w.is_empty());
        let width_of = |w: &[(char, usize)]| -> f32 {
            let mut x = 0.0;
            for &(c, _) in w {
                x += advance(c);
            }
            x
        };
        let space = advance(' ');
        let mut lines: Vec<(Vec<Placed>, f32)> = Vec::new();
        let mut cur: Vec<Placed> = Vec::new();
        let mut x = 0.0f32;
        for w in words {
            let ww = width_of(&w);
            if !cur.is_empty() && x + space + ww > max_w {
                lines.push((std::mem::take(&mut cur), x));
                x = 0.0;
            }
            if !cur.is_empty() {
                x += space;
            }
            for (c, colour) in w {
                // A word wider than a line is broken where it overflows.
                if x > max_w && !cur.is_empty() {
                    lines.push((std::mem::take(&mut cur), x));
                    x = 0.0;
                }
                cur.push(Placed { c, colour, x });
                x += advance(c);
            }
        }
        if !cur.is_empty() {
            lines.push((cur, x));
        }
        lines
    }

    /// The region showing `screen` on `display`; `None` for an empty screen.
    #[must_use]
    pub fn render(&self, screen: &Screen, display: DisplayDefinition) -> Option<Region> {
        let font = self.font?;
        if screen.is_empty() {
            return None;
        }
        let px = Self::size(display);
        let dw = f32::from(display.width);
        let dh = f32::from(display.height);
        // Colours of the screen, at most MAX_COLOURS (more are drawn in the first).
        let mut colours: Vec<Colour> = Vec::new();
        for l in &screen.lines {
            for s in &l.spans {
                if !colours.contains(&s.colour) && colours.len() < MAX_COLOURS {
                    colours.push(s.colour);
                }
            }
        }
        let colour_index = |c: Colour| colours.iter().position(|&k| k == c).unwrap_or(0);
        let mut lines: Vec<(Vec<Placed>, f32)> = Vec::new();
        for l in &screen.lines {
            let spans: Vec<(String, usize)> = l
                .spans
                .iter()
                .map(|s| (s.text.clone(), colour_index(s.colour)))
                .collect();
            lines.extend(Self::layout(font, px, &spans, dw * 0.9));
        }
        if lines.is_empty() {
            return None;
        }
        let metrics = font.metrics(&[]).scale(px);
        let mut context = ScaleContext::new();
        let mut scaler = context.builder(font).size(px).hint(false).build();
        let mut render = Render::new(&[Source::Outline]);
        render.format(Format::Alpha);
        let line_h = (px * 1.2).ceil();
        let outline = (px / 14.0).round().max(2.0) as usize;
        let pad = outline + 2;
        let text_w = lines.iter().map(|l| l.1).fold(0.0f32, f32::max).ceil() as usize;
        let width = (text_w + 2 * pad + 1) & !1;
        let height = ((line_h as usize) * lines.len() + 2 * pad + 1) & !1;
        let width = width.min(usize::from(display.width));
        let height = height.min(usize::from(display.height));
        // Fill coverage and colour per pixel.
        let mut fill = vec![0u8; width * height];
        let mut owner = vec![0u8; width * height];
        for (n, (glyphs, line_w)) in lines.iter().enumerate() {
            let left = (width as f32 - line_w) / 2.0;
            let baseline =
                pad as f32 + n as f32 * line_h + metrics.ascent + (line_h - px * 1.17) / 2.0;
            for g in glyphs {
                let Some(image) = render.render(&mut scaler, font.charmap().map(g.c)) else {
                    continue;
                };
                let m = image.placement;
                let (mw, mh) = (m.width as usize, m.height as usize);
                let gx = (left + g.x).round() as i64 + i64::from(m.left);
                let gy = baseline.round() as i64 - i64::from(m.top);
                for row in 0..mh {
                    for col in 0..mw {
                        let v = image.data.get(row * mw + col).copied().unwrap_or(0);
                        if v == 0 {
                            continue;
                        }
                        let (x, y) = (gx + col as i64, gy + row as i64);
                        if x < 0 || y < 0 || x >= width as i64 || y >= height as i64 {
                            continue;
                        }
                        let i = y as usize * width + x as usize;
                        if v > fill[i] {
                            fill[i] = v;
                            owner[i] = g.colour as u8;
                        }
                    }
                }
            }
        }
        // Outline: the fill dilated by `outline` pixels (round brush).
        let mut edge = vec![0u8; width * height];
        let r = outline as i64;
        for y in 0..height as i64 {
            for x in 0..width as i64 {
                let mut best = 0u8;
                for dy in -r..=r {
                    for dx in -r..=r {
                        if dx * dx + dy * dy > r * r + r {
                            continue;
                        }
                        let (nx, ny) = (x + dx, y + dy);
                        if nx < 0 || ny < 0 || nx >= width as i64 || ny >= height as i64 {
                            continue;
                        }
                        best = best.max(fill[ny as usize * width + nx as usize]);
                    }
                }
                edge[y as usize * width + x as usize] = best;
            }
        }
        let mut palette = [Rgba::TRANSPARENT; 16];
        palette[1] = Rgba::new(0, 0, 0, 96);
        palette[2] = Rgba::new(0, 0, 0, 176);
        palette[3] = Rgba::new(0, 0, 0, 255);
        for (k, &c) in colours.iter().enumerate() {
            let (r, g, b) = rgb(c);
            for level in 0..4u16 {
                let f = level + 1;
                let mix = |v: u8| (u16::from(v) * f / 4) as u8;
                palette[4 + k * 4 + usize::from(level)] = Rgba::new(mix(r), mix(g), mix(b), 255);
            }
        }
        let pixels = fill
            .iter()
            .zip(&edge)
            .zip(&owner)
            .map(|((&f, &e), &o)| {
                if f >= 32 {
                    // Fill level 0..=3 (mixed with the black outline).
                    4 + o * 4 + ((u16::from(f) * 4 / 256).min(3)) as u8
                } else if e > 0 {
                    match e {
                        0..=48 => 1,
                        49..=112 => 2,
                        _ => 3,
                    }
                } else {
                    0
                }
            })
            .collect();
        let x = ((dw - width as f32) / 2.0).max(0.0) as u16;
        let y = if screen.at_top() {
            (dh * 0.08) as u16
        } else {
            (dh * 0.92 - height as f32).max(0.0) as u16
        };
        Some(Region {
            x,
            y,
            width: width as u16,
            height: height as u16,
            pixels,
            palette,
        })
    }
}

#[cfg(test)]
mod tests {
    use gammity_ts::dvbsub::DvbSubDecoder;
    use gammity_ts::dvbsub::encode::display_set;
    use gammity_ts::subtitle::{Line, Span};

    use super::*;

    fn screen(lines: &[(&str, Colour)], top: bool) -> Screen {
        Screen {
            lines: lines
                .iter()
                .enumerate()
                .map(|(i, (t, c))| Line {
                    row: if top { 1 + i as u8 } else { 20 + i as u8 },
                    spans: vec![Span {
                        text: (*t).to_owned(),
                        colour: *c,
                        italic: false,
                    }],
                })
                .collect(),
            rows: 24,
        }
    }

    #[test]
    fn renders_and_round_trips_through_the_decoder() {
        let r = Renderer::new();
        let d = DisplayDefinition {
            width: 1920,
            height: 1080,
        };
        let s = screen(
            &[
                ("Één café, naïef", Colour::White),
                ("Größe façade", Colour::Yellow),
            ],
            false,
        );
        let region = r.render(&s, d).expect("region");
        assert!(region.width > 200 && region.width <= 1920);
        assert!(u32::from(region.y) + u32::from(region.height) <= 1080);
        assert!(region.y > 540, "bottom aligned");
        assert!(
            region.pixels.iter().any(|p| (4..8).contains(p)),
            "white fill"
        );
        assert!(
            region.pixels.iter().any(|p| (8..12).contains(p)),
            "yellow fill"
        );
        assert!(region.pixels.contains(&3), "outline");
        let payload = display_set(1, 0, 10, d, std::slice::from_ref(&region));
        let mut dec = DvbSubDecoder::new(1, None);
        let mut out = Vec::new();
        dec.push_pes(Some(1234), &payload, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].display, d);
        let got = &out[0].regions[0];
        assert_eq!(got.pixels, region.pixels);
        assert_eq!((got.x, got.y), (region.x, region.y));
    }

    #[test]
    fn top_and_wrapping_and_empty() {
        let r = Renderer::new();
        let d = DisplayDefinition::default();
        let s = screen(&[("Bovenin", Colour::Cyan)], true);
        let region = r.render(&s, d).expect("region");
        assert!(region.y < 288);
        let long = "woord ".repeat(40);
        let s = screen(&[(&long, Colour::White)], false);
        let region = r.render(&s, d).expect("region");
        assert!(region.width <= 720);
        assert!(region.height > 3 * 36, "wrapped into several lines");
        assert!(r.render(&Screen::default(), d).is_none());
    }
}
