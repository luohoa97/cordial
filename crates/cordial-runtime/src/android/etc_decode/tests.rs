use super::*;

type Vector = (&'static str, &'static str, &'static [u8], &'static [u8]);

const VECTORS: &[Vector] = &[
    (
        "rgb8",
        "H",
        &[0xf5, 0x4, 0xd8, 0xaf, 0x0, 0x36, 0x35, 0xed],
        &[
            174, 106, 0, 255, 251, 81, 149, 255, 174, 106, 0, 255, 174, 106, 0, 255, 251, 81, 149, 255, 123, 0, 21,
            255, 255, 234, 81, 255, 174, 106, 0, 255, 123, 0, 21, 255, 174, 106, 0, 255, 174, 106, 0, 255, 255,
            234, 81, 255, 174, 106, 0, 255, 174, 106, 0, 255, 255, 234, 81, 255, 255, 234, 81, 255,
        ],
    ),
    (
        "rgb8",
        "T",
        &[0xfb, 0x65, 0xf6, 0x73, 0xa7, 0xbd, 0x9d, 0xa6],
        &[
            255, 102, 119, 255, 255, 102, 119, 255, 249, 96, 113, 255, 255, 108, 125, 255, 255, 108, 125, 255, 249,
            96, 113, 255, 255, 102, 119, 255, 255, 102, 119, 255, 249, 96, 113, 255, 255, 102, 85, 255, 249, 96,
            113, 255, 255, 102, 85, 255, 255, 102, 119, 255, 249, 96, 113, 255, 255, 108, 125, 255, 249, 96, 113,
            255,
        ],
    ),
    (
        "rgb8",
        "differential",
        &[0x73, 0xdd, 0x8f, 0xdb, 0xec, 0xc7, 0x77, 0x73],
        &[
            9, 116, 34, 255, 221, 255, 246, 255, 221, 255, 246, 255, 221, 255, 246, 255, 9, 116, 34, 255, 221, 255,
            246, 255, 221, 255, 246, 255, 9, 116, 34, 255, 107, 165, 99, 255, 34, 92, 26, 255, 34, 92, 26, 255, 34,
            92, 26, 255, 173, 231, 165, 255, 107, 165, 99, 255, 107, 165, 99, 255, 107, 165, 99, 255,
        ],
    ),
    (
        "rgb8",
        "individual",
        &[0x82, 0xda, 0x96, 0x30, 0x2f, 0xcd, 0x83, 0x79],
        &[
            119, 204, 136, 255, 153, 238, 170, 255, 0, 110, 42, 255, 52, 188, 120, 255, 141, 226, 158, 255, 153,
            238, 170, 255, 0, 110, 42, 255, 16, 152, 84, 255, 131, 216, 148, 255, 119, 204, 136, 255, 16, 152, 84,
            255, 52, 188, 120, 255, 119, 204, 136, 255, 131, 216, 148, 255, 16, 152, 84, 255, 94, 230, 162, 255,
        ],
    ),
    (
        "rgb8",
        "planar",
        &[0xb6, 0x10, 0xf3, 0xfa, 0x46, 0xd2, 0x2b, 0x1c],
        &[
            109, 16, 93, 255, 143, 30, 96, 255, 176, 43, 99, 255, 210, 57, 102, 255, 99, 34, 98, 255, 133, 48, 101,
            255, 166, 61, 104, 255, 200, 75, 107, 255, 89, 52, 103, 255, 123, 66, 106, 255, 156, 79, 109, 255, 190,
            93, 112, 255, 79, 70, 108, 255, 113, 84, 111, 255, 146, 97, 114, 255, 180, 111, 117, 255,
        ],
    ),
    (
        "rgb8a1",
        "differential opaque=0",
        &[0x73, 0x78, 0x46, 0xec, 0x36, 0xd4, 0x69, 0x61],
        &[
            255, 255, 249, 255, 0, 0, 0, 0, 182, 165, 91, 255, 0, 0, 0, 0, 115, 123, 66, 255, 255, 255, 249, 255,
            0, 0, 0, 0, 98, 81, 7, 255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 182, 165, 91, 255, 115, 123, 66, 255,
            0, 0, 0, 0, 182, 165, 91, 255, 140, 123, 49, 255,
        ],
    ),
    (
        "rgb8a1",
        "T opaque=0",
        &[0xfb, 0x9f, 0x73, 0x50, 0x13, 0xd4, 0x8, 0x47],
        &[
            122, 54, 88, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 122, 54, 88, 255, 255, 153, 255, 255, 0, 0, 0, 0,
            255, 153, 255, 255, 116, 48, 82, 255, 116, 48, 82, 255, 255, 153, 255, 255, 255, 153, 255, 255, 255,
            153, 255, 255, 0, 0, 0, 0, 122, 54, 88, 255, 255, 153, 255, 255,
        ],
    ),
    (
        "rgb8a1",
        "H opaque=0",
        &[0x89, 0xfa, 0xca, 0xec, 0x52, 0x43, 0xe8, 0xb7],
        &[
            130, 62, 198, 255, 0, 28, 198, 255, 40, 74, 244, 255, 0, 0, 0, 0, 130, 62, 198, 255, 0, 28, 198, 255,
            0, 0, 0, 0, 0, 28, 198, 255, 0, 28, 198, 255, 0, 0, 0, 0, 40, 74, 244, 255, 130, 62, 198, 255, 40, 74,
            244, 255, 0, 28, 198, 255, 0, 28, 198, 255, 0, 28, 198, 255,
        ],
    ),
    (
        "rgb8a1",
        "differential opaque=1",
        &[0x8c, 0x6b, 0xc4, 0x46, 0x7c, 0xeb, 0x7, 0x37],
        &[
            111, 78, 169, 255, 169, 136, 227, 255, 124, 149, 182, 255, 102, 127, 160, 255, 111, 78, 169, 255, 111,
            78, 169, 255, 124, 149, 182, 255, 102, 127, 160, 255, 169, 136, 227, 255, 131, 98, 189, 255, 90, 115,
            148, 255, 102, 127, 160, 255, 131, 98, 189, 255, 131, 98, 189, 255, 102, 127, 160, 255, 112, 137, 170,
            255,
        ],
    ),
    (
        "rgb8a1",
        "T opaque=1",
        &[0xf2, 0xe1, 0x7e, 0x96, 0xf2, 0xb0, 0x16, 0xc2],
        &[
            170, 238, 17, 255, 119, 238, 153, 255, 170, 238, 17, 255, 108, 227, 142, 255, 130, 249, 164, 255, 119,
            238, 153, 255, 108, 227, 142, 255, 119, 238, 153, 255, 170, 238, 17, 255, 130, 249, 164, 255, 130, 249,
            164, 255, 119, 238, 153, 255, 170, 238, 17, 255, 108, 227, 142, 255, 170, 238, 17, 255, 119, 238, 153,
            255,
        ],
    ),
    (
        "rgb8a1",
        "H opaque=1",
        &[0x4b, 0x6, 0x3, 0xc7, 0x3e, 0x95, 0xa, 0xa2],
        &[
            64, 183, 200, 255, 64, 183, 200, 255, 217, 166, 132, 255, 64, 183, 200, 255, 89, 38, 4, 255, 89, 38, 4,
            255, 0, 55, 72, 255, 64, 183, 200, 255, 64, 183, 200, 255, 217, 166, 132, 255, 64, 183, 200, 255, 217,
            166, 132, 255, 217, 166, 132, 255, 0, 55, 72, 255, 0, 55, 72, 255, 217, 166, 132, 255,
        ],
    ),
    (
        "rgba8",
        "eac alpha",
        &[0x28, 0x68, 0xc1, 0xaf, 0x63, 0xd, 0xe5, 0x50, 0xbf, 0x65, 0xc, 0x94, 0xfd, 0xb9, 0xf1, 0x51],
        &[
            127, 42, 0, 82, 127, 42, 0, 94, 175, 5, 124, 28, 175, 5, 124, 0, 205, 120, 18, 28, 169, 84, 0, 70, 255,
            109, 228, 0, 175, 5, 124, 70, 205, 120, 18, 0, 247, 162, 60, 46, 231, 61, 180, 0, 175, 5, 124, 0, 169,
            84, 0, 0, 169, 84, 0, 0, 231, 61, 180, 82, 175, 5, 124, 28,
        ],
    ),
    (
        "r11",
        "mult0=False",
        &[0x12, 0xcc, 0xe7, 0x39, 0x6d, 0xb8, 0x7a, 0x40],
        &[
            126, 0, 42, 0, 54, 0, 54, 0, 0, 0, 54, 0, 90, 0, 0, 0, 90, 0, 54, 0, 0, 0, 0, 0, 0, 0, 54, 0, 126, 0,
            0, 0,
        ],
    ),
    (
        "r11",
        "mult0=True",
        &[0xf9, 0x1, 0x3e, 0xb, 0x85, 0x19, 0xef, 0xcf],
        &[
            248, 0, 250, 0, 249, 0, 251, 0, 251, 0, 250, 0, 250, 0, 251, 0, 249, 0, 249, 0, 247, 0, 248, 0, 249, 0,
            250, 0, 250, 0, 251, 0,
        ],
    ),
    (
        "r11s",
        "mult0=False",
        &[0xb9, 0xe8, 0x77, 0x24, 0xfa, 0xf5, 0xd1, 0x3e],
        &[
            0, 0, 0, 0, 182, 0, 28, 0, 126, 0, 0, 0, 126, 0, 70, 0, 154, 0, 182, 0, 0, 0, 182, 0, 0, 0, 0, 0, 126,
            0, 154, 0,
        ],
    ),
    (
        "r11s",
        "mult0=True",
        &[0x9a, 0x4, 0x1d, 0xc, 0x9f, 0x6a, 0x74, 0x1e],
        &[
            25, 0, 26, 0, 24, 0, 24, 0, 27, 0, 24, 0, 24, 0, 25, 0, 24, 0, 24, 0, 26, 0, 24, 0, 25, 0, 27, 0, 27,
            0, 26, 0,
        ],
    ),
    (
        "rg11",
        "mult0=False",
        &[0x34, 0xdc, 0xd, 0x5b, 0x87, 0x27, 0x1f, 0x5d, 0x71, 0x23, 0xaa, 0x6a, 0x74, 0x99, 0x43, 0xa3],
        &[
            13, 119, 91, 119, 0, 115, 169, 105, 0, 101, 130, 105, 0, 123, 91, 123, 0, 115, 13, 123, 130, 101, 0,
            115, 91, 123, 169, 115, 0, 115, 91, 87,
        ],
    ),
    (
        "rg11",
        "mult0=True",
        &[0x95, 0xe, 0x6b, 0x5d, 0xc7, 0xbe, 0x87, 0xd0, 0xff, 0x3, 0xf3, 0x4a, 0xbb, 0x20, 0x3d, 0x7b],
        &[
            148, 255, 150, 255, 150, 255, 148, 255, 148, 255, 150, 254, 150, 255, 150, 255, 150, 255, 149, 255,
            150, 255, 148, 255, 150, 255, 150, 253, 149, 253, 149, 253,
        ],
    ),
    (
        "rg11s",
        "mult0=False",
        &[0x1d, 0x80, 0xe4, 0x4f, 0xc8, 0x81, 0x9f, 0xd8, 0x5b, 0x46, 0x45, 0x9c, 0xaf, 0xb9, 0x90, 0xb2],
        &[
            255, 186, 255, 246, 172, 242, 255, 202, 108, 190, 255, 186, 132, 246, 255, 186, 132, 174, 108, 242, 36,
            174, 36, 246, 172, 190, 132, 255, 108, 190, 132, 186,
        ],
    ),
    (
        "rg11s",
        "mult0=True",
        &[0x97, 0x0, 0xa2, 0x47, 0xc0, 0x3d, 0x30, 0xf3, 0x3f, 0x0, 0xfa, 0xa7, 0xea, 0x32, 0xe0, 0xae],
        &[
            23, 192, 21, 189, 22, 190, 22, 190, 22, 191, 24, 192, 24, 191, 21, 189, 23, 191, 22, 191, 21, 191, 23,
            191, 23, 189, 22, 189, 21, 191, 21, 191,
        ],
    ),
];

