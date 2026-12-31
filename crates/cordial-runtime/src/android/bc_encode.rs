//! BC1 and BC3 block encoders, for ETC2 textures re-encoded on drivers without
//! ETC2 (issue #292, ADR-049). Decoding to RGBA8 costs eight times the video
//! memory of the texture as sent (four with alpha), while BC1 and BC3 blocks are
//! the same size as the ETC2 blocks they replace.
//!
//! A principal-axis fit with one least-squares refinement, plus exact tables for
//! single-colour blocks: a flat area quantised straight to 5:6:5 bands visibly,
//! and Roblox textures are full of them.

use std::sync::OnceLock;

type Px = [[u8; 4]; 16];

fn expand5(v: u16) -> i32 {
    i32::from((v << 3) | (v >> 2))
}

fn expand6(v: u16) -> i32 {
    i32::from((v << 2) | (v >> 4))
}

fn unpack565(c: u16) -> [i32; 3] {
    [expand5(c >> 11), expand6((c >> 5) & 63), expand5(c & 31)]
}

#[inline]
fn pack565(c: [f32; 3]) -> u16 {
    let q = |v: f32, max: f32| (v.clamp(0.0, 255.0) * max * (1.0 / 255.0) + 0.5) as u16;
    (q(c[0], 31.0) << 11) | (q(c[1], 63.0) << 5) | q(c[2], 31.0)
}

/// For every 8-bit value, the pair of quantised endpoints whose 2:1 mix lands
/// closest to it, as `(c0, c1)`. Index 2 of a four-colour block then
/// reproduces a flat colour to within a step of 8 bits rather than of 5 or 6.
fn solid_tables() -> &'static [[(u8, u8); 256]; 2] {
    static T: OnceLock<[[(u8, u8); 256]; 2]> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = [[(0u8, 0u8); 256]; 2];
        for (table, bits) in t.iter_mut().zip([5u32, 6]) {
            let max = (1u16 << bits) - 1;
            let ex = |v: u16| if bits == 5 { expand5(v) } else { expand6(v) };
            for (v, slot) in table.iter_mut().enumerate() {
                let mut best = (i32::MAX, 0u16, 0u16);
                for a in 0..=max {
                    for b in 0..=max {
                        let mix = (2 * ex(a) + ex(b)) / 3;
                        let err = (mix - v as i32).abs();
                        if err < best.0 {
                            best = (err, a, b);
                        }
                    }
                }
                *slot = (best.1 as u8, best.2 as u8);
            }
        }
        t
    })
}

/// Fixed-point reciprocals `ceil(2^20 / r)` for `r in 1..=255`. With
/// `0 <= d <= r`, `((7 * d + (r >> 1)) * BC4_RECIP[r]) >> 20` is bit-exact
/// with `(7 * d + r / 2) / r` for every `(r, d)` pair without integer division.
const BC4_RECIP: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut r = 1usize;
    while r < 256 {
        t[r] = (1u32 << 20).div_ceil(r as u32);
        r += 1;
    }
    t
};

/// Step `k in 0..=7` from `a0` (hi) to `a1` (lo) -> BC4 3-bit index.
const BC4_INDEX: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

#[inline]
fn palette(c0: u16, c1: u16, four: bool) -> [[i32; 3]; 4] {
    let (a, b) = (unpack565(c0), unpack565(c1));
    let mix = |wa: i32, wb: i32, d: i32| {
        [(wa * a[0] + wb * b[0]) / d, (wa * a[1] + wb * b[1]) / d, (wa * a[2] + wb * b[2]) / d]
    };
    if four {
        [a, b, mix(2, 1, 3), mix(1, 2, 3)]
    } else {
        [a, b, mix(1, 1, 2), [0; 3]]
    }
}

/// Nearest palette entry for each pixel in `mask`; returns the indices and the
/// summed squared error. `choices` is 4 in four-colour mode, 3 in three-colour.
fn pick(px: &Px, mask: u16, pal: &[[i32; 3]; 4], choices: usize) -> ([u8; 16], i64) {
    let mut idx = [0u8; 16];
    let mut total = 0i64;
    for i in 0..16 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let (r, g, b) = (i32::from(px[i][0]), i32::from(px[i][1]), i32::from(px[i][2]));
        let mut best_d = i32::MAX;
        let mut best_k = 0u8;
        for (k, c) in pal.iter().take(choices).enumerate() {
            let dr = r - c[0];
            let dg = g - c[1];
            let db = b - c[2];
            let d = dr * dr + dg * dg + db * db;
            if d < best_d {
                best_d = d;
                best_k = k as u8;
            }
        }
        idx[i] = best_k;
        total += i64::from(best_d);
    }
    (idx, total)
}

/// Unrolled four-colour `pick` when all 16 pixels are opaque.
#[inline]
fn pick4_all(px: &Px, pal: &[[i32; 3]; 4]) -> ([u8; 16], i64) {
    let mut idx = [0u8; 16];
    let mut total = 0i64;
    let [p0, p1, p2, p3] = *pal;
    for i in 0..16 {
        let (r, g, b) = (i32::from(px[i][0]), i32::from(px[i][1]), i32::from(px[i][2]));
        let d0 = (r - p0[0]) * (r - p0[0]) + (g - p0[1]) * (g - p0[1]) + (b - p0[2]) * (b - p0[2]);
        let d1 = (r - p1[0]) * (r - p1[0]) + (g - p1[1]) * (g - p1[1]) + (b - p1[2]) * (b - p1[2]);
        let d2 = (r - p2[0]) * (r - p2[0]) + (g - p2[1]) * (g - p2[1]) + (b - p2[2]) * (b - p2[2]);
        let d3 = (r - p3[0]) * (r - p3[0]) + (g - p3[1]) * (g - p3[1]) + (b - p3[2]) * (b - p3[2]);
        let (mut best_d, mut best_k) = (d0, 0u8);
        if d1 < best_d {
            best_d = d1;
            best_k = 1;
        }
        if d2 < best_d {
            best_d = d2;
            best_k = 2;
        }
        if d3 < best_d {
            best_d = d3;
            best_k = 3;
        }
        idx[i] = best_k;
        total += i64::from(best_d);
    }
    (idx, total)
}

