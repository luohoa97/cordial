//! Which outputs the engine's canvas is on. Asked of the canvas and not of GTK's
//! toplevel under it: sway stops telling a surface the canvas covers (ADR-044).

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Mutex;

use super::libs::WlClient;

/// `wl_surface`'s events. The last two are version 6's and the canvas is version 1;
/// the slots exist for the reason on `protocol::PointerListener`.
#[repr(C)]
struct SurfaceListener {
    enter: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    leave: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    preferred_buffer_scale: unsafe extern "C" fn(*mut c_void, *mut c_void, i32),
    preferred_buffer_transform: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

static LISTENER: SurfaceListener = SurfaceListener {
    enter,
    leave,
    preferred_buffer_scale: unused_scale,
    preferred_buffer_transform: unused_transform,
};

/// `wl_output` proxies, as addresses. `None` until the first `enter`.
static ENTERED: Mutex<Option<Vec<usize>>> = Mutex::new(None);

thread_local! {
    static CHANGED: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Listen on the canvas. Once, before anything dispatches its events.
pub(super) fn listen(wl: &WlClient, surface: *mut c_void) {
    // SAFETY: `surface` is a live `wl_surface` with no listener yet, and `LISTENER`
    // has a slot for each of its events and lives for the process.
    unsafe { (wl.add_listener)(surface, &LISTENER as *const SurfaceListener as *const c_void, std::ptr::null_mut()) };
}

/// Call `f` when the canvas reaches or leaves an output. From the pump's thread,
/// which is the one that dispatches the event.
pub fn on_canvas_outputs_changed(f: impl Fn() + 'static) {
    CHANGED.with(|c| *c.borrow_mut() = Some(Rc::new(f)));
}

/// The `wl_output`s the canvas is on, or `None` if the compositor has never said.
pub fn canvas_outputs() -> Option<Vec<usize>> {
    ENTERED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn update(change: impl FnOnce(&mut Vec<usize>)) {
    change(ENTERED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Vec::new));
    // Outside the lock, which the callback takes.
    if let Some(f) = CHANGED.with(|c| c.borrow().clone()) {
        f();
    }
}

unsafe extern "C" fn enter(_: *mut c_void, _: *mut c_void, output: *mut c_void) {
    update(|on| on.push(output as usize));
}

unsafe extern "C" fn leave(_: *mut c_void, _: *mut c_void, output: *mut c_void) {
    update(|on| on.retain(|o| *o != output as usize));
}

unsafe extern "C" fn unused_scale(_: *mut c_void, _: *mut c_void, _: i32) {}

unsafe extern "C" fn unused_transform(_: *mut c_void, _: *mut c_void, _: u32) {}
