//! Restoring diacritics the recognition model cannot read.
//!
//! The ocrs recognition model knows the ASCII letters only: `é` comes out as `e`, `ü` as
//! `u`, `ß` as `B`. Subtitle text is clean enough to put them back by looking at the
//! picture: for every recognised letter, the ink components that sit above its body (or,
//! for `c`, below the baseline) are classified by shape:
//!
//! - two small marks side by side: a dieresis (`ë`, `ï`, `ü`, ...);
//! - one elongated stroke rising to the right: acute (`é`); falling: grave (`è`);
//! - one wide mark peaking in the middle: circumflex (`ê`); with a dip: caron (`č`);
//!   otherwise wide and flat: tilde (`ñ`);
//! - ink below the baseline under a `c`: cedilla (`ç`).
//!
//! A single round dot over `i` or `j` is their normal dot. `B` directly after a lowercase
//! letter becomes `ß` (no word in the supported languages has a capital B there).

use crate::preprocess::{GreyImage, STRETCH};

/// Line images are stretched horizontally; shapes are judged in the original proportions.
const ASPECT: f64 = STRETCH as f64;

/// One recognised character with its horizontal extent in the line image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharBox {
    /// The character.
    pub c: char,
    /// Left edge (inclusive).
    pub x0: i32,
    /// Right edge (inclusive).
    pub x1: i32,
}

#[derive(Debug, Clone, Default)]
struct Component {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
    area: usize,
    sx: f64,
    sy: f64,
    sxx: f64,
    syy: f64,
    sxy: f64,
    /// Topmost ink row per column, from `left`.
    tops: Vec<usize>,
    /// The pixels (indices into the image).
    pixels: Vec<usize>,
}

impl Component {
    fn width(&self) -> usize {
        self.right - self.left + 1
    }

    fn height(&self) -> usize {
        self.bottom - self.top + 1
    }

    fn centre_x(&self) -> f64 {
        self.sx / self.area as f64
    }

    /// Correlation of x and y (negative: rising to the right, as image y grows downwards).
    fn correlation(&self) -> f64 {
        let n = self.area as f64;
        let mx = self.sx / n;
        let my = self.sy / n;
        let vxx = (self.sxx / n - mx * mx).max(1e-6);
        let vyy = (self.syy / n - my * my).max(1e-6);
        (self.sxy / n - mx * my) / (vxx * vyy).sqrt()
    }

    /// Covariance of x and y (image y grows downwards) and the elongation (ratio of the
    /// principal axes).
    fn shape(&self) -> (f64, f64) {
        let n = self.area as f64;
        let mx = self.sx / n;
        let my = self.sy / n;
        let vxx = (self.sxx / n - mx * mx) / (ASPECT * ASPECT);
        let vyy = self.syy / n - my * my;
        let vxy = (self.sxy / n - mx * my) / ASPECT;
        let tr = vxx + vyy;
        let det = vxx * vyy - vxy * vxy;
        let disc = (tr * tr / 4.0 - det).max(0.0).sqrt();
        let l1 = tr / 2.0 + disc;
        let l2 = (tr / 2.0 - disc).max(1e-3);
        (vxy, (l1 / l2).sqrt())
    }
}

/// Connected ink components (8-neighbourhood).
fn components(img: &GreyImage) -> Vec<Component> {
    let (w, h) = (img.width, img.height);
    let mut label = vec![usize::MAX; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if label[start] != usize::MAX || img.data[start] >= 128 {
            continue;
        }
        let id = out.len();
        let mut c = Component {
            left: usize::MAX,
            top: usize::MAX,
            ..Component::default()
        };
        let mut pixels = Vec::new();
        label[start] = id;
        stack.push(start);
        while let Some(p) = stack.pop() {
            let (x, y) = (p % w, p / w);
            pixels.push((x, y));
            c.left = c.left.min(x);
            c.right = c.right.max(x);
            c.top = c.top.min(y);
            c.bottom = c.bottom.max(y);
            c.area += 1;
            let (fx, fy) = (x as f64, y as f64);
            c.sx += fx;
            c.sy += fy;
            c.sxx += fx * fx;
            c.syy += fy * fy;
            c.sxy += fx * fy;
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    let nx = x as i64 + dx;
                    let ny = y as i64 + dy;
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let q = ny as usize * w + nx as usize;
                    if label[q] == usize::MAX && img.data[q] < 128 {
                        label[q] = id;
                        stack.push(q);
                    }
                }
            }
        }
        c.tops = vec![usize::MAX; c.width()];
        for &(x, y) in &pixels {
            let t = &mut c.tops[x - c.left];
            *t = (*t).min(y);
        }
        c.pixels = pixels.iter().map(|&(x, y)| y * w + x).collect();
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Acute,
    Grave,
    Circumflex,
    Caron,
    Tilde,
    Dieresis,
    Cedilla,
}

