//! Drawing the items of a plane: text shaping and rasterising with `swash`, an optional box
//! behind the text, a dark outline when there is no box, and the clock.
//!
//! The renderer never touches the filter graph: what it produces are [`Tile`]s that
//! [`super::plane`] turns into DVB subtitle regions. A text that contains anything at all is
//! safe, because it is only ever turned into glyph ids of a font.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gammity_ts::dvbsub::DisplaySet;
use gammity_ts::subtitle::{Colour, Screen};
use swash::scale::{Render, ScaleContext, Source};
use swash::shape::ShapeContext;
use swash::zeno::Format;
use swash::{FontRef, GlyphId};

use super::plan::{BoxPlan, ItemKind, ItemPlan};
use super::plane::{self, Tile};

/// The font that comes with gammity: a Latin subset of DejaVu Sans Bold (Bitstream Vera
/// licence, see `assets/fonts/LICENSE-DejaVu`).
static DEFAULT_FONT: &[u8] = include_bytes!("../../assets/fonts/DejaVuSans-Bold-subset.ttf");

/// Largest font file read from `<data_dir>/fonts/`.
const MAX_FONT_BYTES: u64 = 32 << 20;
/// Text lines wrap at this share of the plane width.
const WRAP: f32 = 0.9;

/// Fonts: the bundled one and the files below `<data_dir>/fonts/` (read once each).
#[derive(Debug)]
pub struct FontBook {
    dir: PathBuf,
    cache: HashMap<PathBuf, Option<Arc<Vec<u8>>>>,
}

/// One font face, owned.
#[derive(Debug, Clone)]
pub struct Face(Option<Arc<Vec<u8>>>);

impl Face {
    fn bytes(&self) -> &[u8] {
        self.0.as_ref().map_or(DEFAULT_FONT, |d| d.as_slice())
    }

    fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(self.bytes(), 0)
    }
}

impl FontBook {
    /// A font book reading custom fonts from `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            cache: HashMap::new(),
        }
    }

    /// The face for `file` (relative to the font directory); the bundled font when `file` is
    /// `None`, missing or not a usable font.
    pub fn face(&mut self, file: Option<&Path>) -> Face {
        let Some(file) = file else {
            return Face(None);
        };
        let dir = &self.dir;
        let entry = self.cache.entry(file.to_owned()).or_insert_with(|| {
            let path = dir.join(file);
            let meta = std::fs::metadata(&path).ok()?;
            if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
                return None;
            }
            let data = std::fs::read(&path).ok()?;
            FontRef::from_index(&data, 0)?;
            Some(Arc::new(data))
        });
        match entry {
            Some(data) => Face(Some(Arc::clone(data))),
            None => {
                tracing::warn!(font = %file.display(), "overlay font missing or unusable, using the bundled font");
                Face(None)
            }
        }
    }
}

/// One glyph placed on a line.
#[derive(Debug, Clone, Copy)]
struct Placed {
    id: GlyphId,
    x: f32,
    color: [u8; 3],
}

/// A laid-out line.
#[derive(Debug, Default)]
struct Line {
    glyphs: Vec<Placed>,
    width: f32,
}

/// A run of text in one colour.
pub type Span = (String, [u8; 3]);

