#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EtcFormat {
    Rgb8,
    Rgb8A1,
    Rgba8,
    R11,
    R11Signed,
    Rg11,
    Rg11Signed,
}

impl EtcFormat {
    pub fn block_bytes(self) -> usize {
        match self {
            EtcFormat::Rgb8 | EtcFormat::Rgb8A1 | EtcFormat::R11 | EtcFormat::R11Signed => 8,
            EtcFormat::Rgba8 | EtcFormat::Rg11 | EtcFormat::Rg11Signed => 16,
        }
    }

    pub fn texel_bytes(self) -> usize {
        match self {
            EtcFormat::Rgb8 | EtcFormat::Rgb8A1 | EtcFormat::Rgba8 => 4,
            EtcFormat::R11 | EtcFormat::R11Signed => 2,
            EtcFormat::Rg11 | EtcFormat::Rg11Signed => 4,
        }
    }
}

const INTENSITY: [[i32; 2]; 8] = [[2, 8], [5, 17], [9, 29], [13, 42], [18, 60], [24, 80], [33, 106], [47, 183]];

const DISTANCE: [i32; 8] = [3, 6, 11, 16, 23, 32, 41, 64];

const EAC_MODIFIERS: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];

fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn ext4(v: u8) -> i32 {
    i32::from(v) * 17
}

fn ext5(v: i32) -> i32 {
    (v << 3) | (v >> 2)
}

fn ext6(v: u8) -> i32 {
    let v = i32::from(v);
    (v << 2) | (v >> 4)
}

fn ext7(v: u8) -> i32 {
    let v = i32::from(v);
    (v << 1) | (v >> 6)
}

fn signed3(v: u8) -> i32 {
    let v = i32::from(v & 7);
    if v >= 4 {
        v - 8
    } else {
        v
    }
}

pub fn decode_etc2_rgb(block: &[u8], punchthrough: bool, out: &mut [[u8; 4]; 16]) {
    let b0 = block[0];
    let b1 = block[1];
    let b2 = block[2];
    let b3 = block[3];
    let lo = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
    let bit33 = (b3 >> 1) & 1 != 0;
    let (differential, opaque) = if punchthrough { (true, bit33) } else { (bit33, true) };

    if !differential {
        let c1 = [ext4(b0 >> 4), ext4(b1 >> 4), ext4(b2 >> 4)];
        let c2 = [ext4(b0 & 0xF), ext4(b1 & 0xF), ext4(b2 & 0xF)];
        subblocks(c1, c2, b3, lo, true, out);
        return;
    }

    let r = i32::from(b0 >> 3);
    let g = i32::from(b1 >> 3);
    let b = i32::from(b2 >> 3);
    let r2 = r + signed3(b0);
    let g2 = g + signed3(b1);
    let b2c = b + signed3(b2);

    if !(0..=31).contains(&r2) {
        let c1 = [ext4((((b0 >> 3) & 3) << 2) | (b0 & 3)), ext4(b1 >> 4), ext4(b1 & 0xF)];
        let c2 = [ext4(b2 >> 4), ext4(b2 & 0xF), ext4(b3 >> 4)];
        let d = DISTANCE[usize::from((((b3 >> 2) & 3) << 1) | (b3 & 1))];
        let paint = [c1, add(c2, d), c2, add(c2, -d)];
        paint_block(&paint, lo, opaque, out);
    } else if !(0..=31).contains(&g2) {
        let r1 = (b0 >> 3) & 0xF;
        let g1 = ((b0 & 7) << 1) | ((b1 >> 4) & 1);
        let bl1 = (b1 & 8) | ((b1 & 3) << 1) | (b2 >> 7);
        let r2h = (b2 >> 3) & 0xF;
        let g2h = ((b2 & 7) << 1) | (b3 >> 7);
        let bl2 = (b3 >> 3) & 0xF;
        let v1 = (u32::from(r1) << 8) | (u32::from(g1) << 4) | u32::from(bl1);
        let v2 = (u32::from(r2h) << 8) | (u32::from(g2h) << 4) | u32::from(bl2);
        let idx = (((b3 >> 2) & 1) << 2) | ((b3 & 1) << 1) | u8::from(v1 >= v2);
        let d = DISTANCE[usize::from(idx)];
        let c1 = [ext4(r1), ext4(g1), ext4(bl1)];
        let c2 = [ext4(r2h), ext4(g2h), ext4(bl2)];
        let paint = [add(c1, d), add(c1, -d), add(c2, d), add(c2, -d)];
        paint_block(&paint, lo, opaque, out);
    } else if !(0..=31).contains(&b2c) {
        let ro = ext6((b0 >> 1) & 0x3F);
        let go = ext7(((b0 & 1) << 6) | ((b1 >> 1) & 0x3F));
        let bo = ext6(((b1 & 1) << 5) | (((b2 >> 3) & 3) << 3) | ((b2 & 3) << 1) | (b3 >> 7));
        let rh = ext6((((b3 >> 2) & 0x1F) << 1) | (b3 & 1));
        let gh = ext7(((lo >> 25) & 0x7F) as u8);
        let bh = ext6(((lo >> 19) & 0x3F) as u8);
        let rv = ext6(((lo >> 13) & 0x3F) as u8);
        let gv = ext7(((lo >> 6) & 0x7F) as u8);
        let bv = ext6((lo & 0x3F) as u8);
        planar([ro, go, bo], [rh, gh, bh], [rv, gv, bv], out);
    } else {
        let c1 = [ext5(r), ext5(g), ext5(b)];
        let c2 = [ext5(r2), ext5(g2), ext5(b2c)];
        subblocks(c1, c2, b3, lo, opaque, out);
    }
}

