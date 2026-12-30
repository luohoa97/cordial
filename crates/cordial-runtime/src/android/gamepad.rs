//! Gamepads, from the host's joystick devices into `NativeInputInterface`.
//!
//! The engine wants a `gamepadType` with every pad and only PlayStation's value,
//! 1, is established (#276): do not assume 2 is Xbox. ADR-064 has why the others
//! are unknown. There is no rumble: `android/os/Vibrator` is declared in the dex
//! and left unimplemented, because a silent no-op would be a stub that lies.
//!
//! The host half reads Linux's legacy joydev nodes (`/dev/input/js*`) with plain
//! `std::fs`, and is meant to be replaced at [`poll`] (ADR-064 has why not
//! gilrs). joydev reports indices rather than button codes, so [`Layout`]
//! recovers the codes from the capability masks in sysfs, [`button_keycode`] and
//! [`axis_code`] are the fallback when those cannot be read, and [`QUIRKS`] and
//! `CORDIAL_GAMEPAD_AXES` cover what the masks cannot say.
//!
//! Input goes through `NativeInputInterface` because `native/game_activity.cpp`
//! records the GameActivity motion-event path as accepted-and-ignored.

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::OnceLock;

use super::input;

/// On by default; `CORDIAL_GAMEPAD=0` turns it off. A wrong `gamepadType` only
/// draws the wrong glyphs, and `CORDIAL_GAMEPAD_TYPE` overrides it (the launch
/// log names it when an unrecognised pad is seen).
fn enabled() -> bool {
    match SWITCH.load(Ordering::Relaxed) {
        SWITCH_ON => true,
        SWITCH_OFF => false,
        // First read. Not a `OnceLock` any more: the setting can change while a
        // game is running (ADR-044), and a cache that cannot be written is what
        // made it launch-only.
        _ => {
            let on = enabled_for(std::env::var("CORDIAL_GAMEPAD").ok().as_deref());
            // `compare_exchange` so a live change that landed between the load
            // above and here is not overwritten by the environment.
            let _ = SWITCH.compare_exchange(
                SWITCH_UNSET,
                if on { SWITCH_ON } else { SWITCH_OFF },
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            SWITCH.load(Ordering::Relaxed) == SWITCH_ON
        }
    }
}

const SWITCH_UNSET: u8 = 0;
const SWITCH_ON: u8 = 1;
const SWITCH_OFF: u8 = 2;
static SWITCH: AtomicU8 = AtomicU8::new(SWITCH_UNSET);

/// Taken by every test that moves [`SWITCH`], here and in `live_settings`, whose
/// whole-map comparisons would otherwise catch it mid-flip.
#[cfg(test)]
pub(crate) static TEST_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Set when the switch has gone off and pads may still be held. The pump checks
/// it each tick, so turning the setting off costs a relaxed load and not a lock
/// on a path that runs thousands of times a second.
static WITHDRAW: AtomicBool = AtomicBool::new(false);

/// The live setting (ADR-044). Takes effect on the pump's next tick, because the
/// engine's natives are called from there. Turning it off has to disconnect the
/// pads the engine was told about, see [`withdraw`].
pub fn set_enabled(on: bool) {
    SWITCH.store(if on { SWITCH_ON } else { SWITCH_OFF }, Ordering::Relaxed);
    if !on {
        WITHDRAW.store(true, Ordering::Relaxed);
    }
}

/// The setting in force, for the live `get` reply.
pub fn current_enabled() -> bool {
    enabled()
}

/// Tell the engine every announced pad has gone, and let go of the devices. It
/// sends what an unplug sends, and only for announced pads: disconnecting an id
/// the engine never heard of has no reason to be safe.
///
/// `button` and `disconnect` are parameters so the test needs no engine.
fn withdraw(pads: &mut Vec<Pad>, mut button: impl FnMut(i32, i32, i32), mut disconnect: impl FnMut(i32)) -> usize {
    let mut sent = 0;
    for mut pad in pads.drain(..) {
        if pad.announced {
            // The device still exists and Cordial only stops reading it, so the
            // kernel sends no release for held buttons and the engine would keep
            // them down (INFERRED that it holds them across a disconnect).
            release_held(&mut pad, &mut button);
            disconnect(pad.id);
            sent += 1;
        }
    }
    sent
}

/// Send a release for every button this pad still has down. Called on every path
/// that drops a pad, before the disconnect. An unplug's own releases from the
/// kernel are not guaranteed to be readable, since joydev fails every read once
/// the device is gone, and closing the file sends none.
fn release_held(pad: &mut Pad, button: &mut impl FnMut(i32, i32, i32)) {
    let mut held = std::mem::take(&mut pad.held);
    while held != 0 {
        let index = held.trailing_zeros() as u8;
        held &= held - 1;
        if let Some(code) = pad.layout.button(index) {
            button(pad.id, code, ACTION_UP);
        }
    }
}

/// The gate's decision, apart from where it reads it, so a test need not set a
/// variable that `enabled` caches for the whole test binary.
fn enabled_for(v: Option<&str>) -> bool {
    // Present-but-"0" is off; absent is on. `devctl::is_enabled`'s idiom
    // inverted, rather than a second spelling of the same idea.
    !matches!(v, Some("0"))
}

/// `CORDIAL_GAMEPAD_PROBE=1`: announce one pad that does not exist, and send it
/// no events. Meant for sweeping glyph sets, and it does not work yet: Roblox
/// switches glyphs when an input is used, not when a device is announced, so it
/// still needs to send a press inside a joined experience (ADR-064).
fn probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // `0` and empty are off, as in `devctl::is_enabled`.
    *ON.get_or_init(|| matches!(std::env::var("CORDIAL_GAMEPAD_PROBE").as_deref(), Ok(v) if v != "0" && !v.is_empty()))
}