/// End colours along the principal axis of the pixels in `mask`: the two
/// pixels that project furthest along it, as `(high, low)`.
fn principal_endpoints(px: &Px, mask: u16) -> ([f32; 3], [f32; 3]) {
    // One integer pass for the sums; the covariance below is n times the
    // true one, which has the same principal axis.
    let (mut n, mut sum, mut sq) = (0i32, [0i32; 3], [0i32; 6]);
    for (i, p) in px.iter().enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        let c = [i32::from(p[0]), i32::from(p[1]), i32::from(p[2])];
        n += 1;
        sum = [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]];
        sq[0] += c[0] * c[0];
        sq[1] += c[0] * c[1];
        sq[2] += c[0] * c[2];
        sq[3] += c[1] * c[1];
        sq[4] += c[1] * c[2];
        sq[5] += c[2] * c[2];
    }
    let s = sum.map(|v| v as f32);
    let inv = 1.0 / n as f32;
    let cov = [
        sq[0] as f32 - s[0] * s[0] * inv,
        sq[1] as f32 - s[0] * s[1] * inv,
        sq[2] as f32 - s[0] * s[2] * inv,
        sq[3] as f32 - s[1] * s[1] * inv,
        sq[4] as f32 - s[1] * s[2] * inv,
        sq[5] as f32 - s[2] * s[2] * inv,
    ];
    let axis = power_axis(cov);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    let (mut lo_i, mut hi_i) = (0, 0);
    for (i, p) in px.iter().enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        let t = f32::from(p[0]) * axis[0] + f32::from(p[1]) * axis[1] + f32::from(p[2]) * axis[2];
        if t < lo {
            (lo, lo_i) = (t, i);
        }
        if t > hi {
            (hi, hi_i) = (t, i);
        }
    }
    let rgb = |i: usize| [f32::from(px[i][0]), f32::from(px[i][1]), f32::from(px[i][2])];
    (rgb(hi_i), rgb(lo_i))
}

#[inline]
fn power_axis(cov: [f32; 6]) -> [f32; 3] {
    let mut axis = [0.9f32, 1.0, 0.7];
    for _ in 0..4 {
        let v = [
            cov[0] * axis[0] + cov[1] * axis[1] + cov[2] * axis[2],
            cov[1] * axis[0] + cov[3] * axis[1] + cov[4] * axis[2],
            cov[2] * axis[0] + cov[4] * axis[1] + cov[5] * axis[2],
        ];
        let m = v[0].abs().max(v[1].abs()).max(v[2].abs());
        if m < 1e-6 {
            break;
        }
        let inv_m = 1.0 / m;
        axis = [v[0] * inv_m, v[1] * inv_m, v[2] * inv_m];
    }
    axis
}

/// Least-squares end colours for fixed four-colour indices, or `None` if the
/// indices do not determine them.
fn refit(px: &Px, idx: &[u8; 16]) -> Option<([f32; 3], [f32; 3])> {
    const W: [f32; 4] = [1.0, 0.0, 2.0 / 3.0, 1.0 / 3.0];
    let (mut aa, mut bb, mut ab) = (0f32, 0f32, 0f32);
    let (mut ax, mut bx) = ([0f32; 3], [0f32; 3]);
    for i in 0..16 {
        let a = W[idx[i] as usize];
        let b = 1.0 - a;
        aa += a * a;
        bb += b * b;
        ab += a * b;
        let (r, g, bl) = (f32::from(px[i][0]), f32::from(px[i][1]), f32::from(px[i][2]));
        ax[0] += a * r;
        ax[1] += a * g;
        ax[2] += a * bl;
        bx[0] += b * r;
        bx[1] += b * g;
        bx[2] += b * bl;
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-3 {
        return None;
    }
    let f = 1.0 / det;
    let c0 = [(ax[0] * bb - bx[0] * ab) * f, (ax[1] * bb - bx[1] * ab) * f, (ax[2] * bb - bx[2] * ab) * f];
    let c1 = [(bx[0] * aa - ax[0] * ab) * f, (bx[1] * aa - ax[1] * ab) * f, (bx[2] * aa - ax[2] * ab) * f];
    Some((c0, c1))
}

#[inline]
fn pack_bits(c0: u16, c1: u16, bits: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&bits.to_le_bytes());
    out
}

#[inline]
fn pack(c0: u16, c1: u16, idx: &[u8; 16]) -> [u8; 8] {
    let mut bits = 0u32;
    for (i, &v) in idx.iter().enumerate() {
        bits |= u32::from(v) << (2 * i);
    }
    pack_bits(c0, c1, bits)
}

