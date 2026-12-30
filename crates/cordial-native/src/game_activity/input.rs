use super::*;

/// Deliver a synthesised mouse pointer event through `onTouchEventNative`.
///
/// `action` is an Android `MotionEvent.ACTION_*`; `x`/`y` are window pixels.
/// `Ok(Some(consumed))` on success, `Ok(None)` while the native is not yet
/// registered, which is normal during startup.
#[allow(clippy::too_many_arguments)]
pub fn touch(
    handle: i64,
    action: i32,
    x: f32,
    y: f32,
    button_state: i32,
    action_button: i32,
    event_time_ms: i64,
    down_time_ms: i64,
) -> Result<Option<bool>, String> {
    let mut err = vec![0u8; 512];
    let mut consumed: c_int = 0;
    // SAFETY: `handle` came from `initialize`; `err`/`consumed` are live.
    let rc = unsafe {
        cordial_game_activity_touch(
            handle,
            action,
            x,
            y,
            button_state,
            action_button,
            event_time_ms,
            down_time_ms,
            &mut consumed,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        0 => Ok(Some(consumed != 0)),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// One finger on the glass. Mirrors `CordialTouchContact` in
/// `native/game_activity.cpp`: same three words, same order. `id` is Android's
/// stable pointer id, not the position in the slice (the pointer index), and the
/// two diverge once a finger other than the last one lifts.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchContact {
    pub id: i32,
    pub x: f32,
    pub y: f32,
}

/// Deliver finger contacts through `onTouchEventNative`.
///
/// `contacts` is every contact still on the glass in pointer-index order,
/// including one lifting in an up action, as Android does. `action` already has
/// the pointer index packed for `ACTION_POINTER_DOWN`/`_UP`. `Ok(None)` as in
/// [`touch`].
pub fn touch_multi(
    handle: i64,
    action: i32,
    contacts: &[TouchContact],
    event_time_ms: i64,
    down_time_ms: i64,
) -> Result<Option<bool>, String> {
    if contacts.is_empty() {
        return Err("a touch event with no contacts".into());
    }
    let mut err = vec![0u8; 512];
    let mut consumed: c_int = 0;
    // SAFETY: `handle` came from `initialize`; `contacts` is a live slice
    // borrowed for the duration of the call and the C side neither keeps
    // nor frees it; `err`/`consumed` are live.
    let rc = unsafe {
        cordial_game_activity_touch_multi(
            handle,
            action,
            contacts.as_ptr(),
            contacts.len() as c_int,
            event_time_ms,
            down_time_ms,
            &mut consumed,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        0 => Ok(Some(consumed != 0)),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// Deliver a wheel movement through `onTouchEventNative` as ACTION_SCROLL.
///
/// `hscroll`/`vscroll` are detents, positive right and positive away from
/// the user, which is what `MotionEvent.AXIS_HSCROLL`/`AXIS_VSCROLL`
/// document. See `touch`'s doc comment for the `Ok(None)` convention.
pub fn scroll(
    handle: i64,
    x: f32,
    y: f32,
    hscroll: f32,
    vscroll: f32,
    event_time_ms: i64,
) -> Result<Option<bool>, String> {
    let mut err = vec![0u8; 512];
    let mut consumed: c_int = 0;
    // SAFETY: `handle` came from `initialize`; `err`/`consumed` are live.
    let rc = unsafe {
        cordial_game_activity_scroll(
            handle,
            x,
            y,
            hscroll,
            vscroll,
            event_time_ms,
            &mut consumed,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        0 => Ok(Some(consumed != 0)),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// Deliver a synthesised key event through `onKeyDownNative`/`onKeyUpNative`.
///
/// See `touch`'s doc comment for the `Ok(None)` convention.
#[allow(clippy::too_many_arguments)]
pub fn key(
    handle: i64,
    down: bool,
    key_code: i32,
    scan_code: i32,
    meta_state: i32,
    repeat_count: i32,
    unicode_char: i32,
    event_time_ms: i64,
    down_time_ms: i64,
) -> Result<Option<bool>, String> {
    let mut err = vec![0u8; 512];
    let mut consumed: c_int = 0;
    // SAFETY: as above.
    let rc = unsafe {
        cordial_game_activity_key(
            handle,
            down as c_int,
            key_code,
            scan_code,
            meta_state,
            repeat_count,
            unicode_char,
            event_time_ms,
            down_time_ms,
            &mut consumed,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        0 => Ok(Some(consumed != 0)),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// `NativeGLInterface.nativePassKeyEvent` — Roblox's own keyboard path.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_key_event(
    native: *mut c_void,
    down: bool,
    key_code: i32,
    modifiers: i32,
    is_repeat: bool,
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `err` outlives the call.
    let rc = unsafe {
        cordial_input_key_event(
            native,
            down as c_int,
            key_code,
            modifiers,
            is_repeat as c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeInputInterface.nativePassMouseMove` — the path Roblox's interface
/// actually reads, as distinct from AGDK's `onTouchEventNative`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_mouse_move(native: *mut c_void, x: f32, y: f32, dx: f32, dy: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` outlives the call.
    let rc = unsafe { cordial_input_mouse_move(native, x, y, dx, dy, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeInputInterface.nativePassMouseButton`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_mouse_button(native: *mut c_void, x: f32, y: f32, down: bool, button: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_mouse_button(
            native,
            x,
            y,
            if down { 1 } else { 0 },
            button,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeInputInterface.nativePassMouseWheel(F,F,F)`, the wheel's equivalent of
/// [`pass_mouse_button`]. `delta` is in detents, positive away from the user.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_mouse_wheel(native: *mut c_void, x: f32, y: f32, delta: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe { cordial_input_mouse_wheel(native, x, y, delta, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeInputInterface.nativePassInput(I,F,F,I,I,I)`: one finger, one call. The
/// descriptor is from this build's dex; the three `action` values are
/// `INFERRED` from mocktail (see `cordial_input_pass_input` in
/// `native/game_activity.cpp`).
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_input(
    native: *mut c_void,
    pointer_id: i32,
    x: f32,
    y: f32,
    action: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_pass_input(
            native,
            pointer_id,
            x,
            y,
            action,
            width,
            height,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