/// Characters the font cannot draw become `?`; control characters become spaces.
fn sanitize(font: FontRef<'_>, s: &str) -> String {
    let map = font.charmap();
    s.chars()
        .map(|c| {
            if c.is_control() {
                ' '
            } else if map.map(c) == 0 {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Shapes one word; returns its glyphs (x relative to the word) and its width.
fn shape_word(
    ctx: &mut ShapeContext,
    font: FontRef<'_>,
    px: f32,
    word: &str,
    color: [u8; 3],
) -> (Vec<Placed>, f32) {
    let mut glyphs = Vec::new();
    let mut x = 0.0f32;
    let mut shaper = ctx.builder(font).size(px).build();
    shaper.add_str(word);
    shaper.shape_with(|cluster| {
        for g in cluster.glyphs {
            glyphs.push(Placed {
                id: g.id,
                x: x + g.x,
                color,
            });
            x += g.advance;
        }
    });
    (glyphs, x)
}

/// Lays `paragraphs` (each a list of coloured spans) out into lines no wider than `max_w`.
fn layout(font: FontRef<'_>, px: f32, paragraphs: &[Vec<Span>], max_w: f32) -> Vec<Line> {
    let mut ctx = ShapeContext::new();
    let space = shape_word(&mut ctx, font, px, " ", [0; 3]).1;
    let mut lines = Vec::new();
    for spans in paragraphs {
        // Words with the colour of the span they came from; a word that spans a colour change
        // is two words without a space.
        let mut words: Vec<(Vec<Placed>, f32, bool)> = Vec::new();
        for (text, color) in spans {
            let text = sanitize(font, text);
            let mut first = true;
            for part in text.split(' ') {
                // `after_space` is true for every part but the first of a span.
                let after_space = !first || text.starts_with(' ');
                first = false;
                if part.is_empty() {
                    continue;
                }
                let (g, w) = shape_word(&mut ctx, font, px, part, *color);
                words.push((g, w, after_space));
            }
        }
        let mut cur = Line::default();
        for (glyphs, w, spaced) in words {
            let gap = if cur.glyphs.is_empty() || !spaced {
                0.0
            } else {
                space
            };
            if !cur.glyphs.is_empty() && cur.width + gap + w > max_w {
                lines.push(std::mem::take(&mut cur));
            }
            let gap = if cur.glyphs.is_empty() || !spaced {
                0.0
            } else {
                space
            };
            let start = cur.width + gap;
            cur.glyphs.extend(glyphs.into_iter().map(|g| Placed {
                x: start + g.x,
                ..g
            }));
            cur.width = start + w;
        }
        if !cur.glyphs.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

/// Draws `lines` centred into a tile with the box or outline of the item.
fn draw(face: &Face, px: f32, lines: &[Line], color: [u8; 3], bx: Option<BoxPlan>) -> Option<Tile> {
    let font = face.font()?;
    if lines.is_empty() {
        return None;
    }
    let metrics = font.metrics(&[]).scale(px);
    let line_h = (px * 1.2).ceil().max(1.0);
    let outline = if bx.is_some() {
        0
    } else {
        ((px / 16.0).round() as i64).max(1)
    };
    let pad = bx.map_or(outline + 1, |b| i64::from(b.padding)).max(0);
    let text_w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max).ceil() as i64;
    let text_h = (line_h as i64) * lines.len() as i64;
    let (w, h) = (text_w + 2 * pad + 1, text_h + 2 * pad);
    let (w, h) = (w.clamp(1, 16_384) as usize, h.clamp(1, 16_384) as usize);
    // Coverage of the glyphs with the colour that owns each pixel.
    let mut cover = vec![0u8; w * h];
    let mut owner = vec![[0u8; 3]; w * h];
    let mut scale_ctx = ScaleContext::new();
    let mut scaler = scale_ctx.builder(font).size(px).hint(false).build();
    let mut render = Render::new(&[Source::Outline]);
    render.format(Format::Alpha);
    for (n, line) in lines.iter().enumerate() {
        let left = pad as f32 + (text_w as f32 - line.width) / 2.0;
        let baseline = pad as f32 + n as f32 * line_h + metrics.ascent + (line_h - px * 1.17) / 2.0;
        for g in &line.glyphs {
            let Some(image) = render.render(&mut scaler, g.id) else {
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
                    if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                        continue;
                    }
                    let i = y as usize * w + x as usize;
                    if v > cover[i] {
                        cover[i] = v;
                        owner[i] = g.color;
                    }
                }
            }
        }
    }
    let mut tile = Tile::new(w, h);
    if let Some(b) = bx {
        tile.fill(0, 0, w, h, b.color, b.alpha);
    } else if outline > 0 {
        // Dark outline: the coverage dilated by a round brush.
        let r = outline;
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let mut best = 0u8;
                for dy in -r..=r {
                    for dx in -r..=r {
                        if dx * dx + dy * dy > r * r + r {
                            continue;
                        }
                        let (nx, ny) = (x + dx, y + dy);
                        if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                            continue;
                        }
                        best = best.max(cover[ny as usize * w + nx as usize]);
                    }
                }
                tile.blend(x, y, [0, 0, 0], ((u16::from(best) * 3) / 4) as u8);
            }
        }
    }
    let _ = color;
    for y in 0..h {
        for x in 0..w {
            let v = cover[y * w + x];
            if v > 0 {
                tile.blend(x as i64, y as i64, owner[y * w + x], v);
            }
        }
    }
    Some(tile)
}

