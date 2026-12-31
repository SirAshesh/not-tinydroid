//! ASTC, the small textures of newer phones, for graphics cards that do not know them (most of those in PCs): blocks of 16
//! bytes for 4x4 to 12x12 pixels become plain pixels. Only what is in colours of eight bits; anything else is magenta, as in
//! the specification.

/// Width and height of the blocks of a format, and whether its colours are sRGB
#[inline(always)]
pub fn shape(f: u32) -> Option<(usize, usize, bool)> {
    const S: [(usize, usize); 14] = [(4, 4), (5, 4), (5, 5), (6, 5), (6, 6), (8, 5), (8, 6), (8, 8), (10, 5), (10, 6), (10, 8), (10, 10), (12, 10), (12, 12)];
    let k = f.checked_sub(0x93b0)?;
    S.get(k as usize & 31).filter(|_| k < 64).map(|s| (s.0, s.1, k >= 32))
}
/// Bytes of a picture
#[inline(always)]
pub fn size(f: u32, w: usize, h: usize) -> usize { shape(f).map_or(0, |(bw, bh, _)| w.div_ceil(bw) * h.div_ceil(bh) * 16) }

/// Numbers of these ranges: how many there are, bits, whether a third or a fifth comes with them
const RANGE: [(u32, u32, u8); 21] = [(2, 1, 0), (3, 0, 3), (4, 2, 0), (5, 0, 5), (6, 1, 3), (8, 3, 0), (10, 1, 5), (12, 2, 3), (16, 4, 0), (20, 2, 5), (24, 3, 3), (32, 5, 0), (40, 3, 5), (48, 4, 3), (64, 6, 0), (80, 4, 5), (96, 5, 3), (128, 7, 0), (160, 5, 5), (192, 6, 3), (256, 8, 0)];
/// Bits that `n` numbers of a range take
#[inline(always)]
fn bits(r: usize, n: u32) -> u32 { let (_, b, k) = RANGE[r]; b * n + match k { 3 => (8 * n).div_ceil(5), 5 => (7 * n).div_ceil(3), _ => 0 } }
/// The numbers themselves: the bits of each, and its third or fifth
#[inline]
fn numbers(src: u128, r: usize, n: usize, out: &mut [(u8, u8)]) {
    let (_, b, k) = RANGE[r];
    // what lies behind the last one counts as zero
    let len = bits(r, n as u32);
    let src = if len >= 128 { src } else { src & ((1u128 << len) - 1) };
    if k == 0 {
        // Fast path for pure binary integer ranges (most common in 4x4/6x6/8x8 textures)
        let mask = (1u32 << b) - 1;
        let mut s = src;
        for slot in &mut out[..n] {
            *slot = ((s as u32 & mask) as u8, 0);
            s >>= b;
        }
        return;
    }
    let mut at = 0u32;
    let mut take = |nb: u32| -> u32 {
        if nb == 0 || at >= 128 { return 0; }
        let v = (src >> at) as u32 & ((1u32 << nb) - 1);
        at += nb;
        v
    };
    let mut i = 0;
    if k == 3 {
        while i < n {
            let m0 = take(b); let mut t = take(2);
            let m1 = take(b); t |= take(2) << 2;
            let m2 = take(b); t |= take(1) << 4;
            let m3 = take(b); t |= take(2) << 5;
            let m4 = take(b); t |= take(1) << 7;
            let (c, t4, t3) = if t >> 2 & 7 == 7 { ((t >> 5 & 7) << 2 | t & 3, 2, 2) } else if t >> 5 & 3 == 3 { (t & 31, 2, t >> 7 & 1) } else { (t & 31, t >> 7 & 1, t >> 5 & 3) };
            let (t2, t1, t0) = if c & 3 == 3 { (2, c >> 4 & 1, (c >> 3 & 1) << 1 | (c >> 2 & 1) & !(c >> 3 & 1)) } else if c >> 2 & 3 == 3 { (2, 2, c & 3) } else { (c >> 4 & 1, c >> 2 & 3, (c >> 1 & 1) << 1 | (c & 1) & !(c >> 1 & 1)) };
            let ms = [m0, m1, m2, m3, m4];
            let ts = [t0, t1, t2, t3, t4];
            let lim = (n - i).min(5);
            for j in 0..lim { out[i + j] = (ms[j] as u8, ts[j] as u8); }
            i += 5;
        }
    } else {
        while i < n {
            let m0 = take(b); let mut q = take(3);
            let m1 = take(b); q |= take(2) << 3;
            let m2 = take(b); q |= take(2) << 5;
            let (q2, q1, q0) = if q >> 1 & 3 == 3 && q >> 5 & 3 == 0 {
                let z = q & 1;
                (z << 2 | ((q >> 4 & 1) & !z) << 1 | (q >> 3 & 1) & !z, 4, 4)
            } else {
                let (q2, c) = if q >> 1 & 3 == 3 { (4, (q >> 3 & 3) << 3 | (!(q >> 5) & 3) << 1 | q & 1) } else { (q >> 5 & 3, q & 31) };
                if c & 7 == 5 { (q2, 4, c >> 3 & 3) } else { (q2, c >> 3 & 3, c & 7) }
            };
            let ms = [m0, m1, m2];
            let qs = [q0, q1, q2];
            let lim = (n - i).min(3);
            for j in 0..lim { out[i + j] = (ms[j] as u8, qs[j] as u8); }
            i += 3;
        }
    }
}
/// A number of a range as a weight, 0 to 64
#[inline(always)]
fn weight(r: usize, (m, d): (u8, u8)) -> u32 {
    let (_, b, k) = RANGE[r];
    let (m, d) = (m as u32, d as u32);
    let g = |i: u32| m >> i & 1;
    let v = match (k, b) {
        (0, 1) => m * 63, (0, 2) => m * 21, (0, 3) => m << 3 | m, (0, 4) => m << 2 | m >> 2, (0, _) => m << 1 | m >> 4,
        (3, 0) => [0, 32, 63][d as usize % 3], (5, 0) => [0, 16, 32, 47, 63][d as usize % 5],
        _ => {
            let a = if m & 1 != 0 { 0x7f } else { 0 };
            let (c, b) = match (k, b) { (3, 1) => (50, 0), (5, 1) => (28, 0), (3, 2) => (23, g(1) * 0x45), (5, 2) => (13, g(1) * 0x42), _ => (11, g(2) * 0x42 | g(1) * 0x21) };
            let t = (d * c + b) ^ a;
            a & 0x20 | t >> 2
        }
    };
    if v > 32 { v + 1 } else { v }
}
/// A number of a range as a part of a colour, 0 to 255
#[inline(always)]
fn part(r: usize, (m, d): (u8, u8)) -> i32 {
    let (_, b, k) = RANGE[r];
    let (m, d) = (m as u32, d as u32);
    if k == 0 { let mut v = m << (8 - b); let mut n = b; while n < 8 { v |= v >> n; n *= 2; } return (v & 255) as i32; }
    let a = if m & 1 != 0 { 0x1ff } else { 0 };
    // the bits above the lowest one, spread over nine
    let h = m >> 1;
    let (c, b) = match (k, b) {
        (3, 1) => (204, 0), (5, 1) => (113, 0), (3, 2) => (93, h * 0x116), (5, 2) => (54, h * 0x10c),
        (3, 3) => (44, h << 7 | h << 2 | h), (5, 3) => (26, h << 7 | h << 1 | h >> 1), (3, 4) => (22, h << 6 | h), (5, 4) => (13, h << 6 | h >> 1),
        (3, 5) => (11, h << 5 | h >> 2), (5, 5) => (6, h << 5 | h >> 3), _ => (5, h << 4 | h >> 4),
    };
    let t = (d * c + b) ^ a;
    (a & 0x80 | t >> 2) as i32
}
/// Precomputed partition hash parameters (hoisted out of the per-pixel loop).
struct PartHash {
    cx: [u32; 4],
    cy: [u32; 4],
    off: [u32; 4],
    n: u32,
    small: bool,
}
impl PartHash {
    #[inline(always)]
    fn new(seed: u32, n: u32, small: bool) -> Self {
        let seed = seed + (n - 1) * 1024;
        let mut p = seed;
        p ^= p >> 15; p = p.wrapping_sub(p << 17); p = p.wrapping_add(p << 7); p = p.wrapping_add(p << 4);
        p ^= p >> 5; p = p.wrapping_add(p << 16); p ^= p >> 7; p ^= p >> 3; p ^= p << 6; p ^= p >> 17;
        let sq = |s: u32| { let v = p >> s & 15; v * v };
        let (e, t) = (if seed & 2 != 0 { 4 } else { 5 }, if n == 3 { 6 } else { 5 });
        let (s1, s2) = if seed & 1 != 0 { (e, t) } else { (t, e) };
        Self {
            cx: [sq(0) >> s1, sq(8) >> s1, sq(16) >> s1, sq(24) >> s1],
            cy: [sq(4) >> s2, sq(12) >> s2, sq(20) >> s2, sq(28) >> s2],
            off: [p >> 14, p >> 10, p >> 6, p >> 2],
            n,
            small,
        }
    }
    #[inline(always)]
    fn at(&self, x: u32, y: u32) -> usize {
        let (x, y) = if self.small { (x << 1, y << 1) } else { (x, y) };
        let a = (self.cx[0] * x + self.cy[0] * y + self.off[0]) & 63;
        let b = (self.cx[1] * x + self.cy[1] * y + self.off[1]) & 63;
        let c = if self.n < 3 { 0 } else { (self.cx[2] * x + self.cy[2] * y + self.off[2]) & 63 };
        let d = if self.n < 4 { 0 } else { (self.cx[3] * x + self.cy[3] * y + self.off[3]) & 63 };
        if a >= b && a >= c && a >= d { 0 } else if b >= c && b >= d { 1 } else if c >= d { 2 } else { 3 }
    }
}
/// Two colours out of the numbers of a mode; None: more than eight bits
#[inline]
fn ends(mode: u32, v: &mut [i32]) -> Option<([i32; 4], [i32; 4])> {
    let blue = |c: [i32; 4]| [(c[0] + c[2]) >> 1, (c[1] + c[2]) >> 1, c[2], c[3]];
    // a base and what is to be added to it: one bit goes from there to here
    let shift = |v: &mut [i32], n: usize| for i in 0..n { let (b, a) = (v[i * 2], v[i * 2 + 1]); v[i * 2] = b >> 1 | a & 0x80; let a = a >> 1 & 0x3f; v[i * 2 + 1] = if a & 0x20 != 0 { a - 0x40 } else { a }; };
    let (a, b) = match mode {
        0 => ([v[0], v[0], v[0], 255], [v[1], v[1], v[1], 255]),
        1 => { let l = v[0] >> 2 | v[1] & 0xc0; let m = l + (v[1] & 0x3f); ([l, l, l, 255], [m, m, m, 255]) }
        4 => ([v[0], v[0], v[0], v[2]], [v[1], v[1], v[1], v[3]]),
        5 => { shift(v, 2); let m = v[0] + v[1]; ([v[0], v[0], v[0], v[2]], [m, m, m, v[2] + v[3]]) }
        6 | 10 => { let (a, b) = if mode == 6 { (255, 255) } else { (v[4], v[5]) }; ([v[0] * v[3] >> 8, v[1] * v[3] >> 8, v[2] * v[3] >> 8, a], [v[0], v[1], v[2], b]) }
        8 | 12 => { let (p, q) = if mode == 8 { (255, 255) } else { (v[6], v[7]) }; let (a, b) = ([v[0], v[2], v[4], p], [v[1], v[3], v[5], q]); if v[1] + v[3] + v[5] >= v[0] + v[2] + v[4] { (a, b) } else { (blue(b), blue(a)) } }
        9 | 13 => {
            shift(v, if mode == 9 { 3 } else { 4 });
            let (p, q) = if mode == 9 { (255, 0) } else { (v[6], v[7]) };
            let (a, b) = ([v[0], v[2], v[4], p], [v[0] + v[1], v[2] + v[3], v[4] + v[5], p + q]);
            if v[1] + v[3] + v[5] >= 0 { (a, b) } else { (blue(b), blue(a)) }
        }
        _ => return None,
    };
    Some((a.map(|x| x.clamp(0, 255)), b.map(|x| x.clamp(0, 255))))
}