fn compose(c: char, mark: Mark) -> Option<char> {
    let table: &[(char, char)] = match mark {
        Mark::Acute => &[
            ('a', 'á'),
            ('e', 'é'),
            ('i', 'í'),
            ('o', 'ó'),
            ('u', 'ú'),
            ('y', 'ý'),
            ('A', 'Á'),
            ('E', 'É'),
            ('I', 'Í'),
            ('O', 'Ó'),
            ('U', 'Ú'),
            ('Y', 'Ý'),
        ],
        Mark::Grave => &[
            ('a', 'à'),
            ('e', 'è'),
            ('i', 'ì'),
            ('o', 'ò'),
            ('u', 'ù'),
            ('A', 'À'),
            ('E', 'È'),
            ('I', 'Ì'),
            ('O', 'Ò'),
            ('U', 'Ù'),
        ],
        Mark::Circumflex => &[
            ('a', 'â'),
            ('e', 'ê'),
            ('i', 'î'),
            ('o', 'ô'),
            ('u', 'û'),
            ('A', 'Â'),
            ('E', 'Ê'),
            ('I', 'Î'),
            ('O', 'Ô'),
            ('U', 'Û'),
        ],
        Mark::Caron => &[
            ('c', 'č'),
            ('s', 'š'),
            ('z', 'ž'),
            ('e', 'ě'),
            ('r', 'ř'),
            ('n', 'ň'),
            ('C', 'Č'),
            ('S', 'Š'),
            ('Z', 'Ž'),
        ],
        Mark::Tilde => &[
            ('a', 'ã'),
            ('n', 'ñ'),
            ('o', 'õ'),
            ('N', 'Ñ'),
            ('A', 'Ã'),
            ('O', 'Õ'),
        ],
        Mark::Dieresis => &[
            ('a', 'ä'),
            ('e', 'ë'),
            ('i', 'ï'),
            ('o', 'ö'),
            ('u', 'ü'),
            ('y', 'ÿ'),
            ('A', 'Ä'),
            ('E', 'Ë'),
            ('I', 'Ï'),
            ('O', 'Ö'),
            ('U', 'Ü'),
        ],
        Mark::Cedilla => &[('c', 'ç'), ('C', 'Ç')],
    };
    table.iter().find(|(b, _)| *b == c).map(|(_, a)| *a)
}

/// Whether a letter can carry a mark above (the base letters of the tables).
fn takes_mark(c: char) -> bool {
    "aeiouyncszrAEIOUYNCSZj".contains(c)
}

fn classify(marks: &[&Component]) -> Option<Mark> {
    match marks {
        [a, b] => {
            let overlap = a.bottom.min(b.bottom) as i64 - a.top.max(b.top) as i64;
            let small = |c: &Component| c.width() <= c.height() * 3;
            (overlap >= 0 && small(a) && small(b)).then_some(Mark::Dieresis)
        }
        [m] => {
            let (w, h) = (m.width() as f64 / ASPECT, m.height() as f64);
            let (_, elongation) = m.shape();
            let fill = m.area as f64 / (m.width() * m.height()) as f64;
            if fill > 0.6 && m.correlation().abs() < 0.3 && w < h * 1.6 {
                // A dot (of i or j; elsewhere not a mark we know).
                return None;
            }
            let third = m.tops.len() / 3;
            if third > 0 && w >= h * 1.3 {
                let min_of = |s: &[usize]| s.iter().copied().min().unwrap_or(usize::MAX);
                let quarter = (m.tops.len() / 8).max(1);
                let left = min_of(&m.tops[..quarter]);
                let right = min_of(&m.tops[m.tops.len() - quarter..]);
                let mid = min_of(&m.tops[third..m.tops.len() - third]);
                let tol = (h * 0.25).max(1.0) as usize;
                if mid + tol <= left.min(right) {
                    return Some(Mark::Circumflex);
                }
                if mid >= left.max(right) + tol {
                    return Some(Mark::Caron);
                }
            }
            if m.correlation().abs() < 0.3 && fill > 0.45 && elongation < 2.5 {
                // A dot (of i or j; elsewhere not a mark we know).
                return None;
            }
            if w >= h * 1.5 && m.correlation().abs() < 0.3 {
                return Some(Mark::Tilde);
            }
            if m.correlation() < 0.0 {
                Some(Mark::Acute)
            } else {
                Some(Mark::Grave)
            }
        }
        _ => None,
    }
}

