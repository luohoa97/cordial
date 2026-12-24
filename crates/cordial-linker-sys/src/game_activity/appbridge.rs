use super::*;

/// The `StartGameParams` fields that come from a `Game.launch` payload,
/// named as the dex names its accessors. Identity, device, platform,
/// surface and Activity are filled on the C++ side from the same sources
/// `StartAppParams` uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartGame {
    pub access_code: String,
    pub call_id: String,
    pub event_id: String,
    pub game_id: String,
    pub game_id_to_exclude: String,
    pub game_join_context: String,
    pub iso_context: String,
    pub join_attempt_id: String,
    pub join_attempt_origin: String,
    pub launch_data: String,
    pub link_code: String,
    pub referral_page: String,
    pub reserved_server_access_code: String,
    pub place_id: i64,
    pub conversation_id: i64,
    pub referred_by_player_id: i64,
    pub join_request_type: i32,
}

/// `cordial::StartGameFields` in `native/init_params.cpp`, field for field.
#[repr(C)]
pub(super) struct StartGameFields {
    access_code: *const c_char,
    call_id: *const c_char,
    event_id: *const c_char,
    game_id: *const c_char,
    game_id_to_exclude: *const c_char,
    game_join_context: *const c_char,
    iso_context: *const c_char,
    join_attempt_id: *const c_char,
    join_attempt_origin: *const c_char,
    launch_data: *const c_char,
    link_code: *const c_char,
    referral_page: *const c_char,
    reserved_server_access_code: *const c_char,
    place_id: i64,
    conversation_id: i64,
    referred_by_player_id: i64,
    join_request_type: i32,
}

/// Install the sink `APP_READY` is reported to, or clear it with `None`.
///
/// The payload is the app-shell state the engine reached — `Landing`,
/// `Home` and so on. It is not personal data; the notification that is
/// (`DID_LOG_IN`) goes to a different sink and is elided there.
pub fn app_ready_set_sink(on_ready: Option<extern "C" fn(*const c_char)>) {
    // SAFETY: the far side stores the pointer in an atomic and calls it
    // from the engine's thread; a null clears it.
    unsafe { cordial_app_ready_set_sink(on_ready) }
}

