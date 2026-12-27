//! Reading the character Roblox delivers: an OBJ, its MTL and PNG textures.
//!
//! All of it comes from the network, so everything is counted before it is kept,
//! nothing here panics on what a file says, and a name in the MTL only ever
//! picks one of the textures that were fetched. It is never a path.

use std::io::Read as _;

use libadwaita::gtk::{gdk, glib};
use libadwaita::prelude::*;

use super::rig::{Bounds, Rig};

/// The most one file may have, unpacked. A detailed character's OBJ is 1.4 MB.
pub const MOST_BYTES: usize = 8 * 1024 * 1024;
/// The most textures one character may have. The ones seen have one or two.
pub const MOST_TEXTURES: usize = 16;
const MOST_PARTS: usize = 128;
/// Positions, normals or texture points, each. A detailed character has 10,000.
const MOST_POINTS: usize = 200_000;
/// Three to a triangle. A detailed character has 24,000.
const MOST_CORNERS: usize = 600_000;
/// Every driver with OpenGL ES 3.0 takes a texture this large.
const MOST_PIXELS: u32 = 2048;
/// Studs. Roblox stands the character at a height of 100.
const FARTHEST: f32 = 10_000.0;

/// The files as they were fetched, and as they are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    pub obj: Vec<u8>,
    pub mtl: Vec<u8>,
    /// By the name the MTL calls them.
    pub textures: Vec<(String, Vec<u8>)>,
}

/// A corner of a triangle: position, normal and texture point.
pub type Corner = [f32; 8];

pub struct Part {
    pub name: String,
    pub corners: Vec<Corner>,
    /// Which of the pictures it wears, or `None` when it cannot be seen.
    pub picture: Option<usize>,
}

/// Rows from the top, four bytes a pixel.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Avatar {
    pub parts: Vec<Part>,
    pub pictures: Vec<Picture>,
    pub rig: Rig,
}

/// `bytes`, unpacked if they are a gzip. Roblox's servers send these files
/// packed whether or not that was asked for.
pub fn unpacked(bytes: Vec<u8>) -> Option<Vec<u8>> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return (bytes.len() <= MOST_BYTES).then_some(bytes);
    }
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&*bytes).take(MOST_BYTES as u64 + 1).read_to_end(&mut plain).ok()?;
    (plain.len() <= MOST_BYTES).then_some(plain)
}

/// `None` for anything that is not a character that can be drawn. Blocking.
pub fn read(files: &Files) -> Option<Avatar> {
    // Made here, in a worker, and not by the renderer on the main thread.
    super::logo::logo();
    let materials = materials(std::str::from_utf8(&files.mtl).ok()?)?;
    let mut parts = parts(std::str::from_utf8(&files.obj).ok()?, &materials)?;

    // Each texture once, whatever colours its materials have, or a model with many
    // of them could fill the memory with copies.
    let mut pictures = Vec::new();
    let mut decoded = [None; MOST_TEXTURES];
    // A part whose texture is missing is drawn in the colour of its material.
    for (part, worn) in &mut parts {
        let Some(worn) = worn.take() else { continue };
        let texture = files.textures.iter().take(MOST_TEXTURES).position(|(name, _)| *name == worn.texture);
        let texture = texture.and_then(|n| {
            *decoded[n].get_or_insert_with(|| {
                pictures.push(decode(&files.textures[n].1)?);
                Some(pictures.len() - 1)
            })
        });
        part.picture = Some(texture.unwrap_or_else(|| {
            let rgba = worn.colour.iter().map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).chain([255]).collect();
            pictures.push(Picture { width: 1, height: 1, rgba });
            pictures.len() - 1
        }));
    }
    let parts: Vec<Part> = parts.into_iter().map(|(part, _)| part).collect();
    let boxes: Vec<(&str, Bounds)> = parts.iter().map(|p| (p.name.as_str(), bounds(&p.corners))).collect();
    let rig = Rig::new(&boxes)?;
    Some(Avatar { parts, pictures, rig })
}

#[derive(Debug, Clone, PartialEq)]
struct Look {
    colour: [f32; 3],
    texture: String,
}

