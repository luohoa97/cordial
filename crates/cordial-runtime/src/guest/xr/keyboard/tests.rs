//! The keyboard's stubs over a runtime, a box and a GPU that are all made up
//! here: what reaches the runtime, what the engine reads back, and what is typed.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Mutex;

use cordial_guest::Runtime;

use super::super::handler;
use super::*;

const SESSION: u64 = 0x5e55;
const INSTANCE: u64 = 0x1457;
const LOCAL: u64 = 0x10ca;
const VIEW: u64 = 0x71e3;
const LEFT: usize = 0;
const RIGHT: usize = 1;

static PATHS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FIELD: Mutex<Option<Field>> = Mutex::new(None);
static SENT: Mutex<Vec<SoftKey>> = Mutex::new(Vec::new());
/// The triggers and aim poses of the two controllers.
static TRIGGERS: Mutex<[f32; 2]> = Mutex::new([0.0; 2]);
static AIMS: Mutex<[Pose; 2]> = Mutex::new([IDENTITY; 2]);
static SWAPCHAINS: AtomicU32 = AtomicU32::new(0);
static RELEASES: AtomicU32 = AtomicU32::new(0);
static UPLOADS: AtomicU32 = AtomicU32::new(0);
static WAIT_TIMES_OUT: AtomicBool = AtomicBool::new(false);
static END_FRAME_REFUSES_QUADS: AtomicBool = AtomicBool::new(false);
static SUGGEST_REFUSES_PROFILE: AtomicI32 = AtomicI32::new(0);

/// What the runtime was handed by the last call of each kind.
#[derive(Default)]
struct Got {
    suggest: Vec<(u64, u64)>,
    suggest_calls: u32,
    attached: Vec<u64>,
    active: Vec<u64>,
    /// The XrFrameEndInfo's address and the type of each of its layers.
    frame: (u64, Vec<u32>),
    frame_calls: u32,
    quad: Option<(u64, u64, Pose, [i32; 4])>,
}

static GOT: Mutex<Option<Got>> = Mutex::new(None);

fn got<R>(f: impl FnOnce(&mut Got) -> R) -> R {
    f(GOT.lock().unwrap().get_or_insert_with(Got::default))
}

fn intern(s: &str) -> u64 {
    let mut p = PATHS.lock().unwrap();
    let i = p.iter().position(|x| x == s).unwrap_or_else(|| {
        p.push(s.to_owned());
        p.len() - 1
    });
    i as u64 + 100
}

// ------------------------------------------------ the runtime, as Cordial calls it

