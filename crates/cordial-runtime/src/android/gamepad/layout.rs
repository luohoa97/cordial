//! Which Android button or axis each of a controller's own is: its reported
//! capabilities, the quirks table and the user's overrides.

use super::{vendor_family, BTN_JOYSTICK};
use crate::android::input;
use std::sync::OnceLock;

/// What each joydev button and axis index on one pad stands for.
///
/// joydev numbers only what a device declares: `ABS_*` codes in ascending order,
/// and `BTN_*` from `BTN_JOYSTICK` upwards (then those below it). A pad that
/// omits one shifts everything after it, for instance digital triggers make the
/// right stick read as a trigger (#113). The codes come from sysfs
/// (`capabilities/key` and `capabilities/abs`), and if either is unreadable the
/// standard-pad tables are used. The ordering rule is from the kernel's
/// `joydev_connect`, unchecked against hardware; the engine's side is
/// `INFERRED`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Layout {
    pub(super) buttons: Vec<Option<i32>>,
    pub(super) axes: Vec<Option<i32>>,
    /// The `ABS_*` code behind each axis index, which is what a per-device
    /// quirk or `CORDIAL_GAMEPAD_AXES` names an axis by.
    pub(super) abs: Vec<usize>,
}

impl Layout {
    /// The standard pad: every button from `BTN_SOUTH` to `BTN_THUMBR` and axes
    /// X, Y, Z, RX, RY, RZ and one hat. Also the answer when sysfs says nothing.
    pub(super) fn standard() -> Self {
        Layout {
            buttons: (0..15).map(button_keycode).collect(),
            axes: (0..8).map(axis_code).collect(),
            abs: vec![ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y],
        }
    }

    /// From the two sysfs capability masks, in joydev's numbering.
    pub(super) fn from_capabilities(key_mask: &str, abs_mask: &str) -> Self {
        let keys = set_bits(key_mask);
        let low: Vec<usize> = keys.iter().copied().filter(|&c| c < BTN_JOYSTICK).collect();
        let high: Vec<usize> = keys.iter().copied().filter(|&c| c >= BTN_JOYSTICK).collect();
        // `BTN_JOYSTICK` and above first, then `BTN_MISC` up to it: the order
        // `joydev_connect` fills `keymap` in.
        let buttons = high.into_iter().chain(low.into_iter().filter(|&c| c >= BTN_MISC)).map(btn_to_android).collect();
        let abs = set_bits(abs_mask);
        // Linux puts the right stick on RX/RY and analogue triggers on Z/RZ, so
        // a pad with Z and RZ but no RX/RY has its right stick there. Android
        // and SDL read such pads the same way.
        let right_stick_on_z = !abs.contains(&ABS_RX) && !abs.contains(&ABS_RY);
        let axes = abs
            .iter()
            .map(|&c| match c {
                ABS_Z if right_stick_on_z => Some(AXIS_Z),
                ABS_RZ if right_stick_on_z => Some(AXIS_RZ),
                // A pad with its triggers on Z and RZ may declare the pedals
                // too, and two axes would overwrite each other's trigger.
                ABS_GAS if !right_stick_on_z && abs.contains(&ABS_RZ) => None,
                ABS_BRAKE if !right_stick_on_z && abs.contains(&ABS_Z) => None,
                _ => abs_to_android(c),
            })
            .collect();
        Layout { buttons, axes, abs }
    }

    pub(super) fn button(&self, index: u8) -> Option<i32> {
        self.buttons.get(index as usize).copied().flatten()
    }

    pub(super) fn axis(&self, index: u8) -> Option<i32> {
        self.axes.get(index as usize).copied().flatten()
    }

    /// Correct what the capability masks cannot say: which pad this is.
    ///
    /// Sony's and Nintendo's drivers report face buttons by position, `xpad` by
    /// letter, and `BTN_X` is the same number as `BTN_NORTH`. Without this
    /// Square and Triangle are swapped (#276), as are X and Y on a Switch pad.
    /// Android makes the same exception for these vendors.
    pub(super) fn apply_ids(&mut self, ids: &DeviceId) {
        if vendor_family(ids.vendor).is_some() {
            for key in self.buttons.iter_mut().flatten() {
                *key = match *key {
                    KEYCODE_BUTTON_X => KEYCODE_BUTTON_Y,
                    KEYCODE_BUTTON_Y => KEYCODE_BUTTON_X,
                    other => other,
                };
            }
        }
        for &(from, to) in quirk_for(ids).map_or(&[][..], |q| q.axes) {
            self.remap_axis(from, Some(to));
        }
    }