fn add(c: [i32; 3], d: i32) -> [i32; 3] {
    [c[0] + d, c[1] + d, c[2] + d]
}

/// `(x * (h - o) + y * (v - o) + 4 * o + 2) >> 2` per channel, stepped rather
/// than multiplied out, on four `i16` lanes (the fourth is alpha, always 255) so
/// that the compiler can do a texel in one vector register.
fn planar(o: [i32; 3], h: [i32; 3], v: [i32; 3], out: &mut [[u8; 4]; 16]) {
    let dx: [i16; 4] = std::array::from_fn(|c| if c < 3 { (h[c] - o[c]) as i16 } else { 0 });
    let dy: [i16; 4] = std::array::from_fn(|c| if c < 3 { (v[c] - o[c]) as i16 } else { 0 });
    let mut row: [i16; 4] = std::array::from_fn(|c| if c < 3 { (4 * o[c] + 2) as i16 } else { 4 * 255 });
    for line in out.as_chunks_mut::<4>().0 {
        let mut at = row;
        for texel in line {
            *texel = at.map(|c| (c >> 2).clamp(0, 255) as u8);
            at = std::array::from_fn(|c| at[c] + dx[c]);
        }
        row = std::array::from_fn(|c| row[c] + dy[c]);
    }
}

fn rgb(c: [i32; 3]) -> [u8; 4] {
    [clamp8(c[0]), clamp8(c[1]), clamp8(c[2]), 255]
}

/// Paint each texel with `palette[its index]`, taking the second four entries
/// for the texels set in `second`. A block holds eight colours at most, so they
/// are clamped once rather than per texel, an idea taken from mocktail's pull
/// request 255 (Apache-2.0). Bit `x * 4 + y` is texel `(x, y)`.
fn paint_texels(palette: &[[u8; 4]; 8], lo: u32, second: u32, out: &mut [[u8; 4]; 16]) {
    for i in 0..16 {
        let index = ((lo >> (i + 15)) & 2) | ((lo >> i) & 1);
        let half = ((second >> i) & 1) << 2;
        out[(i & 3) * 4 + (i >> 2)] = palette[(half | index) as usize];
    }
}

fn paint_block(paint: &[[i32; 3]; 4], lo: u32, opaque: bool, out: &mut [[u8; 4]; 16]) {
    let mut palette = [[0u8; 4]; 8];
    for (slot, &c) in palette.iter_mut().zip(paint) {
        *slot = rgb(c);
    }
    if !opaque {
        palette[2] = [0; 4];
    }
    paint_texels(&palette, lo, 0, out);
}

fn subblocks(c1: [i32; 3], c2: [i32; 3], b3: u8, lo: u32, opaque: bool, out: &mut [[u8; 4]; 16]) {
    let mut palette = [[0u8; 4]; 8];
    for (half, (base, table)) in [(c1, b3 >> 5), (c2, (b3 >> 2) & 7)].into_iter().enumerate() {
        let [small, large] = INTENSITY[usize::from(table)];
        // A punch-through block that is not opaque gives up the small modifier:
        // index 0 is the base colour and index 2 is transparent black.
        let modifiers = if opaque { [small, large, -small, -large] } else { [0, large, 0, -large] };
        let colours = &mut palette[half * 4..half * 4 + 4];
        for (slot, m) in colours.iter_mut().zip(modifiers) {
            *slot = rgb(add(base, m));
        }
        if !opaque {
            colours[2] = [0; 4];
        }
    }
    // Flipped, the second sub-block is the bottom two rows; else the right two columns.
    let second = if b3 & 1 != 0 { 0xCCCC } else { 0xFF00 };
    paint_texels(&palette, lo, second, out);
}