/// A four-colour block: endpoints ordered `c0 > c1`, so that BC1 decodes it
/// in four-colour mode. (BC3's colour half is four-colour regardless.)
#[inline]
fn four_colour_bits(c0: u16, c1: u16, bits: u32) -> [u8; 8] {
    match c0.cmp(&c1) {
        std::cmp::Ordering::Greater => pack_bits(c0, c1, bits),
        // Swapping the ends swaps 0 with 1 and 2 with 3, i.e. XOR 1 per 2-bit slot.
        std::cmp::Ordering::Less => pack_bits(c1, c0, bits ^ 0x5555_5555),
        // One colour: every index 0, which both modes decode as c0.
        std::cmp::Ordering::Equal => pack_bits(c0, c1, 0),
    }
}

#[inline]
fn four_colour(c0: u16, c1: u16, idx: [u8; 16]) -> [u8; 8] {
    let mut bits = 0u32;
    for (i, &v) in idx.iter().enumerate() {
        bits |= u32::from(v) << (2 * i);
    }
    four_colour_bits(c0, c1, bits)
}

#[inline]
fn encode_solid(first: [u8; 4]) -> [u8; 8] {
    let t = solid_tables();
    let (r, g, b) = (t[0][first[0] as usize], t[1][first[1] as usize], t[0][first[2] as usize]);
    let c0 = (u16::from(r.0) << 11) | (u16::from(g.0) << 5) | u16::from(b.0);
    let c1 = (u16::from(r.1) << 11) | (u16::from(g.1) << 5) | u16::from(b.1);
    four_colour_bits(c0, c1, 0xAAAA_AAAA) // all 16 indices == 2
}

