//! How the character sits: one rigid matrix for each body part.
//!
//! Roblox delivers an avatar standing, as a mesh per part and without joints.
//! The parts are told apart by where they are, the joints follow from that, and
//! a pose turns each part as a whole. Rounded parts overlap at the joints, which
//! is what hides that nothing bends.
//!
//! Units are studs: x right, y up, z towards the viewer. The origin is the point
//! the character sits on.

use super::look::SLOPE;

pub type Vec3 = [f64; 3];
/// Rows of columns, applied to a column vector.
pub type Mat = [[f64; 4]; 4];

pub const UNMOVED: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// The corners of a part's box, as in Roblox's file: y up, the front is -z.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub low: Vec3,
    pub high: Vec3,
}

/// How far the pose is from sitting while the character comes down. The default
/// is the sitting loop. Pairs have the picture's left limb first.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Air {
    /// 1 is a leg stretched down, 0 one on the ledge.
    pub hang: [f64; 2],
    /// Degrees a leg swings up on landing.
    pub kick: [f64; 2],
    /// 0 is a hand on the ledge, 1 one held out.
    pub arm: [f64; 2],
    /// Degrees the chest and the head are tipped forward.
    pub chest: f64,
    pub head: f64,
    /// 1 is upright, 0 along the ledge.
    pub level: f64,
    /// The last part of an arm's reach that is only approached.
    pub give: f64,
}

/// The loop: 8 s calm, 8 s with a glance to the side, 8 s with the wave.
pub const LENGTH: f64 = 24.0;

/// In the air as in Roblox's own fall, for a body of six parts and one of
/// fifteen: a hand from its shoulder, and the degrees of a thigh and a shin.
const HELD: [[Vec3; 2]; 2] = [[[-0.75, -1.1, 0.9], [1.3, -0.9, 0.3]], [[-1.0, -0.6, 0.9], [1.4, -0.3, 0.3]]];
const HANGS: [[[f64; 2]; 2]; 2] = [[[5.0, 0.0], [-9.0, 0.0]], [[-3.0, 14.0], [-15.0, 4.0]]];

/// A part's rough shape, for the light it keeps from what is close to it.
#[derive(Debug, Clone, Copy)]
pub struct Capsule {
    pub part: usize,
    /// Where the shaders look for it: up to 6 is what comes near the logo, 7 is
    /// the chest and 8 the head.
    pub slot: usize,
    /// In the file's coordinates.
    pub ends: [Vec3; 2],
    pub radius: f64,
}

/// How many slots there are.
pub const CAPSULES: usize = 9;

impl Capsule {
    fn new(part: usize, slot: usize, Bounds { low, high }: Bounds) -> Capsule {
        let sides = add(high, low, -1.0);
        let long = (1..3).fold(0, |k, i| if sides[i] > sides[k] { i } else { k });
        let radius = (sides[(long + 1) % 3] + sides[(long + 2) % 3]) / 4.0;
        let middle = add(low, high, 1.0).map(|c| c / 2.0);
        let mut half = [0.0; 3];
        half[long] = (sides[long] / 2.0 - radius).max(0.01);
        Capsule { part, slot, ends: [-1.0, 1.0].map(|k| add(middle, half, k)), radius }
    }
}

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

pub fn product(all: &[Mat]) -> Mat {
    all.iter().fold(UNMOVED, |r, m| mul(&r, m))
}

pub fn at(m: &Mat, p: Vec3) -> Vec3 {
    std::array::from_fn(|i| (0..3).map(|k| m[i][k] * p[k]).sum::<f64>() + m[i][3])
}