/// Whether a component is a round dot (the dot of `i` or `j`, or one dot of a dieresis).
fn is_dot(c: &Component) -> bool {
    let fill = c.area as f64 / (c.width() * c.height()) as f64;
    fill > 0.65
        && c.shape().1 < 2.0
        && c.correlation().abs() < 0.3
        && (c.width() as f64) < c.height() as f64 * 2.0 * ASPECT
}

/// The index (in `big`) of the letter glyph a mark belongs to: the glyph below it that is
/// horizontally nearest (overlapping counts as distance 0, ties go to the larger overlap).
fn nearest_base(m: &Component, big: &[&Component]) -> Option<usize> {
    big.iter()
        .enumerate()
        // A mark floats: at least one empty row between it and the letter (a fragment
        // touching a glyph, like the top of a `t`, is part of it).
        .filter(|(_, b)| m.bottom + 2 <= b.top && m.top + b.height() >= b.top)
        .map(|(k, b)| {
            let overlap = m.right.min(b.right) as i64 - m.left.max(b.left) as i64 + 1;
            (k, (-overlap).max(0), overlap)
        })
        .filter(|(_, gap, _)| *gap <= m.width() as i64)
        .min_by_key(|(_, gap, overlap)| (*gap, -*overlap))
        .map(|(k, _, _)| k)
}

/// The line image without its diacritics, for the recogniser: marks above a letter body
/// (accents, both dots of a dieresis) are erased; single dots (`i`, `j`), apostrophes and
/// quotes beside the letters stay. The recogniser then reads the base letters, and
/// [`restore`] puts the marks back from the original image.
#[must_use]
pub fn strip_marks(img: &GreyImage) -> GreyImage {
    let comps: Vec<Component> = components(img)
        .into_iter()
        .filter(|c| c.area >= 3)
        .collect();
    let tallest = comps.iter().map(Component::height).max().unwrap_or(0);
    let mut out = img.clone();
    if tallest == 0 {
        return out;
    }
    let is_big = |c: &Component| c.height() * 100 >= tallest * 40;
    let big: Vec<&Component> = comps.iter().filter(|c| is_big(c)).collect();
    let baseline = median(big.iter().map(|c| c.bottom).collect()).unwrap_or(img.height);
    let mut labels = vec![usize::MAX; img.data.len()];
    for (i, c) in comps.iter().enumerate() {
        for &p in &c.pixels {
            labels[p] = i;
        }
    }
    let label_of = |p: usize| (labels[p] != usize::MAX).then_some(labels[p]);
    for (i, m) in comps.iter().enumerate() {
        if is_big(m) {
            continue;
        }
        let overlaps = |b: &Component| {
            let overlap = m.right.min(b.right) as i64 - m.left.max(b.left) as i64 + 1;
            overlap * 10 >= m.width() as i64 * 6
        };
        // A separate cedilla: under a letter that ends on the baseline.
        let cedilla = big
            .iter()
            .any(|b| overlaps(b) && m.top + 2 >= b.bottom && b.bottom.abs_diff(baseline) <= 2);
        // Above a letter body, mostly overlapping it horizontally.
        let below = big.iter().find(|b| overlaps(b) && m.bottom < b.top);
        if !cedilla {
            let Some(base) = below else { continue };
            if m.top + base.height() < base.top {
                continue; // far above: not a mark of this letter
            }
        }
        if is_dot(m) {
            // A dot with a partner at the same height is a dieresis; alone it is the dot
            // of i or j.
            let base = nearest_base(m, &big);
            let partner = comps.iter().enumerate().any(|(k, o)| {
                k != i
                    && !is_big(o)
                    && is_dot(o)
                    && base.is_some()
                    && o.area * 2 >= m.area
                    && m.area * 2 >= o.area
                    && nearest_base(o, &big) == base
                    && o.bottom.min(m.bottom) as i64 - o.top.max(m.top) as i64 >= 0
                    && (o.centre_x() - m.centre_x()).abs() < (m.width() as f64) * 4.0
            });
            if !partner {
                continue;
            }
        }
        // Erase the mark with its anti-aliased edge, sparing the pixels of other glyphs.
        let w = img.width;
        let (x0, x1) = (m.left.saturating_sub(3), (m.right + 3).min(w - 1));
        let (y0, y1) = (m.top.saturating_sub(3), (m.bottom + 3).min(img.height - 1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = y * w + x;
                if label_of(p) == Some(i) || (img.data[p] >= 128 && label_of(p).is_none()) {
                    out.data[p] = 255;
                }
            }
        }
    }
    out
}

