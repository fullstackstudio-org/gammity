//! The overlay plane: RGBA tiles drawn by the renderer, their placement on the picture and
//! their conversion to the 16-colour regions of a DVB subtitle page (the way a plane reaches
//! ffmpeg, see `docs/decisions/transcode-overlay.md`).

use std::collections::HashMap;

use gammity_config::model::{Offset, Position};
use gammity_ts::dvbsub::Rgba;
use gammity_ts::dvbsub::encode::Region;

/// Pixels with less alpha than this count as transparent.
const MIN_ALPHA: u8 = 8;

/// A rectangle of straight-alpha RGBA pixels at a position of the plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    /// Left edge on the plane.
    pub x: i32,
    /// Top edge on the plane.
    pub y: i32,
    /// Width.
    pub w: usize,
    /// Height.
    pub h: usize,
    /// `w * h * 4` bytes, row by row.
    pub rgba: Vec<u8>,
}

impl Tile {
    /// A transparent tile.
    #[must_use]
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            x: 0,
            y: 0,
            w,
            h,
            rgba: vec![0; w * h * 4],
        }
    }

    /// Composites `color` with alpha `a` over the pixel (outside pixels are ignored).
    pub fn blend(&mut self, x: i64, y: i64, color: [u8; 3], a: u8) {
        if a == 0 || x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        let px = &mut self.rgba[i..i + 4];
        let da = u32::from(px[3]);
        let sa = u32::from(a);
        if da == 0 {
            px.copy_from_slice(&[color[0], color[1], color[2], a]);
            return;
        }
        // out_a = sa + da (1 - sa); colour weighted by the alpha each contributes.
        let out_a = sa * 255 + da * (255 - sa);
        for (c, &src) in px.iter_mut().zip(&color) {
            let num = u32::from(src) * sa * 255 + u32::from(*c) * da * (255 - sa);
            *c = ((num + out_a / 2) / out_a) as u8;
        }
        px[3] = ((out_a + 127) / 255).min(255) as u8;
    }

    /// Fills a rectangle (clipped to the tile) with `color` at alpha `a`, blending.
    pub fn fill(&mut self, x: i64, y: i64, w: usize, h: usize, color: [u8; 3], a: u8) {
        for yy in y.max(0)..(y + h as i64).min(self.h as i64) {
            for xx in x.max(0)..(x + w as i64).min(self.w as i64) {
                self.blend(xx, yy, color, a);
            }
        }
    }

    /// The pixel at `(x, y)` as `[r, g, b, a]`.
    #[must_use]
    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.w + x) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Whether any pixel is visible.
    #[must_use]
    pub fn has_ink(&self) -> bool {
        self.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] >= MIN_ALPHA)
    }

    /// Moves the tile inside a plane of `pw` x `ph` pixels and crops what does not fit.
    pub fn fit_into(&mut self, pw: usize, ph: usize) {
        if self.x < 0
            || self.y < 0
            || self.x as usize + self.w > pw
            || self.y as usize + self.h > ph
        {
            let nx = self.x.clamp(0, (pw.saturating_sub(self.w)) as i32);
            let ny = self.y.clamp(0, (ph.saturating_sub(self.h)) as i32);
            self.x = nx;
            self.y = ny;
        }
        let cw = self.w.min(pw.saturating_sub(self.x.max(0) as usize));
        let ch = self.h.min(ph.saturating_sub(self.y.max(0) as usize));
        if cw != self.w || ch != self.h {
            let mut data = Vec::with_capacity(cw * ch * 4);
            for row in 0..ch {
                data.extend_from_slice(&self.rgba[row * self.w * 4..(row * self.w + cw) * 4]);
            }
            self.rgba = data;
            self.w = cw;
            self.h = ch;
        }
    }
}

#[derive(Clone, Copy)]
enum Anchor {
    Start,
    Center,
    End,
}

fn anchors(p: Position) -> (Anchor, Anchor) {
    use Anchor::{Center, End, Start};
    match p {
        Position::TopLeft => (Start, Start),
        Position::Top => (Center, Start),
        Position::TopRight => (End, Start),
        Position::Left => (Start, Center),
        Position::Center => (Center, Center),
        Position::Right => (End, Center),
        Position::BottomLeft => (Start, End),
        Position::Bottom => (Center, End),
        Position::BottomRight => (End, End),
    }
}