/// AVX2 + FMA fast path for opaque four-colour BC1 encoding. Processes all 16
/// pixels in two 8-wide `f32` vectors (every integer squared distance up to
/// `3 * 255^2 = 195_075` is exact in `f32`).
///
/// # Safety
/// Caller must verify `avx2` and `fma` CPU features are available.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn bc1_opaque_avx2(px: &Px) -> [u8; 8] {
    use std::arch::x86_64::*;

    // Expand an 8-bit mask into even bit positions (0, 2, 4, ..., 14).
    const SPREAD8: [u16; 16] = [
        0x0000, 0x0001, 0x0004, 0x0005, 0x0010, 0x0011, 0x0014, 0x0015, 0x0040, 0x0041, 0x0044, 0x0045, 0x0050, 0x0051,
        0x0054, 0x0055,
    ];

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn hsum4_ps(v0: __m256, v1: __m256, v2: __m256, v3: __m256) -> [f32; 4] {
        // Horizontally sum 4 __m256 vectors at once: 256->128 fold, then two
        // horizontal adds produce [sum(v0), sum(v1), sum(v2), sum(v3)].
        let a = _mm_add_ps(_mm256_castps256_ps128(v0), _mm256_extractf128_ps(v0, 1));
        let b = _mm_add_ps(_mm256_castps256_ps128(v1), _mm256_extractf128_ps(v1, 1));
        let c = _mm_add_ps(_mm256_castps256_ps128(v2), _mm256_extractf128_ps(v2, 1));
        let d = _mm_add_ps(_mm256_castps256_ps128(v3), _mm256_extractf128_ps(v3, 1));
        let ab = _mm_hadd_ps(a, b);
        let cd = _mm_hadd_ps(c, d);
        let sums = _mm_hadd_ps(ab, cd);
        let mut out = [0.0f32; 4];
        // SAFETY: `out` is a 16-byte writable local array.
        unsafe { _mm_storeu_ps(out.as_mut_ptr(), sums) };
        out
    }

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn hsum_ps(v: __m256) -> f32 {
        let hi = _mm256_extractf128_ps(v, 1);
        let lo = _mm256_castps256_ps128(v);
        let s1 = _mm_add_ps(lo, hi);
        let s2 = _mm_add_ps(s1, _mm_movehl_ps(s1, s1));
        let s3 = _mm_add_ss(s2, _mm_shuffle_ps(s2, s2, 1));
        _mm_cvtss_f32(s3)
    }

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn pack_idx_bits(k0: __m256i, k1: __m256i) -> u32 {
        // Bit 0 of each 32-bit lane -> sign bit via shl 31 -> movemask_ps.
        // Bit 1 of each 32-bit lane -> sign bit via shl 30 -> movemask_ps.
        let lo0 = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_slli_epi32(k0, 31))) as usize;
        let hi0 = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_slli_epi32(k0, 30))) as usize;
        let lo1 = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_slli_epi32(k1, 31))) as usize;
        let hi1 = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_slli_epi32(k1, 30))) as usize;
        let spread = |m: usize| -> u32 { u32::from(SPREAD8[m & 15]) | (u32::from(SPREAD8[m >> 4]) << 8) };
        let w0 = spread(lo0) | (spread(hi0) << 1);
        let w1 = spread(lo1) | (spread(hi1) << 1);
        w0 | (w1 << 16)
    }

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn pick4_avx2(
        r0: __m256,
        r1: __m256,
        g0: __m256,
        g1: __m256,
        b0: __m256,
        b1: __m256,
        (c0, c1): (u16, u16),
    ) -> (u32, f32, __m256i, __m256i) {
        let a = [
            i32::from(((c0 >> 11) << 3) | ((c0 >> 11) >> 2)),
            i32::from((((c0 >> 5) & 63) << 2) | (((c0 >> 5) & 63) >> 4)),
            i32::from(((c0 & 31) << 3) | ((c0 & 31) >> 2)),
        ];
        let b = [
            i32::from(((c1 >> 11) << 3) | ((c1 >> 11) >> 2)),
            i32::from((((c1 >> 5) & 63) << 2) | (((c1 >> 5) & 63) >> 4)),
            i32::from(((c1 & 31) << 3) | ((c1 & 31) >> 2)),
        ];
        let p2 = [(2 * a[0] + b[0]) / 3, (2 * a[1] + b[1]) / 3, (2 * a[2] + b[2]) / 3];
        let p3 = [(a[0] + 2 * b[0]) / 3, (a[1] + 2 * b[1]) / 3, (a[2] + 2 * b[2]) / 3];
        let pal = [a, b, p2, p3];

        // SAFETY: AVX2+FMA enabled by enclosing `#[target_feature]`.
        unsafe {
            let dr0 = _mm256_sub_ps(r0, _mm256_set1_ps(pal[0][0] as f32));
            let dg0 = _mm256_sub_ps(g0, _mm256_set1_ps(pal[0][1] as f32));
            let db0 = _mm256_sub_ps(b0, _mm256_set1_ps(pal[0][2] as f32));
            let mut best_d0 = _mm256_fmadd_ps(db0, db0, _mm256_fmadd_ps(dg0, dg0, _mm256_mul_ps(dr0, dr0)));

            let dr1 = _mm256_sub_ps(r1, _mm256_set1_ps(pal[0][0] as f32));
            let dg1 = _mm256_sub_ps(g1, _mm256_set1_ps(pal[0][1] as f32));
            let db1 = _mm256_sub_ps(b1, _mm256_set1_ps(pal[0][2] as f32));
            let mut best_d1 = _mm256_fmadd_ps(db1, db1, _mm256_fmadd_ps(dg1, dg1, _mm256_mul_ps(dr1, dr1)));

            let mut best_k0 = _mm256_setzero_si256();
            let mut best_k1 = _mm256_setzero_si256();

            for k in 1..4i32 {
                let pr = _mm256_set1_ps(pal[k as usize][0] as f32);
                let pg = _mm256_set1_ps(pal[k as usize][1] as f32);
                let pb = _mm256_set1_ps(pal[k as usize][2] as f32);
                let kv = _mm256_set1_epi32(k);

                let dr = _mm256_sub_ps(r0, pr);
                let dg = _mm256_sub_ps(g0, pg);
                let db = _mm256_sub_ps(b0, pb);
                let d0 = _mm256_fmadd_ps(db, db, _mm256_fmadd_ps(dg, dg, _mm256_mul_ps(dr, dr)));
                let m0 = _mm256_cmp_ps(d0, best_d0, _CMP_LT_OQ);
                best_d0 = _mm256_blendv_ps(best_d0, d0, m0);
                best_k0 = _mm256_blendv_epi8(best_k0, kv, _mm256_castps_si256(m0));

                let dr = _mm256_sub_ps(r1, pr);
                let dg = _mm256_sub_ps(g1, pg);
                let db = _mm256_sub_ps(b1, pb);
                let d1 = _mm256_fmadd_ps(db, db, _mm256_fmadd_ps(dg, dg, _mm256_mul_ps(dr, dr)));
                let m1 = _mm256_cmp_ps(d1, best_d1, _CMP_LT_OQ);
                best_d1 = _mm256_blendv_ps(best_d1, d1, m1);
                best_k1 = _mm256_blendv_epi8(best_k1, kv, _mm256_castps_si256(m1));
            }

            let err = hsum_ps(_mm256_add_ps(best_d0, best_d1));
            let bits = pack_idx_bits(best_k0, best_k1);
            (bits, err, best_k0, best_k1)
        }
    }

    // SAFETY: `px` is 64 bytes (`[[u8; 4]; 16]`), so two unaligned 32-byte loads
    // cover it exactly; AVX2+FMA are enabled by `#[target_feature]`.
    unsafe {
        let ptr = px.as_ptr() as *const __m256i;
        let p0 = _mm256_loadu_si256(ptr);
        let p1 = _mm256_loadu_si256(ptr.add(1));

        // Fast solid-block check ignoring alpha.
        let rgb_mask = _mm256_set1_epi32(0x00ff_ffff);
        let m0 = _mm256_and_si256(p0, rgb_mask);
        let m1 = _mm256_and_si256(p1, rgb_mask);
        let first_rgb = (u32::from_le_bytes(px[0]) & 0x00ff_ffff) as i32;
        let first_v = _mm256_set1_epi32(first_rgb);
        let eq = _mm256_and_si256(_mm256_cmpeq_epi32(m0, first_v), _mm256_cmpeq_epi32(m1, first_v));
        if _mm256_movemask_epi8(eq) == -1 {
            return encode_solid(px[0]);
        }

        let ff = _mm256_set1_epi32(0xff);
        let r0 = _mm256_cvtepi32_ps(_mm256_and_si256(p0, ff));
        let r1 = _mm256_cvtepi32_ps(_mm256_and_si256(p1, ff));
        let g0 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(p0, 8), ff));
        let g1 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(p1, 8), ff));
        let b0 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(p0, 16), ff));
        let b1 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(p1, 16), ff));

        // Covariance sums in f32 (exact: max sum is 16 * 255^2 = 1_040_400 < 2^24).
        let [sr, sg, sb, srr] = hsum4_ps(
            _mm256_add_ps(r0, r1),
            _mm256_add_ps(g0, g1),
            _mm256_add_ps(b0, b1),
            _mm256_fmadd_ps(r1, r1, _mm256_mul_ps(r0, r0)),
        );
        let [srg, srb, sgg, sgb] = hsum4_ps(
            _mm256_fmadd_ps(r1, g1, _mm256_mul_ps(r0, g0)),
            _mm256_fmadd_ps(r1, b1, _mm256_mul_ps(r0, b0)),
            _mm256_fmadd_ps(g1, g1, _mm256_mul_ps(g0, g0)),
            _mm256_fmadd_ps(g1, b1, _mm256_mul_ps(g0, b0)),
        );
        let sbb = hsum_ps(_mm256_fmadd_ps(b1, b1, _mm256_mul_ps(b0, b0)));

        const INV16: f32 = 1.0 / 16.0;
        let cov = [
            srr - sr * sr * INV16,
            srg - sr * sg * INV16,
            srb - sr * sb * INV16,
            sgg - sg * sg * INV16,
            sgb - sg * sb * INV16,
            sbb - sb * sb * INV16,
        ];
        let mut axis = [0.9f32, 1.0, 0.7];
        for _ in 0..4 {
            let v = [
                cov[0] * axis[0] + cov[1] * axis[1] + cov[2] * axis[2],
                cov[1] * axis[0] + cov[3] * axis[1] + cov[4] * axis[2],
                cov[2] * axis[0] + cov[4] * axis[1] + cov[5] * axis[2],
            ];
            let m = v[0].abs().max(v[1].abs()).max(v[2].abs());
            if m < 1e-6 {
                break;
            }
            let inv_m = 1.0 / m;
            axis = [v[0] * inv_m, v[1] * inv_m, v[2] * inv_m];
        }

        // Project all 16 pixels onto principal axis to locate extreme endpoints.
        let ax = _mm256_set1_ps(axis[0]);
        let ay = _mm256_set1_ps(axis[1]);
        let az = _mm256_set1_ps(axis[2]);
        let t0 = _mm256_fmadd_ps(b0, az, _mm256_fmadd_ps(g0, ay, _mm256_mul_ps(r0, ax)));
        let t1 = _mm256_fmadd_ps(b1, az, _mm256_fmadd_ps(g1, ay, _mm256_mul_ps(r1, ax)));

        let vmin = _mm256_min_ps(t0, t1);
        let vmax = _mm256_max_ps(t0, t1);
        let mut lo_v = _mm_min_ps(_mm256_castps256_ps128(vmin), _mm256_extractf128_ps(vmin, 1));
        lo_v = _mm_min_ps(lo_v, _mm_movehl_ps(lo_v, lo_v));
        lo_v = _mm_min_ps(lo_v, _mm_shuffle_ps(lo_v, lo_v, 1));
        let lo_bcast = _mm256_broadcastss_ps(lo_v);

        let mut hi_v = _mm_max_ps(_mm256_castps256_ps128(vmax), _mm256_extractf128_ps(vmax, 1));
        hi_v = _mm_max_ps(hi_v, _mm_movehl_ps(hi_v, hi_v));
        hi_v = _mm_max_ps(hi_v, _mm_shuffle_ps(hi_v, hi_v, 1));
        let hi_bcast = _mm256_broadcastss_ps(hi_v);

        let lo_mask = (_mm256_movemask_ps(_mm256_cmp_ps(t0, lo_bcast, _CMP_EQ_OQ)) as u32)
            | ((_mm256_movemask_ps(_mm256_cmp_ps(t1, lo_bcast, _CMP_EQ_OQ)) as u32) << 8);
        let hi_mask = (_mm256_movemask_ps(_mm256_cmp_ps(t0, hi_bcast, _CMP_EQ_OQ)) as u32)
            | ((_mm256_movemask_ps(_mm256_cmp_ps(t1, hi_bcast, _CMP_EQ_OQ)) as u32) << 8);
        let lo_i = (lo_mask.trailing_zeros() as usize).min(15);
        let hi_i = (hi_mask.trailing_zeros() as usize).min(15);

        let pack_rgb565 = |r: f32, g: f32, b: f32| -> u16 {
            let qr = (r.clamp(0.0, 255.0) * (31.0 / 255.0) + 0.5) as u16;
            let qg = (g.clamp(0.0, 255.0) * (63.0 / 255.0) + 0.5) as u16;
            let qb = (b.clamp(0.0, 255.0) * (31.0 / 255.0) + 0.5) as u16;
            (qr << 11) | (qg << 5) | qb
        };
        let (mut c0, mut c1) = (
            pack_rgb565(f32::from(px[hi_i][0]), f32::from(px[hi_i][1]), f32::from(px[hi_i][2])),
            pack_rgb565(f32::from(px[lo_i][0]), f32::from(px[lo_i][1]), f32::from(px[lo_i][2])),
        );
        let (mut bits, err, k0, k1) = pick4_avx2(r0, r1, g0, g1, b0, b1, (c0, c1));

        if err > 0.0 {
            // Vectorised least-squares refit: map index 0->1, 1->0, 2->2/3, 3->1/3
            // via lane-local permute (`vpermilps`) on a 4-float weight register.
            let w_lut = _mm256_setr_ps(1.0, 0.0, 2.0 / 3.0, 1.0 / 3.0, 1.0, 0.0, 2.0 / 3.0, 1.0 / 3.0);
            let a0 = _mm256_permutevar_ps(w_lut, k0);
            let a1 = _mm256_permutevar_ps(w_lut, k1);
            let one = _mm256_set1_ps(1.0);
            let bb0 = _mm256_sub_ps(one, a0);
            let bb1 = _mm256_sub_ps(one, a1);

            let [aa, bb, ab, ax0] = hsum4_ps(
                _mm256_fmadd_ps(a1, a1, _mm256_mul_ps(a0, a0)),
                _mm256_fmadd_ps(bb1, bb1, _mm256_mul_ps(bb0, bb0)),
                _mm256_fmadd_ps(a1, bb1, _mm256_mul_ps(a0, bb0)),
                _mm256_fmadd_ps(a1, r1, _mm256_mul_ps(a0, r0)),
            );
            let det = aa * bb - ab * ab;
            if det.abs() >= 1e-3 {
                let ax1 = hsum_ps(_mm256_fmadd_ps(a1, g1, _mm256_mul_ps(a0, g0)));
                let ax2 = hsum_ps(_mm256_fmadd_ps(a1, b1, _mm256_mul_ps(a0, b0)));
                let bx0 = sr - ax0;
                let bx1 = sg - ax1;
                let bx2 = sb - ax2;
                let f = 1.0 / det;
                let n0 = pack_rgb565((ax0 * bb - bx0 * ab) * f, (ax1 * bb - bx1 * ab) * f, (ax2 * bb - bx2 * ab) * f);
                let n1 = pack_rgb565((bx0 * aa - ax0 * ab) * f, (bx1 * aa - ax1 * ab) * f, (bx2 * aa - ax2 * ab) * f);
                if n0 != c0 || n1 != c1 {
                    let (nbits, nerr, _, _) = pick4_avx2(r0, r1, g0, g1, b0, b1, (n0, n1));
                    if nerr < err {
                        (c0, c1, bits) = (n0, n1, nbits);
                    }
                }
            }
        }
        let (ec0, ec1, ebits) = if c0 > c1 {
            (c0, c1, bits)
        } else if c0 < c1 {
            (c1, c0, bits ^ 0x5555_5555)
        } else {
            (c0, c1, 0)
        };
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&ec0.to_le_bytes());
        out[2..4].copy_from_slice(&ec1.to_le_bytes());
        out[4..8].copy_from_slice(&ebits.to_le_bytes());
        out
    }
}