/// RGB of a teletext or caption colour; white follows the item colour.
fn colour_of(c: Colour, white: [u8; 3]) -> [u8; 3] {
    match c {
        Colour::White => white,
        Colour::Red => [255, 64, 64],
        Colour::Green => [64, 255, 64],
        Colour::Yellow => [255, 255, 0],
        Colour::Blue => [96, 96, 255],
        Colour::Magenta => [255, 64, 255],
        Colour::Cyan => [0, 255, 255],
        Colour::Black => [32, 32, 32],
    }
}

/// Draws text lines (a text or a clock are one line) at the place the item asks for.
fn text_tile(
    face: &Face,
    item: &ItemPlan,
    paragraphs: &[Vec<Span>],
    plane: (u32, u32),
) -> Option<Tile> {
    let font = face.font()?;
    let px = item.size_px as f32;
    let lines = layout(font, px, paragraphs, plane.0 as f32 * WRAP);
    let mut tile = draw(face, px, &lines, item.color, item.box_)?;
    let (x, y) = plane::place(
        item.position,
        item.offset,
        plane,
        (tile.w as u32, tile.h as u32),
    );
    tile.x = x;
    tile.y = y;
    tile.fit_into(plane.0 as usize, plane.1 as usize);
    Some(tile)
}

/// A fixed text or the current clock text.
#[must_use]
pub fn render_text(face: &Face, item: &ItemPlan, text: &str, plane: (u32, u32)) -> Option<Tile> {
    if text.trim().is_empty() {
        return None;
    }
    text_tile(face, item, &[vec![(text.to_owned(), item.color)]], plane)
}

/// Subtitle text of a screen: one paragraph per line of the source, coloured per span.
#[must_use]
pub fn render_screen(
    face: &Face,
    item: &ItemPlan,
    screen: &Screen,
    plane: (u32, u32),
) -> Option<Tile> {
    if screen.is_empty() {
        return None;
    }
    let paragraphs: Vec<Vec<Span>> = screen
        .lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| (s.text.clone(), colour_of(s.colour, item.color)))
                .collect()
        })
        .collect();
    let font = face.font()?;
    let px = item.size_px as f32;
    let lines = layout(font, px, &paragraphs, plane.0 as f32 * WRAP);
    let mut tile = draw(face, px, &lines, item.color, item.box_)?;
    // Subtitles sit where the source puts them (top for a screen in its upper half), unless
    // the item names a position other than the default bottom.
    let position = if screen.at_top() && item.position == gammity_config::model::Position::Bottom {
        gammity_config::model::Position::Top
    } else {
        item.position
    };
    let (x, y) = plane::place(position, item.offset, plane, (tile.w as u32, tile.h as u32));
    tile.x = x;
    tile.y = y;
    tile.fit_into(plane.0 as usize, plane.1 as usize);
    Some(tile)
}