/// Interpolate 4 RGBA channels using pre-scaled 16-bit endpoint colours (`ca`, `cb`) and weight `one`
/// (with optional dual-plane override `other` on channel `pick`).
#[inline(always)]
fn lerp_rgba(ca: [u32; 4], cb: [u32; 4], one: u32, other: u32, pick: usize) -> [u8; 4] {
    #[cfg(target_arch = "x86_64")]
    {
        if pick >= 4 {
            // Fast SIMD path (SSE2 baseline on x86_64): compute all 4 channels in parallel.
            // ca[i], cb[i] <= 65535; weight t in [0..64]; ca*(64-t) + cb*t + 32 fits in u32 (< 2^22).
            // Using 16-bit signed/unsigned arithmetic: ((ca*(64-t) + cb*t + 32) >> 14).
            // Note: max value is 65535*64 + 32 = 4,194,272, which overflows u16, so split or use SSE4.1 _mm_mullo_epi32.
            if std::is_x86_feature_detected!("sse4.1") {
                return unsafe { lerp_rgba_sse41(ca, cb, one) };
            }
        }
    }
    let w0 = 64 - one;
    let mut r = [
        ((ca[0] * w0 + cb[0] * one + 32) >> 14) as u8,
        ((ca[1] * w0 + cb[1] * one + 32) >> 14) as u8,
        ((ca[2] * w0 + cb[2] * one + 32) >> 14) as u8,
        ((ca[3] * w0 + cb[3] * one + 32) >> 14) as u8,
    ];
    if pick < 4 {
        r[pick] = ((ca[pick] * (64 - other) + cb[pick] * other + 32) >> 14) as u8;
    }
    r
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
#[inline]
unsafe fn lerp_rgba_sse41(ca: [u32; 4], cb: [u32; 4], t: u32) -> [u8; 4] {
    use core::arch::x86_64::*;
    let va = _mm_loadu_si128(ca.as_ptr() as *const __m128i);
    let vb = _mm_loadu_si128(cb.as_ptr() as *const __m128i);
    let vt = _mm_set1_epi32(t as i32);
    let vw = _mm_set1_epi32((64 - t) as i32);
    let sum = _mm_add_epi32(
        _mm_add_epi32(_mm_mullo_epi32(va, vw), _mm_mullo_epi32(vb, vt)),
        _mm_set1_epi32(32),
    );
    let sh = _mm_srli_epi32(sum, 14);
    // Pack 4x u32 -> 4x u8 using PSHUFB
    let mask = _mm_setr_epi8(0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let packed = _mm_shuffle_epi8(sh, mask);
    (_mm_cvtsi128_si32(packed) as u32).to_ne_bytes()
}

const BAD: [u8; 4] = [255, 0, 255, 255];
/// One block: `bw` x `bh` pixels, line after line
#[inline]
pub fn block(d: &[u8; 16], bw: usize, bh: usize, srgb: bool, out: &mut [[u8; 4]]) {
    if plain(u128::from_le_bytes(*d), bw, bh, srgb, out).is_none() {
        out[..bw * bh].fill(BAD);
    }
}
fn plain(d: u128, bw: usize, bh: usize, srgb: bool, out: &mut [[u8; 4]]) -> Option<()> {
    let g = |at: u32, n: u32| (d >> at) as u32 & ((1 << n) - 1);
    let m = g(0, 11);
    if m & 0x1ff == 0x1fc {
        // one colour for all of it
        let e = [g(12, 13), g(25, 13), g(38, 13), g(51, 13)];
        if m & 0x200 != 0 || e != [0x1fff; 4] && (e[0] >= e[1] || e[2] >= e[3]) { return None; }
        let px = [(d >> 72) as u8, (d >> 88) as u8, (d >> 104) as u8, (d >> 120) as u8];
        out[..bw * bh].fill(px);
        return Some(());
    }
    // the grid of weights: its size, its range
    let (a, b) = (m >> 5 & 3, m >> 7 & 3);
    let (mut two, mut high) = (m >> 10 & 1, m >> 9 & 1);
    let (w, h, r) = if m & 3 != 0 {
        let r = m >> 4 & 1 | (m & 3) << 1;
        match m >> 2 & 3 { 0 => (b + 4, a + 2, r), 1 => (b + 8, a + 2, r), 2 => (a + 2, b + 8, r), _ if b & 2 == 0 => (a + 2, (b & 1) + 6, r), _ => ((b & 1) + 2, a + 2, r) }
    } else {
        if m >> 2 & 3 == 0 { return None; }
        let r = m >> 4 & 1 | (m >> 2 & 3) << 1;
        match b { 0 => (12, a + 2, r), 1 => (a + 2, 12, r), 2 => { two = 0; high = 0; (a + 6, (m >> 9 & 3) + 6, r) } _ => match a { 0 => (6, 10, r), 1 => (10, 6, r), _ => return None } }
    };
    if r < 2 { return None; }
    let r = (r as usize - 2) + if high != 0 { 6 } else { 0 };
    let (w, h, two) = (w as usize, h as usize, two as usize);
    let n = w * h * (two + 1);
    let used = bits(r, n as u32);
    if w > bw || h > bh || n > 64 || !(24..=96).contains(&used) { return None; }
    let np = g(11, 2) + 1;
    if np == 4 && two == 1 { return None; }
    // how colours are written down in each part
    let mut top = 128 - used;
    let (mut modes, from) = ([g(13, 4); 4], if np == 1 { 17 } else { 29 });
    if np > 1 {
        let c = g(23, 6);
        if c & 3 == 0 { modes = [c >> 2; 4]; } else {
            let more = 3 * np - 4;
            top -= more;
            let c = c | g(top, more) << 6;
            for i in 0..np { modes[i as usize] = ((c & 3) - 1 + (c >> (2 + i) & 1)) << 2 | c >> (2 + np + 2 * i) & 3; }
        }
    }
    let mut pick = 4;
    if two == 1 { top -= 2; pick = g(top, 2) as usize; }
    let nv: u32 = modes[..np as usize].iter().map(|m| ((m >> 2) + 1) * 2).sum();
    if nv > 18 || top < from { return None; }
    let room = top - from;
    // as fine as there is room for
    let cr = (4..21).rev().find(|r| bits(*r, nv) <= room)?;
    let mut raw = [(0u8, 0u8); 64];
    numbers(d >> from, cr, nv as usize, &mut raw);
    let mut v: [i32; 24] = [0; 24];
    for (o, r) in v.iter_mut().zip(&raw[..nv as usize]) { *o = part(cr, *r); }
    // Pre-scale endpoint colours once per partition (out of the per-pixel loop!)
    let scale = |c: [i32; 4]| -> [u32; 4] {
        if srgb {
            [(c[0] as u32) << 8 | 0x80, (c[1] as u32) << 8 | 0x80, (c[2] as u32) << 8 | 0x80, (c[3] as u32) << 8 | 0x80]
        } else {
            [c[0] as u32 * 257, c[1] as u32 * 257, c[2] as u32 * 257, c[3] as u32 * 257]
        }
    };
    let mut e: [Option<([u32; 4], [u32; 4])>; 4] = [None; 4];
    let mut at = 0;
    for i in 0..np as usize {
        let cnt = ((modes[i] >> 2) as usize + 1) * 2;
        e[i] = ends(modes[i], &mut v[at..at + cnt]).map(|(ca, cb)| (scale(ca), scale(cb)));
        at += cnt;
    }
    // weights come from the other end, back to front
    numbers(d.reverse_bits(), r, n, &mut raw);
    let mut ws = [0u32; 64 + 26];
    for (o, r_) in ws.iter_mut().zip(&raw[..n]) { *o = weight(r, *r_); }

    let ph = if np > 1 { Some(PartHash::new(g(13, 10), np, bw * bh < 31)) } else { None };
    let stride_w = two + 1;

    // Fast path: 1:1 weight grid (w == bw && h == bh) — no bilinear weight resampling needed!
    if w == bw && h == bh {
        if let Some(ph) = &ph {
            for y in 0..bh {
                let row_idx = y * bw;
                for x in 0..bw {
                    let idx = row_idx + x;
                    let Some((ca, cb)) = e[ph.at(x as u32, y as u32)] else { out[idx] = BAD; continue; };
                    let wi = idx * stride_w;
                    let one = ws[wi];
                    let other = if two == 1 { ws[wi + 1] } else { one };
                    out[idx] = lerp_rgba(ca, cb, one, other, pick);
                }
            }
        } else {
            let Some((ca, cb)) = e[0] else { out[..bw * bh].fill(BAD); return Some(()); };
            for idx in 0..bw * bh {
                let wi = idx * stride_w;
                let one = ws[wi];
                let other = if two == 1 { ws[wi + 1] } else { one };
                out[idx] = lerp_rgba(ca, cb, one, other, pick);
            }
        }
        return Some(());
    }

    // General path: bilinear weight grid infill (w < bw || h < bh)
    let (ds, dt) = ((1024 + bw / 2) / (bw - 1), (1024 + bh / 2) / (bh - 1));
    let mut xs = [(0usize, 0usize); 12];
    for x in 0..bw {
        let gs = (ds * x * (w - 1) + 32) >> 6;
        xs[x] = (gs >> 4, gs & 15);
    }
    for y in 0..bh {
        let gt = (dt * y * (h - 1) + 32) >> 6;
        let (jt, ft) = (gt >> 4, gt & 15);
        let row_v0 = jt * w;
        let row_idx = y * bw;
        for x in 0..bw {
            let (js, fs) = xs[x];
            let w11 = (fs * ft + 8) >> 4;
            let k0 = (16 + w11 - fs - ft) as u32;
            let k1 = (fs - w11) as u32;
            let k2 = (ft - w11) as u32;
            let k3 = w11 as u32;
            let v0 = js + row_v0;
            let blend = |p: usize| {
                let g = |i: usize| ws[(i * stride_w + p).min(ws.len() - 1)];
                (g(v0) * k0 + g(v0 + 1) * k1 + g(v0 + w) * k2 + g(v0 + w + 1) * k3 + 8) >> 4
            };
            let one = blend(0);
            let other = if two == 1 { blend(1) } else { one };
            let part_i = match &ph { Some(ph) => ph.at(x as u32, y as u32), None => 0 };
            let Some((ca, cb)) = e[part_i] else { out[row_idx + x] = BAD; continue };
            out[row_idx + x] = lerp_rgba(ca, cb, one, other, pick);
        }
    }
    Some(())
}
/// Decode an entire ASTC picture directly into a caller-provided RGBA8 buffer (`out.len() >= w * h * 4`).
/// Uses the persistent `gl::pool::shared()` worker pool for medium/large textures to avoid spawning OS threads per upload.
pub fn decode_into(f: u32, w: usize, h: usize, d: &[u8], out: &mut [u8]) -> Option<()> {
    let (bw, bh, srgb) = shape(f)?;
    if d.len() < size(f, w, h) || out.len() < w * h * 4 { return None; }
    let line = w.div_ceil(bw) * 16;
    let rows = h.div_ceil(bh);
    let decode_row = |by: usize, dst_ptr: *mut u8, dst_len: usize| {
        let row_y = by * bh;
        let row_h = bh.min(h - row_y);
        let src_row = &d[by * line..(by + 1) * line];
        let mut px = [[0u8; 4]; 144];
        let row_off = row_y * w * 4;
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(dst_ptr.add(row_off), (row_h * w * 4).min(dst_len - row_off)) };
        for (bx, b) in src_row.chunks_exact(16).enumerate() {
            block(b.try_into().unwrap(), bw, bh, srgb, &mut px);
            let n = bw.min(w - bx * bw);
            let x_off = bx * bw * 4;
            for y in 0..row_h {
                let l = &mut dst_slice[y * w * 4 + x_off..y * w * 4 + x_off + n * 4];
                let src_px = &px[y * bw..y * bw + n];
                let src_bytes = unsafe { std::slice::from_raw_parts(src_px.as_ptr() as *const u8, n * 4) };
                l.copy_from_slice(src_bytes);
            }
        }
    };
    if w * h < (1 << 14) || rows <= 1 {
        let ptr = out.as_mut_ptr();
        let len = out.len();
        for by in 0..rows { decode_row(by, ptr, len); }
        return Some(());
    }
    let pool = super::pool::shared();
    if pool.helpers() == 0 {
        let ptr = out.as_mut_ptr();
        let len = out.len();
        for by in 0..rows { decode_row(by, ptr, len); }
        return Some(());
    }
    // Chunk into ~4 tasks per worker for good load balancing and low atomic overhead
    let chunks = ((pool.helpers() + 1) * 4).min(rows);
    let per = rows.div_ceil(chunks);
    let out_addr = out.as_mut_ptr() as usize;
    let out_len = out.len();
    pool.run(chunks, &|c, _| {
        let start = c * per;
        let end = (start + per).min(rows);
        for by in start..end {
            decode_row(by, out_addr as *mut u8, out_len);
        }
    });
    Some(())
}

/// A whole picture
pub fn picture(f: u32, w: usize, h: usize, d: &[u8]) -> Option<Vec<u8>> {
    let n = w * h * 4;
    let mut o = Vec::with_capacity(n);
    unsafe { o.set_len(n); }
    decode_into(f, w, h, d, &mut o)?;
    Some(o)
}