fn median(mut v: Vec<usize>) -> Option<usize> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[v.len() / 2])
}

/// Puts the diacritics back into the recognised characters of one line image.
#[must_use]
pub fn restore(img: &GreyImage, chars: &[CharBox]) -> String {
    let comps: Vec<Component> = components(img)
        .into_iter()
        .filter(|c| c.area >= 3)
        .collect();
    let tallest = comps.iter().map(Component::height).max().unwrap_or(0);
    if tallest == 0 {
        return chars.iter().map(|c| c.c).collect();
    }
    let is_big = |c: &Component| c.height() * 100 >= tallest * 40;
    let big: Vec<&Component> = comps.iter().filter(|c| is_big(c)).collect();
    let baseline = median(big.iter().map(|c| c.bottom).collect()).unwrap_or(img.height);
    let body_h = median(big.iter().map(|c| c.height()).collect()).unwrap_or(tallest);

    let letters: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| c.c.is_alphabetic())
        .map(|(i, _)| i)
        .collect();
    let char_centre = |i: usize| f64::from(chars[i].x0 + chars[i].x1) / 2.0;
    // The top of the big component nearest to a character's centre (its own glyph).
    let own_top = |i: usize| -> Option<usize> {
        let cx = char_centre(i);
        let half = f64::from((chars[i].x1 - chars[i].x0).max(2)) / 2.0 + 2.0;
        big.iter()
            .filter(|c| (c.centre_x() - cx).abs() <= half)
            .min_by(|a, b| {
                (a.centre_x() - cx)
                    .abs()
                    .total_cmp(&(b.centre_x() - cx).abs())
            })
            .map(|c| c.top)
    };
    // Small components above the letters are mark candidates. Each belongs to the letter
    // glyph right below it, and that glyph to the recognised character nearest to it.
    let mut assigned: Vec<Vec<(&Component, usize)>> = vec![Vec::new(); chars.len()];
    for c in comps.iter().filter(|c| !is_big(c)) {
        if c.bottom + body_h / 3 > baseline {
            continue; // not above the letters (punctuation on the baseline, cedillas)
        }
        let Some(base_idx) = nearest_base(c, &big) else {
            continue;
        };
        let base = big[base_idx];
        let bx = base.centre_x();
        let Some(&best) = letters.iter().min_by(|&&a, &&b| {
            (char_centre(a) - bx)
                .abs()
                .total_cmp(&(char_centre(b) - bx).abs())
        }) else {
            continue;
        };
        let ch = chars[best];
        let slack = f64::from((ch.x1 - ch.x0).max(2)) * 0.5 + 2.0;
        if bx < f64::from(ch.x0) - slack || bx > f64::from(ch.x1) + slack {
            continue;
        }
        assigned[best].push((c, base_idx));
    }

    // Letters that look the same in both cases differ only in height: compare the top
    // of the letter with the x-height and the cap height of the line.
    let tops_of = |set: &str| {
        median(
            chars
                .iter()
                .enumerate()
                .filter(|(_, c)| set.contains(c.c))
                .filter_map(|(i, _)| own_top(i))
                .collect(),
        )
    };
    let x_top = tops_of("aemnr");
    let cap_top = tops_of("ABDEFGHKLMNPRTbdhkl");

    let mut out = String::with_capacity(chars.len() + 4);
    for (i, ch) in chars.iter().enumerate() {
        let mut c = ch.c;
        if "cosuvwxzCOSUVWXZ".contains(c)
            && let (Some(x), Some(cap), Some(top)) = (x_top, cap_top, own_top(i))
            && x > cap + 2
        {
            let upper = top.abs_diff(cap) < top.abs_diff(x);
            c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
        }
        if takes_mark(c) {
            // Two marks count only when they sit on the same glyph (the dots of "ij"
            // are not a dieresis).
            let same_base = assigned[i].windows(2).all(|w| w[0].1 == w[1].1);
            let marks: Vec<&Component> = if same_base {
                assigned[i].iter().map(|(m, _)| *m).collect()
            } else {
                Vec::new()
            };
            let marks = &marks;
            let mark = match (c, marks.len()) {
                ('i' | 'j', 1) => classify(marks).filter(|m| *m != Mark::Dieresis),
                (_, 1 | 2) => classify(marks),
                _ => None,
            };
            if let Some(m) = mark
                && let Some(a) = compose(c, m)
            {
                c = a;
            }
        }
        // The recogniser reads ç as an unknown glyph and Ç as G: with ink below the
        // baseline, inside a word (ç) or anywhere (Ç), they are the cedilla letters.
        let inside_word = out.chars().last().is_some_and(char::is_alphabetic)
            && chars.get(i + 1).is_some_and(|n| n.c.is_alphabetic());
        let word_start = !out.chars().last().is_some_and(char::is_alphabetic)
            && chars.get(i + 1).is_some_and(|n| n.c.is_alphabetic());
        if (c == '?' && (inside_word || word_start)) || c == 'G' {
            let probe = if c == 'G' || !inside_word { 'C' } else { 'c' };
            let (x0, x1) = (
                ch.x0.max(0) as usize,
                (ch.x1.max(0) as usize).min(img.width - 1),
            );
            let depth = (body_h / 6).max(2);
            if (baseline + depth..img.height).any(|y| (x0..=x1).any(|x| img.ink(x, y))) {
                c = probe;
            }
        }
        if matches!(c, 'c' | 'C') {
            // Ink below the baseline under the letter: a cedilla.
            let (x0, x1) = (
                ch.x0.max(0) as usize,
                (ch.x1.max(0) as usize).min(img.width - 1),
            );
            let depth = (body_h / 6).max(2);
            let below = (baseline + depth..img.height).any(|y| (x0..=x1).any(|x| img.ink(x, y)));
            if below && let Some(a) = compose(c, Mark::Cedilla) {
                c = a;
            }
        }
        // ß is read as B, S, 8 or an unknown glyph: a tall such glyph right after a
        // lowercase letter, inside a word, is ß.
        let next_ok = chars
            .get(i + 1)
            .is_none_or(|n| n.c.is_alphabetic() || !n.c.is_alphanumeric());
        let tall = match (x_top, cap_top, own_top(i)) {
            (Some(x), Some(cap), Some(top)) if x > cap + 2 => top.abs_diff(cap) < top.abs_diff(x),
            _ => true,
        };
        if matches!(c, 'B' | 'S' | '8' | '?' | '$')
            && out.chars().last().is_some_and(char::is_lowercase)
            && next_ok
            && tall
            && (c != '?' || chars.get(i + 1).is_some_and(|n| n.c.is_alphabetic()))
        {
            c = 'ß';
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Canvas(GreyImage);

    impl Canvas {
        fn new() -> Self {
            Self(GreyImage::white(200, 60))
        }
        fn fill(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    self.0.data[y * 200 + x] = 0;
                }
            }
        }
        /// A thick line from (x0, y0) to (x1, y1).
        fn line(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
            for i in 0..=40 {
                let t = f64::from(i) / 40.0;
                let x = (x0 + (x1 - x0) * t) as usize;
                let y = (y0 + (y1 - y0) * t) as usize;
                self.fill(x, y, x + 1, y + 1);
            }
        }
        /// A lowercase letter body (x-height 20, baseline 45) at x.
        fn body(&mut self, x: usize) {
            self.fill(x, 25, x + 13, 45);
        }
        /// A capital-height letter (no marks).
        fn tall(&mut self, x: usize) {
            self.fill(x, 15, x + 13, 45);
        }
    }

    fn cb(c: char, x: i32) -> CharBox {
        CharBox {
            c,
            x0: x,
            x1: x + 13,
        }
    }

    #[test]
    fn acute_grave_dieresis_circumflex() {
        let mut k = Canvas::new();
        k.tall(5); // "H"
        k.body(25);
        k.line(30.0, 21.0, 36.0, 13.0); // acute over e
        k.body(45);
        k.line(48.0, 13.0, 54.0, 21.0); // grave over e
        k.body(65);
        k.fill(67, 17, 69, 20); // dieresis
        k.fill(75, 17, 77, 20);
        k.fill(85, 25, 103, 45); // "o", stretched like the line images
        k.line(85.0, 21.0, 93.0, 14.0); // circumflex
        k.line(93.0, 14.0, 101.0, 21.0);
        k.tall(110); // "l"
        let chars = [
            cb('H', 5),
            cb('e', 25),
            cb('e', 45),
            cb('u', 65),
            CharBox {
                c: 'o',
                x0: 85,
                x1: 103,
            },
            cb('l', 110),
        ];
        assert_eq!(restore(&k.0, &chars), "Héèüôl");
    }

    #[test]
    fn i_dot_stays_and_i_dieresis() {
        let mut k = Canvas::new();
        k.fill(10, 25, 13, 45); // i stem
        k.fill(10, 18, 13, 21); // dot
        k.fill(30, 25, 33, 45); // i stem
        k.fill(27, 18, 29, 21); // two dots
        k.fill(34, 18, 36, 21);
        k.tall(50);
        let chars = [
            CharBox {
                c: 'i',
                x0: 10,
                x1: 13,
            },
            CharBox {
                c: 'i',
                x0: 29,
                x1: 34,
            },
            cb('k', 50),
        ];
        assert_eq!(restore(&k.0, &chars), "iïk");
    }

    #[test]
    fn cedilla_and_eszett() {
        let mut k = Canvas::new();
        k.tall(5);
        k.body(25);
        k.fill(31, 46, 33, 52); // tail under c
        k.body(45);
        let chars = [cb('F', 5), cb('c', 25), cb('a', 45)];
        assert_eq!(restore(&k.0, &chars), "Fça");
        let mut k = Canvas::new();
        k.body(5);
        k.tall(25);
        k.body(45);
        let chars = [cb('a', 5), cb('B', 25), cb('e', 45)];
        assert_eq!(restore(&k.0, &chars), "aße");
        let chars = [cb(' ', 5), cb('B', 25), cb('e', 45)];
        assert_eq!(restore(&k.0, &chars), " Be");
    }

    #[test]
    fn case_from_height() {
        let mut k = Canvas::new();
        k.tall(5); // "W" read as "w"
        k.body(25); // i-like body as "a" (x-height reference)
        k.tall(45); // "d" (cap reference)
        k.body(65); // "w" read as "W"
        let chars = [cb('w', 5), cb('a', 25), cb('d', 45), cb('W', 65)];
        assert_eq!(restore(&k.0, &chars), "Wadw");
    }

    #[test]
    fn marks_are_stripped_dots_kept() {
        let mut k = Canvas::new();
        k.body(25);
        k.line(30.0, 21.0, 36.0, 13.0); // acute over e
        k.fill(50, 25, 53, 45); // i stem
        k.fill(50, 18, 53, 21); // dot
        k.body(65);
        k.fill(67, 17, 69, 20); // dieresis
        k.fill(75, 17, 77, 20);
        k.fill(90, 15, 91, 21); // apostrophe beside a letter
        k.tall(95);
        let s = strip_marks(&k.0);
        assert!(!s.ink(33, 17), "acute erased");
        assert!(s.ink(51, 19), "i dot kept");
        assert!(!s.ink(68, 18) && !s.ink(76, 18), "dieresis erased");
        assert!(s.ink(90, 18), "apostrophe kept");
        assert!(s.ink(30, 30), "letters kept");
    }

    #[test]
    fn punctuation_untouched() {
        let mut k = Canvas::new();
        k.body(5);
        k.fill(25, 42, 27, 45); // full stop
        let chars = [
            cb('e', 5),
            CharBox {
                c: '.',
                x0: 25,
                x1: 27,
            },
        ];
        assert_eq!(restore(&k.0, &chars), "e.");
    }
}