fn eac_parts(block: &[u8]) -> (u8, i32, &'static [i32; 8], u64) {
    let bits = u64::from_be_bytes([0, 0, block[2], block[3], block[4], block[5], block[6], block[7]]);
    (block[0], i32::from(block[1] >> 4), &EAC_MODIFIERS[usize::from(block[1] & 0xF)], bits)
}

fn eac_index(bits: u64, x: usize, y: usize) -> usize {
    let i = x * 4 + y;
    ((bits >> (45 - 3 * i)) & 7) as usize
}

fn decode_eac_alpha_plane(block: &[u8], out: &mut [u8; 16]) {
    let (base, mult, table, bits) = eac_parts(block);
    for y in 0..4 {
        for x in 0..4 {
            out[y * 4 + x] = clamp8(i32::from(base) + table[eac_index(bits, x, y)] * mult);
        }
    }
}

pub fn decode_eac_alpha(block: &[u8], out: &mut [[u8; 4]; 16]) {
    let (base, mult, table, bits) = eac_parts(block);
    for y in 0..4 {
        for x in 0..4 {
            out[y * 4 + x][3] = clamp8(i32::from(base) + table[eac_index(bits, x, y)] * mult);
        }
    }
}

pub fn decode_eac11(block: &[u8], signed: bool, out: &mut [u16; 16]) {
    let (base, mult, table, bits) = eac_parts(block);
    for y in 0..4 {
        for x in 0..4 {
            let m = table[eac_index(bits, x, y)];
            let step = if mult == 0 { m } else { m * mult * 8 };
            out[y * 4 + x] = if signed {
                let b = i32::from(base as i8).max(-127);
                let v = (b * 8 + step).clamp(-1023, 1023);
                let mag = v.abs();
                let wide = (mag << 5) | (mag >> 5);
                (if v < 0 { -wide } else { wide }) as i16 as u16
            } else {
                let v = (i32::from(base) * 8 + 4 + step).clamp(0, 2047);
                ((v << 5) | (v >> 6)) as u16
            };
        }
    }
}

