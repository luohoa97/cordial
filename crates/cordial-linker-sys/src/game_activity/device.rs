use super::*;

/// `NativeGLInterface.nativePassCurrentDisplayRefreshRate(F)V`.
///
/// Which rate to send when a window is on two outputs at once is decided in
/// `cordial_runtime::refresh`, not here.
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
pub unsafe fn pass_current_refresh_rate(native: *mut c_void, hz: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; the buffer outlives the call.
    let rc = unsafe { cordial_pass_current_refresh_rate(native, hz, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativePassSupportedRefreshRates([F)V`.
///
/// An empty slice is refused rather than sent. "Every rate this display
/// supports, and there are none" is not a thing to tell a renderer, and the
/// engine has been managing without the call at all — so saying nothing
/// remains strictly better than saying that.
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
pub unsafe fn pass_supported_refresh_rates(native: *mut c_void, rates: &[f32]) -> Result<(), String> {
    if rates.is_empty() {
        return Err("no plausible refresh rates to report".into());
    }
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `rates` and the error
    // buffer both outlive the call.
    let rc = unsafe {
        cordial_pass_supported_refresh_rates(
            native,
            rates.as_ptr(),
            rates.len(),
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

/// `NativeGLInterface.reportBatteryStateChanged(II)V`. `status` and
/// `plugged` are Android's own `BatteryManager` raw values — see
/// `crates/cordial-runtime/src/battery.rs` for where they came from.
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
pub unsafe fn report_battery_state_changed(native: *mut c_void, status: i32, plugged: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; the buffer outlives the call.
    let rc = unsafe {
        cordial_report_battery_state_changed(native, status, plugged, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// The Rust-friendly, `Option`-per-field shape of a `BatteryStatus`
/// reading — this crate's own type, not borrowed from `cordial-runtime`
/// (which depends on this crate, not the other way round; a shared type
/// would need the dependency to point the wrong way). A caller ordinarily
/// builds this by copying `cordial_runtime::battery::Reading`'s fields
/// across one for one — a field-for-field copy, not a translation, for the
/// same "no logic on the wrong side of a crate wall" reason
/// `cordial_window::refresh_watch`'s own `Output` type gives.
///
/// `None` means the same thing here as it does in `battery.rs`: this
/// machine's sysfs did not answer the question, so the field is left null
/// on the Java side rather than sent as a guessed zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatteryStatusFields {
    pub present: Option<bool>,
    pub percentage: Option<i32>,
    pub status: Option<i32>,
    pub health: Option<i32>,
    pub voltage_mv: Option<i32>,
    pub current_now_ua: Option<i32>,
    pub current_avg_ua: Option<i32>,
    pub charge_counter_uah: Option<i32>,
    pub power_now_uw: Option<i32>,
    pub technology: Option<String>,
    pub temperature_c: Option<f32>,
    pub plugged: Option<i32>,
}

/// The `extern "C"` shape, mirroring `struct CordialBatteryStatus` in
/// `native/battery.cpp` field for field — see that file for why each
/// field carries its own `has_*` flag rather than a sentinel value.
/// Private to this module: [`BatteryStatusFields`] is the public surface,
/// and this is only the wire format `report_battery_status` builds on the
/// way to the call.
#[repr(C)]
pub(super) struct CordialBatteryStatus {
    has_present: i32,
    present: i32,
    has_percentage: i32,
    percentage: i32,
    has_status: i32,
    status: i32,
    has_health: i32,
    health: i32,
    has_voltage_mv: i32,
    voltage_mv: i32,
    has_current_now_ua: i32,
    current_now_ua: i32,
    has_current_avg_ua: i32,
    current_avg_ua: i32,
    has_charge_counter_uah: i32,
    charge_counter_uah: i32,
    has_power_now_uw: i32,
    power_now_uw: i32,
    has_technology: i32,
    technology: *const c_char,
    has_temperature_c: i32,
    temperature_c: f32,
    has_plugged: i32,
    plugged: i32,
}

impl Default for CordialBatteryStatus {
    fn default() -> Self {
        // Every `has_*` flag starts clear and every value starts zeroed —
        // the all-null `BatteryStatus` the engine gets if a caller sets
        // nothing, which is the honest reading for "nothing was measured"
        // rather than any particular zero being mistaken for a real one.
        unsafe { std::mem::zeroed() }
    }
}

/// `NativeGLInterface.reportBatteryStatus(Lcom/roblox/engine/jni/model/BatteryStatus;)V`.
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
pub unsafe fn report_battery_status(native: *mut c_void, status: &BatteryStatusFields) -> Result<(), String> {
    let technology_c;
    let mut raw = CordialBatteryStatus::default();
    if let Some(v) = status.present {
        raw.has_present = 1;
        raw.present = v as i32;
    }
    if let Some(v) = status.percentage {
        raw.has_percentage = 1;
        raw.percentage = v;
    }
    if let Some(v) = status.status {
        raw.has_status = 1;
        raw.status = v;
    }
    if let Some(v) = status.health {
        raw.has_health = 1;
        raw.health = v;
    }
    if let Some(v) = status.voltage_mv {
        raw.has_voltage_mv = 1;
        raw.voltage_mv = v;
    }
    if let Some(v) = status.current_now_ua {
        raw.has_current_now_ua = 1;
        raw.current_now_ua = v;
    }
    if let Some(v) = status.current_avg_ua {
        raw.has_current_avg_ua = 1;
        raw.current_avg_ua = v;
    }
    if let Some(v) = status.charge_counter_uah {
        raw.has_charge_counter_uah = 1;
        raw.charge_counter_uah = v;
    }
    if let Some(v) = status.power_now_uw {
        raw.has_power_now_uw = 1;
        raw.power_now_uw = v;
    }
    if let Some(t) = &status.technology {
        technology_c = CString::new(t.as_str()).map_err(|e| e.to_string())?;
        raw.has_technology = 1;
        raw.technology = technology_c.as_ptr();
    }
    if let Some(v) = status.temperature_c {
        raw.has_temperature_c = 1;
        raw.temperature_c = v;
    }
    if let Some(v) = status.plugged {
        raw.has_plugged = 1;
        raw.plugged = v;
    }

    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `raw` and the `CString`
    // backing `raw.technology` both outlive this call.
    let rc = unsafe {
        cordial_report_battery_status(
            native,
            &raw as *const CordialBatteryStatus,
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

/// `NativeSettingsInterface.nativeSetDeviceInfo(DeviceParams)`.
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
pub unsafe fn set_device_info(native: *mut c_void, width: i32, height: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` outlives the call.
    let rc = unsafe { cordial_set_device_info(native, width, height, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// Tell the framework layer the real window size.
///
/// The C++ setter behind this had no `extern "C"` and therefore no caller,
/// so `DisplayMetrics`, the User-Agent resolution fields and the
/// `AConfiguration` screen size have all been reporting the compiled
/// 1280x720 regardless of the window. Call it as soon as the window's
/// geometry is known, and again whenever it changes.
/// The desktop's dark/light preference, as Android's `uiMode` night field.
///
/// Cordial hardcoded "night: no" and Roblox believed it, which is why the
/// client stayed light however the desktop was set. Anything above zero
/// reports night mode on; `-1` means nobody said and leaves the old
/// behaviour, because a runtime started without the shell has no better
/// answer and guessing dark would be as wrong as guessing light.
pub fn set_ui_mode_night(night: i32) {
    // SAFETY: stores an int into an atomic on the C++ side; no ownership.
    unsafe { cordial_set_ui_mode_night(night as c_int) }
}

/// The host's language and country, two letters each and zeros for "not set".
/// `name` parses that locale name instead.
pub fn host_locale(name: Option<&std::ffi::CStr>) -> ([u8; 2], [u8; 2]) {
    let (mut language, mut country) = ([0; 2], [0; 2]);
    // SAFETY: the name is null or NUL-terminated and only read, and each
    // buffer is the two bytes the C side writes.
    unsafe {
        cordial_host_locale(
            name.map_or(std::ptr::null(), std::ffi::CStr::as_ptr),
            language.as_mut_ptr(),
            country.as_mut_ptr(),
        )
    }
    (language, country)
}

pub fn set_display_size(width: i32, height: i32) {
    // SAFETY: writes two ints behind a mutex-free but single-threaded
    // startup path, the same one `set_init_params` already runs on.
    unsafe { cordial_set_display_size(width as c_int, height as c_int) }
}

/// Physical pixels per density-independent pixel, for
/// `DisplayMetrics.density`. Must be set before `initializeNativeCode`,
/// which is the one time the engine reads it.
pub fn set_display_scale(scale: f32) {
    // SAFETY: writes one float on the same single-threaded startup path as
    // `set_display_size`.
    unsafe { cordial_set_display_scale(scale) }
}

/// The display's physical size in millimetres, for
/// `DeviceUtils.getScreenPhysicalSizeInMillimeters`.
///
/// Zero means "not known", which is a state the engine has its own branch
/// for -- see the class in `native/init_params.cpp`. Passing zero is
/// therefore correct rather than a failure to call this.
pub fn set_display_physical_mm(width_mm: i32, height_mm: i32) {
    // SAFETY: two ints into a setter that only stores them.
    unsafe { cordial_set_display_physical_mm(width_mm as c_int, height_mm as c_int) }
}

/// Tell `PlatformParams`/`Configuration` whether this host has a
/// touchscreen, before the engine is initialised and asks.
///
/// `android::input::report_touchscreen` is the only caller and owns the
/// policy — the seat's answer, and what `CORDIAL_INPUT_TOUCH` and
/// `CORDIAL_NO_TOUCH` do to it. This is only the wire. Nothing on the C
/// side reads it after startup; see `cordial_set_touchscreen_present` in
/// `native/init_params.cpp` for why that is ordering rather than policy.
pub fn set_touchscreen_present(present: bool) {
    // SAFETY: a plain store into a C++ `std::atomic<int>`; no pointers, no
    // allocation, and safe to call from any thread at any time.
    unsafe { cordial_set_touchscreen_present(if present { 1 } else { 0 }) }
}