/// `CORDIAL_GAMEPAD_TYPE=N`, which wins over whatever the pad was recognised as.
fn type_override() -> Option<i32> {
    static TYPE: OnceLock<Option<i32>> = OnceLock::new();
    *TYPE.get_or_init(|| {
        let v = std::env::var_os("CORDIAL_GAMEPAD_TYPE")?;
        let n = v.to_string_lossy().trim().parse().ok();
        if n.is_none() {
            tracing::warn!(
                target: "input::gamepad",
                "CORDIAL_GAMEPAD_TYPE={} is not a number; ignoring it",
                v.to_string_lossy()
            );
        }
        n
    })
}

// ------------------------------------------------------------------- joydev
//
// `struct js_event` is 8 bytes: a little-endian u32 of milliseconds, an i16
// value, a u8 type and a u8 index. Decoded by hand rather than through a crate
// that brings in a C library.

const JS_EVENT_BUTTON: u8 = 0x01;
const JS_EVENT_AXIS: u8 = 0x02;
/// Set on the burst joydev queues at open, one packet per button and per axis,
/// with the current state. Counting it gives the device's shape without an
/// `ioctl`, which would need `libc`.
const JS_EVENT_INIT: u8 = 0x80;

const JS_EVENT_LEN: usize = 8;

/// Full-scale deflection on a joydev axis, which reports `-32767..=32767`.
const JS_AXIS_MAX: f32 = 32767.0;

/// `O_NONBLOCK`. Hardcoded rather than taken from `libc`, whose only use in this
/// crate would be this constant; joydev is a Linux interface and this file does
/// not build for anything else.
const O_NONBLOCK: i32 = 0o4000;

/// How many pads to hold at once, Roblox's own limit.
///
/// It bounds the pads held, not the `jsN` numbers looked at: a launcher may
/// show a game only one controller's node, so a pad that is `js5` on the host
/// can be the only one visible (ADR-058).
const MAX_PADS: i32 = 4;

/// How often to look for a pad plugged in after startup. There is no udev to
/// wake on, and this runs on the pump, which must not gain work per tick.
const RESCAN: std::time::Duration = std::time::Duration::from_secs(2);

struct Pad {
    /// The engine's device id: the lowest free slot, so it stays small and dense
    /// whatever the host numbered the node. That the engine wants a small dense
    /// id is INFERRED -- the dex says only `int`.
    id: i32,
    /// The `N` of `/dev/input/jsN`, which is what sysfs and the open are keyed
    /// by. Equal to `id` when the host's nodes start at `js0`, which is why the
    /// two were once one field.
    node: i32,
    file: std::fs::File,
    /// False until the init burst has been counted and the capabilities declared.
    /// No button or axis event is sent before then, as the engine must know a
    /// device's shape first.
    announced: bool,
    /// What each joydev button and axis index means on *this* pad. See
    /// [`Layout`]: the fixed tables below are only its fallback.
    layout: Layout,
    /// What the axes last said, so that one stick's two axes can go to the engine
    /// together. See [`AxisState`].
    sticks: AxisState,
    /// The joydev button indices the engine has been told are down, one bit each,
    /// so the releases can be sent when Cordial drops the pad (see
    /// [`release_held`]).
    held: u32,
}

