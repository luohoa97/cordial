//! The VR keyboard's parts that need no headset (`guest_xr_keyboard` is the
//! rest): the layout, where a controller's ray lands, what a trigger pull means,
//! when the keyboard is up, and the picture of it.

use std::time::{Duration, Instant};

use crate::android::input::SoftKey;

/// The picture's size in pixels.
pub const WIDTH: i32 = 1100;
pub const HEIGHT: i32 = 540;
/// The strip at the top that shows what the box holds; the five rows fill the rest.
const PREVIEW: i32 = 90;
const ROW: i32 = (HEIGHT - PREVIEW) / 5;
const UNIT: i32 = WIDTH / 11;

/// The panel's size in the world, in metres, and how far ahead and below the eyes
/// it is put.
pub const SIZE: [f32; 2] = [0.66, 0.66 * HEIGHT as f32 / WIDTH as f32];
const AHEAD: f32 = 0.6;
const BELOW: f32 = 0.32;

/// `XrPosef`: orientation x y z w, then position x y z.
pub type Pose = [f32; 7];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Shift,
    /// Between letters and symbols.
    Page,
    Backspace,
    Enter,
    Space,
    Close,
}

#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub key: Key,
    pub x: i32,
    pub y: i32,
    pub w: i32,
}

/// Every key of a page with its place. Each row is eleven units wide.
pub fn cells(symbols: bool) -> Vec<Cell> {
    use Key::*;
    let run = |s: &str| s.chars().map(|c| (Char(c), 1)).collect::<Vec<_>>();
    let digits = [run("1234567890"), vec![(Backspace, 1)]].concat();
    let rows: [Vec<(Key, i32)>; 5] = if symbols {
        [
            digits,
            run("!@#$%^&*()-"),
            [run("_+=[]{}\\|"), vec![(Enter, 2)]].concat(),
            run(";:'\"<>,./?`"),
            vec![(Page, 2), (Char('~'), 1), (Space, 6), (Close, 2)],
        ]
    } else {
        [
            digits,
            run("qwertyuiop'"),
            [run("asdfghjkl"), vec![(Enter, 2)]].concat(),
            [vec![(Shift, 1)], run("zxcvbnm,.?")].concat(),
            vec![(Page, 2), (Space, 7), (Close, 2)],
        ]
    };
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        let mut x = 0;
        for &(key, w) in row {
            out.push(Cell { key, x, y: PREVIEW + r as i32 * ROW, w: w * UNIT });
            x += w * UNIT;
        }
    }
    out
}

/// The key under `(u, v)`, both from 0 to 1 with `v` downwards, as an index into
/// [`cells`].
pub fn key_at(symbols: bool, [u, v]: [f32; 2]) -> Option<usize> {
    let (x, y) = ((u * WIDTH as f32) as i32, (v * HEIGHT as f32) as i32);
    cells(symbols).iter().position(|c| x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + ROW)
}

fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

pub fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = mul(mul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [r[0], r[1], r[2]]
}

/// Where the panel goes for a head at `head`: ahead of it and below the eyes,
/// level, tipped back to face them. Only the head's heading counts, taken from
/// its right hand side so that looking down at the floor does not spin it.
pub fn place(head: Pose) -> Pose {
    let right = rotate([head[0], head[1], head[2], head[3]], [1.0, 0.0, 0.0]);
    let len = (right[0] * right[0] + right[2] * right[2]).sqrt().max(1e-6);
    let ahead = [right[2] / len, -right[0] / len];
    let yaw = (-ahead[0]).atan2(-ahead[1]) / 2.0;
    let tip = -(BELOW / AHEAD).atan() / 2.0;
    let q = mul([0.0, yaw.sin(), 0.0, yaw.cos()], [tip.sin(), 0.0, 0.0, tip.cos()]);
    [q[0], q[1], q[2], q[3], head[4] + ahead[0] * AHEAD, head[5] - BELOW, head[6] + ahead[1] * AHEAD]
}

