//! What the picture looks like: the logo's solid, its colours, the light, the
//! shaders and where the camera stands.
//!
//! The logo's front lies in the picture plane, so its outline is the flat logo's
//! to a pixel, and with no depth at all the picture is the flat logo. "Page" is
//! the launcher's page at the size it was designed for, 1024x754, in pixels from
//! its top left.

use std::f64::consts::FRAC_PI_2;
use std::sync::OnceLock;

use crate::branding::Brand;

use super::model::Corner;
use super::rig::{self, Mat, Vec3};

/// Page pixels to a stud.
pub const STUD: f64 = 46.0;
/// The left and top of the logo's square on the page.
const LOGO: [f64; 2] = [390.0, 16.0];
/// The logo's own units are those of its SVG, where the square is 380 across.
const UNIT: f64 = 1080.0 / 380.0;
const TILT: f64 = 13.0;
/// How thick the logo is, in studs. Its front is at z = 0.
const DEPTH: f64 = 2.2;
/// The rounded front edge, in page pixels.
pub const ROUND: f64 = 9.0;
/// The back edge is rounded a little too, so it catches a line of light. Studs.
const BACK: f64 = 3.0 / STUD;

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
fn world(page: [f64; 2], z: f64) -> Vec3 {
    [page[0] / STUD, -page[1] / STUD, z]
}

pub fn eye() -> Vec3 {
    world(FOOT, FAR / STUD)
}

/// What the camera sees of the page: `[left, top, width, height]`.
pub fn view([left, top, width, height]: [f64; 4]) -> Mat {
    let eye = eye();
    let [l, t, _] = rig::add(world([left, top], 0.0), eye, -1.0);
    let (r, b, away) = (l + width / STUD, t - height / STUD, eye[2]);
    let (near, far) = (away - 6.0, away + 6.0);
    let lens = [
        [2.0 * away / (r - l), 0.0, (r + l) / (r - l), 0.0],
        [0.0, 2.0 * away / (t - b), (t + b) / (t - b), 0.0],
        [0.0, 0.0, -(far + near) / (far - near), -2.0 * far * near / (far - near)],
        [0.0, 0.0, -1.0, 0.0],
    ];
    rig::mul(&lens, &rig::shift(eye.map(|c| -c)))
}

/// From the stage's coordinates to the world, `drop` away from the seat.
pub fn seat(drop: Vec3) -> Mat {
    let [x, y, z] = rig::add(world(SEAT, 0.0), drop, 1.0);
    [[SIZE, 0.0, 0.0, x], [0.0, SIZE, 0.0, y], [0.0, 0.0, SIZE, z], [0.0, 0.0, 0.0, 1.0]]
}

/// The shadow map's view: along the light, around all the character can reach.
pub fn sun(drop: Vec3) -> Mat {
    let z = rig::unit(LIGHT);
    let x = rig::unit(rig::cross([0.0, 1.0, 0.0], z));
    let y = rig::cross(z, x);
    let row = |v: Vec3, by: f64| [v[0] / by, v[1] / by, v[2] / by, 0.0];
    let turn = [row(x, REACH), row(y, REACH), row(z, -8.0), [0.0, 0.0, 0.0, 1.0]];
    let centre = rig::add(world([SEAT[0] + 5.0, SEAT[1] - 62.0], 0.1), drop, 1.0);
    rig::mul(&turn, &rig::shift(centre.map(|c| -c)))
}

