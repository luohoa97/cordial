//! BC1 and BC3 block encoders, for ETC2 textures re-encoded on drivers without
//! ETC2 (issue #292, ADR-049).
//!
//! Decoding ETC2 to RGBA8 costs eight times the video memory of the texture as
//! sent, four with alpha. BC1 and BC3 blocks are the same size as the ETC2
//! blocks they replace, so a re-encoded texture costs what Roblox meant it to.
//!
//! The encoder is the classic principal-axis fit with one least-squares
//! refinement, plus exact tables for single-colour blocks. That last part is
//! not optional polish: a flat area quantised straight to 5:6:5 bands visibly,
//! and Roblox textures are full of flat areas. Quality is bounded by a
//! re-encode of an already lossy texture; it is not a substitute for a real
//! offline BC compressor.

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

fn pack565(c: [f32; 3]) -> u16 {
    let q = |v: f32, max: f32| (v.clamp(0.0, 255.0) * max / 255.0 + 0.5) as u16;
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

fn palette(c0: u16, c1: u16, four: bool) -> [[i32; 3]; 4] {
    let (a, b) = (unpack565(c0), unpack565(c1));
    let mix = |wa: i32, wb: i32, d: i32| std::array::from_fn(|i| (wa * a[i] + wb * b[i]) / d);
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
        let mut best = (i32::MAX, 0u8);
        for (k, c) in pal.iter().take(choices).enumerate() {
            let d: i32 = (0..3).map(|j| (i32::from(px[i][j]) - c[j]).pow(2)).sum();
            if d < best.0 {
                best = (d, k as u8);
            }
        }
        idx[i] = best.1;
        total += i64::from(best.0);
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
        axis = v.map(|x| x / m);
    }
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
        for j in 0..3 {
            ax[j] += a * f32::from(px[i][j]);
            bx[j] += b * f32::from(px[i][j]);
        }
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-3 {
        return None;
    }
    let f = 1.0 / det;
    let c0 = std::array::from_fn(|j| (ax[j] * bb - bx[j] * ab) * f);
    let c1 = std::array::from_fn(|j| (bx[j] * aa - ax[j] * ab) * f);
    Some((c0, c1))
}

fn pack(c0: u16, c1: u16, idx: &[u8; 16]) -> [u8; 8] {
    let bits = idx.iter().enumerate().fold(0u32, |acc, (i, &v)| acc | (u32::from(v) << (2 * i)));
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&bits.to_le_bytes());
    out
}

/// A four-colour block: endpoints ordered `c0 > c1`, so that BC1 decodes it
/// in four-colour mode. (BC3's colour half is four-colour regardless.)
fn four_colour(c0: u16, c1: u16, idx: [u8; 16]) -> [u8; 8] {
    match c0.cmp(&c1) {
        std::cmp::Ordering::Greater => pack(c0, c1, &idx),
        // Swapping the ends swaps 0 with 1 and 2 with 3.
        std::cmp::Ordering::Less => pack(c1, c0, &idx.map(|i| i ^ 1)),
        // One colour: every index 0, which both modes decode as c0.
        std::cmp::Ordering::Equal => pack(c0, c1, &[0; 16]),
    }
}

/// Encode one 4x4 block of RGBA8, row-major, as a BC1 block.
///
/// With `punchthrough`, a pixel with alpha 0 is encoded as BC1's transparent
/// black, which is exactly what ETC2's punch-through alpha decodes it to.
pub fn bc1(px: &Px, punchthrough: bool) -> [u8; 8] {
    let transparent = if punchthrough { (0..16).filter(|&i| px[i][3] == 0).fold(0u16, |m, i| m | (1 << i)) } else { 0 };
    let opaque = !transparent;
    if opaque == 0 {
        // Three-colour mode (c0 <= c1), every index 3.
        return pack(0, 0, &[3; 16]);
    }
    let first = px[opaque.trailing_zeros() as usize];
    let rgb = |p: [u8; 4]| u32::from_le_bytes(p) & 0x00ff_ffff;
    let solid = (0..16).all(|i| opaque & (1 << i) == 0 || rgb(px[i]) == rgb(first));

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
        let t = solid_tables();
        let (r, g, b) = (t[0][first[0] as usize], t[1][first[1] as usize], t[0][first[2] as usize]);
        let c0 = (u16::from(r.0) << 11) | (u16::from(g.0) << 5) | u16::from(b.0);
        let c1 = (u16::from(r.1) << 11) | (u16::from(g.1) << 5) | u16::from(b.1);
        return four_colour(c0, c1, [2; 16]);
    }

    let (hi, lo) = principal_endpoints(px, 0xffff);
    let (mut c0, mut c1) = (pack565(hi), pack565(lo));
    let (mut idx, err) = pick(px, 0xffff, &palette(c0, c1, true), 4);
    if let Some((r0, r1)) = (err > 0).then(|| refit(px, &idx)).flatten() {
        let (n0, n1) = (pack565(r0), pack565(r1));
        let (nidx, nerr) = pick(px, 0xffff, &palette(n0, n1, true), 4);
        if nerr < err {
            (c0, c1, idx) = (n0, n1, nidx);
        }
    }
    four_colour(c0, c1, idx)
}

/// Encode sixteen 8-bit values as a BC4 block (the alpha half of BC3), using
/// the eight-value mode with the block's own extremes as endpoints.
pub fn bc4(values: &[u8; 16]) -> [u8; 8] {
    let (lo, hi) = values.iter().fold((255u8, 0u8), |(l, h), &v| (l.min(v), h.max(v)));
    let mut out = [0u8; 8];
    out[0] = hi;
    out[1] = lo;
    if hi == lo {
        return out;
    }
    // a0 > a1: step k from a0 (k = 0) to a1 (k = 7) is index 0, 2..=7, 1.
    let range = i32::from(hi - lo);
    let mut bits = 0u64;
    for (i, &v) in values.iter().enumerate() {
        let k = ((i32::from(hi - v) * 7 + range / 2) / range) as u64;
        let index = match k {
            0 => 0,
            7 => 1,
            k => k + 1,
        };
        bits |= index << (3 * i);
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