unsafe extern "C" fn string_to_path(_: u64, s: *const c_char, out: *mut u64) -> i32 {
    // SAFETY: a NUL-terminated name and an out-pointer.
    unsafe { *out = intern(CStr::from_ptr(s).to_str().unwrap()) };
    0
}
unsafe extern "C" fn path_to_string(_: u64, p: u64, cap: u32, n: *mut u32, buf: *mut c_char) -> i32 {
    let s = PATHS.lock().unwrap()[p as usize - 100].clone();
    assert!(s.len() < cap as usize);
    // SAFETY: room for `cap` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), buf.cast::<u8>(), s.len());
        *buf.add(s.len()) = 0;
        *n = s.len() as u32 + 1;
    }
    0
}
unsafe extern "C" fn create_action_set(_: u64, info: *const ActionSetCreateInfo, out: *mut u64) -> i32 {
    // SAFETY: the keyboard's create info and out-pointer.
    unsafe {
        assert_eq!((*info).priority, 3, "the engine's own priority");
        *out = 0x5e7;
    }
    0
}
unsafe extern "C" fn create_action(_: u64, info: *const ActionCreateInfo, out: *mut u64) -> i32 {
    // SAFETY: as above.
    unsafe { *out = if (*info).action_type == ACTION_POSE { 0xa1 } else { 0xa2 } };
    0
}
unsafe extern "C" fn create_action_space(_: u64, info: *const ActionSpaceCreateInfo, out: *mut u64) -> i32 {
    // SAFETY: as above.
    unsafe { *out = 0x9000 + (*info).subaction };
    0
}
unsafe extern "C" fn create_reference_space(_: u64, info: *const ReferenceSpaceCreateInfo, out: *mut u64) -> i32 {
    // SAFETY: as above.
    unsafe { *out = if (*info).space_type == SPACE_LOCAL { LOCAL } else { VIEW } };
    0
}
unsafe extern "C" fn float_state(_: u64, get: *const ActionStateGetInfo, out: *mut ActionStateFloat) -> i32 {
    // SAFETY: the keyboard's structures.
    unsafe {
        assert_eq!((*get).action, 0xa2);
        let hand = usize::from((*get).subaction == intern("/user/hand/right"));
        ((*out).current, (*out).active) = (TRIGGERS.lock().unwrap()[hand], 1);
    }
    0
}
unsafe extern "C" fn locate_space(space: u64, base: u64, _: i64, out: *mut SpaceLocation) -> i32 {
    assert_eq!(base, LOCAL);
    let pose = if space == VIEW {
        [0.0, 0.0, 0.0, 1.0, 0.0, 1.6, 0.0]
    } else {
        AIMS.lock().unwrap()[usize::from(space == 0x9000 + intern("/user/hand/right"))]
    };
    // SAFETY: the keyboard's XrSpaceLocation.
    unsafe { ((*out).flags, (*out).pose) = (0xf, pose) };
    0
}
unsafe extern "C" fn create_swapchain(_: u64, info: *const SwapchainCreateInfo, out: *mut u64) -> i32 {
    // SAFETY: the keyboard's create info and out-pointer.
    unsafe {
        assert_eq!(((*info).format, (*info).usage, (*info).width, (*info).height), (50, 0x11, 1100, 540));
        *out = 0x5c00 + u64::from(SWAPCHAINS.fetch_add(1, Ordering::Relaxed));
    }
    0
}
unsafe extern "C" fn swapchain_images(_: u64, cap: u32, n: *mut u32, out: *mut SwapchainImage) -> i32 {
    assert!(cap >= 3);
    // SAFETY: room for `cap`.
    unsafe {
        for i in 0..3 {
            (*out.add(i)).image = 0x111 + i as u64;
        }
        *n = 3;
    }
    0
}
unsafe extern "C" fn acquire(_: u64, _: *const Bare, out: *mut u32) -> i32 {
    // SAFETY: an out-pointer.
    unsafe { *out = RELEASES.load(Ordering::Relaxed) % 3 };
    0
}
unsafe extern "C" fn wait(_: u64, info: *const WaitInfo) -> i32 {
    // SAFETY: the keyboard's wait info.
    assert_eq!(unsafe { (*info).timeout }, 0, "never blocks the XR loop");
    i32::from(WAIT_TIMES_OUT.load(Ordering::Relaxed))
}
unsafe extern "C" fn release(_: u64, _: *const Bare) -> i32 {
    RELEASES.fetch_add(1, Ordering::Relaxed);
    0
}

// ------------------------------------------------- the runtime, as the engine calls it

