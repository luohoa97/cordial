//! The character standing by itself, for the launcher's other layouts: the camera
//! and how much of the world it shows.
//!
//! The world is the stage's: studs, y up, z towards the viewer, and the origin on
//! the ground between the feet.

use super::look::{lens, sun_around};
use super::math::{product, rx, shift, Mat, Vec3};

/// The camera looks down by so many degrees from so many studs away.
const PITCH: f64 = 6.0;
const DISTANCE: f64 = 34.0;
/// What it shows at the origin, in studs: left, right, below and above the ground.
const SIDES: [f64; 4] = [-3.2, 3.2, -0.5, 7.5];

/// The picture's width over its height, and where the ground is in it from the top.
pub const SHAPE: f64 = 0.8;
pub const GROUND: f64 = 0.9375;

/// How far a character reaches up and to the side, in studs. One with wings or a high
/// hat is made smaller, or the picture's edge would cut it off, and one without is made
/// larger, up to where its waving hand would be cut off.
const MOST: [f64; 2] = [7.2, 2.95];
const LARGEST: f64 = 1.2;

/// The character's scale, for one that reaches this far up and to the side.
pub fn size([up, aside]: [f64; 2]) -> f64 {
    (MOST[0] / up.max(0.1)).min(MOST[1] / aside.max(0.1)).min(LARGEST)
}

pub fn eye() -> Vec3 {
    let (s, c) = PITCH.to_radians().sin_cos();
    [0.0, s * DISTANCE, c * DISTANCE]
}

pub fn view() -> Mat {
    product(&[lens(SIDES, DISTANCE), shift([0.0, 0.0, -DISTANCE]), rx(PITCH)])
}

pub fn sun() -> Mat {
    sun_around([0.0, 3.0, 0.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ground_and_the_largest_character_are_in_the_picture() {
        let [left, right, low, high] = SIDES;
        assert!(((right - left) / (high - low) - SHAPE).abs() < 1e-9);
        assert!((high / (high - low) - GROUND).abs() < 1e-9);
        for reach in [[5.2, 1.6], [12.0, 1.0], [5.0, 9.0], [0.0, 0.0]] {
            let k = size(reach);
            assert!(k > 0.0 && k <= LARGEST);
            for [x, y] in [[0.0, 0.0], [reach[1], reach[0]], [-reach[1], 0.0]] {
                let p = [x * k, y * k, 0.0];
                let [x, y, z, w] = view().map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2] + r[3]);
                assert!(x.abs() < w && y.abs() < w && z.abs() < w, "{reach:?}");
            }
        }
    }
}
