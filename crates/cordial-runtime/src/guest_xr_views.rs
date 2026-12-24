//! What the runtime said about the two eyes, kept so that `xrEndFrame`'s log
//! line can say whether the engine submitted the same (issue 154: one eye's
//! picture sits higher than the other's).
//!
//! Nothing here changes a view unless `CORDIAL_XR_PARALLEL_VIEWS=1`. A Quest
//! gives two parallel eyes with the same upward and downward angles; SteamVR
//! may give eyes turned against each other, or angles that differ. An engine
//! that takes the Quest's shape for granted draws the second kind wrongly,
//! which no log of the submitted views can show, since it may submit exactly
//! what it was given. With the switch both eyes get one orientation and the
//! same vertical angles, wide enough to cover what the runtime asked for. An
//! OpenXR application may submit a view other than the located one, so the
//! runtime still places the picture correctly. If the double image goes away
//! with it, that assumption is the cause.

use std::collections::VecDeque;
use std::sync::Mutex;

/// `XrView`'s pose (x y z w, then x y z) and field of view (left, right, up,
/// down). `XrPosef` and `XrFovf` lie next to each other there and in
/// `XrCompositionLayerProjectionView`, so this is read from either.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub pose: [f32; 7],
    pub fov: [f32; 4],
}

// XrViewLocateInfo.displayTime and .space, XrView.pose, sizeof(XrView):
// `tests::layout_gate` holds these to the headers.
pub(super) const LOCATE_TIME: usize = 24;
pub(super) const LOCATE_SPACE: usize = 32;
pub(super) const VIEW_POSE: usize = 16;
pub(super) const VIEW_SIZE: usize = 64;

struct Located {
    time: i64,
    space: u64,
    views: [View; 2],
}

/// The last few answers: the engine may locate the next frame's views before it
/// ends this one.
static LOCATED: Mutex<VecDeque<Located>> = Mutex::new(VecDeque::new());

/// After `xrLocateViews`: note the two views, replacing them first when
/// `make_parallel`.
///
/// # Safety
///
/// `info` is the guest's XrViewLocateInfo and `views` its array of `n` XrView,
/// just filled by the runtime.
pub(super) unsafe fn located(info: u64, n: u32, views: u64, make_parallel: bool) {
    if n != 2 || info == 0 || views == 0 {
        return;
    }
    let at = |i: usize| (views as usize + i * VIEW_SIZE + VIEW_POSE) as *mut View;
    // SAFETY: as the caller promises.
    let (time, space, mut v) = unsafe {
        (
            *((info as usize + LOCATE_TIME) as *const i64),
            *((info as usize + LOCATE_SPACE) as *const u64),
            [at(0).read(), at(1).read()],
        )
    };
    if make_parallel {
        if let Some(p) = parallel(v) {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                super::say(format!(
                    "CORDIAL_XR_PARALLEL_VIEWS: the runtime's eyes [{}] are given to the engine as [{}]",
                    pair_text(&v),
                    pair_text(&p)
                ))
            });
            // SAFETY: as the caller promises; the runtime wrote the same bytes.
            unsafe {
                at(0).write(p[0]);
                at(1).write(p[1]);
            }
            v = p;
        }
    }
    let mut l = LOCATED.lock().unwrap();
    l.retain(|o| (o.time, o.space) != (time, space));
    l.push_back(Located { time, space, views: v });
    if l.len() > 8 {
        l.pop_front();
    }
}

/// How the submitted views compare with the located ones for the same time and
/// space.
pub(super) fn compared(time: i64, space: u64, submitted: &[View; 2]) -> String {
    let l = LOCATED.lock().unwrap();
    match l.iter().find(|o| (o.time, o.space) == (time, space)) {
        Some(o) if o.views == *submitted => "as the runtime located them".into(),
        Some(o) => format!("NOT as located, which was: {}", pair_text(&o.views)),
        None => match l.back() {
            Some(o) => format!(
                "not located for this time and space; last located {:.1} ms earlier in {}: {}",
                (time - o.time) as f64 / 1e6,
                if o.space == space { "the same space" } else { "another space" },
                pair_text(&o.views)
            ),
            None => "never located".into(),
        },
    }
}

/// Where a view was drawn from and how wide it is.
fn view_text(v: &View) -> String {
    let [qx, qy, qz, qw, x, y, z] = v.pose;
    let [l, r, u, d] = v.fov.map(f32::to_degrees);
    format!(
        "at ({x:.4} {y:.4} {z:.4}) m, orientation ({qx:.4} {qy:.4} {qz:.4} {qw:.4}), \
         fov left {l:.2} right {r:.2} up {u:.2} down {d:.2} deg"
    )
}

/// Both views, then the right eye as the left one sees it: a level pair of
/// parallel eyes is a pupil distance along x and no turn at all.
pub(super) fn pair_text(v: &[View; 2]) -> String {
    let back = conj(rot(v[0]));
    let d = turn(back, std::array::from_fn(|i| v[1].pose[4 + i] - v[0].pose[4 + i])).map(|m| m * 1000.0);
    let mut q = mul(back, rot(v[1]));
    if q[3] < 0.0 {
        q = q.map(|c| -c);
    }
    // Twice the vector part is the rotation in radians, for a small one.
    let [pitch, yaw, roll] = [q[0], q[1], q[2]].map(|c| (2.0 * c).to_degrees());
    format!(
        "left {}; right {}; right from left ({:.1} {:.1} {:.1}) mm, turned pitch {pitch:.2} yaw {yaw:.2} roll {roll:.2} deg",
        view_text(&v[0]),
        view_text(&v[1]),
        d[0],
        d[1],
        d[2]
    )
}