unsafe extern "C" fn suggest(_: u64, info: *const u64) -> i32 {
    // SAFETY: an XrInteractionProfileSuggestedBinding: profile, count, array.
    unsafe {
        let (profile, n, array) = (*info.add(2), *info.add(3) as u32, *info.add(4) as *const (u64, u64));
        let bindings = std::slice::from_raw_parts(array, n as usize).to_vec();
        let refuses = SUGGEST_REFUSES_PROFILE.load(Ordering::Relaxed) as u64 == profile;
        got(|g| (g.suggest, g.suggest_calls) = (bindings.clone(), g.suggest_calls + 1));
        if refuses && bindings.iter().any(|b| b.0 == 0xa1) {
            return -22; // XR_ERROR_PATH_UNSUPPORTED
        }
    }
    0
}
unsafe extern "C" fn attach(_: u64, info: *const u64) -> i32 {
    // SAFETY: an XrSessionActionSetsAttachInfo: count, array.
    unsafe {
        let sets = std::slice::from_raw_parts(*info.add(3) as *const u64, *info.add(2) as u32 as usize);
        got(|g| g.attached = sets.to_vec());
    }
    0
}
unsafe extern "C" fn sync(_: u64, info: *const u64) -> i32 {
    // SAFETY: an XrActionsSyncInfo: count, array of (set, subaction).
    unsafe {
        let sets = std::slice::from_raw_parts(*info.add(3) as *const (u64, u64), *info.add(2) as u32 as usize);
        got(|g| g.active = sets.iter().map(|s| s.0).collect());
    }
    0
}
/// The engine's trigger actions read the same physical triggers.
unsafe extern "C" fn engine_float(_: u64, get: *const ActionStateGetInfo, out: *mut ActionStateFloat) -> i32 {
    // SAFETY: the guest's structures.
    unsafe {
        let hand = usize::from((*get).subaction == intern("/user/hand/right"));
        let v = TRIGGERS.lock().unwrap()[hand];
        ((*out).current, (*out).changed, (*out).active) = (v, 1, 1);
    }
    0
}
unsafe extern "C" fn engine_bool(_: u64, get: *const ActionStateGetInfo, out: *mut ActionStateFloat) -> i32 {
    // SAFETY: the guest's structures; XrActionStateBoolean has these two where
    // the float state does.
    unsafe {
        let hand = usize::from((*get).subaction == intern("/user/hand/right"));
        let v = u32::from(TRIGGERS.lock().unwrap()[hand] > 0.5);
        std::ptr::write(std::ptr::addr_of_mut!((*out).current).cast::<u32>(), v);
        (*out).changed = 1;
    }
    0
}
unsafe extern "C" fn end(_: u64, info: *const u64) -> i32 {
    // SAFETY: an XrFrameEndInfo and its layers.
    unsafe {
        let n = (*info.add(3) >> 32) as usize;
        let layers = std::slice::from_raw_parts(*info.add(4) as *const *const u32, n);
        let types: Vec<u32> = layers.iter().map(|&l| *l).collect();
        let quad = layers.iter().find(|&&l| *l == TYPE_COMPOSITION_LAYER_QUAD).map(|&l| {
            let q = &*l.cast::<Quad>();
            (q.space, q.image.swapchain, q.pose, q.image.rect)
        });
        let refuse = quad.is_some() && END_FRAME_REFUSES_QUADS.load(Ordering::Relaxed);
        got(|g| (g.frame, g.quad, g.frame_calls) = ((info as u64, types), quad, g.frame_calls + 1));
        if refuse {
            -23 // XR_ERROR_LAYER_INVALID
        } else {
            0
        }
    }
}
/// Every handle given to `xrDestroySwapchain`, Cordial's and the engine's.
static DESTROYED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
unsafe extern "C" fn destroy_swapchain(s: u64) -> i32 {
    DESTROYED.lock().unwrap().push(s);
    0
}
unsafe extern "C" fn destroy(_: u64) -> i32 {
    0
}

// ------------------------------------------------------------------ the engine

struct Engine {
    rt: std::sync::Arc<Runtime>,
    stubs: std::collections::HashMap<&'static str, u64>,
    /// The XrFrameEndInfo the engine submits every frame, and what it points at.
    projection: Box<[u64; 8]>,
    layers: Box<[u64; 1]>,
    info: Box<[u64; 5]>,
}

const TRIGGER_ACTION: u64 = 0xe1;
const CLICK_ACTION: u64 = 0xe2;
const GRIP_ACTION: u64 = 0xe3;