pub fn decode_block(format: EtcFormat, block: &[u8], out: &mut [u8; 64]) {
    match format {
        EtcFormat::Rgb8 | EtcFormat::Rgb8A1 | EtcFormat::Rgba8 => {
            let mut px = [[0u8; 4]; 16];
            if format == EtcFormat::Rgba8 {
                decode_etc2_rgb(&block[8..16], false, &mut px);
                decode_eac_alpha(&block[0..8], &mut px);
            } else {
                decode_etc2_rgb(&block[0..8], format == EtcFormat::Rgb8A1, &mut px);
            }
            for (i, p) in px.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(p);
            }
        }
        EtcFormat::R11 | EtcFormat::R11Signed => {
            let mut r = [0u16; 16];
            decode_eac11(&block[0..8], format == EtcFormat::R11Signed, &mut r);
            for (i, v) in r.iter().enumerate() {
                out[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        EtcFormat::Rg11 | EtcFormat::Rg11Signed => {
            let signed = format == EtcFormat::Rg11Signed;
            let mut r = [0u16; 16];
            let mut g = [0u16; 16];
            decode_eac11(&block[0..8], signed, &mut r);
            decode_eac11(&block[8..16], signed, &mut g);
            for i in 0..16 {
                out[i * 4..i * 4 + 2].copy_from_slice(&r[i].to_le_bytes());
                out[i * 4 + 2..i * 4 + 4].copy_from_slice(&g[i].to_le_bytes());
            }
        }
    }
}

pub struct Surface<'a> {
    pub data: &'a [u8],
    pub row_blocks: usize,
    pub rows_of_blocks: usize,
}

/// The region's size in blocks, once the source is known to hold all of it.
fn check_source(format: EtcFormat, src: &Surface<'_>, width: usize, height: usize) -> Result<(usize, usize), String> {
    let bw = width.div_ceil(4);
    let bh = height.div_ceil(4);
    if bw > src.row_blocks || bh > src.rows_of_blocks {
        return Err(format!("region {width}x{height} exceeds source {}x{} blocks", src.row_blocks, src.rows_of_blocks));
    }
    let need = ((bh - 1) * src.row_blocks + bw) * format.block_bytes();
    if src.data.len() < need {
        return Err(format!("source has {} bytes, region needs {need}", src.data.len()));
    }
    Ok((bw, bh))
}

/// Re-encode a region of ETC2 as BC1 (`Rgb8`, `Rgb8A1`) or BC3 (`Rgba8`),
/// `width.div_ceil(4)` blocks to a row with no padding. The blocks are the
/// same size as the source's and cover the same 4x4 texels, so a partial block
/// at a small mip is re-encoded whole, as the driver expects. EAC is not
/// handled: BC4 and BC5 hold 8 bits where EAC holds 11.
pub fn transcode_region(
    format: EtcFormat,
    src: &Surface<'_>,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), String> {
    use super::bc_encode::{bc1, bc4};
    let (bw, bh) = check_source(format, src, width, height)?;
    let bb = format.block_bytes();
    if dst.len() < bw * bh * bb {
        return Err(format!("destination has {} bytes, region needs {}", dst.len(), bw * bh * bb));
    }
    let mut px = [[0u8; 4]; 16];
    let mut alpha = [0u8; 16];
    for by in 0..bh {
        for bx in 0..bw {
            let s = &src.data[(by * src.row_blocks + bx) * bb..][..bb];
            let d = &mut dst[(by * bw + bx) * bb..][..bb];
            match format {
                EtcFormat::Rgb8 | EtcFormat::Rgb8A1 => {
                    let punch = format == EtcFormat::Rgb8A1;
                    decode_etc2_rgb(s, punch, &mut px);
                    d.copy_from_slice(&bc1(&px, punch));
                }
                EtcFormat::Rgba8 => {
                    decode_etc2_rgb(&s[8..16], false, &mut px);
                    decode_eac_alpha_plane(&s[0..8], &mut alpha);
                    d[0..8].copy_from_slice(&bc4(&alpha));
                    d[8..16].copy_from_slice(&bc1(&px, false));
                }
                _ => return Err(format!("{format:?} is not re-encoded as BC")),
            }
        }
    }
    Ok(())
}

pub fn decode_region(
    format: EtcFormat,
    src: &Surface<'_>,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), String> {
    let (bw, bh) = check_source(format, src, width, height)?;
    let bb = format.block_bytes();
    let tb = format.texel_bytes();
    if dst.len() < width * height * tb {
        return Err(format!("destination has {} bytes, region needs {}", dst.len(), width * height * tb));
    }
    std::thread_local! {
        static ROW_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let row_bytes = width * tb;
    let written_bytes = (bw * 4).min(width) * tb;
    let mut texels = [0u8; 64];
    ROW_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        let needed = 4 * row_bytes;
        if buf.len() < needed {
            buf.resize(needed, 0);
        }
        // Decode one 4-row band of blocks into cached RAM, then flush whole scanlines so
        // staging buffers mapped as write-combining receive sequential bursts.
        for by in 0..bh {
            let Some(rem_rows) = height.checked_sub(by * 4) else {
                break;
            };
            let rows = rem_rows.min(4);
            if rows == 0 {
                break;
            }
            for bx in 0..bw {
                let Some(rem_cols) = width.checked_sub(bx * 4) else {
                    continue;
                };
                let cols = rem_cols.min(4);
                if cols == 0 {
                    continue;
                }
                let off = (by * src.row_blocks + bx) * bb;
                decode_block(format, &src.data[off..off + bb], &mut texels);
                let copy_bytes = cols * tb;
                let dst_x = bx * 4 * tb;
                for y in 0..rows {
                    let s = y * 4 * tb;
                    let d = y * row_bytes + dst_x;
                    buf[d..d + copy_bytes].copy_from_slice(&texels[s..s + copy_bytes]);
                }
            }
            let dst_base = by * 4 * row_bytes;
            if written_bytes == row_bytes {
                let band_bytes = rows * row_bytes;
                dst[dst_base..dst_base + band_bytes].copy_from_slice(&buf[..band_bytes]);
            } else if written_bytes > 0 {
                for y in 0..rows {
                    let s = y * row_bytes;
                    let d = dst_base + s;
                    dst[d..d + written_bytes].copy_from_slice(&buf[s..s + written_bytes]);
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests;