/// The two views with the orientation halfway between them and the same
/// vertical angles, each still covering all it covered. `None` when the
/// orientations are not usable.
fn parallel(v: [View; 2]) -> Option<[View; 2]> {
    let (a, b) = (rot(v[0]), rot(v[1]));
    let sign = if (0..4).map(|i| a[i] * b[i]).sum::<f32>() < 0.0 { -1.0 } else { 1.0 };
    let q: [f32; 4] = std::array::from_fn(|i| a[i] + sign * b[i]);
    let len = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    if !len.is_finite() || len < 1.0 {
        return None;
    }
    let q = q.map(|c| c / len);
    let mut out = v;
    for (o, v) in out.iter_mut().zip(&v) {
        let rel = mul(conj(q), rot(*v));
        let [l, r, u, d] = v.fov.map(f32::tan);
        let mut t = [f32::MAX, f32::MIN, f32::MIN, f32::MAX];
        for (x, y) in [(l, u), (l, d), (r, u), (r, d)] {
            let [x, y, z] = turn(rel, [x, y, -1.0]);
            if z.is_nan() || z > -0.05 {
                return None;
            }
            let (x, y) = (x / -z, y / -z);
            t = [t[0].min(x), t[1].max(x), t[2].max(y), t[3].min(y)];
        }
        o.pose[..4].copy_from_slice(&q);
        o.fov = t.map(f32::atan);
    }
    let (up, down) = (out[0].fov[2].max(out[1].fov[2]), out[0].fov[3].min(out[1].fov[3]));
    for o in &mut out {
        o.fov[2] = up;
        o.fov[3] = down;
    }
    Some(out)
}

fn rot(v: View) -> [f32; 4] {
    [v.pose[0], v.pose[1], v.pose[2], v.pose[3]]
}

fn conj([x, y, z, w]: [f32; 4]) -> [f32; 4] {
    [-x, -y, -z, w]
}

fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// `p` rotated by the unit quaternion `q`.
fn turn(q: [f32; 4], p: [f32; 3]) -> [f32; 3] {
    let r = mul(mul(q, [p[0], p[1], p[2], 0.0]), conj(q));
    [r[0], r[1], r[2]]
}

#[cfg(test)]
pub(super) use tests::odd_eyes;

#[cfg(test)]
mod tests {
    use super::*;

    /// Eyes 63 mm apart, turned 5 degrees outward each and 1 degree against each
    /// other in pitch, the vertical angles unequal: what a Quest never gives.
    pub(crate) fn odd_eyes() -> [View; 2] {
        let eye = |yaw: f32, pitch: f32, x: f32, fov: [f32; 4]| {
            let (y, p) = (yaw.to_radians() / 2.0, pitch.to_radians() / 2.0);
            let q = mul([0.0, y.sin(), 0.0, y.cos()], [p.sin(), 0.0, 0.0, p.cos()]);
            View { pose: [q[0], q[1], q[2], q[3], x, 1.6, 0.25], fov: fov.map(f32::to_radians) }
        };
        [eye(5.0, 0.5, -0.0315, [-52.0, 43.0, 48.0, -51.0]), eye(-5.0, -0.5, 0.0315, [-44.0, 53.0, 46.0, -50.0])]
    }

    #[test]
    fn a_pair_is_described_from_the_left_eye() {
        let quarter = std::f32::consts::FRAC_PI_4;
        let level =
            |x| View { pose: [0.0, 0.0, 0.0, 1.0, x, 1.6, 0.25], fov: [-quarter, quarter / 2.0, quarter, -quarter] };
        let t = pair_text(&[level(-0.032), level(0.032)]);
        assert!(
            t.starts_with(
                "left at (-0.0320 1.6000 0.2500) m, orientation (0.0000 0.0000 0.0000 1.0000), \
                 fov left -45.00 right 22.50 up 45.00 down -45.00 deg; right at (0.0320"
            ),
            "{t}"
        );
        assert!(t.ends_with("right from left (64.0 0.0 0.0) mm, turned pitch 0.00 yaw 0.00 roll 0.00 deg"), "{t}");
        let t = pair_text(&odd_eyes());
        assert!(t.contains("turned pitch -1.00 yaw -9.99"), "{t}");
    }

    /// The parallel pair is one orientation and one pair of vertical angles, and
    /// loses no direction the runtime asked for. The control is the same check
    /// with the located angles kept, which must lose some.
    #[test]
    fn parallel_views_cover_what_was_located() {
        let v = odd_eyes();
        let p = parallel(v).unwrap();
        assert_eq!(p[0].pose[..4], p[1].pose[..4]);
        assert_eq!(p[0].fov[2..], p[1].fov[2..]);
        assert_eq!(p[0].pose[4..], v[0].pose[4..]);
        let lost = |fov: [[f32; 4]; 2]| {
            let mut lost = 0;
            for eye in 0..2 {
                let [l, r, u, d] = v[eye].fov.map(f32::tan);
                let [pl, pr, pu, pd] = fov[eye].map(f32::tan);
                for i in 0..=20 {
                    for j in 0..=20 {
                        let (s, t) = (i as f32 / 20.0, j as f32 / 20.0);
                        let ray = turn(rot(v[eye]), [l + (r - l) * s, d + (u - d) * t, -1.0]);
                        let [x, y, z] = turn(conj(rot(p[eye])), ray);
                        let (x, y, e) = (x / -z, y / -z, 1e-4);
                        lost += (x < pl - e || x > pr + e || y > pu + e || y < pd - e) as u32;
                    }
                }
            }
            lost
        };
        assert_eq!(lost([p[0].fov, p[1].fov]), 0);
        assert!(lost([v[0].fov, v[1].fov]) > 0);
        assert!(parallel([View { pose: [0.0; 7], ..v[0] }; 2]).is_none(), "a zero orientation is left alone");
    }
}