/// Encode one 4x4 block of RGBA8, row-major, as a BC1 block.
///
/// With `punchthrough`, a pixel with alpha 0 is encoded as BC1's transparent
/// black, which is exactly what ETC2's punch-through alpha decodes it to.
pub fn bc1(px: &Px, punchthrough: bool) -> [u8; 8] {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma")
        && (!punchthrough || px.iter().all(|p| p[3] != 0))
    {
        // SAFETY: AVX2 and FMA were just checked, and no pixel is transparent.
        return unsafe { bc1_opaque_avx2(px) };
    }
    bc1_scalar(px, punchthrough)
}

fn bc1_scalar(px: &Px, punchthrough: bool) -> [u8; 8] {
    let transparent = if punchthrough {
        let mut m = 0u16;
        for (i, p) in px.iter().enumerate() {
            if p[3] == 0 {
                m |= 1 << i;
            }
        }
        m
    } else {
        0
    };
    let opaque = !transparent;
    if opaque == 0 {
        // Three-colour mode (c0 <= c1), every index 3.
        return pack_bits(0, 0, 0xFFFF_FFFF);
    }
    let first = px[opaque.trailing_zeros() as usize];
    let first_rgb = u32::from_le_bytes(first) & 0x00ff_ffff;
    let solid = if transparent == 0 {
        px.iter().all(|&p| (u32::from_le_bytes(p) & 0x00ff_ffff) == first_rgb)
    } else {
        (0..16).all(|i| opaque & (1 << i) == 0 || (u32::from_le_bytes(px[i]) & 0x00ff_ffff) == first_rgb)
    };

    if transparent != 0 {
        // Three-colour mode: c0 <= c1, index 3 transparent, 2 the midpoint.
        let (hi, lo) = if solid {
            let c = first.map(f32::from);
            ([c[0], c[1], c[2]], [c[0], c[1], c[2]])
        } else {
            principal_endpoints(px, opaque)
        };
        let (mut c0, mut c1) = (pack565(lo), pack565(hi));
        if c0 > c1 {
            std::mem::swap(&mut c0, &mut c1);
        }
        let (mut idx, _) = pick(px, opaque, &palette(c0, c1, false), 3);
        for (i, v) in idx.iter_mut().enumerate() {
            if transparent & (1 << i) != 0 {
                *v = 3;
            }
        }
        return pack(c0, c1, &idx);
    }

    if solid {
        return encode_solid(first);
    }

    let (hi, lo) = principal_endpoints(px, 0xffff);
    let (mut c0, mut c1) = (pack565(hi), pack565(lo));
    let (mut idx, err) = pick4_all(px, &palette(c0, c1, true));
    if let Some((r0, r1)) = (err > 0).then(|| refit(px, &idx)).flatten() {
        let (n0, n1) = (pack565(r0), pack565(r1));
        if n0 != c0 || n1 != c1 {
            let (nidx, nerr) = pick4_all(px, &palette(n0, n1, true));
            if nerr < err {
                (c0, c1, idx) = (n0, n1, nidx);
            }
        }
    }
    four_colour(c0, c1, idx)
}

