//! Bitsliced CSA stream cipher: 64 independent stream ciphers (one per packet) run in
//! parallel, bit `l` of every `u64` belonging to lane `l`.
//!
//! The stream cipher is the expensive half of CSA (four clocks per keystream byte, seven
//! S-box lookups per clock). Bitsliced, a clock is a few hundred word operations for all
//! 64 lanes together. The S-boxes are evaluated through their algebraic normal form, which
//! is derived from the published tables at compile time, so no hand-made circuit has to be
//! trusted. Each lane may have its own key and its own initialisation vector.

use crate::tables::{EXTRA_B_INPUTS, STREAM_SBOX_ANF, STREAM_SBOX_INPUTS};

/// Number of lanes (packets) processed together.
pub(crate) const LANES: usize = 64;

type Nibble = [u64; 4];

/// Transposes a 64x64 bit matrix in place: afterwards bit `c` of word `r` is what bit `r`
/// of word `c` was.
pub(crate) fn transpose64(m: &mut [u64; 64]) {
    let mut width = 32;
    let mut mask: u64 = 0x0000_0000_FFFF_FFFF;
    while width != 0 {
        let mut k = 0;
        while k < 64 {
            for i in k..k + width {
                let t = ((m[i] >> width) ^ m[i + width]) & mask;
                m[i] ^= t << width;
                m[i + width] ^= t;
            }
            k += 2 * width;
        }
        width >>= 1;
        mask ^= mask << width;
    }
}

/// Clocks between two re-bases of the shift register window.
const RUN: usize = 54;

/// 64 stream ciphers in bitsliced form.
///
/// The shift registers A and B live in a sliding window: nibble `n` of the literature is at
/// index `base + n - 1`, and a clock writes the new nibble 1 at `base - 1` and decrements
/// `base` instead of moving ten nibbles. Every `RUN` clocks the live nibbles are copied back
/// to the top. `[bit]` within a nibble is the bit position.
pub(crate) struct BitslicedStream {
    a: [Nibble; RUN + 10],
    b: [Nibble; RUN + 10],
    base: usize,
    x: Nibble,
    y: Nibble,
    z: Nibble,
    d: Nibble,
    e: Nibble,
    f: Nibble,
    p: u64,
    q: u64,
    r: u64,
}

/// Expands the evaluation of one S-box over the monomial indices `1..32`, with every index a
/// literal so that the monomial products and the ANF coefficient tests fold at compile
/// time (a loop is not reliably unrolled on every target).
macro_rules! eval_anf {
    ($x:ident, $hi_anf:ident, $lo_anf:ident; $($m:literal)*) => {{
        let mut mono = [0u64; 32];
        mono[0] = !0;
        let mut hi = if $hi_anf & 1 == 1 { !0u64 } else { 0 };
        let mut lo = if $lo_anf & 1 == 1 { !0u64 } else { 0 };
        $(
            {
                let top = 31 - ($m as u32).leading_zeros();
                mono[$m] = mono[$m ^ (1usize << top)] & $x[top as usize];
                if ($hi_anf >> $m) & 1 == 1 {
                    hi ^= mono[$m];
                }
                if ($lo_anf >> $m) & 1 == 1 {
                    lo ^= mono[$m];
                }
            }
        )*
        (hi, lo)
    }};
}

/// Evaluates both output bits of stream S-box `S` for 64 lanes.
#[inline(always)]
fn sbox<const S: usize>(a: &[Nibble; 10]) -> (u64, u64) {
    let mut x = [0u64; 5];
    for (k, &(nibble, bit)) in STREAM_SBOX_INPUTS[S].iter().enumerate() {
        // The first listed input is the most significant bit of the S-box index.
        x[4 - k] = a[nibble - 1][bit as usize];
    }
    let hi_anf = const { STREAM_SBOX_ANF[S][0] };
    let lo_anf = const { STREAM_SBOX_ANF[S][1] };
    eval_anf!(x, hi_anf, lo_anf;
        1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31)
}

impl BitslicedStream {
    /// Loads one control word per lane (`cws[l]` = little-endian control word of lane `l`).
    pub(crate) fn new(cws: &[u64; LANES]) -> Self {
        let mut planes = *cws;
        transpose64(&mut planes);
        // planes[8 * byte + bit] = that bit of control word byte `byte`, for all lanes.
        let mut a = [[0u64; 4]; RUN + 10];
        let mut b = [[0u64; 4]; RUN + 10];
        for i in 0..4 {
            for bit in 0..4 {
                a[RUN + 2 * i][bit] = planes[8 * i + 4 + bit];
                a[RUN + 2 * i + 1][bit] = planes[8 * i + bit];
                b[RUN + 2 * i][bit] = planes[8 * (4 + i) + 4 + bit];
                b[RUN + 2 * i + 1][bit] = planes[8 * (4 + i) + bit];
            }
        }
        planes.fill(0);
        Self {
            a,
            b,
            base: RUN,
            x: [0; 4],
            y: [0; 4],
            z: [0; 4],
            d: [0; 4],
            e: [0; 4],
            f: [0; 4],
            p: 0,
            q: 0,
            r: 0,
        }
    }