fn format_of(kind: &str) -> EtcFormat {
    match kind {
        "rgb8" => EtcFormat::Rgb8,
        "rgb8a1" => EtcFormat::Rgb8A1,
        "rgba8" => EtcFormat::Rgba8,
        "r11" => EtcFormat::R11,
        "r11s" => EtcFormat::R11Signed,
        "rg11" => EtcFormat::Rg11,
        _ => EtcFormat::Rg11Signed,
    }
}

fn eac_to_8bit(v: u16, signed: bool) -> i32 {
    if signed {
        let s = i32::from(v as i16);
        let v11 = if s < 0 { -((-s) >> 5) } else { s >> 5 };
        (v11 + 1023) * 255 / 2046
    } else {
        i32::from(v >> 5) >> 3
    }
}

#[test]
fn every_mode_matches_an_independent_decoder() {
    for &(kind, mode, block, want) in VECTORS {
        let format = format_of(kind);
        let mut out = [0u8; 64];
        decode_block(format, block, &mut out);
        match format {
            EtcFormat::Rgb8 | EtcFormat::Rgb8A1 | EtcFormat::Rgba8 => {
                assert_eq!(&out[..], want, "{kind} {mode}");
            }
            _ => {
                let signed = matches!(format, EtcFormat::R11Signed | EtcFormat::Rg11Signed);
                let channels = format.texel_bytes() / 2;
                for px in 0..16 {
                    for c in 0..channels {
                        let o = px * format.texel_bytes() + c * 2;
                        let got = eac_to_8bit(u16::from_le_bytes([out[o], out[o + 1]]), signed);
                        let exp = i32::from(want[px * 2 + c]);
                        assert!((got - exp).abs() <= 1, "{kind} {mode} pixel {px} channel {c}: {got} vs {exp}");
                    }
                }
            }
        }
    }
}