struct Material {
    name: String,
    look: Look,
    opacity: f32,
}

fn materials(mtl: &str) -> Option<Vec<Material>> {
    let mut all: Vec<Material> = Vec::new();
    for line in mtl.lines() {
        let mut words = line.split_whitespace();
        let (Some(key), Some(value)) = (words.next(), words.next()) else { continue };
        if key == "newmtl" {
            if all.len() == MOST_PARTS {
                return None;
            }
            let look = Look { colour: [0.64; 3], texture: String::new() };
            all.push(Material { name: value.to_owned(), look, opacity: 1.0 });
            continue;
        }
        let Some(material) = all.last_mut() else { continue };
        match key {
            "map_Kd" => material.look.texture = value.to_owned(),
            "d" => material.opacity = number(value)?,
            "Kd" => material.look.colour = [number(value)?, number(words.next()?)?, number(words.next()?)?],
            _ => {}
        }
    }
    Some(all)
}

fn number(word: &str) -> Option<f32> {
    word.parse().ok().filter(|n: &f32| n.is_finite() && n.abs() <= FARTHEST)
}

fn point<const N: usize>(words: std::str::SplitWhitespace, all: &mut Vec<[f32; N]>) -> Option<()> {
    let mut point = [0.0; N];
    let mut words = words;
    for n in &mut point {
        *n = number(words.next()?)?;
    }
    (all.len() < MOST_POINTS).then(|| all.push(point))
}

type Dressed = (Part, Option<Look>);

fn parts(obj: &str, materials: &[Material]) -> Option<Vec<Dressed>> {
    let (mut at, mut normal, mut uv) = (Vec::<[f32; 3]>::new(), Vec::<[f32; 3]>::new(), Vec::<[f32; 2]>::new());
    let mut parts: Vec<Dressed> = Vec::new();
    let mut corners = 0;
    for line in obj.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("v") => point(words, &mut at)?,
            Some("vn") => point(words, &mut normal)?,
            Some("vt") => point(words, &mut uv)?,
            Some("g" | "o") => {
                let name = words.next().unwrap_or_default();
                // A part that is named again goes on where it stopped.
                if let Some(n) = parts.iter().position(|(part, _)| part.name == name) {
                    let part = parts.remove(n);
                    parts.push(part);
                } else if parts.len() == MOST_PARTS {
                    return None;
                } else {
                    parts.push((Part { name: name.to_owned(), corners: Vec::new(), picture: None }, None));
                }
            }
            Some("usemtl") => {
                let (_, look) = parts.last_mut()?;
                let name = words.next()?;
                let material = materials.iter().find(|m| m.name == name)?;
                *look = (material.opacity >= 0.05).then(|| material.look.clone());
            }
            Some("f") => {
                let (part, _) = parts.last_mut()?;
                // `position/texture point/normal`, counted from 1.
                let mut corner = |word: &str| -> Option<Corner> {
                    let mut index = word.split('/').map(|n| n.parse::<usize>().ok()?.checked_sub(1));
                    let [x, y, z] = *at.get(index.next()??)?;
                    let [u, v] = *uv.get(index.next()??)?;
                    let [a, b, c] = *normal.get(index.next()??)?;
                    corners += 1;
                    // The pictures are kept from the top, and v counts from below.
                    Some([x, y, z, a, b, c, u, 1.0 - v])
                };
                let (first, mut last) = (corner(words.next()?)?, corner(words.next()?)?);
                for word in words {
                    let next = corner(word)?;
                    part.corners.extend([first, last, next]);
                    last = next;
                }
                if corners > MOST_CORNERS || part.corners.len() > MOST_CORNERS {
                    return None;
                }
            }
            _ => {}
        }
    }
    parts.retain(|(part, _)| !part.corners.is_empty());
    Some(parts)
}

fn bounds(corners: &[Corner]) -> Bounds {
    let edge = |i: usize, pick: fn(f32, f32) -> f32| f64::from(corners.iter().map(|c| c[i]).fold(corners[0][i], pick));
    Bounds { low: [0, 1, 2].map(|i| edge(i, f32::min)), high: [0, 1, 2].map(|i| edge(i, f32::max)) }
}