static PADS: std::sync::Mutex<Vec<Pad>> = std::sync::Mutex::new(Vec::new());
static PAD_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LAST_SCAN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
struct Layout {
    buttons: Vec<Option<i32>>,
    axes: Vec<Option<i32>>,
    /// The `ABS_*` code behind each axis index, which is what a per-device
    /// quirk or `CORDIAL_GAMEPAD_AXES` names an axis by.
    abs: Vec<usize>,
}

impl Layout {
    /// The standard pad: every button from `BTN_SOUTH` to `BTN_THUMBR` and axes
    /// X, Y, Z, RX, RY, RZ and one hat. Also the answer when sysfs says nothing.
    fn standard() -> Self {
        Layout {
            buttons: (0..15).map(button_keycode).collect(),
            axes: (0..8).map(axis_code).collect(),
            abs: vec![ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y],
        }
    }

    /// From the two sysfs capability masks, in joydev's numbering.
    fn from_capabilities(key_mask: &str, abs_mask: &str) -> Self {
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

    fn button(&self, index: u8) -> Option<i32> {
        self.buttons.get(index as usize).copied().flatten()
    }

    fn axis(&self, index: u8) -> Option<i32> {
        self.axes.get(index as usize).copied().flatten()
    }

    /// Correct what the capability masks cannot say: which pad this is.
    ///
    /// Sony's and Nintendo's drivers report face buttons by position, `xpad` by
    /// letter, and `BTN_X` is the same number as `BTN_NORTH`. Without this
    /// Square and Triangle are swapped (#276), as are X and Y on a Switch pad.
    /// Android makes the same exception for these vendors.
    fn apply_ids(&mut self, ids: &DeviceId) {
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
    fn remap_axis(&mut self, abs: usize, to: Option<i32>) {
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
const AXIS_X: i32 = 0;
const AXIS_Y: i32 = 1;
const AXIS_Z: i32 = 11;
const AXIS_RX: i32 = 12;
const AXIS_RY: i32 = 13;
const AXIS_RZ: i32 = 14;
const AXIS_HAT_X: i32 = 15;
const AXIS_HAT_Y: i32 = 16;
const AXIS_LTRIGGER: i32 = 17;
const AXIS_RTRIGGER: i32 = 18;

/// `BTN_MISC`, the bottom of the range joydev considers buttons at all.
const BTN_MISC: usize = 0x100;

/// Every set bit of a sysfs capability mask, ascending.
///
/// The mask prints as space-separated hex words, most significant first, each
/// 64 bits wide -- the layout [`declares_a_gamepad_button`] already relies on.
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
struct DeviceId {
    vendor: u16,
    product: u16,
    version: u16,
}

fn read_device_id(node: i32) -> Option<DeviceId> {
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
struct Quirk {
    /// Shown in the launch log when the quirk applies.
    name: &'static str,
    vendor: u16,
    products: &'static [u16],
    /// Whether the entry applies only to the old driver, which reports an input
    /// version with bit 15 clear (`hid-sony`), as against the one that replaced
    /// it for the same device (`hid-playstation`, bit 15 set).
    legacy_driver_only: bool,
    /// `(ABS_* code, Android axis)`.
    axes: &'static [(usize, i32)],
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

fn quirk_for(id: &DeviceId) -> Option<&'static Quirk> {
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
fn parse_axis_overrides(spec: &str) -> Result<Vec<(usize, Option<i32>)>, String> {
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
fn read_layout(id: i32) -> Layout {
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

/// `InputDevice.SOURCE_GAMEPAD | SOURCE_JOYSTICK`, the `source` half of the
/// `(axis, source)` pair `nativeSetGamepadSupportedMotionWithGamepadType`'s
/// middle two ints are read as. INFERRED, and the least established argument of
/// the six natives -- see the trampoline's own comment.
const SOURCE_GAMEPAD_JOYSTICK: i32 = 0x0000_0401 | 0x0100_0010;

/// `KeyEvent.ACTION_DOWN` / `ACTION_UP`.
const ACTION_DOWN: i32 = 0;
const ACTION_UP: i32 = 1;

/// Decode one 8-byte joydev packet into `(type, index, value)`, apart from the
/// reader so it can be tested without a device.
fn decode(buf: &[u8; JS_EVENT_LEN]) -> (u8, u8, i16) {
    let value = i16::from_le_bytes([buf[4], buf[5]]);
    (buf[6], buf[7], value)
}

/// Tell the engine what this pad is, then its buttons and axes. Connect must
/// come first, because every declaration names the pad by the id it
/// established.
fn announce(id: i32, node: i32, n_buttons: u8, n_axes: u8, layout: &Layout) {
    let family = family_of(read_device_id(node), device_name(node).as_deref());
    let ty = type_for(family.unwrap_or(Family::Unrecognised));
    announce_as(id, node, n_buttons, n_axes, layout, ty);
}

fn announce_as(id: i32, node: i32, n_buttons: u8, n_axes: u8, layout: &Layout, ty: i32) {
    let name = device_name(node);
    let family = family_of(read_device_id(node), name.as_deref()).unwrap_or(Family::Unrecognised);
    // Printed for every pad, because the sweep that establishes the ordinals
    // needs to know which pad produced which glyphs, and a photograph of a
    // screen does not record what was plugged in.
    tracing::info!(
        target: "input::gamepad",
        "gamepad {id}: {} -> {family:?}, announcing gamepadType={ty}",
        name.as_deref().unwrap_or("(no name in /sys)"),
    );
    // Once per process, so whoever meets wrong glyphs is told the override.
    if family != Family::PlayStation {
        static SAID: OnceLock<()> = OnceLock::new();
        SAID.get_or_init(|| {
            tracing::info!(
                target: "input::gamepad",
                "the button glyphs Roblox draws may show the wrong \
                 controller brand. Only PlayStation's value is known; see \
                 docs/controllers.md. The buttons themselves work. \
                 Override with CORDIAL_GAMEPAD_TYPE=<n>, or set CORDIAL_GAMEPAD=0 to \
                 turn gamepad support off. If you find the value that draws your pad's \
                 own glyphs, please report it: it settles this for everybody."
            );
        });
    }
    input::deliver_gamepad_connect(id, ty);
    for i in 0..n_buttons {
        if let Some(code) = layout.button(i) {
            input::deliver_gamepad_supported_key(id, code, true, ty);
        }
    }
    for i in 0..n_axes {
        if let Some(code) = layout.axis(i) {
            input::deliver_gamepad_supported_motion(id, code, SOURCE_GAMEPAD_JOYSTICK, true, ty);
        }
    }
}

/// Reverse a direction. Written as a subtraction because `-0.0` is a value a
/// stick at rest would otherwise put in the trace and the call.
fn flip(v: f32) -> f32 {
    0.0 - v
}

/// One `nativeGamepadAxisEvent`: the Android axis the engine looks the call up
/// by, and the three floats it reads as a `Vector3`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct AxisCall {
    axis: i32,
    x: f32,
    y: f32,
    z: f32,
}

/// What a pad's axes last said.
///
/// The engine's native takes a whole `Vector3` as an input's new position despite
/// its name, so a stick is one call carrying x and y; one axis sent alone as
/// `(value, 0, 0)` overwrites the other (ADR-064). Each event is folded into
/// this state first.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct AxisState {
    /// Left stick, as the pad reports it: `-1.0..=1.0`, positive is down.
    left: (f32, f32),
    right: (f32, f32),
    /// The two halves of a hat, which Linux reports as two axes.
    hat: (f32, f32),
}

impl AxisState {
    /// Fold one axis movement in and say what to tell the engine, or `None` for
    /// an axis it has no use for. `value` is `-1.0..=1.0` as joydev scales it.
    ///
    /// The conventions are the engine's (ADR-064). A stick's y is positive up, so
    /// Android's is negated. A hat is read from z (positive is right or up), and
    /// up also needs x or y non-zero beside it, which carrying the hat's own x and
    /// y provides; why is not understood. INFERRED: the right stick follows the
    /// left, and a trigger is read from z as `0.0..=1.0`, rescaled from joydev's
    /// `-1.0` rest.
    fn apply(&mut self, axis: i32, value: f32) -> Option<AxisCall> {
        let v = value.clamp(-1.0, 1.0);
        match axis {
            AXIS_X => self.left.0 = v,
            AXIS_Y => self.left.1 = v,
            AXIS_Z => self.right.0 = v,
            AXIS_RZ => self.right.1 = v,
            AXIS_HAT_X => self.hat.0 = v,
            AXIS_HAT_Y => self.hat.1 = v,
            AXIS_LTRIGGER | AXIS_RTRIGGER => {
                return Some(AxisCall { axis, x: 0.0, y: 0.0, z: (v + 1.0) / 2.0 });
            }
            _ => return None,
        }
        Some(match axis {
            AXIS_X | AXIS_Y => AxisCall { axis: AXIS_X, x: self.left.0, y: flip(self.left.1), z: 0.0 },
            AXIS_Z | AXIS_RZ => AxisCall { axis: AXIS_Z, x: self.right.0, y: flip(self.right.1), z: 0.0 },
            AXIS_HAT_X => AxisCall { axis, x: self.hat.0, y: self.hat.1, z: self.hat.0 },
            _ => AxisCall { axis, x: self.hat.0, y: self.hat.1, z: flip(self.hat.1) },
        })
    }
}

/// The call one joydev axis event becomes on this pad, if any.
fn axis_call(layout: &Layout, sticks: &mut AxisState, index: u8, value: i16) -> Option<AxisCall> {
    sticks.apply(layout.axis(index)?, value as f32 / JS_AXIS_MAX)
}

/// Send one axis movement as the call the engine reads it as. See [`AxisState`].
fn send_axis(id: i32, index: u8, value: i16, layout: &Layout, sticks: &mut AxisState) {
    if let Some(c) = axis_call(layout, sticks, index, value) {
        input::deliver_gamepad_axis(id, c.axis, c.x, c.y, c.z);
    }
}

/// What kind of pad this is, as far as the host can tell. The `gamepadType`
/// ordinals are mostly unknown, but knowing the pad makes each one a single
/// lookup to fill in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Xbox,
    PlayStation,
    Nintendo,
    /// Something real that matched nothing above. Distinct from "no name to
    /// read": a pad whose name is unrecognised is evidence about the table, and
    /// a pad whose name could not be read is evidence about the machine.
    Unrecognised,
}

/// The family a vendor id settles on its own. Asked before the name, because a
/// DualShock 4 over Bluetooth is only "Wireless Controller" (#276).
fn vendor_family(vendor: u16) -> Option<Family> {
    match vendor {
        0x054c => Some(Family::PlayStation),
        0x057e => Some(Family::Nintendo),
        _ => None,
    }
}

/// What the pad on `js{node}` is, or `None` if sysfs says nothing about it.
fn family_of(ids: Option<DeviceId>, name: Option<&str>) -> Option<Family> {
    ids.and_then(|i| vendor_family(i.vendor)).or_else(|| name.map(classify))
}

/// Classify a joydev device name, for a pad whose vendor does not settle it. The
/// strings are what `xpad`, `hid-playstation`, `hid-sony` and `hid-nintendo`
/// report, and third-party pads usually imitate them.
pub fn classify(name: &str) -> Family {
    let n = name.to_ascii_lowercase();
    let has = |needle: &str| n.contains(needle);
    if has("dualsense")
        || has("dualshock")
        || has("playstation")
        || has("sony")
        || has("ps3")
        || has("ps4")
        || has("ps5")
    {
        return Family::PlayStation;
    }
    if has("nintendo") || has("switch pro") || has("joy-con") || has("joycon") {
        return Family::Nintendo;
    }
    if has("xbox") || has("x-box") || has("xinput") {
        return Family::Xbox;
    }
    Family::Unrecognised
}

/// The pad's name from `/sys`. `None` means the file was not readable, which is
/// not the same as a name that matched nothing.
fn device_name(id: i32) -> Option<String> {
    let path = format!("/sys/class/input/js{id}/device/name");
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

/// The `gamepadType` to announce for a pad of this family.
///
/// PlayStation is 1: reported from a DualShock 4, where 0 drew Xbox glyphs and 1
/// drew PlayStation ones (#276). The rest send 0, which nothing establishes
/// beyond that report; a number goes in here when a pad has shown what it draws,
/// and not before.
fn type_for(family: Family) -> i32 {
    type_override().unwrap_or(match family {
        Family::PlayStation => 1,
        Family::Xbox | Family::Nintendo | Family::Unrecognised => 0,
    })
}

/// The first `BTN_JOYSTICK` and the last `BTN_THUMBR`, from
/// `linux/input-event-codes.h`. A mouse's buttons are below, at 0x110.
const BTN_JOYSTICK: usize = 0x120;
const BTN_THUMBR: usize = 0x13f;

/// Whether a `capabilities/key` bitmask claims any joystick or gamepad button.
/// sysfs prints it as space-separated hex words of 64 bits, most significant
/// first.
fn declares_a_gamepad_button(mask: &str) -> bool {
    let words: Vec<&str> = mask.split_whitespace().collect();
    (BTN_JOYSTICK..=BTN_THUMBR).any(|bit| {
        words
            .len()
            .checked_sub(1 + bit / 64)
            .and_then(|i| u64::from_str_radix(words[i], 16).ok())
            .is_some_and(|word| word >> (bit % 64) & 1 == 1)
    })
}

/// Devices that declare joystick buttons and are not controllers, by vendor and
/// product. SDL and systemd's `60-input-id.hwdb` both list this one: the lighting
/// chip on ASRock boards.
const NOT_CONTROLLERS: [(u16, u16); 1] = [(0x26ce, 0x01a2)];

fn is_known_not_a_controller(ids: &DeviceId) -> bool {
    NOT_CONTROLLERS.contains(&(ids.vendor, ids.product))
}

/// Whether `/dev/input/jsN` is a controller: joydev binds to anything with
/// `ABS_X`/`ABS_Y`, such as `keyd virtual pointer`, which became a phantom pad.
///
/// The test is udev's `input_id` one, a button in `BTN_JOYSTICK..=BTN_THUMBR`,
/// and then [`NOT_CONTROLLERS`]. A device whose capabilities cannot be read is accepted,
/// so that "I could not check" does not become "you have no controller".
fn is_a_controller(id: i32) -> bool {
    if read_device_id(id).is_some_and(|ids| is_known_not_a_controller(&ids)) {
        return false;
    }
    let path = format!("/sys/class/input/js{id}/device/capabilities/key");
    match std::fs::read_to_string(&path) {
        Ok(mask) => {
            let yes = declares_a_gamepad_button(&mask);
            if !yes {
                // Named, for whoever asks why a device is ignored.
                if input::trace_gamepad() {
                    let name = device_name(id);
                    tracing::trace!(target: "input::gamepad",
                        "/dev/input/js{id} ({}) declares no joystick or \
                         gamepad button, so it is not a controller; ignoring it",
                        name.as_deref().unwrap_or("no name in /sys")
                    );
                }
            }
            yes
        }
        Err(_) => true,
    }
}

/// The `N` in `jsN`, or `None` for any other name in `/dev/input`. Digits only,
/// as the rest of the file trusts this number.
fn js_node(name: &str) -> Option<i32> {
    let digits = name.strip_prefix("js")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The joydev nodes this process can see right now, in numeric order.
///
/// A directory read rather than `js0..js3` opened blind, so a launcher that hands
/// a game one controller under whatever number the host gave it still finds it.
fn visible_nodes() -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    let mut nodes: Vec<i32> = entries.flatten().filter_map(|e| js_node(&e.file_name().to_string_lossy())).collect();
    nodes.sort_unstable();
    nodes
}

/// The lowest engine device id no held pad is using.
fn free_slot(pads: &[Pad]) -> i32 {
    (0..).find(|id| !pads.iter().any(|p| p.id == *id)).unwrap_or(0)
}

fn open_pad(id: i32) -> Option<std::fs::File> {
    // Asked before the open, not after: opening a joydev node makes the driver
    // queue an init burst, and the whole cost of getting this wrong is that
    // burst being read as a pad arriving.
    if !is_a_controller(id) {
        return None;
    }
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        // Without this the first read blocks the pump, and the pump is the loop
        // that drives every other input path and the engine's own idle
        // keepalive. A gamepad that stops the mouse working is a worse bug than
        // no gamepad at all.
        .custom_flags(O_NONBLOCK)
        .open(format!("/dev/input/js{id}"))
        .ok()
}

/// Drain everything this pad has queued, announcing it on the first look.
/// Returns false when the device has gone (an unplugged pad fails with `ENODEV`
/// rather than EOF), so the caller disconnects and drops it.
fn drain(pad: &mut Pad) -> bool {
    let mut buf = [0u8; JS_EVENT_LEN];
    let mut init_buttons = 0u8;
    let mut init_axes = 0u8;
    // Held until the init burst has been counted, because the declaration has to
    // reach the engine before any of them do.
    let mut deferred: Vec<(u8, u8, i16)> = Vec::new();
    loop {
        match pad.file.read(&mut buf) {
            Ok(JS_EVENT_LEN) => {
                let (kind, index, value) = decode(&buf);
                let init = kind & JS_EVENT_INIT != 0;
                match (init, kind & !JS_EVENT_INIT) {
                    // `saturating_add`: an index of 255 must not panic the input
                    // pump in a debug build.
                    (true, JS_EVENT_BUTTON) => {
                        init_buttons = init_buttons.max(index.saturating_add(1));
                        // See `replay_init`. Before the announcement the record
                        // waits its turn; after it, this is joydev re-sending
                        // the pad's state because the queue overflowed.
                        match replay_init(pad.held, index, value) {
                            Some((k, index, value)) if pad.announced => {
                                dispatch(pad.id, k, index, value, &pad.layout, &mut pad.sticks, &mut pad.held)
                            }
                            Some(record) => deferred.push(record),
                            None => {}
                        }
                    }
                    (true, JS_EVENT_AXIS) => {
                        init_axes = init_axes.max(index.saturating_add(1));
                        // See `replay_init`: after the announcement this is a
                        // re-send, and a stick let go during the stall says so
                        // nowhere else. Before it, the record only declares.
                        let stick_or_hat = matches!(
                            pad.layout.axis(index),
                            Some(AXIS_X | AXIS_Y | AXIS_Z | AXIS_RZ | AXIS_HAT_X | AXIS_HAT_Y)
                        );
                        if pad.announced && stick_or_hat {
                            send_axis(pad.id, index, value, &pad.layout, &mut pad.sticks);
                        }
                    }
                    (false, k) if pad.announced => {
                        dispatch(pad.id, k, index, value, &pad.layout, &mut pad.sticks, &mut pad.held)
                    }
                    (false, k) => deferred.push((k, index, value)),
                    _ => {}
                }
            }
            // A short read on an 8-byte record interface should not happen; if
            // it does, treating it as "nothing more to say this tick" is safer
            // than looping on a partial packet.
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    if !pad.announced && (init_buttons > 0 || init_axes > 0) {
        announce(pad.id, pad.node, init_buttons, init_axes, &pad.layout);
        pad.announced = true;
        for (k, index, value) in deferred {
            dispatch(pad.id, k, index, value, &pad.layout, &mut pad.sticks, &mut pad.held);
        }
    } else if !pad.announced && !deferred.is_empty() {
        // Events from a device that never sent the init burst joydev queues at
        // open. They are dropped because the engine does not know the device,
        // and said once so it is not silent.
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                target: "input::gamepad",
                "/dev/input/js{} sent events without an init burst; \
                 its shape is unknown so nothing is being forwarded",
                pad.node
            );
        }
    }
    true
}

fn dispatch(id: i32, kind: u8, index: u8, value: i16, layout: &Layout, sticks: &mut AxisState, held: &mut u32) {
    match kind {
        JS_EVENT_BUTTON => {
            if let Some(code) = layout.button(index) {
                let down = value != 0;
                track_button(held, index, down);
                input::deliver_gamepad_button(id, code, if down { ACTION_DOWN } else { ACTION_UP });
            }
        }
        JS_EVENT_AXIS => send_axis(id, index, value, layout, sticks),
        _ => {}
    }
}

/// Record what the engine has just been told about one button. It follows the
/// event actually sent, so a button the layout cannot name is never released
/// later either. Indices past 31 are not tracked; no pad here has that many.
fn track_button(held: &mut u32, index: u8, down: bool) {
    let Some(bit) = 1u32.checked_shl(index.into()) else {
        return;
    };
    if down {
        *held |= bit;
    } else {
        *held &= !bit;
    }
}

/// The button event an init-burst record calls for, if it disagrees with what
/// the engine has been told.
///
/// A button held when the device opens is really held. The burst can also come
/// back later: when a stalled pump lets joydev's 64-record queue fill, it drops
/// the records and resends the state as init records, and a release among the
/// dropped ones exists nowhere else. The same is true of a stick or hat, which
/// sends nothing more once at rest, so `drain` follows those. Triggers are left
/// out: at rest they read as full scale on some pads.
fn replay_init(held: u32, index: u8, value: i16) -> Option<(u8, u8, i16)> {
    let told_down = 1u32.checked_shl(index.into()).is_some_and(|bit| held & bit != 0);
    ((value != 0) != told_down).then_some((JS_EVENT_BUTTON, index, value))
}

/// One tick's worth of gamepad, called from [`super::looper::pump`]. With no pad
/// attached it only lists `/dev/input` every [`RESCAN`].
///
/// It does not feed the engine's idle throttle: whether a gamepad counts as
/// input there is unmeasured, so that is left to `input::idle_keepalive`.
pub fn poll() {
    if !enabled() {
        if WITHDRAW.swap(false, Ordering::Relaxed) {
            let mut pads = PADS.lock().unwrap_or_else(|e| e.into_inner());
            let n = withdraw(&mut pads, input::deliver_gamepad_button, input::deliver_gamepad_disconnect);
            PAD_COUNT.store(pads.len(), std::sync::atomic::Ordering::Release);
            if n > 0 {
                tracing::info!(
                    target: "input::gamepad",
                    "switched off; {n} controller(s) disconnected from the engine"
                );
            }
        }
        return;
    }
    // The all-or-nothing gate. A build that exported some of the six but not the
    // registration natives must send nothing at all, not events for a device it
    // never described.
    if !input::gamepad_natives_ready() {
        return;
    }
    if probe() {
        poll_probe();
        return;
    }

    let now_ms = super::looper::clock_ms().saturating_add(1);
    let last_scan = LAST_SCAN_MS.load(std::sync::atomic::Ordering::Relaxed);
    let scan_due = last_scan == 0 || now_ms.saturating_sub(last_scan) >= RESCAN.as_millis() as u64;
    if !scan_due && PAD_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return;
    }

    let mut pads = PADS.lock().unwrap_or_else(|e| e.into_inner());

    let due = if scan_due {
        let prev = LAST_SCAN_MS.load(std::sync::atomic::Ordering::Relaxed);
        (prev == 0 || now_ms.saturating_sub(prev) >= RESCAN.as_millis() as u64)
            && LAST_SCAN_MS
                .compare_exchange(
                    prev,
                    now_ms,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
    } else {
        false
    };
    if due {
        for node in visible_nodes() {
            if pads.len() >= MAX_PADS as usize {
                break;
            }
            if pads.iter().any(|p| p.node == node) {
                continue;
            }
            if let Some(file) = open_pad(node) {
                let id = free_slot(&pads);
                if input::trace_gamepad() {
                    tracing::trace!(target: "input::gamepad", "opened /dev/input/js{node} as device {id}");
                }
                pads.push(Pad {
                    id,
                    node,
                    file,
                    announced: false,
                    layout: read_layout(node),
                    sticks: AxisState::default(),
                    held: 0,
                });
            }
        }
    }

    let mut gone: Vec<i32> = Vec::new();
    for pad in pads.iter_mut() {
        if !drain(pad) {
            gone.push(pad.id);
        }
    }
    for id in gone {
        let node = pads.iter().find(|p| p.id == id).map(|p| p.node);
        // As in `withdraw`: no disconnect for a pad the engine never heard of.
        let announced = pads.iter().any(|p| p.id == id && p.announced);
        // Whatever releases the kernel queued on the unplug and `drain` did not
        // get to read are lost with the device. See `release_held`.
        if let Some(pad) = pads.iter_mut().find(|p| p.id == id) {
            release_held(pad, &mut input::deliver_gamepad_button);
        }
        pads.retain(|p| p.id != id);
        if announced {
            input::deliver_gamepad_disconnect(id);
        }
        if input::trace_gamepad() {
            tracing::trace!(target: "input::gamepad", "/dev/input/js{} went away", node.unwrap_or(id));
        }
    }
    PAD_COUNT.store(pads.len(), std::sync::atomic::Ordering::Release);
}

/// The glyph sweep: announce one pad that does not exist, once, with a standard
/// layout, and send nothing after.
fn poll_probe() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let ty = type_for(Family::Unrecognised);
    tracing::info!(
        target: "input::gamepad",
        "CORDIAL_GAMEPAD_PROBE announcing a synthetic pad, \
         gamepadType={ty}. Only 1, PlayStation, is established -- compare the button \
         glyphs the engine draws against rbxasset textures/ui/Controls/\
         {{DefaultController,PlayStationController,XboxController}} and sweep \
         CORDIAL_GAMEPAD_TYPE to find which N is which."
    );
    announce(0, 0, 15, 8, &Layout::standard());
}

/// `padconnect` on the development control surface: announce a synthetic pad with
/// the standard layout under `id`, for `padaxis` and `padbutton` to be about.
pub fn synthetic_connect(id: i32, requested_type: Option<i32>) {
    if !input::gamepad_natives_ready() {
        tracing::warn!(target: "input::gamepad", "padconnect refused, the gamepad natives did not resolve");
        return;
    }
    let ty = requested_type.unwrap_or_else(|| type_for(Family::Unrecognised));
    tracing::info!(target: "input::gamepad", "padconnect {id}, gamepadType={ty} (development control surface)");
    announce_as(id, 0, 15, 8, &Layout::standard(), ty);
}

/// `padjs` on the development control surface: one joydev axis event, through the
/// same fold and calls as a real pad, on a pad connected with `padconnect`. A
/// virtual `uinput` pad would be seen by every program on the host.
pub fn synthetic_axis(id: i32, index: u8, value: i16) {
    static SYNTH: std::sync::Mutex<AxisState> =
        std::sync::Mutex::new(AxisState { left: (0.0, 0.0), right: (0.0, 0.0), hat: (0.0, 0.0) });
    let mut state = SYNTH.lock().unwrap_or_else(|e| e.into_inner());
    send_axis(id, index, value, &Layout::standard(), &mut state);
}

#[cfg(test)]
mod tests;