/// Where the ray of a controller aimed as `aim` meets the front of the panel.
pub fn ray(aim: Pose, panel: Pose) -> Option<[f32; 2]> {
    let back = [-panel[0], -panel[1], -panel[2], panel[3]];
    let o = rotate(back, [aim[4] - panel[4], aim[5] - panel[5], aim[6] - panel[6]]);
    let d = rotate(back, rotate([aim[0], aim[1], aim[2], aim[3]], [0.0, 0.0, -1.0]));
    // From the front only, and only forwards.
    if d[2] > -1e-4 || o[2] <= 0.0 {
        return None;
    }
    let t = -o[2] / d[2];
    let u = (o[0] + t * d[0]) / SIZE[0] + 0.5;
    let v = 0.5 - (o[1] + t * d[1]) / SIZE[1];
    ((0.0..1.0).contains(&u) && (0.0..1.0).contains(&v)).then_some([u, v])
}

/// One controller's trigger.
///
/// `owned` is whether the engine is shown a released trigger. It only changes
/// while the trigger is at rest, so a press is the keyboard's or the game's from
/// start to finish: the engine never sees one half of it, which would leave a
/// button stuck or click something on release.
#[derive(Clone, Copy, Default, Debug)]
pub struct Trigger {
    pub owned: bool,
    /// Seen let go, so that the pull that opened the box types nothing.
    armed: bool,
}

impl Trigger {
    const REST: f32 = 0.1;
    const LET_GO: f32 = 0.4;
    const PRESS: f32 = 0.6;

    /// `value` from 0 to 1, `over` whether the ray is on the panel. True when
    /// this sample presses the key under it.
    pub fn step(&mut self, value: f32, over: bool) -> bool {
        if value < Self::REST {
            self.owned = over;
        }
        if value < Self::LET_GO {
            self.armed = true;
        }
        if !(self.armed && value >= Self::PRESS) {
            return false;
        }
        self.armed = false;
        self.owned && over
    }
}

/// The focused text box, as far as the keyboard cares.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Field {
    /// `textbox_generation()`: moves on every focus and blur.
    pub generation: u32,
    pub password: bool,
    pub multiline: bool,
}

/// How long the keyboard outlasts a lost focus. The engine reports focus, lost,
/// focus within 150 ms (seen on a Steam Frame), which must neither blink it away
/// nor move it.
pub const GRACE: Duration = Duration::from_millis(300);

/// Whether the keyboard is up, and its modifiers.
#[derive(Default)]
pub struct Panel {
    pub open: bool,
    /// The box it was opened for, or the last one while `lost` runs.
    pub field: Field,
    /// No box has focus right now; keys go nowhere.
    lost: Option<Instant>,
    /// The focus generation Close was pressed under: shut until it moves.
    closed: Option<u32>,
    pub shift: bool,
    pub symbols: bool,
}

impl Panel {
    /// True when the keyboard has just come up, so is to be placed.
    pub fn update(&mut self, field: Option<Field>, now: Instant) -> bool {
        match field {
            Some(f) if self.closed != Some(f.generation) => {
                let opened = !self.open;
                if opened {
                    self.shift = false;
                    self.symbols = false;
                }
                *self = Panel { open: true, field: f, lost: None, closed: None, ..*self };
                opened
            }
            Some(_) => false,
            None => {
                if self.open && now.duration_since(*self.lost.get_or_insert(now)) >= GRACE {
                    self.open = false;
                }
                false
            }
        }
    }

    /// What pressing `key` sends to the box, if anything.
    pub fn press(&mut self, key: Key) -> Option<SoftKey> {
        match key {
            Key::Shift => self.shift = !self.shift,
            Key::Page => self.symbols = !self.symbols,
            Key::Close => {
                self.open = false;
                self.closed = Some(self.field.generation);
            }
            _ if self.lost.is_some() => {}
            Key::Char(c) => {
                // One letter, as a phone's keyboard does.
                let c = if self.shift { c.to_ascii_uppercase() } else { c };
                self.shift = false;
                return Some(SoftKey::Char(c));
            }
            Key::Space => return Some(SoftKey::Char(' ')),
            Key::Backspace => return Some(SoftKey::Backspace),
            Key::Enter => return Some(SoftKey::Enter),
        }
        None
    }
}