/// The size a PNG says it has, from its first chunk.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let head = png.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let side = |at: usize| Some(u32::from_be_bytes(head.get(at..at + 4)?.try_into().ok()?));
    Some((side(0)?, side(4)?))
}

/// The size is looked at first, because GTK would set aside the memory for
/// whatever a few bytes claim. Only PNG, so no other decoder is reached.
fn decode(png: &[u8]) -> Option<Picture> {
    let (width, height) = png_size(png)?;
    if !(1..=MOST_PIXELS).contains(&width) || !(1..=MOST_PIXELS).contains(&height) {
        return None;
    }
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from(png)).ok()?;
    if (texture.width(), texture.height()) != (width as i32, height as i32) {
        return None;
    }
    let mut download = gdk::TextureDownloader::new(&texture);
    download.set_format(gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = download.download_bytes();
    let (row, rows) = (width as usize * 4, height as usize);
    let rgba: Vec<u8> = bytes.chunks(stride).take(rows).filter_map(|r| r.get(..row)).flatten().copied().collect();
    (rgba.len() == row * rows).then_some(Picture { width, height, rgba })
}

/// Characters made of boxes, for the tests.
#[cfg(test)]
pub mod made_up {
    use super::*;

    /// A box for each part of `rig_expected.json`'s body, in one colour.
    pub fn files(count: usize) -> Files {
        let bodies: serde_json::Value = serde_json::from_str(include_str!("rig_expected.json")).unwrap();
        let body = bodies.as_array().unwrap().iter().find(|b| b["count"] == count).unwrap();
        let mut obj = String::from("vt 0 0\nvn 0 0 1\n");
        for (n, part) in body["parts"].as_array().unwrap().iter().enumerate() {
            let c = |end: usize, axis: usize| part[end][axis].as_f64().unwrap();
            obj += &format!("g {}\nusemtl Skin\n", part[0].as_str().unwrap());
            obj += &format!("v {} {} {}\nv {} {} {}\n", c(1, 0), c(1, 1), c(1, 2), c(2, 0), c(2, 1), c(2, 2));
            obj += &format!("v {} {} {}\n", c(2, 0), c(1, 1), c(1, 2));
            let first = n * 3 + 1;
            obj += &format!("f {first}/1/1 {}/1/1 {}/1/1\n", first + 1, first + 2);
        }
        let mtl = "newmtl Skin\nKd 1 0.5 0\nd 1\nmap_Kd 30DAY-0123456789\n";
        Files { obj: obj.into(), mtl: mtl.into(), textures: vec![("30DAY-0123456789".into(), png(2, 2))] }
    }

