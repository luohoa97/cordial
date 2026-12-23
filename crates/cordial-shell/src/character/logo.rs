//! The logo's solid: its outline given depth and rounded edges, and the light
//! that reaches each of its corners.
//!
//! The flat logo, `draw_art` in `landing.rs`, takes its place, tilt and colours
//! from here. The outline is there once more, as a path, and as a distance in
//! `shaders/backdrop.glsl` and in the test below.

use std::f64::consts::FRAC_PI_2;
use std::sync::OnceLock;

use crate::branding::Brand;

use super::look::{world, STUD};
use super::math::{self, Vec3};
use super::model::Corner;

/// The logo's square on the page: left, top, side.
pub const LOGO: [f64; 3] = [390.0, 16.0, 1080.0];
/// The logo's own units are those of its SVG, where the square is 380 across.
pub const UNIT: f64 = LOGO[2] / 380.0;
/// Degrees, clockwise.
pub const TILT: f64 = 13.0;
/// How thick the logo is, in studs. Its front is at z = 0.
pub const DEPTH: f64 = 2.2;
/// The rounded front edge, in page pixels.
pub const ROUND: f64 = 9.0;
/// The back edge is rounded a little too, so it catches a line of light. Studs.
const BACK: f64 = 3.0 / STUD;

/// The gradient's colours.
pub fn stops(brand: Brand) -> [[f64; 3]; 3] {
    match brand {
        Brand::Cordial => [[1.0, 0.106, 0.42], [1.0, 0.478, 0.094], [0.706, 0.902, 0.0]],
        Brand::Frostbite => [[0.0, 0.894, 0.58], [0.0, 0.522, 0.906], [0.294, 0.098, 1.0]],
    }
}

/// A corner of the outline and how far it is rounded.
type Shape = [([f64; 2], f64); 8];

/// The logo's upper half, in its own units. The lower is the same turned round.
const UPPER: Shape = [
    ([190.0, 228.0], 0.5),
    ([190.0, 90.0], 40.0),
    ([490.0, 90.0], 40.0),
    ([490.0, 228.0], 0.5),
    ([390.0, 228.0], 0.5),
    ([390.0, 190.0], 18.0),
    ([290.0, 190.0], 18.0),
    ([290.0, 228.0], 0.5),
];

fn page([x, y]: [f64; 2]) -> [f64; 2] {
    let (s, c) = TILT.to_radians().sin_cos();
    let (x, y) = (x - 340.0, y - 240.0);
    [(340.0 + x * c - y * s - 150.0) * UNIT + LOGO[0], (240.0 + x * s + y * c - 50.0) * UNIT + LOGO[1]]
}

/// The outline moved inwards by `inset`. Every corner is a right angle.
fn ring(shape: &Shape, inset: f64) -> Vec<[f64; 2]> {
    let n = shape.len();
    let mut out = Vec::new();
    for (i, &([x, y], r)) in shape.iter().enumerate() {
        let (a, b) = (shape[(i + n - 1) % n].0, shape[(i + 1) % n].0);
        let along = |from: [f64; 2], to: [f64; 2]| {
            let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
            [dx / dx.hypot(dy), dy / dx.hypot(dy)]
        };
        let (e, f) = (along(a, [x, y]), along([x, y], b));
        // As many pieces as the corner's own size needs.
        let steps = (24.0 * (r / 40.0).sqrt()).round().max(4.0) as usize;
        // The outline runs clockwise with y down, so inwards is to the right.
        let (x, y) = (x + inset * (-e[1] - f[1]), y + inset * (e[0] + f[0]));
        let outer = e[0] * f[1] - e[1] * f[0] > 0.0;
        let r = if outer { r - inset } else { r + inset }.max(0.01);
        for k in 0..=steps {
            let (s, c) = (FRAC_PI_2 * k as f64 / steps as f64).sin_cos();
            out.push([x + r * (f[0] - e[0] - c * f[0] + s * e[0]), y + r * (f[1] - e[1] - c * f[1] + s * e[1])]);
        }
    }
    out
}

