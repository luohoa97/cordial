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
use super::math::*;

/// The corners of a part's box, as in Roblox's file: y up, the front is -z.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub low: Vec3,
    pub high: Vec3,
}

impl Bounds {
    fn middle(&self) -> Vec3 {
        add(self.low, self.high).map(|c| c / 2.0)
    }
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

/// What differs between a body of six parts and one of fifteen, which has elbows,
/// knees and a waist. Pairs have the picture's left limb first.
struct Build {
    /// How many parts the trunk has, and each limb.
    trunk: usize,
    pieces: usize,
    /// The shoulder: in from the arm's inner side and down from its top, as shares
    /// of its width and its height. The hip: up from the leg's top, in the same way.
    shoulder: [f64; 2],
    hip: f64,
    /// The point sat on: down from the thighs' undersides, and forward.
    seat: [f64; 2],
    /// A sitting thigh's degrees, what its swing adds and its share of the kick.
    thigh: [f64; 3],
    /// Degrees each thigh is turned outwards, and in the air its share of the
    /// body's turn.
    outwards: f64,
    air_turn: f64,
    /// A hand on the ledge: in from the arm's outer side, and above the ledge.
    hand: f64,
    above: [f64; 2],
    /// The waving hand from its shoulder, and how far it goes to each side.
    waving: Vec3,
    wag: f64,
    /// The falling pose: a hand from its shoulder, and the degrees of a thigh and a
    /// shin.
    held: [Vec3; 2],
    hangs: [[f64; 2]; 2],
}

const SIX: Build = Build {
    trunk: 1,
    pieces: 1,
    shoulder: [0.5, 0.25],
    hip: 0.2,
    seat: [0.07, 0.7],
    thigh: [-86.0, 5.0, 0.4],
    outwards: 3.0,
    air_turn: 1.0,
    hand: 0.65,
    above: [0.22, 0.1],
    waving: [-0.6, 1.35, 0.1],
    wag: 0.25,
    held: [[-0.75, -1.1, 0.9], [1.3, -0.9, 0.3]],
    hangs: [[5.0, 0.0], [-9.0, 0.0]],
};

const FIFTEEN: Build = Build {
    trunk: 2,
    pieces: 3,
    shoulder: [0.35, 0.3],
    hip: -0.12,
    seat: [0.0, 0.24],
    thigh: [-95.0, 2.0, 0.3],
    outwards: 6.0,
    air_turn: 0.35,
    hand: 0.1,
    above: [0.52, 0.52],
    waving: [-0.42, 1.2, 0.35],
    wag: 0.26,
    held: [[-1.0, -0.6, 0.9], [1.4, -0.3, 0.3]],
    hangs: [[-3.0, 14.0], [-15.0, 4.0]],
};

/// Degrees the body and the legs are turned, both to the picture's left. The legs
/// hang nearly square to the edge, or one would cut into it.
const YAW: f64 = -24.0;
const KNEES: f64 = -9.0;
/// The same for one that stands.
const STANDS: f64 = -14.0;

/// A part's rough shape, for the light it keeps from what is close to it.
#[derive(Debug, Clone, Copy)]
pub struct Capsule {
    pub part: usize,
    /// Where the shaders look for it: what comes near the logo, then the chest
    /// and the head.
    pub slot: usize,
    /// In the file's coordinates.
    pub ends: [Vec3; 2],
    pub radius: f64,
}

pub const CHEST_SLOT: usize = 7;
const HEAD_SLOT: usize = 8;
/// How many slots there are.
pub const CAPSULES: usize = 9;

impl Capsule {
    fn new(part: usize, slot: usize, shape: Bounds) -> Capsule {
        let sides = sub(shape.high, shape.low);
        let long = (1..3).fold(0, |k, i| if sides[i] > sides[k] { i } else { k });
        let radius = (sides[(long + 1) % 3] + sides[(long + 2) % 3]) / 4.0;
        let mut half = [0.0; 3];
        half[long] = (sides[long] / 2.0 - radius).max(0.01);
        Capsule { part, slot, ends: [-1.0, 1.0].map(|k| add_scaled(shape.middle(), half, k)), radius }
    }
}

/// The turn that points a hanging limb along `along`, its front as near `front`
/// as it can.
fn frame(along: Vec3, front: Vec3) -> Mat {
    let y = unit(along.map(|c| -c));
    let z = unit(add_scaled(front, y, -dot(front, y)));
    let x = cross(y, z);
    let row = |i: usize| [x[i], y[i], z[i], 0.0];
    [row(0), row(1), row(2), [0.0, 0.0, 0.0, 1.0]]
}

/// A limb's joints: its start, its knee or elbow, its end. The old bodies' limbs
/// are one straight piece.
type Joints = (Vec3, Option<Vec3>, Vec3);

/// Where the joints are for a limb from `start` to reach `target`. `bend` is
/// where the knee or elbow points. The last `give` of the reach is only
/// approached, or a moving elbow snaps as the arm gets straight.
fn aim((a, b, c): Joints, start: Vec3, target: Vec3, bend: Vec3, give: f64) -> Joints {
    let Some(b) = b else { return (start, None, target) };
    let (up, low) = (size(sub(a, b)), size(sub(b, c)));
    let d = sub(target, start);
    let (far, near) = (up + low, (up + low) * (1.0 - give));
    let mut n = size(d);
    if give > 1e-4 && n > near {
        n = near + (far - near) * (1.0 - (-(n - near) / (far - near)).exp());
    }
    // `max` last: with bones of no length the range is upside down, and `clamp`
    // would panic.
    let n = n.min(far - 1e-3).max((up - low).abs() + 1e-3);
    let d = unit(d);
    let side = unit(add_scaled(bend, d, -dot(bend, d)));
    let along = (up * up - low * low + n * n) / (2.0 * n);
    let joint = add_scaled(add_scaled(start, d, along), side, (up * up - along * along).max(0.0).sqrt());
    (start, Some(joint), add_scaled(start, d, n))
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

/// What is in each role: a part, a box, a matrix.
type Roles<T> = [T; ROLES];

/// Which part is in each role, told from where the middles of the body's parts
/// are.
fn roles(body: &[usize], middle: &[Vec3], build: &Build) -> Option<Roles<Option<usize>>> {
    let mut part = [None; ROLES];
    let head = *body.iter().min_by(|&&a, &&b| middle[b][1].total_cmp(&middle[a][1]))?;
    part[HEAD] = Some(head);
    let mut core: Vec<usize> = body.iter().copied().filter(|&n| n != head).collect();
    core.sort_by(|&a, &b| middle[a][0].abs().total_cmp(&middle[b][0].abs()));
    let mut trunk = core[..build.trunk].to_vec();
    trunk.sort_by(|&a, &b| middle[a][1].total_cmp(&middle[b][1]));
    part[HIPS] = trunk.first().copied();
    part[CHEST] = trunk.last().copied();
    for (side, s) in SIDES.into_iter().enumerate() {
        // Nearest the middle first: the leg, then the arm.
        let limbs: Vec<usize> =
            core.iter().copied().filter(|n| !trunk.contains(n) && middle[*n][0] * s > 0.0).collect();
        if limbs.len() != 2 * build.pieces {
            return None;
        }
        for (what, some) in [(LEG, &limbs[..build.pieces]), (ARM, &limbs[build.pieces..])] {
            let mut some = some.to_vec();
            some.sort_by(|&a, &b| middle[b][1].total_cmp(&middle[a][1]));
            for (piece, n) in some.into_iter().enumerate() {
                part[limb(what, side, piece)] = Some(n);
            }
        }
    }
    Some(part)
}

/// The height halfway into where two roles' boxes overlap.
fn overlap(boxes: &Roles<Bounds>, low: usize, high: usize) -> f64 {
    (boxes[low].high[1] + boxes[high].low[1]) / 2.0
}

fn joints(boxes: &Roles<Bounds>, build: &Build) -> [[Joints; 2]; 2] {
    let across = |role: usize| (boxes[role].low[0] + boxes[role].high[0]) / 2.0;
    let deep = |role: usize| (boxes[role].low[2] + boxes[role].high[2]) / 2.0;
    let mut joints = [[([0.0; 3], None, [0.0; 3]); 2]; 2];
    for (side, s) in SIDES.into_iter().enumerate() {
        let (arm, leg) = (limb(ARM, side, 0), limb(LEG, side, 0));
        let Bounds { low, high } = boxes[arm];
        let (w, h) = (high[0] - low[0], high[1] - low[1]);
        let inner = if s > 0.0 { low[0] } else { -high[0] };
        let [inwards, down] = build.shoulder;
        let shoulder = [s * (inner + inwards * w), high[1] - down * h, deep(arm)];
        let Bounds { low, high } = boxes[leg];
        let hip = [across(leg), high[1] + build.hip * (high[1] - low[1]), deep(leg)];
        for (what, start) in [(LEG, hip), (ARM, shoulder)] {
            let [a, b, c] = [0, 1, 2].map(|piece| limb(what, side, piece));
            joints[what][side] = if build.pieces == 3 {
                let between = |p, q| [(across(p) + across(q)) / 2.0, overlap(boxes, q, p), 0.0];
                let mut bend = between(a, b);
                bend[1] += if what == LEG { 0.06 } else { 0.0 };
                (start, Some(bend), between(b, c))
            } else {
                (start, None, [across(a), boxes[a].low[1], 0.0])
            };
        }
    }
    joints
}

/// The role each part moves with. An accessory rides on the part whose box is
/// nearest to its middle. A limb has to be clearly nearer than the head or trunk:
/// a tail hangs level with the legs and moves with the hips.
fn follows(part: &Roles<Option<usize>>, boxes: &Roles<Bounds>, middle: &[Vec3]) -> Option<Vec<usize>> {
    let distance = |role: usize, n: usize| {
        let (Bounds { low, high }, p) = (boxes[role], middle[n]);
        let gap = size(std::array::from_fn(|i| (low[i] - p[i]).max(0.0).max(p[i] - high[i])));
        let to_middle = part[role].map_or(f64::MAX, |q| size(sub(middle[q], p)));
        (gap + if role <= CHEST { 0.0 } else { 0.3 }, to_middle)
    };
    let nearest = |n: usize| {
        let used = (0..ROLES).filter(|&role| part[role].is_some()).map(|role| (role, distance(role, n)));
        used.min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))).map(|(role, _)| role)
    };
    (0..middle.len()).map(|n| part.iter().position(|&p| p == Some(n)).or_else(|| nearest(n))).collect()
}