impl Engine {
    fn new() -> Engine {
        let rt = Runtime::new(cordial_guest::Options::default());
        let stubs = [
            ("xrSuggestInteractionProfileBindings", suggest as *const c_void),
            ("xrAttachSessionActionSets", attach as *const c_void),
            ("xrSyncActions", sync as *const c_void),
            ("xrGetActionStateFloat", engine_float as *const c_void),
            ("xrGetActionStateBoolean", engine_bool as *const c_void),
            ("xrEndFrame", end as *const c_void),
            ("xrDestroySwapchain", destroy_swapchain as *const c_void),
            ("xrDestroySession", destroy as *const c_void),
            ("xrDestroyInstance", destroy as *const c_void),
        ]
        .into_iter()
        .map(|(n, f)| (n, rt.register(n, handler(&rt, n, f as usize))))
        .collect();
        let mut projection = Box::new([0u64; 8]);
        projection[0] = 35; // XR_TYPE_COMPOSITION_LAYER_PROJECTION
        let layers = Box::new([projection.as_ptr() as u64]);
        let info = Box::new([12, 0, 7, 1 | (1 << 32), layers.as_ptr() as u64]);
        Engine { rt, stubs, projection, layers, info }
    }

    fn call(&self, name: &str, x: &[u64]) -> i32 {
        cordial_guest::guest_call(&self.rt, self.stubs[name], x, &[]).unwrap().x0 as i32
    }

    /// Its own suggestion for `profile`: the triggers, one as a float and one as
    /// a button, and a grip.
    fn suggest(&self, profile: &str) -> (i32, Vec<(u64, u64)>) {
        let b = |a: u64, p: &str| (a, intern(p));
        let mine = vec![
            b(TRIGGER_ACTION, "/user/hand/left/input/trigger/value"),
            b(TRIGGER_ACTION, "/user/hand/right/input/trigger/value"),
            b(CLICK_ACTION, "/user/hand/right/input/trigger/value"),
            b(GRIP_ACTION, "/user/hand/right/input/squeeze/value"),
        ];
        let info = [51u64, 0, intern(profile), mine.len() as u64, mine.as_ptr() as u64];
        let before = (info, mine.clone());
        let r = self.call("xrSuggestInteractionProfileBindings", &[INSTANCE, info.as_ptr() as u64]);
        assert_eq!((info, mine.clone()), before, "the engine's structure was written");
        (r, mine)
    }

    fn attach(&self, session: u64) {
        let sets = [0xe5e7u64];
        let info = [60u64, 0, 1, sets.as_ptr() as u64];
        assert_eq!(self.call("xrAttachSessionActionSets", &[session, info.as_ptr() as u64]), 0);
        assert_eq!(sets, [0xe5e7]);
    }

    /// One frame of input with the triggers at `values`: what the engine reads of
    /// each through its float action.
    fn input(&self, session: u64, values: [f32; 2]) -> [f32; 2] {
        *TRIGGERS.lock().unwrap() = values;
        let sets = [(0xe5e7u64, 0u64)];
        let info = [61u64, 0, 1, sets.as_ptr() as u64];
        assert_eq!(self.call("xrSyncActions", &[session, info.as_ptr() as u64]), 0);
        assert_eq!(info[2], 1, "the engine's structure was written");
        [self.read(session, TRIGGER_ACTION, "/user/hand/left"), self.read(session, TRIGGER_ACTION, "/user/hand/right")]
    }

    fn read(&self, session: u64, action: u64, hand: &str) -> f32 {
        let sub = if hand.is_empty() { 0 } else { intern(hand) };
        let get = [58u64, 0, action, sub];
        let mut state = [0u64; 5];
        let name = if action == CLICK_ACTION { "xrGetActionStateBoolean" } else { "xrGetActionStateFloat" };
        assert_eq!(self.call(name, &[session, get.as_ptr() as u64, state.as_mut_ptr() as u64]), 0);
        let (value, changed) = (state[2] as u32, (state[2] >> 32) as u32);
        if value == 0 && TRIGGERS.lock().unwrap().iter().any(|&t| t > 0.5) {
            assert!(changed <= 1);
        }
        if action == CLICK_ACTION {
            value as f32
        } else {
            f32::from_bits(value)
        }
    }