/// The screen the engine most recently reported with `APP_READY`, or `None`
/// before it has reported one.
///
/// State rather than an event, for a reader that needs to know which screen
/// is up when something else happens: the web view asks it when the engine
/// opens a window, because the screen is what says what the window is for.
/// The payload is a screen name (`Login`, `ChallengeHybridWebView`, `Home`).
pub fn last_app_ready() -> Option<String> {
    let mut buf = vec![0u8; 128];
    // SAFETY: the far side fills a caller-owned buffer, NUL-terminates it
    // when `n > 0`, and returns the full length whether or not it fit.
    let len = unsafe { cordial_last_app_ready(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if len == 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok()
}

/// Install the sink `OPEN_CAPTCHA_VIEW` is delivered to, or clear it with `None`.
///
/// Called with the notification type and its JSON payload, both
/// NUL-terminated and valid only for the call, on the engine's own thread.
/// The payload names the account being signed in, so a sink must not print
/// it; the C side already elides it from its own log line.
pub fn app_bridge_set_sink(on_notification: Option<extern "C" fn(*const c_char, *const c_char)>) {
    // SAFETY: the far side stores the pointer in an atomic and calls it
    // from the engine's thread; a null clears it.
    unsafe { cordial_app_bridge_set_sink(on_notification) }
}

/// Deliver an app-bridge notification the way the engine's own call would,
/// for a development trigger. Goes through the same C++ handler and sink as
/// a real one; only the JNI argument unwrapping is skipped.
pub fn app_bridge_test_fire(kind: &str, payload: &str) {
    let (Ok(kind), Ok(payload)) = (CString::new(kind), CString::new(payload)) else {
        return;
    };
    // SAFETY: both pointers are valid NUL-terminated strings for the call,
    // and the C side copies them before returning.
    unsafe { cordial_app_bridge_test_fire(kind.as_ptr(), payload.as_ptr()) }
}

/// `NativeGLInterface.nativeAppBridgeV2InitWithParams` — the real app-bridge
/// entry. The launcher Activity targets `ActivityNativeMain`, whose chain runs
/// through here rather than through AGDK's `MainGameActivity`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn appbridge_init(native: *mut c_void, assets: &str, width: i32, height: i32) -> Result<(), String> {
    let a = CString::new(assets).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `a` outlives the call.
    let rc = unsafe {
        cordial_appbridge_init(native, a.as_ptr(), width, height, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A `NativeGLInterface` native taking no arguments — `nativeAppBridgeStartLuaAppDM`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn appbridge_call_bare(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe { cordial_appbridge_call_bare(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeAppBridgeV2StartAppWithParams` — the call that hands the engine
/// its window. Everything before it is setup.
/// `nativeAppBridgeV2UpdateSurfaceApp/GameWithPlatformParams`.
///
/// Two calls Sober makes and Cordial did not — see `update_surface` in
/// `native/init_params.cpp` for the measurement. `game` selects the
/// three-argument form, which takes an Activity as well.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn appbridge_update_surface(
    native: *mut c_void,
    assets: &str,
    width: i32,
    height: i32,
    game: bool,
) -> Result<(), String> {
    let a = CString::new(assets).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `a` outlives the call.
    let rc = unsafe {
        let f = if game { cordial_appbridge_update_surface_game } else { cordial_appbridge_update_surface_app };
        f(native, a.as_ptr(), width, height, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeAppBridgeV2StartGameWithParam(StartGameParams)I`: the Game
/// half's start, with a `StartGameParams` built from `fields`. Returns the
/// native's own int.
///
/// # Safety
///
/// As [`appbridge_start_app`]: `native` must be that resolved export.
pub unsafe fn appbridge_start_game(
    native: *mut c_void,
    assets: &str,
    width: i32,
    height: i32,
    fields: &StartGame,
) -> Result<i32, String> {
    let a = CString::new(assets).map_err(|e| e.to_string())?;
    let s = |v: &str| CString::new(v).map_err(|e| e.to_string());
    let strings = [
        s(&fields.access_code)?,
        s(&fields.call_id)?,
        s(&fields.event_id)?,
        s(&fields.game_id)?,
        s(&fields.game_id_to_exclude)?,
        s(&fields.game_join_context)?,
        s(&fields.iso_context)?,
        s(&fields.join_attempt_id)?,
        s(&fields.join_attempt_origin)?,
        s(&fields.launch_data)?,
        s(&fields.link_code)?,
        s(&fields.referral_page)?,
        s(&fields.reserved_server_access_code)?,
    ];
    let raw = StartGameFields {
        access_code: strings[0].as_ptr(),
        call_id: strings[1].as_ptr(),
        event_id: strings[2].as_ptr(),
        game_id: strings[3].as_ptr(),
        game_id_to_exclude: strings[4].as_ptr(),
        game_join_context: strings[5].as_ptr(),
        iso_context: strings[6].as_ptr(),
        join_attempt_id: strings[7].as_ptr(),
        join_attempt_origin: strings[8].as_ptr(),
        launch_data: strings[9].as_ptr(),
        link_code: strings[10].as_ptr(),
        referral_page: strings[11].as_ptr(),
        reserved_server_access_code: strings[12].as_ptr(),
        place_id: fields.place_id,
        conversation_id: fields.conversation_id,
        referred_by_player_id: fields.referred_by_player_id,
        join_request_type: fields.join_request_type,
    };
    let mut out: c_int = 0;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every string outlives the call.
    let rc = unsafe {
        cordial_appbridge_start_game(
            native,
            a.as_ptr(),
            width,
            height,
            &raw,
            &mut out,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out)
    } else {
        Err(take_err(err))
    }
}

/// `nativeAppBridgeV2LeaveGame()V`: the Game half's leave.
///
/// # Safety
///
/// As [`appbridge_start_app`]: `native` must be that resolved export.
pub unsafe fn appbridge_leave_game(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; the buffer outlives the call.
    let rc = unsafe { cordial_appbridge_leave_game(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn appbridge_start_app(
    native: *mut c_void,
    assets: &str,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let a = CString::new(assets).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `a` outlives the call.
    let rc = unsafe {
        cordial_appbridge_start_app(native, a.as_ptr(), width, height, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