fn axis(a: Anchor, container: i64, size: i64, offset: i64) -> i64 {
    match a {
        Anchor::Start => offset,
        Anchor::Center => (container - size) / 2 + offset,
        Anchor::End => container - size - offset,
    }
}

/// Where a `size` rectangle goes in a `container` for a nine-point position and an offset
/// from the edge (for the centred axes the offset shifts the item).
#[must_use]
pub fn place(
    position: Position,
    offset: Offset,
    container: (u32, u32),
    size: (u32, u32),
) -> (i32, i32) {
    let (ax, ay) = anchors(position);
    let x = axis(
        ax,
        i64::from(container.0),
        i64::from(size.0),
        i64::from(offset.x),
    );
    let y = axis(
        ay,
        i64::from(container.1),
        i64::from(size.1),
        i64::from(offset.y),
    );
    (i32::try_from(x).unwrap_or(0), i32::try_from(y).unwrap_or(0))
}

/// The same placement as ffmpeg overlay expressions for `x` and `y` (variables `main_w`,
/// `main_h`, `overlay_w`, `overlay_h`); only numbers and the fixed variable names.
#[must_use]
pub fn place_expr(position: Position, offset: Offset) -> (String, String) {
    fn one(a: Anchor, main: &str, over: &str, off: i32) -> String {
        match a {
            Anchor::Start => format!("{off}"),
            Anchor::Center => {
                if off == 0 {
                    format!("({main}-{over})/2")
                } else if off > 0 {
                    format!("({main}-{over})/2+{off}")
                } else {
                    format!("({main}-{over})/2-{}", -i64::from(off))
                }
            }
            Anchor::End => {
                if off >= 0 {
                    format!("{main}-{over}-{off}")
                } else {
                    format!("{main}-{over}+{}", -i64::from(off))
                }
            }
        }
    }
    let (ax, ay) = anchors(position);
    (
        one(ax, "main_w", "overlay_w", offset.x),
        one(ay, "main_h", "overlay_h", offset.y),
    )
}

/// The sum of squared differences of two palette candidates, alpha weighted a little more.
fn distance(a: [u8; 4], b: [u8; 4]) -> u32 {
    let d = |x: u8, y: u8| {
        let v = i32::from(x) - i32::from(y);
        (v * v) as u32
    };
    d(a[0], b[0]) + d(a[1], b[1]) + d(a[2], b[2]) + 2 * d(a[3], b[3])
}

/// Splits the colours into at most `n` groups (median cut) and returns one colour per group.
fn median_cut(mut colors: Vec<([u8; 4], u32)>, n: usize) -> Vec<[u8; 4]> {
    type Bucket = Vec<([u8; 4], u32)>;
    let mut buckets: Vec<Bucket> = vec![std::mem::take(&mut colors)];
    while buckets.len() < n {
        // The bucket with the widest spread (weighted by its population) gets split.
        let mut best: Option<(usize, usize, u64)> = None;
        for (i, b) in buckets.iter().enumerate() {
            if b.len() < 2 {
                continue;
            }
            for ch in 0..4 {
                let (lo, hi) = b.iter().fold((255u8, 0u8), |(lo, hi), (c, _)| {
                    (lo.min(c[ch]), hi.max(c[ch]))
                });
                let pop: u64 = b.iter().map(|(_, n)| u64::from(*n)).sum();
                let score = u64::from(hi - lo) * pop.max(1);
                if hi > lo && best.is_none_or(|(_, _, s)| score > s) {
                    best = Some((i, ch, score));
                }
            }
        }
        let Some((i, ch, _)) = best else { break };
        let mut b = std::mem::take(&mut buckets[i]);
        b.sort_by_key(|(c, _)| c[ch]);
        let total: u64 = b.iter().map(|(_, n)| u64::from(*n)).sum();
        let mut acc = 0u64;
        let mut cut = 1;
        for (k, (_, n)) in b.iter().enumerate() {
            acc += u64::from(*n);
            if acc * 2 >= total {
                cut = (k + 1).clamp(1, b.len() - 1);
                break;
            }
        }
        let upper = b.split_off(cut);
        buckets[i] = b;
        buckets.push(upper);
    }
    buckets
        .iter()
        .filter(|b| !b.is_empty())
        .map(|b| {
            let total: u64 = b.iter().map(|(_, n)| u64::from(*n)).sum::<u64>().max(1);
            let mut sum = [0u64; 4];
            for (c, n) in b {
                for ch in 0..4 {
                    sum[ch] += u64::from(c[ch]) * u64::from(*n);
                }
            }
            [
                (sum[0] / total) as u8,
                (sum[1] / total) as u8,
                (sum[2] / total) as u8,
                (sum[3] / total) as u8,
            ]
        })
        .collect()
}