    pub fn png(width: i32, height: i32) -> Vec<u8> {
        let bytes = glib::Bytes::from_owned(vec![200u8; (width * height * 4) as usize]);
        let format = gdk::MemoryFormat::R8g8b8a8;
        gdk::MemoryTexture::new(width, height, format, &bytes, width as usize * 4).save_to_png_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_of_body_are_read() {
        for count in [6, 15] {
            let avatar = read(&made_up::files(count)).unwrap();
            assert_eq!((avatar.parts.len(), avatar.pictures.len()), (count, 1));
            assert_eq!((avatar.pictures[0].width, avatar.pictures[0].rgba.len()), (2, 16));
            assert!(avatar.parts.iter().all(|p| p.picture == Some(0) && p.corners.len() == 3));
        }
    }

    #[test]
    fn a_missing_picture_is_the_materials_colour_and_an_invisible_part_is_left_out() {
        let mut files = made_up::files(6);
        files.textures.clear();
        assert_eq!(read(&files).unwrap().pictures[0].rgba, [255, 128, 0, 255]);
        files.mtl = b"newmtl Skin\nd 0\n".to_vec();
        assert!(read(&files).unwrap().parts.iter().all(|p| p.picture.is_none()));
    }

    #[test]
    fn a_texture_is_decoded_once_whatever_colours_it_is_worn_with() {
        let mut files = made_up::files(6);
        let obj = String::from_utf8(files.obj).unwrap();
        files.obj = obj.replacen("usemtl Skin", "usemtl Other", 3).into();
        files.mtl.extend(b"newmtl Other\nKd 0 0 1\nmap_Kd 30DAY-0123456789\n");
        let avatar = read(&files).unwrap();
        assert_eq!((avatar.pictures.len(), avatar.pictures[0].width), (1, 2));
        assert!(avatar.parts.iter().all(|p| p.picture == Some(0)));
    }

    /// A name in the MTL is compared and never opened.
    #[test]
    fn a_path_for_a_texture_is_only_a_name_nobody_has() {
        let mut files = made_up::files(6);
        files.mtl = b"newmtl Skin\nmap_Kd ../../../../etc/passwd\n".to_vec();
        assert_eq!(read(&files).unwrap().pictures[0].width, 1);
    }

    #[test]
    fn what_is_not_a_character_is_none() {
        let good = made_up::files(6);
        let obj = String::from_utf8(good.obj.clone()).unwrap();
        let broken = [
            String::new(),
            "f 1/1/1 2/1/1 3/1/1".into(),
            obj.replace("f 1/", "f 0/"),
            obj.replace("f 1/", "f -1/"),
            obj.replace("f 1/", "f 99999999999999999999/"),
            obj.replace("f 1/", "f 100/"),
            obj.replace("f 1/1/1", "f 1//1"),
            obj.replace("f 1/1/1", "f"),
            obj.replace("vt 0 0", "vt 0"),
            obj.replace("vn 0 0 1", "vn 0 0 NaN"),
            obj.replace("vn 0 0 1", "vn 0 0 1e39"),
            obj.replace("vn 0 0 1", "vn 0 0 inf"),
            obj.replace("usemtl Skin", "usemtl Other"),
            obj.replace("g Player1\n", "g Something\n"),
            obj.replacen("g Player1\n", "", 1),
            (0..=MOST_PARTS).map(|n| format!("g {n}\n")).collect(),
            "v 0 0 0\n".repeat(MOST_POINTS + 1),
            obj.clone() + &format!("f{}\n", " 1/1/1".repeat(MOST_CORNERS + 1)),
        ];
        for (n, obj) in broken.into_iter().enumerate() {
            assert!(read(&Files { obj: obj.into_bytes(), ..good.clone() }).is_none(), "case {n}");
        }
        assert!(read(&Files { obj: vec![0xff; 40], ..good.clone() }).is_none());
        for mtl in ["", "newmtl Skin\nKd 1 1", "newmtl Skin\nd x", &"newmtl a\n".repeat(MOST_PARTS + 1)] {
            assert!(read(&Files { mtl: mtl.into(), ..good.clone() }).is_none(), "{mtl:.40}");
        }
        // Cut off anywhere: refused or read, and no panic.
        for end in 0..obj.len() {
            let _ = read(&Files { obj: obj.as_bytes()[..end].to_vec(), ..good.clone() });
        }
    }

    #[test]
    fn a_picture_is_a_png_of_a_sensible_size() {
        let good = made_up::png(3, 5);
        assert_eq!(decode(&good).map(|p| (p.width, p.height, p.rgba.len())), Some((3, 5, 60)));
        let mut huge = good.clone();
        huge[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut empty = good.clone();
        empty[16..20].copy_from_slice(&[0; 4]);
        for bad in [&huge[..], &empty, &good[..20], &good[..40], b"", b"GIF89a", b"\xff\xd8\xff"] {
            assert!(decode(bad).is_none());
        }
        assert!(decode(&made_up::png(MOST_PIXELS as i32 + 1, 1)).is_none());
    }

    #[test]
    fn unpacking_stops_at_the_limit() {
        use std::io::Write as _;
        let pack = |bytes: &[u8]| {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(bytes).unwrap();
            gz.finish().unwrap()
        };
        assert_eq!(unpacked(pack(b"text")).as_deref(), Some(&b"text"[..]));
        assert_eq!(unpacked(b"text".to_vec()).as_deref(), Some(&b"text"[..]));
        assert_eq!(unpacked(pack(&vec![0; MOST_BYTES + 1])), None);
        assert_eq!(unpacked(pack(b"text")[..12].to_vec()), None);
    }
}