/// The box's contents as the preview strip shows them: a bar at the caret, a dot
/// per character for a password, and the part around the caret when it is long.
pub fn preview(text: &str, caret: usize, password: bool) -> String {
    const SHOWN: usize = 44;
    let mut s: Vec<char> = text
        .chars()
        .map(|c| match c {
            _ if password => '\u{2022}',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let caret = caret.min(s.len());
    s.insert(caret, '|');
    let from = (caret + 1).saturating_sub(SHOWN);
    s.iter().skip(from).take(SHOWN).collect()
}

/// The select input Cordial asks for in an interaction profile.
pub fn select_input(profile: &str) -> &'static str {
    if profile.ends_with("/khr/simple_controller") {
        "input/select/click"
    } else {
        "input/trigger/value"
    }
}

/// Which hand (0 left, 1 right) `path` is a trigger or select of: the inputs a
/// key press uses, so the engine's actions on them are the ones to hold back.
pub fn select_hand(path: &str) -> Option<usize> {
    let rest = path.strip_prefix("/user/hand/")?;
    let (hand, rest) = rest.split_once("/input/")?;
    let input = rest.split('/').next()?;
    let hand = match hand {
        "left" => 0,
        "right" => 1,
        _ => return None,
    };
    matches!(input, "trigger" | "select").then_some(hand)
}

/// Everything the picture depends on, so it is redrawn only when this changes.
#[derive(Clone, PartialEq, Default)]
pub struct Picture {
    pub symbols: bool,
    pub shift: bool,
    pub multiline: bool,
    /// The key under each controller.
    pub hover: [Option<usize>; 2],
    pub preview: String,
}

/// The picture, `WIDTH` by `HEIGHT`, four bytes a pixel in B G R A order.
pub fn draw(p: &Picture) -> Result<Vec<u8>, gtk4::cairo::Error> {
    use gtk4::cairo::{Context, FontSlant, FontWeight, Format, ImageSurface};

    let mut surface = ImageSurface::create(Format::ARgb32, WIDTH, HEIGHT)?;
    {
        let c = Context::new(&surface)?;
        let fill = |g: f64, x: i32, y: i32, w: i32, h: i32| {
            c.set_source_rgb(g, g, g * 1.08);
            c.rectangle(x as f64, y as f64, w as f64, h as f64);
            c.fill()
        };
        fill(0.09, 0, 0, WIDTH, HEIGHT)?;
        fill(0.02, 6, 6, WIDTH - 12, PREVIEW - 12)?;
        c.select_font_face("sans-serif", FontSlant::Normal, FontWeight::Normal);
        c.set_font_size(36.0);
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.move_to(22.0, (PREVIEW / 2 + 13) as f64);
        c.show_text(&p.preview)?;
        for (i, cell) in cells(p.symbols).iter().enumerate() {
            let grey = if p.hover.contains(&Some(i)) {
                0.55
            } else if cell.key == Key::Shift && p.shift {
                0.42
            } else {
                0.22
            };
            fill(grey, cell.x + 4, cell.y + 4, cell.w - 8, ROW - 8)?;
            let label = match cell.key {
                Key::Char(ch) if p.shift => ch.to_ascii_uppercase().to_string(),
                Key::Char(ch) => ch.to_string(),
                Key::Shift => "Shift".into(),
                Key::Page if p.symbols => "ABC".into(),
                Key::Page => "#+=".into(),
                Key::Backspace => "Bksp".into(),
                Key::Enter if p.multiline => "New line".into(),
                Key::Enter => "Enter".into(),
                Key::Space => "Space".into(),
                Key::Close => "Close".into(),
            };
            c.set_font_size(if label.chars().count() == 1 { 44.0 } else { 28.0 });
            let e = c.text_extents(&label)?;
            c.set_source_rgb(1.0, 1.0, 1.0);
            c.move_to(
                (cell.x + cell.w / 2) as f64 - e.width() / 2.0 - e.x_bearing(),
                // Single characters share a baseline, so a comma does not float
                // to the middle of its key.
                (cell.y + ROW / 2 + 14) as f64,
            );
            c.show_text(&label)?;
        }
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|_| gtk4::cairo::Error::SurfaceFinished)?;
    Ok(data.chunks_exact(stride).flat_map(|row| &row[..WIDTH as usize * 4]).copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_printable_ascii_character_has_a_key_and_the_keys_do_not_overlap() {
        let mut typed = std::collections::BTreeSet::new();
        for symbols in [false, true] {
            let all = cells(symbols);
            for (i, c) in all.iter().enumerate() {
                assert!(c.x >= 0 && c.x + c.w <= WIDTH && c.y >= PREVIEW && c.y + ROW <= HEIGHT, "{c:?}");
                // Its centre and its corners are its own.
                for (x, y) in [(c.x + c.w / 2, c.y + ROW / 2), (c.x, c.y), (c.x + c.w - 1, c.y + ROW - 1)] {
                    let uv = [(x as f32 + 0.5) / WIDTH as f32, (y as f32 + 0.5) / HEIGHT as f32];
                    assert_eq!(key_at(symbols, uv), Some(i), "{c:?}");
                }
                if let Key::Char(ch) = c.key {
                    typed.insert(ch);
                    typed.insert(ch.to_ascii_uppercase());
                }
            }
            for key in [Key::Page, Key::Backspace, Key::Enter, Key::Space, Key::Close] {
                assert_eq!(all.iter().filter(|c| c.key == key).count(), 1, "{key:?}, symbols {symbols}");
            }
        }
        assert_eq!(typed.into_iter().collect::<String>(), ('!'..='~').collect::<String>());
        assert_eq!(key_at(false, [0.5, 0.05]), None, "the preview strip is no key");
    }

    /// A controller's aim pose, at `from`, pointing at `to`.
    fn aim(from: [f32; 3], to: [f32; 3]) -> Pose {
        let d = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
        let yaw = (-d[0]).atan2(-d[2]) / 2.0;
        let pitch = (d[1] / (d[0] * d[0] + d[2] * d[2]).sqrt()).atan() / 2.0;
        let q = mul([0.0, yaw.sin(), 0.0, yaw.cos()], [pitch.sin(), 0.0, 0.0, pitch.cos()]);
        [q[0], q[1], q[2], q[3], from[0], from[1], from[2]]
    }

    #[test]
    fn the_panel_is_ahead_and_below_and_a_ray_finds_the_point_it_aims_at() {
        // Heads at several headings, one looking well down.
        for (yaw, pitch) in [(0.0f32, 0.0f32), (1.9, 0.0), (-2.6, -1.2), (3.1, 0.5)] {
            let q = mul(
                [0.0, (yaw / 2.0).sin(), 0.0, (yaw / 2.0).cos()],
                [(pitch / 2.0).sin(), 0.0, 0.0, (pitch / 2.0).cos()],
            );
            let head = [q[0], q[1], q[2], q[3], 0.3, 1.6, -0.2];
            let p = place(head);
            let ahead = [-yaw.sin(), -yaw.cos()];
            assert!((p[4] - 0.3 - ahead[0] * AHEAD).abs() < 1e-4, "{yaw} {pitch}: {p:?}");
            assert!((p[6] + 0.2 - ahead[1] * AHEAD).abs() < 1e-4, "{yaw} {pitch}: {p:?}");
            assert!((p[5] - (1.6 - BELOW)).abs() < 1e-4);
            // It faces the eyes.
            let n = rotate([p[0], p[1], p[2], p[3]], [0.0, 0.0, 1.0]);
            let to_head = [0.3 - p[4], 1.6 - p[5], -0.2 - p[6]];
            let len = (to_head.iter().map(|x| x * x).sum::<f32>()).sqrt();
            let dot: f32 = (0..3).map(|i| n[i] * to_head[i] / len).sum();
            assert!(dot > 0.999, "{yaw} {pitch}: {dot}");

            for uv in [[0.5, 0.5], [0.05, 0.3], [0.95, 0.9]] {
                let local = [(uv[0] - 0.5) * SIZE[0], (0.5 - uv[1]) * SIZE[1], 0.0];
                let w = rotate([p[0], p[1], p[2], p[3]], local);
                let target = [p[4] + w[0], p[5] + w[1], p[6] + w[2]];
                let hit = ray(aim([0.3, 1.2, -0.2], target), p).expect("on the panel");
                assert!((hit[0] - uv[0]).abs() < 1e-3 && (hit[1] - uv[1]).abs() < 1e-3, "{uv:?} {hit:?}");
            }
        }
        let p = place([0.0, 0.0, 0.0, 1.0, 0.0, 1.6, 0.0]);
        assert_eq!(ray(aim([0.0, 1.2, 0.0], [0.0, 3.0, -0.6]), p), None, "above it");
        assert_eq!(ray(aim([0.0, 1.2, 0.0], [0.0, 1.2, 1.0]), p), None, "behind the player");
        assert_eq!(ray(aim([0.0, 1.0, -1.5], [p[4], p[5], p[6]]), p), None, "from behind the panel");
    }

    /// What the engine is shown: the value, or nothing while the pull is the
    /// keyboard's.
    fn pull(samples: &[(f32, bool)]) -> (Vec<f32>, usize) {
        let mut t = Trigger::default();
        let mut presses = 0;
        let engine = samples
            .iter()
            .map(|&(value, over)| {
                presses += usize::from(t.step(value, over));
                if t.owned {
                    0.0
                } else {
                    value
                }
            })
            .collect();
        (engine, presses)
    }

    #[test]
    fn a_pull_belongs_to_the_keyboard_or_the_game_from_start_to_finish() {
        // Begun on the keyboard: the engine sees none of it, wherever it ends.
        let on = [(0.0, true), (0.3, true), (1.0, true), (1.0, false), (0.5, false), (0.0, false)];
        assert_eq!(pull(&on), (vec![0.0; 6], 1));
        // Begun in the game and dragged over the keyboard: all of it, no key.
        let off = [(0.0, false), (1.0, false), (1.0, true), (0.5, true)];
        assert_eq!(pull(&off), (vec![0.0, 1.0, 1.0, 0.5], 0));
        // Held since before the keyboard opened (the pull that chose the box):
        // no key until it has been let go.
        let held = [(1.0, true), (1.0, true), (0.0, true), (1.0, true)];
        assert_eq!(pull(&held), (vec![1.0, 1.0, 0.0, 0.0], 1));
        // A pull that only wobbles around the press point types once.
        let wobble = [(0.0, true), (0.7, true), (0.55, true), (0.7, true), (0.3, true), (0.7, true)];
        assert_eq!(pull(&wobble).1, 2);
    }

    #[test]
    fn focus_lost_for_a_moment_keeps_the_keyboard_and_close_holds_until_the_next_focus() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let f = |generation| Some(Field { generation, ..Field::default() });
        let mut p = Panel::default();
        assert!(p.update(f(1), t), "opens");
        p.press(Key::Shift);
        // Focus, lost, focus within 150 ms, as the headset's log has it.
        assert!(!p.update(None, ms(16)) && p.open);
        assert_eq!(p.press(Key::Char('a')), None, "no box, no key");
        assert!(!p.update(f(3), ms(150)) && p.open, "not opened again, so not moved");
        assert!(p.shift);
        assert_eq!(p.press(Key::Char('a')), Some(SoftKey::Char('A')));
        assert_eq!(p.press(Key::Char('a')), Some(SoftKey::Char('a')), "Shift is for one letter");

        p.press(Key::Close);
        assert!(!p.open);
        assert!(!p.update(f(3), ms(200)) && !p.open, "stays shut for this box");
        assert!(p.update(f(5), ms(300)), "the next focus opens it");
        assert!(!p.update(None, ms(400)) && p.open);
        assert!(!p.update(None, ms(400) + GRACE) && !p.open, "gone once the grace is over");
    }

    #[test]
    fn the_preview_hides_a_password_and_follows_the_caret() {
        assert_eq!(preview("héllo", 2, false), "hé|llo");
        assert_eq!(preview("pässword", 8, true), "••••••••|");
        assert_eq!(preview("a\nb", 3, false), "a b|");
        let long: String = std::iter::repeat_n('x', 100).chain(['y']).collect();
        let shown = preview(&long, 101, false);
        assert_eq!(shown.chars().count(), 44);
        assert!(shown.ends_with("xy|"), "{shown}");
        assert!(preview(&long, 0, false).starts_with("|xx"));
    }

    #[test]
    fn only_triggers_and_select_buttons_are_held_back() {
        assert_eq!(select_hand("/user/hand/left/input/trigger/value"), Some(0));
        assert_eq!(select_hand("/user/hand/right/input/select/click"), Some(1));
        assert_eq!(select_hand("/user/hand/right/input/trigger"), Some(1));
        for other in [
            "/user/hand/right/input/a/click",
            "/user/hand/right/input/squeeze/value",
            "/user/hand/left/input/thumbstick",
            "/user/hand/left/output/haptic",
            "/user/gamepad/input/trigger_left/value",
        ] {
            assert_eq!(select_hand(other), None, "{other}");
        }
        assert_eq!(select_input("/interaction_profiles/khr/simple_controller"), "input/select/click");
        assert_eq!(select_input("/interaction_profiles/oculus/touch_controller"), "input/trigger/value");
    }
}