/// A tile as one DVB subtitle region: 15 colours plus transparent, chosen by median cut over
/// the colours the tile really uses. `None` for a tile without visible pixels.
#[must_use]
pub fn to_region(tile: &Tile) -> Option<Region> {
    if !tile.has_ink() || tile.w == 0 || tile.h == 0 || tile.w > 0xFFFF || tile.h > 0xFFFF {
        return None;
    }
    let mut histogram: HashMap<u32, u32> = HashMap::new();
    for p in tile.rgba.as_chunks::<4>().0 {
        if p[3] >= MIN_ALPHA {
            *histogram
                .entry(u32::from_be_bytes([p[0], p[1], p[2], p[3]]))
                .or_default() += 1;
        }
    }
    let colors: Vec<([u8; 4], u32)> = histogram
        .into_iter()
        .map(|(k, n)| (k.to_be_bytes(), n))
        .collect();
    let mut palette = [Rgba::TRANSPARENT; 16];
    let chosen: Vec<[u8; 4]> = if colors.len() <= 15 {
        let mut c: Vec<[u8; 4]> = colors.iter().map(|(c, _)| *c).collect();
        c.sort_unstable();
        c
    } else {
        let mut c = median_cut(colors, 15);
        c.sort_unstable();
        c.dedup();
        c
    };
    for (i, c) in chosen.iter().enumerate() {
        palette[i + 1] = Rgba::new(c[0], c[1], c[2], c[3]);
    }
    let mut cache: HashMap<u32, u8> = HashMap::new();
    let pixels = tile
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            if p[3] < MIN_ALPHA {
                return 0;
            }
            let key = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            *cache.entry(key).or_insert_with(|| {
                let px = [p[0], p[1], p[2], p[3]];
                chosen
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, c)| distance(px, **c))
                    .map_or(0, |(i, _)| i as u8 + 1)
            })
        })
        .collect();
    Some(Region {
        x: u16::try_from(tile.x.max(0)).ok()?,
        y: u16::try_from(tile.y.max(0)).ok()?,
        width: tile.w as u16,
        height: tile.h as u16,
        pixels,
        palette,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(x: i32, y: i32) -> Offset {
        Offset { x, y }
    }

    #[test]
    fn nine_positions_and_offsets() {
        let c = (1920, 1080);
        let s = (200, 100);
        assert_eq!(place(Position::TopLeft, off(10, 20), c, s), (10, 20));
        assert_eq!(place(Position::TopRight, off(10, 20), c, s), (1710, 20));
        assert_eq!(place(Position::BottomLeft, off(10, 20), c, s), (10, 960));
        assert_eq!(place(Position::BottomRight, off(0, 0), c, s), (1720, 980));
        assert_eq!(place(Position::Center, off(0, 0), c, s), (860, 490));
        assert_eq!(place(Position::Top, off(0, 5), c, s), (860, 5));
        assert_eq!(place(Position::Bottom, off(0, 5), c, s), (860, 975));
        assert_eq!(place(Position::Left, off(7, 0), c, s), (7, 490));
        assert_eq!(place(Position::Right, off(7, 0), c, s), (1713, 490));
    }

    #[test]
    fn expressions_match_the_numbers() {
        // Evaluate the tiny expression language the builder emits: numbers, + - / and brackets.
        fn eval(e: &str, main: i64, over: i64) -> i64 {
            fn expr(t: &[u8], i: &mut usize) -> i64 {
                let mut v = term(t, i);
                while *i < t.len() && (t[*i] == b'+' || t[*i] == b'-') {
                    let op = t[*i];
                    *i += 1;
                    let r = term(t, i);
                    v = if op == b'+' { v + r } else { v - r };
                }
                v
            }
            fn term(t: &[u8], i: &mut usize) -> i64 {
                let mut v = atom(t, i);
                while *i < t.len() && t[*i] == b'/' {
                    *i += 1;
                    v /= atom(t, i);
                }
                v
            }
            fn atom(t: &[u8], i: &mut usize) -> i64 {
                if t[*i] == b'-' {
                    *i += 1;
                    return -atom(t, i);
                }
                if t[*i] == b'(' {
                    *i += 1;
                    let v = expr(t, i);
                    *i += 1; // ')'
                    return v;
                }
                let start = *i;
                while *i < t.len() && t[*i].is_ascii_digit() {
                    *i += 1;
                }
                std::str::from_utf8(&t[start..*i]).unwrap().parse().unwrap()
            }
            let e = e
                .replace("main_w", &main.to_string())
                .replace("main_h", &main.to_string())
                .replace("overlay_w", &over.to_string())
                .replace("overlay_h", &over.to_string());
            let mut i = 0;
            expr(e.as_bytes(), &mut i)
        }
        for position in [
            Position::TopLeft,
            Position::Top,
            Position::TopRight,
            Position::Left,
            Position::Center,
            Position::Right,
            Position::BottomLeft,
            Position::Bottom,
            Position::BottomRight,
        ] {
            for o in [off(0, 0), off(12, 7), off(-5, -9)] {
                let (ex, ey) = place_expr(position, o);
                let (x, y) = place(position, o, (1280, 1280), (200, 200));
                assert_eq!(
                    eval(&ex, 1280, 200),
                    i64::from(x),
                    "{position:?} {o:?} x {ex}"
                );
                assert_eq!(
                    eval(&ey, 1280, 200),
                    i64::from(y),
                    "{position:?} {o:?} y {ey}"
                );
            }
        }
    }

    #[test]
    fn blending_is_over() {
        let mut t = Tile::new(2, 1);
        t.blend(0, 0, [255, 0, 0], 255);
        t.blend(0, 0, [0, 0, 255], 128);
        let p = t.pixel(0, 0);
        assert_eq!(p[3], 255);
        assert!(p[0] > 100 && p[2] > 100, "{p:?}");
        t.blend(1, 0, [10, 20, 30], 100);
        assert_eq!(t.pixel(1, 0), [10, 20, 30, 100]);
        // Outside is ignored.
        t.blend(-1, 0, [1, 1, 1], 255);
        t.blend(2, 0, [1, 1, 1], 255);
    }

    #[test]
    fn few_colours_keep_their_exact_values() {
        let mut t = Tile::new(4, 1);
        t.blend(0, 0, [255, 255, 255], 255);
        t.blend(1, 0, [0, 0, 0], 128);
        t.blend(2, 0, [255, 255, 255], 255);
        let r = to_region(&t).unwrap();
        assert_eq!(r.pixels[3], 0);
        assert_eq!(r.pixels[0], r.pixels[2]);
        assert_ne!(r.pixels[0], r.pixels[1]);
        let used: Vec<Rgba> = [r.pixels[0], r.pixels[1]]
            .iter()
            .map(|&i| r.palette[usize::from(i)])
            .collect();
        assert!(used.contains(&Rgba::new(255, 255, 255, 255)));
        assert!(used.contains(&Rgba::new(0, 0, 0, 128)));
    }

    #[test]
    fn a_gradient_is_reduced_to_fifteen_colours() {
        let mut t = Tile::new(256, 1);
        for x in 0..256 {
            t.blend(x, 0, [200, 200, 200], x.max(8) as u8);
        }
        let r = to_region(&t).unwrap();
        assert!(r.pixels.iter().all(|&p| p <= 15));
        let distinct: std::collections::BTreeSet<u8> = r.pixels.iter().copied().collect();
        assert!(distinct.len() > 8, "{}", distinct.len());
    }

    #[test]
    fn an_empty_tile_has_no_region() {
        assert!(to_region(&Tile::new(10, 10)).is_none());
    }

    #[test]
    fn tiles_fit_into_the_plane() {
        let mut t = Tile::new(50, 20);
        t.x = 90;
        t.y = -5;
        t.fit_into(100, 100);
        assert_eq!((t.x, t.y, t.w, t.h), (50, 0, 50, 20));
        let mut big = Tile::new(300, 20);
        big.fit_into(100, 100);
        assert_eq!((big.x, big.w), (0, 100));
        assert_eq!(big.rgba.len(), 100 * 20 * 4);
    }
}