/// The gradient's colours, as in `landing.rs`, `draw_art`.
pub fn stops(brand: Brand) -> [f32; 9] {
    match brand {
        Brand::Cordial => [1.0, 0.106, 0.42, 1.0, 0.478, 0.094, 0.706, 0.902, 0.0],
        Brand::Frostbite => [0.0, 0.894, 0.58, 0.0, 0.522, 0.906, 0.294, 0.098, 1.0],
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
            rig::unit([bx - ax, ay - by, 0.0])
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

/// Two triangles in a strip half a stud behind the logo, for its shadow on the
/// page. The camera sees nothing beyond them.
pub fn sheet() -> [Corner; 4] {
    [[5.0, 5.0], [5.0, -25.0], [35.0, 5.0], [35.0, -25.0]]
        .map(|[x, y]| [x, y, (-DEPTH - 0.5) as f32, 0.0, 0.0, 1.0, 0.0, 0.0])
}

/// What the shaders share with this file. It goes between a `#version` line for
/// the kind of OpenGL GTK chose and each of them.
pub fn constants() -> String {
    let [x, y] = LOGO;
    format!("#define STUD {STUD:?}\n#define LOGO vec2({x:?}, {y:?})\n#define UNIT {UNIT:?}\n")
}

pub const VERTEX: &str = "
layout(location = 0) in vec3 at;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec2 uv;
uniform mat4 model, view, sun;
centroid out vec3 n, p;
centroid out vec2 t;
centroid out vec4 s;
void main() {
    vec4 w = model * vec4(at, 1.);
    p = w.xyz;
    n = mat3(model) * normal;
    t = uv;
    s = sun * w;
    gl_Position = view * w;
}";

/// What the logo's shader and the character's both begin with. `shade` is the
/// shadow map. The studio they reflect is a formula: soft boxes and a horizon.
pub const SHARED: &str = "
centroid in vec3 n, p;
centroid in vec2 t;
centroid in vec4 s;
out vec4 colour;
uniform sampler2DShadow shade;
uniform vec3 light, eye;
uniform vec2 drift;                 // the studio's turn, as a cosine and a sine
uniform float grown;
uniform vec4 low[9], high[9];       // the body as capsules: one end and the radius, the other end

bool outside() { return any(greaterThan(abs(s.xy), vec2(.97))); }
float shadow(float facing) {        // 16 taps, each already blended over four texels
    if (outside()) return 1.;
    vec3 q = s.xyz * .5 + .5;
    q.z -= .002 + .006 * (1. - max(facing, 0.));
    float lit = 0., wide = 4.5 / float(textureSize(shade, 0).x);
    for (int i = -1; i < 3; i++)
        for (int j = -1; j < 3; j++) lit += texture(shade, vec3(q.xy + (vec2(i, j) - .5) * wide, q.z));
    return lit / 16.;
}
float near(vec3 N, int i) {         // what a capsule leaves of the light around
    vec3 a = p - low[i].xyz, b = high[i].xyz - low[i].xyz;
    vec3 v = b * clamp(dot(a, b) / dot(b, b), 0., 1.) - a;
    float d = dot(v, v), r = low[i].w;
    return 1. - clamp(dot(N, v) / sqrt(d) * .8 + .2, 0., 1.) * min(r * r / d, 1.);
}
float box(vec3 R, vec3 to, vec3 across, vec2 half_, float blur) {   // a soft box seen in direction R
    float f = dot(R, to);
    if (f < .05) return 0.;
    vec2 e = abs(vec2(dot(R, across), dot(R, cross(to, across))) / f) - half_;
    e = 1. - smoothstep(vec2(-blur / f), vec2(blur / f), e);
    return e.x * e.y;
}
vec3 studio(vec3 R, float blur) {
    R.xz = mat2(drift.x, drift.y, -drift.y, drift.x) * R.xz;
    // The floor and the wall.
    vec3 c = mix(vec3(.04, .035, .04), vec3(.20, .22, .26), smoothstep(-.25 - blur, .35 + blur, R.y));
    // Over the right shoulder, where the sun is.
    c += vec3(9.0, 8.6, 8.0) * box(R, light, normalize(vec3(light.z, 0., -light.x)), vec2(.26, .24), blur);
    // A long strip above, fading to the left.
    vec3 to = vec3(-.17, .985, 0.), across = vec3(.985, .17, 0.);
    c += vec3(8.6, 8.8, 9.2) * box(R, to, across, vec2(1.3, .27), blur) * (.25 + .75 * smoothstep(-.55, .25, dot(R, across)));
    // A cool one on the left, a window behind for the ledges, a faint band over the front.
    c += vec3(3.0, 3.4, 4.2) * box(R, vec3(-.94, .1, .33), vec3(0., .957, -.29), vec2(1.1, .16), blur);
    c += vec3(.9, .87, .84) * box(R, vec3(-.13, .31, -.942), vec3(.99, 0., -.137), vec2(.07, .30), blur + .05);
    c += vec3(.42) * box(R, vec3(-.166, -.098, .981), vec3(.853, .489, .193), vec2(.045, .6), blur);
    return c;
}
vec4 finish(vec3 c) {               // to sRGB, with a grain of one step against bands
    float grain = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(.06711056, .00583715)))) - .5;
    return vec4(mix(c * 12.92, 1.055 * pow(max(c, vec3(1e-5)), vec3(1. / 2.4)) - .055, step(.0031308, c)) + grain / 255., 1.);
}";