    /// Give the axes the pad declares as `ABS_*` code `abs` the Android axis
    /// `to` (`None` to drop them). A code the pad does not declare is ignored.
    pub(super) fn remap_axis(&mut self, abs: usize, to: Option<i32>) {
        for (i, code) in self.abs.iter().enumerate() {
            if *code == abs {
                self.axes[i] = to;
            }
        }
    }
}

/// `linux/input-event-codes.h` axis codes, and the Android `MotionEvent.AXIS_*`
/// values this module hands the engine.
const ABS_X: usize = 0x00;

const ABS_Y: usize = 0x01;

const ABS_Z: usize = 0x02;

const ABS_RX: usize = 0x03;

const ABS_RY: usize = 0x04;

const ABS_RZ: usize = 0x05;

const ABS_GAS: usize = 0x09;

const ABS_BRAKE: usize = 0x0a;

const ABS_HAT0X: usize = 0x10;

const ABS_HAT0Y: usize = 0x11;

pub(super) const AXIS_X: i32 = 0;

pub(super) const AXIS_Y: i32 = 1;

pub(super) const AXIS_Z: i32 = 11;

const AXIS_RX: i32 = 12;

const AXIS_RY: i32 = 13;

pub(super) const AXIS_RZ: i32 = 14;

pub(super) const AXIS_HAT_X: i32 = 15;

pub(super) const AXIS_HAT_Y: i32 = 16;

pub(super) const AXIS_LTRIGGER: i32 = 17;

pub(super) const AXIS_RTRIGGER: i32 = 18;

/// `BTN_MISC`, the bottom of the range joydev considers buttons at all.
const BTN_MISC: usize = 0x100;

/// Every set bit of a sysfs capability mask, ascending.
///
/// The mask prints as space-separated hex words, most significant first, each
/// 64 bits wide -- the layout [`declares_a_gamepad_button`](super::declares_a_gamepad_button) relies on.
fn set_bits(mask: &str) -> Vec<usize> {
    let words: Vec<&str> = mask.split_whitespace().collect();
    let mut bits = Vec::new();
    for (i, w) in words.iter().rev().enumerate() {
        let Ok(word) = u64::from_str_radix(w, 16) else { continue };
        for b in 0..64 {
            if word >> b & 1 == 1 {
                bits.push(i * 64 + b);
            }
        }
    }
    bits
}

const KEYCODE_BUTTON_X: i32 = 99;

const KEYCODE_BUTTON_Y: i32 = 100;

/// Android `KEYCODE_BUTTON_*` for a Linux `BTN_*` code, or `None`. X and Y are
/// by letter, as `xpad` sends them; [`Layout::apply_ids`] corrects pads that
/// report by position.
fn btn_to_android(code: usize) -> Option<i32> {
    Some(match code {
        0x130 => 96,               // BTN_SOUTH  -> BUTTON_A
        0x131 => 97,               // BTN_EAST   -> BUTTON_B
        0x132 => 98,               // BTN_C      -> BUTTON_C
        0x133 => KEYCODE_BUTTON_X, // BTN_NORTH, the same number as BTN_X
        0x134 => KEYCODE_BUTTON_Y, // BTN_WEST, the same number as BTN_Y
        0x135 => 101,              // BTN_Z      -> BUTTON_Z
        0x136 => 102,              // BTN_TL     -> BUTTON_L1
        0x137 => 103,              // BTN_TR     -> BUTTON_R1
        0x138 => 104,              // BTN_TL2    -> BUTTON_L2
        0x139 => 105,              // BTN_TR2    -> BUTTON_R2
        0x13a => 109,              // BTN_SELECT -> BUTTON_SELECT
        0x13b => 108,              // BTN_START  -> BUTTON_START
        0x13c => 110,              // BTN_MODE   -> BUTTON_MODE
        0x13d => 106,              // BTN_THUMBL -> BUTTON_THUMBL
        0x13e => 107,              // BTN_THUMBR -> BUTTON_THUMBR
        // A D-pad as four buttons rather than a hat (the AYN Odin pads declare
        // no `ABS_HAT0X`); without these they have no D-pad.
        0x220 => 19, // BTN_DPAD_UP    -> DPAD_UP
        0x221 => 20, // BTN_DPAD_DOWN  -> DPAD_DOWN
        0x222 => 21, // BTN_DPAD_LEFT  -> DPAD_LEFT
        0x223 => 22, // BTN_DPAD_RIGHT -> DPAD_RIGHT
        _ => return None,
    })
}