/// The hips, the legs without the feet and the hands come near the logo.
fn capsules(parts: &[(&str, Bounds)], part: &Roles<Option<usize>>, build: &Build) -> Vec<Capsule> {
    let mut close = vec![HIPS];
    for piece in 0..build.pieces.min(2) {
        close.extend([limb(LEG, 0, piece), limb(LEG, 1, piece)]);
    }
    close.extend([limb(ARM, 0, build.pieces - 1), limb(ARM, 1, build.pieces - 1)]);
    let slots = close.into_iter().enumerate().chain([(CHEST_SLOT, CHEST), (HEAD_SLOT, HEAD)]);
    slots.filter_map(|(slot, role)| part[role].map(|n| Capsule::new(n, slot, parts[n].1))).collect()
}

#[derive(Clone)]
pub struct Rig {
    build: &'static Build,
    /// The part in each role. On an old body the hips are the chest.
    part: Roles<Option<usize>>,
    /// Their boxes, turned to face the viewer and standing on y = 0.
    boxes: Roles<Bounds>,
    waist: Vec3,
    neck: Vec3,
    joints: [[Joints; 2]; 2],
    /// The role each part moves with, accessories included.
    follows: Vec<usize>,
    /// From the file's coordinates to those of `boxes`.
    rest: Mat,
    capsules: Vec<Capsule>,
    /// How far anything reaches up, and to either side.
    reach: [f64; 2],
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
        let middle: Vec<Vec3> = turned.iter().map(Bounds::middle).collect();
        let body: Vec<usize> = (0..parts.len()).filter(|&n| parts[n].0.starts_with("Player")).collect();
        let build = match body.len() {
            6 => &SIX,
            15 => &FIFTEEN,
            _ => return None,
        };

