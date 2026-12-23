//! The entrance as one function of time: the flat logo slowly gains its depth,
//! and the character drops onto its ledge.
//!
//! At 0 the picture is the flat logo. From [`ENTRANCE`] on it is the sitting loop
//! and nothing else, and the loop's own clock runs all along, so there is no
//! seam. Lengths are studs, angles degrees.

use super::look::{FAR, FOOT, SEAT, STUD};
use super::math::Vec3;
use super::rig::Air;

/// Seconds the depth takes, and the part of them spent gaining speed, and again
/// losing it.
const GROW: f64 = 1.9;
const RAMP: f64 = 0.38;
/// They start above the window, and touch the ledge.
const START: f64 = 1.6;
const TOUCH: f64 = 2.7;
/// Seconds until everything of the entrance is over.
pub const ENTRANCE: f64 = TOUCH + 0.85;
/// The height above the seat, the speed and the acceleration at `START`.
const HIGH: f64 = 20.0;
const SPEED: f64 = 8.0;
const PULL: f64 = 20.0;
/// The speed left as they touch the ledge, and how hard they are slowing then.
const LEFT: f64 = 4.0;
const BRAKE: f64 = 40.0;
/// So far in front of the logo, until `INTO` before they touch it.
const AHEAD: f64 = 2.3;
const INTO: f64 = 0.36;

/// What the picture is made from.
#[derive(Debug, Clone, Copy)]
pub struct State {
    /// How far the logo's sides have come out of the flat one, 0 to 1.
    pub extrusion: f64,
    /// Whether the character is there at all.
    pub body: bool,
    /// How strong the character's shadow is, and how wide its edge.
    pub shadow_strength: f64,
    pub shadow_blur: f64,
    /// The way from the seat.
    pub drop: Vec3,
    pub air: Air,
}

#[cfg(test)]
impl State {
    /// A row of `rig_expected.json`, without its time.
    pub fn numbers(&self) -> Vec<f64> {
        let Air { hang, kick, arm, chest, head, level, give } = self.air;
        let one = [self.extrusion, f64::from(u8::from(self.body)), self.shadow_strength, self.shadow_blur];
        [&one[..], &self.drop, &hang, &kick, &arm, &[chest, head, level, give]].concat()
    }
}

/// How many times as high to start with the picture's upper edge at `top` on the
/// page. With the legs, the character is about four studs tall below the seat.
pub fn higher(top: f64) -> f64 {
    (((SEAT[1] - top) / STUD + 4.0) / HIGH).max(1.0)
}

pub fn state(t: f64) -> State {
    let extrusion = even(t / GROW, RAMP);
    if t >= ENTRANCE {
        return State {
            extrusion,
            body: true,
            shadow_strength: 1.0,
            shadow_blur: 0.0,
            drop: [0.0; 3],
            air: Air::default(),
        };
    }
    let high = fall(t);
    // 1 in the air, 0 on the ledge.
    let down = |a: f64, b: f64| 1.0 - ease((t - TOUCH - a) / (b - a));
    let ahead = AHEAD * down(-INTO, 0.0);
    // The lens shows what is nearer further from its foot. Without this the way
    // down leans to the left and stalls.
    let aside = (FOOT[0] - SEAT[0]) / FAR * ahead;
    let up = ((SEAT[1] - FOOT[1]) / FAR - high * STUD / FAR) * ahead;
    State {
        extrusion,
        body: t >= START,
        shadow_strength: ease((t - START - 0.1) / (TOUCH - START - 0.1)),
        shadow_blur: 0.9 * ease(high / 9.0),
        drop: [aside, high + up, ahead],
        air: Air {
            hang: [-0.03, 0.03].map(|d| down(-0.36 + d, d)),
            kick: [0.0, 0.05].map(|d| 20.0 * dip(t, TOUCH - 0.02 + d, 0.8)),
            arm: [0.0, 0.03].map(|d| down(-0.34 + d, 0.3 + d)),
            chest: -4.0 * down(-0.4, 0.05) + 7.0 * dip(t, TOUCH - 0.05, 0.8),
            head: 9.0 * down(-0.4, 0.1) + 7.0 * dip(t, TOUCH, 0.85),
            level: 0.6 * down(-0.05, 0.45),
            give: 0.12 * down(0.25, 0.85),
        },
    }
}

/// Speed and acceleration are 0 at both ends.
fn ease(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * (x * (6.0 * x - 15.0) + 10.0)
}

/// A steady speed between two smooth ramps of length `r`.
fn even(x: f64, r: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x > 0.5 {
        return 1.0 - even(1.0 - x, r);
    }
    let k = (x / r).min(1.0);
    (r * (k.powi(3) - k.powi(4) / 2.0) + (x - r).max(0.0)) / (1.0 - r)
}

/// The height above the seat: a quintic, given by the place, the speed and the
/// acceleration at both ends.
fn fall(t: f64) -> f64 {
    let long = TOUCH - START;
    let u = ((t - START) / long).clamp(0.0, 1.0);
    let (v, a, w, b) = (-SPEED * long, -PULL * long * long, -LEFT * long, BRAKE * long * long);
    let [u2, u3, u4, u5] = [2, 3, 4, 5].map(|n| u.powi(n));
    HIGH * (1.0 - 10.0 * u3 + 15.0 * u4 - 6.0 * u5)
        + v * (u - 6.0 * u3 + 8.0 * u4 - 3.0 * u5)
        + a * (u2 - 3.0 * u3 + 3.0 * u4 - u5) / 2.0
        + w * (-4.0 * u3 + 7.0 * u4 - 3.0 * u5)
        + b * (u3 - 2.0 * u4 + u5) / 2.0
}

/// One push that rises fast and dies away.
fn dip(t: f64, start: f64, length: f64) -> f64 {
    let x = ((t - start) / length).clamp(0.0, 1.0);
    x * x * (1.0 - x).powi(3) / 0.03456
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers and the way to write them anew are described in `rig.rs`, at
    /// `it_comes_down_sits_and_waves_as_the_prototype_did`.
    #[test]
    fn it_goes_as_in_the_prototype() {
        let file: serde_json::Value = serde_json::from_str(include_str!("rig_expected.json")).unwrap();
        let rows = file[0]["states"].as_array().unwrap();
        assert!(rows.len() > 8);
        for row in rows {
            let want: Vec<f64> = row.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
            let got = state(want[0]).numbers();
            assert_eq!(got.len(), want.len() - 1);
            assert!(got.iter().zip(&want[1..]).all(|(a, b)| (a - b).abs() < 1e-5), "{want:?} and not {got:?}");
        }
    }

    #[test]
    fn it_starts_flat_and_alone_and_ends_in_the_loop() {
        let first = state(0.0);
        assert!(first.extrusion == 0.0 && !first.body);
        let (last, looping) = (state(ENTRANCE - 1e-6).numbers(), state(ENTRANCE).numbers());
        assert!(last.iter().zip(&looping).all(|(a, b)| (a - b).abs() < 1e-6), "{last:?}");
    }
}