    /// One frame: the runtime's view of it.
    fn frame(&self, session: u64) -> (bool, Vec<u32>) {
        let before = (*self.info, *self.layers, *self.projection);
        assert_eq!(self.call("xrEndFrame", &[session, self.info.as_ptr() as u64]), 0);
        assert_eq!((*self.info, *self.layers, *self.projection), before, "the engine's frame was written");
        got(|g| (g.frame.0 == self.info.as_ptr() as u64, g.frame.1.clone()))
    }
}

/// An aim from a hand at waist height to the middle of `key` on the panel that a
/// head at the origin, 1.6 m up and looking along -z, is given.
fn aim_at(symbols: bool, key: keys::Key) -> Pose {
    let cells = keys::cells(symbols);
    let c = cells.iter().find(|c| c.key == key).unwrap();
    let uv = [(c.x + c.w / 2) as f32 / keys::WIDTH as f32, (c.y + 45) as f32 / keys::HEIGHT as f32];
    let panel = keys::place([0.0, 0.0, 0.0, 1.0, 0.0, 1.6, 0.0]);
    let local = [(uv[0] - 0.5) * keys::SIZE[0], (0.5 - uv[1]) * keys::SIZE[1], 0.0];
    let w = keys::rotate([panel[0], panel[1], panel[2], panel[3]], local);
    let d = [panel[4] + w[0], panel[5] + w[1] - 1.2, panel[6] + w[2]];
    let yaw = (-d[0]).atan2(-d[2]) / 2.0;
    let pitch = (d[1] / (d[0] * d[0] + d[2] * d[2]).sqrt()).atan() / 2.0;
    // q_yaw * q_pitch.
    let (sy, cy, sp, cp) = (yaw.sin(), yaw.cos(), pitch.sin(), pitch.cos());
    [cy * sp, sy * cp, -sy * sp, cy * cp, 0.0, 1.2, 0.0]
}

/// Waist height and turned round: a level aim from there hits the panel's lower
/// half.
const AWAY: Pose = [0.0, 1.0, 0.0, 0.0, 0.0, 1.2, 0.0];