        let part = roles(&body, &middle, build)?;
        let nothing = Bounds { low: [0.0; 3], high: [0.0; 3] };
        let boxes = part.map(|n| n.map_or(nothing, |n| turned[n]));
        let waist = if build.trunk == 2 { overlap(&boxes, HIPS, CHEST) } else { boxes[HIPS].low[1] };
        let half_turn = [[-1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Some(Rig {
            build,
            waist: [0.0, waist, 0.0],
            neck: [0.0, overlap(&boxes, CHEST, HEAD), 0.0],
            joints: joints(&boxes, build),
            follows: follows(&part, &boxes, &middle)?,
            rest: mul(&shift([0.0, -ground, 0.0]), &half_turn),
            capsules: capsules(parts, &part, build),
            reach: turned.iter().fold([0.0, 0.0], |[up, aside], Bounds { low, high }| {
                [high[1].max(up), high[0].max(-low[0]).max(aside)]
            }),
            part,
            boxes,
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
        let worn = [(CHEST, CHEST_SLOT), (HEAD, HEAD_SLOT)].into_iter().find(|&(role, _)| self.part[role] == on);
        worn.map_or(-1, |(_, slot)| slot as i32)
    }

    /// A matrix for each part, in the order they were given to [`Rig::new`],
    /// from the file's coordinates to the stage's. `t` goes round after
    /// [`LENGTH`].
    pub fn pose(&self, t: f64, air: &Air) -> Vec<Mat> {
        let moved = self.sit(t, air);
        self.follows.iter().map(|&role| mul(&moved[role], &self.rest)).collect()
    }

    fn sit(&self, t: f64, air: &Air) -> Roles<Mat> {
        let t = t.rem_euclid(LENGTH);
        // How far the wave has come.
        let go = bump(t, 17.0, 17.9, 20.6, 21.6);
        let mut m = [UNMOVED; ROLES];
        self.trunk(&mut m, t, go, air);
        for (side, s) in SIDES.into_iter().enumerate() {
            self.leg(&mut m, side, t, air);
            // Only the picture's left arm waves.
            self.arm(&mut m, side, t, if s < 0.0 { go } else { 0.0 }, air);
        }
        m
    }

    /// The same in the sleigh, facing z with the legs forward, and where the hands
    /// hold the reins, the character's right one first.
    pub fn ride(&self, t: f64) -> (Vec<Mat>, [Vec3; 2]) {
        let t = t.rem_euclid(LENGTH);
        let (breath, shake) = (wave(t, 4.0, 0.0), wave(t, 3.0, 0.25));
        // To the viewer, and once ahead.
        let look = 34.0 + 18.0 * bump(t, 6.0, 7.0, 10.0, 11.0) - 26.0 * bump(t, 15.0, 16.0, 20.0, 21.0);
        let mut m = [UNMOVED; ROLES];
        let hip = self.joints[LEG][1].0;
        let thick = -self.boxes[limb(LEG, 1, 0)].low[2];
        let two = self.build.trunk == 2;
        let lean = rx(3.0 + 1.2 * breath);
        m[HIPS] = pin(if two { &UNMOVED } else { &lean }, [0.0, hip[1] - thick, 0.0], [0.0; 3]);
        m[CHEST] = if two { pin(&lean, self.waist, at(&m[HIPS], self.waist)) } else { m[HIPS] };
        m[HEAD] = pin(&mul(&ry(look), &rx(breath)), self.neck, at(&m[CHEST], self.neck));
        let hands = std::array::from_fn(|side| {
            let s = SIDES[side];
            let (hip, knee, ankle) = self.joints[LEG][side];
            let [a, b, c] = [0, 1, 2].map(|piece| limb(LEG, side, piece));
            m[a] = pin(&mul(&ry(3.0 * s), &rx(-88.0)), hip, at(&m[HIPS], hip));
            if let Some(knee) = knee {
                let shin = rx(-12.0);
                m[b] = pin(&shin, knee, at(&m[a], knee));
                m[c] = pin(&shin, ankle, at(&m[b], ankle));
            }
            let shoulder = at(&m[CHEST], self.joints[ARM][side].0);
            let target = [shoulder[0] * 0.75, 1.0 + 0.05 * shake, 1.4];
            let joints = aim(self.joints[ARM][side], shoulder, target, [0.6 * s, -0.8, -0.3], 0.05);
            // A stretched arm's front is its upper side.
            self.reach(&mut m, side, joints, [0.0, 1.0, 0.0]);
            let hand = limb(ARM, side, self.build.pieces - 1);
            let Bounds { low, high } = self.boxes[hand];
            let up = ((high[1] - low[1]) / 2.0).min(0.3);
            at(&m[hand], [(low[0] + high[0]) / 2.0, low[1] + up, (low[2] + high[2]) / 2.0])
        });
        (self.follows.iter().map(|&role| mul(&m[role], &self.rest)).collect(), hands)
    }

    /// How far it reaches up from the ground and to either side, accessories included.
    pub fn reach_of(&self) -> [f64; 2] {
        self.reach
    }

    /// The same standing on y = 0, waving soon after 0 and once in every round.
    pub fn stand(&self, t: f64) -> Vec<Mat> {
        let t = t.rem_euclid(LENGTH);
        let go = bump(t, 0.5, 1.4, 4.4, 5.5);
        let look = bump(t, 12.0, 13.0, 16.0, 17.0);
        let breath = wave(t, 4.0, 0.0);
        let facing = |p: Vec3| at(&ry(STANDS), p);
        let mut m = [UNMOVED; ROLES];
        m[HIPS] = ry(STANDS);
        // An old body is one piece down to the hips, and would lean off its legs.
        m[CHEST] = if self.build.trunk == 2 {
            pin(&mul(&ry(STANDS), &rx(0.8 + 0.8 * breath)), self.waist, at(&m[HIPS], self.waist))
        } else {
            m[HIPS]
        };
        let head = product(&[rz(-4.0 * go), ry(STANDS * 0.5 + 6.0 * go - 28.0 * look), rx(breath - 2.0 * go)]);
        m[HEAD] = pin(&head, self.neck, at(&m[CHEST], self.neck));
        for (side, s) in SIDES.into_iter().enumerate() {
            for piece in 0..self.build.pieces {
                m[limb(LEG, side, piece)] = m[HIPS];
            }
            let resting = self.joints[ARM][side];
            let shoulder = at(&m[CHEST], resting.0);
            let long = size(sub(resting.2, resting.0));
            let hanging = add(shoulder, facing([s * (0.12 + 0.02 * breath) * long, -long, 0.1 * long]));
            // Only the picture's left arm waves, and its way up goes out to the side.
            let go = if s < 0.0 { go } else { 0.0 };
            let wag = wave(t, 0.8, 0.0) * bump(t, 1.2, 1.6, 4.1, 4.6);
            let [x, y, z] = self.build.waving;
            let up = add(shoulder, facing([x + self.build.wag * wag, y, z]));
            let out = add(shoulder, facing([-1.3, 0.0, 0.6]));
            let way = add_scaled(hanging.map(|c| c * (1.0 - go).powi(2)), out, 2.0 * go * (1.0 - go));
            let bend = facing([s * 0.6, -0.5 * go, go - 1.0]);
            let joints = aim(resting, shoulder, add_scaled(way, up, go * go), bend, 0.02);
            self.reach(&mut m, side, joints, facing([0.0, 0.0, 1.0]));
        }
        self.follows.iter().map(|&role| mul(&m[role], &self.rest)).collect()
    }

    fn trunk(&self, m: &mut Roles<Mat>, t: f64, go: f64, air: &Air) {
        // How far the glance to the side has come.
        let look = bump(t, 9.2, 10.1, 12.6, 13.6);
        let breath = wave(t, 4.0, 0.0);
        let tilted = rz(SLOPE * (1.0 - air.level));
        let hip = self.joints[LEG][1].0;
        let thick = -self.boxes[limb(LEG, 1, 0)].low[2];
        // The thighs' undersides lie on the edge, which crosses them a third of
        // the way along.
        let [down, forward] = self.build.seat;
        let (seat, on) = ([0.0, hip[1] - thick - down, forward], [0.0, 0.0, -0.06]);
        if self.build.trunk == 2 {
            let hips = mul(&tilted, &ry(YAW * 0.35));
            let chest =
                product(&[rz(SLOPE * 0.35 - 2.0 * go), ry(YAW + 5.0 * look), rx(5.0 + 1.2 * breath + air.chest)]);
            m[HIPS] = pin(&hips, seat, on);
            m[CHEST] = pin(&chest, self.waist, at(&m[HIPS], self.waist));
        } else {
            let whole = product(&[tilted, ry(YAW), rx(-3.0 + breath + air.chest * 0.6)]);
            m[HIPS] = pin(&whole, seat, on);
            m[CHEST] = m[HIPS];
        }
        let head = product(&[
            rz(SLOPE * 0.1 - 4.0 * go + 3.0 * look),
            ry(YAW + 44.0 * look + 14.0 * go),
            rx(-6.0 + breath - 3.0 * go + air.head),
        ]);
        m[HEAD] = pin(&head, self.neck, at(&m[CHEST], self.neck));
    }

    fn leg(&self, m: &mut Roles<Mat>, side: usize, t: f64, air: &Air) {
        let (build, s) = (self.build, SIDES[side]);
        let swing = wave(t, 4.0, if s > 0.0 { 0.25 } else { 0.75 }) * (0.75 + 0.25 * wave(t, 8.0, 0.25));
        let (hip, knee, ankle) = self.joints[LEG][side];
        let (hang, kick) = (air.hang[side], air.kick[side]);
        let to = |sat: f64, hung: f64| sat + (hung - sat) * hang;
        let [upper, lower] = build.hangs[side];
        let [sat, swung, kicked] = build.thigh;
        let bent = to(sat - swung * swing, upper) - kick * kicked;
        let turned = to(KNEES + build.outwards * s, YAW * build.air_turn);
        let thigh = product(&[rz(SLOPE * (1.0 - hang)), ry(turned), rx(bent)]);
        let [a, b, c] = [0, 1, 2].map(|piece| limb(LEG, side, piece));
        m[a] = pin(&thigh, hip, at(&m[HIPS], hip));
        if let Some(knee) = knee {
            let shin = product(&[
                rz(SLOPE * 0.3 * (1.0 - hang)),
                ry(to(KNEES + 5.0 * s, YAW * 0.35)),
                rx(to(-21.0 - 9.0 * swing, lower) - kick),
            ]);
            m[b] = pin(&shin, knee, at(&m[a], knee));
            m[c] = pin(&shin, ankle, at(&m[b], ankle));
        }
    }

    /// `go` is how far this arm's wave has come.
    fn arm(&self, m: &mut Roles<Mat>, side: usize, t: f64, go: f64, air: &Air) {
        let (build, s) = (self.build, SIDES[side]);
        let facing = |p: Vec3| at(&ry(YAW), p);
        let shoulder = at(&m[CHEST], self.joints[ARM][side].0);
        let arm = self.boxes[limb(ARM, side, 0)];
        let wide = if s > 0.0 { arm.high[0] } else { -arm.low[0] } - build.hand;
        let rim = at(&rz(SLOPE), [s * wide * YAW.to_radians().cos(), build.above[side], -0.6 + 0.2 * s]);
        let mut target = if go > 0.0 {
            let wag = wave(t, 0.8, 0.0) * bump(t, 17.7, 18.1, 20.3, 20.8);
            let [x, y, z] = build.waving;
            let up = add(shoulder, facing([x + build.wag * wag, y, z]));
            // The way up goes out to the side.
            let out = add(shoulder, facing([-1.3, 0.0, 0.6]));
            add_scaled(add_scaled(rim.map(|c| c * (1.0 - go).powi(2)), out, 2.0 * go * (1.0 - go)), up, go * go)
        } else {
            rim
        };
        let f = air.arm[side];
        if f > 0.0 {
            // Round the shoulder and not past it.
            let (p, q) = (sub(target, shoulder), facing(build.held[side]));
            let way = unit(add_scaled(p.map(|c| c * (1.0 - f)), q, f));
            target = add_scaled(shoulder, way, size(p) * (1.0 - f) + size(q) * f);
        }
        let bend = facing([s * 0.6, -0.5 * go, go - 1.0]);
        let joints = aim(self.joints[ARM][side], shoulder, target, bend, air.give);
        self.reach(m, side, joints, facing([0.0, 0.0, 1.0]));
    }

    /// Turn an arm's pieces so that its joints pass through `to`.
    fn reach(&self, m: &mut Roles<Mat>, side: usize, to: Joints, front: Vec3) {
        let from = self.joints[ARM][side];
        // Out of the resting frame, whose inverse is its transpose, into the new.
        let turn = |u: Vec3, v: Vec3, x: Vec3, y: Vec3| {
            let resting = frame(sub(v, u), [0.0, 0.0, 1.0]);
            mul(&frame(sub(y, x), front), &transposed(&resting))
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
    use serde_json::{json, Value};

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

    /// Where three corners of each part are at `t`. Three, so a wrong turn shows
    /// too.
    fn landed(rig: &Rig, parts: &[(String, Bounds)], t: f64) -> Vec<[Vec3; 3]> {
        let now = entrance::state(t);
        let seat = look::seat(now.drop);
        let corners = |(m, (_, b)): (&Mat, &(String, Bounds))| {
            let m = mul(&seat, m);
            [b.low, b.high, [b.high[0], b.low[1], b.low[2]]].map(|p| at(&m, p))
        };
        rig.pose(t, &now.air).iter().zip(parts).map(corners).collect()
    }

    /// `rig_expected.json` with its bodies and its times, and the rest from the
    /// code as it is.
    fn write_expected() {
        let rounded = |v: f64, by: f64| (v * by).round() / by;
        let mut file: Value = serde_json::from_str(include_str!("rig_expected.json")).unwrap();
        for body in file.as_array_mut().unwrap() {
            let parts = parts(body);
            let rig = rig(&parts).unwrap();
            for pose in body["poses"].as_array_mut().unwrap() {
                let corners = landed(&rig, &parts, pose[0].as_f64().unwrap());
                let corners = corners.iter().map(|part| part.map(|p| p.map(|v| rounded(v, 1e4))));
                pose[1] = json!(corners.collect::<Vec<_>>());
            }
            for row in body.get_mut("states").and_then(Value::as_array_mut).into_iter().flatten() {
                let now = entrance::state(row[0].as_f64().unwrap()).numbers();
                for (kept, v) in row.as_array_mut().unwrap()[1..].iter_mut().zip(now) {
                    *kept = json!(rounded(v, 1e6));
                }
            }
        }
        // A line for each pose, or no difference could be read.
        let text = file.to_string().replace("]]]],[", "]]]],\n[").replace("\"poses\"", "\n\"poses\"");
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/character/rig_expected.json"), text).unwrap();
    }

    /// Bodies of made-up boxes, and where their corners landed in the prototype
    /// the poses were chosen from. `CORDIAL_TEST_RIG` names more files of the same
    /// shape, for real avatars, which must not be in the repository.
    ///
    /// `CORDIAL_WRITE_RIG=1` writes the numbers anew, after a change to the poses
    /// or the entrance. From then on they are a snapshot of this code, which shows
    /// that something moved, and no longer an independent check that it is right.
    #[test]
    fn it_comes_down_sits_and_waves_as_the_prototype_did() {
        if std::env::var_os("CORDIAL_WRITE_RIG").is_some() {
            return write_expected();
        }
        let mut files = vec![include_str!("rig_expected.json").to_owned()];
        let more = std::env::var("CORDIAL_TEST_RIG").unwrap_or_default();
        files.extend(more.split(':').filter(|f| !f.is_empty()).map(|f| std::fs::read_to_string(f).unwrap()));
        for file in files {
            for body in serde_json::from_str::<Value>(&file).unwrap().as_array().unwrap() {
                let parts = parts(body);
                let rig = rig(&parts).unwrap();
                for expected in body["poses"].as_array().unwrap() {
                    let t = expected[0].as_f64().unwrap();
                    for (n, corners) in landed(&rig, &parts, t).into_iter().enumerate() {
                        for (k, got) in corners.into_iter().enumerate() {
                            let want = point(&expected[1][n][k]);
                            let off = size(sub(got, want));
                            assert!(off < 2e-4, "{} {} {t}: {got:?} and not {want:?}", body["name"], parts[n].0);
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
                    let middle = b.middle();
                    let half = sub(b.high, middle).map(|c| c * squeeze);
                    *b = Bounds { low: sub(middle, half), high: add(middle, half) };
                }
                let rig = rig(&parts).unwrap();
                for t in [2.4, 5.0, 19.0] {
                    let moved = rig.pose(t, &entrance::state(t).air);
                    assert!(moved.iter().flatten().flatten().all(|v| v.is_finite()), "{count} {squeeze}");
                    let (moved, hands) = rig.ride(t);
                    assert!(moved.iter().flatten().flatten().chain(hands.iter().flatten()).all(|v| v.is_finite()));
                    assert!(rig.stand(t).iter().flatten().flatten().all(|v| v.is_finite()), "{count} {squeeze}");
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
            assert_eq!(rig.ride(0.0), rig.ride(LENGTH));
            assert_eq!(rig.stand(0.0), rig.stand(LENGTH));
        }
    }

    #[test]
    fn standing_it_is_on_its_feet_and_waves_with_one_hand() {
        for count in [6, 15] {
            let parts = body(count);
            let rig = rig(&parts).unwrap();
            for (t, waves) in [(0.0, false), (3.0, true), (10.0, false), (14.0, false)] {
                let moved = rig.stand(t);
                let middle = |role: usize| rig.part[role].map(|n| at(&moved[n], parts[n].1.middle())).unwrap();
                let lowest = moved.iter().zip(&parts).map(|(m, (_, b))| at(m, b.low)[1]).fold(f64::MAX, f64::min);
                assert!(lowest.abs() < 1e-6, "{count} at {t}: {lowest}");
                assert!(middle(HEAD)[1] > middle(CHEST)[1]);
                let hands = [0, 1].map(|side| middle(limb(ARM, side, rig.build.pieces - 1)));
                assert_eq!(hands[0][1] > middle(CHEST)[1] + 0.5, waves, "{count} at {t}: {hands:?}");
                assert!(hands[1][1] < middle(CHEST)[1] + 0.1 && hands[0][0] < 0.0 && hands[1][0] > 0.0);
            }
        }
    }

    #[test]
    fn in_the_sleigh_it_sits_with_its_hands_and_feet_forward() {
        for count in [6, 15] {
            let parts = body(count);
            let rig = rig(&parts).unwrap();
            for t in [0.0, 8.0, 18.0] {
                let (moved, hands) = rig.ride(t);
                let middle = |role: usize| rig.part[role].map(|n| at(&moved[n], parts[n].1.middle())).unwrap();
                assert!(middle(HEAD)[1] > middle(CHEST)[1] && middle(CHEST)[1] > 0.5);
                for (side, s) in SIDES.into_iter().enumerate() {
                    let thigh = middle(limb(LEG, side, 0));
                    assert!(thigh[2] > 0.3 && (-0.1..0.9).contains(&thigh[1]), "{count} {thigh:?}");
                    let [x, y, z] = hands[side];
                    assert!(x * s > 0.4 && (0.6..1.8).contains(&y) && z > 0.9, "{count} {:?}", hands[side]);
                }
            }
        }
    }
}
