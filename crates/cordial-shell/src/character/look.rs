//! What the picture looks like: the light, and where the camera and the
//! character are.
//!
//! The logo's front lies in the picture plane, so its outline is the flat logo's
//! to a pixel, and with no depth at all the picture is the flat logo. "Page" is
//! the launcher's page at the size it was designed for, 1024x754, in pixels from
//! its top left.

use super::logo::{DEPTH, LOGO, TILT, UNIT};
use super::math::{self, Mat, Vec3};
use super::model::Corner;
use super::rig::{CAPSULES, CHEST_SLOT};

/// Page pixels to a stud.
pub const STUD: f64 = 46.0;

/// Where the character sits, a point of the page on the logo's lower edge, and
/// how that edge leans.
pub const SEAT: [f64; 2] = [866.0, 686.9];
pub const SLOPE: f64 = -TILT;
/// The character's scale. The logo keeps its own.
pub const SIZE: f64 = 0.94;

/// The camera is over this point of the page and this many page pixels in front
/// of it, looking straight at the page through a shifted lens.
pub const FOOT: [f64; 2] = [1000.0, 0.0];
pub const FAR: f64 = 1920.0;

/// Towards the sun.
pub const LIGHT: Vec3 = [8.0, 11.0, 11.0];
/// Pixels across the shadow map, and how many studs it shows to each side.
pub const SHADOWS: i32 = 1024;
pub const REACH: f64 = 4.3;

/// A page point in studs, `z` in front of the page.
pub fn world(page: [f64; 2], z: f64) -> Vec3 {
    [page[0] / STUD, -page[1] / STUD, z]
}

pub fn eye() -> Vec3 {
    world(FOOT, FAR / STUD)
}

/// What the camera sees of the page: `[left, top, width, height]`.
pub fn view([left, top, width, height]: [f64; 4]) -> Mat {
    let eye = eye();
    let [l, t, _] = math::sub(world([left, top], 0.0), eye);
    let sides = [l, l + width / STUD, t - height / STUD, t];
    math::mul(&lens(sides, eye[2]), &math::shift(eye.map(|c| -c)))
}

/// What is between these sides, left, right, bottom and top, of a plane so far away.
pub fn lens([l, r, b, t]: [f64; 4], away: f64) -> Mat {
    let (near, far) = (away - 6.0, away + 6.0);
    [
        [2.0 * away / (r - l), 0.0, (r + l) / (r - l), 0.0],
        [0.0, 2.0 * away / (t - b), (t + b) / (t - b), 0.0],
        [0.0, 0.0, -(far + near) / (far - near), -2.0 * far * near / (far - near)],
        [0.0, 0.0, -1.0, 0.0],
    ]
}

/// From the stage's coordinates to the world, `drop` away from the seat.
pub fn seat(drop: Vec3) -> Mat {
    let [x, y, z] = math::add(world(SEAT, 0.0), drop);
    [[SIZE, 0.0, 0.0, x], [0.0, SIZE, 0.0, y], [0.0, 0.0, SIZE, z], [0.0, 0.0, 0.0, 1.0]]
}

/// The shadow map's view: along the light, around all the character can reach.
pub fn sun(drop: Vec3) -> Mat {
    sun_around(math::add(world([SEAT[0] + 5.0, SEAT[1] - 62.0], 0.1), drop))
}

pub fn sun_around(centre: Vec3) -> Mat {
    let z = math::unit(LIGHT);
    let x = math::unit(math::cross([0.0, 1.0, 0.0], z));
    let y = math::cross(z, x);
    let row = |v: Vec3, by: f64| [v[0] / by, v[1] / by, v[2] / by, 0.0];
    let turn = [row(x, REACH), row(y, REACH), row(z, -8.0), [0.0, 0.0, 0.0, 1.0]];
    math::mul(&turn, &math::shift(centre.map(|c| -c)))
}

/// Two triangles in a strip half a stud behind the logo, for its shadow on the
/// page. The camera sees nothing beyond them.
pub fn backdrop() -> [Corner; 4] {
    [[5.0, 5.0], [5.0, -25.0], [35.0, 5.0], [35.0, -25.0]]
        .map(|[x, y]| [x, y, (-DEPTH - 0.5) as f32, 0.0, 0.0, 1.0, 0.0, 0.0])
}

/// What the shaders share with the Rust code. It goes between a `#version` line for
/// the kind of OpenGL GTK chose and each of them.
pub fn constants() -> String {
    let ([x, y, _], (sin, cos)) = (LOGO, TILT.to_radians().sin_cos());
    [
        format!("#define STUD {STUD:?}\n#define LOGO vec2({x:?}, {y:?})\n#define UNIT {UNIT:?}\n"),
        // Five digits are a hundredth of a pixel across the logo.
        format!("#define TILT vec2({cos:.5}, {sin:.5})\n"),
        format!("#define CAPSULES {CAPSULES}\n#define CHEST_SLOT {CHEST_SLOT}\n"),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logos_front_stays_where_the_flat_one_is() {
        // Any part of the page, also one that starts elsewhere or is larger.
        for [x, y, w, h] in [[0.0, 0.0, 1024.0, 754.0], [300.0, -40.0, 900.0, 860.0]] {
            let m = view([x, y, w, h]);
            for z in [0.0, 1.5, -DEPTH] {
                for p in [SEAT, [1000.0, 100.0], [600.0, 700.0]] {
                    let at = world(p, z);
                    let [a, b, c, d] = m.map(|r| r[0] * at[0] + r[1] * at[1] + r[2] * at[2] + r[3]);
                    assert!(c.abs() < d, "outside near and far");
                    let seen = [x + (a / d + 1.0) / 2.0 * w, y + (1.0 - b / d) / 2.0 * h];
                    // What is nearer is seen further from the camera's foot.
                    let nearer = FAR / (FAR - STUD * z);
                    for i in 0..2 {
                        assert!((seen[i] - FOOT[i] - (p[i] - FOOT[i]) * nearer).abs() < 1e-6);
                    }
                }
            }
        }
    }
}