    /// One clock for all lanes. During initialisation `input` holds the nibbles mixed into
    /// A and B. Returns the two keystream bit planes (high, low).
    #[inline(never)]
    fn clock(&mut self, input: Option<(&Nibble, &Nibble)>) -> (u64, u64) {
        if self.base == 0 {
            self.a.copy_within(0..10, RUN);
            self.b.copy_within(0..10, RUN);
            self.base = RUN;
        }
        let base = self.base;
        let a = self.a[base..].first_chunk::<10>().expect("window holds A");
        let b = self.b[base..].first_chunk::<10>().expect("window holds B");
        let s = [
            sbox::<0>(a),
            sbox::<1>(a),
            sbox::<2>(a),
            sbox::<3>(a),
            sbox::<4>(a),
            sbox::<5>(a),
            sbox::<6>(a),
        ];

        let mut extra = [0u64; 4];
        for (k, inputs) in EXTRA_B_INPUTS.iter().enumerate() {
            let mut v = 0u64;
            for &(nibble, bit) in inputs {
                v ^= b[nibble - 1][bit as usize];
            }
            extra[3 - k] = v;
        }

        let mut next_a1 = [0u64; 4];
        let mut next_b1 = [0u64; 4];
        for i in 0..4 {
            next_a1[i] = a[9][i] ^ self.x[i];
            next_b1[i] = b[6][i] ^ b[9][i] ^ self.y[i];
        }
        if let Some((in_a, in_b)) = input {
            for i in 0..4 {
                next_a1[i] ^= self.d[i] ^ in_a[i];
                next_b1[i] ^= in_b[i];
            }
        }
        // Rotate B1 left by one bit in the lanes where p is set.
        let p = self.p;
        let rotated = [next_b1[3], next_b1[0], next_b1[1], next_b1[2]];
        for i in 0..4 {
            next_b1[i] = (next_b1[i] & !p) | (rotated[i] & p);
        }

        let mut d = [0u64; 4];
        for i in 0..4 {
            d[i] = self.e[i] ^ self.z[i] ^ extra[i];
        }

        // F becomes Z + E + r (with r the carry) where q is set, else E.
        let q = self.q;
        let mut carry = self.r;
        let mut f = [0u64; 4];
        for i in 0..4 {
            let (zi, ei) = (self.z[i], self.e[i]);
            let half = zi ^ ei;
            let sum = half ^ carry;
            carry = (zi & ei) | (carry & half);
            f[i] = (sum & q) | (ei & !q);
        }
        self.r = (carry & q) | (self.r & !q);
        self.e = self.f;
        self.f = f;
        self.d = d;

        self.base = base - 1;
        self.a[base - 1] = next_a1;
        self.b[base - 1] = next_b1;

        let (s1, s2, s3, s4, s5, s6, s7) = (s[0], s[1], s[2], s[3], s[4], s[5], s[6]);
        // Each pair is (high bit, low bit) of the S-box output.
        self.x = [s1.0, s2.0, s3.1, s4.1];
        self.y = [s3.0, s4.0, s5.1, s6.1];
        self.z = [s5.0, s6.0, s1.1, s2.1];
        self.p = s7.0;
        self.q = s7.1;

        (d[3] ^ d[2], d[1] ^ d[0])
    }

    /// Initialisation with one 8-byte IV per lane (`ivs[l]` little-endian).
    pub(crate) fn init(&mut self, ivs: &[u64; LANES]) {
        let mut planes = *ivs;
        transpose64(&mut planes);
        for byte in 0..8 {
            let lo: Nibble = [
                planes[8 * byte],
                planes[8 * byte + 1],
                planes[8 * byte + 2],
                planes[8 * byte + 3],
            ];
            let hi: Nibble = [
                planes[8 * byte + 4],
                planes[8 * byte + 5],
                planes[8 * byte + 6],
                planes[8 * byte + 7],
            ];
            self.clock(Some((&hi, &lo)));
            self.clock(Some((&lo, &hi)));
            self.clock(Some((&hi, &lo)));
            self.clock(Some((&lo, &hi)));
        }
    }

    /// The next 8 keystream bytes of every lane (`out[l]` little-endian).
    pub(crate) fn next_block(&mut self, out: &mut [u64; LANES]) {
        for byte in 0..8 {
            for j in 0..4 {
                let (hi, lo) = self.clock(None);
                out[8 * byte + 7 - 2 * j] = hi;
                out[8 * byte + 6 - 2 * j] = lo;
            }
        }
        transpose64(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xorshift(x: &mut u64) -> u64 {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        *x
    }

    #[test]
    #[allow(clippy::needless_range_loop)]
    fn transpose_matches_naive() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut m = [0u64; 64];
        for w in &mut m {
            *w = xorshift(&mut seed);
        }
        let orig = m;
        transpose64(&mut m);
        for r in 0..64 {
            for c in 0..64 {
                assert_eq!((m[r] >> c) & 1, (orig[c] >> r) & 1, "r {r} c {c}");
            }
        }
        transpose64(&mut m);
        assert_eq!(m, orig);
    }
}
