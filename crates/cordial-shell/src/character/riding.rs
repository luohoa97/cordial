//! The character in Frostbite's sleigh: the camera, the seat and the reins, with
//! the numbers of `tools/sleigh/sleigh.py`, which rendered the sleigh itself.
//!
//! The world is that script's with y up and z towards the viewer. Its origin is
//! the middle of the sleigh's underside.

use super::look::{lens, sun_around};
use super::math::{at, cross, mul, product, rx, ry, shift, sub, unit, Mat, Vec3};
use super::model::{Corner, Picture};

/// The sleigh's picture on the 1024x754 page: left, top, width, height.
pub const CANVAS: [f64; 4] = [364.0, 434.0, 660.0, 320.0];
/// The part of the page the character is drawn in. A hat may be higher than the
/// sleigh's picture.
const REGION: [f64; 4] = [690.0, 370.0, 334.0, 384.0];

/// The camera looks down by so many degrees, from so many studs away, and shows a
/// stud at the origin with so many page pixels, at this point of the page.
const PITCH: f64 = 8.0;
const DISTANCE: f64 = 34.0;
const PX: f64 = 35.2;
const AT: [f64; 2] = [858.0, 668.0];

/// Degrees the sleigh is turned to the picture's left, and its nose up.
const YAW: f64 = -68.0;
const CLIMB: f64 = -3.0;
/// In the sleigh: where the rider sits, its scale, and where the left rein comes out of
/// the front.
const SEAT: Vec3 = [0.0, 1.4, -0.7];
const SIZE: f64 = 0.96;
const DASH: Vec3 = [0.376, 2.7, 3.2];

const REIN: f64 = 0.05;
const REIN_COLOUR: [u8; 4] = [0xB3, 0x20, 0x2A, 0xFF];

fn sleigh() -> Mat {
    mul(&ry(YAW), &rx(CLIMB))
}

/// From the stage's coordinates to the world.
pub fn seat() -> Mat {
    let size = [[SIZE, 0.0, 0.0, 0.0], [0.0, SIZE, 0.0, 0.0], [0.0, 0.0, SIZE, 0.0], [0.0, 0.0, 0.0, 1.0]];
    product(&[sleigh(), shift(SEAT), size])
}

pub fn eye() -> Vec3 {
    let (s, c) = PITCH.to_radians().sin_cos();
    [0.0, s * DISTANCE, c * DISTANCE]
}

/// What the camera sees of the page: `[left, top, width, height]`.
pub fn view([left, top, width, height]: [f64; 4]) -> Mat {
    let (l, t) = ((left - AT[0]) / PX, (AT[1] - top) / PX);
    let sides = [l, l + width / PX, t - height / PX, t];
    product(&[lens(sides, DISTANCE), shift([0.0, 0.0, -DISTANCE]), rx(PITCH)])
}

pub fn sun() -> Mat {
    sun_around(at(&seat(), [0.0, 1.5, 0.8]))
}

/// A tube from 0 to 1 along z, three corners to a triangle.
pub fn rein() -> (Vec<Corner>, Picture) {
    const SIDES: usize = 10;
    let corner = |k: usize, z: f32| {
        let (s, c) = (std::f32::consts::TAU * k as f32 / SIDES as f32).sin_cos();
        [c, s, z, c, s, 0.0, 0.5, 0.5]
    };
    let side = |k| [(k, 0.0), (k + 1, 0.0), (k + 1, 1.0), (k, 0.0), (k + 1, 1.0), (k, 1.0)];
    let corners = (0..SIDES).flat_map(side).map(|(k, z)| corner(k, z)).collect();
    (corners, Picture { width: 1, height: 1, rgba: REIN_COLOUR.to_vec() })
}

/// The tube's place for each rein, from the sleigh's front to the hands, which are
/// given in the stage's coordinates, the picture's left one first.
pub fn reins(hands: [Vec3; 2]) -> [Mat; 2] {
    let [x, y, z] = DASH;
    std::array::from_fn(|side| {
        let from = at(&sleigh(), [if side == 0 { -x } else { x }, y, z]);
        let along = sub(at(&seat(), hands[side]), from);
        let across = unit(cross([0.0, 1.0, 0.0], along));
        let up = unit(cross(along, across));
        std::array::from_fn(|i| {
            if i == 3 {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                [across[i] * REIN, up[i] * REIN, along[i], from[i]]
            }
        })
    })
}

/// Where the character's view goes, `left, top, width, height`, and which part of
/// the page it shows, with the sleigh's picture at `x, y` and `width` wide.
pub fn place(x: f64, y: f64, width: f64) -> ([f64; 4], [f64; 4]) {
    let scale = width / CANVAS[2];
    // On whole pixels, or it would be blurred.
    let left = (x + (REGION[0] - CANVAS[0]) * scale).floor();
    let top = (y + (REGION[1] - CANVAS[1]) * scale).floor();
    let (w, h) = ((REGION[2] * scale).ceil(), (REGION[3] * scale).ceil());
    let page = [CANVAS[0] + (left - x) / scale, CANVAS[1] + (top - y) / scale, w / scale, h / scale];
    ([left, top, w, h], page)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seat and where the left rein comes out, in the world and on the page.
    const MARKS: [(Vec3, [f64; 2]); 2] =
        [([0.7161, 1.3614, -0.2893], [883.13, 619.27]), ([-2.6909, 2.8638, 1.4931], [757.74, 570.08])];

    fn on_page(p: Vec3) -> [f64; 2] {
        let [x, y, z, w] = view(REGION).map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2] + r[3]);
        assert!(z.abs() < w, "outside near and far");
        [REGION[0] + (x / w + 1.0) / 2.0 * REGION[2], REGION[1] + (1.0 - y / w) / 2.0 * REGION[3]]
    }

    #[test]
    fn the_camera_is_the_one_the_sleigh_was_rendered_with() {
        // Worked out by Blender: `marks` through `view` and `projection` in the
        // `scene.json` that `tools/sleigh/render.sh` leaves.
        for (p, page) in MARKS {
            let [x, y] = on_page(p);
            assert!((x - page[0]).hypot(y - page[1]) < 0.1, "{x} {y} and not {page:?}");
        }
        let near = |a: Vec3, b: Vec3| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(at(&seat(), [0.0; 3]), MARKS[0].0));
        assert!(near(at(&sleigh(), DASH), MARKS[1].0));
    }

    #[test]
    fn a_rein_ends_in_the_hand() {
        let hands = [[-1.0, 1.2, 1.7], [1.1, 1.3, 1.6]];
        for (rein, hand) in reins(hands).iter().zip(hands) {
            let off = sub(at(rein, [0.0, 0.0, 1.0]), at(&seat(), hand));
            assert!(off.iter().all(|v| v.abs() < 1e-9));
        }
    }

    #[test]
    fn it_is_placed_on_the_sleigh_at_any_size() {
        for (x, y, width) in [(364.0, 434.0, 660.0), (10.3, 200.7, 431.9)] {
            let ([left, top, w, h], page) = place(x, y, width);
            assert!([left, top, w, h].iter().all(|v| v.fract() == 0.0));
            let scale = width / CANVAS[2];
            assert!((x + (page[0] - CANVAS[0]) * scale - left).abs() < 1e-9);
            assert!((y + (page[1] - CANVAS[1]) * scale - top).abs() < 1e-9);
            assert!((w / page[2] - h / page[3]).abs() < 1e-9, "stretched");
        }
    }
}