/// The painting one texel at a time, which the palette and stepped versions
/// replaced for speed. Slow and obvious, and the answer they must give.
mod reference {
    use super::super::{add, clamp8, INTENSITY};

    type Texels = [[u8; 4]; 16];

    fn index(lo: u32, x: usize, y: usize) -> usize {
        let i = x * 4 + y;
        (((lo >> (16 + i)) & 1) << 1 | ((lo >> i) & 1)) as usize
    }

    fn colour(c: [i32; 3]) -> [u8; 4] {
        [clamp8(c[0]), clamp8(c[1]), clamp8(c[2]), 255]
    }

    pub fn paint(paint: &[[i32; 3]; 4], lo: u32, opaque: bool) -> Texels {
        std::array::from_fn(|at| {
            let idx = index(lo, at % 4, at / 4);
            if !opaque && idx == 2 {
                [0; 4]
            } else {
                colour(paint[idx])
            }
        })
    }

    pub fn subblocks(c1: [i32; 3], c2: [i32; 3], b3: u8, lo: u32, opaque: bool) -> Texels {
        std::array::from_fn(|at| {
            let (x, y) = (at % 4, at / 4);
            let second = if b3 & 1 != 0 { y >= 2 } else { x >= 2 };
            let (base, table) = if second { (c2, (b3 >> 2) & 7) } else { (c1, b3 >> 5) };
            let [small, large] = INTENSITY[usize::from(table)];
            let m = match index(lo, x, y) {
                2 if !opaque => return [0; 4],
                0 if !opaque => 0,
                0 => small,
                1 => large,
                2 => -small,
                _ => -large,
            };
            colour(add(base, m))
        })
    }