/// Encode sixteen 8-bit values as a BC4 block (the alpha half of BC3), using
/// the eight-value mode with the block's own extremes as endpoints.
#[inline]
pub fn bc4(values: &[u8; 16]) -> [u8; 8] {
    let mut lo = 255u8;
    let mut hi = 0u8;
    for &v in values {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let mut out = [0u8; 8];
    out[0] = hi;
    out[1] = lo;
    if hi == lo {
        return out;
    }
    // a0 > a1: step k from a0 (k = 0) to a1 (k = 7) is index 0, 2..=7, 1.
    let range = usize::from(hi - lo);
    let half = (range >> 1) as u32;
    let recip = BC4_RECIP[range];
    let hi_u = u32::from(hi);
    let mut bits = 0u64;
    for (i, &v) in values.iter().enumerate() {
        let k = (((hi_u - u32::from(v)) * 7 + half) * recip) >> 20;
        bits |= BC4_INDEX[k as usize] << (3 * i);
    }
    out[2..8].copy_from_slice(&bits.to_le_bytes()[..6]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_bc1(block: &[u8; 8], bc3_colour: bool) -> Px {
        let c0 = u16::from_le_bytes([block[0], block[1]]);
        let c1 = u16::from_le_bytes([block[2], block[3]]);
        let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let four = bc3_colour || c0 > c1;
        let pal = palette(c0, c1, four);
        std::array::from_fn(|i| {
            let k = ((bits >> (2 * i)) & 3) as usize;
            if !four && k == 3 {
                [0, 0, 0, 0]
            } else {
                [pal[k][0] as u8, pal[k][1] as u8, pal[k][2] as u8, 255]
            }
        })
    }

    fn decode_bc4(block: &[u8; 8]) -> [u8; 16] {
        let (a0, a1) = (i32::from(block[0]), i32::from(block[1]));
        let mut bits = [0u8; 8];
        bits[..6].copy_from_slice(&block[2..8]);
        let bits = u64::from_le_bytes(bits);
        std::array::from_fn(|i| {
            let k = ((bits >> (3 * i)) & 7) as i32;
            (match k {
                0 => a0,
                1 => a1,
                k if a0 > a1 => ((8 - k) * a0 + (k - 1) * a1) / 7,
                6 => 0,
                7 => 255,
                k => ((6 - k) * a0 + (k - 1) * a1) / 5,
            }) as u8
        })
    }

    fn max_err(a: &Px, b: &Px) -> i32 {
        (0..16).flat_map(|i| (0..4).map(move |j| (i32::from(a[i][j]) - i32::from(b[i][j])).abs())).max().unwrap()
    }

    #[test]
    fn a_flat_colour_survives_to_within_two_levels() {
        for c in [[0, 0, 0], [255, 255, 255], [127, 64, 200], [13, 250, 77], [128, 128, 128]] {
            let px: Px = [[c[0], c[1], c[2], 255]; 16];
            let out = decode_bc1(&bc1(&px, false), false);
            assert!(max_err(&px, &out) <= 2, "{c:?} -> {:?}", out[0]);
            assert!(max_err(&px, &decode_bc1(&bc1(&px, false), true)) <= 2, "{c:?} as BC3 colour");
        }
    }

    #[test]
    fn a_two_colour_block_is_exact_where_565_can_hold_it() {
        let a = [unpack565(0xf800), unpack565(0x07e0)].map(|c| [c[0] as u8, c[1] as u8, c[2] as u8, 255]);
        let px: Px = std::array::from_fn(|i| a[(i / 3) % 2]);
        assert_eq!(max_err(&px, &decode_bc1(&bc1(&px, false), false)), 0);
    }

    #[test]
    fn a_gradient_stays_close() {
        let px: Px = std::array::from_fn(|i| {
            let v = (i * 16) as u8;
            [v, v / 2, 255 - v, 255]
        });
        // Sixteen evenly spaced values over 240 levels into four palette
        // entries: the best possible worst case is 240 / 6 = 40.
        assert!(max_err(&px, &decode_bc1(&bc1(&px, false), false)) <= 44);
        assert!(max_err(&px, &decode_bc1(&bc1(&px, false), true)) <= 44);
    }

    #[test]
    fn punchthrough_keeps_transparent_pixels_transparent_and_black() {
        let px: Px = std::array::from_fn(|i| if i % 3 == 0 { [0, 0, 0, 0] } else { [200, 100, 50, 255] });
        let out = decode_bc1(&bc1(&px, true), false);
        for i in 0..16 {
            if i % 3 == 0 {
                assert_eq!(out[i], [0, 0, 0, 0], "pixel {i}");
            } else {
                assert_eq!(out[i][3], 255, "pixel {i}");
                assert!(max_err(&[px[i]; 16], &[out[i]; 16]) <= 8, "pixel {i}: {:?}", out[i]);
            }
        }
        assert!(decode_bc1(&bc1(&[[0; 4]; 16], true), false).iter().all(|p| *p == [0; 4]));
    }

    #[test]
    fn without_punchthrough_nothing_decodes_transparent() {
        let px: Px = std::array::from_fn(|i| [(i * 9) as u8, 40, (255 - i * 9) as u8, 255]);
        let out = decode_bc1(&bc1(&px, false), false);
        assert!(out.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn alpha_round_trips_to_within_its_step() {
        for values in [
            [7u8; 16],
            std::array::from_fn(|i| (i * 17) as u8),
            std::array::from_fn(|i| if i % 2 == 0 { 0 } else { 255 }),
        ] {
            let out = decode_bc4(&bc4(&values));
            let lo = *values.iter().min().unwrap();
            let hi = *values.iter().max().unwrap();
            let step = i32::from(hi - lo) / 14 + 1;
            for i in 0..16 {
                assert!((i32::from(values[i]) - i32::from(out[i])).abs() <= step, "{values:?} -> {out:?}");
            }
        }
    }

    #[test]
    fn bc4_reciprocal_table_is_bit_exact_for_all_ranges() {
        for range in 1u32..=255 {
            let half = range / 2;
            let recip = BC4_RECIP[range as usize];
            for d in 0..=range {
                let exact = (d * 7 + half) / range;
                let fast = ((d * 7 + half) * recip) >> 20;
                assert_eq!(fast, exact, "range={range} d={d}");
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_bc1_matches_scalar_quality() {
        if !std::arch::is_x86_feature_detected!("avx2") || !std::arch::is_x86_feature_detected!("fma") {
            return;
        }
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        for block_idx in 0..500 {
            let mut px = [[0u8; 4]; 16];
            if block_idx < 20 {
                let c = [(block_idx * 13) as u8, (block_idx * 7) as u8, (255 - block_idx * 11) as u8, 255];
                px = [c; 16];
            } else {
                for p in &mut px {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    *p = [(s >> 8) as u8, (s >> 16) as u8, (s >> 24) as u8, 255];
                }
            }
            let scalar = bc1_scalar(&px, false);
            // SAFETY: AVX2 and FMA were checked at the top of the test.
            let simd = unsafe { bc1_opaque_avx2(&px) };
            let sse = |blk: &[u8; 8]| -> i64 {
                let out = decode_bc1(blk, false);
                (0..16)
                    .map(|i| {
                        (0..3)
                            .map(|j| {
                                let d = i64::from(px[i][j]) - i64::from(out[i][j]);
                                d * d
                            })
                            .sum::<i64>()
                    })
                    .sum()
            };
            let (e_s, e_v) = (sse(&scalar), sse(&simd));
            // Allow at most tiny tie-break differences from FMA rounding.
            assert!((e_s - e_v).abs() <= e_s / 20 + 64, "block {block_idx}: scalar sse={e_s}, avx2 sse={e_v}");
        }
    }

    /// Quality and speed on real textures: `CORDIAL_BC_CORPUS=<dir of
    /// <fmt>_<w>x<h>_*.etc level-0 block dumps> cargo test --release
    /// corpus -- --ignored --nocapture`. Prints PSNR of the BC re-encode against
    /// the ETC2 decode, and nanoseconds per texel for decoding to RGBA8 and for
    /// re-encoding, each single-threaded.
    #[test]
    #[ignore]
    fn corpus() {
        use super::super::etc_decode::{decode_region, transcode_region, EtcFormat, Surface};
        let dir = std::env::var("CORDIAL_BC_CORPUS").expect("CORDIAL_BC_CORPUS");
        let step: usize = std::env::var("CORDIAL_BC_STEP").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        names.sort();
        let (mut texels, mut dec_ns, mut enc_ns) = (0u128, 0u128, 0u128);
        let mut psnrs: Vec<(f64, String)> = Vec::new();
        let (mut sse_all, mut n_all) = (0f64, 0f64);
        for path in names.iter().step_by(step) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let mut parts = name.split('_');
            let fmt = match parts.next().unwrap() {
                "147" | "148" => EtcFormat::Rgb8,
                "149" | "150" => EtcFormat::Rgb8A1,
                _ => EtcFormat::Rgba8,
            };
            let (w, h) = parts.next().unwrap().split_once('x').unwrap();
            let (w, h): (usize, usize) = (w.parse().unwrap(), h.parse().unwrap());
            let data = std::fs::read(path).unwrap();
            let src = Surface { data: &data, row_blocks: w.div_ceil(4), rows_of_blocks: h.div_ceil(4) };
            let mut rgba = vec![0u8; w * h * 4];
            let t = std::time::Instant::now();
            decode_region(fmt, &src, w, h, &mut rgba).unwrap();
            dec_ns += t.elapsed().as_nanos();
            let mut bc = vec![0u8; data.len()];
            let t = std::time::Instant::now();
            transcode_region(fmt, &src, w, h, &mut bc).unwrap();
            enc_ns += t.elapsed().as_nanos();
            texels += (w * h) as u128;
            let bb = fmt.block_bytes();
            let (mut sse, mut n) = (0f64, 0f64);
            for by in 0..h / 4 {
                for bx in 0..w / 4 {
                    let blk = &bc[(by * w.div_ceil(4) + bx) * bb..][..bb];
                    let colour: [u8; 8] = blk[bb - 8..].try_into().unwrap();
                    let mut out = decode_bc1(&colour, bb == 16);
                    if bb == 16 {
                        let a = decode_bc4(&blk[..8].try_into().unwrap());
                        for (texel, alpha) in out.iter_mut().zip(a) {
                            texel[3] = alpha;
                        }
                    }
                    for (i, texel) in out.iter().enumerate() {
                        let o = ((by * 4 + i / 4) * w + bx * 4 + i % 4) * 4;
                        let channels = if fmt == EtcFormat::Rgb8 { 3 } else { 4 };
                        for j in 0..channels {
                            let d = f64::from(rgba[o + j]) - f64::from(texel[j]);
                            sse += d * d;
                            n += 1.0;
                        }
                    }
                }
            }
            sse_all += sse;
            n_all += n;
            let psnr = if sse == 0.0 { 99.0 } else { 10.0 * (255f64 * 255.0 / (sse / n)).log10() };
            psnrs.push((psnr, name));
        }
        psnrs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let pct = |q: f64| psnrs[((psnrs.len() - 1) as f64 * q) as usize].0;
        println!(
            "{} textures, {:.1} Mtexels; PSNR vs ETC2 decode: overall {:.2} dB, p5 {:.2}, median {:.2}, worst {:.2} ({})",
            psnrs.len(),
            texels as f64 / 1e6,
            10.0 * (255f64 * 255.0 / (sse_all / n_all)).log10(),
            pct(0.05),
            pct(0.5),
            psnrs[0].0,
            psnrs[0].1
        );
        println!(
            "single thread: decode to RGBA8 {:.2} ns/texel, re-encode as BC {:.2} ns/texel",
            dec_ns as f64 / texels as f64,
            enc_ns as f64 / texels as f64
        );
    }
}