pub fn shift([x, y, z]: Vec3) -> Mat {
    [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive tips the top towards the viewer.
pub fn rx(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[1.0, 0.0, 0.0, 0.0], [0.0, c, -s, 0.0], [0.0, s, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive turns the face to the picture's right.
pub fn ry(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[c, 0.0, s, 0.0], [0.0, 1.0, 0.0, 0.0], [-s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive tips the top to the picture's left.
fn rz(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[c, -s, 0.0, 0.0], [s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Turn by `turn`, with the rest point `rest` landing on `on`.
fn pin(turn: &Mat, rest: Vec3, on: Vec3) -> Mat {
    product(&[shift(on), *turn, shift(rest.map(|c| -c))])
}

pub fn add(a: Vec3, b: Vec3, k: f64) -> Vec3 {
    std::array::from_fn(|i| a[i] + b[i] * k)
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn size(a: Vec3) -> f64 {
    dot(a, a).sqrt()
}

pub fn unit(a: Vec3) -> Vec3 {
    let n = size(a);
    a.map(|x| x / if n == 0.0 { 1.0 } else { n })
}

/// The turn that points a hanging limb along `along`, its front as near `front`
/// as it can.
fn frame(along: Vec3, front: Vec3) -> Mat {
    let y = unit(along.map(|c| -c));
    let z = unit(add(front, y, -dot(front, y)));
    let x = cross(y, z);
    let row = |i: usize| [x[i], y[i], z[i], 0.0];
    [row(0), row(1), row(2), [0.0, 0.0, 0.0, 1.0]]
}

fn transposed(m: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

/// A limb's joints: its start, its knee or elbow, its end. The old bodies' limbs
/// are one straight piece.
type Joints = (Vec3, Option<Vec3>, Vec3);

/// Where the joints are for a limb from `start` to reach `target`. `bend` is
/// where the knee or elbow points. The last `give` of the reach is only
/// approached, or a moving elbow snaps as the arm gets straight.
fn aim((a, b, c): Joints, start: Vec3, target: Vec3, bend: Vec3, give: f64) -> Joints {
    let Some(b) = b else { return (start, None, target) };
    let (up, low) = (size(add(a, b, -1.0)), size(add(b, c, -1.0)));
    let d = add(target, start, -1.0);
    let (far, near) = (up + low, (up + low) * (1.0 - give));
    let mut n = size(d);
    if give > 1e-4 && n > near {
        n = near + (far - near) * (1.0 - (-(n - near) / (far - near)).exp());
    }
    // `max` last: with bones of no length the range is upside down, and `clamp`
    // would panic.
    let n = n.min(far - 1e-3).max((up - low).abs() + 1e-3);
    let d = unit(d);
    let side = unit(add(bend, d, -dot(bend, d)));
    let along = (up * up - low * low + n * n) / (2.0 * n);
    let joint = add(add(start, d, along), side, (up * up - along * along).max(0.0).sqrt());
    (start, Some(joint), add(start, d, n))
}

fn wave(t: f64, period: f64, phase: f64) -> f64 {
    (std::f64::consts::TAU * (t / period + phase)).sin()
}

/// 0, easing to 1 between `a` and `b`, staying, easing back between `c` and `d`.
fn bump(t: f64, a: f64, b: f64, c: f64, d: f64) -> f64 {
    let ease = |u: f64| {
        let u = u.clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    ease((t - a) / (b - a)) * (1.0 - ease((t - c) / (d - c)))
}

// What a body part is, as an index into `Rig::part` and the matrices.
const HEAD: usize = 0;
const HIPS: usize = 1;
const CHEST: usize = 2;
const ROLES: usize = 15;
const LEG: usize = 0;
const ARM: usize = 1;
/// Stage x: -1 is the character's right, the picture's left.
const SIDES: [f64; 2] = [-1.0, 1.0];

fn limb(what: usize, side: usize, piece: usize) -> usize {
    3 + what * 6 + side * 3 + piece
}

#[derive(Clone)]
pub struct Rig {
    /// Fifteen parts with elbows and knees, and not six.
    jointed: bool,
    /// The part in each role. On an old body the hips are the chest.
    part: [Option<usize>; ROLES],
    /// Their boxes, turned to face the viewer and standing on y = 0.
    boxes: [Bounds; ROLES],
    waist: Vec3,
    neck: Vec3,
    joints: [[Joints; 2]; 2],
    /// The role each part moves with, accessories included.
    follows: Vec<usize>,
    /// From the file's coordinates to those of `boxes`.
    rest: Mat,
    capsules: Vec<Capsule>,
}

impl Rig {
    /// `None` for a body that is not made of Roblox's six or fifteen parts in
    /// their usual places.
    pub fn new(parts: &[(&str, Bounds)]) -> Option<Rig> {
        let ground = parts.iter().map(|(_, b)| b.low[1]).min_by(f64::total_cmp)?;
        // A half turn, so x and z change sign and their ends change places.
        let turned: Vec<Bounds> = parts
            .iter()
            .map(|(_, Bounds { low, high })| Bounds {
                low: [-high[0], low[1] - ground, -high[2]],
                high: [-low[0], high[1] - ground, -low[2]],
            })
            .collect();
        let middle: Vec<Vec3> = turned.iter().map(|b| add(b.low, b.high, 1.0).map(|c| c / 2.0)).collect();
        let body: Vec<usize> = (0..parts.len()).filter(|&n| parts[n].0.starts_with("Player")).collect();
        let jointed = match body.len() {
            6 => false,
            15 => true,
            _ => return None,
        };

        let mut part = [None; ROLES];
        let head = *body.iter().min_by(|&&a, &&b| middle[b][1].total_cmp(&middle[a][1]))?;
        part[HEAD] = Some(head);
        let mut core: Vec<usize> = body.iter().copied().filter(|&n| n != head).collect();
        core.sort_by(|&a, &b| middle[a][0].abs().total_cmp(&middle[b][0].abs()));
        let mut trunk = core[..if jointed { 2 } else { 1 }].to_vec();
        trunk.sort_by(|&a, &b| middle[a][1].total_cmp(&middle[b][1]));
        part[HIPS] = trunk.first().copied();
        part[CHEST] = trunk.last().copied();
        let pieces = if jointed { 3 } else { 1 };
        for (side, s) in SIDES.into_iter().enumerate() {
            // Nearest the middle first: the leg, then the arm.
            let there: Vec<usize> =
                core.iter().copied().filter(|n| !trunk.contains(n) && middle[*n][0] * s > 0.0).collect();
            if there.len() != 2 * pieces {
                return None;
            }
            for (what, some) in [(LEG, &there[..pieces]), (ARM, &there[pieces..])] {
                let mut some = some.to_vec();
                some.sort_by(|&a, &b| middle[b][1].total_cmp(&middle[a][1]));
                for (piece, n) in some.into_iter().enumerate() {
                    part[limb(what, side, piece)] = Some(n);
                }
            }
        }

        let nothing = Bounds { low: [0.0; 3], high: [0.0; 3] };
        let boxes = part.map(|n| n.map_or(nothing, |n| turned[n]));
        let overlap = |low: usize, high: usize| (boxes[low].high[1] + boxes[high].low[1]) / 2.0;
        let across = |role: usize| (boxes[role].low[0] + boxes[role].high[0]) / 2.0;
        let deep = |role: usize| (boxes[role].low[2] + boxes[role].high[2]) / 2.0;
        let mut joints = [[([0.0; 3], None, [0.0; 3]); 2]; 2];
        for (side, s) in SIDES.into_iter().enumerate() {
            let (arm, leg) = (limb(ARM, side, 0), limb(LEG, side, 0));
            let Bounds { low, high } = boxes[arm];
            let (w, h) = (high[0] - low[0], high[1] - low[1]);
            let inner = if s > 0.0 { low[0] } else { -high[0] };
            let shoulder = [
                s * (inner + if jointed { 0.35 } else { 0.5 } * w),
                high[1] - if jointed { 0.3 } else { 0.25 } * h,
                deep(arm),
            ];
            let Bounds { low, high } = boxes[leg];
            let hip = [across(leg), high[1] + if jointed { -0.12 } else { 0.2 } * (high[1] - low[1]), deep(leg)];
            for (what, start) in [(LEG, hip), (ARM, shoulder)] {
                let [a, b, c] = [0, 1, 2].map(|piece| limb(what, side, piece));
                joints[what][side] = if jointed {
                    let between = |p, q| [(across(p) + across(q)) / 2.0, overlap(q, p), 0.0];
                    let mut bend = between(a, b);
                    bend[1] += if what == LEG { 0.06 } else { 0.0 };
                    (start, Some(bend), between(b, c))
                } else {
                    (start, None, [across(a), boxes[a].low[1], 0.0])
                };
            }
        }

        // An accessory rides on the part whose box is nearest to its middle. A
        // limb has to be clearly nearer than the head or trunk: a tail hangs
        // level with the legs and moves with the hips.
        let distance = |role: usize, n: usize| {
            let (Bounds { low, high }, p) = (boxes[role], middle[n]);
            let gap = size(std::array::from_fn(|i| (low[i] - p[i]).max(0.0).max(p[i] - high[i])));
            let to_middle = part[role].map_or(f64::MAX, |q| size(add(middle[q], p, -1.0)));
            (gap + if role <= CHEST { 0.0 } else { 0.3 }, to_middle)
        };
        let nearest = |n: usize| {
            let used = (0..ROLES).filter(|&role| part[role].is_some()).map(|role| (role, distance(role, n)));
            used.min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))).map(|(role, _)| role)
        };
        let follows = (0..parts.len())
            .map(|n| part.iter().position(|&p| p == Some(n)).or_else(|| nearest(n)))
            .collect::<Option<_>>()?;
        let mut close = vec![HIPS];
        for piece in 0..if jointed { 2 } else { 1 } {
            close.extend([limb(LEG, 0, piece), limb(LEG, 1, piece)]);
        }
        close.extend([limb(ARM, 0, pieces - 1), limb(ARM, 1, pieces - 1)]);
        let slots = close.into_iter().enumerate().chain([(7, CHEST), (8, HEAD)]);
        let capsules = slots.filter_map(|(slot, role)| part[role].map(|n| Capsule::new(n, slot, parts[n].1))).collect();
        let half_turn = [[-1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Some(Rig {
            jointed,
            part,
            boxes,
            waist: [0.0, if jointed { overlap(HIPS, CHEST) } else { boxes[HIPS].low[1] }, 0.0],
            neck: [0.0, overlap(CHEST, HEAD), 0.0],
            joints,
            follows,
            rest: mul(&shift([0.0, -ground, 0.0]), &half_turn),
            capsules,
        })
    }

    pub fn capsules(&self) -> &[Capsule] {
        &self.capsules
    }

    /// The slot of the chest or the head when a part, by its number, is that or
    /// moves with it: what is worn there is not to be shaded by it. Or -1.
    pub fn own(&self, part: usize) -> i32 {
        // An old body's hips are its chest.
        let on = self.part[self.follows[part]];
        [(CHEST, 7), (HEAD, 8)].into_iter().find(|&(role, _)| self.part[role] == on).map_or(-1, |(_, slot)| slot)
    }

    /// A matrix for each part, in the order they were given to [`Rig::new`],
    /// from the file's coordinates to the stage's. `t` goes round after
    /// [`LENGTH`].
    pub fn pose(&self, t: f64, air: &Air) -> Vec<Mat> {
        let moved = self.sit(t, air);
        self.follows.iter().map(|&role| mul(&moved[role], &self.rest)).collect()
    }

    fn sit(&self, t: f64, air: &Air) -> [Mat; ROLES] {
        let new = self.jointed;
        let t = t.rem_euclid(LENGTH);
        let either = |a: f64, b: f64| if new { a } else { b };
        // How far the wave and the glance to the side have come.
        let (go, look) = (bump(t, 17.0, 17.9, 20.6, 21.6), bump(t, 9.2, 10.1, 12.6, 13.6));
        let breath = wave(t, 4.0, 0.0);
        // The legs hang nearly square to the edge, or one would cut into it.
        let (yaw, knees) = (-24.0, -9.0);
        let facing = |p: Vec3| at(&ry(yaw), p);
        let (ledge, tilted) = (rz(SLOPE), rz(SLOPE * (1.0 - air.level)));
        let mut m = [UNMOVED; ROLES];

        let hip = self.joints[LEG][1].0;
        let thick = -self.boxes[limb(LEG, 1, 0)].low[2];
        // The thighs' undersides lie on the edge, which crosses them a third of
        // the way along.
        let seat = [0.0, hip[1] - thick - either(0.0, 0.07), either(0.24, 0.7)];
        let (hips, chest) = if new {
            (
                mul(&tilted, &ry(yaw * 0.35)),
                product(&[rz(SLOPE * 0.35 - 2.0 * go), ry(yaw + 5.0 * look), rx(5.0 + 1.2 * breath + air.chest)]),
            )
        } else {
            let whole = product(&[tilted, ry(yaw), rx(-3.0 + breath + air.chest * 0.6)]);
            (whole, whole)
        };
        let head = product(&[
            rz(SLOPE * 0.1 - 4.0 * go + 3.0 * look),
            ry(yaw + 44.0 * look + 14.0 * go),
            rx(-6.0 + breath - 3.0 * go + air.head),
        ]);
        m[HIPS] = pin(&hips, seat, [0.0, 0.0, -0.06]);
        m[CHEST] = if new { pin(&chest, self.waist, at(&m[HIPS], self.waist)) } else { m[HIPS] };
        m[HEAD] = pin(&head, self.neck, at(&m[CHEST], self.neck));

        for (side, s) in SIDES.into_iter().enumerate() {
            let swing = wave(t, 4.0, if s > 0.0 { 0.25 } else { 0.75 }) * (0.75 + 0.25 * wave(t, 8.0, 0.25));
            let (hip, knee, ankle) = self.joints[LEG][side];
            let (hang, kick) = (air.hang[side], air.kick[side]);
            let to = |sat: f64, hung: f64| sat + (hung - sat) * hang;
            let [upper, lower] = HANGS[usize::from(new)][side];
            let bent = either(to(-95.0 - 2.0 * swing, upper) - kick * 0.3, to(-86.0 - 5.0 * swing, upper) - kick * 0.4);
            let turned = to(knees + either(6.0, 3.0) * s, yaw * either(0.35, 1.0));
            let thigh = product(&[rz(SLOPE * (1.0 - hang)), ry(turned), rx(bent)]);
            let [a, b, c] = [0, 1, 2].map(|piece| limb(LEG, side, piece));
            m[a] = pin(&thigh, hip, at(&m[HIPS], hip));
            if let Some(knee) = knee {
                let shin = product(&[
                    rz(SLOPE * 0.3 * (1.0 - hang)),
                    ry(to(knees + 5.0 * s, yaw * 0.35)),
                    rx(to(-21.0 - 9.0 * swing, lower) - kick),
                ]);
                m[b] = pin(&shin, knee, at(&m[a], knee));
                m[c] = pin(&shin, ankle, at(&m[b], ankle));
            }

            let shoulder = at(&m[CHEST], self.joints[ARM][side].0);
            let arm = self.boxes[limb(ARM, side, 0)];
            let wide = if s > 0.0 { arm.high[0] } else { -arm.low[0] } - either(0.1, 0.65);
            let above = either(0.52, if s > 0.0 { 0.1 } else { 0.22 });
            let rim = at(&ledge, [s * wide * f64::to_radians(yaw).cos(), above, -0.6 + 0.2 * s]);
            // Only the picture's left arm waves.
            let go = if s < 0.0 { go } else { 0.0 };
            let mut target = if go > 0.0 {
                let wag = wave(t, 0.8, 0.0) * bump(t, 17.7, 18.1, 20.3, 20.8);
                let up = if new { [-0.42 + 0.26 * wag, 1.2, 0.35] } else { [-0.6 + 0.25 * wag, 1.35, 0.1] };
                let up = add(shoulder, facing(up), 1.0);
                // The way up goes out to the side.
                let out = add(shoulder, facing([-1.3, 0.0, 0.6]), 1.0);
                add(add(rim.map(|c| c * (1.0 - go).powi(2)), out, 2.0 * go * (1.0 - go)), up, go * go)
            } else {
                rim
            };
            let f = air.arm[side];
            if f > 0.0 {
                // Round the shoulder and not past it.
                let (p, q) = (add(target, shoulder, -1.0), facing(HELD[usize::from(new)][side]));
                let way = unit(add(p.map(|c| c * (1.0 - f)), q, f));
                target = add(shoulder, way, size(p) * (1.0 - f) + size(q) * f);
            }
            let bend = facing([s * 0.6, -0.5 * go, go - 1.0]);
            let joints = aim(self.joints[ARM][side], shoulder, target, bend, air.give);
            self.reach(&mut m, side, joints, facing([0.0, 0.0, 1.0]));
        }
        m
    }

    /// Turn an arm's pieces so that its joints pass through `to`.
    fn reach(&self, m: &mut [Mat; ROLES], side: usize, to: Joints, front: Vec3) {
        let from = self.joints[ARM][side];
        // Out of the resting frame, whose inverse is its transpose, into the new.
        let turn = |u: Vec3, v: Vec3, x: Vec3, y: Vec3| {
            let resting = frame(add(v, u, -1.0), [0.0, 0.0, 1.0]);
            mul(&frame(add(y, x, -1.0), front), &transposed(&resting))
        };
        let [a, b, c] = [0, 1, 2].map(|piece| limb(ARM, side, piece));
        match (from.1, to.1) {
            (Some(elbow), Some(bent)) => {
                let low = turn(elbow, from.2, bent, to.2);
                m[a] = pin(&turn(from.0, elbow, to.0, bent), from.0, to.0);
                m[b] = pin(&low, elbow, bent);
                m[c] = pin(&low, from.2, at(&m[b], from.2));
            }
            _ => m[a] = pin(&turn(from.0, from.2, to.0, to.2), from.0, to.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::{entrance, look};
    use serde_json::Value;

    fn point(v: &Value) -> Vec3 {
        std::array::from_fn(|i| v[i].as_f64().unwrap())
    }

    fn parts(body: &Value) -> Vec<(String, Bounds)> {
        let part = |p: &Value| (p[0].as_str().unwrap().to_owned(), Bounds { low: point(&p[1]), high: point(&p[2]) });
        body["parts"].as_array().unwrap().iter().map(part).collect()
    }

    fn rig(parts: &[(String, Bounds)]) -> Option<Rig> {
        Rig::new(&parts.iter().map(|(n, b)| (n.as_str(), *b)).collect::<Vec<_>>())
    }

    /// The made-up body with this many parts.
    fn body(count: usize) -> Vec<(String, Bounds)> {
        let file: Value = serde_json::from_str(include_str!("rig_expected.json")).unwrap();
        parts(file.as_array().unwrap().iter().find(|b| b["count"] == count).unwrap())
    }

    /// Bodies of made-up boxes, and where three corners of each box landed in the
    /// prototype the poses were chosen from. Three, so a wrong turn shows too.
    /// `CORDIAL_TEST_RIG` names more files of the same shape, for real avatars,
    /// which must not be in the repository.
    #[test]
    fn it_comes_down_sits_and_waves_as_the_prototype_did() {
        let mut files = vec![include_str!("rig_expected.json").to_owned()];
        let more = std::env::var("CORDIAL_TEST_RIG").unwrap_or_default();
        files.extend(more.split(':').filter(|f| !f.is_empty()).map(|f| std::fs::read_to_string(f).unwrap()));
        for file in files {
            for body in serde_json::from_str::<Value>(&file).unwrap().as_array().unwrap() {
                let parts = parts(body);
                let rig = rig(&parts).unwrap();
                for expected in body["poses"].as_array().unwrap() {
                    let t = expected[0].as_f64().unwrap();
                    let now = entrance::state(t);
                    let seat = look::seat(now.drop);
                    let moved: Vec<Mat> = rig.pose(t, &now.air).iter().map(|m| mul(&seat, m)).collect();
                    for (n, (name, b)) in parts.iter().enumerate() {
                        for (k, p) in [b.low, b.high, [b.high[0], b.low[1], b.low[2]]].into_iter().enumerate() {
                            let (got, want) = (at(&moved[n], p), point(&expected[1][n][k]));
                            let off = size(add(got, want, -1.0));
                            assert!(off < 2e-4, "{} {name} {t}: {got:?} and not {want:?}", body["name"]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn accessories_move_with_what_they_are_on() {
        for count in [6, 15] {
            let mut parts = body(count);
            let hat = Bounds { low: [-0.7, 104.8, -0.9], high: [0.7, 105.6, 0.7] };
            let tail = Bounds { low: [-0.2, 101.6, 0.5], high: [0.2, 102.3, 2.0] };
            let far_away = Bounds { low: [50.0, 200.0, 0.0], high: [50.0, 200.0, 0.0] };
            for (name, on) in [("Handle1", hat), ("Handle2", tail), ("Something", far_away)] {
                parts.push((name.into(), on));
            }
            let rig = rig(&parts).unwrap();
            assert_eq!(rig.follows[count], HEAD);
            assert_eq!(rig.part[rig.follows[count + 1]], rig.part[HIPS]);
            // The trunk is one part in the old bodies.
            assert_eq!([rig.own(count), rig.own(count + 1)], [8, if count == 6 { 7 } else { -1 }]);
            assert_eq!(rig.pose(0.0, &Air::default()).len(), count + 3);
        }
    }

    /// Bodies no person would build, but a file from the network may hold.
    #[test]
    fn a_strange_body_is_refused_or_posed_with_finite_numbers() {
        let flat = Bounds { low: [0.0; 3], high: [0.0; 3] };
        assert!(rig(&[]).is_none());
        assert!(rig(&body(6)[..5]).is_none());
        assert!(rig(&vec![("Player1".into(), flat); 15]).is_none());
        let mut posed = 0;
        for count in [6, 15] {
            for squeeze in [0.0, 1e-9, 1e4] {
                let mut parts = body(count);
                for (_, b) in &mut parts {
                    let middle = add(b.low, b.high, 1.0).map(|c| c / 2.0);
                    let half = add(b.high, middle, -1.0).map(|c| c * squeeze);
                    *b = Bounds { low: add(middle, half, -1.0), high: add(middle, half, 1.0) };
                }
                let rig = rig(&parts).unwrap();
                for t in [2.4, 5.0, 19.0] {
                    let moved = rig.pose(t, &entrance::state(t).air);
                    assert!(moved.iter().flatten().flatten().all(|v| v.is_finite()), "{count} {squeeze}");
                    posed += 1;
                }
            }
        }
        assert_eq!(posed, 18);
    }

    #[test]
    fn the_loop_has_no_seam() {
        for count in [6, 15] {
            let rig = rig(&body(count)).unwrap();
            assert_eq!(rig.pose(0.0, &Air::default()), rig.pose(LENGTH, &Air::default()));
        }
    }
}