    pub fn planar(o: [i32; 3], h: [i32; 3], v: [i32; 3]) -> Texels {
        std::array::from_fn(|at| {
            let (x, y) = ((at % 4) as i32, (at / 4) as i32);
            colour(std::array::from_fn(|c| (x * (h[c] - o[c]) + y * (v[c] - o[c]) + 4 * o[c] + 2) >> 2))
        })
    }
}

#[test]
fn painting_matches_the_texel_by_texel_reference() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    const EDGES: [i32; 6] = [0, 1, 127, 128, 254, 255];
    for round in 0..100_000 {
        let r = next();
        // Half the rounds draw every channel from the edges.
        let mut channel = || {
            let v = next();
            if round % 2 == 0 {
                EDGES[(v % 6) as usize]
            } else {
                (v & 255) as i32
            }
        };
        let [a, b, c, d]: [[i32; 3]; 4] = std::array::from_fn(|_| std::array::from_fn(|_| channel()));
        let (lo, b3, opaque) = (r as u32, (r >> 32) as u8, r >> 40 & 1 != 0);
        let mut out = [[0u8; 4]; 16];

        subblocks(a, b, b3, lo, opaque, &mut out);
        assert_eq!(out, reference::subblocks(a, b, b3, lo, opaque), "{a:?} {b:?} {b3:#x} {lo:#x} {opaque}");

        // T and H reach a distance of 64 past either end.
        let paint = [add(a, -64), add(b, 64), c, d];
        paint_block(&paint, lo, opaque, &mut out);
        assert_eq!(out, reference::paint(&paint, lo, opaque), "{paint:?} {lo:#x} {opaque}");

        planar(a, b, c, &mut out);
        assert_eq!(out, reference::planar(a, b, c), "{a:?} {b:?} {c:?}");
    }
}