/// Triangles of a simple outline, by cutting off ears.
fn fill(ring: &[[f64; 2]]) -> Vec<usize> {
    let turn = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let (mut left, mut out): (Vec<usize>, _) = ((0..ring.len()).collect(), Vec::new());
    while left.len() > 3 {
        let n = left.len();
        let ear = (0..n).find(|&k| {
            let corner = [left[(k + n - 1) % n], left[k], left[(k + 1) % n]];
            let [a, b, c] = corner.map(|i| ring[i]);
            turn(a, b, c) > 1e-9
                && !left.iter().filter(|i| !corner.contains(i)).any(|&i| {
                    let p = ring[i];
                    turn(a, b, p) >= 0.0 && turn(b, c, p) >= 0.0 && turn(c, a, p) >= 0.0
                })
        });
        // Not for this outline, and a hole in the logo is better than no end.
        let Some(k) = ear else { break };
        out.extend([left[(k + n - 1) % n], left[k], left[(k + 1) % n]]);
        left.remove(k);
    }
    if let [a, b, c] = left[..] {
        out.extend([a, b, c]);
    }
    out
}

/// The logo in the world, without its back, which is never seen. In the place of
/// a texture point each corner has its light.
pub struct Solid {
    pub corners: Vec<Corner>,
    /// Three to a triangle.
    pub order: Vec<u16>,
}

/// How much of its surroundings and how much of the sun each corner of the logo
/// sees with the rest of the logo in the way: of so many rays, how many got out,
/// a byte each. The logo never moves, so this is worked out once, by the test
/// `the_light_is_what_the_solid_lets_through`, which also writes the file.
const TRACED: &[u8] = include_bytes!("light.bin");
const RAYS: [u8; 2] = [144, 48];

/// Takes a moment the first time.
pub fn logo() -> &'static Solid {
    static LOGO: OnceLock<Solid> = OnceLock::new();
    LOGO.get_or_init(|| {
        let mut all = Solid { corners: Vec::new(), order: Vec::new() };
        for shape in [UPPER, UPPER.map(|([x, y], r)| ([680.0 - x, 480.0 - y], r))] {
            solid(&shape, &mut all);
        }
        for (corner, seen) in all.corners.iter_mut().zip(TRACED.chunks(2)) {
            for i in 0..2 {
                corner[6 + i] = f32::from(seen[i]) / f32::from(RAYS[i]);
            }
        }
        all
    })
}