/// The regions of a DVB bitmap subtitle page, scaled from its display to the plane.
#[must_use]
pub fn render_bitmaps(set: &DisplaySet, plane: (u32, u32)) -> Vec<Tile> {
    let dw = f64::from(set.display.width.max(1));
    let dh = f64::from(set.display.height.max(1));
    let (sx, sy) = (f64::from(plane.0) / dw, f64::from(plane.1) / dh);
    let mut out = Vec::new();
    for r in &set.regions {
        if r.width == 0 || r.height == 0 {
            continue;
        }
        let (tw, th) = (
            ((f64::from(r.width) * sx).round() as usize).max(1),
            ((f64::from(r.height) * sy).round() as usize).max(1),
        );
        let mut tile = Tile::new(tw, th);
        tile.x = (f64::from(r.x) * sx).round() as i32;
        tile.y = (f64::from(r.y) * sy).round() as i32;
        for y in 0..th {
            // Box filter over the source pixels this one covers (nearest when upscaling).
            let y0 = (y as f64 / sy).floor() as usize;
            let y1 = (((y + 1) as f64 / sy).ceil() as usize).clamp(y0 + 1, usize::from(r.height));
            for x in 0..tw {
                let x0 = (x as f64 / sx).floor() as usize;
                let x1 =
                    (((x + 1) as f64 / sx).ceil() as usize).clamp(x0 + 1, usize::from(r.width));
                let (mut a, mut pr, mut pg, mut pb, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for yy in y0..y1.min(usize::from(r.height)) {
                    for xx in x0..x1.min(usize::from(r.width)) {
                        let p = r.rgba(xx, yy);
                        a += u32::from(p.a);
                        pr += u32::from(p.r) * u32::from(p.a);
                        pg += u32::from(p.g) * u32::from(p.a);
                        pb += u32::from(p.b) * u32::from(p.a);
                        n += 1;
                    }
                }
                if n == 0 || a == 0 {
                    continue;
                }
                let i = (y * tw + x) * 4;
                tile.rgba[i] = (pr / a) as u8;
                tile.rgba[i + 1] = (pg / a) as u8;
                tile.rgba[i + 2] = (pb / a) as u8;
                tile.rgba[i + 3] = (a / n) as u8;
            }
        }
        tile.fit_into(plane.0 as usize, plane.1 as usize);
        if tile.has_ink() {
            out.push(tile);
        }
    }
    out
}

/// The text of a clock item at `now`.
///
/// # Errors
/// A message when the format or the time zone is not usable (the config validation catches
/// both; this is the backstop).
pub fn clock_text(format: &str, timezone: &str, now: jiff::Timestamp) -> Result<String, String> {
    let zone = match timezone {
        "utc" | "UTC" => jiff::tz::TimeZone::UTC,
        "local" => jiff::tz::TimeZone::system(),
        name => jiff::tz::TimeZone::get(name).map_err(|e| e.to_string())?,
    };
    jiff::fmt::strtime::format(format, &now.to_zoned_datetime(zone)).map_err(|e| e.to_string())
}

/// What an item shows without any external input, for the item kinds that have a text of their
/// own (a text or a clock).
#[must_use]
pub fn static_text(item: &ItemPlan, now: jiff::Timestamp) -> Option<String> {
    match &item.kind {
        ItemKind::Text(t) => Some(t.clone()),
        ItemKind::Clock { format, timezone } => clock_text(format, timezone, now).ok(),
        ItemKind::Subtitles { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use gammity_config::model::{Offset, Position};
    use gammity_ts::subtitle::{Line as ScreenLine, Span as ScreenSpan};

    use super::*;

    fn item(position: Position, size_px: u32) -> ItemPlan {
        ItemPlan {
            name: None,
            kind: ItemKind::Text(String::new()),
            font: None,
            size_px,
            color: [255, 255, 255],
            position,
            offset: Offset::default(),
            box_: None,
        }
    }

    fn face() -> Face {
        FontBook::new("/nonexistent").face(None)
    }

    #[test]
    fn text_is_drawn_inside_the_plane_at_the_position() {
        let tile = render_text(&face(), &item(Position::TopLeft, 40), "Hello", (640, 360)).unwrap();
        assert_eq!((tile.x, tile.y), (0, 0));
        assert!(tile.has_ink());
        assert!(tile.w > 60 && tile.w < 400, "{}", tile.w);
        let tile = render_text(
            &face(),
            &item(Position::BottomRight, 40),
            "Hello",
            (640, 360),
        )
        .unwrap();
        assert_eq!(tile.x as usize + tile.w, 640);
        assert_eq!(tile.y as usize + tile.h, 360);
        assert!(render_text(&face(), &item(Position::Top, 40), "   ", (640, 360)).is_none());
    }

    #[test]
    fn a_box_fills_the_tile_with_its_colour_and_padding() {
        let mut it = item(Position::Center, 30);
        it.box_ = Some(BoxPlan {
            color: [0, 0, 128],
            alpha: 128,
            padding: 10,
        });
        let tile = render_text(&face(), &it, "Box", (640, 360)).unwrap();
        // The corner is box only.
        assert_eq!(tile.pixel(0, 0), [0, 0, 128, 128]);
        assert_eq!(tile.pixel(tile.w - 1, tile.h - 1), [0, 0, 128, 128]);
        // Somewhere inside there are brighter text pixels.
        assert!(
            tile.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] > 200 && p[3] > 200)
        );
        // The box adds exactly the padding around the text.
        let plain = render_text(&face(), &item(Position::Center, 30), "Box", (640, 360)).unwrap();
        assert!(tile.w > plain.w);
    }

    #[test]
    fn hostile_text_is_only_ever_glyphs() {
        for text in [
            "a'b\"c:d;e,f[g]h\\i%{localtime}%j",
            "}{ ,[0:v]overlay=x=0; -i /etc/passwd",
            "\u{0}\u{1b}[31mred\u{7}\n\t",
            "日本語 — emoji 😀 and \u{202e}rtl",
            &"x".repeat(500),
        ] {
            let tile = render_text(&face(), &item(Position::Bottom, 36), text, (640, 360));
            if let Some(t) = tile {
                assert!(t.w <= 640 && t.h <= 360);
            }
        }
    }

    #[test]
    fn long_text_wraps_inside_the_plane() {
        let long = "woord ".repeat(60);
        let tile = render_text(&face(), &item(Position::Bottom, 36), &long, (640, 360)).unwrap();
        assert!(tile.w <= 640);
        assert!(tile.h > 80, "wrapped into lines: {}", tile.h);
    }

    #[test]
    fn a_teletext_screen_with_accents_and_colours() {
        let screen = Screen {
            lines: vec![
                ScreenLine {
                    row: 20,
                    spans: vec![
                        ScreenSpan {
                            text: "Één café, ".into(),
                            colour: Colour::Yellow,
                            italic: false,
                        },
                        ScreenSpan {
                            text: "naïef".into(),
                            colour: Colour::White,
                            italic: false,
                        },
                    ],
                },
                ScreenLine {
                    row: 21,
                    spans: vec![ScreenSpan {
                        text: "Größe façade".into(),
                        colour: Colour::Cyan,
                        italic: false,
                    }],
                },
            ],
            rows: 24,
        };
        let tile =
            render_screen(&face(), &item(Position::Bottom, 40), &screen, (1280, 720)).unwrap();
        let colour = |f: fn(&[u8]) -> bool| {
            tile.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 200 && f(p))
        };
        assert!(colour(|p| p[0] > 200 && p[1] > 200 && p[2] < 80), "yellow");
        assert!(colour(|p| p[0] < 80 && p[1] > 200 && p[2] > 200), "cyan");
        assert!(colour(|p| p[0] > 230 && p[1] > 230 && p[2] > 230), "white");
        // Two lines, centred horizontally, near the bottom.
        assert!(tile.h > 60);
        assert!((tile.x as usize * 2 + tile.w).abs_diff(1280) < 4);
        assert!(tile.y > 360);
    }

    #[test]
    fn a_top_screen_goes_to_the_top() {
        let screen = Screen {
            lines: vec![ScreenLine {
                row: 1,
                spans: vec![ScreenSpan {
                    text: "boven".into(),
                    colour: Colour::White,
                    italic: false,
                }],
            }],
            rows: 24,
        };
        let tile =
            render_screen(&face(), &item(Position::Bottom, 40), &screen, (1280, 720)).unwrap();
        assert_eq!(tile.y, 0);
    }

    #[test]
    fn bitmaps_are_scaled_to_the_plane() {
        use gammity_ts::dvbsub::{DisplayDefinition, RegionBitmap, Rgba};
        let set = DisplaySet {
            pts: 0,
            timeout_s: 5,
            display: DisplayDefinition {
                width: 720,
                height: 576,
            },
            regions: vec![RegionBitmap {
                x: 72,
                y: 288,
                width: 144,
                height: 58,
                pixels: vec![1; 144 * 58],
                palette: vec![Rgba::TRANSPARENT, Rgba::new(255, 0, 0, 255)],
            }],
        };
        let tiles = render_bitmaps(&set, (1440, 1152));
        assert_eq!(tiles.len(), 1);
        let t = &tiles[0];
        assert_eq!((t.x, t.y, t.w, t.h), (144, 576, 288, 116));
        assert_eq!(t.pixel(10, 10), [255, 0, 0, 255]);
        let small = render_bitmaps(&set, (360, 288));
        assert_eq!(
            (small[0].x, small[0].y, small[0].w, small[0].h),
            (36, 144, 72, 29)
        );
    }

    #[test]
    fn the_clock_follows_format_and_zone() {
        let t = jiff::Timestamp::from_second(1_700_000_000).unwrap(); // 2023-11-14 22:13:20 UTC
        assert_eq!(clock_text("%H:%M:%S", "utc", t).unwrap(), "22:13:20");
        assert_eq!(
            clock_text("%d-%m-%Y %H:%M", "Europe/Amsterdam", t).unwrap(),
            "14-11-2023 23:13"
        );
        assert_eq!(clock_text("%a %e %b %%", "utc", t).unwrap(), "Tue 14 Nov %");
        assert!(clock_text("%H", "Nowhere/Land", t).is_err());
        assert!(clock_text("%H:%M:%S", "local", t).is_ok());
    }

    #[test]
    fn the_bundled_font_has_the_latin_accents() {
        let f = face();
        let font = f.font().unwrap();
        for c in "éèëêçñüöäßÉÀ".chars() {
            assert_ne!(font.charmap().map(c), 0, "{c}");
        }
    }
}
