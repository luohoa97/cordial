//! Where the X11 window goes, how large it is and what the window manager is told.

use std::ffi::{c_char, c_int, c_long, c_ulong, CString};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use super::xlib::{XClassHint, XEventBuf, XSizeHints, XWMHints, Xlib, WM_RES_CLASS, WM_RES_NAME};
use super::{Display, Window, CURRENT_DISPLAY};
use crate::ffi_util::HostLibrary;

/// KeyPressMask | KeyReleaseMask | ButtonPressMask | ButtonReleaseMask |
/// PointerMotionMask | ExposureMask | StructureNotifyMask | FocusChangeMask,
/// from X.h. ExposureMask produces the `Expose` that becomes
/// `onSurfaceRedrawNeededNative`, and StructureNotifyMask (0x20000) the
/// `ConfigureNotify` on resize, without which every resize flashes black.
/// Module-level so a test can check it without a live X server.
pub(super) const INPUT_EVENT_MASK: c_long = 0x1 | 0x2 | 0x4 | 0x8 | 0x40 | 0x8000 | 0x20000 | 0x200000;

/// Where to put the window, in root coordinates. `CORDIAL_MONITOR=<n>` centres
/// it on the nth Xinerama monitor (0 is the first) and
/// `CORDIAL_WINDOW_POS=<x>,<y>` gives the top left, winning if both are set.
/// (0, 0) when neither is set or the query fails.
pub(super) struct Placement {
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    pub(super) fullscreen: bool,
    /// Which monitor was asked for, for `_NET_WM_FULLSCREEN_MONITORS`, since a
    /// window manager need not agree about where the window is.
    pub(super) monitor: Option<c_long>,
}