/// `t` is how open the surroundings are and how much of the sun is seen.
pub const STAND: &str = "
uniform vec3 stops[3];
uniform float there, soft;          // the character's shadow: how strong, and the width of its edge in the map's units
uniform float rounded;              // the front edge's radius in device pixels
float thrown(float facing) {        // wider while they are far: 64 taps on a turned grid
    float close = shadow(facing);
    if (soft <= 0. || outside()) return close;
    vec3 q = s.xyz * .5 + .5;
    float lit = 0.;
    for (int i = 0; i < 8; i++)
        for (int j = 0; j < 8; j++)
            lit += texture(shade, vec3(q.xy + mat2(.92, .39, -.39, .92) * (vec2(i, j) - 3.5) * soft / 8., q.z - .004));
    return mix(close, lit / 64., min(soft / .02, 1.));
}
void main() {
    // A flat logo is lit as a flat one.
    vec3 N = normalize(vec3(n.xy, n.z / max(grown * grown, 1e-4))), V = normalize(eye - p);
    // The flat logo's gradient and sheen, worked out for the pixel: no steps.
    vec2 u = (vec2(p.x, -p.y) * STUD - LOGO) / UNIT + 10.;
    float k = (u.x + u.y) / 800., sheen = .26 * (1. - clamp(dot(u, vec2(240., 400.)) / 217600. / .6, 0., 1.));
    vec3 plain = k < .45 ? mix(stops[0], stops[1], clamp(k / .45, 0., 1.)) : mix(stops[1], stops[2], clamp((k - .45) / .55, 0., 1.));
    plain = mix(plain, vec3(1.), sheen);
    vec3 base = mix(plain / 12.92, pow((plain + .055) / 1.055, vec3(2.4)), step(.04045, plain));

    float open = mix(1., t.x, grown), seen = mix(1., t.y, grown), touch = 1.;
    if (distance(p, low[7].xyz) < 5.) for (int i = 0; i < 7; i++) touch *= near(N, i);
    float facing = max(dot(N, light), 0.), lit = facing > 0. && seen > 0. ? seen * mix(1., thrown(facing), there) : 0.;
    vec3 around = mix(vec3(.30, .29, .30), vec3(.56, .57, .60), N.y * .5 + .5);
    float o = open * mix(1., touch, there);
    // Light between bright walls stays colourful.
    vec3 bounced = o / (1. - .75 * base * (1. - o));
    // The front is a touch brighter towards the lamp.
    float lamp = 1.025 + .035 * dot(p.xy * STUD - vec2(760., -400.), vec2(.0016, .0024)) * N.z;
    vec3 c = base * lamp * (around * bounced + vec3(1., .97, .92) * .84 * facing * lit);

    // The clear coat. How far the reflection moves across a pixel comes from the
    // edge's radius: derivatives are noisy in such thin triangles.
    float blur = .06 + (N.z > .02 && N.z < .9995 ? min(1.7 / (rounded * N.z), .5) : 0.);
    float f = .05 + .33 * pow(1. - max(dot(N, V), 0.), 5.);
    f *= mix(1., .55, smoothstep(.9, 1., N.z));
    colour = finish(mix(c, studio(reflect(-V, N), blur) * mix(o * o, 1., .15) * mix(.35, 1., lit * .5 + .5), f));
    colour.rgb = mix(plain, colour.rgb, grown);
}";

/// `skin` is read as linear light. A texel that is not there is a hole: hair is
/// often cut out this way.
pub const SKIN: &str = "
uniform sampler2D skin;
uniform int own;                    // the chest or head this part is or is worn on
void main() {
    vec4 worn = texture(skin, t);
    if (worn.a < .25) discard;
    vec3 N = normalize(n), V = normalize(eye - p);
    float facing = dot(N, light), lit = max(facing, 0.) * shadow(facing), o = near(N, 0);
    for (int i = 7; i < 9; i++) if (i != own) o *= near(N, i);
    o = mix(1., o, .75);
    vec3 around = mix(vec3(.30, .29, .30), vec3(.60, .62, .67), N.y * .5 + .5);
    vec3 c = worn.rgb * (around * o + vec3(1., .95, .88) * .76 * lit);
    float f = .022 + .16 * pow(1. - max(dot(N, V), 0.), 5.);
    colour = finish(c + studio(reflect(-V, N), .55) * f * o * mix(.4, 1., lit));
}";

/// For the shadow map, which only wants the depth.
pub const NOTHING: &str = "void main() {}";

pub const BEHIND: &str = "
layout(location = 0) in vec3 at;
uniform mat4 view;
out vec2 q;
void main() {
    q = at.xy;
    gl_Position = view * vec4(at, 1.);
}";

/// The logo's shadow on the page behind it, from how far its outline is.
pub const PAGE: &str = "
in vec2 q;
out vec4 colour;
uniform float grown;
float box(vec2 p, vec2 b, float r) {
    vec2 u = abs(p) - b + r;
    return length(max(u, 0.)) + min(max(u.x, u.y), 0.) - r;
}
void main() {
    vec2 u = (vec2(q.x, -q.y) * STUD - LOGO + vec2(14., -20.)) / UNIT - 190.;
    u = vec2(u.x * .97437 + u.y * .22495, -u.x * .22495 + u.y * .97437);
    float d = max(max(box(u, vec2(150.), 40.), 12. - abs(u.y)), -box(u, vec2(50.), 18.));
    colour = vec4(0., 0., 0., (1. - smoothstep(-16., 16., d)) * .30 * grown);
}";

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
        let start = rig::add(point(0), normal, 0.03);
        let seen = |way: Vec3| {
            let mut gone = 0.02;
            for _ in 0..40 {
                let q = rig::add(start, way, gone);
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
            let u = rig::unit(rig::cross(z, if z[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] }));
            let v = rig::cross(z, u);
            let through = (0..n).filter(|&k| {
                let k = f64::from(k) + 0.5;
                let (s, c) = (k * std::f64::consts::PI * (1.0 + 5f64.sqrt())).sin_cos();
                let r = (k / f64::from(n)).sqrt();
                seen(way(rig::add(u.map(|x| x * r * c), v, r * s), r))
            });
            through.count() as u8
        };
        let sun = rig::unit(LIGHT);
        [
            count(RAYS[0], normal, &|p, r| rig::add(p, normal, (1.0 - r * r).sqrt())),
            count(RAYS[1], sun, &|p, _| rig::unit(rig::add(sun, p, 9f64.to_radians().tan()))),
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