#[test]
fn eac_extends_to_sixteen_bits_at_both_ends() {
    let mut out = [0u16; 16];
    decode_eac11(&[0xff, 0x1f, 0xdb, 0x6d, 0xb6, 0xdb, 0x6d, 0xb6], false, &mut out);
    assert!(out.iter().all(|&v| v == 0xffff));
    decode_eac11(&[0x00, 0x10, 0, 0, 0, 0, 0, 0], false, &mut out);
    assert!(out.iter().all(|&v| v == 0));
    decode_eac11(&[0x81, 0x13, 0x49, 0x24, 0x92, 0x49, 0x24, 0x92], true, &mut out);
    assert!(out.iter().all(|&v| v as i16 == -32767), "{out:?}");
}

#[test]
fn partial_blocks_at_small_mips_are_cropped_not_overrun() {
    let block = [0x82, 0xda, 0x96, 0x30, 0x2f, 0xcd, 0x83, 0x79];
    let mut full = [0u8; 64];
    decode_block(EtcFormat::Rgb8, &block, &mut full);
    let src = Surface { data: &block, row_blocks: 1, rows_of_blocks: 1 };
    let mut two = [0u8; 2 * 2 * 4];
    decode_region(EtcFormat::Rgb8, &src, 2, 2, &mut two).unwrap();
    assert_eq!(&two[0..8], &full[0..8]);
    assert_eq!(&two[8..16], &full[16..24]);
    let mut one = [0u8; 4];
    decode_region(EtcFormat::Rgb8, &src, 1, 1, &mut one).unwrap();
    assert_eq!(&one, &full[0..4]);
}

#[test]
fn row_length_wider_than_the_region_is_respected() {
    let a = [0x82, 0xda, 0x96, 0x30, 0x2f, 0xcd, 0x83, 0x79];
    let b = [0x73, 0xdd, 0x8f, 0xdb, 0xec, 0xc7, 0x77, 0x73];
    let data: Vec<u8> = [a, b, b, a].concat();
    let src = Surface { data: &data, row_blocks: 2, rows_of_blocks: 2 };
    let mut out = vec![0u8; 4 * 8 * 4];
    decode_region(EtcFormat::Rgb8, &src, 4, 8, &mut out).unwrap();
    let mut fa = [0u8; 64];
    let mut fb = [0u8; 64];
    decode_block(EtcFormat::Rgb8, &a, &mut fa);
    decode_block(EtcFormat::Rgb8, &b, &mut fb);
    assert_eq!(&out[0..64], &fa[..]);
    assert_eq!(&out[64..128], &fb[..]);
}

#[test]
fn a_short_source_is_an_error_not_a_panic() {
    let src = Surface { data: &[0u8; 8], row_blocks: 2, rows_of_blocks: 2 };
    let mut out = vec![0u8; 8 * 8 * 4];
    assert!(decode_region(EtcFormat::Rgb8, &src, 8, 8, &mut out).is_err());
}