pub(super) fn placement(win_w: c_int, win_h: c_int) -> Placement {
    let fullscreen = std::env::var_os("CORDIAL_FULLSCREEN").is_some();
    let mut p = Placement { x: 0, y: 0, width: win_w, height: win_h, fullscreen, monitor: None };

    if let Ok(pos) = std::env::var("CORDIAL_WINDOW_POS") {
        let mut parts = pos.split(',').map(str::trim);
        if let (Some(Ok(x)), Some(Ok(y))) =
            (parts.next().map(str::parse::<c_int>), parts.next().map(str::parse::<c_int>))
        {
            p.x = x;
            p.y = y;
            return p;
        }
        tracing::warn!(target: "window", "CORDIAL_WINDOW_POS={pos:?} is not <x>,<y>; ignoring");
    }

    let Ok(want) = std::env::var("CORDIAL_MONITOR") else {
        return p;
    };
    let Ok(want) = want.trim().parse::<usize>() else {
        tracing::warn!(target: "window", "CORDIAL_MONITOR must be a number; ignoring");
        return p;
    };

    let list = match monitors() {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => return p,
        Err(e) => {
            tracing::warn!(target: "window", "CORDIAL_MONITOR ignored: {e}");
            return p;
        }
    };
    let want = if want < list.len() {
        want
    } else {
        tracing::warn!(
            target: "window",
            "CORDIAL_MONITOR={want} but only {} monitor(s); using the first", list.len()
        );
        0
    };
    let m = &list[want];
    p.monitor = Some(want as c_long);
    if p.fullscreen {
        // Cover the monitor exactly, which pins fullscreen to it.
        p.x = m.x_org as c_int;
        p.y = m.y_org as c_int;
        p.width = m.width as c_int;
        p.height = m.height as c_int;
    } else {
        // Clamped at the origin so an oversized window still starts
        // on-screen rather than off the top-left of its monitor.
        p.x = m.x_org as c_int + ((m.width as c_int - win_w) / 2).max(0);
        p.y = m.y_org as c_int + ((m.height as c_int - win_h) / 2).max(0);
    }
    p
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct XineramaScreenInfo {
    pub(super) screen_number: c_int,
    pub(super) x_org: i16,
    pub(super) y_org: i16,
    pub(super) width: i16,
    pub(super) height: i16,
}

/// Every monitor, on the display `open` holds. Empty when Xinerama is off.
pub(super) fn monitors() -> Result<Vec<XineramaScreenInfo>, String> {
    let d = CURRENT_DISPLAY.load(Ordering::Relaxed);
    if d == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: libXinerama and its one query, declared with its `Xinerama.h`
    // signature, on a display that is never closed. The array is read before
    // anything else can touch it, and Xlib's allocation is left to the process:
    // this runs once or twice, at startup.
    unsafe {
        let lib = HostLibrary::open(c"libXinerama.so.1")?;
        type Query = unsafe extern "C" fn(Display, *mut c_int) -> *mut XineramaScreenInfo;
        let query = lib.function::<Query>(c"XineramaQueryScreens")?;
        let mut n: c_int = 0;
        let screens = query(d as Display, &mut n);
        if screens.is_null() || n <= 0 {
            return Ok(Vec::new());
        }
        Ok(std::slice::from_raw_parts(screens, n as usize).to_vec())
    }
}

/// The desktop's scale from `Xft.dpi`, which is where X11 desktops publish it and
/// what Qt, Chromium and Firefox read: 96 is 100%. X11 has no scale per monitor.
///
/// Never below 1: a low value is a font preference or a monitor's true dpi, not
/// a request for a smaller interface.
pub(super) fn scale_from_xft_dpi(value: &str) -> Option<f32> {
    let dpi = value.trim().parse::<f32>().ok().filter(|d| d.is_finite() && *d > 0.0)?;
    Some((dpi / 96.0).clamp(1.0, 8.0))
}

/// The pixel size for a window asked for in logical units, kept within
/// `monitor` (pixels). The window has to grow with the density: alone, a higher
/// density lays Roblox out on a fraction of the window and everything is huge.
/// At scale 1 the size is the caller's, untouched.
pub(super) fn scaled_size(logical: (u32, u32), scale: f32, monitor: Option<(i32, i32)>) -> (c_int, c_int) {
    let logical = (logical.0 as i32, logical.1 as i32);
    if scale == 1.0 {
        return logical;
    }
    let to = |v: i32, by: f32| (v as f32 * by).round() as i32;
    let (w, h) = match monitor {
        Some((mw, mh)) => cordial_window_policy::fit_within(logical, (to(mw, 1.0 / scale), to(mh, 1.0 / scale))),
        None => logical,
    };
    (to(w, scale), to(h, scale))
}

/// Name, size hints, keyboard focus, the close protocol and `WM_CLASS`. Returns
/// the `WM_PROTOCOLS` and `WM_DELETE_WINDOW` atoms.
///
/// # Safety
/// `display` is open and `w` is a window on it.
pub(super) unsafe fn set_window_properties(
    xlib: &Xlib,
    display: Display,
    w: Window,
    title: &str,
    place: &Placement,
) -> (c_ulong, c_ulong) {
    let (ox, oy, width, height) = (place.x, place.y, place.width as u32, place.height as u32);
    // SAFETY: `display` and `w` as this function requires; every pointer
    // handed to Xlib is to a local that outlives the call, which copies it.
    unsafe {
        // XStoreName sets WM_NAME, which is XA_STRING — Latin-1, not UTF-8.
        // An em dash here renders as mojibake, so the title is kept ASCII
        // rather than encoded twice for a window caption.
        let ascii: String = title.chars().map(|c| if c.is_ascii() { c } else { '-' }).collect();
        let name = CString::new(ascii).unwrap_or_default();
        (xlib.store_name)(display, w, name.as_ptr());

        // Without WM hints a window manager may place this anywhere and refuse
        // it keyboard focus (mouse events still arrive, keys do not).
        // USPosition is honoured where PPosition is routinely overridden.
        let mut hints = XSizeHints {
            flags: 1 << 0, // USPosition
            x: ox,
            y: oy,
            width: width as c_int,
            height: height as c_int,
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 0,
            width_inc: 0,
            height_inc: 0,
            min_aspect_x: 0,
            min_aspect_y: 0,
            max_aspect_x: 0,
            max_aspect_y: 0,
            base_width: 0,
            base_height: 0,
            win_gravity: 0,
        };
        (xlib.set_wm_normal_hints)(display, w, &mut hints);

        // InputHint | StateHint, asking to be given the keyboard.
        let mut wm = XWMHints {
            flags: (1 << 0) | (1 << 1),
            input: 1,
            initial_state: 1, // NormalState
            icon_pixmap: 0,
            icon_window: 0,
            icon_x: 0,
            icon_y: 0,
            icon_mask: 0,
            window_group: 0,
        };
        (xlib.set_wm_hints)(display, w, &mut wm);

        // Without `WM_DELETE_WINDOW` a close button kills the connection and
        // Xlib exits with status 1, skipping the lifecycle teardown.
        let wm_protocols = (xlib.intern_atom)(display, c"WM_PROTOCOLS".as_ptr(), 0);
        let wm_delete_window = (xlib.intern_atom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0);
        if wm_protocols != 0 && wm_delete_window != 0 {
            let mut protocol = wm_delete_window;
            (xlib.set_wm_protocols)(display, w, &mut protocol, 1);
        }

        // WM_CLASS, for window rules, capture tools and the desktop entry
        // (ADR-009); a test holds it equal to the .desktop file.
        let res_name = CString::new(WM_RES_NAME).unwrap_or_default();
        let res_class = CString::new(WM_RES_CLASS).unwrap_or_default();
        let mut class =
            XClassHint { res_name: res_name.as_ptr() as *mut c_char, res_class: res_class.as_ptr() as *mut c_char };
        (xlib.set_class_hint)(display, w, &mut class);
        (wm_protocols, wm_delete_window)
    }
}

/// Map the window, then argue with the window manager about where it goes.
///
/// # Safety
/// `display` is open and `w` is a window on it.
pub(super) unsafe fn map_and_place(xlib: &Xlib, display: Display, w: Window, place: &Placement) {
    let (ox, oy) = (place.x, place.y);
    // SAFETY: `display` and `w` as this function requires.
    unsafe {
        (xlib.select_input)(display, w, INPUT_EVENT_MASK);
        (xlib.map_window)(display, w);
        // Let the window manager finish its own placement first: a move made
        // before it has acted is overridden.
        (xlib.sync)(display, 0);

        let root = (xlib.default_root_window)(display);
        const SUBSTRUCTURE_REDIRECT: c_long = 1 << 20;
        const SUBSTRUCTURE_NOTIFY: c_long = 1 << 19;
        let atom = |n: &str| -> c_ulong {
            let c = CString::new(n).unwrap_or_default();
            (xlib.intern_atom)(display, c.as_ptr(), 0)
        };

        let send = |message_type: c_ulong, data: [c_long; 5]| {
            let mut msg = XEventBuf::client_message(display, w, message_type, data);
            (xlib.send_event)(display, root, 0, SUBSTRUCTURE_REDIRECT | SUBSTRUCTURE_NOTIFY, msg.as_mut_ptr());
        };

        if place.fullscreen {
            set_compositor_bypass(xlib, display, w, true);
            // Name the monitor outright. `_NET_WM_STATE_FULLSCREEN` alone
            // fullscreens onto whichever monitor the window manager believes
            // the window occupies, which is the thing that was wrong.
            if let Some(m) = place.monitor {
                let a = atom("_NET_WM_FULLSCREEN_MONITORS");
                if a != 0 {
                    send(a, [m, m, m, m, 1]);
                }
            }
            let state = atom("_NET_WM_STATE");
            let fs = atom("_NET_WM_STATE_FULLSCREEN");
            if state != 0 && fs != 0 {
                const ADD: c_long = 1;
                send(state, [ADD, fs as c_long, 0, 1, 0]);
            }
        } else if (ox, oy) != (0, 0) {
            (xlib.move_window)(display, w, ox, oy);
        }
        (xlib.flush)(display);
        (xlib.sync)(display, 0);
    }
}

/// `_NET_WM_BYPASS_COMPOSITOR`, only with `CORDIAL_COMPOSITOR_BYPASS=1`, because
/// its effect is unmeasured. Cleared on leaving fullscreen, so a compositor that
/// caches it does not keep treating a window as a scanout candidate.
///
/// SAFETY: `display` and `window` must be live handles from `xlib`.
pub(super) unsafe fn set_compositor_bypass(xlib: &Xlib, display: Display, window: Window, on: bool) {
    static OPTED_IN: OnceLock<bool> = OnceLock::new();
    if !*OPTED_IN.get_or_init(|| std::env::var("CORDIAL_COMPOSITOR_BYPASS").as_deref() == Ok("1")) {
        return;
    }
    // SAFETY: `display` and `window` are live handles per this function's own
    // contract, stated above; the rest are ordinary xlib calls on them.
    unsafe {
        let property = (xlib.intern_atom)(display, c"_NET_WM_BYPASS_COMPOSITOR".as_ptr(), 0);
        let cardinal = (xlib.intern_atom)(display, c"CARDINAL".as_ptr(), 0);
        if property == 0 || cardinal == 0 {
            return;
        }
        // Format 32 takes a C `long` per item, whatever the platform's width.
        let value: c_ulong = on as c_ulong;
        (xlib.change_property)(
            display,
            window,
            property,
            cardinal,
            32,
            0, // PropModeReplace
            (&value as *const c_ulong).cast(),
            1,
        );
        (xlib.flush)(display);
    }
}