/// Android `MotionEvent.AXIS_*` for a Linux `ABS_*` code, with the right stick
/// on `AXIS_Z`/`AXIS_RZ` as Android does it. `None` for an axis with no entry.
fn abs_to_android(code: usize) -> Option<i32> {
    Some(match code {
        ABS_X => AXIS_X,
        ABS_Y => AXIS_Y,
        ABS_Z => AXIS_LTRIGGER,
        ABS_RX => AXIS_Z,
        ABS_RY => AXIS_RZ,
        ABS_RZ => AXIS_RTRIGGER,
        // Where Xbox pads over Bluetooth put their triggers.
        ABS_GAS => AXIS_RTRIGGER,
        ABS_BRAKE => AXIS_LTRIGGER,
        ABS_HAT0X => AXIS_HAT_X,
        ABS_HAT0Y => AXIS_HAT_Y,
        _ => return None,
    })
}

/// The ids a pad reports, from `/sys/class/input/jsN/device/id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DeviceId {
    pub(super) vendor: u16,
    pub(super) product: u16,
    pub(super) version: u16,
}

pub(super) fn read_device_id(node: i32) -> Option<DeviceId> {
    let read = |name: &str| {
        let text = std::fs::read_to_string(format!("/sys/class/input/js{node}/device/id/{name}")).ok()?;
        u16::from_str_radix(text.trim(), 16).ok()
    };
    Some(DeviceId { vendor: read("vendor")?, product: read("product")?, version: read("version")? })
}

/// A pad whose axes the capability masks get wrong, found by its ids: the masks
/// say which axes exist, not which is the stick. Each entry names where its
/// mapping was read. Ideas from SDL's `gamecontrollerdb.txt` (zlib licence), not
/// its lines.
pub(super) struct Quirk {
    /// Shown in the launch log when the quirk applies.
    pub(super) name: &'static str,
    pub(super) vendor: u16,
    pub(super) products: &'static [u16],
    /// Whether the entry applies only to the old driver, which reports an input
    /// version with bit 15 clear (`hid-sony`), as against the one that replaced
    /// it for the same device (`hid-playstation`, bit 15 set).
    pub(super) legacy_driver_only: bool,
    /// `(ABS_* code, Android axis)`.
    pub(super) axes: &'static [(usize, i32)],
}

const QUIRKS: &[Quirk] = &[Quirk {
    // hid-sony (version 0x0111 / 0x0100) has the right stick on a2/a5 and the
    // triggers on a3/a4; hid-playstation (0x8100 / 0x8111) follows the Linux
    // convention. From SDL's database for 054c:05c4 and 054c:09cc.
    name: "DualShock 4 on hid-sony (right stick on Z/RZ, triggers on RX/RY)",
    vendor: 0x054c,
    products: &[0x05c4, 0x09cc],
    legacy_driver_only: true,
    axes: &[(ABS_Z, AXIS_Z), (ABS_RZ, AXIS_RZ), (ABS_RX, AXIS_LTRIGGER), (ABS_RY, AXIS_RTRIGGER)],
}];

pub(super) fn quirk_for(id: &DeviceId) -> Option<&'static Quirk> {
    QUIRKS.iter().find(|q| {
        q.vendor == id.vendor && q.products.contains(&id.product) && (!q.legacy_driver_only || id.version & 0x8000 == 0)
    })
}

/// `CORDIAL_GAMEPAD_AXES`: `abs=android` pairs, comma separated, applied to
/// every pad after its own layout is worked out.
///
/// Either side is a name or a number. The left is the Linux axis the pad
/// declares (`x y z rx ry rz hat0x hat0y`), the right is the Android axis the
/// engine is told about (`x y z rx ry rz hat_x hat_y ltrigger rtrigger`), or
/// `none` to drop it. `CORDIAL_GAMEPAD_AXES=z=rz,rz=z` swaps two. It is for
/// pads with no [`Quirk`] yet.
pub(super) fn parse_axis_overrides(spec: &str) -> Result<Vec<(usize, Option<i32>)>, String> {
    let named = |name: &str, table: &[(&str, i64)]| -> Option<i64> {
        let n = name.trim().to_ascii_lowercase();
        table.iter().find(|(k, _)| *k == n).map(|(_, v)| *v).or_else(|| match n.strip_prefix("0x") {
            Some(hex) => i64::from_str_radix(hex, 16).ok(),
            None => n.parse().ok(),
        })
    };
    const LINUX: &[(&str, i64)] = &[
        ("x", ABS_X as i64),
        ("y", ABS_Y as i64),
        ("z", ABS_Z as i64),
        ("rx", ABS_RX as i64),
        ("ry", ABS_RY as i64),
        ("rz", ABS_RZ as i64),
        ("hat0x", ABS_HAT0X as i64),
        ("hat0y", ABS_HAT0Y as i64),
    ];
    const ANDROID: &[(&str, i64)] = &[
        ("x", AXIS_X as i64),
        ("y", AXIS_Y as i64),
        ("z", AXIS_Z as i64),
        ("rx", AXIS_RX as i64),
        ("ry", AXIS_RY as i64),
        ("rz", AXIS_RZ as i64),
        ("hat_x", AXIS_HAT_X as i64),
        ("hat_y", AXIS_HAT_Y as i64),
        ("ltrigger", AXIS_LTRIGGER as i64),
        ("rtrigger", AXIS_RTRIGGER as i64),
    ];
    let mut out = Vec::new();
    for pair in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = pair.split_once('=').ok_or_else(|| format!("{pair:?} is not abs=android"))?;
        let from = named(from, LINUX)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| format!("{:?} is not a Linux axis", from.trim()))?;
        let to = if to.trim().eq_ignore_ascii_case("none") {
            None
        } else {
            let v = named(to, ANDROID).ok_or_else(|| format!("{:?} is not an Android axis", to.trim()))?;
            Some(i32::try_from(v).map_err(|_| format!("{:?} is out of range", to.trim()))?)
        };
        out.push((from, to));
    }
    Ok(out)
}