fn solid(shape: &Shape, into: &mut Solid) {
    let edge = ring(shape, 0.0);
    let next = |i: usize| (i + 1) % edge.len();
    // The straight sides are cut every few units, because light is stored for
    // each corner.
    let cuts: Vec<(usize, f64)> = (0..edge.len())
        .flat_map(|i| {
            let ([ax, ay], [bx, by]) = (edge[i], edge[next(i)]);
            let pieces = ((bx - ax).hypot(by - ay) / 5.0).round().max(1.0) as usize;
            (0..pieces).map(move |k| (i, k as f64 / pieces as f64))
        })
        .collect();
    let dense = |inset: f64| -> Vec<[f64; 2]> {
        let ring = ring(shape, inset);
        let between = |&(i, f): &(usize, f64)| [0, 1].map(|c| ring[i][c] + (ring[next(i)][c] - ring[i][c]) * f);
        cuts.iter().map(between).collect()
    };
    // A step outwards gives each point's normal.
    let normals: Vec<Vec3> = std::iter::zip(dense(0.0), dense(-1.0))
        .map(|(a, b)| {
            let ([ax, ay], [bx, by]) = (page(a), page(b));
            math::unit([bx - ax, ay - by, 0.0])
        })
        .collect();

    // From the back to the front: how far in, how far forward, turned how far.
    let quarter = |k: usize, pieces: usize| FRAC_PI_2 * k as f64 / pieces as f64;
    let round = ROUND / STUD;
    let back =
        (0..=3).rev().map(|k| quarter(k, 3)).map(|a| (BACK * (1.0 - a.cos()), BACK * (1.0 - a.sin()) - DEPTH, -a));
    let side = (1..8).map(|k| (0.0, BACK - DEPTH + (DEPTH - BACK) * f64::from(k) / 8.0, 0.0));
    let front = (0..=5).map(|k| quarter(k, 5)).map(|a| (round * (1.0 - a.cos()), round * a.sin(), a));
    let (start, wide, mut rows) = (into.corners.len(), cuts.len(), 0);
    for (inset, z, turned) in back.chain(side).chain(front) {
        let (s, c) = turned.sin_cos();
        into.corners.extend(std::iter::zip(dense(inset * STUD / UNIT), &normals).map(|(p, n)| {
            let [x, y, z] = world(page(p), z);
            [x, y, z, n[0] * c, n[1] * c, s, 1.0, 1.0].map(|v| v as f32)
        }));
        rows += 1;
    }
    let mut triangles = |corners: &[usize]| into.order.extend(corners.iter().map(|&i| (start + i) as u16));
    for low in 0..rows - 1 {
        for i in 0..wide {
            let j = (i + 1) % wide;
            let [a, b, c, d] = [low * wide + i, low * wide + j, (low + 1) * wide + j, (low + 1) * wide + i];
            triangles(&[a, b, c, a, c, d]);
        }
    }
    let front: Vec<usize> = fill(&dense(ROUND / UNIT)).into_iter().map(|i| (rows - 1) * wide + i).collect();
    triangles(&front);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::look::LIGHT;

    #[test]
    fn the_logo_is_the_prototypes() {
        let Solid { corners, order } = logo();
        assert_eq!((corners.len(), order.len()), (8194, 47706));
        assert!(order.iter().all(|&i| usize::from(i) < corners.len()));
        for [x, y, z, a, b, c, open, sun] in corners {
            assert!([x, y, z].iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(open) && (0.0..=1.0).contains(sun));
            assert!((a * a + b * b + c * c - 1.0).abs() < 1e-5);
        }
    }

    /// Studs from a point to the logo, negative inside it.
    fn outside([x, y, z]: Vec3) -> f64 {
        let (s, c) = TILT.to_radians().sin_cos();
        let (x, y) = ((x * STUD - LOGO[0]) / UNIT - 190.0, (-y * STUD - LOGO[1]) / UNIT - 190.0);
        let (x, y) = (x * c + y * s, y * c - x * s);
        let edge = |u: f64, v: f64, r: f64| u.max(0.0).hypot(v.max(0.0)) + u.max(v).min(0.0) - r;
        let square = |half: f64, r: f64| edge(x.abs() - half + r, y.abs() - half + r, r);
        let flat = square(150.0, 40.0).max(12.0 - y.abs()).max(-square(50.0, 18.0)) * UNIT / STUD;
        let front = edge(flat + ROUND / STUD, z, ROUND / STUD);
        let back = -z - DEPTH;
        if front > 0.0 && back > 0.0 {
            front.hypot(back)
        } else {
            front.max(back)
        }
    }

    /// How many of [`RAYS`] get out: all around, and to a round lamp at the sun.
    fn trace(corner: &Corner) -> [u8; 2] {
        let point = |i: usize| [0, 1, 2].map(|k| f64::from(corner[i + k]));
        let normal = point(3);
        let start = math::add_scaled(point(0), normal, 0.03);
        let seen = |way: Vec3| {
            let mut gone = 0.02;
            for _ in 0..40 {
                let q = math::add_scaled(start, way, gone);
                // The page, half a stud behind, is dark as well.
                let d = outside(q).min(q[2] + DEPTH + 0.5);
                if d < 0.012 {
                    return false;
                }
                gone += d;
                if gone >= 14.0 {
                    break;
                }
            }
            true
        };
        // `n` points spread evenly over a disc, seen along `z`.
        let count = |n: u8, z: Vec3, way: &dyn Fn(Vec3, f64) -> Vec3| {
            let u = math::unit(math::cross(z, if z[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] }));
            let v = math::cross(z, u);
            let through = (0..n).filter(|&k| {
                let k = f64::from(k) + 0.5;
                let (s, c) = (k * std::f64::consts::PI * (1.0 + 5f64.sqrt())).sin_cos();
                let r = (k / f64::from(n)).sqrt();
                seen(way(math::add_scaled(u.map(|x| x * r * c), v, r * s), r))
            });
            through.count() as u8
        };
        let sun = math::unit(LIGHT);
        [
            count(RAYS[0], normal, &|p, r| math::add_scaled(p, normal, (1.0 - r * r).sqrt())),
            count(RAYS[1], sun, &|p, _| math::unit(math::add_scaled(sun, p, 9f64.to_radians().tan()))),
        ]
    }

    /// `CORDIAL_WRITE_LIGHT=1` writes the file anew, after a change to the solid
    /// or the sun.
    #[test]
    fn the_light_is_what_the_solid_lets_through() {
        let corners = &logo().corners;
        if std::env::var_os("CORDIAL_WRITE_LIGHT").is_some() {
            let light: Vec<u8> = corners.iter().flat_map(trace).collect();
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/character/light.bin"), light).unwrap();
            return;
        }
        assert_eq!(TRACED.len(), corners.len() * 2);
        for n in (0..corners.len()).step_by(37) {
            let (got, kept) = (trace(&corners[n]), &TRACED[n * 2..][..2]);
            // One ray may graze an edge on one machine and miss it on another.
            assert!((0..2).all(|i| got[i].abs_diff(kept[i]) <= 1), "corner {n}: {got:?} and not {kept:?}");
        }
    }
}