#[test]
fn the_keyboard_from_bindings_to_typing_to_a_new_session() {
    let fake = Api {
        xr: Host {
            string_to_path,
            path_to_string,
            create_action_set,
            create_action,
            create_action_space,
            create_reference_space,
            float_state,
            locate_space,
            create_swapchain,
            destroy_swapchain,
            swapchain_images,
            acquire,
            wait,
            release,
        },
        field: || *FIELD.lock().unwrap(),
        text: || ("hi".into(), 2),
        send: |k| SENT.lock().unwrap().push(k),
        formats: |_| Some(vec![43, 50, 126]),
        upload: |_, _, _, pixels| {
            assert_eq!(pixels.len(), 1100 * 540 * 4);
            UPLOADS.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        },
    };
    assert!(API.set(Some(fake)).is_ok(), "nothing else may have loaded the host's");
    XR.lock().unwrap().binding = Some((1, 2, 3, 0, 0));
    let e = Engine::new();
    with(|k| *k = Keyboard::default());
    note_priority(&mut [INSTANCE, {
        let mut info = vec![0u64; 27];
        info[off("XrActionSetCreateInfo", "priority") / 8] = 3;
        Box::leak(info.into_boxed_slice()).as_ptr() as u64
    }]);

    // Bindings: the engine's stay, Cordial's four are added to the same call.
    let (r, mine) = e.suggest("/interaction_profiles/oculus/touch_controller");
    assert_eq!(r, 0);
    let p = intern;
    let ours = vec![
        (0xa1, p("/user/hand/left/input/aim/pose")),
        (0xa2, p("/user/hand/left/input/trigger/value")),
        (0xa1, p("/user/hand/right/input/aim/pose")),
        (0xa2, p("/user/hand/right/input/trigger/value")),
    ];
    got(|g| assert_eq!((g.suggest_calls, &g.suggest), (1, &[mine.clone(), ours].concat())));

    // A profile the runtime will not take with them is taken without.
    let bad = "/interaction_profiles/khr/simple_controller";
    SUGGEST_REFUSES_PROFILE.store(p(bad) as i32, Ordering::Relaxed);
    let (r, mine) = e.suggest(bad);
    assert_eq!(r, 0);
    got(|g| assert_eq!((g.suggest_calls, &g.suggest), (3, &mine), "merged, refused, then the engine's own"));

    e.attach(SESSION);
    got(|g| assert_eq!(g.attached, [0xe5e7, 0x5e7]));

    // No box focused: nothing is added to anything.
    for v in [0.0, 1.0, 0.0] {
        assert_eq!(e.input(SESSION, [v, v]), [v, v]);
        got(|g| assert_eq!(g.active, [0xe5e7]));
        assert_eq!(e.frame(SESSION), (true, vec![35]), "the engine's own frame, the same pointer");
    }

    // A box takes focus while the trigger that chose it is still held.
    *AIMS.lock().unwrap() = [AWAY, aim_at(false, keys::Key::Char('q'))];
    *FIELD.lock().unwrap() = Some(Field { generation: 1, password: false, multiline: false });
    assert_eq!(e.input(SESSION, [0.0, 1.0]), [0.0, 1.0], "the engine still has the pull it began");
    got(|g| assert_eq!(g.active, [0xe5e7, 0x5e7]));
    assert_eq!(e.frame(SESSION), (false, vec![35, 36]), "a quad on top of the engine's layer");
    got(|g| {
        let (space, swapchain, pose, rect) = g.quad.unwrap();
        assert_eq!((space, swapchain, rect), (LOCAL, 0x5c00, [0, 0, 1100, 540]));
        assert_eq!(pose, keys::place([0.0, 0.0, 0.0, 1.0, 0.0, 1.6, 0.0]));
    });
    assert!(SENT.lock().unwrap().is_empty());
    assert_eq!(e.input(SESSION, [0.0, 0.0]), [0.0, 0.0]);

    // Press q. The engine sees none of the pull, on either of its actions, and
    // none of the release.
    assert_eq!(e.input(SESSION, [0.0, 1.0]), [0.0, 0.0]);
    assert_eq!(e.read(SESSION, CLICK_ACTION, "/user/hand/right"), 0.0);
    assert_eq!(e.read(SESSION, CLICK_ACTION, ""), 0.0);
    assert_eq!(e.read(SESSION, GRIP_ACTION, "/user/hand/right"), 1.0, "a grip is not a click");
    assert_eq!(e.input(SESSION, [0.0, 0.3]), [0.0, 0.0]);
    assert_eq!(e.input(SESSION, [0.0, 0.0]), [0.0, 0.0]);
    assert_eq!(*SENT.lock().unwrap(), [SoftKey::Char('q')]);

    // The hand off the keyboard works the game as before, keyboard open.
    assert_eq!(e.input(SESSION, [1.0, 0.0]), [1.0, 0.0]);
    assert_eq!(e.input(SESSION, [0.0, 0.0]), [0.0, 0.0]);

    // A picture is uploaded when it changes, and only then.
    e.frame(SESSION);
    let uploads = UPLOADS.load(Ordering::Relaxed);
    e.frame(SESSION);
    e.frame(SESSION);
    assert_eq!(UPLOADS.load(Ordering::Relaxed), uploads);
    // An image that is not ready is come back to, the old picture staying up.
    WAIT_TIMES_OUT.store(true, Ordering::Relaxed);
    AIMS.lock().unwrap()[RIGHT] = aim_at(false, keys::Key::Close);
    e.input(SESSION, [0.0, 0.0]);
    assert_eq!(e.frame(SESSION).1, [35, 36]);
    assert_eq!(UPLOADS.load(Ordering::Relaxed), uploads);
    WAIT_TIMES_OUT.store(false, Ordering::Relaxed);
    e.frame(SESSION);
    assert_eq!(UPLOADS.load(Ordering::Relaxed), uploads + 1);
    // Focus on a password box that no sync has seen yet is dots already.
    *FIELD.lock().unwrap() = Some(Field { generation: 2, password: true, multiline: false });
    e.frame(SESSION);
    let shown = with(|k| k.swapchain.as_ref().and_then(|s| s.drawn.as_ref()).map(|p| p.preview.clone()));
    assert_eq!(shown.as_deref(), Some("\u{2022}\u{2022}|"));
    *FIELD.lock().unwrap() = Some(Field { generation: 1, password: false, multiline: false });

    // Close, with the trigger held: the keyboard goes at once, the pull stays the
    // keyboard's until it is let go, then nothing is added again.
    assert_eq!(e.input(SESSION, [0.0, 1.0]), [0.0, 0.0]);
    assert_eq!(e.frame(SESSION), (true, vec![35]));
    AIMS.lock().unwrap()[RIGHT] = AWAY;
    assert_eq!(e.input(SESSION, [0.0, 0.8]), [0.0, 0.0]);
    assert_eq!(e.input(SESSION, [0.0, 0.0]), [0.0, 0.0]);
    // That sync still carried Cordial's set, which is how it saw the release.
    got(|g| assert_eq!(g.active, [0xe5e7, 0x5e7]));
    e.input(SESSION, [0.0, 0.0]);
    got(|g| assert_eq!(g.active, [0xe5e7]));
    assert_eq!(e.input(SESSION, [0.0, 1.0]), [0.0, 1.0], "no stuck button");
    assert_eq!(e.input(SESSION, [0.0, 0.0]), [0.0, 0.0]);

    // The session goes and another comes, as on joining a game.
    assert_eq!(e.call("xrDestroySession", &[SESSION]), 0);
    let next = SESSION + 1;
    e.attach(next);
    *FIELD.lock().unwrap() = Some(Field { generation: 3, password: true, multiline: true });
    AIMS.lock().unwrap()[LEFT] = aim_at(false, keys::Key::Enter);
    e.input(next, [0.0, 0.0]);
    assert_eq!(e.frame(next).1, [35, 36]);
    got(|g| assert_eq!(g.quad.unwrap().1, 0x5c01, "a swapchain of the new session's"));
    assert_eq!(e.input(next, [1.0, 0.0]), [0.0, 0.0]);
    assert_eq!(SENT.lock().unwrap().last(), Some(&SoftKey::Enter));
    e.input(next, [0.0, 0.0]);
    assert_eq!(e.frame(SESSION), (true, vec![35]), "the old session is nobody's");

    // A runtime that refuses the quad gets the engine's frame, and no more
    // quads.
    END_FRAME_REFUSES_QUADS.store(true, Ordering::Relaxed);
    let calls = got(|g| g.frame_calls);
    assert_eq!(e.frame(next), (true, vec![35]));
    got(|g| assert_eq!(g.frame_calls, calls + 2, "refused, then the engine's own"));
    assert_eq!(e.frame(next), (true, vec![35]));
    assert_eq!(e.input(next, [1.0, 1.0]), [1.0, 1.0], "and the triggers are the game's again");
    got(|g| assert_eq!(g.active, [0xe5e7]));

    // Only for that session: a lost one fails the frame the same way.
    END_FRAME_REFUSES_QUADS.store(false, Ordering::Relaxed);
    let third = SESSION + 2;
    e.attach(third);
    e.input(third, [0.0, 0.0]);
    assert_eq!(e.frame(third).1, [35, 36]);

    // The engine destroys its own swapchain, then its device, then the instance
    // and never the session: Cordial's has to have gone with the first.
    let ours = with(|k| k.swapchain.as_ref().unwrap().handle);
    DESTROYED.lock().unwrap().clear();
    assert_eq!(e.call("xrDestroySwapchain", &[0xe9]), 0);
    assert_eq!(*DESTROYED.lock().unwrap(), [ours, 0xe9]);
    with(|k| assert!(k.swapchain.is_none() && k.staging.is_none()));
    // A keyboard still up afterwards gets another.
    assert_eq!(e.frame(third).1, [35, 36]);

    // A new instance tries again from nothing.
    assert_eq!(e.call("xrDestroyInstance", &[INSTANCE]), 0);
    with(|k| assert!(!k.dead && k.set == 0 && !k.bound && k.session == 0));
}