fn axis_overrides() -> &'static [(usize, Option<i32>)] {
    static OVERRIDES: OnceLock<Vec<(usize, Option<i32>)>> = OnceLock::new();
    OVERRIDES.get_or_init(|| {
        let Some(spec) = std::env::var_os("CORDIAL_GAMEPAD_AXES") else {
            return Vec::new();
        };
        match parse_axis_overrides(&spec.to_string_lossy()) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    target: "input::gamepad",
                    "CORDIAL_GAMEPAD_AXES={} ignored: {e}. It is abs=android pairs, \
                     for example z=rz,rz=z; see docs/controllers.md",
                    spec.to_string_lossy()
                );
                Vec::new()
            }
        }
    })
}

/// The layout of `/dev/input/js{id}`, or the standard one if sysfs cannot say.
pub(super) fn read_layout(id: i32) -> Layout {
    let dir = format!("/sys/class/input/js{id}/device/capabilities");
    let read = |name: &str| std::fs::read_to_string(format!("{dir}/{name}")).ok();
    let mut layout = match (read("key"), read("abs")) {
        (Some(key), Some(abs)) => Layout::from_capabilities(&key, &abs),
        _ => Layout::standard(),
    };
    // Said once per pad when anything beyond its capability masks decided its
    // axes, because "my stick is on the wrong axis" is answered by knowing which
    // table was consulted.
    if let Some(ids) = read_device_id(id) {
        if let Some(quirk) = quirk_for(&ids) {
            tracing::info!(
                target: "input::gamepad",
                "js{id} ({:04x}:{:04x}) matches {}; using its axes",
                ids.vendor, ids.product, quirk.name
            );
        }
        layout.apply_ids(&ids);
    }
    for &(from, to) in axis_overrides() {
        layout.remap_axis(from, to);
    }
    if !axis_overrides().is_empty() {
        tracing::info!(target: "input::gamepad", "js{id}: CORDIAL_GAMEPAD_AXES applied");
    }
    if input::trace_gamepad() {
        tracing::trace!(target: "input::gamepad",
            "js{id} buttons {:?} axes {:?} (Android codes by joydev index)",
            layout.buttons, layout.axes
        );
    }
    layout
}

/// Android `KeyEvent.KEYCODE_BUTTON_*` for a joydev button index, assuming the
/// standard layout; a pad that omits `BTN_C`/`BTN_Z` shifts later indices, which
/// this table does not handle. INFERRED that the engine's `keyCode` is an
/// Android keycode at all. `None` past the end: a stray keycode is worse than a
/// missing one.
pub fn button_keycode(index: u8) -> Option<i32> {
    // KEYCODE_BUTTON_A, _B, _C, _X, _Y, _Z, _L1, _R1, _L2, _R2,
    // _SELECT, _START, _MODE, _THUMBL, _THUMBR.
    const KEYS: [i32; 15] = [96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 109, 108, 110, 106, 107];
    KEYS.get(index as usize).copied()
}

/// Android `MotionEvent.AXIS_*` for a joydev axis index, assuming the standard
/// pad's order: left stick, left trigger, right stick, right trigger, hat.
/// Android's right stick is `AXIS_Z`/`AXIS_RZ`, not `AXIS_RX`/`AXIS_RY`. INFERRED
/// like [`button_keycode`].
pub fn axis_code(index: u8) -> Option<i32> {
    // AXIS_X, AXIS_Y, AXIS_LTRIGGER, AXIS_Z, AXIS_RZ, AXIS_RTRIGGER,
    // AXIS_HAT_X, AXIS_HAT_Y.
    const AXES: [i32; 8] = [0, 1, 17, 11, 14, 18, 15, 16];
    AXES.get(index as usize).copied()
}