#[test]
fn the_structures_are_the_headers_sizes() {
    use std::mem::offset_of;
    for (ty, size) in [
        (TYPE_ACTION_SET_CREATE_INFO, size_of::<ActionSetCreateInfo>()),
        (TYPE_ACTION_CREATE_INFO, size_of::<ActionCreateInfo>()),
        (TYPE_ACTION_SPACE_CREATE_INFO, size_of::<ActionSpaceCreateInfo>()),
        (TYPE_REFERENCE_SPACE_CREATE_INFO, size_of::<ReferenceSpaceCreateInfo>()),
        (TYPE_ACTION_STATE_GET_INFO, size_of::<ActionStateGetInfo>()),
        (TYPE_ACTION_STATE_FLOAT, size_of::<ActionStateFloat>()),
        (TYPE_SPACE_LOCATION, size_of::<SpaceLocation>()),
        (TYPE_SWAPCHAIN_CREATE_INFO, size_of::<SwapchainCreateInfo>()),
        (TYPE_SWAPCHAIN_IMAGE_VULKAN, size_of::<SwapchainImage>()),
        (TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO, size_of::<Bare>()),
        (TYPE_SWAPCHAIN_IMAGE_WAIT_INFO, size_of::<WaitInfo>()),
        (TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO, size_of::<Bare>()),
        (TYPE_COMPOSITION_LAYER_QUAD, size_of::<Quad>()),
    ] {
        assert_eq!(super::super::type_size(ty).map(|t| t.1), Some(size), "type {ty}");
    }
    for (strukt, member, at) in [
        ("XrActionSetCreateInfo", "priority", offset_of!(ActionSetCreateInfo, priority)),
        ("XrActionCreateInfo", "actionType", offset_of!(ActionCreateInfo, action_type)),
        ("XrActionCreateInfo", "subactionPaths", offset_of!(ActionCreateInfo, subactions)),
        ("XrActionStateGetInfo", "action", offset_of!(ActionStateGetInfo, action)),
        ("XrActionStateGetInfo", "subactionPath", offset_of!(ActionStateGetInfo, subaction)),
        ("XrActionStateFloat", "currentState", offset_of!(ActionStateFloat, current)),
        ("XrActionStateFloat", "changedSinceLastSync", offset_of!(ActionStateFloat, changed)),
        // `state_read` writes a boolean state through the float one's offsets.
        ("XrActionStateBoolean", "currentState", offset_of!(ActionStateFloat, current)),
        ("XrActionStateBoolean", "changedSinceLastSync", offset_of!(ActionStateFloat, changed)),
        ("XrSpaceLocation", "pose", offset_of!(SpaceLocation, pose)),
        ("XrSwapchainCreateInfo", "mipCount", offset_of!(SwapchainCreateInfo, mips)),
        ("XrCompositionLayerQuad", "space", offset_of!(Quad, space)),
        ("XrCompositionLayerQuad", "subImage", offset_of!(Quad, image)),
        ("XrCompositionLayerQuad", "pose", offset_of!(Quad, pose)),
        ("XrCompositionLayerQuad", "size", offset_of!(Quad, size)),
    ] {
        assert_eq!(off(strukt, member), at, "{strukt}.{member}");
    }
    // `end_frame` writes the whole of the frame's copy as five words.
    assert_eq!(off("XrFrameEndInfo", "layers"), 32);
    assert_eq!(off("XrSessionActionSetsAttachInfo", "actionSets"), 24);
    assert_eq!(off("XrActionsSyncInfo", "activeActionSets"), 24);
    assert_eq!(off("XrInteractionProfileSuggestedBinding", "suggestedBindings"), 32);
}
